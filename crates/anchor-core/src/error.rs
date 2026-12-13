//! Error types, HTTP status classification, URL redaction, and retry backoff rules.

use std::time::Duration;

use reqwest::StatusCode;
use url::Url;

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum DownloadError {
    #[error("redirect loop")]
    RedirectLoop,
    #[error("too many redirects")]
    TooManyRedirects,
    #[error("server returned HTTP {0}")]
    Http(u16),
    /// Body ended before the declared length, and retries are exhausted.
    #[error("response body was shorter than declared")]
    Truncated,
    #[error("body was longer than the declared length")]
    Overlong,
    /// `401/403/410`: the address needs refreshing (plan 4.7). A job ends the attempt stopped on
    /// a source result; a single-shot M1 download gets it as a cue to re-ask (ADR-0071).
    #[error("server returned HTTP {0}; the address needs refreshing")]
    NeedsRefresh(u16),
    /// The reply is a web page, not the file: the address may have expired, or the site wants a
    /// sign-in. It is never written as the download; the job fails with this text and keeps its
    /// bytes for a retry (ADR-0071 decision 5).
    #[error("{0}")]
    NotTheFile(String),
    #[error("refresh rejected: {0}")]
    RefreshRejected(String),
    #[error("checksum mismatch: expected {expected}, computed {computed}")]
    ChecksumMismatch { expected: String, computed: String },
    #[error("network error: {0}")]
    Network(String),
    #[error("i/o error: {0}")]
    Io(String),
    /// The destination volume ran out of room (`io::ErrorKind::StorageFull`), classified so the
    /// job fails as `Failed(Disk)` with a readable reason instead of raw OS text (ADR-0018).
    /// Never retried, and the part file plus every durable byte are kept for a resume.
    #[error("out of disk space on the destination volume ({0})")]
    DiskFull(String),
    /// `exists_policy = "resume"` found nothing to resume: no job owns the target and the target
    /// is not already complete at the probed size (ADR-0018 decision 3). Nothing was created or
    /// deleted; the user picks Rename or Overwrite instead.
    #[error("no resumable data for '{0}'; choose a numbered file name or overwrite")]
    NothingToResume(String),
    /// Only `http`/`https` URLs can be fetched; any other scheme fails at request-build
    /// time, so it is rejected up front as a permanent error (no retries, no probe budget).
    #[error("unsupported URL scheme '{0}'; only http and https can be downloaded")]
    UnsupportedScheme(String),
    /// M2 surface that is declared but not wired yet. Removed once the milestone lands.
    #[error("not implemented yet")]
    NotImplemented,
}

impl DownloadError {
    /// Plan 4.8: which failures are worth another attempt.
    pub(crate) fn is_retryable(&self) -> bool {
        match self {
            // Mid-body EOF, resets, timeouts, DNS blips.
            DownloadError::Truncated | DownloadError::Network(_) => true,
            DownloadError::Http(code) => *code == 408 || *code == 429 || (500..600).contains(code),
            _ => false,
        }
    }

    /// Classifies a filesystem error: a full volume is its own failure (ADR-0018 decision 7),
    /// everything else stays a plain I/O error. Used at every write site on the download path,
    /// so no ENOSPC can be reported as raw OS text.
    pub(crate) fn from_io(err: std::io::Error) -> Self {
        if err.kind() == std::io::ErrorKind::StorageFull {
            DownloadError::DiskFull(err.to_string())
        } else {
            DownloadError::Io(err.to_string())
        }
    }

    pub(crate) fn from_reqwest(err: reqwest::Error) -> Self {
        if let Some(status) = err.status() {
            return classify_status(status);
        }
        DownloadError::Network(redact(&err.to_string()))
    }
}

/// Only `http`/`https` URLs can be fetched. Anything else (`file:`, `ftp:`, `data:`, ...)
/// fails at request-build time and can never succeed on a retry, so it is rejected before
/// any retry delay or probe budget is spent.
pub(crate) fn ensure_supported_scheme(url: &Url) -> Result<(), DownloadError> {
    match url.scheme() {
        "http" | "https" => Ok(()),
        other => Err(DownloadError::UnsupportedScheme(other.to_string())),
    }
}

/// Plan 4.8 status classification. `404` is fatal on a first probe; mid-job it ends the attempt
/// with a source result once bytes exist, because there is an address to re-point.
pub(crate) fn classify_status(status: StatusCode) -> DownloadError {
    match status.as_u16() {
        401 | 403 | 410 => DownloadError::NeedsRefresh(status.as_u16()),
        404 => DownloadError::Http(404),
        code => DownloadError::Http(code),
    }
}

/// Invariant I9: never let a query string or token reach an error message or a log line.
pub(crate) fn redact(text: &str) -> String {
    match text.find("://") {
        Some(scheme_end) => {
            let (scheme, rest) = text.split_at(scheme_end + 3);
            let end = rest
                .find(|c: char| c.is_whitespace() || c == '"')
                .unwrap_or(rest.len());
            let authority = &rest[..end];
            match authority.find('?') {
                Some(q) => format!("{scheme}{}?<redacted>", &authority[..q]),
                None => format!("{scheme}{authority}"),
            }
        }
        None => text.to_string(),
    }
}

/// Exponential backoff, capped, as plan 4.8 describes. `Duration::ZERO` (tests) stays zero.
pub(crate) fn backoff(base: Duration, attempt: u32) -> Duration {
    if base.is_zero() {
        return Duration::ZERO;
    }
    let factor = 1u32 << attempt.min(6);
    base.saturating_mul(factor).min(Duration::from_secs(60))
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn secrets_are_redacted() {
        let msg =
            redact("error sending request for url (https://cdn.example.com/f.bin?sig=abc&t=1)");
        assert!(!msg.contains("sig=abc"), "token leaked: {msg}");
        assert!(msg.contains("cdn.example.com"), "host lost: {msg}");
    }

    /// B10 (classification half, ADR-0018 decision 7): a full volume is its own failure kind, is
    /// never retried, and explains itself in words rather than raw OS text. The other half — a
    /// real ENOSPC arriving mid-body — needs a small volume, which is not portable to create in a
    /// test on Windows, and stays a manual check (recorded in ADR-0018's consequences).
    #[test]
    fn disk_full_is_classified_and_never_retried() {
        let full = DownloadError::from_io(std::io::Error::from(std::io::ErrorKind::StorageFull));
        assert!(matches!(full, DownloadError::DiskFull(_)), "{full:?}");
        assert!(!full.is_retryable(), "a full volume must not be retried");
        assert!(
            full.to_string().contains("disk space"),
            "the reason must be readable: {full}"
        );

        // Every other filesystem error keeps its own fate: a plain I/O error.
        let other = DownloadError::from_io(std::io::Error::from(std::io::ErrorKind::NotFound));
        assert!(matches!(other, DownloadError::Io(_)), "{other:?}");
    }

    #[test]
    fn backoff_grows_then_caps() {
        let base = Duration::from_millis(100);
        assert_eq!(backoff(base, 0), Duration::from_millis(100));
        assert_eq!(backoff(base, 3), Duration::from_millis(800));
        assert_eq!(backoff(Duration::from_secs(1), 20), Duration::from_secs(60));
        assert_eq!(backoff(Duration::ZERO, 5), Duration::ZERO);
    }

    #[test]
    fn unsupported_schemes_are_rejected_up_front_and_never_retried() {
        for (raw, expected_scheme) in [
            ("file:///C:/Users/x/Desktop/All/All.dbf", "file"),
            ("ftp://example.com/file.zip", "ftp"),
            ("data:text/plain;base64,SGVsbG8=", "data"),
        ] {
            let url = Url::parse(raw).expect("test URL parses");
            let err = ensure_supported_scheme(&url).expect_err("must be rejected");
            assert_eq!(
                err,
                DownloadError::UnsupportedScheme(expected_scheme.to_string()),
                "{raw}"
            );
            assert!(!err.is_retryable(), "must not retry: {raw}");
        }

        for raw in ["https://example.com/a.zip", "http://example.com/a.zip"] {
            let url = Url::parse(raw).expect("test URL parses");
            assert!(ensure_supported_scheme(&url).is_ok(), "{raw}");
        }
    }
}
