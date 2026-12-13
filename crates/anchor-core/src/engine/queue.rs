//! The activation gate: pause/resume all, resume one job, and the concurrency enforcement the
//! 50 ms scheduler tick depends on (ADR-0014, plan 4.9).

use super::*;

impl Engine {
    /// Pauses all active downloads (plan 4.9, Q7).
    pub async fn pause_all(&self) -> Result<(), DownloadError> {
        let handles: Vec<JobHandle> = self.jobs.lock().await.values().cloned().collect();
        // Pause Queued jobs first so background scheduler cannot promote them while active jobs drain.
        for h in &handles {
            let snap = h.snapshot().await?;
            if snap.state == JobState::Queued {
                h.pause().await?;
            }
        }
        for h in &handles {
            let snap = h.snapshot().await?;
            if matches!(
                snap.state,
                JobState::Downloading | JobState::Probing | JobState::Verifying | JobState::Queued
            ) {
                h.pause().await?;
            }
        }
        Ok(())
    }

    /// Resumes all paused downloads respecting queue limits (plan 4.9, Q7).
    pub async fn resume_all(&self) -> Result<(), DownloadError> {
        let handles: Vec<JobHandle> = self.jobs.lock().await.values().cloned().collect();
        for h in &handles {
            let snap = h.snapshot().await?;
            if snap.state == JobState::Paused {
                h.queue().await?;
            }
        }
        promote_queued(&self.jobs, self.knobs.max_concurrent_jobs()).await;
        Ok(())
    }

    /// Resumes one paused job through the queue (plan 4.9, ADR-0014): it starts only while a
    /// concurrency slot is free, otherwise it waits as `Queued`. This is the IPC `ResumeJob`
    /// path, so a manual resume can never exceed `max_concurrent_jobs`.
    ///
    /// A **completed** job is normally left alone. If its published file is gone or is a
    /// different file by size, the same resume continues from zero in place (ADR-0102).
    pub async fn resume_job(&self, id: &str) -> Result<(), DownloadError> {
        let handle = self.job(id).await?;
        let snap = handle.snapshot().await?;
        if matches!(snap.state, JobState::Paused | JobState::Failed(_)) {
            handle.queue().await?;
        } else if snap.state == JobState::Completed && !completed_file_matches(&snap).await {
            handle.restart_completed().await?;
            handle.queue().await?;
        }
        promote_queued(&self.jobs, self.knobs.max_concurrent_jobs()).await;
        Ok(())
    }

    /// Answers the "download from the beginning?" prompt for a job that is waiting on it.
    /// `true` resets the plan and starts from byte 0; `false` leaves the job paused.
    pub async fn restart_from_zero(&self, id: &str, restart: bool) -> Result<(), DownloadError> {
        let handle = self.job(id).await?;
        if handle.snapshot().await?.state == JobState::NeedsRestart {
            handle.restart_from_zero(restart).await?;
        }
        Ok(())
    }

    /// Keeps the running-job count under the live `max_concurrent_jobs` after it drops: the
    /// extra downloads are torn down losslessly and wait as `Queued`, and the earliest-added
    /// ones keep their slots (plan 4.9; owner call 2026-10-16: "priority goes to first added").
    pub(crate) async fn enforce_concurrent_limit(&self) {
        let max = self.knobs.max_concurrent_jobs();
        let handles: Vec<JobHandle> = {
            let map = self.jobs.lock().await;
            map.values().cloned().collect()
        };
        let mut active = Vec::new();
        for handle in handles {
            if let Ok(snap) = handle.snapshot().await {
                if matches!(
                    snap.state,
                    JobState::Downloading | JobState::Probing | JobState::Verifying
                ) {
                    active.push((handle, snap));
                }
            }
        }
        if active.len() <= max {
            return;
        }
        // The same order promotion uses: highest priority first, then first added (Q7).
        active.sort_by(|a, b| {
            b.1.priority
                .cmp(&a.1.priority)
                .then_with(|| a.1.created_at.cmp(&b.1.created_at))
                .then_with(|| a.1.id.cmp(&b.1.id))
        });
        for (handle, snap) in active.into_iter().skip(max) {
            tracing::info!(
                "queue: '{}' queued: max_concurrent_jobs lowered to {max}",
                snap.file_name
            );
            if let Err(err) = handle.queue().await {
                tracing::warn!("queue: '{}' could not be queued: {err}", snap.file_name);
            }
        }
    }
}

/// Jobs currently occupying a concurrency slot (plan 4.9). `Probing` and `Verifying` count as
/// active even though they are brief, so the queue never overshoots during either.
pub(crate) async fn active_job_count(jobs: &job::JobMap) -> usize {
    let handles: Vec<JobHandle> = {
        let map = jobs.lock().await;
        map.values().cloned().collect()
    };
    let mut count = 0;
    for handle in handles {
        if let Ok(snap) = handle.snapshot().await {
            if matches!(
                snap.state,
                JobState::Downloading | JobState::Probing | JobState::Verifying
            ) {
                count += 1;
            }
        }
    }
    count
}

/// True when a completed row's published file is still the file it downloaded: it exists, is a
/// file, and (when the size is known) has that size. A moved file and a same-named stranger of a
/// different size both read as "not here" (ADR-0100, ADR-0102).
async fn completed_file_matches(snap: &JobSnapshot) -> bool {
    let path = snap.dest_dir.join(&snap.file_name);
    let Ok(meta) = tokio::fs::metadata(&path).await else {
        return false;
    };
    meta.is_file() && snap.total.is_none_or(|total| meta.len() == total)
}

pub(crate) async fn promote_queued(jobs: &job::JobMap, max_concurrent: usize) {
    let handles: Vec<JobHandle> = {
        let map = jobs.lock().await;
        map.values().cloned().collect()
    };
    let mut snapshots = Vec::with_capacity(handles.len());
    for h in &handles {
        if let Ok(snap) = h.snapshot().await {
            snapshots.push((h.clone(), snap));
        }
    }
    let active_count = snapshots
        .iter()
        .filter(|(_, s)| {
            matches!(
                s.state,
                JobState::Downloading | JobState::Probing | JobState::Verifying
            )
        })
        .count();
    if active_count >= max_concurrent {
        return;
    }
    let slots = max_concurrent - active_count;
    let mut queued: Vec<(JobHandle, JobSnapshot)> = snapshots
        .into_iter()
        .filter(|(_, s)| s.state == JobState::Queued)
        .collect();
    queued.sort_by(|a, b| {
        b.1.priority
            .cmp(&a.1.priority)
            .then_with(|| a.1.created_at.cmp(&b.1.created_at))
            .then_with(|| a.1.id.cmp(&b.1.id))
    });
    for (handle, _) in queued.into_iter().take(slots) {
        let _ = handle.resume().await;
    }
}
