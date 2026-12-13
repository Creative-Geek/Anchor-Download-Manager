//! Rate limits, stalls, truncation and connection accounting: how much of a body
//! actually reaches the socket, and how fast.

use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures_util::stream;
use http_body_util::{BodyExt, Empty, StreamBody};
use hyper::body::Frame;
use hyper::{Response, StatusCode, header};

use crate::content;

use super::range::{RangePlan, RangeReq};
use super::{Body, FileSpec, RequestRecord, SEND_CHUNK, empty_response};

struct ActiveGuard {
    active: Option<Arc<AtomicUsize>>,
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        if let Some(a) = &self.active {
            a.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// Stream `[start, end_excl)` of the content, counting bytes as they are handed to the socket.
///
/// When `per_conn_rate` is set, each chunk waits just long enough to keep this connection
/// under that many bytes per second, so a test can reliably pause or kill mid-transfer.
#[allow(clippy::too_many_arguments)]
fn body_stream(
    seed: u64,
    start: u64,
    end_excl: u64,
    record: Arc<RequestRecord>,
    total_served: Arc<AtomicU64>,
    corrupt_ranges: Arc<Vec<(u64, u64, u64, usize)>>,
    request_index: usize,
    per_conn_rate: Option<u64>,
    stall: Option<(u64, Duration)>,
    drop_after: Option<u64>,
    guard: Option<ActiveGuard>,
) -> Body {
    let chunks = stream::unfold(
        (start, Instant::now(), guard, false),
        move |(pos, opened, guard, mut stalled)| {
            let record = record.clone();
            let total_served = total_served.clone();
            let corrupt_ranges = corrupt_ranges.clone();
            async move {
                if pos >= end_excl {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    return None;
                }
                let sent = pos - start;
                if let Some(cut) = drop_after {
                    if sent >= cut {
                        return None;
                    }
                }
                if let Some((after_bytes, duration)) = stall {
                    if !stalled && sent >= after_bytes {
                        tokio::time::sleep(duration).await;
                        stalled = true;
                    }
                }
                let n = (end_excl - pos).min(SEND_CHUNK) as usize;
                if let Some(rate) = per_conn_rate.filter(|r| *r > 0) {
                    let owed = Duration::from_secs_f64(sent as f64 / rate as f64);
                    let elapsed = opened.elapsed();
                    if owed > elapsed {
                        tokio::time::sleep(owed - elapsed).await;
                    }
                }
                let mut buf = vec![0u8; n];
                content::fill(seed, pos, &mut buf);
                for &(c_start, c_end, c_seed, after) in corrupt_ranges.iter() {
                    if request_index <= after {
                        continue;
                    }
                    let overlap_start = pos.max(c_start);
                    let overlap_end = (pos + n as u64).min(c_end);
                    if overlap_start < overlap_end {
                        let buf_offset = (overlap_start - pos) as usize;
                        let buf_len = (overlap_end - overlap_start) as usize;
                        content::fill(
                            c_seed,
                            overlap_start,
                            &mut buf[buf_offset..buf_offset + buf_len],
                        );
                    }
                }
                record.served.fetch_add(n as u64, Ordering::Relaxed);
                total_served.fetch_add(n as u64, Ordering::Relaxed);
                Some((
                    Ok::<_, Infallible>(Frame::data(Bytes::from(buf))),
                    (pos + n as u64, opened, guard, stalled),
                ))
            }
        },
    );
    StreamBody::new(chunks).boxed()
}

pub(super) fn concurrency_gate(spec: &FileSpec, conn_id: u64) -> Option<Response<Body>> {
    spec.note_first_request();
    // A host that allows one download request in total refuses every later one, whether or not
    // the first is still in flight (ADR-0084's worst case).
    let seen = spec.requests_seen.fetch_add(1, Ordering::Relaxed) + 1;
    if spec.max_requests.is_some_and(|max| seen > max) {
        return Some(refusal(spec, conn_id));
    }
    let active = spec.active_requests.fetch_add(1, Ordering::Relaxed) + 1;
    if let Some(limit) = spec.effective_max_conns() {
        if active > limit {
            spec.active_requests.fetch_sub(1, Ordering::Relaxed);
            return Some(refusal(spec, conn_id));
        }
    }
    // Only an accepted request updates the watermark, so it is exactly the concurrency the
    // server allowed.
    spec.peak_active.fetch_max(active, Ordering::Relaxed);
    None
}

/// The reply a refused request gets: `throttle_status` (429 by default), logged as a request so a
/// test can count refusals, with `Retry-After` when the resource asked for one.
fn refusal(spec: &FileSpec, conn_id: u64) -> Response<Body> {
    let status =
        StatusCode::from_u16(spec.throttle_status).unwrap_or(StatusCode::TOO_MANY_REQUESTS);
    let record = Arc::new(RequestRecord {
        conn_id,
        method: "GET".into(),
        range: None,
        status: status.as_u16(),
        served: AtomicU64::new(0),
    });
    spec.log
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(record);
    let mut builder = Response::builder().status(status);
    if let Some(ra) = spec.retry_after {
        builder = builder.header(header::RETRY_AFTER, ra.to_string());
    }
    builder
        .body(Empty::<Bytes>::new().boxed())
        .unwrap_or_else(|_| empty_response(status))
}

pub(super) fn body_for(
    spec: &FileSpec,
    conn_id: u64,
    plan: &RangePlan,
    record: Arc<RequestRecord>,
    request_index: usize,
) -> Body {
    // Truncation: the headers promise `end_excl - start` bytes but the stream stops early.
    let fail_cut = spec.fail_after_bytes.map(|(cutoff, _)| {
        let served = spec.total_served.load(Ordering::Relaxed);
        cutoff.saturating_sub(served)
    });
    let cut = match (spec.truncate_body_after, fail_cut) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    let stream_end = match cut {
        Some(bytes) => plan.end_excl.min(plan.start + bytes),
        None => plan.end_excl,
    };
    let stall = spec
        .stall_after
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&conn_id)
        .cloned();
    let drop_after = spec
        .drop_conn_after
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&conn_id)
        .cloned();
    // The gate counted this request; the guard releases it when the body is dropped, whether the
    // body is a stream, a single byte or empty. That keeps `active_requests` (and the watermark
    // tests assert on) honest even when no connection limit is configured.
    let guard = Some(ActiveGuard {
        active: Some(spec.active_requests.clone()),
    });
    let is_probe = matches!(plan.req_range, RangeReq::Partial(s, e) if s == 0 && e == 0);
    let total_served = if is_probe {
        Arc::new(AtomicU64::new(0))
    } else {
        spec.total_served.clone()
    };
    if plan.start == plan.end_excl {
        Empty::<Bytes>::new().boxed()
    } else {
        body_stream(
            spec.seed,
            plan.start,
            stream_end,
            record,
            total_served,
            spec.corrupt_ranges.clone(),
            request_index,
            spec.per_conn_rate,
            stall,
            drop_after,
            guard,
        )
    }
}
