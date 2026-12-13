//! M2 persistence scenarios: R4 (source changed), R6 (restart restores every job), and the
//! schema-upgrade scenario (plan section 5: an existing job database survives an upgrade).
//!
//! WRITTEN BEFORE THE IMPLEMENTATION (AGENTS.md "tests first"): they fail until M2 lands.
//! Do not weaken them; flag anything wrong to the human.

mod common;

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anchor_core::{DownloadRequest, Engine, FailKind, JobState};
use anchor_testkit::{ChaosServer, MIB, verify_file};
use common::{engine, listing, wait_for, wait_for_state};

const SEED: u64 = 41;
const R6_JOBS: usize = 100;

// ---------------------------------------------------------------- R4

/// R4: the file's `Last-Modified` changed between sessions while keeping the same length:
/// per ADR-0070 and ADR-0137, the job stops and asks whether to restart from the beginning
/// rather than splicing two versions together.
#[tokio::test]
async fn r4_changed_validator_stops_for_refresh() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    // Throttled so the pause lands mid-transfer (same reasoning as R1), not before any bytes.
    let res = srv
        .file("r4.bin")
        .size(size)
        .seed(SEED)
        .last_modified("Tue, 20 Oct 2015 07:28:00 GMT")
        .per_conn_rate(4 * MIB)
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let engine = engine(data.path()).await;

    let job = engine
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    // Wait for the transfer to actually start before pausing; otherwise `pause` can land
    // before the first body chunk and there is nothing to change underneath.
    wait_for(&job, |s| s.downloaded > 0).await;
    job.pause().await.unwrap();
    wait_for_state(&job, JobState::Paused).await;
    let had_bytes = job.snapshot().await.unwrap().downloaded;
    assert!(had_bytes > 0, "nothing was downloaded before the change");

    // Same length, different `Last-Modified` and content: must ask to restart from zero.
    let _changed = srv
        .file("r4.bin")
        .size(size)
        .seed(SEED + 1)
        .last_modified("Wed, 21 Oct 2015 07:28:00 GMT")
        .build();

    job.resume().await.unwrap();
    let snap = wait_for(&job, |s| s.state == JobState::NeedsRestart).await;

    assert_eq!(
        snap.state,
        JobState::NeedsRestart,
        "a changed Last-Modified must not resume silently (detail: {:?})",
        snap.detail
    );
    assert_eq!(snap.restart_reason(), Some("last_modified"));
    assert!(
        !dir.path().join("r4.bin").exists(),
        "nothing may be published from a mixed download"
    );
    assert_eq!(
        listing(dir.path()).len(),
        1,
        "only the part file may remain"
    );
}

/// R4 multi-node CDN parity (ADR-0137): when a resumed response has the same size and
/// `Last-Modified` but a different `ETag` (common across CDN edge nodes), Anchor does not reject
/// the resume and completes the file.
#[tokio::test]
async fn r4_changed_etag_with_same_size_resumes_and_completes() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    let res = srv
        .file("r4etag.bin")
        .size(size)
        .seed(SEED)
        .etag("\"cdn-node-1\"")
        .last_modified("Tue, 20 Oct 2015 07:28:00 GMT")
        .per_conn_rate(2 * MIB)
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let engine = engine(data.path()).await;

    let job = engine
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    wait_for(&job, |s| s.downloaded > 0).await;
    job.pause().await.unwrap();
    wait_for_state(&job, JobState::Paused).await;

    let _rotated_node = srv
        .file("r4etag.bin")
        .size(size)
        .seed(SEED)
        .etag("\"cdn-node-2\"")
        .last_modified("Tue, 20 Oct 2015 07:28:00 GMT")
        .build();

    job.resume().await.unwrap();
    let done = job.join().await.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();
}

/// R4 variant: the resource shrank on the server (`declared < recorded`). A part file sized for
/// the old length cannot match the smaller file, so the job stops with `SourceChanged` (ADR-0137;
/// growing is tested separately in `union_transfer`).
#[tokio::test]
async fn r4_changed_length_stops_for_refresh() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    let res = srv
        .file("r4len.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(MIB)
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let engine = engine(data.path()).await;

    let job = engine
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    wait_for(&job, |s| s.downloaded > 0).await;
    job.pause().await.unwrap();
    wait_for_state(&job, JobState::Paused).await;

    let _changed = srv
        .file("r4len.bin")
        .size(size - MIB)
        .seed(SEED + 1)
        .build();

    job.resume().await.unwrap();
    let snap = wait_for(&job, |s| {
        s.state == JobState::Failed(FailKind::SourceChanged)
    })
    .await;
    assert_eq!(snap.state, JobState::Failed(FailKind::SourceChanged));
    assert!(!dir.path().join("r4len.bin").exists());
}

// ---------------------------------------------------------------- R6

/// R6 restart with a hundred jobs in mixed states: every job comes back, in the state it
/// left in, and the paused ones still finish.
#[tokio::test]
async fn r6_restart_restores_every_job() {
    let srv = ChaosServer::start().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();

    let engine = engine(data.path()).await;
    let mut ids = Vec::new();
    for i in 0..R6_JOBS {
        let res = srv
            .file(&format!("r6/{i}.bin"))
            .size(MIB)
            .seed(i as u64)
            .per_conn_rate(4 * MIB)
            .build();
        let job = engine
            .enqueue(DownloadRequest::new(res.url(), dir.path()))
            .await
            .unwrap();
        ids.push((job.id().to_string(), i as u64));
        if i % 4 == 0 {
            job.pause().await.unwrap();
        } else if i % 4 == 1 {
            job.cancel().await.unwrap();
        }
    }

    // Dropping the engine closes the session. Work left in flight must be restored paused,
    // not treated as a completed job; cancelled jobs remain terminal.
    let mut before = HashMap::new();
    for (id, _) in &ids {
        before.insert(
            id.clone(),
            engine
                .job(id)
                .await
                .unwrap()
                .snapshot()
                .await
                .unwrap()
                .state,
        );
    }
    drop(engine);
    restore(data.path(), before, ids, dir.path()).await;
}

/// Restores the engine in the same data directory and checks every job came back.
async fn restore(
    data_dir: &Path,
    before: HashMap<String, JobState>,
    ids: Vec<(String, u64)>,
    dir: &Path,
) {
    let engine = engine(data_dir).await;

    let after: Vec<anchor_core::JobSnapshot> = engine.snapshot().await.unwrap();
    assert_eq!(
        after.len(),
        before.len(),
        "every job must survive a restart (ids: {:?})",
        after.iter().map(|s| s.id.clone()).collect::<Vec<_>>()
    );

    let restored: HashMap<&str, JobState> =
        after.iter().map(|s| (s.id.as_str(), s.state)).collect();
    for (id, previous) in &before {
        let got = restored
            .get(id.as_str())
            .unwrap_or_else(|| panic!("job {id} was lost on restart"));
        let valid = match previous {
            JobState::Completed | JobState::Cancelled | JobState::Failed(_) => *got == *previous,
            JobState::Paused => *got == JobState::Paused,
            // A job observed in flight during the snapshot loop may either have completed
            // before drop(engine) finished, or have been interrupted and restored paused.
            _ => *got == JobState::Paused || *got == JobState::Completed,
        };
        assert!(
            valid,
            "job {id} came back as {got:?}, previous was {previous:?} after restart"
        );
    }

    assert!(
        before.values().collect::<HashSet<_>>().len() >= 2,
        "the test must cover a mix of states, not just one"
    );

    // Reattach by id (not stale handles from the previous engine) and finish every
    // non-terminal job. Cancelled jobs remain cancelled; all others must verify.
    for (id, seed) in ids {
        let job = engine.job(&id).await.unwrap();
        let state = job.snapshot().await.unwrap().state;
        if state == JobState::Cancelled {
            continue;
        }
        if state != JobState::Completed {
            job.resume().await.unwrap();
        }
        let done = job.join().await.unwrap();
        assert_eq!(done.size, MIB);
        verify_file(&done.path, seed, MIB).unwrap();
    }
    assert!(listing(dir).len() >= R6_JOBS / 2);
}

// ---------------------------------------------------------------- schema upgrade

/// A job database written by an older version must be upgraded in place, with its jobs and
/// segment rows intact. This is what "migration" means here: not moving a user to another
/// machine, but keeping their existing downloads when the app's schema changes.
#[test]
fn schema_upgrade_keeps_existing_jobs() {
    let data = tempfile::tempdir().unwrap();
    let db = Engine::database_path(data.path());

    // Stand up a pre-versioning database by hand: the plan's tables, minus `schema_ver`.
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TABLE jobs (
           id TEXT PRIMARY KEY, url TEXT NOT NULL, original_url TEXT NOT NULL,
           dest_dir TEXT NOT NULL, file_name TEXT NOT NULL, part_path TEXT NOT NULL,
           total_len INTEGER, etag TEXT, last_modified TEXT, accepts_ranges INTEGER,
           state TEXT NOT NULL, state_detail TEXT, category_id INTEGER,
           max_conns INTEGER, speed_limit INTEGER, checksum_algo TEXT, checksum_hex TEXT,
           created_at INTEGER NOT NULL, completed_at INTEGER
         );
         CREATE TABLE segments (
           job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
           start INTEGER NOT NULL, \"end\" INTEGER NOT NULL, done INTEGER NOT NULL,
           PRIMARY KEY (job_id, start)
         );
         INSERT INTO jobs (id, url, original_url, dest_dir, file_name, part_path,
                           total_len, etag, accepts_ranges, state, created_at)
           VALUES ('legacy-job', 'http://example.invalid/a.bin', 'http://example.invalid/a.bin',
                   '/tmp', 'a.bin', '/tmp/a.bin.anchor', 4096, '\"v1\"', 1, 'Paused', 1);
         INSERT INTO segments (job_id, start, \"end\", done)
           VALUES ('legacy-job', 0, 4095, 1024);",
    )
    .unwrap();
    drop(conn);

    // Opening the engine must migrate the file in place and see the old job.
    let rt = tokio::runtime::Runtime::new().unwrap();
    let engine = rt.block_on(async { common::engine(data.path()).await });
    let jobs = rt.block_on(engine.snapshot()).unwrap();
    assert_eq!(jobs.len(), 1, "the old job must still be there");
    assert_eq!(jobs[0].id, "legacy-job");
    assert_eq!(jobs[0].file_name, "a.bin");
    assert_eq!(jobs[0].downloaded, 1024, "committed progress must survive");
    assert_eq!(
        jobs[0].last_activated, jobs[0].created_at,
        "a legacy row inherits its creation time as the last try date"
    );
    assert_eq!(
        jobs[0].started_at, None,
        "a legacy paused row has no recorded start"
    );

    // And the upgrade is written down, so a second open does not redo it.
    let conn = rusqlite::Connection::open(&db).unwrap();
    let version: i64 = conn
        .query_row("SELECT schema_ver FROM jobs LIMIT 1", [], |r| r.get(0))
        .or_else(|_| conn.query_row("SELECT version FROM schema_meta LIMIT 1", [], |r| r.get(0)))
        .unwrap();
    assert!(
        version >= 1,
        "the migrated schema must be stamped with a version"
    );
}

/// ADR-0071 decision 4: a row persisted by an older build in the retired `NeedsRefresh` state is
/// not stranded. It loads as a stopped source result carrying its saved sentence, so Resume
/// retries it and no job state has to survive for the renewal box to make sense.
#[test]
fn legacy_needs_refresh_row_loads_as_a_source_result() {
    let data = tempfile::tempdir().unwrap();
    let db = Engine::database_path(data.path());

    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TABLE jobs (
           id TEXT PRIMARY KEY, url TEXT NOT NULL, original_url TEXT NOT NULL,
           dest_dir TEXT NOT NULL, file_name TEXT NOT NULL, part_path TEXT NOT NULL,
           total_len INTEGER, etag TEXT, last_modified TEXT, accepts_ranges INTEGER,
           state TEXT NOT NULL, state_detail TEXT, category_id INTEGER,
           max_conns INTEGER, speed_limit INTEGER, checksum_algo TEXT, checksum_hex TEXT,
           created_at INTEGER NOT NULL, completed_at INTEGER
         );
         CREATE TABLE segments (
           job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
           start INTEGER NOT NULL, \"end\" INTEGER NOT NULL, done INTEGER NOT NULL,
           PRIMARY KEY (job_id, start)
         );
         INSERT INTO jobs (id, url, original_url, dest_dir, file_name, part_path,
                           total_len, accepts_ranges, state, state_detail, created_at)
           VALUES ('expired-job', 'http://example.invalid/a.bin',
                   'http://example.invalid/a.bin', '/tmp', 'a.bin', '/tmp/a.bin.anchor',
                   4096, 1, 'NeedsRefresh',
                   'server returned HTTP 403; the address needs refreshing', 1);
         INSERT INTO segments (job_id, start, \"end\", done)
           VALUES ('expired-job', 0, 4095, 2048);",
    )
    .unwrap();
    drop(conn);

    let rt = tokio::runtime::Runtime::new().unwrap();
    let engine = rt.block_on(async { common::engine(data.path()).await });
    let jobs = rt.block_on(engine.snapshot()).unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].state, JobState::Failed(FailKind::SourceChanged));
    assert_eq!(
        jobs[0].detail.as_deref(),
        Some("server returned HTTP 403; the address needs refreshing"),
        "the saved sentence is what the row shows after the upgrade"
    );
    assert_eq!(jobs[0].downloaded, 2048, "the bytes survive the upgrade");
}
