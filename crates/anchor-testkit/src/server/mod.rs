//! `ChaosServer` (plan 9.2B). Serves deterministic files and injects the faults
//! that milestone tests need. Grows milestone by milestone: M0 had ranges and
//! stats; M1 adds redirects, HEAD behavior, chunked bodies, lying
//! `Content-Range`, truncated bodies, and `Content-Disposition`.
//!
//! `handle` is a short router: the failure modes live in `failure_modes.rs`, the
//! per-request byte-range plan in `range.rs`, and the rate/stall/truncation
//! behaviour in `throttle.rs`.

use std::collections::HashMap;
use std::convert::Infallible;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Empty};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode, header};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

mod failure_modes;
mod range;
mod throttle;

use self::failure_modes::failure_mode_gate;
use self::range::{RangePlan, RangeReq, plan_range};
use self::throttle::{body_for, concurrency_gate};

pub const KIB: u64 = 1024;
pub const MIB: u64 = 1024 * KIB;
pub const GIB: u64 = 1024 * MIB;

/// Size of each body chunk written to the socket.
const SEND_CHUNK: u64 = 64 * KIB;

type Body = BoxBody<Bytes, Infallible>;

/// How a resource reacts to `Range` requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ranges {
    /// Serve `206` with correct `Content-Range` (and advertise `Accept-Ranges`).
    Honor,
    /// Ignore `Range` entirely and answer `200` with the whole body.
    Ignore,
}

/// How a resource answers `HEAD`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Head {
    /// Correct headers, no body.
    Ok,
    /// Reject with this status (e.g. 405).
    Status(u16),
    /// `200`, but `Content-Length` is wrong (size + 123).
    WrongLength,
}

/// A server that lies in the `Content-Range` of its `206` responses. The body is correct.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeLie {
    /// `Content-Range: bytes garbage`.
    Malformed,
    /// Correct format, but the range is shifted by one byte.
    WrongStart,
}

struct RequestRecord {
    conn_id: u64,
    method: String,
    range: Option<(u64, u64)>,
    status: u16,
    served: AtomicU64,
}

struct FileSpec {
    size: u64,
    seed: u64,
    etag: String,
    last_modified: Option<String>,
    /// When the request count passes this, replies carry the second value instead: proves that a
    /// reply's `Last-Modified` is compared with what the job recorded (G18, ADR-0070).
    last_modified_after: Option<(usize, String)>,
    /// Bytes per second this connection is allowed to send. `None` means unthrottled.
    per_conn_rate: Option<u64>,
    ranges: Ranges,
    /// Answer a ranged request that starts past 0 with the whole file (`200`): a server that
    /// serves one stream from the start and refuses to serve pieces (ADR-0053).
    ignore_child_ranges: bool,
    head: Head,
    unknown_length: bool,
    content_disposition: Option<String>,
    content_type: String,
    range_lie: Option<RangeLie>,
    lying_ranged_requests_left: AtomicUsize,
    truncate_body_after: Option<u64>,
    max_conns: Option<usize>,
    retry_after: Option<u32>,
    /// When set, only the first this-many requests are served; every later one is refused with
    /// `throttle_status`. A host that allows one download request in total (ADR-0084's worst case).
    max_requests: Option<usize>,
    requests_seen: AtomicUsize,
    /// While set, `max_conns` applies only until this long after the resource's first request
    /// and then lifts: a burst limit the server relaxes on its own (ADR-0016 OPT1).
    settle_after: Option<Duration>,
    /// Status the concurrency gate returns while the cap is exceeded. 429 by default; 503 and
    /// 403 are the other statuses the engine treats as a throttle — a real host that caps
    /// connections (pixeldrain, 2026-10-28) answers the refused one with 403 and a JSON error
    /// body naming the cap, so the gate must be able to speak that dialect too.
    throttle_status: u16,
    active_requests: Arc<AtomicUsize>,
    /// Highest `active_requests` seen: what a test asserts a connection ceiling against.
    peak_active: Arc<AtomicUsize>,
    /// When the resource's first request arrived (only tracked for `settle_after`).
    first_request_at: Mutex<Option<Instant>>,
    stall_after: Mutex<HashMap<u64, (u64, Duration)>>,
    drop_conn_after: Mutex<HashMap<u64, u64>>,
    fail_after_bytes: Option<(u64, u16)>,
    fail_first_n_requests_left: AtomicUsize,
    fail_first_n_requests_status: Option<u16>,
    required_headers: Vec<(String, String)>,
    required_cookie: Option<String>,
    /// Fixed seconds-to-first-byte a fresh request pays before its headers are answered
    /// (seedr-like elastic archives take seconds to open a stream).
    ttfb: Option<Duration>,
    /// Per-request growth on top of `ttfb`: the k-th request waits another `step`, so a
    /// connection that the server re-queues costs more every time (the observed freeze
    /// staircase rises ≈1 s per event).
    ttfb_step: Option<Duration>,
    corrupt_ranges: Arc<Vec<(u64, u64, u64, usize)>>,
    total_served: Arc<AtomicU64>,
    log: Mutex<Vec<Arc<RequestRecord>>>,
}

impl FileSpec {
    /// Record the start of the burst clock. Only the first request counts, so the window is
    /// measured from when the test's client first asked for the resource.
    fn note_first_request(&self) {
        if self.settle_after.is_none() {
            return;
        }
        let mut slot = self
            .first_request_at
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some(Instant::now());
        }
    }

    /// The connection cap in force right now: `None` when no cap was configured, or once a burst
    /// limit has settled. Until the first request arrives the cap applies, so a client that
    /// connects late still sees it.
    fn effective_max_conns(&self) -> Option<usize> {
        let limit = self.max_conns?;
        if let Some(settle) = self.settle_after {
            let started = *self
                .first_request_at
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if started.is_some_and(|t0| t0.elapsed() >= settle) {
                return None;
            }
        }
        Some(limit)
    }
}

#[derive(Default)]
struct ServerState {
    files: Mutex<HashMap<String, Arc<FileSpec>>>,
    redirects: Mutex<HashMap<String, (u16, String)>>,
    next_conn: AtomicU64,
    /// Bodies being streamed right now across every resource, and the highest count seen. An
    /// engine connection ceiling is about the whole process, so it has to be measured across
    /// resources, not per file: two downloads sharing a cap show up here and nowhere else.
    active_bodies: AtomicUsize,
    peak_active_bodies: AtomicUsize,
}

/// Holds one body in the server's in-flight count until that body is dropped.
struct InFlightGuard(Arc<ServerState>);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.active_bodies.fetch_sub(1, Ordering::Relaxed);
    }
}

/// What one request looked like, as seen by the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestSnapshot {
    /// Distinct per TCP connection (0, 1, 2, ...), in accept order.
    pub conn_id: u64,
    /// `GET` or `HEAD`.
    pub method: String,
    /// Resolved inclusive byte range for a `206`; `None` for whole-file or non-range replies.
    pub range: Option<(u64, u64)>,
    pub status: u16,
    /// Body bytes handed to the socket for this request so far.
    pub bytes_served: u64,
}

/// Bytes-served accounting for one resource. Tests assert on this to prove
/// efficiency ("completed segments were not re-downloaded"), not just correctness.
#[derive(Clone)]
pub struct Stats {
    spec: Arc<FileSpec>,
}

impl Stats {
    pub fn requests(&self) -> Vec<RequestSnapshot> {
        let log = self.spec.log.lock().unwrap_or_else(|e| e.into_inner());
        log.iter()
            .map(|r| RequestSnapshot {
                conn_id: r.conn_id,
                method: r.method.clone(),
                range: r.range,
                status: r.status,
                bytes_served: r.served.load(Ordering::Relaxed),
            })
            .collect()
    }

    pub fn total_bytes_served(&self) -> u64 {
        self.requests().iter().map(|r| r.bytes_served).sum()
    }

    pub fn distinct_connections(&self) -> usize {
        let mut ids: Vec<u64> = self
            .requests()
            .iter()
            .filter(|r| r.bytes_served > 0 || r.status == 200 || r.status == 206)
            .map(|r| r.conn_id)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids.len()
    }

    /// Highest number of requests the server had in flight at once. This is the number a
    /// connection-ceiling assertion is about: refused requests never count, because they are
    /// answered and dropped before a body is attached.
    pub fn peak_concurrency(&self) -> usize {
        self.spec.peak_active.load(Ordering::Relaxed)
    }
}

/// A configured, registered resource.
pub struct Resource {
    url: String,
    spec: Arc<FileSpec>,
}

impl Resource {
    pub fn url(&self) -> &str {
        &self.url
    }
    pub fn size(&self) -> u64 {
        self.spec.size
    }
    pub fn seed(&self) -> u64 {
        self.spec.seed
    }
    pub fn stats(&self) -> Stats {
        Stats {
            spec: self.spec.clone(),
        }
    }
}

pub struct FileBuilder<'a> {
    server: &'a ChaosServer,
    name: String,
    size: u64,
    seed: u64,
    etag: Option<String>,
    last_modified: Option<String>,
    last_modified_after: Option<(usize, String)>,
    per_conn_rate: Option<u64>,
    ranges: Ranges,
    head: Head,
    unknown_length: bool,
    content_disposition: Option<String>,
    content_type: String,
    range_lie: Option<RangeLie>,
    lying_ranged_requests_count: usize,
    truncate_body_after: Option<u64>,
    max_conns: Option<usize>,
    retry_after: Option<u32>,
    max_requests: Option<usize>,
    settle_after: Option<Duration>,
    throttle_status: u16,
    stall_after: HashMap<u64, (u64, Duration)>,
    drop_conn_after: HashMap<u64, u64>,
    fail_after_bytes: Option<(u64, u16)>,
    fail_first_n_requests_count: usize,
    fail_first_n_requests_status: Option<u16>,
    required_headers: Vec<(String, String)>,
    required_cookie: Option<String>,
    ttfb: Option<Duration>,
    ttfb_step: Option<Duration>,
    corrupt_ranges: Vec<(u64, u64, u64, usize)>,
    ignore_child_ranges: bool,
}

impl FileBuilder<'_> {
    pub fn size(mut self, size: u64) -> Self {
        self.size = size;
        self
    }
    pub fn seed(mut self, seed: u64) -> Self {
        self.seed = seed;
        self
    }
    /// Override the `ETag` validator. By default it is derived from `seed` and `size`, so
    /// replacing a resource with different content automatically changes its validator.
    pub fn etag(mut self, value: &str) -> Self {
        self.etag = Some(value.to_string());
        self
    }
    /// Send a `Last-Modified` validator (raw HTTP-date string). Off by default.
    pub fn last_modified(mut self, value: &str) -> Self {
        self.last_modified = Some(value.to_string());
        self
    }

    /// Replies after the first `after` requests carry `value` as their `Last-Modified`, so a test
    /// can prove a reply's validator is compared with what the job recorded (G18, ADR-0070).
    pub fn last_modified_after(mut self, after: usize, value: &str) -> Self {
        self.last_modified_after = Some((after, value.to_string()));
        self
    }
    /// Throttle this resource to `bytes_per_second` per connection (plan 9.2B). Without it
    /// a localhost transfer finishes faster than a test can pause it, which makes
    /// "pause mid-transfer" scenarios racy. Off by default.
    pub fn per_conn_rate(mut self, bytes_per_second: u64) -> Self {
        self.per_conn_rate = Some(bytes_per_second);
        self
    }
    pub fn ranges(mut self, ranges: Ranges) -> Self {
        self.ranges = ranges;
        self
    }
    pub fn head(mut self, head: Head) -> Self {
        self.head = head;
        self
    }
    /// Chunked transfer: no `Content-Length`, no range support.
    pub fn unknown_length(mut self) -> Self {
        self.unknown_length = true;
        self
    }
    /// Raw `Content-Disposition` header value (ASCII only; percent-encode the rest).
    pub fn content_disposition(mut self, value: &str) -> Self {
        self.content_disposition = Some(value.to_string());
        self
    }
    /// Content-Type header value (default  pplication/octet-stream).
    pub fn content_type(mut self, value: &str) -> Self {
        self.content_type = value.to_string();
        self
    }
    pub fn range_lie(mut self, lie: RangeLie) -> Self {
        self.range_lie = Some(lie);
        self.lying_ranged_requests_count = usize::MAX;
        self
    }
    /// Lie about Content-Range on the first N ranged requests, then tell the truth.
    pub fn range_lie_for_requests(mut self, count: usize, lie: RangeLie) -> Self {
        self.range_lie = Some(lie);
        self.lying_ranged_requests_count = count;
        self
    }
    /// Serve one stream from the start and refuse pieces: a ranged request that does not start
    /// at 0 is answered with the whole file (`200`) to simulate servers that refuse child ranges
    /// (ADR-0053). The engine must keep the connection that is already streaming.
    pub fn ignore_child_ranges(mut self) -> Self {
        self.ignore_child_ranges = true;
        self
    }
    /// Cap active connections/requests for this resource. Extra requests receive the configured
    /// throttle status (`throttle_status`), 429 by default.
    pub fn max_conns(mut self, limit: usize) -> Self {
        self.max_conns = Some(limit);
        self
    }
    /// A burst limit: at most `limit` connections at once, until `settle_after` has passed since
    /// the resource's first request, then no limit at all (ADR-0016 OPT1). The engine must notice
    /// the server has relaxed and climb back on its own.
    pub fn burst(mut self, limit: usize, settle_after: Duration) -> Self {
        self.max_conns = Some(limit);
        self.settle_after = Some(settle_after);
        self
    }
    /// Status the concurrency gate returns while the cap is exceeded: 429 (default), 503 or
    /// 403 - the statuses the engine may treat as a throttle. A 403 with a body naming a
    /// connection cap is a site refusing extra connections, not a dead link (surviving
    /// connections stay running and retrying is per connection), so the engine's rule must be
    /// testable at that status too.
    pub fn throttle_status(mut self, status: u16) -> Self {
        debug_assert!(
            matches!(status, 429 | 503 | 403),
            "the engine only treats 429, 503 and 403-refusals as a throttle"
        );
        self.throttle_status = status;
        self
    }
    /// Set the `Retry-After` seconds sent with 429 responses.
    pub fn retry_after(mut self, seconds: u32) -> Self {
        self.retry_after = Some(seconds);
        self
    }
    /// Sleep for `duration` on `conn_id` once `bytes` have been served.
    pub fn stall_conn_after(mut self, conn_id: u64, bytes: u64, duration: Duration) -> Self {
        self.stall_after.insert(conn_id, (bytes, duration));
        self
    }
    /// Drop/truncate the body on `conn_id` once `bytes` have been served.
    pub fn drop_conn_after(mut self, conn_id: u64, bytes: u64) -> Self {
        self.drop_conn_after.insert(conn_id, bytes);
        self
    }
    /// Declare the full `Content-Length` but close the connection after sending this many body bytes.
    pub fn truncate_body_after(mut self, bytes: u64) -> Self {
        self.truncate_body_after = Some(bytes);
        self
    }
    /// Once this resource has served `bytes` total body bytes across all connections, any
    /// subsequent request receives `status` (e.g. 401 or 403). If a stream is in flight
    /// when the threshold is hit, it drops early and retries receive `status`.
    pub fn fail_after_bytes(mut self, bytes: u64, status: u16) -> Self {
        self.fail_after_bytes = Some((bytes, status));
        self
    }
    /// Reject the first `count` requests (HEAD or GET) with HTTP status `status` (e.g. 503, 500, 408),
    /// then serve subsequent requests normally.
    pub fn fail_first_n_requests(mut self, count: usize, status: u16) -> Self {
        self.fail_first_n_requests_count = count;
        self.fail_first_n_requests_status = Some(status);
        self
    }
    /// Serve only the first `count` requests; every later one is refused with `throttle_status`.
    /// The mirror image of [`Self::fail_first_n_requests`], for a host that allows one download
    /// request in total (ADR-0084's worst case).
    pub fn allow_requests(mut self, count: usize) -> Self {
        self.max_requests = Some(count);
        self
    }
    /// Require this request header (case-insensitive name, exact value) or return 401.
    pub fn require_header(mut self, name: &str, value: &str) -> Self {
        self.required_headers
            .push((name.to_ascii_lowercase(), value.to_string()));
        self
    }
    /// Require this cookie substring in the `Cookie` header or return 401.
    pub fn require_cookie(mut self, value: &str) -> Self {
        self.required_cookie = Some(value.to_string());
        self
    }
    /// Delay every request of this resource by `delay` before its headers go out
    /// (TTFB injection: new connections take seconds to first byte).
    pub fn ttfb(mut self, delay: Duration) -> Self {
        self.ttfb = Some(delay);
        self
    }
    /// Grow the TTFB by `step` for every successive request (k-th request waits
    /// `ttfb + k * step`), so re-opened ranges cost progressively more.
    pub fn ttfb_growth(mut self, base: Duration, step: Duration) -> Self {
        self.ttfb = Some(base);
        self.ttfb_step = Some(step);
        self
    }
    /// Corrupt bytes in `[start, end_excl)` using `corrupt_seed` instead of the file seed.
    pub fn corrupt_range(mut self, start: u64, end_excl: u64, corrupt_seed: u64) -> Self {
        self.corrupt_ranges.push((start, end_excl, corrupt_seed, 0));
        self
    }

    /// Corrupt bytes in `[start, end_excl)` for every request after the first `after_requests`
    /// ones. Models a server that starts serving a different revision to later connections while
    /// the first response still carries the old bytes.
    pub fn corrupt_range_after_requests(
        mut self,
        start: u64,
        end_excl: u64,
        corrupt_seed: u64,
        after_requests: usize,
    ) -> Self {
        self.corrupt_ranges
            .push((start, end_excl, corrupt_seed, after_requests));
        self
    }
    pub fn build(self) -> Resource {
        let lying_count = if self.range_lie.is_some() {
            self.lying_ranged_requests_count
        } else {
            0
        };
        let spec = Arc::new(FileSpec {
            size: self.size,
            seed: self.seed,
            etag: self
                .etag
                .unwrap_or_else(|| format!("\"{:x}-{:x}\"", self.seed, self.size)),
            last_modified: self.last_modified,
            last_modified_after: self.last_modified_after,
            per_conn_rate: self
                .per_conn_rate
                .or_else(|| self.max_conns.map(|_| 1024 * KIB)),
            ranges: self.ranges,
            ignore_child_ranges: self.ignore_child_ranges,
            head: self.head,
            unknown_length: self.unknown_length,
            content_disposition: self.content_disposition,
            content_type: self.content_type,
            range_lie: self.range_lie,
            lying_ranged_requests_left: AtomicUsize::new(lying_count),
            truncate_body_after: self.truncate_body_after,
            max_conns: self.max_conns,
            retry_after: self.retry_after,
            max_requests: self.max_requests,
            requests_seen: AtomicUsize::new(0),
            settle_after: self.settle_after,
            throttle_status: self.throttle_status,
            active_requests: Arc::new(AtomicUsize::new(0)),
            peak_active: Arc::new(AtomicUsize::new(0)),
            first_request_at: Mutex::new(None),
            stall_after: Mutex::new(self.stall_after),
            drop_conn_after: Mutex::new(self.drop_conn_after),
            fail_after_bytes: self.fail_after_bytes,
            fail_first_n_requests_left: AtomicUsize::new(self.fail_first_n_requests_count),
            fail_first_n_requests_status: self.fail_first_n_requests_status,
            required_headers: self.required_headers,
            required_cookie: self.required_cookie,
            ttfb: self.ttfb,
            ttfb_step: self.ttfb_step,
            corrupt_ranges: Arc::new(self.corrupt_ranges),
            total_served: Arc::new(AtomicU64::new(0)),
            log: Mutex::new(Vec::new()),
        });
        self.server
            .state
            .files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(self.name.clone(), spec.clone());
        Resource {
            url: format!("http://{}/{}", self.server.addr, self.name),
            spec,
        }
    }
}

/// HTTP/1.1 test server bound to an ephemeral localhost port. Stops when dropped.
pub struct ChaosServer {
    addr: SocketAddr,
    state: Arc<ServerState>,
    accept_task: JoinHandle<()>,
}

impl ChaosServer {
    pub async fn start() -> io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let state = Arc::new(ServerState::default());
        let accept_state = state.clone();
        let accept_task = tokio::spawn(async move {
            loop {
                let stream = match listener.accept().await {
                    Ok((stream, _)) => stream,
                    Err(_) => {
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                        continue;
                    }
                };
                let conn_id = accept_state.next_conn.fetch_add(1, Ordering::Relaxed);
                let state = accept_state.clone();
                tokio::spawn(async move {
                    let svc = service_fn(move |req| {
                        let state = state.clone();
                        async move { Ok::<_, Infallible>(handle(req, state, conn_id).await) }
                    });
                    let _ = http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), svc)
                        .await;
                });
            }
        });
        Ok(Self {
            addr,
            state,
            accept_task,
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The highest number of bodies this server had in flight at once, across every resource.
    /// This is the number a global connection-cap assertion is about: two downloads sharing one
    /// allowance only show up when they are counted together, and refused requests never count
    /// because they are answered and dropped before a body is attached.
    pub fn peak_concurrency(&self) -> usize {
        self.state.peak_active_bodies.load(Ordering::Relaxed)
    }

    /// Start configuring a resource served at `/<name>` (`name` may contain `/` and percent-escapes).
    pub fn file(&self, name: &str) -> FileBuilder<'_> {
        FileBuilder {
            server: self,
            name: name.trim_start_matches('/').to_string(),
            size: MIB,
            seed: 0,
            etag: None,
            last_modified: None,
            last_modified_after: None,
            per_conn_rate: None,
            ranges: Ranges::Honor,
            ignore_child_ranges: false,
            head: Head::Ok,
            unknown_length: false,
            content_disposition: None,
            content_type: "application/octet-stream".to_string(),
            range_lie: None,
            lying_ranged_requests_count: usize::MAX,
            truncate_body_after: None,
            max_conns: None,
            retry_after: None,
            max_requests: None,
            settle_after: None,
            throttle_status: 429,
            stall_after: HashMap::new(),
            drop_conn_after: HashMap::new(),
            fail_after_bytes: None,
            fail_first_n_requests_count: 0,
            fail_first_n_requests_status: None,
            ttfb: None,
            ttfb_step: None,
            required_headers: Vec::new(),
            required_cookie: None,
            corrupt_ranges: Vec::new(),
        }
    }

    /// Serve an HTTP redirect at `/<name>` with the given status (301/302/303/307/308).
    /// `location` may be absolute or relative (`/other`). Returns the redirect's URL.
    pub fn redirect(&self, name: &str, status: u16, location: &str) -> String {
        let name = name.trim_start_matches('/').to_string();
        self.state
            .redirects
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name.clone(), (status, location.to_string()));
        format!("http://{}/{}", self.addr, name)
    }
}

impl Drop for ChaosServer {
    fn drop(&mut self) {
        self.accept_task.abort();
    }
}

fn empty_response(status: StatusCode) -> Response<Body> {
    let mut resp = Response::new(Empty::<Bytes>::new().boxed());
    *resp.status_mut() = status;
    resp
}

async fn handle(req: Request<Incoming>, state: Arc<ServerState>, conn_id: u64) -> Response<Body> {
    let name = req.uri().path().trim_start_matches('/').to_string();

    // Redirects are registered by path and have no file spec, so they are answered before the
    // lookup: a redirect hop is not a download and pays no TTFB.
    if let Some(resp) = redirect_for(&state, &name) {
        return resp;
    }

    let Some(spec) = lookup_spec(&state, &name) else {
        return empty_response(StatusCode::NOT_FOUND);
    };

    // TTFB injection: this request costs its delay before the headers are even built,
    // which is how an elastic archive (seedr-like) makes replacements take seconds.
    if let (Some(base), step) = (spec.ttfb, spec.ttfb_step) {
        let wait = match step {
            None => base,
            Some(step) => base + step * request_count_for(&name, &state) as u32,
        };
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }

    if let Some(resp) = failure_mode_gate(&req, &spec, conn_id) {
        return resp;
    }

    let is_head = req.method() == Method::HEAD;
    if !is_head && req.method() != Method::GET {
        return empty_response(StatusCode::METHOD_NOT_ALLOWED);
    }

    // HEAD handling (B7): optionally rejected or lying about the length.
    if is_head {
        return head_response(&spec, conn_id);
    }

    if let Some(resp) = concurrency_gate(&spec, conn_id) {
        return resp;
    }

    let plan = plan_range(&req, &spec);

    let record = log_request(&spec, conn_id, &plan);

    let body = body_for(
        &spec,
        conn_id,
        &plan,
        record,
        spec.log.lock().unwrap_or_else(|e| e.into_inner()).len(),
    );
    let body = track_body(&state, body);

    build_response(&spec, plan, body)
}

/// How many requests this resource has logged so far — the k in a growing TTFB.
fn request_count_for(name: &str, state: &Arc<ServerState>) -> usize {
    let files = state.files.lock().unwrap_or_else(|e| e.into_inner());
    match files.get(name) {
        Some(spec) => spec.log.lock().unwrap_or_else(|e| e.into_inner()).len(),
        None => 0,
    }
}

/// Wraps a response body so it counts toward the server's in-flight total for as long as it
/// streams. The guard rides inside the frame mapper, so it is released when the body is dropped —
/// including when the client hangs up early, which is exactly when the count must fall again.
fn track_body(state: &Arc<ServerState>, body: Body) -> Body {
    let active = state.active_bodies.fetch_add(1, Ordering::Relaxed) + 1;
    state
        .peak_active_bodies
        .fetch_max(active, Ordering::Relaxed);
    let guard = InFlightGuard(state.clone());
    body.map_frame(move |frame| {
        let _ = &guard;
        frame
    })
    .boxed()
}

fn redirect_for(state: &ServerState, name: &str) -> Option<Response<Body>> {
    let redirect = state
        .redirects
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(name)
        .cloned();
    if let Some((status, location)) = redirect {
        let code = StatusCode::from_u16(status).unwrap_or(StatusCode::FOUND);
        return Some(
            Response::builder()
                .status(code)
                .header(header::LOCATION, location)
                .header(header::CONTENT_LENGTH, "0")
                .body(Empty::<Bytes>::new().boxed())
                .unwrap_or_else(|_| empty_response(StatusCode::INTERNAL_SERVER_ERROR)),
        );
    }
    None
}

fn lookup_spec(state: &ServerState, name: &str) -> Option<Arc<FileSpec>> {
    state
        .files
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(name)
        .cloned()
}

fn head_response(spec: &FileSpec, conn_id: u64) -> Response<Body> {
    let (status, len) = match spec.head {
        Head::Ok => (200, spec.size),
        Head::WrongLength => (200, spec.size + 123),
        Head::Status(code) => (code, 0),
    };
    let record = Arc::new(RequestRecord {
        conn_id,
        method: "HEAD".into(),
        range: None,
        status,
        served: AtomicU64::new(0),
    });
    spec.log
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(record);
    let code = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
    if status != 200 {
        return empty_response(code);
    }
    Response::builder()
        .status(code)
        .header(header::CONTENT_TYPE, spec.content_type.as_str())
        .header(header::ETAG, spec.etag.as_str())
        .header(header::CONTENT_LENGTH, len.to_string())
        .body(Empty::<Bytes>::new().boxed())
        .unwrap_or_else(|_| empty_response(StatusCode::INTERNAL_SERVER_ERROR))
}

fn log_request(spec: &FileSpec, conn_id: u64, plan: &RangePlan) -> Arc<RequestRecord> {
    let record = Arc::new(RequestRecord {
        conn_id,
        method: "GET".into(),
        range: matches!(plan.req_range, RangeReq::Partial(..))
            .then(|| (plan.start, plan.end_excl - 1)),
        status: plan.status.as_u16(),
        served: AtomicU64::new(0),
    });
    spec.log
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(record.clone());
    record
}

fn build_response(spec: &FileSpec, plan: RangePlan, body: Body) -> Response<Body> {
    let mut builder = Response::builder()
        .status(plan.status)
        .header(header::CONTENT_TYPE, spec.content_type.as_str())
        .header(header::ETAG, spec.etag.as_str());
    let last_modified = match &spec.last_modified_after {
        Some((after, later))
            if spec.log.lock().unwrap_or_else(|e| e.into_inner()).len() > *after =>
        {
            Some(later.as_str())
        }
        _ => spec.last_modified.as_deref(),
    };
    if let Some(lm) = last_modified {
        builder = builder.header(header::LAST_MODIFIED, lm);
    }
    if !spec.unknown_length {
        builder = builder.header(
            header::CONTENT_LENGTH,
            (plan.end_excl - plan.start).to_string(),
        );
    }
    if plan.ranges_mode == Ranges::Honor {
        builder = builder.header(header::ACCEPT_RANGES, "bytes");
    }
    if let Some(cr) = plan.content_range {
        builder = builder.header(header::CONTENT_RANGE, cr);
    }
    if let Some(cd) = &spec.content_disposition {
        builder = builder.header(header::CONTENT_DISPOSITION, cd.as_str());
    }
    builder
        .body(body)
        .unwrap_or_else(|_| empty_response(StatusCode::INTERNAL_SERVER_ERROR))
}
