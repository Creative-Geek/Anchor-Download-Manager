//! `Range` header parsing and the byte-range plan for one request.

use std::sync::atomic::Ordering;

use hyper::body::Incoming;
use hyper::{Request, StatusCode, header};

use super::{FileSpec, RangeLie, Ranges};

/// What one request should serve: the range it asked for, the status and headers
/// that answer it, and whether this reply is one of the lying ones. Resolved once
/// and handed to `log_request`, `body_for` and `build_response`.
pub(super) struct RangePlan {
    pub(super) ranges_mode: Ranges,
    pub(super) req_range: RangeReq,
    pub(super) status: StatusCode,
    pub(super) start: u64,
    pub(super) end_excl: u64,
    pub(super) content_range: Option<String>,
}

pub(super) enum RangeReq {
    Whole,
    Partial(u64, u64),
    Unsatisfiable,
}

/// Parse a single-range `Range` header against `size`. Malformed or multi-range
/// headers are ignored (RFC 9110 allows serving the whole body).
fn parse_range(header: Option<&str>, size: u64) -> RangeReq {
    let Some(spec) = header.and_then(|h| h.trim().strip_prefix("bytes=")) else {
        return RangeReq::Whole;
    };
    if spec.contains(',') {
        return RangeReq::Whole;
    }
    let Some((a, b)) = spec.split_once('-') else {
        return RangeReq::Whole;
    };
    let (a, b) = (a.trim(), b.trim());
    if a.is_empty() {
        // suffix range: last N bytes
        let Ok(n) = b.parse::<u64>() else {
            return RangeReq::Whole;
        };
        if n == 0 || size == 0 {
            return RangeReq::Unsatisfiable;
        }
        return RangeReq::Partial(size.saturating_sub(n), size - 1);
    }
    let Ok(start) = a.parse::<u64>() else {
        return RangeReq::Whole;
    };
    let end = if b.is_empty() {
        u64::MAX
    } else {
        match b.parse::<u64>() {
            Ok(e) => e,
            Err(_) => return RangeReq::Whole,
        }
    };
    if end < start {
        return RangeReq::Whole;
    }
    if start >= size {
        return RangeReq::Unsatisfiable;
    }
    RangeReq::Partial(start, end.min(size - 1))
}

pub(super) fn plan_range(req: &Request<Incoming>, spec: &FileSpec) -> RangePlan {
    let ranges_mode = if spec.unknown_length {
        Ranges::Ignore
    } else {
        spec.ranges
    };
    let range_header = req
        .headers()
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .filter(|_| ranges_mode == Ranges::Honor);
    let req_range = parse_range(range_header, spec.size);

    let (mut status, mut start, mut end_excl, mut content_range) = match &req_range {
        RangeReq::Whole => (StatusCode::OK, 0, spec.size, None),
        RangeReq::Partial(a, b) => (
            StatusCode::PARTIAL_CONTENT,
            *a,
            *b + 1,
            Some(format!("bytes {a}-{b}/{}", spec.size)),
        ),
        RangeReq::Unsatisfiable => (
            StatusCode::RANGE_NOT_SATISFIABLE,
            0,
            0,
            Some(format!("bytes */{}", spec.size)),
        ),
    };
    // A server that serves one stream and refuses pieces answers a range starting past 0 with
    // the whole file. The requested range stays in the log; the answer is `200` from 0.
    if spec.ignore_child_ranges
        && let RangeReq::Partial(a, _) = &req_range
        && *a > 0
    {
        status = StatusCode::OK;
        start = 0;
        end_excl = spec.size;
        content_range = None;
    }
    let should_lie = if let Some(lie) = spec.range_lie {
        let count = spec.lying_ranged_requests_left.load(Ordering::Relaxed);
        if count > 0 {
            spec.lying_ranged_requests_left
                .fetch_sub(1, Ordering::Relaxed);
            Some(lie)
        } else {
            None
        }
    } else {
        None
    };
    if let (Some(lie), RangeReq::Partial(a, b)) = (should_lie, &req_range) {
        content_range = Some(match lie {
            RangeLie::Malformed => "bytes garbage".to_string(),
            RangeLie::WrongStart => format!("bytes {}-{}/{}", a + 1, b + 1, spec.size),
        });
    }

    RangePlan {
        ranges_mode,
        req_range,
        status,
        start,
        end_excl,
        content_range,
    }
}
