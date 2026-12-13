//! M2 durability invariant I2: R3 (bytes lost after checkpoint).
//!
//! WRITTEN BEFORE THE IMPLEMENTATION (AGENTS.md "tests first").

mod common;

use std::io::{Seek, SeekFrom, Write};

use anchor_core::{DownloadRequest, JobState};
use anchor_testkit::{ChaosServer, MIB, verify_file};
use common::{engine, part_file, wait_for_state, watched};

const SEED: u64 = 53;

// ---------------------------------------------------------------- R3

/// R3 pause is a checkpoint boundary. Damage every byte after the reported committed prefix;
/// resume may re-fetch the tail (or restart entirely), but may not skip the damage (I2).
#[tokio::test]
async fn r3_resume_never_skips_bytes_lost_after_checkpoint() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 8 * MIB;
    let res = srv.file("r3.bin").size(size).seed(SEED).build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let engine = engine(data.path()).await;

    let (req, mut watch) = watched(DownloadRequest::new(res.url(), dir.path()));
    let job = engine.enqueue(req).await.unwrap();
    assert!(watch.reached(size / 2).await, "job never reached 50%");
    job.pause().await.unwrap();
    let paused = wait_for_state(&job, JobState::Paused).await;

    let committed = paused.downloaded;
    let part = part_file(dir.path());

    // Zero only bytes beyond the reported pause checkpoint. If the DB claimed those bytes
    // were done, they would stay zero and the final file would fail verification.
    let mut file = std::fs::OpenOptions::new().write(true).open(&part).unwrap();
    file.seek(SeekFrom::Start(committed)).unwrap();
    let zeros = vec![0u8; (size - committed) as usize];
    file.write_all(&zeros).unwrap();
    file.sync_all().unwrap();
    drop(file);

    job.resume().await.unwrap();
    let done = job.join().await.unwrap();
    verify_file(&done.path, SEED, size).unwrap();
}
