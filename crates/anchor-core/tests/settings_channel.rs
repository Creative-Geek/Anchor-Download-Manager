//! SET1/SET2: the settings control channel (plan step 3, ADR-0013).
//!
//! SET1 — settings survive a restart: what `set_setting` persisted is applied to a *new*
//! engine opened on the same data dir, without the caller re-applying anything.
//! SET2 — `max_concurrent_jobs` is honoured by the queue *at runtime*: raising it lets a
//! queued job start without a restart.

mod common;

use std::time::Duration;

use anchor_core::{DownloadRequest, Engine, EngineConfig, JobState};
use anchor_testkit::{ChaosServer, KIB, MIB};
use common::{config, wait_for};

const SEED: u64 = 73;

fn engine_config(max_concurrent: usize, global_max_conns: usize) -> EngineConfig {
    let mut cfg = config();
    cfg.max_concurrent_jobs = max_concurrent;
    cfg.global_max_conns = global_max_conns;
    cfg.max_conns = global_max_conns;
    cfg
}

#[tokio::test]
async fn set1_settings_survive_restart() {
    let data = tempfile::tempdir().unwrap();

    {
        let eng = Engine::open(engine_config(3, 4), data.path())
            .await
            .unwrap();
        eng.set_setting("max_concurrent_jobs", "1").await.unwrap();
        eng.set_setting("max_conns_per_file", "2").await.unwrap();
        assert_eq!(
            eng.max_concurrent_jobs(),
            1,
            "a live engine applies the change immediately"
        );
        assert_eq!(eng.max_conns_per_file(), 2);
    }

    let eng = Engine::open(engine_config(3, 4), data.path())
        .await
        .unwrap();
    assert_eq!(
        eng.max_concurrent_jobs(),
        1,
        "the stored value must win over the config default on reopen"
    );
    assert_eq!(eng.max_conns_per_file(), 2);
    assert_eq!(
        eng.get_setting("max_concurrent_jobs")
            .await
            .unwrap()
            .as_deref(),
        Some("1"),
        "the row itself is still readable through the store"
    );
}

#[tokio::test]
async fn set2_runtime_max_concurrent_jobs_honoured_by_the_queue() {
    let srv = ChaosServer::start().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = Engine::open(engine_config(1, 4), data.path())
        .await
        .unwrap();

    let mut handles = Vec::new();
    for i in 0..2 {
        let res = srv
            .file(&format!("set2/{i}.bin"))
            .size(2 * MIB)
            .seed(SEED + i as u64)
            .per_conn_rate(128 * KIB) // paced: still running when the setting changes
            .build();
        handles.push(
            eng.enqueue(DownloadRequest::new(res.url(), dir.path()))
                .await
                .unwrap(),
        );
    }

    tokio::time::sleep(Duration::from_millis(150)).await;
    let snapshots = eng.snapshot().await.unwrap();
    let active = snapshots
        .iter()
        .filter(|s| matches!(s.state, JobState::Downloading | JobState::Probing))
        .count();
    let queued = snapshots
        .iter()
        .filter(|s| s.state == JobState::Queued)
        .count();
    assert_eq!(active, 1, "one slot before the change");
    assert_eq!(queued, 1, "the second job waits in the queue");

    eng.set_setting("max_concurrent_jobs", "2").await.unwrap();

    let promoted = wait_for(&handles[1], |s| {
        matches!(s.state, JobState::Downloading | JobState::Probing)
    })
    .await;
    assert!(
        matches!(promoted.state, JobState::Downloading | JobState::Probing),
        "raising max_concurrent_jobs must promote a queued job without a restart"
    );
}

#[tokio::test]
async fn set3_lowering_queues_the_newest_active_jobs() {
    let srv = ChaosServer::start().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = Engine::open(engine_config(2, 4), data.path())
        .await
        .unwrap();

    let res = srv
        .file("set3/first.bin")
        .size(2 * MIB)
        .seed(SEED + 10)
        .per_conn_rate(128 * KIB)
        .build();
    let first = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    // Distinct `created_at` seconds, so "first added" wins deterministically.
    tokio::time::sleep(Duration::from_millis(1100)).await;

    let res2 = srv
        .file("set3/second.bin")
        .size(2 * MIB)
        .seed(SEED + 11)
        .per_conn_rate(128 * KIB)
        .build();
    let second = eng
        .enqueue(DownloadRequest::new(res2.url(), dir.path()))
        .await
        .unwrap();
    wait_for(&first, |s| s.state == JobState::Downloading).await;
    wait_for(&second, |s| s.state == JobState::Downloading).await;

    eng.set_setting("max_concurrent_jobs", "1").await.unwrap();

    assert_eq!(
        first.snapshot().await.unwrap().state,
        JobState::Downloading,
        "the first-added job keeps its slot"
    );
    assert_eq!(
        second.snapshot().await.unwrap().state,
        JobState::Queued,
        "the newer job is torn down to Queued instead of running anyway"
    );

    // A freed slot starts the demoted job again from its checkpoint.
    first.pause().await.unwrap();
    let promoted = wait_for(&second, |s| s.state == JobState::Downloading).await;
    assert_eq!(promoted.state, JobState::Downloading);
}

#[tokio::test]
async fn set4_adds_respect_a_runtime_lowering() {
    let srv = ChaosServer::start().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = Engine::open(engine_config(3, 4), data.path())
        .await
        .unwrap();

    // The owner's repro: the limit is lowered before the adds, so the first add takes the
    // only slot and the second must wait instead of starting anyway.
    eng.set_setting("max_concurrent_jobs", "1").await.unwrap();

    let mut handles = Vec::new();
    for i in 0..2 {
        let res = srv
            .file(&format!("set4/{i}.bin"))
            .size(2 * MIB)
            .seed(SEED + 20 + i as u64)
            .per_conn_rate(128 * KIB)
            .build();
        handles.push(
            eng.enqueue(DownloadRequest::new(res.url(), dir.path()))
                .await
                .unwrap(),
        );
    }

    assert_eq!(
        handles[0].snapshot().await.unwrap().state,
        JobState::Downloading
    );
    assert_eq!(
        handles[1].snapshot().await.unwrap().state,
        JobState::Queued,
        "an add under the lowered limit must not start concurrently"
    );
}

#[tokio::test]
async fn set5_resuming_waits_for_a_slot() {
    let srv = ChaosServer::start().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = Engine::open(engine_config(1, 4), data.path())
        .await
        .unwrap();

    let res = srv
        .file("set5/paused.bin")
        .size(2 * MIB)
        .seed(SEED + 30)
        .per_conn_rate(128 * KIB)
        .build();
    let mut req = DownloadRequest::new(res.url(), dir.path());
    req.paused = true;
    let paused = eng.enqueue(req).await.unwrap();
    assert_eq!(paused.snapshot().await.unwrap().state, JobState::Paused);

    let res2 = srv
        .file("set5/active.bin")
        .size(2 * MIB)
        .seed(SEED + 31)
        .per_conn_rate(128 * KIB)
        .build();
    let active = eng
        .enqueue(DownloadRequest::new(res2.url(), dir.path()))
        .await
        .unwrap();
    wait_for(&active, |s| s.state == JobState::Downloading).await;

    // Resume goes through the queue: with the only slot taken, the job waits as Queued.
    eng.resume_job(paused.id()).await.unwrap();
    assert_eq!(paused.snapshot().await.unwrap().state, JobState::Queued);
    assert_eq!(
        active.snapshot().await.unwrap().state,
        JobState::Downloading
    );

    // A freed slot starts it.
    active.pause().await.unwrap();
    let resumed = wait_for(&paused, |s| s.state == JobState::Downloading).await;
    assert_eq!(resumed.state, JobState::Downloading);
}
