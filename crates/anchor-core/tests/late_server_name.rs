//! Late server-name confirmation prompt, engine half: a job that
//! started under the URL's name reports the `Content-Disposition` name the first response sent,
//! and an adopt applied while it runs publishes the server's name without restarting it.

use anchor_core::{AdoptRequest, DownloadRequest, JobSnapshot, JobState};
use anchor_testkit::{ChaosServer, KIB, MIB, verify_file};

mod common;

const SEED: u64 = 41;

#[tokio::test]
async fn late_server_name_is_reported_then_adopted_without_a_restart() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 2 * MIB;
    let res = srv
        .file("gen")
        .size(size)
        .seed(SEED)
        .per_conn_rate(256 * KIB)
        .content_disposition("attachment; filename=\"report.docx\"")
        .build();
    let data = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let engine = common::engine(data.path()).await;

    let job = engine
        .enqueue(DownloadRequest::new(res.url(), dir.path()).with_file_name("gen"))
        .await
        .unwrap();

    let snap = common::wait_for(&job, |s| s.server_file_name.is_some()).await;
    assert_eq!(
        snap.server_file_name.as_deref(),
        Some("report.docx"),
        "the server's name is reported while the job runs"
    );
    assert_eq!(
        snap.file_name, "gen",
        "the running job keeps its name until asked"
    );

    job.adopt(AdoptRequest::new(dir.path(), "report.docx"))
        .await
        .unwrap();
    let done = common::wait_terminal(&job).await;
    assert_eq!(done.state, JobState::Completed);
    assert_eq!(done.file_name, "report.docx");
    assert_eq!(
        done.dest_dir.join(&done.file_name),
        dir.path().join("report.docx")
    );
    verify_file(&dir.path().join("report.docx"), SEED, size).unwrap();
}

#[tokio::test]
async fn a_matching_disposition_name_asks_nothing() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("same.bin")
        .size(256 * KIB)
        .seed(SEED)
        .content_disposition("attachment; filename=\"same.bin\"")
        .build();
    let data = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let engine = common::engine(data.path()).await;

    let job = engine
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    let snap: JobSnapshot = common::wait_terminal(&job).await;
    assert_eq!(snap.state, JobState::Completed);
    assert_eq!(snap.server_file_name, None);
}
