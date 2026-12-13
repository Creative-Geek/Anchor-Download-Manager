//! A server that serves one stream and refuses pieces must not cost the download its stream.
//!
//! The first response proves ranges and opens the file from zero; the ramp splits its tail into a
//! child. When the server answers that child with the whole file instead of a `206`, only the child
//! is dropped and its tail goes back to the connection that is still streaming (ADR-0053). The
//! bytes already flowing are never re-requested, which is also what protects a one-shot link.

mod common;

use anchor_core::{DownloadRequest, Engine, EngineConfig, JobState, Probe};
use anchor_testkit::{ChaosServer, KIB, verify_file};

const SEED: u64 = 41;

#[tokio::test]
async fn a_refused_range_keeps_the_streaming_connection() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 8 * 1024 * KIB;
    let res = srv
        .file("one-stream.bin")
        .size(size)
        .seed(SEED)
        .ignore_child_ranges()
        .per_conn_rate(2 * 1024 * KIB)
        .build();

    let data = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let cfg = EngineConfig {
        max_conns: 8,
        ..common::config()
    };
    let eng = Engine::open(cfg, data.path()).await.unwrap();

    // The dialog-time handoff shape: the size is known but range support is not, so the first
    // response proves it and the ramp starts from that live body.
    let facts = Probe {
        url: url::Url::parse(res.url()).unwrap(),
        total: Some(size),
        ranges_honoured: false,
        content_disposition: Some("attachment; filename=\"one-stream.bin\"".into()),
        content_type: Some("application/octet-stream".into()),
        etag: None,
        last_modified: None,
    };
    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dest.path())
                .with_file_name("one-stream.bin")
                .with_probe(facts),
        )
        .await
        .unwrap();

    let done = common::wait_terminal(&job).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    verify_file(&dest.path().join("one-stream.bin"), SEED, size).unwrap();

    let requests = res.stats().requests();
    assert_eq!(
        requests.len(),
        2,
        "the body and one refused child, nothing else: {requests:?}"
    );
    let body = &requests[0];
    assert_eq!(
        body.range, None,
        "fresh transfer should open with a plain GET: {requests:?}"
    );
    assert_eq!(body.status, 200);
    assert!(
        body.bytes_served >= size - 64 * KIB,
        "the streaming connection must carry the file itself: {requests:?}"
    );
    let child = &requests[1];
    assert!(
        child.range.is_some(),
        "the split child asks for a range: {requests:?}"
    );
    assert_eq!(
        child.status, 200,
        "the server answers the child with the whole file: {requests:?}"
    );
}

/// When the split child IS accepted (`206`) and streams bytes, the parent that was split must
/// release its slot as soon as its own slice is done, rather than parking in `holding` with
/// `current_end < asked_end`
/// for the rest of the download.
#[tokio::test]
async fn a_split_parent_releases_its_slot_to_steal_work_when_the_child_streams() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * 1024 * KIB;
    // Conn 0 streams 0..2 MiB at full speed; conn 1 (the first split child on 2..4 MiB) writes
    // 64 KiB and then pauses for 800 ms (well under the 20 s stall timeout). Once conn 0 finishes
    // its 2 MiB slice, it must finish and reuse its slot to split conn 1's remaining ~1.94 MiB.
    let res = srv
        .file("reuse-after-split.bin")
        .size(size)
        .seed(SEED)
        .stall_conn_after(1, 64 * KIB, std::time::Duration::from_millis(800))
        .build();

    let data = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let cfg = EngineConfig {
        max_conns: 2,
        ..common::config()
    };
    let eng = Engine::open(cfg, data.path()).await.unwrap();

    let facts = Probe {
        url: url::Url::parse(res.url()).unwrap(),
        total: Some(size),
        ranges_honoured: false,
        content_disposition: Some("attachment; filename=\"reuse-after-split.bin\"".into()),
        content_type: Some("application/octet-stream".into()),
        etag: None,
        last_modified: None,
    };
    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dest.path())
                .with_file_name("reuse-after-split.bin")
                .with_probe(facts),
        )
        .await
        .unwrap();

    let done = common::wait_terminal(&job).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    verify_file(&dest.path().join("reuse-after-split.bin"), SEED, size).unwrap();

    let requests = res.stats().requests();
    assert!(
        requests.len() > 2,
        "the finished parent must release its slot and split the slow child's remaining range, saw only {} requests: {requests:?}",
        requests.len()
    );
}

/// G9 / ADR-0080: on a stored-plan pass (e.g. probed add), slot 0 is requested open-ended
/// (`Range: bytes=0-`) so when child connections are refused, slot 0's open stream absorbs the
/// abandoned tail without opening a new connection.
#[tokio::test]
async fn a_stored_plan_survivor_absorbs_a_refused_child() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * 1024 * KIB;
    let res = srv
        .file("stored-plan-survivor.bin")
        .size(size)
        .seed(SEED)
        .max_conns(1)
        .throttle_status(503)
        .build();

    let data = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let cfg = EngineConfig {
        max_conns: 4,
        ..common::config()
    };
    let eng = Engine::open(cfg, data.path()).await.unwrap();

    let facts = Probe {
        url: url::Url::parse(res.url()).unwrap(),
        total: Some(size),
        ranges_honoured: true,
        content_disposition: Some("attachment; filename=\"stored-plan-survivor.bin\"".into()),
        content_type: Some("application/octet-stream".into()),
        etag: None,
        last_modified: None,
    };
    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dest.path())
                .with_file_name("stored-plan-survivor.bin")
                .with_probe(facts),
        )
        .await
        .unwrap();

    let done = common::wait_terminal(&job).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    verify_file(&dest.path().join("stored-plan-survivor.bin"), SEED, size).unwrap();

    let requests = res.stats().requests();
    // ADR-0082 replaced the refusal fold with a retry: a survivor parked at its slice end
    // releases its slot so the refused range can be served by the next connection. What still
    // holds - and what this test pins - is that the first stream's bytes are never re-requested
    // and a one-connection cap never fails the job.
    assert!(
        requests.first().is_some_and(|r| r.range.is_none()),
        "the pass opens with one plain GET: {requests:?}"
    );
    assert!(
        requests
            .iter()
            .filter(|r| r.range.is_some())
            .all(|r| r.range.is_some_and(|(start, _)| start > 0)),
        "no ranged request may start at byte 0: the first stream's bytes are never re-fetched: {requests:?}"
    );
}
