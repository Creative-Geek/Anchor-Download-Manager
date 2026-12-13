//! Self-tests for the ChaosServer: the testkit must be trustworthy before anything is built on it.

use anchor_testkit::{ChaosServer, Head, MIB, RangeLie, Ranges, first_mismatch};

const SIZE: u64 = MIB + 5;
const SEED: u64 = 7;

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .pool_max_idle_per_host(0)
        .build()
        .unwrap()
}

#[tokio::test]
async fn serves_full_file_with_correct_content_and_headers() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("a.bin").size(SIZE).seed(SEED).build();
    let resp = client().get(res.url()).send().await.unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["content-length"], SIZE.to_string());
    assert_eq!(resp.headers()["accept-ranges"], "bytes");
    let body = resp.bytes().await.unwrap();
    assert_eq!(body.len() as u64, SIZE);
    assert_eq!(first_mismatch(SEED, 0, &body), None);
}

#[tokio::test]
async fn honors_closed_open_ended_and_suffix_ranges() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("a.bin").size(SIZE).seed(SEED).build();
    let c = client();

    let cases: [(&str, u64, u64); 3] = [
        ("bytes=1000-1999", 1000, 1999),
        ("bytes=1048000-", 1_048_000, SIZE - 1),
        ("bytes=-10", SIZE - 10, SIZE - 1),
    ];
    for (hdr, a, b) in cases {
        let resp = c.get(res.url()).header("Range", hdr).send().await.unwrap();
        assert_eq!(resp.status(), 206, "{hdr}");
        assert_eq!(
            resp.headers()["content-range"],
            format!("bytes {a}-{b}/{SIZE}"),
            "{hdr}"
        );
        let body = resp.bytes().await.unwrap();
        assert_eq!(body.len() as u64, b - a + 1, "{hdr}");
        assert_eq!(first_mismatch(SEED, a, &body), None, "{hdr}");
    }
}

#[tokio::test]
async fn range_past_end_is_416_with_total_length() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("a.bin").size(SIZE).seed(SEED).build();
    let resp = client()
        .get(res.url())
        .header("Range", format!("bytes={SIZE}-"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 416);
    assert_eq!(resp.headers()["content-range"], format!("bytes */{SIZE}"));
}

#[tokio::test]
async fn ignore_mode_answers_200_with_whole_body_even_for_range_requests() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("a.bin")
        .size(SIZE)
        .seed(SEED)
        .ranges(Ranges::Ignore)
        .build();
    let resp = client()
        .get(res.url())
        .header("Range", "bytes=10-19")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert!(resp.headers().get("accept-ranges").is_none());
    let body = resp.bytes().await.unwrap();
    assert_eq!(body.len() as u64, SIZE);
    assert_eq!(first_mismatch(SEED, 0, &body), None);
}

#[tokio::test]
async fn head_reports_length_without_a_body() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("a.bin").size(SIZE).seed(SEED).build();
    let resp = client().head(res.url()).send().await.unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["content-length"], SIZE.to_string());
    assert!(resp.bytes().await.unwrap().is_empty());
    assert_eq!(res.stats().total_bytes_served(), 0);
}

#[tokio::test]
async fn zero_byte_file_is_served_and_ranges_on_it_are_416() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("empty").size(0).build();
    let c = client();
    let ok = c.get(res.url()).send().await.unwrap();
    assert_eq!(ok.status(), 200);
    assert!(ok.bytes().await.unwrap().is_empty());
    let r = c
        .get(res.url())
        .header("Range", "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 416);
    assert_eq!(r.headers()["content-range"], "bytes */0");
}

#[tokio::test]
async fn unknown_path_is_404() {
    let srv = ChaosServer::start().await.unwrap();
    let url = format!("http://{}/nope", srv.addr());
    assert_eq!(client().get(url).send().await.unwrap().status(), 404);
}

#[tokio::test]
async fn stats_count_bytes_served_per_request_and_range() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("a.bin").size(SIZE).seed(SEED).build();
    let c = client();
    for (hdr, len) in [("bytes=0-99", 100), ("bytes=500-699", 200)] {
        let body = c
            .get(res.url())
            .header("Range", hdr)
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert_eq!(body.len(), len);
    }
    let stats = res.stats();
    assert_eq!(stats.total_bytes_served(), 300);
    let reqs = stats.requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].range, Some((0, 99)));
    assert_eq!(reqs[1].range, Some((500, 699)));
    assert!(reqs.iter().all(|r| r.status == 206));
}

#[tokio::test]
async fn separate_clients_use_distinct_connections() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("a.bin").size(1000).build();
    for _ in 0..2 {
        // a fresh client with pooling disabled opens a fresh TCP connection each time
        client()
            .get(res.url())
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
    }
    assert_eq!(res.stats().distinct_connections(), 2);
}

// ---- M1 additions: faults needed by the B-series scenarios ----

fn no_redirect_client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

#[tokio::test]
async fn redirect_returns_status_and_location_for_each_code() {
    let srv = ChaosServer::start().await.unwrap();
    for code in [301u16, 302, 303, 307, 308] {
        let url = srv.redirect(&format!("r{code}"), code, "/target");
        let resp = no_redirect_client().get(url).send().await.unwrap();
        assert_eq!(resp.status().as_u16(), code);
        assert_eq!(resp.headers()["location"], "/target");
    }
}

#[tokio::test]
async fn head_modes_405_and_wrong_length() {
    let srv = ChaosServer::start().await.unwrap();
    let nohead = srv.file("a").size(1000).head(Head::Status(405)).build();
    let lying = srv.file("b").size(1000).head(Head::WrongLength).build();
    let c = client();
    assert_eq!(c.head(nohead.url()).send().await.unwrap().status(), 405);
    let resp = c.head(lying.url()).send().await.unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["content-length"], "1123");
    // GET is unaffected by HEAD behavior
    assert_eq!(
        c.get(lying.url())
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap()
            .len(),
        1000
    );
    // HEAD requests are recorded as such
    assert!(lying.stats().requests().iter().any(|r| r.method == "HEAD"));
}

#[tokio::test]
async fn unknown_length_is_chunked_without_content_length_or_ranges() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("c").size(SIZE).seed(SEED).unknown_length().build();
    let resp = client()
        .get(res.url())
        .header("Range", "bytes=0-9")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert!(resp.headers().get("content-length").is_none());
    assert!(resp.headers().get("accept-ranges").is_none());
    assert_eq!(resp.headers()["transfer-encoding"], "chunked");
    let body = resp.bytes().await.unwrap();
    assert_eq!(body.len() as u64, SIZE);
    assert_eq!(first_mismatch(SEED, 0, &body), None);
}

#[tokio::test]
async fn range_lies_change_only_the_content_range_header() {
    let srv = ChaosServer::start().await.unwrap();
    let bad = srv
        .file("m")
        .size(SIZE)
        .seed(SEED)
        .range_lie(RangeLie::Malformed)
        .build();
    let shifted = srv
        .file("s")
        .size(SIZE)
        .seed(SEED)
        .range_lie(RangeLie::WrongStart)
        .build();
    let c = client();

    let r = c
        .get(bad.url())
        .header("Range", "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 206);
    assert_eq!(r.headers()["content-range"], "bytes garbage");

    let r = c
        .get(shifted.url())
        .header("Range", "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 206);
    assert_eq!(r.headers()["content-range"], format!("bytes 1-1/{SIZE}"));
    // the body is still the correct bytes for the requested range
    let body = r.bytes().await.unwrap();
    assert_eq!(first_mismatch(SEED, 0, &body), None);
}

#[tokio::test]
async fn truncated_body_ends_early_and_the_client_sees_an_error() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("t")
        .size(2 * MIB)
        .seed(SEED)
        .ranges(Ranges::Ignore)
        .truncate_body_after(MIB)
        .build();
    let resp = client().get(res.url()).send().await.unwrap();
    assert_eq!(resp.headers()["content-length"], (2 * MIB).to_string());
    assert!(
        resp.bytes().await.is_err(),
        "client must notice the short body"
    );
    assert_eq!(res.stats().total_bytes_served(), MIB);
}

#[tokio::test]
async fn content_disposition_and_content_type_headers_are_sent() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("x")
        .size(10)
        .content_disposition("attachment; filename=\"a.pdf\"")
        .content_type("application/pdf")
        .build();
    let resp = client().get(res.url()).send().await.unwrap();
    assert_eq!(
        resp.headers()["content-disposition"],
        "attachment; filename=\"a.pdf\""
    );
    assert_eq!(resp.headers()["content-type"], "application/pdf");
}

#[tokio::test]
async fn per_conn_rate_throttles_the_transfer() {
    // The limiter only earns its keep if it actually delays bytes. If it silently did
    // nothing, every "pause mid-transfer" scenario would be racy again.
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("slow.bin")
        .size(MIB)
        .seed(SEED)
        .per_conn_rate(2 * MIB)
        .build();

    let started = std::time::Instant::now();
    let body = client()
        .get(res.url())
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let elapsed = started.elapsed();

    assert_eq!(body.len() as u64, MIB);
    assert_eq!(
        first_mismatch(SEED, 0, &body),
        None,
        "throttling must not alter the bytes"
    );
    // One MiB at two MiB/s is half a second. Allow slack for a loaded CI machine, but reject
    // a run that completed at full speed, which would mean the limiter is broken.
    let floor = std::time::Duration::from_millis(250);
    assert!(
        elapsed >= floor,
        "throttled transfer finished in {elapsed:?}, expected at least {floor:?}"
    );
}

#[tokio::test]
async fn max_conns_returns_429_with_retry_after() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("cap.bin")
        .size(MIB)
        .seed(SEED)
        .per_conn_rate(100 * 1024)
        .max_conns(1)
        .retry_after(2)
        .build();

    let c = client();
    // First request occupies the single connection
    let resp1 = c.get(res.url()).send().await.unwrap();
    assert_eq!(resp1.status(), 200);

    // Second concurrent request must hit the cap
    let resp2 = client().get(res.url()).send().await.unwrap();
    assert_eq!(resp2.status(), 429);
    assert_eq!(resp2.headers()["retry-after"], "2");

    // Dropping or finishing first request frees the slot
    drop(resp1);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let resp3 = client().get(res.url()).send().await.unwrap();
    assert_eq!(resp3.status(), 200);
}

#[tokio::test]
async fn drop_conn_after_cuts_stream_early() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("drop.bin")
        .size(MIB)
        .seed(SEED)
        .drop_conn_after(0, 100 * 1024)
        .build();

    let res = client().get(res.url()).send().await;
    if let Ok(resp) = res {
        assert!(resp.bytes().await.is_err(), "stream must be cut early");
    }
}

#[tokio::test]
async fn range_lie_for_requests_lies_only_specified_count() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("lie_count.bin")
        .size(MIB)
        .seed(SEED)
        .range_lie_for_requests(1, RangeLie::WrongStart)
        .build();

    let c = client();
    let r1 = c
        .get(res.url())
        .header("Range", "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), 206);
    assert_eq!(r1.headers()["content-range"], format!("bytes 1-1/{MIB}"));

    let r2 = c
        .get(res.url())
        .header("Range", "bytes=0-0")
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), 206);
    assert_eq!(r2.headers()["content-range"], format!("bytes 0-0/{MIB}"));
}

#[tokio::test]
async fn fail_after_bytes_cuts_stream_then_rejects() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("fail_cut.bin")
        .size(MIB)
        .seed(SEED)
        .fail_after_bytes(100 * 1024, 403)
        .build();

    let c = client();
    // First request starts downloading and cuts when cutoff is reached
    let r1 = c.get(res.url()).send().await;
    if let Ok(resp) = r1 {
        let _ = resp.bytes().await;
    }

    // Subsequent request is rejected with 403
    let r2 = c.get(res.url()).send().await.unwrap();
    assert_eq!(r2.status(), 403);
}

#[tokio::test]
async fn require_header_and_cookie_enforced() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("auth.bin")
        .size(1024)
        .seed(SEED)
        .require_header("authorization", "Bearer token123")
        .require_cookie("session=valid")
        .build();

    let c = client();
    // Missing both -> 401
    let r1 = c.get(res.url()).send().await.unwrap();
    assert_eq!(r1.status(), 401);

    // Only header -> 401
    let r2 = c
        .get(res.url())
        .header("Authorization", "Bearer token123")
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), 401);

    // Both -> 200
    let r3 = c
        .get(res.url())
        .header("Authorization", "Bearer token123")
        .header("Cookie", "session=valid; other=1")
        .send()
        .await
        .unwrap();
    assert_eq!(r3.status(), 200);
}

#[tokio::test]
async fn corrupt_range_modifies_only_specified_window() {
    let srv = ChaosServer::start().await.unwrap();
    let corrupt_seed = SEED + 999;
    let res = srv
        .file("corrupt.bin")
        .size(10 * 1024)
        .seed(SEED)
        .corrupt_range(2048, 4096, corrupt_seed)
        .build();

    let c = client();
    let body = c
        .get(res.url())
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(body.len(), 10 * 1024);

    // Before corrupt window matches SEED
    assert_eq!(first_mismatch(SEED, 0, &body[..2048]), None);
    // Corrupt window matches corrupt_seed
    assert_eq!(first_mismatch(corrupt_seed, 2048, &body[2048..4096]), None);
    // After corrupt window matches SEED
    assert_eq!(first_mismatch(SEED, 4096, &body[4096..]), None);
}
