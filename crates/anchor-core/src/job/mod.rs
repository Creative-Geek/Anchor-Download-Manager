//! Job actors (plan 3.3). Each job has one actor task that owns its segment table and
//! state. Commands arrive over an mpsc channel; snapshots leave over a `watch`.
//!
//! Lifetime: actors hold an `Engine` clone *without* the lifecycle handle. When the last
//! user-facing `Engine` drops, the lifecycle handle drops, the stop `watch` sender drops,
//! and every actor exits without touching the database again. That is what makes
//! `drop(engine)` a real shutdown (R6).

mod adopt;
mod finalize;
mod pass;
mod refresh;
mod spawn;
mod transfer;
mod writer;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::sync::{Mutex, mpsc, oneshot, watch};
use url::Url;

use crate::limiter::SharedLimiter;
use crate::segments::ConnectionState;
use crate::store::{Store, StoredJob, StoredSegment};
use crate::{
    AdoptRequest, Completed, DownloadError, Engine, FailKind, JobHandle, JobSnapshot, JobState,
    RefreshRequest, SourceHistoryEntry,
};

pub(crate) use self::spawn::{find_resumable, spawn_new, spawn_restored, unfinished_targets};
pub(crate) use self::writer::{
    ActorEvent, FragmentReq, WorkerBounds, WorkerHandle, WriterCommand, spawn_worker_task,
};

pub(crate) fn sanitize_host(url: &Url) -> String {
    let host = url.host_str().unwrap_or("unknown");
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    }
}

pub(crate) type JobMap = Arc<Mutex<HashMap<String, JobHandle>>>;

#[derive(Debug)]
pub(super) enum Command {
    Pause(oneshot::Sender<Result<(), DownloadError>>),
    Resume(oneshot::Sender<Result<(), DownloadError>>),
    Queue(oneshot::Sender<Result<(), DownloadError>>),
    Cancel(oneshot::Sender<Result<(), DownloadError>>),
    Join(oneshot::Sender<Result<Completed, DownloadError>>),
    Refresh(RefreshRequest, oneshot::Sender<Result<(), DownloadError>>),
    /// The answer to the "download from the beginning?" prompt. `true` resets
    /// the plan and starts from byte 0; `false` leaves the job paused with its bytes.
    RestartFromZero {
        restart: bool,
        reply: oneshot::Sender<Result<(), DownloadError>>,
    },
    /// A completed job whose published file is gone resumes from byte 0 in place (ADR-0102). The
    /// job ends Paused so the caller queues it normally.
    RestartCompleted(oneshot::Sender<Result<(), DownloadError>>),
    /// Start adopts the job the dialog already created: its name, folder and checksum (P-37).
    Adopt(AdoptRequest, oneshot::Sender<Result<(), DownloadError>>),
    /// Change this job's speed limit in bytes per second at runtime (0 = no limit, ADR-0015).
    SetSpeedLimit(u64, oneshot::Sender<Result<(), DownloadError>>),
}

#[derive(Debug)]
pub(crate) struct JobHandleInner {
    pub id: String,
    pub(super) store: Store,
    pub(super) tx: mpsc::Sender<Command>,
    pub(super) snapshots: watch::Receiver<JobSnapshot>,
}

impl JobHandleInner {
    /// Waits for an actor reply. If the actor dies without answering — a failpoint panic
    /// strands the reply sender in the channel buffer — the closed snapshot channel is the
    /// reliable death signal, so the wait ends instead of hanging forever (R9).
    async fn await_reply<T>(&self, rx: oneshot::Receiver<T>) -> Result<T, DownloadError> {
        let mut snapshots = self.snapshots.clone();
        let died = async {
            // Normal publishes just keep the loop going; only losing the sender is fatal.
            while snapshots.changed().await.is_ok() {}
        };
        tokio::select! {
            reply = rx => reply.map_err(|_| DownloadError::Io("job actor stopped".into())),
            _ = died => Err(DownloadError::Io("job actor stopped".into())),
        }
    }

    async fn request(
        &self,
        make: impl FnOnce(oneshot::Sender<Result<(), DownloadError>>) -> Command,
    ) -> Result<(), DownloadError> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(make(tx))
            .await
            .map_err(|_| DownloadError::Io("job actor stopped".into()))?;
        self.await_reply(rx).await?
    }

    /// Idempotent: pausing a job that is not downloading succeeds without change.
    pub async fn pause(&self) -> Result<(), DownloadError> {
        self.request(Command::Pause).await
    }
    /// Idempotent: resuming a job that is not paused succeeds without change.
    pub async fn resume(&self) -> Result<(), DownloadError> {
        self.request(Command::Resume).await
    }
    /// Answers the "download from the beginning?" prompt: `true` resets the plan and starts from
    /// byte 0; `false` leaves the job paused with its bytes.
    pub async fn restart_from_zero(&self, restart: bool) -> Result<(), DownloadError> {
        self.request(|reply| Command::RestartFromZero { restart, reply })
            .await
    }
    /// Resets a completed job whose published file is gone to byte 0 in place, leaving it
    /// Paused so the caller can queue it (ADR-0102).
    pub async fn restart_completed(&self) -> Result<(), DownloadError> {
        self.request(Command::RestartCompleted).await
    }
    pub async fn queue(&self) -> Result<(), DownloadError> {
        self.request(Command::Queue).await
    }
    /// Idempotent: cancelling a finished job succeeds without change.
    pub async fn cancel(&self) -> Result<(), DownloadError> {
        self.request(Command::Cancel).await
    }
    pub async fn snapshot(&self) -> Result<JobSnapshot, DownloadError> {
        // The actor samples the rate when it publishes and caps it to the active limit; the watch
        // carries that figure. Reading a snapshot must not add a sample of its own (ADR-0117).
        Ok(self.snapshots.borrow().clone())
    }
    pub async fn refresh(&self, req: impl Into<RefreshRequest>) -> Result<(), DownloadError> {
        let req = req.into();
        self.request(|tx| Command::Refresh(req, tx)).await
    }
    /// The file-info dialog's Start: name, folder and checksum, applied to a job that may
    /// already be running (P-37).
    pub async fn adopt(&self, req: AdoptRequest) -> Result<(), DownloadError> {
        self.request(|tx| Command::Adopt(req, tx)).await
    }
    /// Runtime speed limit for this job; 0 clears it (ADR-0015).
    pub async fn set_speed_limit(&self, bytes_per_sec: u64) -> Result<(), DownloadError> {
        self.request(|tx| Command::SetSpeedLimit(bytes_per_sec, tx))
            .await
    }
    pub async fn source_history(&self) -> Result<Vec<SourceHistoryEntry>, DownloadError> {
        self.store.load_source_history(&self.id)
    }
    pub async fn join(&self) -> Result<Completed, DownloadError> {
        let snap = self.snapshots.borrow().clone();
        if snap.state == JobState::Completed {
            return Ok(Completed {
                path: snap.dest_dir.join(&snap.file_name),
                file_name: snap.file_name,
                size: snap.downloaded,
            });
        }
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(Command::Join(tx))
            .await
            .map_err(|_| DownloadError::Io("job actor stopped".into()))?;
        self.await_reply(rx).await?
    }
}

/// Maps an engine failure to the kind the UI and the store show (plan 4.2). Total on purpose:
/// a new `DownloadError` variant must be classified here, so nothing silently reads as `Io`.
pub(crate) fn fail_kind_for(e: &DownloadError) -> FailKind {
    match e {
        DownloadError::Network(_) => FailKind::Network,
        DownloadError::Http(code) => FailKind::Http(*code),
        DownloadError::ChecksumMismatch { .. } => FailKind::ChecksumMismatch,
        DownloadError::RefreshRejected(_) => FailKind::SourceChanged,
        DownloadError::NeedsRefresh(_) => FailKind::SourceChanged,
        DownloadError::NotTheFile(_) => FailKind::SourceChanged,
        // ADR-0018 decision 7: a full volume is its own kind; the reason travels in the job's
        // `state_detail`, so the UI shows a sentence instead of raw OS text.
        DownloadError::DiskFull(_) => FailKind::Disk,
        _ => FailKind::Io,
    }
}

/// An adopt whose part file the writer is moving (P-37). The start's caller waits for the move:
/// `Start` stays disabled while a cross-volume copy runs, and the answer arrives with the
/// writer's `Relocated` event so the actor's loop keeps draining written bytes meanwhile.
pub(super) struct PendingRelocate {
    pub(super) dest_dir: PathBuf,
    pub(super) part_path: PathBuf,
    pub(super) file_name: String,
    pub(super) checksum: Option<(String, String)>,
    pub(super) reply: oneshot::Sender<Result<(), DownloadError>>,
}

pub(super) struct Actor {
    pub(super) engine: Engine,
    pub(super) store: Store,
    pub(super) job: StoredJob,
    pub(super) headers: Vec<(String, String)>,
    pub(super) progress: Option<crate::ProgressFn>,
    pub(super) rx: mpsc::Receiver<Command>,
    pub(super) stop: watch::Receiver<()>,
    pub(super) snap_tx: watch::Sender<JobSnapshot>,
    pub(super) joiners: Vec<oneshot::Sender<Result<Completed, DownloadError>>>,
    pub(super) checkpoint_since: u64,
    /// The add handed the job its source's facts (the dialog's probe), so a fresh job must not
    /// ask the server again. A job restored from disk or probed by the job itself keeps the
    /// identity check on every pass.
    pub(super) trusted_source: bool,
    /// This job's limiter. Always present (rate 0 = unlimited) so a runtime limit can be
    /// applied without rebuilding the actor (ADR-0015).
    pub(super) job_limiter: SharedLimiter,
    pub(super) pending_relocate: Option<PendingRelocate>,
    /// The open dialog's write budget (P-37): full speed below it, a trickle above it, until
    /// Start adopts the job. `None` for every ordinary download and after Start.
    pub(super) dialog_cap: Option<u64>,
    /// The server's `Content-Disposition` name when it arrives after the job started under
    /// another name (late-name confirmation prompt). Runtime only: it is not a store column and
    /// dies with the transfer.
    pub(super) server_file_name: Option<String>,
    /// One-shot latch for the "last modified date has been changed" prompt: asked at most once
    /// per run, then the download carries on. Runtime only.
    pub(super) source_change_asked: bool,
    /// Per-task seam failure counter: consecutive failures of the 64-byte resume-seam check,
    /// memory only. The first two rewind and retry; the third collapses the download to one
    /// connection (ADR-0077). Reset only by a restart from zero.
    pub(super) seam_failures: u32,
    /// Single-stream mode: once a seam mismatch has collapsed this job to one connection, every
    /// later pass of the same job stays on one connection. Memory only, never
    /// persisted, cleared by a restart from zero (ADR-0077).
    pub(super) single_stream: bool,
    /// The informational notice raised by a single-stream collapse, shown once by the client.
    /// Runtime only; it dies with the actor.
    pub(super) notice: Option<&'static str>,
    /// The job's shared rate meter (ADR-0079). The actor is the only writer: it samples the
    /// written-byte total it owns. The split floor and every other consumer read the figure
    /// without sampling, so there is one number and one source for it.
    pub(super) rate: Arc<crate::rate::RateMeter>,
    /// The plan as the store last saved it **after a successful part-file flush** (ADR-0098).
    /// A failed pass rolls the in-memory plan back to this, so the next resume starts from bytes
    /// the file really holds rather than from progress the disk never got.
    pub(super) durable_segments: Vec<StoredSegment>,
    /// Pre-resolved HLS media segment URLs supplied by the extension, when present.
    pub(super) segment_urls: Vec<String>,
    /// Per-segment `#EXTINF` durations (seconds) parallel to `segment_urls`.
    pub(super) segment_durations: Vec<f64>,
    /// Total playlist duration in seconds when known from `#EXTINF`.
    pub(super) hls_duration_secs: Option<f64>,
    /// Completed duration in seconds so far.
    pub(super) hls_downloaded_duration_secs: Option<f64>,
    /// Runtime estimated total bytes for an HLS stream with a known segment count.
    pub(super) hls_estimated_total: Option<u64>,
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn actor(
    engine: Engine,
    store: Store,
    job: StoredJob,
    headers: Vec<(String, String)>,
    progress: Option<crate::ProgressFn>,
    rx: mpsc::Receiver<Command>,
    stop: watch::Receiver<()>,
    snap_tx: watch::Sender<JobSnapshot>,
    trusted_source: bool,
    dialog_cap: Option<u64>,
    rate_meter: Arc<crate::rate::RateMeter>,
    segment_urls: Vec<String>,
    segment_durations: Vec<f64>,
) {
    let rate = job.speed_limit.unwrap_or(0);
    let job_limiter = SharedLimiter::new(rate, rate.saturating_mul(2));
    let durable_segments = job.segments.clone();
    let mut a = Actor {
        engine,
        store,
        job,
        headers,
        progress,
        rx,
        stop,
        snap_tx,
        joiners: Vec::new(),
        checkpoint_since: 0,
        job_limiter,
        trusted_source,
        dialog_cap,
        pending_relocate: None,
        server_file_name: None,
        source_change_asked: false,
        seam_failures: 0,
        single_stream: false,
        notice: None,
        rate: rate_meter,
        durable_segments,
        segment_urls,
        segment_durations,
        hls_duration_secs: None,
        hls_downloaded_duration_secs: None,
        hls_estimated_total: None,
    };
    a.publish();
    loop {
        if a.stopped() {
            break;
        }
        if a.job.state == JobState::Downloading {
            // Returns true only when the engine is shutting down.
            if a.run_download().await {
                break;
            }
            continue;
        }
        tokio::select! {
            _ = a.stop.changed() => break,
            cmd = a.rx.recv() => match cmd {
                Some(cmd) => a.handle(cmd).await,
                None => break,
            },
        }
    }
}

impl Actor {
    /// The lifecycle handle was dropped (engine shut down).
    pub(super) fn stopped(&self) -> bool {
        self.stop.has_changed().unwrap_or(true)
    }

    pub(super) async fn handle(&mut self, cmd: Command) {
        match cmd {
            Command::Pause(reply) => {
                if self.job.state == JobState::Downloading {
                    // I7: Paused is reported only after the committed checkpoint is durable.
                    let result = self.fsync_checkpoint().await;
                    self.set_state(JobState::Paused, None);
                    self.publish();
                    let _ = reply.send(result);
                } else if self.job.state == JobState::Queued {
                    self.set_state(JobState::Paused, None);
                    self.publish();
                    let _ = reply.send(Ok(()));
                } else {
                    let _ = reply.send(Ok(()));
                }
            }
            Command::Queue(reply) => {
                if matches!(
                    self.job.state,
                    JobState::Downloading | JobState::Probing | JobState::Verifying
                ) {
                    // Lossless teardown (I7): the checkpoint is durable before `Queued` is
                    // reported, so a demotion costs no downloaded bytes.
                    let _ = self.fsync_checkpoint().await;
                    self.set_state(JobState::Queued, None);
                    self.publish();
                } else if matches!(self.job.state, JobState::Paused | JobState::Failed(_)) {
                    self.set_state(JobState::Queued, None);
                    self.publish();
                }
                let _ = reply.send(Ok(()));
            }
            Command::Resume(reply) => {
                if matches!(
                    self.job.state,
                    JobState::Paused | JobState::Queued | JobState::Failed(_)
                ) {
                    if matches!(self.job.state, JobState::Failed(_)) {
                        self.job.state_detail = None;
                    }
                    // Decide the restart before replying, so the caller's next snapshot
                    // already shows any explanation (R5).
                    let result = self.ensure_part().await;
                    if result.is_ok() {
                        let detail = self.job.state_detail.clone();
                        self.set_state(JobState::Downloading, detail);
                        self.publish();
                    }
                    let _ = reply.send(result);
                } else {
                    let _ = reply.send(Ok(()));
                }
            }
            Command::Cancel(reply) => {
                if !matches!(self.job.state, JobState::Completed | JobState::Cancelled) {
                    self.set_state(JobState::Cancelled, None);
                    let _ = tokio::fs::remove_file(&self.job.part_path).await;
                    self.publish();
                    self.finish_all(Err(DownloadError::Io("cancelled".into())));
                }
                let _ = reply.send(Ok(()));
            }
            Command::RestartFromZero { restart, reply } => {
                if self.job.state != JobState::NeedsRestart {
                    let _ = reply.send(Ok(()));
                    return;
                }
                if restart {
                    // Show the "started from the beginning" announcement only on the corruption
                    // path; the resume and date questions do not (ADR-0078).
                    let was_corruption =
                        self.job.state_detail.as_deref() == Some(crate::RESTART_DETAIL_CORRUPTION);
                    let result = self.reset_segments().await;
                    if result.is_ok() {
                        // The server has just proved it ignores Range: the restarted pass is one
                        // plain stream, and the next run re-derives the fact (ADR-0059). A
                        // deliberate restart also clears the corruption counter.
                        self.job.accepts_ranges = Some(false);
                        self.job.state_detail = None;
                        self.seam_failures = 0;
                        self.single_stream = false;
                        self.notice = was_corruption.then_some(crate::NOTICE_FROM_BEGINNING);
                        self.set_state(JobState::Downloading, None);
                        self.publish();
                    }
                    let _ = reply.send(result);
                } else {
                    // Keep the bytes and pause on No, so the user can retry (the prompt comes
                    // back) or cancel without a second error dialog.
                    self.set_state(JobState::Paused, None);
                    self.publish();
                    let _ = reply.send(Ok(()));
                }
            }
            Command::RestartCompleted(reply) => {
                let res = self.restart_completed().await;
                let _ = reply.send(res);
            }
            Command::Join(reply) => {
                if self.job.state == JobState::Completed {
                    let _ = reply.send(Ok(self.completed()));
                } else if matches!(
                    self.job.state,
                    JobState::Cancelled | JobState::Failed(_) | JobState::NeedsRestart
                ) {
                    let _ = reply.send(Err(DownloadError::Io("job did not complete".into())));
                } else {
                    self.joiners.push(reply);
                }
            }
            Command::Refresh(req, reply) => {
                let res = self.apply_refresh(req).await;
                let _ = reply.send(res);
            }
            Command::Adopt(req, reply) => {
                let res = self.adopt_idle(req).await;
                let _ = reply.send(res);
            }
            Command::SetSpeedLimit(bytes_per_sec, reply) => {
                // The limiter is shared with any worker already running, so the change bites
                // immediately; the job row is updated so it survives a restart (ADR-0015).
                self.job_limiter.set_rate(bytes_per_sec);
                let limit = (bytes_per_sec > 0).then_some(bytes_per_sec);
                self.job.speed_limit = limit;
                let res = self.store.set_speed_limit(&self.job.id, limit);
                self.publish();
                let _ = reply.send(res);
            }
        }
    }

    /// Plan 4.5 checkpoint ordering (I2): flush file data first, then commit progress.
    pub(super) async fn checkpoint(&mut self, file: &tokio::fs::File) -> Result<(), DownloadError> {
        file.sync_all().await.map_err(DownloadError::from_io)?;
        self.store_plan(self.job.segments.clone())?;
        self.checkpoint_since = 0;
        Ok(())
    }

    /// Saves `stored` as the job's plan and makes it the rollback point (ADR-0098). Call this
    /// only after a successful part-file flush, or with a plan whose progress is zero: the
    /// in-memory plan may be ahead of the disk, and a failed pass rolls back to what was saved
    /// here.
    pub(super) fn store_plan(&mut self, stored: Vec<StoredSegment>) -> Result<(), DownloadError> {
        self.store.checkpoint(&self.job.id, stored.clone())?;
        self.durable_segments = stored;
        Ok(())
    }

    /// Checkpoint by reopening the part file. Used by pause, which runs outside the stream
    /// loop and so has no open handle.
    pub(super) async fn fsync_checkpoint(&mut self) -> Result<(), DownloadError> {
        if let Ok(file) = tokio::fs::OpenOptions::new()
            .write(true)
            .open(&self.job.part_path)
            .await
        {
            self.checkpoint(&file).await
        } else {
            self.store
                .checkpoint(&self.job.id, self.job.segments.clone())
        }
    }

    pub(super) fn is_complete(&self) -> bool {
        match self.job.total_len {
            Some(t) => self.downloaded() == t,
            None => false,
        }
    }

    pub(super) fn downloaded(&self) -> u64 {
        self.job.segments.iter().map(|s| s.done).sum()
    }

    pub(super) async fn fail(&mut self, e: DownloadError) {
        tracing::error!("Job {} FAILED: {e}", self.job.id);
        // ADR-0098: progress the file does not back is not progress. A failed pass rolls the
        // plan back to the last checkpoint saved after a successful flush, so a resume can never
        // start from a byte the disk never got. The bytes on disk stay; the next pass overwrites
        // them from the durable point.
        if self.job.segments != self.durable_segments {
            tracing::warn!(
                job_id = %self.job.id,
                was = self.job.segments.iter().map(|s| s.done).sum::<u64>(),
                durable = self.durable_segments.iter().map(|s| s.done).sum::<u64>(),
                "rolling the plan back to the last flushed checkpoint"
            );
            self.job.segments = self.durable_segments.clone();
        }
        for c in &mut self.job.connections {
            if c.state != ConnectionState::Completed {
                c.state = ConnectionState::Disconnected;
            }
        }
        let kind = fail_kind_for(&e);
        self.job.state = JobState::Failed(kind);
        self.job.state_detail = Some(e.to_string());
        self.set_state(self.job.state, self.job.state_detail.clone());
        self.publish();
        self.finish_all(Err(e));
    }

    /// Fallback option for a completed row whose published file is gone: same task, same source,
    /// same declared size, from byte 0. It ends Paused so the caller's normal queue starts it,
    /// and the state write clears the completion time (ADR-0102).
    pub(super) async fn restart_completed(&mut self) -> Result<(), DownloadError> {
        if self.job.state != JobState::Completed {
            return Ok(());
        }
        self.job.completed_at = None;
        self.job.started_at = None;
        self.job.state_detail = None;
        self.seam_failures = 0;
        self.single_stream = false;
        self.notice = None;
        self.reset_segments().await?;
        self.set_state(JobState::Paused, None);
        self.publish();
        Ok(())
    }

    pub(super) fn set_state(&mut self, state: JobState, detail: Option<String>) {
        tracing::info!(
            "Job {} state -> {:?} (detail: {:?})",
            self.job.id,
            state,
            detail
        );
        if matches!(state, JobState::Downloading | JobState::Probing) {
            let at = now();
            self.job.last_activated = at;
            if state == JobState::Downloading && self.job.started_at.is_none() {
                self.job.started_at = Some(at);
            }
            let _ =
                self.store
                    .set_activity(&self.job.id, self.job.last_activated, self.job.started_at);
        }
        self.job.state = state;
        self.job.state_detail = detail.clone();
        let _ = self
            .store
            .set_state(&self.job.id, state, detail, self.job.completed_at);
    }

    pub(super) fn completed(&self) -> Completed {
        Completed {
            path: self.job.dest_dir.join(&self.job.file_name),
            file_name: self.job.file_name.clone(),
            size: self.downloaded(),
        }
    }

    /// The measured figure for the state the job is in: zero when the transfer cannot move,
    /// otherwise the written-byte average. Deliberately uncapped by the speed limit so the meter
    /// reports measured throughput (ADR-0118).
    fn observed_speed(&self) -> u64 {
        if !self.job.state.reports_speed() {
            return 0;
        }
        self.rate.read(self.downloaded())
    }

    pub(super) fn publish(&self) {
        let mut snapshot = self.job.snapshot();
        snapshot.estimated_total = self.hls_estimated_total;
        snapshot.duration_secs = self.hls_duration_secs;
        snapshot.downloaded_duration_secs = self.hls_downloaded_duration_secs;
        snapshot.speed = self.observed_speed();
        snapshot.server_file_name = self.server_file_name.clone();
        snapshot.notice = self.notice.map(str::to_string);
        let _ = self.snap_tx.send(snapshot);
        // Wake the host's change feed now, not at its next tick (ADR-0032).
        self.engine.note_published();
    }

    pub(super) fn finish_all(&mut self, result: Result<Completed, DownloadError>) {
        for tx in self.joiners.drain(..) {
            let _ = tx.send(result.clone());
        }
    }
}

/// Segment table for a fresh or restarted job. Unknown length gets one open-ended segment
/// that is recorded as `[0, 0]` with `done` counting bytes.
pub(super) fn initial_segments(total: Option<u64>) -> Vec<StoredSegment> {
    match total {
        Some(0) => Vec::new(),
        Some(t) => vec![StoredSegment::from_row(0, t - 1, 0)],
        None => vec![StoredSegment::from_row(0, 0, 0)],
    }
}

pub(super) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

#[cfg(test)]
mod failure_classification_tests {
    //! B10 (classification half, ADR-0018 decision 7). `fail_kind_for` is total on purpose, so
    //! this test also pins the existing mapping: a new `DownloadError` variant must be classified
    //! deliberately, never silently read as `Io`.
    use super::*;

    #[test]
    fn every_failure_kind_is_classified() {
        assert_eq!(
            fail_kind_for(&DownloadError::DiskFull("no space".into())),
            FailKind::Disk,
            "a full volume must be its own kind, which is what the UI explains"
        );
        assert_eq!(
            fail_kind_for(&DownloadError::Network("reset".into())),
            FailKind::Network
        );
        assert_eq!(
            fail_kind_for(&DownloadError::Http(503)),
            FailKind::Http(503)
        );
        assert_eq!(
            fail_kind_for(&DownloadError::ChecksumMismatch {
                expected: "a".into(),
                computed: "b".into(),
            }),
            FailKind::ChecksumMismatch
        );
        assert_eq!(
            fail_kind_for(&DownloadError::RefreshRejected("changed".into())),
            FailKind::SourceChanged
        );
        assert_eq!(
            fail_kind_for(&DownloadError::NothingToResume("file.bin".into())),
            FailKind::Io,
            "an add-time error only reaches the client as text"
        );
    }
}
