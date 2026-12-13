//! The transfer-rate figure the engine reports (ADR-0039).
//!
//! Computes rate in the transfer thread from bytes confirmed by file writes, averaged over a few
//! seconds. The promises here are the two that matter to a reader of the window: the figure
//! follows the throughput the server
//! allows, and it does not keep claiming one after the bytes stop.

mod common;

use std::path::Path;
use std::time::Duration;

use anchor_core::{DownloadRequest, Engine};
use anchor_testkit::{ChaosServer, KIB, MIB, verify_file};

const SEED: u64 = 77;
/// The rate the server allows on one connection: the figure must land near it.
const PER_CONN: u64 = 512 * KIB;

async fn engine_with_one_connection(data_dir: &Path) -> Engine {
    let mut cfg = common::config();
    cfg.max_conns = 1;
    Engine::open(cfg, data_dir)
        .await
        .expect("Engine::open must succeed")
}

/// The figure follows what the server allows, and never claims more than it. A figure derived
/// from written bytes cannot exceed the wire, so an average that runs away is a bug.
#[tokio::test]
async fn the_rate_follows_the_server_and_never_beats_it() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 2 * MIB;
    let res = srv
        .file("rated.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(PER_CONN)
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_one_connection(data.path()).await;

    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();

    // The first 2.5 s is the initial window: there is no previous window to average against, and
    // the server's initial burst can read above its sustained pace. Warm up before checking the
    // ceiling; the low bound still uses every sample, including the zeroes before the figure
    // exists.
    let mut samples = Vec::new();
    while samples.len() < 60 {
        let snap = job.snapshot().await.unwrap();
        if snap.state != anchor_core::JobState::Downloading {
            break;
        }
        samples.push(snap.speed);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let done = job.join().await.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();

    let steady = samples.iter().skip(25).copied().collect::<Vec<_>>();
    let highest = steady.iter().copied().max().unwrap_or(0);
    let lowest = samples.iter().copied().min().unwrap_or(0);
    assert!(
        highest <= PER_CONN * 3 / 2,
        "the figure claimed {highest} B/s on a link that allows {PER_CONN}: {steady:?}"
    );
    assert!(
        highest >= PER_CONN / 2,
        "the figure never approached the {PER_CONN} B/s the server allows: {steady:?}"
    );
    assert!(
        lowest <= PER_CONN,
        "the figure never dipped below the ceiling, so this run says nothing: {samples:?}"
    );
}

/// A paused job is not reporting a rate: the snapshot must read zero, not freeze on the last
/// figure. The decay-to-zero of a running job is pinned by the meter's unit tests; this checks the
/// state gate the host and the dialog share.
#[tokio::test]
async fn a_paused_transfer_reads_zero() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 2 * MIB;
    let res = srv
        .file("paused.bin")
        .size(size)
        .seed(SEED + 1)
        .per_conn_rate(PER_CONN)
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_one_connection(data.path()).await;

    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();

    // Let it move, so the figure is non-zero before the stop.
    let mut moved = 0;
    for _ in 0..40 {
        moved = job.snapshot().await.unwrap().speed;
        if moved > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        moved > 0,
        "the figure never moved, so the test proves nothing"
    );

    job.pause().await.unwrap();
    let snap = job.snapshot().await.unwrap();
    assert_eq!(
        snap.speed, 0,
        "a paused transfer must read zero, got {} B/s",
        snap.speed
    );
}
