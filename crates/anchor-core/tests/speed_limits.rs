//! SPD1–SPD5 and the limiter unit tests: runtime speed limits (plan step 4, ADR-0015).
//!
//! Rate accuracy is asserted under `tokio::time::pause()` (virtual clock), where the limiter
//! is the only pacer, so the ±10% claim does not depend on the machine (as Q3/Q4 already do).
//! The engine-level tests assert the *wiring* — settings → live limiter, command → actor →
//! store — and bound anything measured against the wall clock by `rate × window + 2 × rate`
//! (one bucket capacity). A client-side limit can only ever slow a transfer down, so those
//! upper bounds are enforced by the code, not by the machine being fast.

mod common;

use std::time::Duration;

use anchor_core::limiter::SharedLimiter;
use anchor_core::{DownloadRequest, Engine, JobState};
use anchor_testkit::{ChaosServer, KIB, MIB};
use common::{config, engine, wait_for, wait_terminal};

const SEED: u64 = 91;
/// The persisted settings key the host and app use for the global limiter (ADR-0015).
const GLOBAL_KEY: &str = "speed_limit_global";

async fn engine_with_queue(
    data_dir: &std::path::Path,
    max_concurrent: usize,
    conns: usize,
) -> Engine {
    let mut cfg = config();
    cfg.max_concurrent_jobs = max_concurrent;
    cfg.global_max_conns = conns;
    cfg.max_conns = conns;
    Engine::open(cfg, data_dir).await.unwrap()
}

/// Bytes a limiter may have let through over `window`, given one bucket of initial burst.
fn burst_aware_bound(limit: u64, window: Duration) -> f64 {
    (limit as f64) * (2.0 + window.as_secs_f64())
}

// ------------------------------------------------------------ limiter unit tests (set_rate)

/// SPD-L1: raising the rate while an `acquire` waits takes effect within the *current* wait.
/// This is what "not holding the lock across sleeps" buys: the setter never blocks behind the
/// sleeper, and the sleeper re-evaluates instead of sleeping out a wait computed from the old
/// rate.
#[tokio::test]
async fn spd_l1_raising_the_rate_wakes_a_waiting_acquire() {
    tokio::time::pause();

    let limiter = SharedLimiter::new(1024, 2048); // 1 KiB/s, 2 KiB burst
    assert!(limiter.try_acquire(2048).await, "drain the bucket");

    let waiter = {
        let limiter = limiter.clone();
        tokio::spawn(async move { limiter.acquire(1024).await })
    };
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;
    assert!(
        !waiter.is_finished(),
        "1024 bytes at 1 KiB/s must still be waiting"
    );

    // A synchronous setter: with the old lock-across-sleep design this would block behind the
    // sleeping waiter (and never mark the rate change at all).
    limiter.set_rate(1024 * 1024);
    assert_eq!(limiter.rate(), 1024 * 1024);

    // 1 KiB at 1 MiB/s is ~1 ms; the waiting acquire must be released by then, not after the
    // old 1 s wait.
    tokio::time::advance(Duration::from_millis(2)).await;
    tokio::time::timeout(Duration::from_millis(1), waiter)
        .await
        .expect("the waiter must finish shortly after the rate is raised")
        .unwrap();
}

/// SPD-L2: clearing the limit (rate 0 = unlimited) releases a waiting `acquire` with no time
/// passing at all — this is the toggle-off path for the global limiter and the "clear" path
/// for a per-download limit.
#[tokio::test]
async fn spd_l2_clearing_the_limit_releases_a_waiting_acquire_immediately() {
    tokio::time::pause();

    let limiter = SharedLimiter::new(1024, 16 * 1024); // 1 KiB/s, 16 KiB burst
    assert!(limiter.try_acquire(16 * 1024).await, "drain the bucket");

    // 16 KiB at 1 KiB/s is a 16 s wait — long enough that only the rate change can release it.
    let waiter = {
        let limiter = limiter.clone();
        tokio::spawn(async move { limiter.acquire(16 * 1024).await })
    };
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;
    assert!(!waiter.is_finished());

    limiter.set_rate(0);
    assert_eq!(limiter.rate(), 0);

    // No `advance`: the change alone must release it.
    tokio::time::timeout(Duration::from_millis(1), waiter)
        .await
        .expect("rate 0 must release the waiter without waiting out the old rate")
        .unwrap();

    // And an unlimited limiter never charges tokens: a huge request is free and instant.
    limiter.acquire(u64::MAX / 4).await;
}

/// SPD-L3: after a mid-stream `set_rate`, subsequent acquires are paced at the *new* rate
/// (deterministic virtual clock, so this is the ±10% accuracy claim without wall-clock flake).
#[tokio::test]
async fn spd_l3_set_rate_repaces_subsequent_acquires() {
    tokio::time::pause();

    let rate = 64 * 1024;
    let limiter = SharedLimiter::new(rate, 2 * rate);
    assert!(limiter.try_acquire(2 * rate).await, "drain the burst");

    let chunk = 16 * 1024;
    let start = tokio::time::Instant::now();
    for _ in 0..16 {
        limiter.acquire(chunk).await; // 16 KiB at 64 KiB/s = 250 ms each
    }
    let slow = start.elapsed();
    assert!(
        slow >= Duration::from_millis(3900) && slow <= Duration::from_millis(4100),
        "64 KiB/s for 256 KiB must take ~4 s, took {slow:?}"
    );

    let faster = rate * 2;
    limiter.set_rate(faster);
    // ADR-0051: a rate change starts a fresh two-second window, so the first 2 x rate bytes are
    // already credited. Spend them, or this measurement would time the free window instead of
    // the new rate.
    assert!(
        limiter.try_acquire(2 * faster).await,
        "spend the fresh window a rate change starts with"
    );
    let start = tokio::time::Instant::now();
    for _ in 0..16 {
        limiter.acquire(chunk).await; // 16 KiB at 128 KiB/s = 125 ms each
    }
    let quick = start.elapsed();
    assert!(
        quick >= Duration::from_millis(1950) && quick <= Duration::from_millis(2050),
        "128 KiB/s for 256 KiB must take ~2 s, took {quick:?}"
    );
}

// ------------------------------------------------------------ engine wiring (SPD1, SPD4, SPD5)

/// SPD1: the global limit persisted in settings is applied to the live limiter, and a new
/// engine on the same data dir starts with it (SET1's durability rule, for the limiter).
#[tokio::test]
async fn spd1_global_limit_from_settings_applies_live_and_persists() {
    let data = tempfile::tempdir().unwrap();

    {
        let eng = engine(data.path()).await;
        assert_eq!(eng.global_speed_limit(), 0, "no global limit by default");

        eng.set_setting(GLOBAL_KEY, &(4 * MIB).to_string())
            .await
            .unwrap();
        assert_eq!(
            eng.global_speed_limit(),
            4 * MIB,
            "the setting must reach the live limiter without a restart"
        );
    }

    let eng = engine(data.path()).await;
    assert_eq!(
        eng.global_speed_limit(),
        4 * MIB,
        "a stored global limit is loaded on startup"
    );
}

/// SPD5: the global limit bites a job that is already running, and clearing it removes the
/// restriction.
#[tokio::test]
async fn spd5_global_limit_applies_mid_run_and_clearing_removes_it() {
    let srv = ChaosServer::start().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_queue(data.path(), 1, 4).await;

    // Paced at 1 MiB/s per connection (≈4 MiB/s here) so the job is still running when the
    // global limit lands, and so clearing it finishes quickly.
    let res = srv
        .file("spd5/big.bin")
        .size(16 * MIB)
        .seed(SEED)
        .per_conn_rate(MIB)
        .build();
    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    wait_for(&job, |s| s.downloaded >= 512 * KIB).await;

    let limit = 256 * KIB;
    eng.set_setting(GLOBAL_KEY, &limit.to_string())
        .await
        .unwrap();
    assert_eq!(eng.global_speed_limit(), limit, "applied mid-run");

    // A rate change starts a fresh two-second window (ADR-0051), so let that credit drain before
    // measuring; a 200 ms drain was written when a change carried no credit at all.
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let start = std::time::Instant::now();
    let before = job.snapshot().await.unwrap().downloaded;
    tokio::time::sleep(Duration::from_millis(600)).await;
    let after = job.snapshot().await.unwrap().downloaded;
    let allowed = burst_aware_bound(limit, start.elapsed());
    assert!(
        (after - before) as f64 <= allowed,
        "global limit not enforced: {} bytes in {:?}, allowed {allowed:.0}",
        after - before,
        start.elapsed()
    );

    eng.set_setting(GLOBAL_KEY, "0").await.unwrap();
    assert_eq!(eng.global_speed_limit(), 0, "clearing is live");

    // ~14 MiB left: at the old rate that is ~57 s, so finishing inside the wait proves the
    // restriction is gone.
    let done = wait_terminal(&job).await;
    assert_eq!(
        done.state,
        JobState::Completed,
        "the download must finish once the global limit is cleared"
    );
}

/// SPD4: a per-download limit set at runtime survives pause → resume (through the queue) and a
/// restart.
#[tokio::test]
async fn spd4_a_per_download_limit_survives_pause_resume_and_restart() {
    let srv = ChaosServer::start().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine(data.path()).await;

    let res = srv
        .file("spd4/keep.bin")
        .size(4 * MIB)
        .seed(SEED + 4)
        .per_conn_rate(256 * KIB)
        .build();
    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    let id = job.id().to_string();
    wait_for(&job, |s| s.downloaded >= 64 * KIB).await;

    let limit = 512 * KIB;
    eng.set_job_speed_limit(&id, limit).await.unwrap();
    assert_eq!(job.snapshot().await.unwrap().speed_limit, Some(limit));

    job.pause().await.unwrap();
    assert_eq!(
        job.snapshot().await.unwrap().speed_limit,
        Some(limit),
        "pausing keeps the limit"
    );

    eng.resume_job(&id).await.unwrap();
    let resumed = wait_for(&job, |s| s.state == JobState::Downloading).await;
    assert_eq!(resumed.speed_limit, Some(limit), "resuming keeps the limit");

    drop(job);
    drop(eng);

    let eng = engine(data.path()).await;
    let restored = eng.job(&id).await.unwrap();
    assert_eq!(
        restored.snapshot().await.unwrap().speed_limit,
        Some(limit),
        "the limit is persisted in the job row"
    );
}

// ------------------------------------------------------------ behaviour (SPD2, SPD3)

/// SPD2: a per-download limit set *mid-download* takes effect while a parallel, unlimited job
/// keeps running above it.
#[tokio::test]
async fn spd2_per_download_limit_set_mid_download_is_enforced() {
    let srv = ChaosServer::start().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_queue(data.path(), 2, 4).await;

    // Both are server-paced at 2 MiB/s per connection so neither finishes during the test;
    // only `target` is additionally capped by the client-side limiter.
    let control = srv
        .file("spd2/control.bin")
        .size(64 * MIB)
        .seed(SEED + 1)
        .per_conn_rate(2 * MIB)
        .build();
    let target = srv
        .file("spd2/target.bin")
        .size(64 * MIB)
        .seed(SEED + 2)
        .per_conn_rate(2 * MIB)
        .build();

    let unlimited = eng
        .enqueue(DownloadRequest::new(control.url(), dir.path()))
        .await
        .unwrap();
    let limited = eng
        .enqueue(DownloadRequest::new(target.url(), dir.path()))
        .await
        .unwrap();
    wait_for(&limited, |s| s.downloaded >= 256 * KIB).await;
    wait_for(&unlimited, |s| s.downloaded >= 256 * KIB).await;

    // The limit is applied while it is downloading (never in the Add dialog).
    let limit = 256 * KIB;
    eng.set_job_speed_limit(limited.id(), limit).await.unwrap();
    assert_eq!(
        limited.snapshot().await.unwrap().speed_limit,
        Some(limit),
        "the limit is visible as soon as it is set"
    );
    assert!(
        eng.set_job_speed_limit("no-such-job", limit).await.is_err(),
        "an unknown job id must fail rather than be ignored"
    );

    tokio::time::sleep(Duration::from_millis(300)).await;
    let start = std::time::Instant::now();
    let limited_before = limited.snapshot().await.unwrap().downloaded;
    let unlimited_before = unlimited.snapshot().await.unwrap().downloaded;
    tokio::time::sleep(Duration::from_millis(600)).await;
    let limited_after = limited.snapshot().await.unwrap().downloaded;
    let unlimited_after = unlimited.snapshot().await.unwrap().downloaded;

    let limited_delta = limited_after - limited_before;
    let unlimited_delta = unlimited_after - unlimited_before;
    let allowed = burst_aware_bound(limit, start.elapsed());
    assert!(
        limited_delta as f64 <= allowed,
        "the limited job must stay within its rate: {limited_delta} bytes in {:?}, allowed {allowed:.0}",
        start.elapsed()
    );
    assert!(
        unlimited_delta > limited_delta,
        "the unlimited job must keep running above the limited one \
         ({unlimited_delta} vs {limited_delta} bytes)"
    );
}

/// SPD3: clearing a per-download limit restores full speed — proven by the download finishing
/// inside the wait, which an 8 MiB file at 128 KiB/s could not do (~64 s).
#[tokio::test]
async fn spd3_clearing_a_per_download_limit_restores_full_speed() {
    let srv = ChaosServer::start().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_queue(data.path(), 1, 4).await;

    let res = srv
        .file("spd3/limited.bin")
        .size(8 * MIB)
        .seed(SEED + 3)
        .per_conn_rate(2 * MIB)
        .build();
    let mut req = DownloadRequest::new(res.url(), dir.path());
    req.speed_limit = Some(128 * KIB);
    let job = eng.enqueue(req).await.unwrap();

    // The burst carries the first ~256 KiB, then the limit holds it back.
    wait_for(&job, |s| s.downloaded >= 128 * KIB).await;
    assert_eq!(job.snapshot().await.unwrap().state, JobState::Downloading);

    eng.set_job_speed_limit(job.id(), 0).await.unwrap();
    assert_eq!(
        job.snapshot().await.unwrap().speed_limit,
        None,
        "0 clears the limit"
    );

    let done = wait_terminal(&job).await;
    assert_eq!(
        done.state,
        JobState::Completed,
        "with the limit cleared the download must finish (at 128 KiB/s it would need ~64 s)"
    );
    assert_eq!(done.downloaded, 8 * MIB, "and it must be the whole file");
}
