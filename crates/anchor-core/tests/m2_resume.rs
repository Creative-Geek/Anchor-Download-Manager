//! M2 resume scenarios driven through the job API: R1, R5, R7, R8, R10 (plan 9.4).
//!
//! These pin pause/resume behaviour and the no-clobber guarantee while a job is in flight.
//! WRITTEN BEFORE THE IMPLEMENTATION (AGENTS.md "tests first"): they fail until M2 lands.
//! Do not weaken them; flag anything wrong to the human.

mod common;

use anchor_core::{DownloadRequest, Engine, EngineConfig, JobState, Probe};
use anchor_testkit::{ChaosServer, MIB, Ranges, verify_file};
use common::{engine, listing, wait_for_state, wait_terminal, watched};

const SEED: u64 = 31;
const FORTY_PERCENT: f64 = 0.40;

// ---------------------------------------------------------------- R1

/// R1 pause at 40% → resume: the job completes, the final bytes verify, and the server is
/// not asked for more than the file plus about one checkpoint of overlap.
#[tokio::test]
async fn r1_pause_at_40_percent_then_resume_completes() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 8 * MIB;
    // Throttled so 40% is reached well before the transfer ends and `pause` reliably lands
    // mid-download rather than racing a completed job.
    let res = srv
        .file("r1.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(8 * MIB)
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let engine = engine(data.path()).await;

    let (req, mut watch) = watched(DownloadRequest::new(res.url(), dir.path()));
    let job = engine.enqueue(req).await.unwrap();

    let target = (size as f64 * FORTY_PERCENT) as u64;
    assert!(watch.reached(target).await, "never reached 40% of {size}");

    job.pause().await.unwrap();
    let paused = wait_for_state(&job, JobState::Paused).await;
    assert_eq!(
        paused.state,
        JobState::Paused,
        "pause must settle, not hang"
    );

    // Nothing is published while the bytes are still in a part file (I2).
    assert!(
        !dir.path().join("r1.bin").exists(),
        "a paused job must not publish its file"
    );

    job.resume().await.unwrap();
    let done = job.join().await.unwrap();
    assert_eq!(done.file_name, "r1.bin");
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();
    assert_eq!(
        listing(dir.path()),
        vec!["r1.bin"],
        "part file must be gone"
    );

    // Overlap: the resume request re-asks for the 64-byte seam window before the committed offset
    // (compared with the bytes on disk before anything is written) and serves no more than the
    // remaining bytes plus that window. Only the resume request is counted. The
    // paused connection can have pushed extra bytes into socket buffers before it was dropped; the
    // server counts those as served even though the engine never received them, so a
    // whole-transfer total is not a valid bound.
    let committed = paused.downloaded;
    let seam = 64u64.min(committed);
    let resume_reqs: Vec<_> = res
        .stats()
        .requests()
        .into_iter()
        .filter(|r| r.method == "GET" && matches!(r.range, Some((start, _)) if start > 0))
        .collect();
    assert_eq!(
        resume_reqs.len(),
        1,
        "expected exactly one resume request, found {resume_reqs:?}"
    );
    let resume = &resume_reqs[0];
    let start = resume.range.map(|(s, _)| s).unwrap_or(0);
    assert_eq!(
        start,
        committed - seam,
        "resume must re-fetch only the seam window before the committed offset, not restart"
    );
    let slack = 64 * 1024;
    assert!(
        resume.bytes_served <= size - committed + seam + slack,
        "resume served {} bytes for {} remaining plus a {seam}-byte seam; limit {}",
        resume.bytes_served,
        size - committed,
        size - committed + slack
    );
}

/// Regression: `join()` is read-only, so receiving it mid-transfer must not abort the
/// connection and re-request from the committed offset. It previously ended the attempt
/// like a pause, which made the next pass re-fetch bytes already on disk (observed as a
/// Windows CI overshoot of ~1.5 MB on an 8 MiB file).
#[tokio::test]
async fn r1_join_during_transfer_does_not_restart_the_connection() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 8 * MIB;
    let res = srv
        .file("r1join.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(8 * MIB)
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let engine = engine(data.path()).await;
    let (req, mut watch) = watched(DownloadRequest::new(res.url(), dir.path()));
    let job = engine.enqueue(req).await.unwrap();

    assert!(
        watch.reached(size / 4).await,
        "job never started transferring"
    );

    // Join while bytes are still flowing. `join` waits for completion, so this also proves
    // the transfer was not cut short by the join itself.
    let done = job.join().await.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();
    let settled = wait_terminal(&job).await;
    assert_eq!(
        settled.state,
        JobState::Completed,
        "join must not fail the job"
    );

    // One body request: joining never restarted the transfer. The probe, the identity check and
    // the transfer are all plain GETs now, so a body is recognised by the bytes it served rather
    // than by a Range header.
    let bodies: Vec<_> = res
        .stats()
        .requests()
        .into_iter()
        .filter(|r| r.method == "GET" && r.bytes_served > size / 2)
        .collect();
    assert_eq!(
        bodies.len(),
        1,
        "join must not re-request the file, found {bodies:?}"
    );
    assert!(
        bodies[0].bytes_served <= size + 64 * 1024,
        "join restarted the transfer: served {} for a {size}-byte file",
        bodies[0].bytes_served
    );
}

// ---------------------------------------------------------------- R5

/// R5 the part file disappears while paused: the job restarts from scratch, says so, and
/// still produces the right bytes.
#[tokio::test]
async fn r5_missing_part_file_restarts_with_an_explanation() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    // Throttled for the same reason as R1: the part file must still be mid-transfer when we
    // pause and delete it.
    let res = srv
        .file("r5.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(4 * MIB)
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let engine = engine(data.path()).await;

    let (req, mut watch) = watched(DownloadRequest::new(res.url(), dir.path()));
    let job = engine.enqueue(req).await.unwrap();
    assert!(watch.reached((size as f64 * FORTY_PERCENT) as u64).await);

    job.pause().await.unwrap();
    let paused = wait_for_state(&job, JobState::Paused).await;
    let part = paused
        .part_path
        .clone()
        .expect("a paused job has a part file");
    std::fs::remove_file(&part).unwrap();

    job.resume().await.unwrap();
    let after = job.snapshot().await.unwrap();
    assert!(
        after.detail.is_some(),
        "losing the part file must be explained, not silent"
    );
    assert_ne!(
        after.state,
        JobState::Paused,
        "resume must not leave it paused"
    );

    let done = job.join().await.unwrap();
    verify_file(&done.path, SEED, size).unwrap();
    assert_eq!(listing(dir.path()), vec!["r5.bin"]);
}

// ---------------------------------------------------------------- R7

/// R7 a thousand pause/resume toggles: no deadlock, no lost bytes, the file is still right.
#[tokio::test]
async fn r7_thousand_pause_resume_toggles_stay_correct() {
    const TOGGLES: usize = 1000;

    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    let res = srv.file("r7.bin").size(size).seed(SEED).build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let engine = engine(data.path()).await;

    let (req, _watch) = watched(DownloadRequest::new(res.url(), dir.path()));
    let job = engine.enqueue(req).await.unwrap();

    for i in 0..TOGGLES {
        // A toggle that never returns is a deadlock and must fail the test, not hang it.
        let result = if i % 2 == 0 {
            tokio::time::timeout(common::TIMEOUT, job.pause()).await
        } else {
            tokio::time::timeout(common::TIMEOUT, job.resume()).await
        };
        result
            .unwrap_or_else(|_| panic!("toggle {i} did not return"))
            .unwrap_or_else(|e| panic!("toggle {i} failed: {e}"));

        let state = job.snapshot().await.unwrap().state;
        if state == JobState::Completed || state == JobState::Cancelled {
            break; // the job finished mid-sweep; correctness is what this scenario is about
        }
    }

    // Whatever the sweep left behind, the job must still be able to finish.
    job.resume().await.unwrap();
    let done = job.join().await.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();
    assert_eq!(listing(dir.path()), vec!["r7.bin"]);
}

// ---------------------------------------------------------------- R8

/// R8 the server stops honouring `Range` between sessions. The engine must not overwrite at a
/// non-zero offset: it asks first, and a Yes restarts from zero. The published bytes must be
/// correct.
#[tokio::test]
async fn r8_resume_when_server_stops_honouring_ranges_is_safe() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    // Throttled so the pause lands before the transfer finishes.
    let res = srv
        .file("r8.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(4 * MIB)
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let engine = engine(data.path()).await;

    let (req, mut watch) = watched(DownloadRequest::new(res.url(), dir.path()));
    let job = engine.enqueue(req).await.unwrap();
    assert!(watch.reached((size as f64 * FORTY_PERCENT) as u64).await);

    job.pause().await.unwrap();
    wait_for_state(&job, JobState::Paused).await;

    // Same bytes, same validator, but `Range` is now ignored: a `200` full body answers a
    // ranged resume. A `200` cannot be written at a non-zero offset.
    let _changed = srv
        .file("r8.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(4 * MIB)
        .ranges(Ranges::Ignore)
        .build();

    job.resume().await.unwrap();
    let waiting = wait_for_state(&job, JobState::NeedsRestart).await;
    assert_eq!(waiting.state, JobState::NeedsRestart, "{waiting:?}");
    // The answer the GUI sends for Yes: reset the plan and fetch from byte 0.
    job.restart_from_zero(true).await.unwrap();
    let done = job.join().await.unwrap();
    verify_file(&done.path, SEED, size).unwrap();
    assert_eq!(listing(dir.path()), vec!["r8.bin"]);
}

// ---------------------------------------------------------------- R10

/// R10 two jobs resolving to the same name, at the same time: distinct part files, distinct
/// published names, both correct.
#[tokio::test]
async fn r10_two_jobs_with_the_same_name_do_not_collide() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 2 * MIB;
    let res = srv.file("r10.bin").size(size).seed(SEED).build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let engine = engine(data.path()).await;

    let first = engine
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    let second = engine
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();

    let (a, b) = tokio::join!(first.join(), second.join());
    let a = a.unwrap();
    let b = b.unwrap();

    assert_ne!(a.path, b.path, "both jobs claimed the same published path");
    verify_file(&a.path, SEED, size).unwrap();
    verify_file(&b.path, SEED, size).unwrap();

    let mut names = listing(dir.path());
    names.sort();
    assert_eq!(
        names,
        vec!["r10.bin", "r10_2.bin"],
        "one file per job, and no part file left behind"
    );
}

// ---------------------------------------------------------------- G2

/// A resume spends no request of its own: there is no preflight request before a resume, so the
/// answer to the ranged request is what the identity check reads. Before ADR-0064 the pass sent a
/// plain `GET` first, and on a single-use
/// link that is the request that spends the link.
#[tokio::test]
async fn a_resume_sends_no_probe_of_its_own() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 8 * MIB;
    let res = srv
        .file("g2.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(8 * MIB)
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let engine = engine(data.path()).await;

    // The browser's thin facts: a name and nothing else. A job carrying facts sends no probe of
    // its own, so the transfer opens with one plain GET (ADR-0040's option-on shape).
    let facts = Probe {
        url: url::Url::parse(res.url()).unwrap(),
        total: None,
        ranges_honoured: false,
        content_disposition: Some("attachment; filename=\"g2.bin\"".into()),
        content_type: None,
        etag: None,
        last_modified: None,
    };
    let (req, mut watch) = watched(DownloadRequest::new(res.url(), dir.path()).with_probe(facts));
    let job = engine.enqueue(req).await.unwrap();

    let target = (size as f64 * FORTY_PERCENT) as u64;
    assert!(watch.reached(target).await, "never reached 40% of {size}");
    job.pause().await.unwrap();
    let paused = wait_for_state(&job, JobState::Paused).await;
    assert_eq!(paused.state, JobState::Paused, "pause must settle");

    let before = res.stats().requests();
    assert_eq!(
        before.len(),
        1,
        "the transfer opens with one plain GET: {before:?}"
    );
    assert_eq!(before[0].status, 200);
    assert!(
        before[0].range.is_none(),
        "a fresh transfer asks for no range: {before:?}"
    );

    job.resume().await.unwrap();
    let done = job.join().await.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();

    let all = res.stats().requests();
    let after: Vec<_> = all[before.len()..].to_vec();
    assert_eq!(
        after.len(),
        1,
        "a resume is one request: a probe before it would be the second: {after:?}"
    );
    assert!(
        after[0].range.is_some(),
        "the resume asks from its own offset rather than probing: {after:?}"
    );
}

/// A piece-by-piece resume spends no request of its own either: it opens its first incomplete
/// piece — a request the plan would make anyway — and that reply is the identity check for the
/// pass (ADR-0066). Before it, a multi-segment resume sent a plain `GET` probe first.
#[tokio::test]
async fn a_piece_by_piece_resume_sends_no_probe_either() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 8 * MIB;
    let res = srv
        .file("g2-plan.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(2 * MIB)
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let cfg = EngineConfig {
        max_conns: 4,
        ..common::config()
    };
    let engine = Engine::open(cfg, data.path()).await.unwrap();

    // A probed add plans the whole pass up front, so the job has several pieces from its first
    // request and the pause leaves a real plan on disk.
    let facts = Probe {
        url: url::Url::parse(res.url()).unwrap(),
        total: Some(size),
        ranges_honoured: true,
        content_disposition: Some("attachment; filename=\"g2-plan.bin\"".into()),
        content_type: Some("application/octet-stream".into()),
        etag: None,
        last_modified: None,
    };
    let (req, mut watch) = watched(
        DownloadRequest::new(res.url(), dir.path())
            .with_file_name("g2-plan.bin")
            .with_probe(facts),
    );
    let job = engine.enqueue(req).await.unwrap();

    let target = (size as f64 * FORTY_PERCENT) as u64;
    assert!(watch.reached(target).await, "never reached 40% of {size}");
    job.pause().await.unwrap();
    let paused = wait_for_state(&job, JobState::Paused).await;
    assert_eq!(paused.state, JobState::Paused, "pause must settle");

    let before = res.stats().requests();
    assert!(
        before.len() >= 2,
        "the plan runs several pieces: {before:?}"
    );
    // One plain GET opens the pass (slot 0) and the plan's pieces join it as ranged children
    // (ADR-0082). Before that change every piece left at the same instant, all of them ranged.
    assert!(
        before.first().is_some_and(|r| r.range.is_none()),
        "a probed add opens with one plain GET, not a burst of ranged pieces: {before:?}"
    );
    assert!(
        before.iter().skip(1).all(|r| r.range.is_some()),
        "every other request of the pass is a ranged piece: {before:?}"
    );

    job.resume().await.unwrap();
    let done = job.join().await.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();

    let all = res.stats().requests();
    let after: Vec<_> = all[before.len()..].to_vec();
    assert!(
        !after.is_empty(),
        "the resume must ask for its remaining pieces: {all:?}"
    );
    assert!(
        after.iter().all(|r| r.range.is_some() && r.status == 206),
        "no probe leads a plan's resume; every request is a ranged piece: {after:?}"
    );
}
