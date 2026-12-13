//! A dialog-time job starts from the handoff's URL, which may be a redirect hop: a yt1s tunnel
//! answers `302` to the address that serves the bytes. The transfer must resolve the chain the
//! way the probe would and keep the address it ended at, or every add that skips the probe dies
//! on the tunnel's 302.

mod common;

use anchor_core::{DownloadRequest, Engine, EngineConfig, FailKind, JobState, Probe};
use anchor_testkit::{ChaosServer, KIB, verify_file};

const SEED: u64 = 91;

/// What the file-info dialog sends when it creates the job at open: the URL and the name, no
/// size and no range support.
fn thin_facts(url: &str, name: &str) -> Probe {
    Probe {
        url: url::Url::parse(url).unwrap(),
        total: None,
        ranges_honoured: false,
        content_disposition: Some(format!("attachment; filename=\"{name}\"")),
        content_type: None,
        etag: None,
        last_modified: None,
    }
}

/// The hop is followed by the transfer itself; the body is fetched from the target exactly once,
/// and the row keeps the target address so a resume does not walk the chain again.
#[tokio::test]
async fn thin_facts_follow_a_302_to_the_target() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 256 * KIB;
    let target = srv.file("target.mp3").size(size).seed(SEED).build();
    let target_stats = target.stats();
    let hop = srv.redirect("tunnel.mp3", 302, "/target.mp3");
    let data = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let eng = common::engine(data.path()).await;

    let job = eng
        .enqueue(
            DownloadRequest::new(hop.clone(), dest.path())
                .with_file_name("song.mp3")
                .with_probe(thin_facts(&hop, "song.mp3")),
        )
        .await
        .unwrap();

    let snapshot = common::wait_terminal(&job).await;
    assert_eq!(snapshot.state, JobState::Completed, "{snapshot:?}");
    verify_file(&dest.path().join("song.mp3"), SEED, size).unwrap();
    assert_eq!(
        target_stats.requests().len(),
        1,
        "the target serves the body once: {:?}",
        target_stats.requests()
    );
    assert!(
        snapshot.url.ends_with("/target.mp3"),
        "the row must keep the address the chain ended at, saw '{}'",
        snapshot.url
    );
}

/// A redirect on a **later** connection is followed on that same connection:
/// harvest `Location`, tear that connection down, rewrite the endpoint, re-dispatch the same
/// slot). A probed add plans every piece up front, so each piece is a connection of its own and
/// each one meets the hop; before ADR-0063 the second and later pieces failed the whole pass.
#[tokio::test]
async fn every_piece_follows_its_own_redirect() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 8 * 1024 * KIB;
    let target = srv
        .file("real.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(2 * 1024 * KIB)
        .build();
    let hop = srv.redirect("hop.bin", 302, "/real.bin");
    let data = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let cfg = EngineConfig {
        max_conns: 4,
        ..common::config()
    };
    let eng = Engine::open(cfg, data.path()).await.unwrap();

    // A probed add: the size and range support are known, so the plan is split before any
    // request — every request of the pass is a ranged piece (ADR-0052's manual-add shape).
    let facts = Probe {
        url: url::Url::parse(&hop).unwrap(),
        total: Some(size),
        ranges_honoured: true,
        content_disposition: Some("attachment; filename=\"real.bin\"".into()),
        content_type: Some("application/octet-stream".into()),
        etag: None,
        last_modified: None,
    };
    let job = eng
        .enqueue(
            DownloadRequest::new(hop.clone(), dest.path())
                .with_file_name("real.bin")
                .with_probe(facts),
        )
        .await
        .unwrap();

    let done = common::wait_terminal(&job).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    verify_file(&dest.path().join("real.bin"), SEED, size).unwrap();

    let requests = target.stats().requests();
    assert!(
        requests.len() >= 2,
        "the pass must still use several connections through the hop: {requests:?}"
    );
    // One plain GET opens the pass and every other connection carries its own range through the
    // hop (ADR-0082; before that, every piece left at once and all of them were ranged).
    assert!(
        requests.first().is_some_and(|r| r.range.is_none()),
        "the pass opens with one plain GET: {requests:?}"
    );
    assert!(
        requests
            .iter()
            .skip(1)
            .all(|r| r.range.is_some() && r.status == 206),
        "each followed piece keeps its range: {requests:?}"
    );
    assert!(
        done.url.ends_with("/real.bin"),
        "the row keeps the address the chain ended at, saw '{}'",
        done.url
    );
}

/// The first response is also where a size the dialog never had comes from. With no probe, the
/// declared length is adopted mid-transfer, so the size is visible before the body ends and the
/// row is complete after a restart.
#[tokio::test]
async fn the_transfer_response_supplies_the_missing_size() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 512 * KIB;
    let res = srv
        .file("sized.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(128 * KIB)
        .build();
    let data = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let eng = common::engine(data.path()).await;

    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dest.path())
                .with_file_name("sized.bin")
                .with_probe(thin_facts(res.url(), "sized.bin")),
        )
        .await
        .unwrap();

    let snapshot = common::wait_for(&job, |s| s.total == Some(size)).await;
    assert_eq!(
        snapshot.total,
        Some(size),
        "the transfer's Content-Length must become the job's size: {snapshot:?}"
    );
    assert!(
        snapshot.downloaded < size,
        "the size should be known before the body ends: {snapshot:?}"
    );

    let snapshot = common::wait_terminal(&job).await;
    assert_eq!(snapshot.state, JobState::Completed, "{snapshot:?}");
    verify_file(&dest.path().join("sized.bin"), SEED, size).unwrap();
}

/// A chunked response declares no length: nothing may be guessed while the body streams, and the
/// body's clean end is what fixes the total (ADR-0058 decision 4, and its `union_transfer` test).
/// The 2026-10-21 version of this test kept `None` for the design the union superseded, which
/// left the core suite red since then (ADR-0062).
#[tokio::test]
async fn a_chunked_response_guesses_nothing_until_the_body_ends() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 128 * KIB;
    let res = srv
        .file("chunked.bin")
        .size(size)
        .seed(SEED)
        .unknown_length()
        // Slow enough that a mid-body snapshot is deterministic to catch.
        .per_conn_rate(32 * KIB)
        .build();
    let data = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let eng = common::engine(data.path()).await;

    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dest.path())
                .with_file_name("chunked.bin")
                .with_probe(thin_facts(res.url(), "chunked.bin")),
        )
        .await
        .unwrap();
    let snapshot = common::wait_for(&job, |s| {
        s.downloaded > 0 && s.state == JobState::Downloading
    })
    .await;
    assert!(
        snapshot.total.is_none(),
        "no size may be guessed mid-body: {snapshot:?}"
    );
    let snapshot = common::wait_terminal(&job).await;
    assert_eq!(snapshot.state, JobState::Completed, "{snapshot:?}");
    assert!(
        snapshot.total == Some(size),
        "the body's clean end supplies the size: {snapshot:?}"
    );
    verify_file(&dest.path().join("chunked.bin"), SEED, size).unwrap();
}

/// A job restored after a restart has no trusted source, so its resume probes before the first
/// byte. The size the handoff never had is learned there — a source that declares it is not a
/// "source changed" verdict, and the row must resume instead of asking for a refresh it cannot
/// pass (I5, P-37).
#[tokio::test]
async fn a_restarted_thin_facts_job_learns_its_size_on_resume() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 512 * KIB;
    let res = srv.file("restart.bin").size(size).seed(SEED).build();
    let data = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();

    let job_id = {
        let eng = common::engine(data.path()).await;
        let job = eng
            .enqueue(
                DownloadRequest::new(res.url(), dest.path())
                    .with_file_name("restart.bin")
                    .with_probe(thin_facts(res.url(), "restart.bin"))
                    .paused(true),
            )
            .await
            .unwrap();
        let snapshot = job.snapshot().await.unwrap();
        assert_eq!(
            snapshot.total, None,
            "the handoff knows no size: {snapshot:?}"
        );
        job.id().to_string()
        // Dropping the engine is the restart; the row is restored paused.
    };

    let eng = common::engine(data.path()).await;
    let job = eng.job(&job_id).await.unwrap();
    job.resume().await.unwrap();

    let snapshot = common::wait_terminal(&job).await;
    assert_eq!(snapshot.state, JobState::Completed, "{snapshot:?}");
    assert_eq!(snapshot.total, Some(size), "{snapshot:?}");
    verify_file(&dest.path().join("restart.bin"), SEED, size).unwrap();
}

/// A redirect on the same site keeps the handoff's cookie: the target insists on it.
#[tokio::test]
async fn a_same_site_redirect_keeps_the_cookie() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 128 * KIB;
    let _target = srv
        .file("cookie.bin")
        .size(size)
        .seed(SEED)
        .require_header("cookie", "session=abc")
        .build();
    let hop = srv.redirect("hop.bin", 302, "/cookie.bin");
    let data = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let eng = common::engine(data.path()).await;

    let job = eng
        .enqueue(
            DownloadRequest::new(hop.clone(), dest.path())
                .with_file_name("same.bin")
                .with_header("Cookie", "session=abc")
                .with_probe(thin_facts(&hop, "same.bin")),
        )
        .await
        .unwrap();

    let snapshot = common::wait_terminal(&job).await;
    assert_eq!(snapshot.state, JobState::Completed, "{snapshot:?}");
    verify_file(&dest.path().join("same.bin"), SEED, size).unwrap();
}

/// A redirect to another site does not carry the cookie along, so the redirect sanitizer drops
/// it: the target that insists on the cookie refuses the request, so the job stops instead of
/// handing the cookie to a site the handoff
/// never named. `localhost` and `127.0.0.1` are different hosts to the redirect scoping.
#[tokio::test]
async fn a_cross_site_redirect_drops_the_cookie() {
    let srv = ChaosServer::start().await.unwrap();
    let _target = srv
        .file("cookie.bin")
        .size(128 * KIB)
        .seed(SEED)
        .require_header("cookie", "session=abc")
        .build();
    let other = format!("http://localhost:{}/cookie.bin", srv.addr().port());
    let hop = srv.redirect("hop.bin", 302, &other);
    let data = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let eng = common::engine(data.path()).await;

    let job = eng
        .enqueue(
            DownloadRequest::new(hop.clone(), dest.path())
                .with_file_name("cross.bin")
                .with_header("Cookie", "session=abc")
                .with_probe(thin_facts(&hop, "cross.bin")),
        )
        .await
        .unwrap();

    let snapshot = common::wait_terminal(&job).await;
    // The target answers 401 without the cookie, which the engine reports as an address that
    // needs refreshing.
    assert_eq!(
        snapshot.state,
        JobState::Failed(FailKind::SourceChanged),
        "the cookie must not follow the redirect to another host: {snapshot:?}"
    );
}
