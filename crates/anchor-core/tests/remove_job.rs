//! Tests for removing jobs from memory, SQLite, and disk.

mod common;

use anchor_core::{DownloadRequest, Engine, JobState};
use anchor_testkit::{ChaosServer, MIB};
use common::{config, engine, wait_for_state};

#[tokio::test]
async fn remove_completed_job_without_deleting_file() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("keep.bin").size(MIB).build();

    let dest = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine(data.path()).await;

    let req = DownloadRequest::new(res.url(), dest.path());
    let handle = eng.enqueue(req).await.unwrap();
    let comp = handle.join().await.unwrap();
    assert!(comp.path.exists());

    let job_id = handle.id().to_string();
    assert_eq!(eng.snapshot().await.unwrap().len(), 1);

    // Remove job, delete_file = false
    eng.remove(&job_id, false).await.unwrap();

    // Verify removed from engine memory
    assert!(eng.snapshot().await.unwrap().is_empty());
    // File must still exist
    assert!(
        comp.path.exists(),
        "file should be kept when delete_file is false"
    );

    // Reopen engine to verify persistence was deleted from SQLite
    let eng2 = Engine::open(config(), data.path()).await.unwrap();
    assert!(
        eng2.snapshot().await.unwrap().is_empty(),
        "job must be deleted from SQLite"
    );
}

#[tokio::test]
async fn remove_completed_job_with_deleting_file() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("delete.bin").size(MIB).build();

    let dest = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine(data.path()).await;

    let req = DownloadRequest::new(res.url(), dest.path());
    let handle = eng.enqueue(req).await.unwrap();
    let comp = handle.join().await.unwrap();
    assert!(comp.path.exists());

    let job_id = handle.id().to_string();

    // Remove job, delete_file = true
    eng.remove(&job_id, true).await.unwrap();

    // Verify removed from engine memory
    assert!(eng.snapshot().await.unwrap().is_empty());
    // File must be deleted
    assert!(
        !comp.path.exists(),
        "file must be deleted from disk when delete_file is true"
    );

    // Reopen engine to verify persistence was deleted from SQLite
    let eng2 = Engine::open(config(), data.path()).await.unwrap();
    assert!(
        eng2.snapshot().await.unwrap().is_empty(),
        "job must be deleted from SQLite"
    );
}

#[tokio::test]
async fn remove_completed_job_with_unicode_path_deletes_only_that_file() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("report.bin").size(MIB).build();

    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("تحميلاتي 2026");
    std::fs::create_dir(&dir).unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine(data.path()).await;

    let sibling = dir.join("لا تحذفني.txt");
    std::fs::write(&sibling, b"keep").unwrap();
    let subdir = dir.join("مجلد آخر");
    std::fs::create_dir(&subdir).unwrap();

    let file_name = "تقرير نهائي 2026.bin";
    let req = DownloadRequest::new(res.url(), dir.as_path()).with_file_name(file_name);
    let handle = eng.enqueue(req).await.unwrap();
    let comp = handle.join().await.unwrap();
    assert!(comp.path.exists());
    assert_eq!(
        comp.path.file_name().unwrap().to_string_lossy(),
        file_name,
        "the sanitizer must keep spaces and Arabic letters"
    );
    assert_eq!(
        comp.path.parent(),
        Some(dir.as_path()),
        "the output must stay inside the destination directory"
    );

    let job_id = handle.id().to_string();
    eng.remove(&job_id, true).await.unwrap();

    assert!(!comp.path.exists(), "the downloaded file must be removed");
    assert!(sibling.exists(), "an unrelated file must survive");
    assert!(subdir.exists(), "a directory must never be removed");
    assert!(dir.exists(), "the destination directory must survive");
}

#[tokio::test]
async fn remove_paused_job_cleans_part_file() {
    let srv = ChaosServer::start().await.unwrap();
    // Throttled: a 4 MiB loopback download can finish inside one 10 ms snapshot poll, so
    // the pause needs a window wide enough to be deterministic. A fixed sleep here used
    // to race the download (macOS CI, 2026-10-17) instead of synchronising with it.
    let res = srv
        .file("paused.bin")
        .size(4 * MIB)
        .per_conn_rate(MIB)
        .build();

    let dest = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine(data.path()).await;

    let req = DownloadRequest::new(res.url(), dest.path());
    let handle = eng.enqueue(req).await.unwrap();

    // `Command::Pause` is honoured from `Downloading` (job.rs), so wait for that state
    // rather than sleeping at it, and insist on both it and the resulting `Paused`: a
    // dropped pause used to surface 30 s later as a missing part file instead.
    let running = wait_for_state(&handle, JobState::Downloading).await;
    assert_eq!(
        running.state,
        JobState::Downloading,
        "job must reach Downloading before it can be paused"
    );

    handle.pause().await.unwrap();
    let paused = wait_for_state(&handle, JobState::Paused).await;
    assert_eq!(
        paused.state,
        JobState::Paused,
        "pause must take effect, not be dropped"
    );

    let part_path = paused.part_path.unwrap();
    assert!(part_path.exists());

    let job_id = handle.id().to_string();

    // Remove job with delete_file = true
    eng.remove(&job_id, true).await.unwrap();

    assert!(eng.snapshot().await.unwrap().is_empty());
    assert!(!part_path.exists(), "part file must be removed");

    let eng2 = Engine::open(config(), data.path()).await.unwrap();
    assert!(eng2.snapshot().await.unwrap().is_empty());
}
