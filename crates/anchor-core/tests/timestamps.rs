//! Job timestamps: last try date and the completion window's duration.
//!
//! A paused job has not started, so `started_at` is absent and `last_activated` matches
//! `created_at`. Resuming records both, and completion records `completed_at`.

mod common;

use anchor_core::{DownloadRequest, JobState};
use anchor_testkit::{ChaosServer, MIB};
use common::{engine, wait_terminal};

#[tokio::test]
async fn timestamps_follow_pause_resume_and_completion() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("timestamps.bin").size(MIB).seed(71).build();
    let dest = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let engine = engine(data.path()).await;

    let job = engine
        .enqueue(DownloadRequest::new(res.url(), dest.path()).paused(true))
        .await
        .unwrap();

    let paused = job.snapshot().await.unwrap();
    assert_eq!(paused.state, JobState::Paused);
    assert!(paused.created_at > 0, "creation time is recorded");
    assert_eq!(
        paused.last_activated, paused.created_at,
        "an added-but-never-started job is activated when it is created"
    );
    assert_eq!(paused.started_at, None, "nothing has started yet");
    assert_eq!(paused.completed_at, None, "nothing has completed yet");

    job.resume().await.unwrap();
    let done = wait_terminal(&job).await;
    assert_eq!(done.state, JobState::Completed);

    let started_at = done.started_at.expect("resume records the first start");
    let completed_at = done.completed_at.expect("completion records its time");
    assert!(started_at >= paused.created_at, "time must move forward");
    assert!(completed_at >= started_at, "completion follows the start");
    assert!(
        done.last_activated >= started_at,
        "the last activation is at least the start"
    );
}
