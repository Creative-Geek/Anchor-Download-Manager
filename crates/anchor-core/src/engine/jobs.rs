//! Job lifecycle at the engine level: create and share an add, find a job, remove one, list the
//! snapshots, and say what can be resumed (plan 4.2, 4.9; ADR-0018).

use super::*;

impl Engine {
    /// Creates a job and returns its handle. The job runs until it completes, is paused,
    /// or fails; the caller waits only for the probe, which is bounded (BUG-6).
    ///
    /// Adds of the same URL and folder that overlap in time share one outcome: the first
    /// creates the job, the others wait for it and receive the same handle. A duplicate never
    /// issues its own probe, and a second browser handoff is not rejected, so the extension can
    /// still cancel its browser download on `accepted`.
    pub async fn enqueue(&self, req: DownloadRequest) -> Result<JobHandle, DownloadError> {
        let Some(store) = &self.store else {
            return Err(DownloadError::NotImplemented);
        };
        let key: InflightKey = (req.url.clone(), req.dest_dir.clone());
        let claim = {
            let mut map = self.inflight.lock().unwrap_or_else(|p| p.into_inner());
            match map.entry(key.clone()) {
                std::collections::hash_map::Entry::Occupied(entry) => Err(entry.get().clone()),
                std::collections::hash_map::Entry::Vacant(slot) => {
                    let (tx, rx) = watch::channel(None);
                    slot.insert(rx);
                    Ok(InflightGuard {
                        key,
                        map: self.inflight.clone(),
                        tx,
                    })
                }
            }
        };
        let guard = match claim {
            Err(rx) => return share_inflight(rx).await,
            Ok(guard) => guard,
        };
        let result = job::spawn_new(self.clone(), req, store.clone(), self.jobs.clone()).await;
        guard.tx.send_replace(Some(result.clone()));
        result
    }

    /// Reattaches to a job restored from SQLite (used across sessions by the R-series tests).
    pub async fn job(&self, id: &str) -> Result<JobHandle, DownloadError> {
        self.jobs
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| DownloadError::Io(format!("unknown job {id}")))
    }

    /// Returns the source history for a job by id (plan 4.7 & 5).
    pub async fn source_history(
        &self,
        job_id: &str,
    ) -> Result<Vec<SourceHistoryEntry>, DownloadError> {
        let job = self.job(job_id).await?;
        job.source_history().await
    }

    /// Removes a job from memory and persistent SQLite storage, cancelling it if running.
    /// If `delete_file` is true, deletes the .anchor part file or the completed output file from disk.
    pub async fn remove(&self, job_id: &str, delete_file: bool) -> Result<(), DownloadError> {
        let handle = self.jobs.lock().await.remove(job_id);
        let mut paths_to_delete = Vec::new();

        if let Some(h) = handle {
            if let Ok(snap) = h.snapshot().await {
                if delete_file {
                    if snap.state == JobState::Completed {
                        paths_to_delete.push(snap.dest_dir.join(&snap.file_name));
                    } else if let Some(part) = snap.part_path {
                        paths_to_delete.push(part);
                    }
                }
                let _ = h.cancel().await;
            }
        }

        if let Some(store) = &self.store {
            let stored = store.delete_job(job_id)?;
            if delete_file {
                if let Some(job) = stored {
                    if job.state == JobState::Completed {
                        paths_to_delete.push(job.dest_dir.join(&job.file_name));
                    } else {
                        paths_to_delete.push(job.part_path);
                    }
                }
            }
        }

        if delete_file {
            for path in paths_to_delete {
                let _ = tokio::fs::remove_file(&path).await;
            }
        }

        Ok(())
    }

    /// Sets one job's speed limit at runtime, in bytes per second; 0 clears it (plan 4.9,
    /// ADR-0015). The job's actor applies it to its live limiter — so it bites immediately on a
    /// running download, and is in place when a paused or queued one starts — and persists it,
    /// so it survives pause/resume and a restart.
    pub async fn set_job_speed_limit(
        &self,
        id: &str,
        bytes_per_sec: u64,
    ) -> Result<(), DownloadError> {
        let handle = self.job(id).await?;
        handle.set_speed_limit(bytes_per_sec).await
    }

    /// Snapshot of every job this engine owns, for the UI's job table.
    pub async fn snapshot(&self) -> Result<Vec<JobSnapshot>, DownloadError> {
        let handles: Vec<JobHandle> = self.jobs.lock().await.values().cloned().collect();
        let mut snapshots = Vec::with_capacity(handles.len());
        for handle in handles {
            snapshots.push(handle.snapshot().await?);
        }
        snapshots.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(snapshots)
    }

    /// Changes whenever any job publishes a new snapshot (ADR-0032): once per 256 KiB written
    /// and once per state change, rather than on a sampling clock.
    ///
    /// The channel carries a counter, not the snapshots: a reader wakes and takes the engine's
    /// current state, so a slow reader sees the newest values instead of a queue of old ones.
    pub fn progress_feed(&self) -> watch::Receiver<u64> {
        self.progress.subscribe()
    }

    /// The job that already owns `dest_dir/file_name` and has something to continue (ADR-0018).
    ///
    /// The host's read-only target check and `AddJob`'s `Resume` policy both go through this one
    /// function, so the dialog can never offer a resume the engine would refuse.
    pub async fn resumable_job_for(&self, dest_dir: &Path, file_name: &str) -> Option<String> {
        job::find_resumable(&self.jobs, dest_dir, file_name).await
    }

    /// The target names in `dest_dir` that unfinished jobs of this engine have reserved
    /// (ADR-0020): the names a numbered duplicate must not take, because their bytes are still
    /// in `<job id>.anchor` and the names are therefore not on disk yet.
    pub async fn unfinished_targets(&self, dest_dir: &Path) -> Vec<String> {
        job::unfinished_targets(&self.jobs, dest_dir).await
    }
}
