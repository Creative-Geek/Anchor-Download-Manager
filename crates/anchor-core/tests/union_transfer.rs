//! The one transfer loop (ADR-0058): a body whose total the server never declares.
//!
//! The transfer runs as one open-ended worker, stops at the body's clean end, and adopts the
//! bytes written as the file's total. This is the union's replacement for the single-stream
//! loop's silent `publish_final` with `total = None`.

mod common;

use anchor_core::{DownloadRequest, Engine, EngineConfig, JobState, Probe};
use anchor_testkit::{ChaosServer, verify_file};

const SEED: u64 = 44;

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

#[tokio::test]
async fn an_undeclared_total_is_adopted_when_the_body_ends() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 2 * 1024 * 1024 + 5;
    let res = srv
        .file("chunked-union.bin")
        .size(size)
        .seed(SEED)
        .unknown_length()
        .build();

    let data = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let eng = common::engine(data.path()).await;
    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dir.path())
                .with_file_name("chunked-union.bin")
                .with_probe(thin_facts(res.url(), "chunked-union.bin")),
        )
        .await
        .unwrap();

    let done = common::wait_terminal(&job).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    assert_eq!(done.downloaded, size);
    assert_eq!(
        done.total,
        Some(size),
        "the clean end of an open-ended body is the file's total"
    );
    verify_file(&dir.path().join("chunked-union.bin"), SEED, size).unwrap();
}

/// A file that grew after it was planned is fetched to its new end. The add is trusted and
/// planned, so no first response is read and the plan holds the size the probe recorded; the
/// pieces' own replies are what declare the larger total. Before ADR-0065 the plan completed at
/// the old length and the job published a truncated file as Complete.
#[tokio::test]
async fn a_file_that_grew_past_the_plan_is_fetched_to_its_new_end() {
    let srv = ChaosServer::start().await.unwrap();
    let planned = 2 * 1024 * 1024;
    let grown = 3 * 1024 * 1024;
    let res = srv
        .file("grown.bin")
        .size(grown)
        .seed(SEED)
        .per_conn_rate(4 * 1024 * 1024)
        .build();

    let data = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cfg = EngineConfig {
        max_conns: 4,
        ..common::config()
    };
    let eng = Engine::open(cfg, data.path()).await.unwrap();

    let facts = Probe {
        url: url::Url::parse(res.url()).unwrap(),
        total: Some(planned),
        ranges_honoured: true,
        content_disposition: Some("attachment; filename=\"grown.bin\"".into()),
        content_type: Some("application/octet-stream".into()),
        etag: None,
        last_modified: None,
    };
    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dir.path())
                .with_file_name("grown.bin")
                .with_probe(facts),
        )
        .await
        .unwrap();

    let done = common::wait_terminal(&job).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    assert_eq!(
        done.total,
        Some(grown),
        "a piece's reply moves the total instead of the plan finishing at the old length: {done:?}"
    );
    assert_eq!(done.downloaded, grown);
    verify_file(&dir.path().join("grown.bin"), SEED, grown).unwrap();
}
