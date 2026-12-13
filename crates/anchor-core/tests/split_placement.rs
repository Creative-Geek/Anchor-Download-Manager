//! The minimum slice is 116,800 bytes: a file shorter than two minimum slices is never split,
//! and no child asks for less than one.
//!
//! The first split follows the ten-times-progress heuristic, not the midpoint: with the source
//! stalled before its first body byte the first child starts at exactly 116,800 (ADR-0056).

mod common;

use anchor_core::{DownloadRequest, Engine, EngineConfig, JobState, Probe};
use anchor_testkit::{ChaosServer, KIB, MIB, verify_file};

const SEED: u64 = 43;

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
async fn no_child_slice_is_shorter_than_the_minimum() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    let res = srv
        .file("min-slice.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(MIB)
        .build();

    let data = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cfg = EngineConfig {
        max_conns: 4,
        ..common::config()
    };
    let eng = Engine::open(cfg, data.path()).await.unwrap();
    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dir.path())
                .with_file_name("min-slice.bin")
                .with_probe(thin_facts(res.url(), "min-slice.bin")),
        )
        .await
        .unwrap();

    let done = common::wait_terminal(&job).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    verify_file(&dir.path().join("min-slice.bin"), SEED, size).unwrap();

    let requests = res.stats().requests();
    for r in requests.iter().filter_map(|r| r.range) {
        let len = r.1 - r.0 + 1;
        // ADR-0079: the floor follows the measured rate. A fresh pass has no rate yet, so its
        // first split uses the slow floor (11,680); the broadband floor (116,800) only applies
        // once the meter has seen a faster rate. No child may be shorter than the smaller of them.
        assert!(
            len >= 11_680,
            "a child asked for {len} bytes, below the slow floor: {requests:?}"
        );
    }
}

#[tokio::test]
async fn a_file_shorter_than_two_minimum_slices_is_never_split() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 20 * KIB; // below 2 x the slow floor (11,680), so no floor can split it
    let res = srv.file("too-small.bin").size(size).seed(SEED).build();

    let data = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cfg = EngineConfig {
        max_conns: 4,
        ..common::config()
    };
    let eng = Engine::open(cfg, data.path()).await.unwrap();
    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dir.path())
                .with_file_name("too-small.bin")
                .with_probe(thin_facts(res.url(), "too-small.bin")),
        )
        .await
        .unwrap();

    let done = common::wait_terminal(&job).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    verify_file(&dir.path().join("too-small.bin"), SEED, size).unwrap();
    assert_eq!(
        res.stats().requests().len(),
        1,
        "one ask, no child: {:?}",
        res.stats().requests()
    );
}

/// The first split is `10 x (downloaded + 11,680)`, clamped to the midpoint (ADR-0056). With the
/// first connection stalled before its first body byte, the source's counter is zero, so the first
/// child must ask from exactly 116,800 rather than from half the file.
#[tokio::test]
async fn the_first_split_uses_the_ten_times_progress_rule() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    let res = srv
        .file("first-split.bin")
        .size(size)
        .seed(SEED)
        // Headers go out, then the body stalls before byte one: the split is placed while the
        // source slot's downloaded counter is still 0, which fixes the heuristic's value.
        .stall_conn_after(0, 0, std::time::Duration::from_millis(300))
        .build();

    let data = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cfg = EngineConfig {
        max_conns: 4,
        ..common::config()
    };
    let eng = Engine::open(cfg, data.path()).await.unwrap();
    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dir.path())
                .with_file_name("first-split.bin")
                .with_probe(thin_facts(res.url(), "first-split.bin")),
        )
        .await
        .unwrap();

    let done = common::wait_terminal(&job).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    verify_file(&dir.path().join("first-split.bin"), SEED, size).unwrap();

    let requests = res.stats().requests();
    let children: Vec<_> = requests.iter().filter_map(|r| r.range).collect();
    assert!(
        children.len() >= 2,
        "the ramp should open more than one child: {requests:?}"
    );
    assert_eq!(
        children[0].0, 116_800,
        "the first child must start at 10 x (0 + 11,680), not at the midpoint: {requests:?}"
    );
}
