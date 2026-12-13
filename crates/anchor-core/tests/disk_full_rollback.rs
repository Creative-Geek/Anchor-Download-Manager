//! ADR-0098: a pass that ends because the volume filled must leave the plan at the last
//! checkpoint the file actually backs, so the next resume starts from real bytes.
//!
//! The failure is injected at a write offset (the `writer_disk_full` failpoint), which is the
//! one thing a portable test cannot create with a real full volume.
#![cfg(feature = "failpoints")]

mod common;

use anchor_core::{DownloadRequest, Engine, EngineConfig, FailKind, JobState};
use anchor_testkit::{ChaosServer, MIB, verify_file};

const SEED: u64 = 91;

#[tokio::test]
async fn a_disk_full_failure_rolls_the_plan_back_to_the_last_flush() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 16 * MIB;
    let res = srv
        .file("full.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(8 * MIB)
        .build();

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let cfg = EngineConfig {
        max_conns: 1,
        ..common::config()
    };
    let eng = Engine::open(cfg.clone(), data.path()).await.unwrap();

    // Fail the first write at or past 4 MiB, as a full volume would.
    fail::cfg("writer_disk_full", "return").unwrap();
    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    let failed = common::wait_for(&job, |s| s.state == JobState::Failed(FailKind::Disk)).await;
    fail::remove("writer_disk_full");

    let job_id = job.id().to_string();
    assert!(
        failed.downloaded >= 3 * MIB,
        "the failpoint must fire after real progress: {failed:?}"
    );
    assert!(
        failed.downloaded < size,
        "the job must stop before the end: {failed:?}"
    );

    // What the failed actor reports must equal what a process restart loads from the store:
    // the last flushed checkpoint, not the writes in flight when the volume filled.
    drop(job);
    drop(eng);
    let eng = Engine::open(cfg, data.path()).await.unwrap();
    let job = eng.job(&job_id).await.unwrap();
    let reopened = job.snapshot().await.unwrap();
    assert!(
        matches!(reopened.state, JobState::Failed(_)),
        "the failure survives a restart: {reopened:?}"
    );
    assert_eq!(
        reopened.downloaded, failed.downloaded,
        "a failed pass must not leave progress the file does not back"
    );

    job.resume().await.unwrap();
    let done = common::wait_terminal(&job).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    verify_file(&dir.path().join("full.bin"), SEED, size).unwrap();
}
