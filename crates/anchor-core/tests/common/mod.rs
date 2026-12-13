//! Shared helpers for the M2 scenario tests (plan section 9.4, R-series).
//!
//! Every test here drives the engine only through its public API and a `ChaosServer`, so a
//! green run is evidence about behaviour rather than about internals.

#![allow(dead_code)] // each test binary uses a subset of these helpers

use std::path::Path;
use std::time::Duration;

use anchor_core::{
    DownloadRequest, Engine, EngineConfig, JobHandle, JobSnapshot, JobState, Progress,
};
use anchor_testkit::KIB;

/// Upper bound for any wait in an M2 test. Reaching one is a failure, never a pass: a job
/// that cannot make progress must be reported, not waited on forever.
pub const TIMEOUT: Duration = Duration::from_secs(30);

/// Small checkpoints so tests reach a durable state quickly. Production defaults stay at
/// 8 MiB / 2 s (plan 4.5).
pub fn config() -> EngineConfig {
    EngineConfig {
        retry_backoff: Duration::ZERO,
        max_retries: 2,
        checkpoint_bytes: 256 * KIB,
        checkpoint_interval: Duration::from_millis(50),
        max_conns: 1,
        ..EngineConfig::default()
    }
}

/// Opens the persistent engine in `data_dir`. Every M2 test goes through this constructor:
/// pause, resume and crash recovery are only meaningful once the job table is durable.
pub async fn engine(data_dir: &Path) -> Engine {
    Engine::open(config(), data_dir)
        .await
        .expect("Engine::open must succeed")
}

/// All entries in `dir`, sorted. Used to prove what was (and was not) published.
pub fn listing(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()))
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

/// The single `.anchor` part file in `dir`, if there is exactly one.
pub fn part_file(dir: &Path) -> std::path::PathBuf {
    let parts: Vec<_> = listing(dir)
        .into_iter()
        .filter(|n| n.ends_with(".anchor"))
        .collect();
    assert_eq!(parts.len(), 1, "expected one part file, found {parts:?}");
    dir.join(&parts[0])
}

/// Progress reported by a running job, watched without polling (`tokio::sync::watch`).
pub struct Watcher {
    rx: tokio::sync::watch::Receiver<(u64, Option<u64>)>,
}

/// Attaches a progress observer to `req`.
pub fn watched(req: DownloadRequest) -> (DownloadRequest, Watcher) {
    let (tx, rx) = tokio::sync::watch::channel((0u64, None::<u64>));
    let req = req.on_progress(move |p: Progress| {
        let _ = tx.send((p.downloaded, p.total));
    });
    (req, Watcher { rx })
}

impl Watcher {
    /// Wait until the job has reported at least `target` bytes. Returns `false` on timeout.
    pub async fn reached(&mut self, target: u64) -> bool {
        let deadline = tokio::time::Instant::now() + TIMEOUT;
        loop {
            if self.rx.borrow().0 >= target {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            // The sender is dropped when the job ends; a closed channel is not a timeout.
            if tokio::select! {
                biased;
                changed = self.rx.changed() => changed.is_err(),
                _ = tokio::time::sleep_until(deadline) => true,
            } {
                return self.rx.borrow().0 >= target;
            }
        }
    }

    /// Last reported byte count.
    pub fn downloaded(&self) -> u64 {
        self.rx.borrow().0
    }
}

/// Waits until `done` accepts the snapshot, or the deadline passes and the last snapshot is
/// returned for the caller to assert on. `tokio::time::sleep` here polls the same
/// `watch`-backed snapshot the UI reads; the bound is what keeps a hang a failure.
pub async fn wait_for(job: &JobHandle, done: impl Fn(&JobSnapshot) -> bool) -> JobSnapshot {
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    loop {
        let snap = job.snapshot().await.expect("snapshot must be readable");
        if done(&snap) {
            return snap;
        }
        if tokio::time::Instant::now() >= deadline {
            return snap;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Waits for a state the job cannot leave by itself.
pub async fn wait_for_state(job: &JobHandle, want: JobState) -> JobSnapshot {
    wait_for(job, |s| s.state == want).await
}

/// Waits for any terminal state.
pub async fn wait_terminal(job: &JobHandle) -> JobSnapshot {
    wait_for(job, |s| {
        matches!(
            s.state,
            JobState::Completed
                | JobState::Cancelled
                | JobState::Failed(_)
                | JobState::NeedsRestart
        )
    })
    .await
}
