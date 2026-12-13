//! A 429/503 belongs to one connection, not to the job: the refused range is requeued on the same
//! tick, every other connection keeps streaming, and the configured count is never lowered from
//! what the server refused (ADR-0050: never read `Retry-After`, hold nothing, and never ratchet
//! the connection count).
//!
//! The real log that prompted this (job-1793453393-1) had four dead windows of 20–22 s with zero
//! streaming connections, each one a hold opened by a refusal.

mod common;

use std::time::{Duration, Instant};

use anchor_core::segments::ConnectionState;
use anchor_core::{DownloadRequest, Engine, EngineConfig, JobState, Probe};
use anchor_testkit::{ChaosServer, KIB, verify_file};

const SEED: u64 = 91;

#[tokio::test]
async fn a_refused_connection_never_stops_the_pass() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 32 * 1024 * KIB;
    let res = srv
        .file("capped-range.bin")
        .size(size)
        .seed(SEED)
        // Three streams allowed, every extra one answered with 429 + `Retry-After: 20`: the exact
        // shape that froze the real download for twenty seconds at a time.
        .max_conns(3)
        .retry_after(20)
        .per_conn_rate(4 * 1024 * KIB)
        .ttfb(Duration::from_millis(300))
        .build();

    let data = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let cfg = EngineConfig {
        max_conns: 8,
        ..common::config()
    };
    let eng = Engine::open(cfg, data.path()).await.unwrap();

    let facts = Probe {
        url: url::Url::parse(res.url()).unwrap(),
        total: Some(size),
        ranges_honoured: true,
        content_disposition: Some("attachment; filename=\"capped-range.bin\"".into()),
        content_type: Some("application/octet-stream".into()),
        etag: None,
        last_modified: None,
    };
    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dest.path())
                .with_file_name("capped-range.bin")
                .with_probe(facts),
        )
        .await
        .unwrap();

    let started = Instant::now();
    let mut zero_since: Option<Instant> = None;
    let mut worst_zero = Duration::ZERO;
    let mut peak_streaming = 0usize;
    loop {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let snap = job.snapshot().await.unwrap();
        let streaming = snap
            .connections
            .iter()
            .filter(|c| c.state == ConnectionState::Receiving)
            .count();
        peak_streaming = peak_streaming.max(streaming);
        let remaining = snap.total.unwrap_or(size).saturating_sub(snap.downloaded);
        if streaming == 0 && remaining > 0 {
            let since = *zero_since.get_or_insert_with(Instant::now);
            worst_zero = worst_zero.max(since.elapsed());
        } else {
            zero_since = None;
        }
        if snap.state != JobState::Downloading || started.elapsed() > Duration::from_secs(30) {
            break;
        }
    }

    let done = common::wait_terminal(&job).await;
    assert_eq!(
        done.state,
        JobState::Completed,
        "a refusal must never stop the job: {done:?}"
    );
    verify_file(&dest.path().join("capped-range.bin"), SEED, size).unwrap();

    assert!(
        peak_streaming >= 3,
        "the server's three streams must all be used, saw {peak_streaming}"
    );
    // A replacement pays the server's TTFB; a *hold* pays twenty seconds. Two seconds is loose
    // enough for a slow first byte and tight enough to fail the old shape.
    assert!(
        worst_zero < Duration::from_secs(2),
        "the pass sat with zero streaming connections for {worst_zero:?} while bytes remained"
    );

    // No ratchet: with the ceiling left at 8, the refused ranges keep being retried after the
    // first refusal. If the cap had been lowered to the three survivors, the extras would stop.
    let refusals = res
        .stats()
        .requests()
        .iter()
        .filter(|r| r.status == 429)
        .count();
    assert!(
        refusals >= 10,
        "the engine must keep trying above the server's cap, saw {refusals} refusals"
    );
}
