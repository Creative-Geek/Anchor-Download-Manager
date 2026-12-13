//! The gates a request passes before any body is served: counted failures,
//! required credentials and byte-counted failure modes.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use hyper::body::Incoming;
use hyper::{Request, Response, StatusCode, header};

use super::{Body, FileSpec, RequestRecord, empty_response};

/// Apply the failure modes in the order the server has always applied them: a
/// request that trips one of these never reaches the range or body code.
pub(super) fn failure_mode_gate(
    req: &Request<Incoming>,
    spec: &FileSpec,
    conn_id: u64,
) -> Option<Response<Body>> {
    if let Some(resp) = fail_first_n(req, spec, conn_id) {
        return Some(resp);
    }
    if let Some(resp) = require_headers(req, spec, conn_id) {
        return Some(resp);
    }
    if let Some(resp) = require_cookie(req, spec, conn_id) {
        return Some(resp);
    }
    if let Some(resp) = fail_after_bytes(req, spec, conn_id) {
        return Some(resp);
    }
    None
}

fn fail_first_n(req: &Request<Incoming>, spec: &FileSpec, conn_id: u64) -> Option<Response<Body>> {
    if let Some(fail_status) = spec.fail_first_n_requests_status {
        loop {
            let left = spec.fail_first_n_requests_left.load(Ordering::Relaxed);
            if left == 0 {
                break;
            }
            if spec
                .fail_first_n_requests_left
                .compare_exchange_weak(left, left - 1, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                let record = Arc::new(RequestRecord {
                    conn_id,
                    method: req.method().to_string(),
                    range: None,
                    status: fail_status,
                    served: AtomicU64::new(0),
                });
                spec.log
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(record);
                let code =
                    StatusCode::from_u16(fail_status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
                return Some(empty_response(code));
            }
        }
    }
    None
}

fn require_headers(
    req: &Request<Incoming>,
    spec: &FileSpec,
    conn_id: u64,
) -> Option<Response<Body>> {
    for (name, val) in &spec.required_headers {
        let matched = req
            .headers()
            .get(name.as_str())
            .and_then(|h| h.to_str().ok())
            .map(|h| h == val)
            .unwrap_or(false);
        if !matched {
            let record = Arc::new(RequestRecord {
                conn_id,
                method: req.method().to_string(),
                range: None,
                status: StatusCode::UNAUTHORIZED.as_u16(),
                served: AtomicU64::new(0),
            });
            spec.log
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(record);
            return Some(empty_response(StatusCode::UNAUTHORIZED));
        }
    }
    None
}

fn require_cookie(
    req: &Request<Incoming>,
    spec: &FileSpec,
    conn_id: u64,
) -> Option<Response<Body>> {
    if let Some(cookie) = &spec.required_cookie {
        let matched = req
            .headers()
            .get(header::COOKIE)
            .and_then(|h| h.to_str().ok())
            .map(|h| h.contains(cookie.as_str()))
            .unwrap_or(false);
        if !matched {
            let record = Arc::new(RequestRecord {
                conn_id,
                method: req.method().to_string(),
                range: None,
                status: StatusCode::UNAUTHORIZED.as_u16(),
                served: AtomicU64::new(0),
            });
            spec.log
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(record);
            return Some(empty_response(StatusCode::UNAUTHORIZED));
        }
    }
    None
}

fn fail_after_bytes(
    req: &Request<Incoming>,
    spec: &FileSpec,
    conn_id: u64,
) -> Option<Response<Body>> {
    if let Some((cutoff, fail_status)) = spec.fail_after_bytes {
        let served = spec.total_served.load(Ordering::Relaxed);
        if served >= cutoff {
            let record = Arc::new(RequestRecord {
                conn_id,
                method: req.method().to_string(),
                range: None,
                status: fail_status,
                served: AtomicU64::new(0),
            });
            spec.log
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(record);
            let code = StatusCode::from_u16(fail_status).unwrap_or(StatusCode::FORBIDDEN);
            return Some(empty_response(code));
        }
    }
    None
}
