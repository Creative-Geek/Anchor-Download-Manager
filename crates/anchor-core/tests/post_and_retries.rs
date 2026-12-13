//! Integration tests for form-POST downloads, four-step HTTP 403 header fallback retries, and
//! expired-link `original_url` recovery (`ADR-0138`).

mod common;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use anchor_core::{DownloadRequest, JobState};
use anchor_testkit::KIB;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

#[derive(Clone, Debug)]
struct RecordedRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: String,
}

impl RecordedRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }
}

#[derive(Clone, Debug)]
struct HttpResponse {
    status: u16,
    reason: &'static str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    /// Optional cap on how many body bytes are written before dropping the connection cleanly
    /// mid-stream (used to deterministically pause or interrupt after writing partial bytes).
    truncate_after: Option<usize>,
    /// Optional barrier waited after writing `split_at` bytes until released via `watch`.
    pause_after_bytes: Option<(usize, watch::Receiver<bool>)>,
}

impl HttpResponse {
    fn ok(body: Vec<u8>) -> Self {
        Self {
            status: 200,
            reason: "OK",
            headers: vec![
                ("Accept-Ranges".into(), "bytes".into()),
                ("Content-Type".into(), "application/octet-stream".into()),
                ("Content-Length".into(), body.len().to_string()),
            ],
            body,
            truncate_after: None,
            pause_after_bytes: None,
        }
    }

    fn partial(start: u64, end: u64, total: u64, slice: Vec<u8>) -> Self {
        Self {
            status: 206,
            reason: "Partial Content",
            headers: vec![
                ("Accept-Ranges".into(), "bytes".into()),
                ("Content-Type".into(), "application/octet-stream".into()),
                (
                    "Content-Range".into(),
                    format!("bytes {start}-{end}/{total}"),
                ),
                ("Content-Length".into(), slice.len().to_string()),
            ],
            body: slice,
            truncate_after: None,
            pause_after_bytes: None,
        }
    }

    fn status(status: u16, reason: &'static str) -> Self {
        Self {
            status,
            reason,
            headers: vec![("Content-Length".into(), "0".into())],
            body: Vec::new(),
            truncate_after: None,
            pause_after_bytes: None,
        }
    }

    fn redirect(location: String) -> Self {
        Self {
            status: 302,
            reason: "Found",
            headers: vec![
                ("Location".into(), location),
                ("Content-Length".into(), "0".into()),
            ],
            body: Vec::new(),
            truncate_after: None,
            pause_after_bytes: None,
        }
    }
}

fn deterministic_payload(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| ((i * 31 + (i >> 8) * 17) & 0xff) as u8)
        .collect()
}

fn parse_range_header(val: &str, total: usize) -> Option<(usize, usize)> {
    let spec = val.trim().strip_prefix("bytes=")?;
    let (s, e) = spec.split_once('-')?;
    let start: usize = s.trim().parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if e.trim().is_empty() {
        total - 1
    } else {
        e.trim().parse::<usize>().ok()?.min(total - 1)
    };
    (start <= end).then_some((start, end))
}

async fn read_http_request(stream: &mut TcpStream) -> Option<RecordedRequest> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 2048];
    let header_end;
    loop {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
    }
    let head = String::from_utf8_lossy(&buf[..header_end - 4]);
    let mut lines = head.split("\r\n");
    let req_line = lines.next()?;
    let mut parts = req_line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_len = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    while buf.len() < header_end + content_len {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let body_end = (header_end + content_len).min(buf.len());
    let body = String::from_utf8_lossy(&buf[header_end..body_end]).into_owned();
    Some(RecordedRequest {
        method,
        path,
        headers,
        body,
    })
}

async fn write_http_response(stream: &mut TcpStream, resp: HttpResponse) {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nConnection: close\r\n",
        resp.status, resp.reason
    );
    for (k, v) in &resp.headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    if stream.write_all(head.as_bytes()).await.is_err() {
        return;
    }

    if let Some((split_at, mut gate_rx)) = resp.pause_after_bytes {
        let first = split_at.min(resp.body.len());
        if stream.write_all(&resp.body[..first]).await.is_err() {
            return;
        }
        let _ = stream.flush().await;
        while !*gate_rx.borrow() {
            if gate_rx.changed().await.is_err() {
                break;
            }
        }
        if let Some(cap) = resp.truncate_after {
            let end = cap.min(resp.body.len());
            if end > first {
                let _ = stream.write_all(&resp.body[first..end]).await;
            }
            return;
        }
        let _ = stream.write_all(&resp.body[first..]).await;
        return;
    }

    if let Some(cap) = resp.truncate_after {
        let end = cap.min(resp.body.len());
        let _ = stream.write_all(&resp.body[..end]).await;
    } else {
        let _ = stream.write_all(&resp.body).await;
    }
}

struct TestServer {
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    _task: tokio::task::JoinHandle<()>,
}

impl TestServer {
    async fn start<F>(handler: F) -> Self
    where
        F: Fn(&RecordedRequest, usize) -> HttpResponse + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let reqs_clone = requests.clone();
        let handler = Arc::new(handler);

        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let reqs = reqs_clone.clone();
                let handler = handler.clone();
                tokio::spawn(async move {
                    if let Some(req) = read_http_request(&mut stream).await {
                        let idx = {
                            let mut guard = reqs.lock().unwrap();
                            let i = guard.len();
                            guard.push(req.clone());
                            i
                        };
                        let resp = handler(&req, idx);
                        write_http_response(&mut stream, resp).await;
                    }
                });
            }
        });

        Self {
            addr,
            requests,
            _task: task,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap().clone()
    }
}

/// Form-submitted POST downloads send the body + Content-Type on the probe, main pass, child
/// range workers, and resumed passes after pause.
#[tokio::test]
async fn direct_post_download_and_resumed_range_replay_body() {
    let size = 512 * KIB as usize;
    let payload = Arc::new(deterministic_payload(size));
    let (pause_tx, pause_rx) = watch::channel(false);
    let payload_srv = payload.clone();

    let srv = TestServer::start(move |req, _| {
        if req.path != "/export.bin" {
            return HttpResponse::status(404, "Not Found");
        }
        if req.method != "POST" {
            return HttpResponse::status(405, "Method Not Allowed");
        }
        if req.header("content-type") != Some("application/x-www-form-urlencoded") {
            return HttpResponse::status(415, "Unsupported Media Type");
        }
        if req.body != "token=secret&file=report" {
            return HttpResponse::status(403, "Bad POST body");
        }
        if let Some(range) = req.header("range") {
            let Some((start, end)) = parse_range_header(range, payload_srv.len()) else {
                return HttpResponse::status(416, "Range Not Satisfiable");
            };
            HttpResponse::partial(
                start as u64,
                end as u64,
                payload_srv.len() as u64,
                payload_srv[start..=end].to_vec(),
            )
        } else {
            let mut resp = HttpResponse::ok((*payload_srv).clone());
            // Deliver 192 KiB, then wait until pause releases so we capture an incomplete slice.
            resp.pause_after_bytes = Some((192 * KIB as usize, pause_rx.clone()));
            resp
        }
    })
    .await;

    let data = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let cfg = anchor_core::EngineConfig {
        max_conns: 2,
        ..common::config()
    };
    let eng = anchor_core::Engine::open(cfg, data.path()).await.unwrap();

    let (req, mut watcher) = common::watched(
        DownloadRequest::new(srv.url("/export.bin"), dest.path())
            .with_file_name("report.bin")
            .with_post_data(
                "token=secret&file=report",
                Some("application/x-www-form-urlencoded".to_string()),
            ),
    );
    let job = eng.enqueue(req).await.unwrap();
    assert!(
        watcher.reached(128 * KIB).await,
        "must receive initial POST bytes"
    );

    job.pause().await.unwrap();
    let _ = pause_tx.send(true);
    let paused = common::wait_for_state(&job, JobState::Paused).await;
    assert!(paused.downloaded >= 128 * KIB);

    job.resume().await.unwrap();
    let done = job.join().await.unwrap();
    assert_eq!(done.size, size as u64);
    assert_eq!(std::fs::read(&done.path).unwrap(), *payload);

    let reqs = srv.requests();
    assert!(
        reqs.len() >= 2,
        "expected initial + resumed POST requests, got {}",
        reqs.len()
    );
    for (i, r) in reqs.iter().enumerate() {
        assert_eq!(r.method, "POST", "request {i} must be POST: {r:?}");
        assert_eq!(
            r.body, "token=secret&file=report",
            "request {i} lost POST body"
        );
        assert_eq!(
            r.header("content-type"),
            Some("application/x-www-form-urlencoded"),
            "request {i} lost Content-Type"
        );
    }
    assert!(
        reqs.iter().any(|r| r
            .header("range")
            .is_some_and(|v| v.starts_with("bytes=") && v != "bytes=0-")),
        "expected non-zero ranged POST resume/child request: {reqs:?}"
    );
}

/// A `POST -> 302 -> GET` form download persists `prior_headers` and `prior_post_data` across an
/// engine restart. When the temporary CDN link expires (`410`) mid-resume, Anchor falls back to
/// `original_url` (`Url0`), re-POSTs the saved payload with `prior_headers`, follows the new `302`
/// to a fresh CDN URL, and completes seamlessly.
#[tokio::test]
async fn post_redirect_downgrades_and_expired_cdn_recovers_via_original_url() {
    let size = 512 * KIB as usize;
    let payload = Arc::new(deterministic_payload(size));
    let v1_expired = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let origin_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (cdn_pause_tx, cdn_pause_rx) = watch::channel(false);

    let payload_cdn = payload.clone();
    let v1_flag = v1_expired.clone();
    let cdn_srv = TestServer::start(move |req, _| {
        // Cross-host 302 must downgrade POST->GET and strip origin Cookie and Content-Type.
        if req.method != "GET" {
            return HttpResponse::status(405, "Expected GET after 302");
        }
        if req.header("cookie").is_some() {
            return HttpResponse::status(403, "Origin Cookie must not leak to CDN");
        }
        if req.header("content-type").is_some() {
            return HttpResponse::status(400, "POST Content-Type must not leak to GET");
        }

        match req.path.as_str() {
            "/v1.bin" => {
                if v1_flag.load(std::sync::atomic::Ordering::SeqCst) {
                    return HttpResponse::status(410, "Gone");
                }
                let mut resp = if let Some(r) = req.header("range") {
                    let Some((start, end)) = parse_range_header(r, payload_cdn.len()) else {
                        return HttpResponse::status(416, "Range Not Satisfiable");
                    };
                    HttpResponse::partial(
                        start as u64,
                        end as u64,
                        payload_cdn.len() as u64,
                        payload_cdn[start..=end].to_vec(),
                    )
                } else {
                    HttpResponse::ok((*payload_cdn).clone())
                };
                resp.pause_after_bytes = Some((192 * KIB as usize, cdn_pause_rx.clone()));
                resp
            }
            "/v2.bin" => {
                if let Some(r) = req.header("range") {
                    let Some((start, end)) = parse_range_header(r, payload_cdn.len()) else {
                        return HttpResponse::status(416, "Range Not Satisfiable");
                    };
                    HttpResponse::partial(
                        start as u64,
                        end as u64,
                        payload_cdn.len() as u64,
                        payload_cdn[start..=end].to_vec(),
                    )
                } else {
                    HttpResponse::ok((*payload_cdn).clone())
                }
            }
            _ => HttpResponse::status(404, "Not Found"),
        }
    })
    .await;

    let v1_url = format!("http://localhost:{}/v1.bin", cdn_srv.addr.port());
    let v2_url = format!("http://localhost:{}/v2.bin", cdn_srv.addr.port());
    let origin_calls_srv = origin_calls.clone();
    let origin_srv = TestServer::start(move |req, _| {
        if req.path != "/download.php" {
            return HttpResponse::status(404, "Not Found");
        }
        if req.method != "POST"
            || req.body != "dl=1&id=42"
            || req.header("cookie") != Some("sid=orig")
            || req.header("referer") != Some("https://portal.example/form")
        {
            return HttpResponse::status(403, "Missing original POST context");
        }
        let n = origin_calls_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if n == 0 {
            HttpResponse::redirect(v1_url.clone())
        } else {
            HttpResponse::redirect(v2_url.clone())
        }
    })
    .await;

    let data = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let eng = common::engine(data.path()).await;

    let (req, mut watcher) = common::watched(
        DownloadRequest::new(origin_srv.url("/download.php"), dest.path())
            .with_file_name("archive.bin")
            .with_header("Cookie", "sid=orig")
            .with_header("Referer", "https://portal.example/form")
            .with_post_data(
                "dl=1&id=42",
                Some("application/x-www-form-urlencoded".to_string()),
            ),
    );
    let job = eng.enqueue(req).await.unwrap();
    assert!(
        watcher.reached(128 * KIB).await,
        "must pull initial bytes from /v1.bin"
    );

    job.pause().await.unwrap();
    let _ = cdn_pause_tx.send(true);
    let paused = common::wait_for_state(&job, JobState::Paused).await;
    let job_id = paused.id;

    // Simulate closing the app and restarting later after the initial CDN token has expired.
    drop(job);
    drop(eng);
    v1_expired.store(true, std::sync::atomic::Ordering::SeqCst);

    let eng2 = common::engine(data.path()).await;
    let resumed_job = eng2.job(&job_id).await.unwrap();
    resumed_job.resume().await.unwrap();
    let done = resumed_job.join().await.unwrap();

    assert_eq!(done.size, size as u64);
    assert_eq!(std::fs::read(&done.path).unwrap(), *payload);
    assert!(
        cdn_srv.requests().iter().any(|r| r.path == "/v2.bin"),
        "expected automatic fallback to /download.php -> /v2.bin: {:?}",
        cdn_srv.requests()
    );
    assert!(
        origin_calls.load(std::sync::atomic::Ordering::SeqCst) >= 2,
        "origin /download.php must be re-POSTed on expired CDN resume"
    );
}

/// On HTTP 403 at offset 0, step 1 trims non-essential headers and step 2 strips `Referer`,
/// allowing the download to proceed automatically without failing.
#[tokio::test]
async fn http_403_retry_strips_referer_at_offset_zero() {
    let size = 128 * KIB as usize;
    let payload = Arc::new(deterministic_payload(size));
    let payload_srv = payload.clone();

    let srv = TestServer::start(move |req, _| {
        if req.path != "/asset.bin" {
            return HttpResponse::status(404, "Not Found");
        }
        if req.header("referer").is_some() || req.header("x-extra-noise").is_some() {
            return HttpResponse::status(403, "Hotlink referer blocked");
        }
        HttpResponse::ok((*payload_srv).clone())
    })
    .await;

    let data = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let eng = common::engine(data.path()).await;

    let job = eng
        .enqueue(
            DownloadRequest::new(srv.url("/asset.bin"), dest.path())
                .with_file_name("asset.bin")
                .with_header("Referer", "https://blocked.example/page")
                .with_header("X-Extra-Noise", "strip-me"),
        )
        .await
        .unwrap();

    let done = job.join().await.unwrap();
    assert_eq!(done.size, size as u64);
    assert_eq!(std::fs::read(&done.path).unwrap(), *payload);

    let reqs = srv.requests();
    assert!(
        reqs.iter()
            .any(|r| r.header("referer").is_none() && r.header("x-extra-noise").is_none()),
        "expected retry without Referer and non-essential headers: {reqs:?}"
    );
}

/// When a server rejects Chrome/Firefox User-Agents with HTTP 403, step 4 switches
/// `User-Agent` to `Mozilla/5.0 (Windows NT 6.1; Trident/7.0; rv:11.0) like Gecko` and
/// restores `Referer` (`origin_page` or original `Referer`).
#[tokio::test]
async fn http_403_retry_swaps_chrome_ua_for_ie11_and_restores_referer() {
    let size = 128 * KIB as usize;
    let payload = Arc::new(deterministic_payload(size));
    let payload_srv = payload.clone();
    let expected_ua = "Mozilla/5.0 (Windows NT 6.1; Trident/7.0; rv:11.0) like Gecko";
    let expected_ref = "https://portal.example/download-page";

    let srv = TestServer::start(move |req, _| {
        if req.path != "/gated.bin" {
            return HttpResponse::status(404, "Not Found");
        }
        if req.header("user-agent") != Some(expected_ua)
            || req.header("referer") != Some(expected_ref)
        {
            return HttpResponse::status(403, "Requires IE11 UA and Referer");
        }
        HttpResponse::ok((*payload_srv).clone())
    })
    .await;

    let data = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let eng = common::engine(data.path()).await;

    let job = eng
        .enqueue(
            DownloadRequest::new(srv.url("/gated.bin"), dest.path())
                .with_file_name("gated.bin")
                .with_origin_page(expected_ref)
                .with_header(
                    "User-Agent",
                    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/120.0.0.0 Safari/537.36",
                ),
        )
        .await
        .unwrap();

    let done = job.join().await.unwrap();
    assert_eq!(done.size, size as u64);
    assert_eq!(std::fs::read(&done.path).unwrap(), *payload);

    let reqs = srv.requests();
    assert!(
        reqs.iter().any(|r| {
            r.header("user-agent") == Some(expected_ua) && r.header("referer") == Some(expected_ref)
        }),
        "expected Step 4 retry with IE11 UA and restored Referer: {reqs:?}"
    );
}
