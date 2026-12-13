//! M1 scenario tests, single-connection downloads: B1, B3, B4, B7, B8, B11 (plan 9.4).
//! Filename scenario B2 lives in `m1_filename.rs`.
//!
//! WRITTEN BEFORE THE IMPLEMENTATION (AGENTS.md "tests first"). They are expected to FAIL
//! until M1 is implemented. Do not weaken them; flag anything wrong to the human.

use std::path::Path;
use std::sync::{Arc, Mutex};

use anchor_core::{DownloadError, DownloadRequest, Engine, EngineConfig, Progress};
use anchor_testkit::{ChaosServer, Head, MIB, RangeLie, Ranges, verify_file};

const SEED: u64 = 11;

fn engine() -> Engine {
    // Zero backoff keeps retry tests fast and free of sleeps.
    Engine::new(EngineConfig {
        retry_backoff: std::time::Duration::ZERO,
        max_retries: 2,
        ..EngineConfig::default()
    })
}

/// All entries in `dir`, sorted. Used to prove no `.anchor` temp files or wrong files are left.
fn listing(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

fn dest() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

// ---------------------------------------------------------------- B1

/// B1 happy path: file downloads, content verified, the temp file is gone, name comes from the URL.
#[tokio::test]
async fn b1_happy_path_single_file_verified() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 3 * MIB + 17; // deliberately not aligned
    let res = srv.file("data.bin").size(size).seed(SEED).build();
    let dir = dest();

    let done = engine()
        .download(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();

    assert_eq!(done.file_name, "data.bin");
    assert_eq!(done.size, size);
    assert_eq!(done.path, dir.path().join("data.bin"));
    verify_file(&done.path, SEED, size).unwrap();
    assert_eq!(
        listing(dir.path()),
        vec!["data.bin"],
        "no temp file may remain"
    );
}

/// B1 progress: monotonic, never above the total, ends exactly at the total, reports the total.
#[tokio::test]
async fn b1_progress_is_monotonic_and_ends_at_total() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    let res = srv.file("p.bin").size(size).seed(SEED).build();
    let dir = dest();

    let seen: Arc<Mutex<Vec<Progress>>> = Arc::default();
    let sink = seen.clone();
    let req = DownloadRequest::new(res.url(), dir.path()).on_progress(move |p| {
        sink.lock().unwrap().push(p);
    });
    engine().download(req).await.unwrap();

    let seen = seen.lock().unwrap();
    assert!(!seen.is_empty(), "at least one progress event");
    let mut prev = 0;
    for p in seen.iter() {
        assert!(p.downloaded >= prev, "progress went backwards: {p:?}");
        assert!(p.downloaded <= size, "progress above total: {p:?}");
        if let Some(t) = p.total {
            assert_eq!(t, size);
        }
        prev = p.downloaded;
    }
    let last = seen.last().unwrap();
    assert_eq!(last.downloaded, size);
    assert_eq!(last.total, Some(size));
}

/// B1: the probe is a plain GET and the engine never needs HEAD.
#[tokio::test]
async fn b1_never_uses_head() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("h.bin").size(MIB).seed(SEED).build();
    let dir = dest();
    engine()
        .download(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    assert!(
        res.stats().requests().iter().all(|r| r.method == "GET"),
        "engine must not send HEAD"
    );
}

/// B1: the manual probe is a plain `GET` with no `Range`; the transfer may be the open-ended
/// `bytes=0-`, but `bytes=0-0` must never appear.
#[tokio::test]
async fn b1_manual_probe_is_a_plain_get() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("probe.bin").size(MIB).seed(SEED).build();
    let dir = dest();
    engine()
        .download(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();

    let requests = res.stats().requests();
    let first = requests.first().expect("the probe must reach the server");
    assert_eq!(first.method, "GET");
    assert_eq!(first.range, None, "probe must have no Range header");
    assert!(
        requests.iter().all(|r| r.range != Some((0, 0))),
        "probe and transfer must never send bytes=0-0: {requests:?}"
    );
}

/// B1: an HTTP error on the first probe is a clean failure and leaves nothing behind.
#[tokio::test]
async fn b1_404_fails_cleanly_with_no_files() {
    let srv = ChaosServer::start().await.unwrap();
    let dir = dest();
    let url = format!("http://{}/missing.bin", srv.addr());
    let err = engine()
        .download(DownloadRequest::new(url, dir.path()))
        .await
        .unwrap_err();
    assert_eq!(err, DownloadError::Http(404));
    assert!(listing(dir.path()).is_empty());
}

// ---------------------------------------------------------------- B3

/// B3: 301 -> 302 -> 307 -> 308 chain lands on the file; the name comes from the FINAL url.
#[tokio::test]
async fn b3_redirect_chain_follows_all_status_codes_and_names_from_final_url() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("final/real-name.bin").size(MIB).seed(SEED).build();
    let a = srv.redirect("a", 301, "/b");
    srv.redirect("b", 302, "/c");
    srv.redirect("c", 307, "/d");
    srv.redirect("d", 308, "/final/real-name.bin");
    let dir = dest();

    let done = engine()
        .download(DownloadRequest::new(a, dir.path()))
        .await
        .unwrap();

    assert_eq!(done.file_name, "real-name.bin");
    verify_file(&done.path, SEED, MIB).unwrap();
    assert_eq!(listing(dir.path()), vec!["real-name.bin"]);
    drop(res);
}

/// B3: redirect to a different origin (different port = different host for our purposes).
#[tokio::test]
async fn b3_cross_origin_redirect_works() {
    let origin = ChaosServer::start().await.unwrap();
    let cdn = ChaosServer::start().await.unwrap();
    let res = cdn.file("blob.bin").size(MIB).seed(SEED).build();
    let entry = origin.redirect("go", 302, res.url());
    let dir = dest();

    let done = engine()
        .download(DownloadRequest::new(entry, dir.path()))
        .await
        .unwrap();

    verify_file(&done.path, SEED, MIB).unwrap();
    assert_eq!(done.file_name, "blob.bin");
}

/// B3: a redirect loop fails fast and cleanly.
#[tokio::test]
async fn b3_redirect_loop_fails_cleanly() {
    let srv = ChaosServer::start().await.unwrap();
    let a = srv.redirect("loop-a", 302, "/loop-b");
    srv.redirect("loop-b", 302, "/loop-a");
    let dir = dest();

    let err = engine()
        .download(DownloadRequest::new(a, dir.path()))
        .await
        .unwrap_err();

    assert_eq!(err, DownloadError::RedirectLoop);
    assert!(listing(dir.path()).is_empty());
}

/// B3: exactly 10 redirects is allowed; 11 is `TooManyRedirects` (plan 4.3 "limit 10").
#[tokio::test]
async fn b3_redirect_limit_is_exactly_ten() {
    let srv = ChaosServer::start().await.unwrap();
    srv.file("end.bin").size(1024).seed(SEED).build();
    // chain-0 -> chain-1 -> ... -> chain-N -> /end.bin
    let build_chain = |hops: usize| -> String {
        for i in 0..hops {
            let target = if i + 1 == hops {
                "/end.bin".to_string()
            } else {
                format!("/chain{hops}-{}", i + 1)
            };
            srv.redirect(&format!("chain{hops}-{i}"), 302, &target);
        }
        format!("http://{}/chain{hops}-0", srv.addr())
    };
    let dir = dest();

    let ok = engine()
        .download(DownloadRequest::new(build_chain(10), dir.path()))
        .await
        .unwrap();
    verify_file(&ok.path, SEED, 1024).unwrap();

    let dir2 = dest();
    let err = engine()
        .download(DownloadRequest::new(build_chain(11), dir2.path()))
        .await
        .unwrap_err();
    assert_eq!(err, DownloadError::TooManyRedirects);
    assert!(listing(dir2.path()).is_empty());
}

// ---------------------------------------------------------------- B4

/// B4: chunked response with no Content-Length: completes, content verified, total unknown
/// while downloading, and the final size is reported correctly.
#[tokio::test]
async fn b4_unknown_length_completes_single_connection() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 2 * MIB + 5;
    let res = srv
        .file("chunked.bin")
        .size(size)
        .seed(SEED)
        .unknown_length()
        .build();
    let dir = dest();

    let seen: Arc<Mutex<Vec<Progress>>> = Arc::default();
    let sink = seen.clone();
    let done = engine()
        .download(
            DownloadRequest::new(res.url(), dir.path()).on_progress(move |p| {
                sink.lock().unwrap().push(p);
            }),
        )
        .await
        .unwrap();

    assert_eq!(done.size, size);
    verify_file(&done.path, SEED, size).unwrap();
    assert!(
        seen.lock().unwrap().iter().all(|p| p.total.is_none()),
        "total must stay None when the server declares no length"
    );
    assert_eq!(seen.lock().unwrap().last().unwrap().downloaded, size);
    assert!(res.stats().distinct_connections() <= 2);
    assert_eq!(listing(dir.path()), vec!["chunked.bin"]);
}

// ---------------------------------------------------------------- B7

/// B7: HEAD returns 405 -> download still works (we never depend on HEAD).
#[tokio::test]
async fn b7_head_405_does_not_matter() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("nohead.bin")
        .size(MIB)
        .seed(SEED)
        .head(Head::Status(405))
        .build();
    let dir = dest();
    let done = engine()
        .download(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    verify_file(&done.path, SEED, MIB).unwrap();
}

/// B7: HEAD lies about the length -> the real length wins; nothing is preallocated or truncated wrongly.
#[tokio::test]
async fn b7_head_wrong_length_is_ignored() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("lyinghead.bin")
        .size(MIB + 1)
        .seed(SEED)
        .head(Head::WrongLength)
        .build();
    let dir = dest();
    let done = engine()
        .download(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    assert_eq!(done.size, MIB + 1);
    verify_file(&done.path, SEED, MIB + 1).unwrap();
}

// ---------------------------------------------------------------- B8

/// B8: zero-byte file from a server that advertises ranges. The plain probe reads
/// `Content-Length: 0`; no one-byte range is sent.
#[tokio::test]
async fn b8_zero_byte_file_with_ranges_honored() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("empty.bin").size(0).build();
    let dir = dest();
    let done = engine()
        .download(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    assert_eq!(done.size, 0);
    verify_file(&done.path, SEED, 0).unwrap();
    assert_eq!(listing(dir.path()), vec!["empty.bin"]);
}

/// B8: zero-byte file from a server that ignores Range (plain 200 with Content-Length: 0).
#[tokio::test]
async fn b8_zero_byte_file_with_ranges_ignored() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("empty2.bin")
        .size(0)
        .ranges(Ranges::Ignore)
        .build();
    let dir = dest();
    let done = engine()
        .download(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    assert_eq!(done.size, 0);
    assert_eq!(std::fs::metadata(&done.path).unwrap().len(), 0);
}

// ---------------------------------------------------------------- B11

/// B11: the server returns a malformed `Content-Range` on the transfer's ranged response. The
/// engine must not trust it. Design decision pinned here: fall back to an unranged request and
/// succeed with correct bytes.
#[tokio::test]
async fn b11_malformed_content_range_never_corrupts() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("badrange.bin")
        .size(MIB + 3)
        .seed(SEED)
        .range_lie(RangeLie::Malformed)
        .build();
    let dir = dest();
    let done = engine()
        .download(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    assert_eq!(done.size, MIB + 3);
    verify_file(&done.path, SEED, MIB + 3).unwrap();
}

/// B11: well-formed but wrong `Content-Range` on the transfer (start does not match the
/// open-ended request).
#[tokio::test]
async fn b11_content_range_with_wrong_start_never_corrupts() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("shifted.bin")
        .size(MIB + 3)
        .seed(SEED)
        .range_lie(RangeLie::WrongStart)
        .build();
    let dir = dest();
    let done = engine()
        .download(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    verify_file(&done.path, SEED, MIB + 3).unwrap();
}

/// B11 / plan 4.8: body shorter than declared. Retries are exhausted, so the job fails with
/// `Truncated` and NO file exists at the final name (a short file must never look complete).
#[tokio::test]
async fn b11_truncated_body_fails_without_a_final_file() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("short.bin")
        .size(2 * MIB)
        .seed(SEED)
        .ranges(Ranges::Ignore)
        .truncate_body_after(MIB)
        .build();
    let dir = dest();

    let err = engine()
        .download(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap_err();

    assert_eq!(err, DownloadError::Truncated);
    let names = listing(dir.path());
    assert!(
        !names.contains(&"short.bin".to_string()),
        "a truncated download must never appear under its final name: {names:?}"
    );
    // The retry policy was actually used: 1 initial attempt + 2 retries (config above).
    let gets = res
        .stats()
        .requests()
        .iter()
        .filter(|r| r.status == 200)
        .count();
    assert!(gets >= 3, "expected at least 3 attempts, saw {gets}");
}

// ---------------------------------------------------------------- B2 (collisions, needs the engine)

/// B2 collisions: a second download of the same name gets `_2` appended before the extension;
/// never overwrites.
#[tokio::test]
async fn b2_name_collision_gets_numbered_suffix_and_never_overwrites() {
    let srv = ChaosServer::start().await.unwrap();
    let a = srv.file("same.bin").size(1000).seed(1).build();
    let b = srv.file("other/same.bin").size(2000).seed(2).build();
    let dir = dest();

    let first = engine()
        .download(DownloadRequest::new(a.url(), dir.path()))
        .await
        .unwrap();
    let second = engine()
        .download(DownloadRequest::new(b.url(), dir.path()))
        .await
        .unwrap();
    let third = engine()
        .download(DownloadRequest::new(b.url(), dir.path()))
        .await
        .unwrap();

    assert_eq!(first.file_name, "same.bin");
    assert_eq!(second.file_name, "same_2.bin");
    assert_eq!(third.file_name, "same_3.bin");
    verify_file(&first.path, 1, 1000).unwrap();
    verify_file(&second.path, 2, 2000).unwrap();
    verify_file(&third.path, 2, 2000).unwrap();
    assert_eq!(
        listing(dir.path()),
        vec!["same.bin", "same_2.bin", "same_3.bin"]
    );
}

/// B2 collisions are case-insensitive (Windows and default macOS volumes are).
#[tokio::test]
async fn b2_collision_is_case_insensitive() {
    let srv = ChaosServer::start().await.unwrap();
    let a = srv.file("report.pdf").size(100).seed(1).build();
    let b = srv.file("REPORT.PDF").size(100).seed(2).build();
    let dir = dest();

    engine()
        .download(DownloadRequest::new(a.url(), dir.path()))
        .await
        .unwrap();
    let second = engine()
        .download(DownloadRequest::new(b.url(), dir.path()))
        .await
        .unwrap();

    assert_eq!(second.file_name, "REPORT_2.PDF");
}

/// B2 end to end: Content-Disposition (Arabic) beats the URL name, and the file lands in dest_dir.
#[tokio::test]
async fn b2_content_disposition_arabic_name_end_to_end() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("ugly-url-name")
        .size(MIB)
        .seed(SEED)
        .content_disposition("attachment; filename*=UTF-8''%D9%85%D9%84%D9%81.bin")
        .build();
    let dir = dest();
    let done = engine()
        .download(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    assert_eq!(done.file_name, "ملف.bin");
    verify_file(&done.path, SEED, MIB).unwrap();
}

/// B2 end to end: a traversal attempt cannot write outside dest_dir.
#[tokio::test]
async fn b2_path_traversal_cannot_escape_dest_dir() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("t.bin")
        .size(1000)
        .seed(SEED)
        .content_disposition("attachment; filename=\"../../escaped.txt\"")
        .build();
    let root = dest();
    let dir = root.path().join("inner").join("deeper");
    std::fs::create_dir_all(&dir).unwrap();

    let done = engine()
        .download(DownloadRequest::new(res.url(), &dir))
        .await
        .unwrap();

    assert_eq!(done.path, dir.join("escaped.txt"));
    assert!(!root.path().join("escaped.txt").exists());
    assert!(!root.path().join("inner").join("escaped.txt").exists());
}

/// B2 end to end: Windows reserved names are not written as-is.
#[tokio::test]
async fn b2_reserved_windows_name_is_renamed_end_to_end() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("r.bin")
        .size(100)
        .seed(SEED)
        .content_disposition("attachment; filename=\"CON.txt\"")
        .build();
    let dir = dest();
    let done = engine()
        .download(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    assert_eq!(done.file_name, "_CON.txt");
}
