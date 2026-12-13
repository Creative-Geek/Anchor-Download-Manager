//! Step 6 scenario test: SEG1, the per-range telemetry the Connections tab draws (ADR-0017).
//!
//! Drives the engine only through its public API and a `ChaosServer`, and reads the snapshot
//! the host maps to the wire: whatever the tab can draw must be what the engine actually did.

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use anchor_core::segments::{ConnectionState, SegmentState, TELEMETRY_CAP};
use anchor_core::{DownloadRequest, Engine, JobSnapshot, JobState};
use anchor_testkit::{ChaosServer, MIB, verify_file};

const SEED: u64 = 42;

async fn engine_with_conns(data_dir: &Path, max_conns: usize) -> Engine {
    let mut cfg = common::config();
    cfg.max_conns = max_conns;
    Engine::open(cfg, data_dir)
        .await
        .expect("Engine::open must succeed")
}

/// Every property the tab relies on, checked against one snapshot.
struct Observed {
    samples: usize,
    max_active: usize,
    saw_two_at_once: bool,
    tiled: bool,
    sums_match: bool,
    conn_sums_match: bool,
    conn_ids_valid: bool,
    saw_receiving: bool,
    bounded: bool,
}

/// SEG1: during a four-connection run the snapshot's ranges are the real ranges in flight.
///
/// The list must tile the file exactly (I3: no gap, no overlap), its byte sums must equal the
/// job's progress, it must stay within the payload cap (I8), and the number of ranges with a
/// worker on them must be the connection count the server actually saw — at least two at once
/// (this is a multi-connection run), never more than the server had in flight.
#[tokio::test]
async fn seg1_snapshot_ranges_track_the_real_connection_set() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    let res = srv
        .file("seg1.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(MIB)
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_conns(data.path(), 4).await;

    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();

    let mut seen = Observed {
        samples: 0,
        max_active: 0,
        saw_two_at_once: false,
        tiled: true,
        sums_match: true,
        conn_sums_match: true,
        conn_ids_valid: true,
        saw_receiving: false,
        bounded: true,
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    let final_snapshot: JobSnapshot = loop {
        let snap = job.snapshot().await.expect("snapshot must succeed");
        if !snap.segments.is_empty() {
            seen.samples += 1;
            seen.tiled &= range_list_tiles(&snap);
            seen.sums_match &= snap.segments.iter().map(|s| s.done).sum::<u64>() == snap.downloaded;
            if !snap.connections.is_empty() {
                seen.conn_sums_match &=
                    snap.connections.iter().map(|c| c.downloaded).sum::<u64>() == snap.downloaded;
                seen.conn_ids_valid &= snap.connections.len() <= 4
                    && snap
                        .connections
                        .iter()
                        .enumerate()
                        .all(|(i, c)| c.id == i + 1);
                seen.saw_receiving |= snap
                    .connections
                    .iter()
                    .any(|c| c.state == ConnectionState::Receiving);
            }
            seen.bounded &= snap.segments.len() <= TELEMETRY_CAP;
            let active = snap
                .segments
                .iter()
                .filter(|s| s.state == SegmentState::Active)
                .count();
            seen.max_active = seen.max_active.max(active);
            seen.saw_two_at_once |= active >= 2;
        }
        if matches!(
            snap.state,
            JobState::Completed | JobState::Failed(_) | JobState::Cancelled
        ) {
            break snap;
        }
        assert!(
            Instant::now() < deadline,
            "the download did not finish within 60 s"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    let done = job.join().await.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();

    assert!(
        seen.samples >= 2,
        "expected several snapshots with a plan, saw {}",
        seen.samples
    );
    assert!(
        seen.tiled,
        "the ranges must tile the file exactly on every snapshot"
    );
    assert!(
        seen.sums_match,
        "the ranges' bytes must add up to the job's progress"
    );
    assert!(
        seen.conn_sums_match,
        "the connection slots' cumulative bytes must add up to the job's progress"
    );
    assert!(
        seen.conn_ids_valid,
        "connection slot IDs must be 1..=N and bounded by max_conns"
    );
    assert!(
        seen.saw_receiving,
        "connection slots must report Receiving data... while transferring"
    );
    assert!(seen.bounded, "the payload must stay within the cap");
    assert!(
        seen.saw_two_at_once,
        "a four-connection run must report two ranges in flight at once"
    );
    let peak = res.stats().peak_concurrency();
    assert!(
        peak >= 2,
        "the server must have served concurrent requests, peak {peak}"
    );
    assert!(
        seen.max_active <= peak,
        "the engine reported {} worker ranges but the server only ever had {peak} in flight",
        seen.max_active
    );
    assert!(
        final_snapshot
            .segments
            .iter()
            .all(|s| s.state != SegmentState::Active),
        "a finished job must not report ranges as still transferring"
    );
    assert!(
        !final_snapshot.connections.is_empty()
            && final_snapshot.connections.iter().all(
                |c| c.state == ConnectionState::Completed && c.state.info_str() == "Completed."
            ),
        "a finished job must report all connection slots as Completed."
    );
}

/// The ranges start at byte 0, are adjacent, and reach the file's end: the tab can draw every
/// byte once (I3 on the wire).
fn range_list_tiles(snap: &JobSnapshot) -> bool {
    if snap.segments[0].start != 0 {
        return false;
    }
    if snap.segments.windows(2).any(|w| w[0].end + 1 != w[1].start) {
        return false;
    }
    match snap.total {
        Some(total) => snap.segments[snap.segments.len() - 1].end + 1 == total,
        None => true,
    }
}
