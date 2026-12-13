//! G18: a changed `Last-Modified` is caught on the reply and asks before going on.
//!
//! Stores the first reply's value once and compares every later reply against it; a difference
//! raises the changed-date prompt ("The file last modified date has been changed on the server.
//! Would you like to download this file from the beginning?"), at most once per run, and skips
//! URLs that carry a query string.
//! query string. Anchor does the same from a piece's reply, with no request of its own (ADR-0070).

mod common;

use anchor_core::{DownloadRequest, Engine, EngineConfig, JobState, Probe};
use anchor_testkit::{ChaosServer, KIB, verify_file};

const SEED: u64 = 73;
const OLD: &str = "Tue, 20 Oct 2015 07:28:00 GMT";
const NEW: &str = "Wed, 21 Oct 2015 07:28:00 GMT";

/// What a browser handoff carries: a name and nothing else, so the transfer opens with a plain
/// `GET` and the first reply is what teaches the job its `Last-Modified`.
fn thin_facts(url: &str, name: &str) -> Probe {
    Probe {
        url: url::Url::parse(url).unwrap(),
        total: None,
        ranges_honoured: false,
        content_disposition: Some(format!("attachment; filename=\"{name}\"")),
        content_type: Some("application/octet-stream".into()),
        etag: None,
        last_modified: None,
    }
}

/// The first reply says `OLD`, the next replies say `NEW`: the job must stop and ask, not stitch
/// two versions into one file.
#[tokio::test]
async fn a_changed_last_modified_asks_before_going_further() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * 1024 * KIB;
    let res = srv
        .file("changed.bin")
        .size(size)
        .seed(SEED)
        .last_modified(OLD)
        .last_modified_after(1, NEW)
        .per_conn_rate(2 * 1024 * KIB)
        .build();
    let data = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let cfg = EngineConfig {
        max_conns: 2,
        ..common::config()
    };
    let eng = Engine::open(cfg, data.path()).await.unwrap();

    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dest.path())
                .with_file_name("changed.bin")
                .with_probe(thin_facts(res.url(), "changed.bin")),
        )
        .await
        .unwrap();

    let done = common::wait_terminal(&job).await;
    assert_eq!(
        done.state,
        JobState::NeedsRestart,
        "a changed Last-Modified must ask the from-the-beginning question: {done:?}"
    );
    assert_eq!(
        done.restart_reason(),
        Some("last_modified"),
        "the box must carry the changed-file wording, not the resume one"
    );
    assert!(
        !dest.path().join("changed.bin").exists(),
        "a job waiting for the answer publishes nothing"
    );
}

/// The same value on every reply is not a change: the download runs to the end untouched.
#[tokio::test]
async fn an_unchanged_last_modified_downloads_normally() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 2 * 1024 * KIB;
    let res = srv
        .file("steady.bin")
        .size(size)
        .seed(SEED)
        .last_modified(OLD)
        .build();
    let data = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let cfg = EngineConfig {
        max_conns: 2,
        ..common::config()
    };
    let eng = Engine::open(cfg, data.path()).await.unwrap();

    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dest.path())
                .with_file_name("steady.bin")
                .with_probe(thin_facts(res.url(), "steady.bin")),
        )
        .await
        .unwrap();

    let done = common::wait_terminal(&job).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    verify_file(&dest.path().join("steady.bin"), SEED, size).unwrap();
}

/// Skip the comparison for a URL that carries a query string, so a signed link whose reply
/// changes is not stopped; the bytes still have to verify.
#[tokio::test]
async fn a_query_string_skips_the_comparison() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 2 * 1024 * KIB;
    let res = srv
        .file("signed.bin")
        .size(size)
        .seed(SEED)
        .last_modified(OLD)
        .last_modified_after(1, NEW)
        .build();
    let url = format!("{}?token=abc", res.url());
    let data = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let cfg = EngineConfig {
        max_conns: 2,
        ..common::config()
    };
    let eng = Engine::open(cfg, data.path()).await.unwrap();

    let job = eng
        .enqueue(
            DownloadRequest::new(&url, dest.path())
                .with_file_name("signed.bin")
                .with_probe(thin_facts(&url, "signed.bin")),
        )
        .await
        .unwrap();

    let done = common::wait_terminal(&job).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    verify_file(&dest.path().join("signed.bin"), SEED, size).unwrap();
}

/// The question is asked once per run: answering No and resuming carries on,
/// and the next reply that disagrees does not ask again.
#[tokio::test]
async fn the_question_is_asked_once_per_run() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 2 * 1024 * KIB;
    let res = srv
        .file("once.bin")
        .size(size)
        .seed(SEED)
        .last_modified(OLD)
        .last_modified_after(1, NEW)
        .per_conn_rate(2 * 1024 * KIB)
        .build();
    let data = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let cfg = EngineConfig {
        max_conns: 2,
        ..common::config()
    };
    let eng = Engine::open(cfg, data.path()).await.unwrap();

    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dest.path())
                .with_file_name("once.bin")
                .with_probe(thin_facts(res.url(), "once.bin")),
        )
        .await
        .unwrap();

    let done = common::wait_terminal(&job).await;
    assert_eq!(done.state, JobState::NeedsRestart, "{done:?}");

    // No: keep the bytes and pause.
    job.restart_from_zero(false).await.unwrap();
    let paused = common::wait_for_state(&job, JobState::Paused).await;
    assert_eq!(
        paused.state,
        JobState::Paused,
        "No leaves the job paused with its bytes"
    );

    job.resume().await.unwrap();
    let done = common::wait_terminal(&job).await;
    assert_eq!(
        done.state,
        JobState::Completed,
        "the second mismatch must not ask again: {done:?}"
    );
    verify_file(&dest.path().join("once.bin"), SEED, size).unwrap();
}
