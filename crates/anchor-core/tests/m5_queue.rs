//! M5 scenario tests: Queue, scheduler, speed limits, checksums, and settings.
//!
//! WRITTEN BEFORE IMPLEMENTATION (AGENTS.md "tests first").
//! These tests define the contract for Milestone 5 (plan 4.9, 4.10, 5, 9.4).
//! They are designed to compile cleanly and fail red until M5 is implemented.
//! Do not weaken or delete them.

mod common;

use std::path::Path;
use std::time::Duration;

use anchor_core::limiter::TokenBucket;
use anchor_core::{DownloadRequest, Engine, FailKind, JobState, Priority};
use anchor_testkit::{ChaosServer, KIB, MIB, verify_file};
use common::{config, engine, wait_for, wait_for_state};
use sha2::{Digest, Sha256};

const SEED: u64 = 55;

async fn engine_with_queue(
    data_dir: &Path,
    max_concurrent: usize,
    global_max_conns: usize,
) -> Engine {
    let mut cfg = config();
    cfg.max_concurrent_jobs = max_concurrent;
    cfg.global_max_conns = global_max_conns;
    cfg.max_conns = global_max_conns;
    Engine::open(cfg, data_dir)
        .await
        .expect("Engine::open must succeed")
}

// ---------------------------------------------------------------- Q1

/// Q1: Max concurrent jobs respected.
/// When max_concurrent_jobs is 2 and 5 jobs are enqueued, exactly 2 run concurrently
/// while the remaining 3 wait in Queued state. As active jobs finish or pause, queued
/// jobs automatically start.
#[tokio::test]
async fn q1_max_concurrent_jobs_respected() {
    let srv = ChaosServer::start().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_queue(data.path(), 2, 4).await;

    let mut handles = Vec::new();
    for i in 0..5 {
        let res = srv
            .file(&format!("q1/{i}.bin"))
            .size(2 * MIB)
            .seed(SEED + i as u64)
            .per_conn_rate(256 * KIB) // paced so jobs stay active while others queue
            .build();
        let job = eng
            .enqueue(DownloadRequest::new(res.url(), dir.path()))
            .await
            .unwrap();
        handles.push(job);
    }

    // Give scheduler a tick to assign initial slots
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Check states: exactly 2 should be active (Downloading/Probing), 3 should be Queued
    let snapshots = eng.snapshot().await.unwrap();
    let active_count = snapshots
        .iter()
        .filter(|s| matches!(s.state, JobState::Downloading | JobState::Probing))
        .count();
    let queued_count = snapshots
        .iter()
        .filter(|s| s.state == JobState::Queued)
        .count();

    assert_eq!(
        active_count, 2,
        "exactly max_concurrent_jobs (2) may be active at once"
    );
    assert_eq!(queued_count, 3, "remaining 3 jobs must be in Queued state");

    // Pause one of the active jobs; one queued job must automatically transition to active
    let active_id = snapshots
        .iter()
        .find(|s| matches!(s.state, JobState::Downloading | JobState::Probing))
        .unwrap()
        .id
        .clone();
    let active_job = eng.job(&active_id).await.unwrap();
    active_job.pause().await.unwrap();
    wait_for_state(&active_job, JobState::Paused).await;

    // Wait for the scheduler to promote a queued job
    let promoted = wait_for(&handles[2], |s| {
        matches!(s.state, JobState::Downloading | JobState::Probing)
    })
    .await;
    assert!(
        matches!(promoted.state, JobState::Downloading | JobState::Probing),
        "a queued job must be promoted when an active slot frees up"
    );
}

// ---------------------------------------------------------------- Q2

/// Q2: Priority ordering.
/// Queued jobs with higher priority are scheduled ahead of lower priority jobs,
/// respecting FIFO within the same priority tier.
#[tokio::test]
async fn q2_priority_ordering() {
    let srv = ChaosServer::start().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_queue(data.path(), 1, 2).await;

    // Job A runs immediately in the single active slot
    let res_a = srv
        .file("q2/a.bin")
        .size(MIB)
        .seed(SEED + 10)
        .per_conn_rate(512 * KIB)
        .build();
    let job_a = eng
        .enqueue(DownloadRequest::new(res_a.url(), dir.path()).with_priority(Priority::Normal))
        .await
        .unwrap();

    wait_for(&job_a, |s| {
        matches!(s.state, JobState::Downloading | JobState::Probing)
    })
    .await;

    // Enqueue B (Low), C (High), D (Normal) while A is active
    let res_b = srv.file("q2/b.bin").size(MIB).seed(SEED + 11).build();
    let job_b = eng
        .enqueue(DownloadRequest::new(res_b.url(), dir.path()).with_priority(Priority::Low))
        .await
        .unwrap();

    let res_c = srv.file("q2/c.bin").size(MIB).seed(SEED + 12).build();
    let job_c = eng
        .enqueue(DownloadRequest::new(res_c.url(), dir.path()).with_priority(Priority::High))
        .await
        .unwrap();

    let res_d = srv.file("q2/d.bin").size(MIB).seed(SEED + 13).build();
    let job_d = eng
        .enqueue(DownloadRequest::new(res_d.url(), dir.path()).with_priority(Priority::Normal))
        .await
        .unwrap();

    // Verify all B, C, D are currently queued
    assert_eq!(job_b.snapshot().await.unwrap().state, JobState::Queued);
    assert_eq!(job_c.snapshot().await.unwrap().state, JobState::Queued);
    assert_eq!(job_d.snapshot().await.unwrap().state, JobState::Queued);

    // When A finishes, High priority job C must start first!
    job_a.join().await.unwrap();

    let snap_c = wait_for(&job_c, |s| {
        matches!(
            s.state,
            JobState::Downloading | JobState::Probing | JobState::Completed
        )
    })
    .await;
    assert!(
        matches!(
            snap_c.state,
            JobState::Downloading | JobState::Probing | JobState::Completed
        ),
        "High priority job C must start next"
    );
    assert_eq!(
        job_b.snapshot().await.unwrap().state,
        JobState::Queued,
        "Low priority job B must remain queued"
    );

    // When C finishes, Normal priority job D must start before Low priority job B!
    job_c.join().await.unwrap();
    let snap_d = wait_for(&job_d, |s| {
        matches!(
            s.state,
            JobState::Downloading | JobState::Probing | JobState::Completed
        )
    })
    .await;
    assert!(
        matches!(
            snap_d.state,
            JobState::Downloading | JobState::Probing | JobState::Completed
        ),
        "Normal priority job D must start before Low priority job B"
    );

    // Finally after D finishes, Low priority job B starts
    job_d.join().await.unwrap();
    let snap_b = wait_for(&job_b, |s| {
        matches!(
            s.state,
            JobState::Downloading | JobState::Probing | JobState::Completed
        )
    })
    .await;
    assert!(
        matches!(
            snap_b.state,
            JobState::Downloading | JobState::Probing | JobState::Completed
        ),
        "Low priority job B must start after higher priorities finish"
    );
    job_b.join().await.unwrap();
}

// ---------------------------------------------------------------- Q3

/// Q3: Per-job speed limit accuracy under virtual clock.
/// NOTE: Wall-clock rate tests are a major CI flake risk on loaded runners.
/// This test uses `tokio::time::pause()` to test the token-bucket rate limiter
/// deterministically with virtual clock ticks, asserting token consumption matches
/// the configured rate without wall-clock dependence.
#[tokio::test]
async fn q3_per_job_speed_limit() {
    tokio::time::pause();

    let rate = 1024 * 1024; // 1 MiB/s
    let capacity = 2 * 1024 * 1024; // 2 MiB burst
    let mut bucket = TokenBucket::new(rate, capacity);

    // Initially has full capacity
    assert!(bucket.try_acquire(capacity));
    assert!(!bucket.try_acquire(1), "bucket exhausted until time passes");

    // Advance virtual clock by 500 ms -> should replenish 512 KiB
    tokio::time::advance(Duration::from_millis(500)).await;
    assert!(bucket.try_acquire(512 * 1024));
    assert!(!bucket.try_acquire(1));

    // Advance virtual clock by 1.0 s -> should replenish 1 MiB
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(bucket.try_acquire(1024 * 1024));
    assert!(!bucket.try_acquire(1));

    // Bucket now has 0 tokens. Test async acquire of 1 MiB: takes exactly 1s
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        bucket.acquire(1024 * 1024).await;
        let _ = tx.send(());
    });

    // Advance 500ms: not yet enough
    tokio::time::advance(Duration::from_millis(500)).await;
    tokio::task::yield_now().await;
    assert!(rx.try_recv().is_err(), "must still be waiting after 500ms");

    // Advance another 500ms: now 1s has elapsed, acquire completes
    tokio::time::advance(Duration::from_millis(500)).await;
    tokio::time::timeout(Duration::from_millis(100), &mut rx)
        .await
        .expect("must complete after 1s of virtual time")
        .expect("channel recv");

    // Engine integration: job enqueued with speed_limit must report it in snapshot
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("q3.bin").size(MIB).build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine(data.path()).await;
    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()).with_speed_limit(rate))
        .await
        .unwrap();
    assert_eq!(
        job.snapshot().await.unwrap().speed_limit,
        Some(rate),
        "engine job snapshot must report configured speed limit"
    );
}

// ---------------------------------------------------------------- Q4

/// Q4: Global speed limit accuracy under virtual clock.
/// A shared token bucket paces aggregate consumption across multiple workers,
/// ensuring total throughput across all concurrent jobs does not exceed the global limit.
#[tokio::test]
async fn q4_global_speed_limit() {
    tokio::time::pause();

    let global_rate = 2 * 1024 * 1024; // 2 MiB/s aggregate
    let global_capacity = 2 * 1024 * 1024;
    let limiter = anchor_core::limiter::SharedLimiter::new(global_rate, global_capacity);

    // Exhaust initial capacity
    assert!(limiter.try_acquire(global_capacity).await);
    assert!(!limiter.try_acquire(1).await);

    // Two concurrent workers each attempting to acquire 1 MiB
    let lim1 = limiter.clone();
    let lim2 = limiter.clone();

    let t1 = tokio::spawn(async move {
        lim1.acquire(1024 * 1024).await;
    });
    let t2 = tokio::spawn(async move {
        lim2.acquire(1024 * 1024).await;
    });

    // Advancing 500ms replenishes 1 MiB: first worker completes
    tokio::time::advance(Duration::from_millis(500)).await;
    tokio::task::yield_now().await;

    // Advancing another 500ms replenishes second 1 MiB: second worker completes
    tokio::time::advance(Duration::from_millis(500)).await;
    t1.await.unwrap();
    t2.await.unwrap();
}

// ---------------------------------------------------------------- Q5

/// Q5: Connection budget across jobs.
/// Total active HTTP connections across all running jobs must not exceed `global_max_conns`.
#[tokio::test]
async fn q5_connection_budget_across_jobs() {
    let srv = ChaosServer::start().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();

    // Global cap of 4 total connections across the engine
    let eng = engine_with_queue(data.path(), 3, 4).await;

    let res1 = srv
        .file("q5/1.bin")
        .size(4 * MIB)
        .seed(SEED + 21)
        .per_conn_rate(256 * KIB)
        .build();
    let res2 = srv
        .file("q5/2.bin")
        .size(4 * MIB)
        .seed(SEED + 22)
        .per_conn_rate(256 * KIB)
        .build();

    let j1 = eng
        .enqueue(DownloadRequest::new(res1.url(), dir.path()))
        .await
        .unwrap();
    let j2 = eng
        .enqueue(DownloadRequest::new(res2.url(), dir.path()))
        .await
        .unwrap();

    j1.join().await.unwrap();
    j2.join().await.unwrap();

    // The cap is about connections at once, not about how many sockets the run opened: the add's
    // size check and the identity read each take one of their own, so counting them would measure
    // the conversation instead of the ceiling.
    let peak = srv.peak_concurrency();
    assert!(
        peak <= 4,
        "the server saw {peak} transfers at once; the global connection cap is 4"
    );
}

// ---------------------------------------------------------------- Q6

/// Q6: Graceful degradation under global connection cap (Egypt scenario).
/// When global connection cap is reached by an existing job, and a new job starts,
/// the new job receives at least 1 connection (is not starved), and the existing job
/// sheds connection(s) to accommodate it.
#[tokio::test]
async fn q6_graceful_degradation_under_global_cap() {
    let srv = ChaosServer::start().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();

    // Global cap = 4 connections
    let eng = engine_with_queue(data.path(), 2, 4).await;

    let res1 = srv
        .file("q6/heavy.bin")
        .size(8 * MIB)
        .seed(SEED + 31)
        .per_conn_rate(128 * KIB)
        .build();
    let j1 = eng
        .enqueue(DownloadRequest::new(res1.url(), dir.path()))
        .await
        .unwrap();

    // Heavy job gets started and consumes available connection budget
    wait_for(&j1, |s| s.downloaded >= 256 * KIB).await;

    // User adds a new download while heavy job is running
    let res2 = srv
        .file("q6/urgent.bin")
        .size(2 * MIB)
        .seed(SEED + 32)
        .per_conn_rate(256 * KIB)
        .build();
    let j2 = eng
        .enqueue(DownloadRequest::new(res2.url(), dir.path()))
        .await
        .unwrap();

    // Second job must not be starved: must make active progress while job 1 is running
    let j2_progress = wait_for(&j2, |s| s.downloaded > 0).await;
    assert!(
        j2_progress.downloaded > 0,
        "new job must receive connections and make progress"
    );

    // Both jobs finish successfully
    j1.join().await.unwrap();
    j2.join().await.unwrap();

    // Same measure as Q5, and the same reason: the two jobs together must never run more
    // transfers at once than the cap allows.
    let peak = srv.peak_concurrency();
    assert!(
        peak <= 4,
        "the server saw {peak} transfers at once across both jobs; the cap is 4"
    );
}

// ---------------------------------------------------------------- Q7

/// Q7: pause_all and resume_all.
/// Engine operations halt all active and queued jobs into Paused, and reactivate them.
#[tokio::test]
async fn q7_pause_all_and_resume_all() {
    let srv = ChaosServer::start().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_queue(data.path(), 2, 4).await;

    let res1 = srv
        .file("q7/1.bin")
        .size(2 * MIB)
        .seed(SEED + 41)
        .per_conn_rate(256 * KIB)
        .build();
    let res2 = srv
        .file("q7/2.bin")
        .size(2 * MIB)
        .seed(SEED + 42)
        .per_conn_rate(256 * KIB)
        .build();
    let res3 = srv
        .file("q7/3.bin")
        .size(2 * MIB)
        .seed(SEED + 43)
        .per_conn_rate(256 * KIB)
        .build();

    let j1 = eng
        .enqueue(DownloadRequest::new(res1.url(), dir.path()))
        .await
        .unwrap();
    let j2 = eng
        .enqueue(DownloadRequest::new(res2.url(), dir.path()))
        .await
        .unwrap();
    let j3 = eng
        .enqueue(DownloadRequest::new(res3.url(), dir.path()))
        .await
        .unwrap();

    // Wait until jobs are active/queued
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Pause all jobs
    eng.pause_all().await.unwrap();

    let snap1 = j1.snapshot().await.unwrap();
    let snap2 = j2.snapshot().await.unwrap();
    let snap3 = j3.snapshot().await.unwrap();

    assert_eq!(snap1.state, JobState::Paused);
    assert_eq!(snap2.state, JobState::Paused);
    assert_eq!(snap3.state, JobState::Paused);

    // Resume all jobs
    eng.resume_all().await.unwrap();

    // All jobs should resume, respect concurrency, and finish cleanly
    j1.join().await.unwrap();
    j2.join().await.unwrap();
    j3.join().await.unwrap();
}

// ---------------------------------------------------------------- CHK1

/// CHK1: Checksum verification happy path.
/// When expected checksum is provided, completion phase validates the hash,
/// enters Verifying state (plan 4.10), publishes the final file atomically,
/// and marks state Completed.
#[tokio::test]
async fn chk1_checksum_verification_happy_path() {
    let srv = ChaosServer::start().await.unwrap();
    let size = MIB;
    let seed = SEED + 51;
    let res = srv.file("chk1.bin").size(size).seed(seed).build();

    // Compute expected SHA-256 hash using testkit content generation
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; size as usize];
    anchor_testkit::content::fill(seed, 0, &mut buf);
    hasher.update(&buf);
    let expected_hex = format!("{:x}", hasher.finalize());

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine(data.path()).await;

    let req = DownloadRequest::new(res.url(), dir.path()).with_checksum("sha256", &expected_hex);

    let job = eng.enqueue(req).await.unwrap();
    let snap_verifying = wait_for(&job, |s| s.state == JobState::Verifying).await;
    assert_eq!(
        snap_verifying.state,
        JobState::Verifying,
        "job must transition to Verifying state during checksum calculation"
    );
    let done = job.join().await.unwrap();

    assert_eq!(done.size, size);
    assert!(
        dir.path().join("chk1.bin").exists(),
        "final file must be published on matching checksum"
    );
    verify_file(&done.path, seed, size).unwrap();
}

// ---------------------------------------------------------------- CHK2

/// CHK2: Checksum mismatch fails and preserves part file.
/// When downloaded bytes do not match expected checksum, the job transitions
/// to Failed(FailKind::ChecksumMismatch), does NOT publish the final file,
/// and preserves the .anchor part file for inspection.
#[tokio::test]
async fn chk2_checksum_mismatch_fails_and_preserves_part() {
    let srv = ChaosServer::start().await.unwrap();
    let size = MIB;
    let seed = SEED + 52;
    let res = srv.file("chk2.bin").size(size).seed(seed).build();

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine(data.path()).await;

    // Provide completely incorrect checksum
    let wrong_hex = "0000000000000000000000000000000000000000000000000000000000000000";
    let req = DownloadRequest::new(res.url(), dir.path()).with_checksum("sha256", wrong_hex);

    let job = eng.enqueue(req).await.unwrap();
    let snap = wait_for(&job, |s| {
        matches!(s.state, JobState::Failed(_) | JobState::Completed)
    })
    .await;

    assert_eq!(
        snap.state,
        JobState::Failed(FailKind::ChecksumMismatch),
        "job must fail with ChecksumMismatch on corrupted or wrong hash"
    );

    // Invariant I4: atomic publication - bad file must never be published under final name
    assert!(
        !dir.path().join("chk2.bin").exists(),
        "final file must not exist on checksum failure"
    );

    // Part file must remain preserved
    let part_path = snap
        .part_path
        .expect("part_path must be present in snapshot");
    assert!(
        part_path.exists(),
        "part file must be preserved on checksum mismatch"
    );
}

// ---------------------------------------------------------------- SET1

/// SET1: Settings persistence across engine restarts.
/// Settings stored in SQLite survive drop(engine) and are readable by a new engine instance.
#[tokio::test]
async fn set1_settings_persistence() {
    let data = tempfile::tempdir().unwrap();

    {
        let eng = engine(data.path()).await;
        eng.set_setting("speed_limit_global", "2097152")
            .await
            .unwrap();
        eng.set_setting("max_concurrent_jobs", "5").await.unwrap();
        assert_eq!(
            eng.get_setting("speed_limit_global").await.unwrap(),
            Some("2097152".to_string())
        );
        drop(eng);
    }

    // Restore engine on same data directory
    let eng = engine(data.path()).await;
    assert_eq!(
        eng.get_setting("speed_limit_global").await.unwrap(),
        Some("2097152".to_string()),
        "settings must persist across engine restarts"
    );
    assert_eq!(
        eng.get_setting("max_concurrent_jobs").await.unwrap(),
        Some("5".to_string()),
        "settings must persist across engine restarts"
    );
    assert_eq!(
        eng.get_setting("non_existent_key").await.unwrap(),
        None,
        "unknown setting returns None"
    );
}
