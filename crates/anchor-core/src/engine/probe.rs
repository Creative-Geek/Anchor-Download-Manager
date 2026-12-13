//! Probing: the retrying probe, its budget, and the header and range parsing it needs
//! (plan 4.4, BUG-6).

use super::*;

/// Upper bound for one probe, including its retries (BUG-6). Also applies to probes made
/// during download attempts, which is intended: `max_retries` would otherwise multiply a
/// per-request stall into minutes.
const PROBE_BUDGET: Duration = Duration::from_secs(30);

pub(super) fn is_redirect(status: StatusCode) -> bool {
    matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308)
}

/// The handoff headers to send on the hop after a redirect: `Cookie` does not leave its origin's
/// host, and `Authorization` is dropped on 301/302/303 and, for 307/308, whenever the host
/// changes.
/// `Referer` and every other captured header are forwarded unchanged. The probe and the
/// transfer share this so they resolve a chain identically.
pub(crate) fn headers_for_hop(
    headers: &[(String, String)],
    from: &Url,
    to: &Url,
    status: StatusCode,
) -> Vec<(String, String)> {
    let host_changed = from.host_str() != to.host_str();
    let downgrade = matches!(status.as_u16(), 301..=303);
    let drop_auth = host_changed || downgrade;
    headers
        .iter()
        .filter(|(name, _)| {
            !(name.eq_ignore_ascii_case("cookie") && host_changed
                || name.eq_ignore_ascii_case("authorization") && drop_auth
                || (downgrade
                    && (name.eq_ignore_ascii_case("content-type")
                        || name.eq_ignore_ascii_case("content-length"))))
        })
        .cloned()
        .collect()
}

fn header_string(
    response: &reqwest::Response,
    name: reqwest::header::HeaderName,
) -> Option<String> {
    response
        .headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

fn header_u64(response: &reqwest::Response, name: reqwest::header::HeaderName) -> Option<u64> {
    response
        .headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
}

/// `bytes 0-0/1234` -> `1234`. Anything else is untrusted.
fn parse_content_range_total(value: &str) -> Option<u64> {
    let (unit, rest) = value.split_once(' ')?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (range, total) = rest.trim().split_once('/')?;
    let (start, end) = range.trim().split_once('-')?;
    let start: u64 = start.trim().parse().ok()?;
    let end: u64 = end.trim().parse().ok()?;
    // A plain GET should not return 206; only the one-byte `0-0` shape is what an earlier
    // ranged probe asked for. Anything else is not about this request, so do not trust it.
    if start != 0 || end != 0 {
        return None;
    }
    let total: u64 = total.trim().parse().ok()?;
    (total > 0).then_some(total)
}

/// `bytes */0` -> `0`.
pub(crate) fn parse_unsatisfied_total(value: &str) -> Option<u64> {
    let (unit, rest) = value.split_once(' ')?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    rest.trim().strip_prefix("*/")?.trim().parse::<u64>().ok()
}

impl Engine {
    /// Manual probe: a plain `GET` with `Accept-Encoding: identity`, following redirects by hand
    /// so the hop count and final URL stay observable. Never sends `Range: bytes=0-0`; range
    /// support is read from `Accept-Ranges` here and proved by the
    /// transfer's open-ended range request. The whole probe, retries included, runs under
    /// `PROBE_BUDGET`. Without it, a server that accepts the connection and never answers would
    /// hold `enqueue` (and the caller's native-messaging shim) forever.
    pub async fn probe(
        &self,
        start: Url,
        headers: &[(String, String)],
    ) -> Result<Probe, DownloadError> {
        self.probe_with_post(start, headers, None, None).await
    }

    pub async fn probe_with_post(
        &self,
        start: Url,
        headers: &[(String, String)],
        post_data: Option<&str>,
        post_content_type: Option<&str>,
    ) -> Result<Probe, DownloadError> {
        let (probe, _) = self
            .probe_for_job(start, headers, post_data, post_content_type, None)
            .await?;
        Ok(probe)
    }

    pub(crate) async fn probe_for_job(
        &self,
        start: Url,
        headers: &[(String, String)],
        post_data: Option<&str>,
        post_content_type: Option<&str>,
        origin_page: Option<&str>,
    ) -> Result<(Probe, bool), DownloadError> {
        let clean = redact(start.as_str());
        tracing::info!("Engine probing: '{clean}'");
        match tokio::time::timeout(
            PROBE_BUDGET,
            self.probe_with_retries(start, headers, post_data, post_content_type, origin_page),
        )
        .await
        {
            Ok(Ok((p, downgraded))) => {
                tracing::info!(
                    "Engine probe succeeded: url='{clean}', total_size={:?}, ranges_honoured={}, file_name={:?}",
                    p.total,
                    p.ranges_honoured,
                    p.content_disposition
                );
                Ok((p, downgraded))
            }
            Ok(Err(err)) => {
                tracing::error!("Engine probe failed for '{clean}': {err}");
                Err(err)
            }
            Err(_) => {
                tracing::error!(
                    "Engine probe timed out after {}s for '{clean}'",
                    PROBE_BUDGET.as_secs()
                );
                Err(DownloadError::Network(format!(
                    "probe timed out after {}s",
                    PROBE_BUDGET.as_secs()
                )))
            }
        }
    }

    async fn probe_with_retries(
        &self,
        start: Url,
        headers: &[(String, String)],
        post_data: Option<&str>,
        post_content_type: Option<&str>,
        origin_page: Option<&str>,
    ) -> Result<(Probe, bool), DownloadError> {
        ensure_supported_scheme(&start)?;
        let mut attempt = 0;
        loop {
            match self
                .probe_once(
                    start.clone(),
                    headers,
                    post_data,
                    post_content_type,
                    origin_page,
                )
                .await
            {
                Ok(p) => return Ok(p),
                Err(err) if err.is_retryable() && attempt < self.config.max_retries => {
                    let delay = backoff(self.config.retry_backoff, attempt);
                    tracing::warn!(
                        "Probe attempt {} failed (retryable): {err}. Retrying in {:?}",
                        attempt + 1,
                        delay
                    );
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    attempt += 1;
                }
                Err(err) => return Err(err),
            }
        }
    }

    async fn probe_once(
        &self,
        start: Url,
        headers: &[(String, String)],
        post_data: Option<&str>,
        post_content_type: Option<&str>,
        origin_page: Option<&str>,
    ) -> Result<(Probe, bool), DownloadError> {
        // A plain GET (or POST when form-submitted) for the manual probe: never send
        // `bytes=0-0`, since a one-byte range is a different request that some servers answer
        // differently. Range capability is advertised on the 200 by `Accept-Ranges`.
        let outcome = self
            .send_following_main(
                &start,
                None,
                headers,
                post_data,
                post_content_type,
                origin_page,
            )
            .await?;
        let post_downgraded = outcome.post_downgraded;
        let url = outcome.final_url;
        let hop_headers = outcome.headers;
        let response = outcome.response;
        let status = response.status();

        let content_disposition = header_string(&response, CONTENT_DISPOSITION);
        let content_type = header_string(&response, CONTENT_TYPE);
        let content_length = header_u64(&response, CONTENT_LENGTH);
        let content_range = header_string(&response, CONTENT_RANGE);
        let etag = header_string(&response, reqwest::header::ETAG);
        let last_modified = header_string(&response, reqwest::header::LAST_MODIFIED);
        // Treat `200 OK` + `Accept-Ranges: bytes` as range support.
        let accept_ranges = response
            .headers()
            .get(reqwest::header::ACCEPT_RANGES)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("bytes"));

        match status.as_u16() {
            // Ranges work, and we can trust the declared total.
            206 => {
                let Some(total) = content_range.as_deref().and_then(parse_content_range_total)
                else {
                    // A `206` we cannot parse tells us nothing about the size. Do not
                    // guess: re-read the resource from the start (B11).
                    let (active_post, active_ct) = if post_downgraded {
                        (None, None)
                    } else {
                        (post_data, post_content_type)
                    };
                    let probe = self
                        .reprobe_without_ranges(
                            url,
                            content_disposition,
                            content_type,
                            &hop_headers,
                            active_post,
                            active_ct,
                        )
                        .await?;
                    return Ok((probe, post_downgraded));
                };
                Ok((
                    Probe {
                        url,
                        total: Some(total),
                        ranges_honoured: true,
                        content_disposition,
                        content_type,
                        etag,
                        last_modified,
                    },
                    post_downgraded,
                ))
            }
            // A plain GET: the length is the body length, and `Accept-Ranges` decides
            // whether the server advertises ranged reads (plan 4.3 step 2).
            200 => Ok((
                Probe {
                    url,
                    total: content_length,
                    ranges_honoured: accept_ranges,
                    content_disposition,
                    content_type,
                    etag,
                    last_modified,
                },
                post_downgraded,
            )),
            // `416 bytes */0` is how a server reports an empty file (B8).
            416 => {
                // Only `bytes */0` proves the empty-file case. Treating a malformed or
                // nonzero `416` as empty would silently publish a truncated file (I4).
                match content_range.as_deref().and_then(parse_unsatisfied_total) {
                    Some(0) => Ok((
                        Probe {
                            url,
                            total: Some(0),
                            ranges_honoured: false,
                            content_disposition,
                            content_type,
                            etag,
                            last_modified,
                        },
                        post_downgraded,
                    )),
                    _ => Err(DownloadError::Http(416)),
                }
            }
            code => Err(classify_status(
                StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_REQUEST),
            )),
        }
    }

    /// The server answered `206` with a `Content-Range` we could not verify, so we do not
    /// trust its numbers. Re-probe without `Range` to learn the real length (B11).
    async fn reprobe_without_ranges(
        &self,
        url: Url,
        content_disposition: Option<String>,
        content_type: Option<String>,
        extra: &[(String, String)],
        post_data: Option<&str>,
        post_content_type: Option<&str>,
    ) -> Result<Probe, DownloadError> {
        let response = self
            .send_with_options(&url, None, extra, post_data, post_content_type, None, true)
            .await?;
        let status = response.status();
        if !status.is_success() {
            return Err(classify_status(status));
        }
        let etag = header_string(&response, reqwest::header::ETAG);
        let last_modified = header_string(&response, reqwest::header::LAST_MODIFIED);
        Ok(Probe {
            url,
            total: header_u64(&response, CONTENT_LENGTH),
            ranges_honoured: false,
            content_disposition,
            content_type,
            etag,
            last_modified,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hop_headers_follow_redirect_scoping() {
        let h = |n: &str| (n.to_string(), "v".to_string());
        let all = vec![h("Cookie"), h("Authorization"), h("Referer"), h("X-Extra")];
        let names = |v: Vec<(String, String)>| v.into_iter().map(|(n, _)| n).collect::<Vec<_>>();
        let a = Url::parse("https://a.example/x").unwrap();
        let same = Url::parse("https://a.example/y").unwrap();
        let other = Url::parse("https://b.example/y").unwrap();
        let s = |c| StatusCode::from_u16(c).unwrap();

        // Same host, 302: only Authorization goes.
        assert_eq!(
            names(headers_for_hop(&all, &a, &same, s(302))),
            ["Cookie", "Referer", "X-Extra"]
        );
        // Same host, 307: everything stays.
        assert_eq!(names(headers_for_hop(&all, &a, &same, s(307))).len(), 4);
        // Other host, 308: Cookie and Authorization go; Referer and extras stay.
        assert_eq!(
            names(headers_for_hop(&all, &a, &other, s(308))),
            ["Referer", "X-Extra"]
        );
    }

    #[test]
    fn content_range_needs_exactly_byte_zero() {
        assert_eq!(parse_content_range_total("bytes 0-0/42"), Some(42));
        assert_eq!(parse_content_range_total("bytes garbage"), None);
        assert_eq!(parse_content_range_total("bytes 1-1/42"), None);
        assert_eq!(parse_content_range_total("bytes 0-0/*"), None);
    }

    #[test]
    fn unsatisfied_range_yields_the_total() {
        assert_eq!(parse_unsatisfied_total("bytes */0"), Some(0));
        assert_eq!(parse_unsatisfied_total("bytes */12"), Some(12));
        assert_eq!(parse_unsatisfied_total("bytes 0-0/12"), None);
    }
}
