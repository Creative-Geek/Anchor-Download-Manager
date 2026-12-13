//! Restarting a completed download: a completed row whose published file is gone resumes from 0
//! in place (ADR-0102). The row, the source and the declared size stay; only the progress resets.

mod common;

use anchor_core::{DownloadRequest, JobState};
use anchor_testkit::{ChaosServer, KIB, verify_file};

const SEED: u64 = 97;
const SIZE: u64 = 256 * KIB;

async fn completed_job(
    dir: &std::path::Path,
    data: &std::path::Path,
) -> (
    ChaosServer,
    anchor_core::Engine,
    anchor_core::JobHandle,
    String,
) {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("gone.bin").size(SIZE).seed(SEED).build();
    let eng = common::engine(data).await;
    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir))
        .await
        .unwrap();
    let done = common::wait_terminal(&job).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    let id = job.id().to_string();
    (srv, eng, job, id)
}

#[tokio::test]
async fn a_completed_job_whose_file_is_gone_restarts_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (_srv, eng, job, id) = completed_job(dir.path(), data.path()).await;
    let path = dir.path().join("gone.bin");
    std::fs::remove_file(&path).unwrap();

    eng.resume_job(&id).await.unwrap();
    let done = common::wait_terminal(&job).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    assert_eq!(done.id, id, "the same row restarts; no second entry");
    assert_eq!(done.file_name, "gone.bin", "the same name is republished");
    verify_file(&path, SEED, SIZE).unwrap();
}

#[tokio::test]
async fn a_same_named_stranger_is_left_alone_and_the_restart_bumps() {
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (_srv, eng, job, id) = completed_job(dir.path(), data.path()).await;
    let path = dir.path().join("gone.bin");
    std::fs::remove_file(&path).unwrap();
    let stranger = vec![0x5Au8; (SIZE + 4096) as usize];
    std::fs::write(&path, &stranger).unwrap();

    eng.resume_job(&id).await.unwrap();
    let done = common::wait_terminal(&job).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    assert_eq!(
        done.file_name, "gone_2.bin",
        "the restart publishes under the next free name: {done:?}"
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        stranger,
        "the stranger is untouched"
    );
    verify_file(&dir.path().join("gone_2.bin"), SEED, SIZE).unwrap();
}

#[tokio::test]
async fn a_completed_job_with_its_file_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (_srv, eng, job, id) = completed_job(dir.path(), data.path()).await;

    eng.resume_job(&id).await.unwrap();
    let after = job.snapshot().await.unwrap();
    assert_eq!(after.state, JobState::Completed, "{after:?}");
    assert_eq!(after.downloaded, SIZE);
    verify_file(&dir.path().join("gone.bin"), SEED, SIZE).unwrap();
}
