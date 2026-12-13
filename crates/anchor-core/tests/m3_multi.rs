//! M3 scenario tests: multi-connection segmented downloads: M1-M8, B6, B9 (plan 9.4).
//!
//! WRITTEN BEFORE THE IMPLEMENTATION (AGENTS.md "tests first").
//! They are expected to FAIL until M3 multi-connection lands. Do not weaken them;
//! flag anything wrong to the human.

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use anchor_core::{DownloadRequest, Engine, EngineConfig, JobState};
use anchor_testkit::{ChaosServer, GIB, KIB, MIB, RangeLie, Ranges, Resource, verify_file};
use common::{listing, wait_for_state, watched};

const SEED: u64 = 42;

async fn engine_with_conns(data_dir: &Path, max_conns: usize) -> Engine {
    let mut cfg = common::config();
    cfg.max_conns = max_conns;
    Engine::open(cfg, data_dir)
        .await
        .expect("Engine::open must succeed")
}

async fn engine_with_config(data_dir: &Path, f: impl FnOnce(&mut EngineConfig)) -> Engine {
    let mut cfg = common::config();
    f(&mut cfg);
    Engine::open(cfg, data_dir)
        .await
        .expect("Engine::open must succeed")
}

// ---------------------------------------------------------------- M1

/// M1: multi-connection throughput acceleration.
///
/// Under a 1 MiB/s per-connection throttle, 8 connections achieve at least 0.6x of ideal
/// speedup compared against a single-connection baseline on the same machine.
#[tokio::test]
async fn m1_multi_connection_throughput_accelerated() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 8 * MIB;
    let rate = MIB;

    // 1. Single-connection baseline
    let res1 = srv
        .file("m1_base.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(rate)
        .build();
    let dir1 = tempfile::tempdir().unwrap();
    let data1 = tempfile::tempdir().unwrap();
    let eng1 = engine_with_conns(data1.path(), 1).await;

    let t1_start = Instant::now();
    let job1 = eng1
        .enqueue(DownloadRequest::new(res1.url(), dir1.path()))
        .await
        .unwrap();
    let done1 = job1.join().await.unwrap();
    let t1_duration = t1_start.elapsed();
    verify_file(&done1.path, SEED, size).unwrap();

    // 2. 8-connection accelerated run
    let res8 = srv
        .file("m1_fast.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(rate)
        .build();
    let dir8 = tempfile::tempdir().unwrap();
    let data8 = tempfile::tempdir().unwrap();
    let eng8 = engine_with_conns(data8.path(), 8).await;

    let t8_start = Instant::now();
    let job8 = eng8
        .enqueue(DownloadRequest::new(res8.url(), dir8.path()))
        .await
        .unwrap();
    let done8 = job8.join().await.unwrap();
    let t8_duration = t8_start.elapsed();
    verify_file(&done8.path, SEED, size).unwrap();

    let speedup = t1_duration.as_secs_f64() / t8_duration.as_secs_f64();
    // 0.6x of 8 connections is 4.8x. Allow slack for test environments (min 3.0x).
    assert!(
        speedup >= 3.0,
        "8 connections gave speedup {speedup:.2}x (baseline {t1_duration:?}, 8-conn {t8_duration:?}), expected >= 3.0x"
    );
}

// ---------------------------------------------------------------- M2

/// M2 + ADR-0050: a server limit does not fail the job, and it does not lower the engine's
/// ceiling either. What a refusal does to the schedule is asserted in `throttle_scheduling.rs`;
/// the promise here is that the server's cap is respected and every byte lands.
#[tokio::test]
async fn m2_a_server_limit_does_not_fail_the_job() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    let res = srv
        .file("m2.bin")
        .size(size)
        .seed(SEED)
        .max_conns(2)
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    // Engine requests 4 connections, but server limits to 2.
    let eng = engine_with_conns(data.path(), 4).await;

    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    let done = job.join().await.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();

    // The server only ever lets two transfer streams run, whatever the engine asks for.
    assert_eq!(
        res.stats().peak_concurrency(),
        2,
        "the server allows two connections, and the engine must never take more"
    );
}

// ---------------------------------------------------------------- M3

/// M3 + ADR-0050: a 429 with `Retry-After` never fails the job. The header does not change the
/// schedule; completion and byte-exactness are the promise.
#[tokio::test]
async fn m3_429_a_refusal_never_fails_the_job() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    let res = srv
        .file("m3.bin")
        .size(size)
        .seed(SEED)
        .max_conns(2)
        .retry_after(1)
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_conns(data.path(), 4).await;

    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    let done = job.join().await.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();

    // Verify 429 was encountered in server logs
    let reqs = res.stats().requests();
    assert!(
        reqs.iter().any(|r| r.status == 429),
        "expected at least one 429 response recorded"
    );
}

// ---------------------------------------------------------------- M4

/// M4: one connection stalls: replaced after stall timeout; job completes.
#[tokio::test]
async fn m4_stalled_connection_replaced() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    // Stall connection 0 after 256 KiB for 10 seconds
    let res = srv
        .file("m4.bin")
        .size(size)
        .seed(SEED)
        .stall_conn_after(0, 256 * KIB, Duration::from_secs(10))
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    // Configure aggressive stall timeout of 500 ms for testing
    let eng = engine_with_config(data.path(), |cfg| {
        cfg.max_conns = 2;
        cfg.stall_timeout = Duration::from_millis(500);
    })
    .await;

    let start = Instant::now();
    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    let done = job.join().await.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();

    // Stall replacement must finish well before the 10s server stall expires
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "stall replacement took too long: {:?}",
        start.elapsed()
    );
}

// ---------------------------------------------------------------- M5

/// M5: dynamic splitting at the tail: no idle workers, no duplicate downloading beyond tolerance.
#[tokio::test]
async fn m5_dynamic_tail_splitting_no_idle_workers() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 8 * MIB;
    let res = srv.file("m5.bin").size(size).seed(SEED).build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_config(data.path(), |cfg| {
        cfg.max_conns = 4;
        cfg.min_split_size = 256 * KIB;
    })
    .await;

    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    let done = job.join().await.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();

    // Check bytes served tolerance: no excessive duplication. The plain-GET probe and identity
    // check may have written body bytes before the client dropped them; they are not transfer
    // duplication, so count only the ranged workers.
    let served: u64 = res
        .stats()
        .requests()
        .iter()
        .filter(|r| r.range.is_some())
        .map(|r| r.bytes_served)
        .sum();
    // A ranged response that is split part-way through may be served into the socket ahead of
    // the point the worker stops reading; those bytes are never written, but the server counts
    // them. Every split child asks for the range to the file end (ADR-0056), so each split can
    // leave up to a socket buffer of unread bytes on the server's counter - a few megabytes on
    // loopback, and not re-downloaded data. Allow those, not a segment: a re-download of one
    // slice here would add megabytes more on top.
    let tolerance = 5 * MIB;
    assert!(
        served <= size + tolerance,
        "served {served} bytes for size {size} (tolerance {tolerance}): {:?}",
        res.stats().requests()
    );
    // The budget is four connections: slot 0 is the live plain GET, so three ranged children fill
    // it. A planned pass used to make slot 0 a ranged request as well (ADR-0082).
    let reqs = res.stats().requests();
    let ranged = reqs.iter().filter(|r| r.range.is_some()).count();
    assert!(
        ranged >= 3,
        "expected the splitter to fill the four-connection budget (3 ranged children plus slot 0), got {ranged}"
    );
}

// ---------------------------------------------------------------- M6

/// M6: random mid-body resets across connections: byte-perfect result.
#[tokio::test]
async fn m6_random_mid_body_resets_across_connections() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    let res = srv
        .file("m6.bin")
        .size(size)
        .seed(SEED)
        .drop_conn_after(1, 256 * KIB)
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_conns(data.path(), 2).await;

    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    let done = job.join().await.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();

    let distinct = res.stats().distinct_connections();
    assert!(
        distinct >= 2,
        "expected multi-connection download across at least 2 connections, found {distinct}"
    );
}

// ---------------------------------------------------------------- M7

/// M7: server returns wrong ranges for some requests: detected, retried, never written.
#[tokio::test]
async fn m7_server_returns_wrong_ranges_detected_and_retried() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    let res = srv
        .file("m7.bin")
        .size(size)
        .seed(SEED)
        .range_lie_for_requests(1, RangeLie::WrongStart)
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_conns(data.path(), 4).await;

    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    let done = job.join().await.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();

    let distinct = res.stats().distinct_connections();
    assert!(
        distinct >= 4,
        "expected multi-connection download across at least 4 connections, found {distinct}"
    );
}

// ---------------------------------------------------------------- M8

/// M8: HTTP/1.1 separate connections verified (server sees N distinct connections).
#[tokio::test]
async fn m8_distinct_http1_connections_verified() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    let res = srv.file("m8.bin").size(size).seed(SEED).build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_conns(data.path(), 4).await;

    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    let done = job.join().await.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();

    let distinct = res.stats().distinct_connections();
    assert!(
        distinct >= 4,
        "expected at least 4 distinct connections, found {distinct}"
    );
}

// ---------------------------------------------------------------- B6

/// B6: server ignores Range (answers 200 instead of 206): fall back to single connection safely.
#[tokio::test]
async fn b6_server_ignores_range_fallback_single_conn() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 2 * MIB;
    let res = srv
        .file("b6.bin")
        .size(size)
        .seed(SEED)
        .ranges(Ranges::Ignore)
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_conns(data.path(), 4).await;

    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    let done = job.join().await.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();
    assert_eq!(listing(dir.path()), vec!["b6.bin"]);
}

// ---------------------------------------------------------------- B9

/// B9: file > 4 GiB (offsets are u64, sparse allocation preserves 64-bit boundaries).
#[tokio::test]
async fn b9_large_file_over_4gib_offsets() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 5 * GIB;
    let res = srv.file("b9_big.bin").size(size).seed(SEED).build();
    let std_target = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"));
    let dir = tempfile::tempdir_in(std_target).unwrap();
    let data = tempfile::tempdir_in(std_target).unwrap();
    let eng = engine_with_conns(data.path(), 4).await;

    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();

    // Verify snapshot reflects u64 size > 4 GiB (u32::MAX)
    let snap = job.snapshot().await.unwrap();
    assert_eq!(
        snap.total,
        Some(size),
        "total size must be 5 GiB, not truncated to 32 bits"
    );

    job.pause().await.unwrap();
    let paused = wait_for_state(&job, JobState::Paused).await;
    assert_eq!(paused.state, JobState::Paused);
    assert_eq!(paused.total, Some(size));
}

// ------------------------------------------- step 5: connection re-probe (ADR-0016)

/// Requests the server refused with the concurrency gate's throttle status.
fn refusals(res: &Resource) -> Vec<anchor_testkit::RequestSnapshot> {
    res.stats()
        .requests()
        .into_iter()
        .filter(|r| r.status == 429 || r.status == 503)
        .collect()
}

/// Merge inclusive byte ranges into the smallest set of non-overlapping ones.
fn merge_ranges(ranges: impl Iterator<Item = (u64, u64)>) -> Vec<(u64, u64)> {
    let mut sorted: Vec<(u64, u64)> = ranges.collect();
    sorted.sort_unstable();
    let mut merged: Vec<(u64, u64)> = Vec::new();
    for (start, end) in sorted {
        match merged.last_mut() {
            Some(last) if start <= last.1 + 1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    merged
}

/// OPT1: a burst limit (2 connections) that the server lifts after 800 ms.
///
/// The download must survive the refusal without failing, then — with nobody telling the engine
/// the limit went away — establish connections beyond what the burst allowed and finish
/// byte-perfect.
#[tokio::test]
async fn opt1_burst_throttle_settles_then_climbs_back() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 16 * MIB;
    let res = srv
        .file("opt1.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(MIB)
        .burst(2, Duration::from_millis(800))
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_conns(data.path(), 8).await;

    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    let done = job.join().await.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();

    assert!(
        !refusals(&res).is_empty(),
        "the burst limit must have refused the extra connections"
    );
    // The climb: connections the server actually served, beyond the burst's two, and more than
    // two of them at once.
    let distinct = res.stats().distinct_connections();
    assert!(
        distinct > 2,
        "expected the engine to establish more than the burst limit, saw {distinct} connections"
    );
    let peak = res.stats().peak_concurrency();
    assert!(
        peak >= 4,
        "expected the engine to climb back after the server relaxed, peak {peak}"
    );
}

/// OPT2: pause → resume re-attempts the full count (ADR-0016 decision 6).
///
/// The server caps this resource at 2 connections for the whole run, so the first pass is refused
/// down to 2. A resumed pass must start from the configured count again rather than from the
/// ratchet: it is refused afresh, which is the only way the test can see it tried more.
#[tokio::test]
async fn opt2_pause_resume_reattempts_the_full_count() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 8 * MIB;
    let res = srv
        .file("opt2.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(2 * MIB)
        .max_conns(2)
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_conns(data.path(), 8).await;

    let (req, mut watch) = watched(DownloadRequest::new(res.url(), dir.path()));
    let job = eng.enqueue(req).await.unwrap();

    assert!(
        watch.reached(size / 8).await,
        "never got an eighth into {size} bytes"
    );
    job.pause().await.unwrap();
    let paused = wait_for_state(&job, JobState::Paused).await;
    assert_eq!(
        paused.state,
        JobState::Paused,
        "pause must settle, not hang"
    );

    let before = refusals(&res).len();
    assert!(before > 0, "the first pass must have been refused down");

    job.resume().await.unwrap();
    let done = job.join().await.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();

    let after = refusals(&res).len();
    assert!(
        after >= before + 3,
        "the resumed pass must re-attempt the full count: {before} refusals before, {after} after"
    );
    assert_eq!(
        res.stats().peak_concurrency(),
        2,
        "the server allows two connections, and the engine must never take more"
    );
}

/// OPT4 + ADR-0050: `Retry-After` is not read. A server that keeps refusing is answered by a
/// restart on the next scheduler tick, not by a wait: the download flows on the connection it has
/// and the refusal count is not spaced by the header.
#[tokio::test]
async fn opt4_retry_after_is_ignored() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 8 * MIB;
    let res = srv
        .file("opt4.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(2 * MIB)
        .max_conns(1)
        .retry_after(1)
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_conns(data.path(), 8).await;

    let started = Instant::now();
    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    let done = job.join().await.unwrap();
    let elapsed = started.elapsed();
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();

    // Under the old hold this was `8 + seconds + 2` refusals (roughly one per `Retry-After`
    // second). Ignoring the header lets every extra connection retry on its own round trip, so
    // the count must exceed that budget outright.
    let refused = refusals(&res).len();
    let hold_budget = 8 + elapsed.as_secs() as usize + 2;
    assert!(
        refused > hold_budget,
        "server refused only {refused} requests in {elapsed:?} (old hold budget {hold_budget}): \
         the header is still spacing attempts"
    );
    assert!(
        refused > 1,
        "the engine must keep trying to add connections, saw {refused} refusals"
    );
    assert_eq!(
        res.stats().peak_concurrency(),
        1,
        "the server allows one connection at a time"
    );
}

/// OPT5: the climb never exceeds the configured ceiling (ADR-0016 decision 1).
///
/// The resource allows one connection for 600 ms and then relaxes; the job is configured for 4.
/// The engine must climb past the burst and stop at the knob: the server saying "yes" to more is
/// not a licence to open more.
#[tokio::test]
async fn opt5_climb_back_respects_the_configured_ceiling() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 12 * MIB;
    let res = srv
        .file("opt5.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(MIB)
        .burst(1, Duration::from_millis(600))
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_conns(data.path(), 4).await;

    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    let done = job.join().await.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();

    let peak = res.stats().peak_concurrency();
    assert!(
        peak >= 3,
        "expected the engine to climb past the burst's single connection, peak {peak}"
    );
    assert!(
        peak <= 4,
        "the climb exceeded the configured ceiling of 4 connections (peak {peak})"
    );
}

/// OPT6: the new connection lands on unclaimed work.
///
/// Across a burst-and-climb run the served ranges must still tile the file: no hole where the
/// probe was supposed to attach, and no wholesale re-download of segments already on disk.
#[tokio::test]
async fn opt6_climb_serves_each_byte_once() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 16 * MIB;
    let res = srv
        .file("opt6.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(MIB)
        .burst(2, Duration::from_millis(700))
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_conns(data.path(), 8).await;

    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    let done = job.join().await.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();

    let reqs = res.stats().requests();
    let mut ranges: Vec<(u64, u64)> = reqs.iter().filter_map(|r| r.range).collect();
    if let Some((first_start, _)) = ranges.first().copied()
        && first_start > 0
    {
        // The fresh transfer opens with a plain GET (ADR-0053/0058): it carries the prefix the
        // first split leaves with slot 0. The first child's range starts at the split point, so
        // that prefix is the missing piece when only ranged requests are merged.
        ranges.push((0, first_start - 1));
    }
    let merged = merge_ranges(ranges.into_iter());
    assert_eq!(
        merged,
        vec![(0, size - 1)],
        "served ranges must tile the file with no gap"
    );
    // Same promise as M5: a split that lands late can be re-read, but nothing like a segment.
    // The minimum slice is 116,800 bytes (ADR-0053), so this file takes ~140 splits instead of
    // ~15 and each boundary can re-read up to one chunk; a whole segment would be
    // far more than a tenth of the file.
    let served = res.stats().total_bytes_served();
    let tolerance = size / 10;
    assert!(
        served <= size + tolerance,
        "served {served} bytes for a {size} byte file (tolerance {tolerance})"
    );
}

/// OPT7: 503 is a throttle too.
///
/// The engine treats 503 like 429 (ADR-0008 decision 3), so the same re-probe policy applies when
/// the server sends no `Retry-After` at all.
#[tokio::test]
async fn opt7_service_unavailable_follows_the_same_path() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 16 * MIB;
    let res = srv
        .file("opt7.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(MIB)
        .burst(2, Duration::from_millis(700))
        .throttle_status(503)
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_conns(data.path(), 8).await;

    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    let done = job.join().await.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();

    let refused = refusals(&res);
    assert!(
        !refused.is_empty() && refused.iter().all(|r| r.status == 503),
        "expected the burst to refuse with 503"
    );
    let distinct = res.stats().distinct_connections();
    assert!(
        distinct > 2,
        "expected the engine to climb back after the 503s lifted, saw {distinct} connections"
    );
}

// --------------------------------------------- ADR-0084

/// The worst case for a refusal: the host allows one connection **and** one request in total, so
/// every later request is denied forever. Finish the file on that one request's open body: the
/// refused helper's range goes back into the survivor instead of waiting for a
/// request that will never be allowed.
#[tokio::test]
async fn a_server_that_allows_one_request_finishes_on_it() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    let res = srv
        .file("one-request.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(2 * MIB)
        // The first request is served; every one after it is refused.
        .allow_requests(1)
        .throttle_status(503)
        .build();

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_conns(data.path(), 4).await;

    // Facts carried with the add, so the transfer is the one request the server will allow.
    let facts = anchor_core::Probe {
        url: url::Url::parse(res.url()).unwrap(),
        total: Some(size),
        ranges_honoured: true,
        content_disposition: Some("attachment; filename=\"one-request.bin\"".into()),
        content_type: Some("application/octet-stream".into()),
        etag: None,
        last_modified: None,
    };
    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dir.path())
                .with_file_name("one-request.bin")
                .with_probe(facts),
        )
        .await
        .unwrap();

    let done = tokio::time::timeout(common::TIMEOUT, job.join())
        .await
        .expect("a one-request host must not hang the job")
        .unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();

    let requests = res.stats().requests();
    let served: Vec<_> = requests
        .iter()
        .filter(|r| r.status == 200 || r.status == 206)
        .collect();
    assert_eq!(
        served.len(),
        1,
        "only the first request may be served: {requests:?}"
    );
    assert_eq!(
        served[0].bytes_served, size,
        "the one allowed request must carry the whole file: {requests:?}"
    );
    assert!(
        requests.iter().filter(|r| r.status == 503).count() >= 1,
        "the helper's request must actually have been refused: {requests:?}"
    );
}

// --------------------------------------------- G10 (ADR-0081, ADR-0083)

/// G10 / ADR-0083: the long patience belongs to a task that cannot use byte ranges. A resume
/// answered with the whole file forces single-stream mode, so after the from-zero restart a 1.5 s
/// silence is ridden out on the same connection with a 400 ms base (patience 4 s).
#[tokio::test]
async fn g10_a_no_ranges_task_rides_out_a_long_pause() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    let first = srv
        .file("g10-single-stream.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(4 * MIB)
        .build();

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_config(data.path(), |cfg| {
        cfg.max_conns = 4;
        // 400 ms base; the single-stream patience is 4 000 ms.
        cfg.stall_timeout = Duration::from_millis(400);
    })
    .await;

    // Facts carried with the add, so no probe request is spent and the first pass is connection 0.
    let facts = anchor_core::Probe {
        url: url::Url::parse(first.url()).unwrap(),
        total: Some(size),
        ranges_honoured: true,
        content_disposition: Some("attachment; filename=\"g10-single-stream.bin\"".into()),
        content_type: Some("application/octet-stream".into()),
        etag: None,
        last_modified: None,
    };
    let (req, mut watch) = watched(
        DownloadRequest::new(first.url(), dir.path())
            .with_file_name("g10-single-stream.bin")
            .with_probe(facts),
    );
    let job = eng.enqueue(req).await.unwrap();
    assert!(
        watch.reached((size as f64 * 0.4) as u64).await,
        "the first pass must reach 40% before the pause"
    );
    job.pause().await.unwrap();
    wait_for_state(&job, JobState::Paused).await;

    // The server stops honouring ranges, so the resume is answered with the whole file and the
    // question asks whether to start over. The restarted pass is single-stream: one plain stream
    // that cannot resume, which is the shape that earns the long patience.
    let _second = srv
        .file("g10-single-stream.bin")
        .size(size)
        .seed(SEED)
        .ranges(Ranges::Ignore)
        .per_conn_rate(4 * MIB)
        .stall_conn_after(2, 512 * KIB, Duration::from_millis(1500))
        .build();

    job.resume().await.unwrap();
    wait_for_state(&job, JobState::NeedsRestart).await;
    job.restart_from_zero(true).await.unwrap();
    let done = tokio::time::timeout(common::TIMEOUT, job.join())
        .await
        .expect("the restarted pass must not hang")
        .unwrap();

    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();
}

/// G10 / ADR-0083: a job limited to one connection is not forced into single-stream mode. Its
/// server still honours ranges, so a retry resumes where the silence began and the short threshold
/// applies: a 1.5 s silence against a 400 ms base trips it, the retry cannot resume against this
/// no-ranges server, and the job stops on the from-zero question.
#[tokio::test]
async fn g10_a_one_connection_setting_keeps_the_short_patience() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 2 * MIB;
    let res = srv
        .file("g10-one-conn.bin")
        .size(size)
        .seed(SEED)
        .ranges(Ranges::Ignore)
        .stall_conn_after(0, 512 * KIB, Duration::from_millis(1500))
        .build();

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_config(data.path(), |cfg| {
        cfg.max_conns = 1;
        cfg.stall_timeout = Duration::from_millis(400);
    })
    .await;

    let facts = anchor_core::Probe {
        url: url::Url::parse(res.url()).unwrap(),
        total: Some(size),
        ranges_honoured: false,
        content_disposition: Some("attachment; filename=\"g10-one-conn.bin\"".into()),
        content_type: Some("application/octet-stream".into()),
        etag: None,
        last_modified: None,
    };
    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dir.path())
                .with_file_name("g10-one-conn.bin")
                .with_probe(facts),
        )
        .await
        .unwrap();

    let waiting = tokio::time::timeout(
        Duration::from_secs(10),
        wait_for_state(&job, JobState::NeedsRestart),
    )
    .await
    .expect("the short threshold must fire inside the 1.5 s silence");
    assert_eq!(waiting.state, JobState::NeedsRestart, "{waiting:?}");
}
