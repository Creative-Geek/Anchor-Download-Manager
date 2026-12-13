//! Start can choose a different folder after the dialog's download is already running (P-37).
//!
//! The bytes follow the folder without asking the server again: a same-volume move is a rename,
//! a cross-volume move copies what has arrived, and the response stream stays open either way.
//! A single-use link dies on a second request, so the request count is the load-bearing
//! assertion in the live tests.

mod common;

use std::time::{Duration, Instant};

use anchor_core::{AdoptRequest, DownloadRequest, Engine, EngineConfig, JobState, Probe};
use anchor_testkit::{ChaosServer, KIB, verify_file};

const SEED: u64 = 77;

fn facts_for(res: &anchor_testkit::Resource, name: &str) -> Probe {
    Probe {
        url: url::Url::parse(res.url()).unwrap(),
        total: None,
        ranges_honoured: false,
        content_disposition: Some(format!("attachment; filename=\"{name}\"")),
        content_type: Some("application/octet-stream".into()),
        etag: None,
        last_modified: None,
    }
}

/// A job that has not started yet moves its (empty) part file and publishes where the user
/// asked — the ordinary path for a paused or queued download.
#[tokio::test]
async fn paused_job_moves_to_the_chosen_folder() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("paused.bin").size(64 * KIB).seed(SEED).build();
    let data = tempfile::tempdir().unwrap();
    let first = tempfile::tempdir().unwrap();
    let chosen = tempfile::tempdir().unwrap();
    let eng = common::engine(data.path()).await;

    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), first.path())
                .with_file_name("paused.bin")
                .paused(true),
        )
        .await
        .unwrap();
    common::wait_for_state(&job, JobState::Paused).await;

    job.adopt(AdoptRequest::new(chosen.path(), "renamed.bin"))
        .await
        .expect("a paused job can be moved");

    let snapshot = job.snapshot().await.unwrap();
    assert_eq!(snapshot.dest_dir, chosen.path());
    assert_eq!(snapshot.file_name, "renamed.bin");
    assert!(
        common::listing(first.path()).is_empty(),
        "nothing may be left behind in the folder the dialog first proposed: {:?}",
        common::listing(first.path())
    );

    job.resume().await.unwrap();
    let snapshot = common::wait_terminal(&job).await;
    assert_eq!(snapshot.state, JobState::Completed, "{snapshot:?}");
    verify_file(&chosen.path().join("renamed.bin"), SEED, 64 * KIB).unwrap();
    assert!(common::listing(first.path()).is_empty());
}

/// A running single-stream body keeps its response while the file moves: the only request the
/// server ever sees is the transfer itself.
#[tokio::test]
async fn single_stream_moves_under_the_live_response() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 1024 * KIB;
    let res = srv
        .file("live.bin")
        .size(size)
        .seed(SEED)
        .unknown_length()
        .per_conn_rate(256 * KIB)
        .build();
    let stats = res.stats();
    let data = tempfile::tempdir().unwrap();
    let first = tempfile::tempdir().unwrap();
    let chosen = tempfile::tempdir().unwrap();
    let eng = common::engine(data.path()).await;

    let (req, mut watcher) = common::watched(
        DownloadRequest::new(res.url(), first.path())
            .with_file_name("live.bin")
            .with_probe(facts_for(&res, "live.bin")),
    );
    let job = eng.enqueue(req).await.unwrap();

    assert!(
        watcher.reached(64 * KIB).await,
        "the transfer must be running before the folder changes"
    );
    job.adopt(AdoptRequest::new(chosen.path(), "moved.bin"))
        .await
        .expect("the live stream survives the move");

    let snapshot = common::wait_terminal(&job).await;
    assert_eq!(snapshot.state, JobState::Completed, "{snapshot:?}");
    verify_file(&chosen.path().join("moved.bin"), SEED, size).unwrap();
    assert!(
        common::listing(first.path()).is_empty(),
        "the old part file must be gone: {:?}",
        common::listing(first.path())
    );

    let requests = stats.requests();
    assert_eq!(
        requests.len(),
        1,
        "the move must not re-request a spent link, saw {requests:?}"
    );
}

/// The segmented path moves the file under the live workers: the writer swaps its handle, the
/// workers keep streaming into it, and the job finishes in the chosen folder.
#[tokio::test]
async fn segmented_download_moves_under_the_live_workers() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 2 * 1024 * KIB;
    let res = srv
        .file("seg.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(256 * KIB)
        .build();
    let data = tempfile::tempdir().unwrap();
    let first = tempfile::tempdir().unwrap();
    let chosen = tempfile::tempdir().unwrap();

    let mut config = common::config();
    config.max_conns = 4;
    let eng = Engine::open(config, data.path()).await.unwrap();

    let (req, mut watcher) =
        common::watched(DownloadRequest::new(res.url(), first.path()).with_file_name("seg.bin"));
    let job = eng.enqueue(req).await.unwrap();

    assert!(
        watcher.reached(256 * KIB).await,
        "the workers must be streaming before the folder changes"
    );
    job.adopt(AdoptRequest::new(chosen.path(), "seg.bin"))
        .await
        .expect("the writer moves the file under the workers");

    let snapshot = common::wait_terminal(&job).await;
    assert_eq!(snapshot.state, JobState::Completed, "{snapshot:?}");
    verify_file(&chosen.path().join("seg.bin"), SEED, size).unwrap();
    assert!(
        common::listing(first.path()).is_empty(),
        "the old part file must be gone: {:?}",
        common::listing(first.path())
    );
}

/// Adopting the same folder only changes the name on the row; no file moves, and a running
/// transfer is untouched.
#[tokio::test]
async fn same_folder_rename_does_not_touch_the_bytes() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("rename.bin")
        .size(512 * KIB)
        .seed(SEED)
        .per_conn_rate(256 * KIB)
        .build();
    let data = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let eng = common::engine(data.path()).await;

    let (req, mut watcher) =
        common::watched(DownloadRequest::new(res.url(), dest.path()).with_file_name("rename.bin"));
    let job = eng.enqueue(req).await.unwrap();
    assert!(watcher.reached(32 * KIB).await);

    let part = common::part_file(dest.path());
    job.adopt(AdoptRequest::new(dest.path(), "final-name.bin"))
        .await
        .unwrap();
    assert_eq!(
        common::part_file(dest.path()),
        part,
        "a name change must not move the part file"
    );

    let snapshot = common::wait_terminal(&job).await;
    assert_eq!(snapshot.state, JobState::Completed, "{snapshot:?}");
    verify_file(&dest.path().join("final-name.bin"), SEED, 512 * KIB).unwrap();
}

/// The open dialog's write budget (P-37): full speed to the cap, then a trickle, so a dialog
/// left open cannot fill the disk. Start's adopt lifts it and the transfer finishes.
#[tokio::test]
async fn dialog_cap_trickles_until_start_adopts() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 1024 * KIB;
    let res = srv
        .file("capped.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(1024 * KIB)
        .build();
    let data = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let eng = common::engine(data.path()).await;

    let facts = Probe {
        url: url::Url::parse(res.url()).unwrap(),
        total: Some(size),
        ranges_honoured: true,
        content_disposition: Some("attachment; filename=\"capped.bin\"".into()),
        content_type: Some("application/octet-stream".into()),
        etag: None,
        last_modified: None,
    };
    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dest.path())
                .with_file_name("capped.bin")
                .with_probe(facts)
                .with_dialog_cap(64 * KIB),
        )
        .await
        .unwrap();

    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    let snapshot = job.snapshot().await.unwrap();
    assert_eq!(
        snapshot.state,
        JobState::Downloading,
        "the trickle must keep the job alive: {snapshot:?}"
    );
    assert!(
        snapshot.downloaded < 256 * KIB,
        "the dialog budget must hold the download back, saw {} bytes",
        snapshot.downloaded
    );

    job.adopt(AdoptRequest::new(dest.path(), "capped.bin"))
        .await
        .expect("Start lifts the budget");
    let snapshot = common::wait_terminal(&job).await;
    assert_eq!(snapshot.state, JobState::Completed, "{snapshot:?}");
    verify_file(&dest.path().join("capped.bin"), SEED, size).unwrap();
}

/// On a multi-connection job, the dialog budget counts bytes actually written across all slices
/// (not the highest slice offset), and clicking Start cancels any in-flight trickle sleep so the
/// queued writes drain at disk speed instead of trickling for minutes after adoption.
#[tokio::test]
async fn dialog_cap_on_a_split_job_spends_byte_budget_and_resumes_immediately_on_start() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 8 * 1024 * KIB;
    let res = srv
        .file("split-capped.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(8 * 1024 * KIB)
        .build();
    let data = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let cfg = EngineConfig {
        max_conns: 4,
        ..common::config()
    };
    let eng = Engine::open(cfg, data.path()).await.unwrap();

    let facts = Probe {
        url: url::Url::parse(res.url()).unwrap(),
        total: Some(size),
        ranges_honoured: true,
        content_disposition: Some("attachment; filename=\"split-capped.bin\"".into()),
        content_type: Some("application/octet-stream".into()),
        etag: None,
        last_modified: None,
    };
    let cap = 1024 * KIB;
    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dest.path())
                .with_file_name("split-capped.bin")
                .with_probe(facts)
                .with_dialog_cap(cap),
        )
        .await
        .unwrap();

    // The split job must reach the 1 MiB byte budget at full speed and then hold back.
    let reached = common::wait_for(&job, |s| s.downloaded >= cap).await;
    assert_eq!(reached.state, JobState::Downloading, "{reached:?}");
    tokio::time::sleep(Duration::from_secs(1)).await;
    let held = job.snapshot().await.unwrap();
    assert_eq!(held.state, JobState::Downloading, "{held:?}");
    assert!(
        held.downloaded < 2 * cap,
        "the dialog budget must hold the split download back above the cap, saw {} bytes",
        held.downloaded
    );

    // Start must wake the writer out of any trickle sleep immediately so the remaining 7 MiB
    // finishes in a couple of seconds rather than draining 64 queued writes at 32 KiB/s.
    let adopted = Instant::now();
    job.adopt(AdoptRequest::new(dest.path(), "split-capped.bin"))
        .await
        .expect("Start lifts the budget");
    let done = common::wait_terminal(&job).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    assert!(
        adopted.elapsed() < Duration::from_secs(10),
        "transfer took {:?} after Start; queued writes must not stay throttled",
        adopted.elapsed()
    );
    verify_file(&dest.path().join("split-capped.bin"), SEED, size).unwrap();
}

/// The other half of the dialog budget: once the trickle stretch is spent the app stops reading,
/// so a window left open writes nothing more. Start lifts the budget and the same response
/// carries on rather than asking for the file again (P-37).
#[tokio::test]
async fn a_spent_dialog_budget_parks_until_start() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 3 * 1024 * KIB;
    let cap = 1024 * KIB;
    let res = srv
        .file("parked.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(2 * 1024 * KIB)
        .build();
    let data = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let eng = common::engine(data.path()).await;

    let facts = Probe {
        url: url::Url::parse(res.url()).unwrap(),
        total: Some(size),
        ranges_honoured: true,
        content_disposition: Some("attachment; filename=\"parked.bin\"".into()),
        content_type: Some("application/octet-stream".into()),
        etag: None,
        last_modified: None,
    };
    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dest.path())
                .with_file_name("parked.bin")
                .with_probe(facts)
                .with_dialog_cap(cap),
        )
        .await
        .unwrap();

    let park_at = cap + (cap / 16).max(64 * KIB);
    let snapshot = common::wait_for(&job, |s| s.downloaded >= park_at).await;
    assert_eq!(snapshot.state, JobState::Downloading, "{snapshot:?}");

    // Give the loop the moment it needs to park, then watch: the writer may have one chunk
    // already in hand when the park is signalled, but after that nothing more may be written.
    tokio::time::sleep(Duration::from_millis(150)).await;
    let frozen = job.snapshot().await.unwrap().downloaded;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let after = job.snapshot().await.unwrap();
    assert_eq!(after.state, JobState::Downloading, "{after:?}");
    assert!(
        after.downloaded <= frozen + 128 * KIB,
        "at most the chunk already in hand may be written: {frozen} -> {}",
        after.downloaded
    );
    tokio::time::sleep(Duration::from_secs(2)).await;
    let later = job.snapshot().await.unwrap();
    assert_eq!(
        later.downloaded, after.downloaded,
        "a parked transfer must not keep writing: {} -> {}",
        after.downloaded, later.downloaded
    );

    job.adopt(AdoptRequest::new(dest.path(), "parked.bin"))
        .await
        .expect("Start lifts the budget");
    let snapshot = common::wait_terminal(&job).await;
    assert_eq!(snapshot.state, JobState::Completed, "{snapshot:?}");
    verify_file(&dest.path().join("parked.bin"), SEED, size).unwrap();
}

/// A server that hangs up on the parked connection (an idle timeout while the dialog sits open)
/// must not lose the download: Start's adopt wakes the transfer, it meets the dropped body, and
/// an ordinary resume fetches the rest with a ranged request when the server supports ranges.
#[tokio::test]
async fn a_parked_connection_dropped_by_the_server_resumes_after_start() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 3 * 1024 * KIB;
    let cap = 1024 * KIB;
    let park_at = cap + (cap / 16).max(64 * KIB);
    let res = srv
        .file("dropped.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(2 * 1024 * KIB)
        // The first connection dies a little past the parking point: the server's idle timeout.
        .drop_conn_after(0, park_at + 256 * KIB)
        .build();
    let stats = res.stats();
    let data = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let eng = common::engine(data.path()).await;

    let facts = Probe {
        url: url::Url::parse(res.url()).unwrap(),
        total: Some(size),
        ranges_honoured: true,
        content_disposition: Some("attachment; filename=\"dropped.bin\"".into()),
        content_type: Some("application/octet-stream".into()),
        etag: None,
        last_modified: None,
    };
    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dest.path())
                .with_file_name("dropped.bin")
                .with_probe(facts)
                .with_dialog_cap(cap),
        )
        .await
        .unwrap();

    common::wait_for(&job, |s| s.downloaded >= park_at).await;
    // Long enough for the server to have hung up on the connection nobody is reading.
    tokio::time::sleep(Duration::from_secs(1)).await;

    job.adopt(AdoptRequest::new(dest.path(), "dropped.bin"))
        .await
        .expect("Start lifts the budget");
    let snapshot = common::wait_terminal(&job).await;
    assert_eq!(snapshot.state, JobState::Completed, "{snapshot:?}");
    verify_file(&dest.path().join("dropped.bin"), SEED, size).unwrap();
    assert!(
        stats.requests().len() >= 2,
        "the dropped body must be finished by a second request, saw {:?}",
        stats.requests()
    );
}

#[tokio::test]
async fn move_replaces_a_stale_destination_part() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 1024 * KIB;
    let res = srv
        .file("copy.bin")
        .size(size)
        .seed(SEED)
        .unknown_length()
        .per_conn_rate(256 * KIB)
        .build();
    let data = tempfile::tempdir().unwrap();
    let first = tempfile::tempdir().unwrap();
    let chosen = tempfile::tempdir().unwrap();
    let eng = common::engine(data.path()).await;

    let (req, mut watcher) = common::watched(
        DownloadRequest::new(res.url(), first.path())
            .with_file_name("copy.bin")
            .with_probe(facts_for(&res, "copy.bin")),
    );
    let job = eng.enqueue(req).await.unwrap();
    assert!(watcher.reached(64 * KIB).await);

    // Leave a stale part file at the destination: the mover clears it before the rename.
    let stale = chosen.path().join(format!("{}.anchor", job.id()));
    std::fs::write(&stale, b"stale").unwrap();
    job.adopt(AdoptRequest::new(chosen.path(), "copy.bin"))
        .await
        .expect("the stale destination part is replaced");

    let snapshot = common::wait_terminal(&job).await;
    assert_eq!(snapshot.state, JobState::Completed, "{snapshot:?}");
    verify_file(&chosen.path().join("copy.bin"), SEED, size).unwrap();
}

/// The dialog's facts path: adopting keeps the checksum the user chose, and completion verifies
/// it after the move.
#[tokio::test]
async fn adopt_carries_the_checksum() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("sum.bin").size(32 * KIB).seed(SEED).build();
    let data = tempfile::tempdir().unwrap();
    let first = tempfile::tempdir().unwrap();
    let chosen = tempfile::tempdir().unwrap();
    let eng = common::engine(data.path()).await;

    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), first.path())
                .with_file_name("sum.bin")
                .paused(true),
        )
        .await
        .unwrap();
    common::wait_for_state(&job, JobState::Paused).await;

    // A wrong checksum must fail the job after the move: this proves the adopted value is the
    // one verification uses.
    job.adopt(AdoptRequest::new(chosen.path(), "sum.bin").with_checksum("sha256", "00".repeat(32)))
        .await
        .unwrap();
    job.resume().await.unwrap();
    let snapshot = common::wait_terminal(&job).await;
    assert!(
        matches!(snapshot.state, JobState::Failed(_)),
        "a wrong adopted checksum must fail the job: {snapshot:?}"
    );
    assert!(
        !chosen.path().join("sum.bin").exists(),
        "nothing may be published when verification fails"
    );
}
