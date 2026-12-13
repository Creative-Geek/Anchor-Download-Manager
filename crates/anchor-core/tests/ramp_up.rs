//! First-response ramp-up.
//!
//! A browser handoff that starts with thin facts must still end up on several connections when
//! the transfer's own response proves range support. The response is kept as connection 0 and
//! split in place; a second body request would spend a single-use link.

mod common;

use std::path::Path;

use anchor_core::{DownloadRequest, Engine, FailKind, JobState, Probe};
use anchor_testkit::{ChaosServer, KIB, MIB, Ranges, verify_file};

const SEED: u64 = 42;

async fn engine_with_conns(data_dir: &Path, max_conns: usize) -> Engine {
    let mut cfg = common::config();
    cfg.max_conns = max_conns;
    // Smaller than production's 1 MiB: these fixtures are a few MiB, and the ramp's floor is
    // 2 x min_split. The production value is exercised by the GitHub-sized real download.
    cfg.min_split_size = 256 * KIB;
    Engine::open(cfg, data_dir)
        .await
        .expect("Engine::open must succeed")
}

/// What the file-info dialog sends when it creates a job: URL and name only. The transfer's
/// response is the first (and only) place the size and range support can come from.
fn thin_facts(url: &str, name: &str) -> Probe {
    Probe {
        url: url::Url::parse(url).unwrap(),
        total: None,
        ranges_honoured: false,
        content_disposition: Some(format!("attachment; filename=\"{name}\"")),
        content_type: Some("application/octet-stream".into()),
        etag: None,
        last_modified: None,
    }
}

/// RAMP1: a thin handoff on a range-capable server splits its live response and climbs to the
/// configured ceiling. The first request is unranged; the children are range requests.
#[tokio::test]
async fn ramp1_thin_handoff_ramps_on_a_range_capable_server() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 8 * MIB;
    let res = srv
        .file("ramp.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(2 * MIB)
        .build();
    let stats = res.stats();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_conns(data.path(), 4).await;

    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dir.path())
                .with_file_name("ramp.bin")
                .with_probe(thin_facts(res.url(), "ramp.bin")),
        )
        .await
        .unwrap();
    let done = job.join().await.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();

    let requests = stats.requests();
    let first = requests.first().expect("at least one request");
    assert_eq!(
        first.range, None,
        "fresh transfer opens with a plain GET; the reply proves ranges and the children are \
         ranged: {requests:?}"
    );
    let ranged = requests.iter().filter(|r| r.range.is_some()).count();
    assert!(
        ranged >= 3,
        "expected the first response to split into child ranges, saw {ranged}: {requests:?}"
    );
    assert!(
        stats.distinct_connections() >= 4,
        "expected four connections from the ramp, saw {}: {requests:?}",
        stats.distinct_connections()
    );
    assert!(
        stats.peak_concurrency() >= 3,
        "expected concurrent children, peak was {}",
        stats.peak_concurrency()
    );
}

/// RAMP2: a server that does not advertise ranges keeps the ordinary single body request.
#[tokio::test]
async fn ramp2_non_range_server_stays_single_connection() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    let res = srv
        .file("no-range.bin")
        .size(size)
        .seed(SEED)
        .ranges(Ranges::Ignore)
        .build();
    let stats = res.stats();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_conns(data.path(), 4).await;

    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dir.path())
                .with_file_name("no-range.bin")
                .with_probe(thin_facts(res.url(), "no-range.bin")),
        )
        .await
        .unwrap();
    let done = job.join().await.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();
    // Try the split even when the reply did not advertise ranges; the server refuses that
    // one child and the connection that is already streaming carries the file (ADR-0053). One
    // body ask plus its refusal, and no second body.
    let requests = stats.requests();
    assert_eq!(
        requests.len(),
        2,
        "one body and one refused child: {requests:?}"
    );
    assert!(
        requests.iter().all(|r| r.status == 200),
        "the server never serves a range: {requests:?}"
    );
    assert_eq!(stats.distinct_connections(), 2);
}

/// RAMP3: the configured ceiling of one wins over range support.
#[tokio::test]
async fn ramp3_one_connection_setting_stays_single() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    let res = srv.file("one.bin").size(size).seed(SEED).build();
    let stats = res.stats();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_conns(data.path(), 1).await;

    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dir.path())
                .with_file_name("one.bin")
                .with_probe(thin_facts(res.url(), "one.bin")),
        )
        .await
        .unwrap();
    let done = job.join().await.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();
    assert_eq!(stats.requests().len(), 1, "{:?}", stats.requests());
}

/// RAMP4: the range-capable server refuses every extra connection. The first stream still
/// finishes the file; the refusals never fail the job and never exceed the server's one slot.
#[tokio::test]
async fn ramp4_refused_children_do_not_fail_the_download() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 2 * MIB;
    let res = srv
        .file("limited.bin")
        .size(size)
        .seed(SEED)
        .max_conns(1)
        .build();
    let stats = res.stats();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_conns(data.path(), 4).await;

    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dir.path())
                .with_file_name("limited.bin")
                .with_probe(thin_facts(res.url(), "limited.bin")),
        )
        .await
        .unwrap();
    let done = tokio::time::timeout(common::TIMEOUT, job.join())
        .await
        .expect("a refused child must not hang the job")
        .unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();

    let requests = stats.requests();
    assert!(
        requests.iter().any(|r| r.status == 429),
        "the server's refusal never reached the ramp: {requests:?}"
    );
    assert_eq!(
        stats.peak_concurrency(),
        1,
        "the server allows one connection at a time: {requests:?}"
    );
    assert!(
        requests
            .iter()
            .any(|r| matches!(r.status, 200 | 206) && r.bytes_served > KIB),
        "the first stream must carry the body: {requests:?}"
    );
}

/// RAMP8: a host that caps concurrent connections answers the refused one with `403` and a body
/// naming the cap. Keep the surviving connections, drop only the refused one, and finish the file;
/// the refusal must
/// never end the job or raise the expired-link box (`docs/adr/0041-an-expired-link-is-decided-at-the-end.md`).
#[tokio::test]
async fn ramp8_http_403_refusal_of_extra_children_never_fails_the_download() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 8 * MIB;
    let res = srv
        .file("capped.bin")
        .size(size)
        .seed(SEED)
        .max_conns(5)
        .throttle_status(403)
        .build();
    let stats = res.stats();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_conns(data.path(), 8).await;

    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dir.path())
                .with_file_name("capped.bin")
                .with_probe(thin_facts(res.url(), "capped.bin")),
        )
        .await
        .unwrap();
    let joined = tokio::time::timeout(common::TIMEOUT, job.join())
        .await
        .expect("a refused child must not hang the job");
    let state = job.snapshot().await.unwrap();
    assert!(
        joined.is_ok(),
        "the download must finish, not end on a refusal: ended with {:?}, state {:?}, detail {:?}, \
         peak {}, requests {:?}",
        joined.as_ref().err(),
        state.state,
        state.detail,
        stats.peak_concurrency(),
        stats
            .requests()
            .iter()
            .map(|r| (r.status, r.range, r.bytes_served))
            .collect::<Vec<_>>()
    );
    let done = joined.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();

    let requests = stats.requests();
    assert!(
        requests.iter().any(|r| r.status == 403),
        "the server's refusal never reached the ramp: {requests:?}"
    );
    // The cap is honoured: never more than the server allows were accepted at once.
    assert_eq!(
        stats.peak_concurrency(),
        5,
        "the server allows five connections at a time: {requests:?}"
    );
    // A child beyond the parent's own open-ended range carried real bytes, so the survivors
    // are not merely sitting there — the refusal did not strand the download on connection 0.
    assert!(
        requests.iter().any(|r| {
            matches!(r.status, 200 | 206)
                && r.range
                    .is_some_and(|(start, end)| start > 0 && end < size - 1)
                && r.bytes_served > KIB
        }),
        "a surviving child must carry part of the file: {requests:?}"
    );
    let final_state = job.snapshot().await.unwrap();
    assert_ne!(
        final_state.state,
        JobState::Failed(FailKind::SourceChanged),
        "a refused connection is not an expired link: {}",
        final_state.detail.as_deref().unwrap_or("<no detail>")
    );
}

/// RAMP9: the same 403 cap, on the pass a manually added link takes — one that arrived with the
/// size already known. Since ADR-0082 that pass opens with one plain GET and climbs like every
/// other, so what this pins is that a refusal never parks a job that started from known facts.
#[tokio::test]
async fn ramp9_http_403_refusal_on_a_planned_pass_never_fails_the_download() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 8 * MIB;
    let res = srv
        .file("capped_planned.bin")
        .size(size)
        .seed(SEED)
        .max_conns(5)
        .throttle_status(403)
        .build();
    let stats = res.stats();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_conns(data.path(), 8).await;

    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    let joined = tokio::time::timeout(common::TIMEOUT, job.join())
        .await
        .expect("a refused worker must not hang the job");
    let snap = job.snapshot().await.unwrap();
    assert!(
        joined.is_ok(),
        "a 403 refusal on the planned pass must not end the job: state {:?}, detail {:?}, \
         requests {:?}",
        snap.state,
        snap.detail,
        stats
            .requests()
            .iter()
            .map(|r| (r.status, r.range, r.bytes_served))
            .collect::<Vec<_>>()
    );
    let done = joined.unwrap();
    verify_file(&done.path, SEED, size).unwrap();
    assert!(
        stats.requests().iter().any(|r| r.status == 403),
        "the server's refusal never reached the pass: {:?}",
        stats.requests()
    );
    assert!(
        stats.requests().iter().filter(|r| r.status == 206).count() >= 2,
        "the pass must keep more than one connection under the cap instead of collapsing to one: {:?}",
        stats.requests()
    );
}

/// RAMP6: an empty file with no size facts answers the open-ended range request with
/// `416 bytes */0`; that is a complete empty download, not a range error.
#[tokio::test]
async fn ramp6_empty_thin_handoff_completes() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("empty.bin").size(0).seed(SEED).build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_conns(data.path(), 4).await;

    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dir.path())
                .with_file_name("empty.bin")
                .with_probe(thin_facts(res.url(), "empty.bin")),
        )
        .await
        .unwrap();

    let done = tokio::time::timeout(common::TIMEOUT, job.join())
        .await
        .expect("an empty file must complete")
        .unwrap();
    assert_eq!(done.size, 0);
    assert_eq!(
        std::fs::metadata(dir.path().join("empty.bin"))
            .unwrap()
            .len(),
        0
    );
}

/// RAMP7: a browser handoff can carry a size learned from an encoded response, while the
/// transfer asks for identity bytes. The Add dialog receives the browser's decoded total; when a
/// hint is still stale, the transfer's own total must replace it before any segment is scheduled.
#[tokio::test]
async fn ramp7_stale_size_hint_is_corrected_by_the_first_response() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    let res = srv.file("corrected.bin").size(size).seed(SEED).build();
    let stats = res.stats();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_conns(data.path(), 4).await;

    // The compressed length is smaller than the file; this is the shape that truncated the MSI.
    let stale = size / 2;
    let mut facts = thin_facts(res.url(), "corrected.bin");
    facts.total = Some(stale);

    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dir.path())
                .with_file_name("corrected.bin")
                .with_probe(facts),
        )
        .await
        .unwrap();
    let done = tokio::time::timeout(common::TIMEOUT, job.join())
        .await
        .expect("the corrected download must finish")
        .unwrap();

    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();

    let requests = stats.requests();
    assert_eq!(
        requests.first().and_then(|r| r.range),
        None,
        "the transfer is one plain GET, not a second ranged probe: {requests:?}"
    );
}

/// RAMP5: a signed link that has expired can answer 200 with the site's sign-in page. The page
/// must never be published under the archive's name; the job fails with its sentence and keeps the
/// bytes (ADR-0071 decision 5: no save-as-html offer).
#[tokio::test]
async fn ramp5_login_page_is_not_published_as_the_file() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("login.rar")
        .size(4 * KIB)
        .seed(SEED)
        .content_type("text/html; charset=utf-8")
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_conns(data.path(), 4).await;

    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dir.path())
                .with_file_name("login.rar")
                .with_probe(thin_facts(res.url(), "login.rar")),
        )
        .await
        .unwrap();

    let _ = tokio::time::timeout(common::TIMEOUT, job.join())
        .await
        .expect("the HTML guard must not leave the job waiting for a body");
    let paused = job.snapshot().await.unwrap();
    assert!(
        matches!(paused.state, JobState::Failed(FailKind::SourceChanged)),
        "{paused:?}"
    );
    assert!(
        !dir.path().join("login.rar").exists(),
        "the sign-in page must not be published as the archive"
    );
}

/// RAMP10: the near-miss RAMP5 must not catch. The server labels the body `text/html` but sends
/// the archive as an attachment; the label alone must not refuse a file the browser would save
/// (ADR-0140). If this fails, the guard is reading the type without the disposition.
#[tokio::test]
async fn ramp10_an_attachment_is_the_file_even_when_labelled_html() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * KIB;
    let res = srv
        .file("session.zip")
        .size(size)
        .seed(SEED)
        .content_type("text/html; charset=utf-8")
        .content_disposition("attachment; filename=\"session.zip\"")
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine_with_conns(data.path(), 4).await;

    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dir.path())
                .with_file_name("session.zip")
                .with_probe(thin_facts(res.url(), "session.zip")),
        )
        .await
        .unwrap();

    let done = tokio::time::timeout(common::TIMEOUT, job.join())
        .await
        .expect("the attachment must download")
        .expect("the job must finish");
    verify_file(&done.path, SEED, size).unwrap();
}
