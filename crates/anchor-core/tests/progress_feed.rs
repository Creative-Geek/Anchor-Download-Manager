//! ADR-0032: the engine publishes one wake per snapshot, and the host's feed reads that
//! instead of sampling on a clock. These tests pin the engine half: a job's own progress wakes
//! `progress_feed`, and a paused world stops publishing.

use std::time::Duration;

use anchor_core::{DownloadRequest, Engine, EngineConfig, JobState};
use anchor_testkit::{ChaosServer, KIB, MIB};

/// Waits for a wake, failing the test rather than hanging when none comes.
async fn next_wake(feed: &mut tokio::sync::watch::Receiver<u64>, budget: Duration) -> bool {
    tokio::time::timeout(budget, feed.changed()).await.is_ok()
}

#[tokio::test]
async fn progress_feed_wakes_with_the_bytes_and_goes_quiet_when_paused() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("feed.bin")
        .size(8 * MIB)
        .seed(7)
        .per_conn_rate(2 * MIB)
        .build();

    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(EngineConfig::default(), dir.path())
        .await
        .unwrap();
    let mut feed = engine.progress_feed();

    let job = engine
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();

    // Progress steps are 256 KiB; at 2 MiB/s a wake lands several times a second, far inside
    // the budget. Two in a row prove the counter keeps moving, not just the first publish.
    assert!(next_wake(&mut feed, Duration::from_secs(5)).await);
    assert!(next_wake(&mut feed, Duration::from_secs(5)).await);

    job.pause().await.unwrap();
    // The pause settles through `Pausing` and publishes on the way; drain wakes until the
    // engine has been quiet long enough to rule out a periodic clock behind the signal.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if !next_wake(&mut feed, Duration::from_millis(500)).await {
            break;
        }
    }
    let snap = job.snapshot().await.unwrap();
    assert_eq!(snap.state, JobState::Paused, "the job is settled");
    assert!(
        !next_wake(&mut feed, Duration::from_millis(1200)).await,
        "a paused engine publishes nothing; the feed's wakes come from progress, not a clock"
    );

    engine.shutdown();
}

/// ADR-0051: a slow download must still tell the feed it is alive. At 128 KiB/s the 256 KiB byte
/// step alone would wake once every two seconds, so a wake inside ~1.3 s can only be the floor.
#[tokio::test]
async fn a_slow_download_still_wakes_the_feed_once_a_second() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("slow-feed.bin")
        .size(2 * MIB)
        .seed(9)
        .per_conn_rate(128 * KIB)
        .build();

    let dir = tempfile::tempdir().unwrap();
    // One connection, so the only thing that can wake the feed inside a byte step is the floor.
    let cfg = EngineConfig {
        max_conns: 1,
        ..EngineConfig::default()
    };
    let engine = Engine::open(cfg, dir.path()).await.unwrap();
    let mut feed = engine.progress_feed();
    let job = engine
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();

    let started = tokio::time::Instant::now();
    let mut last = started;
    let mut gaps = Vec::new();
    while started.elapsed() < Duration::from_secs(3) {
        if !next_wake(&mut feed, Duration::from_millis(1600)).await {
            break;
        }
        let now = tokio::time::Instant::now();
        gaps.push(now.duration_since(last));
        last = now;
    }

    assert!(
        gaps.len() >= 2,
        "a running pass must keep waking the feed, saw {gaps:?}"
    );
    let worst = gaps.iter().max().copied().unwrap();
    assert!(
        worst <= Duration::from_millis(1300),
        "the 1 s floor must bound the gap, saw {worst:?} in {gaps:?}"
    );
    assert_eq!(
        job.snapshot().await.unwrap().state,
        JobState::Downloading,
        "the job is still running, so the wakes above are the heartbeat"
    );
    engine.shutdown();
}
