//! Single-file transfer: the blocking `download`, its retry loop, the shared HTTP send and the
//! temp-name counter (plan 4.8).

use super::*;

/// Monotonic counter so two jobs in the same directory never share a temp name.
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// True when a no-clobber `hard_link` failed only because the destination already exists.
fn already_exists(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::AlreadyExists
}

/// Result of following a redirect chain for the main connection or probe.
#[derive(Debug)]
pub(crate) struct FollowOutcome {
    pub response: reqwest::Response,
    pub final_url: Url,
    pub headers: Vec<(String, String)>,
    pub post_downgraded: bool,
}

const IE11_FALLBACK_UA: &str = "Mozilla/5.0 (Windows NT 6.1; Trident/7.0; rv:11.0) like Gecko";

fn essential_403_headers(
    headers: &[(String, String)],
    include_content_type: bool,
) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(name, _)| {
            name.eq_ignore_ascii_case("cookie")
                || name.eq_ignore_ascii_case("referer")
                || name.eq_ignore_ascii_case("user-agent")
                || name.eq_ignore_ascii_case("authorization")
                || (include_content_type && name.eq_ignore_ascii_case("content-type"))
        })
        .cloned()
        .collect()
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .rfind(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
}

fn should_try_ie11_ua_fallback(
    config_headers: &[(String, String)],
    extra: &[(String, String)],
) -> bool {
    let ua =
        header_value(extra, "user-agent").or_else(|| header_value(config_headers, "user-agent"));
    match ua {
        None => true,
        Some(v) => v.contains("Chrome/") || v.contains("Firefox/"),
    }
}

impl Engine {
    /// The one-shot path: one file, one connection, no job record. `anchor-cli download`
    /// reaches this when it is given no data folder; the app and every resumable download go
    /// through `enqueue` and the job engine instead (ADR-0058).
    ///
    /// Data is written to a `<stem>.<n>.anchor` temp file inside `dest_dir`; on success it is
    /// fsynced and hard-linked under the final name without replacing an existing file. On
    /// failure the temp file is removed and no file exists under the final name.
    pub async fn download(&self, req: DownloadRequest) -> Result<Completed, DownloadError> {
        tokio::fs::create_dir_all(&req.dest_dir)
            .await
            .map_err(|e| DownloadError::Io(e.to_string()))?;

        let mut attempt: u32 = 0;
        loop {
            match self.attempt(&req).await {
                Ok(done) => return Ok(done),
                Err(err) if err.is_retryable() && attempt < self.config.max_retries => {
                    let delay = backoff(self.config.retry_backoff, attempt);
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    attempt += 1;
                }
                Err(err) => {
                    // `attempt` recreates the temp file each try, so clean up on the way out.
                    // (The temp path is derived from a fresh counter per attempt.)
                    return Err(err);
                }
            }
        }
    }

    /// One full attempt: probe, then stream. A temp file is created per attempt and removed
    /// on every failure path, so a retry never leaves a partial file behind.
    async fn attempt(&self, req: &DownloadRequest) -> Result<Completed, DownloadError> {
        let start_url = Url::parse(&req.url).map_err(|e| DownloadError::Network(e.to_string()))?;
        let probe = self.probe(start_url, &req.headers).await?;

        let file_name = filename::resolve_filename(
            probe.content_disposition.as_deref(),
            &probe.url,
            probe.content_type.as_deref(),
        );

        let temp_path = self.temp_path(&req.dest_dir, &file_name);
        let outcome = self
            .transfer(
                &probe,
                &temp_path,
                req.progress
                    .as_deref()
                    .map(|f| f as &(dyn Fn(Progress) + Send + Sync)),
                &req.headers,
            )
            .await;

        let written = match outcome {
            Ok(written) => written,
            Err(err) => {
                let _ = tokio::fs::remove_file(&temp_path).await;
                return Err(err);
            }
        };

        // I2: the bytes are durable before the final name exists. A crash before publication
        // leaves only the `.anchor` file, which no test or user treats as a result.
        // Write access is required: Windows `FlushFileBuffers` fails with "Access denied" on a
        // read-only handle.
        let file = match tokio::fs::OpenOptions::new()
            .write(true)
            .open(&temp_path)
            .await
        {
            Ok(file) => file,
            Err(e) => {
                let _ = tokio::fs::remove_file(&temp_path).await;
                return Err(DownloadError::from_io(e));
            }
        };
        if let Err(e) = file.sync_all().await {
            let _ = tokio::fs::remove_file(&temp_path).await;
            return Err(DownloadError::from_io(e));
        }
        drop(file);

        for _ in 0..8 {
            let (dest, final_name) = match free_destination(&req.dest_dir, &file_name).await {
                Ok(pair) => pair,
                Err(err) => {
                    let _ = tokio::fs::remove_file(&temp_path).await;
                    return Err(err);
                }
            };
            // `hard_link` creates the final directory entry atomically and never replaces an
            // existing path on either Windows or POSIX. Both paths are in the same directory,
            // so this is a same-volume operation. The user-visible file appears all at once.
            match tokio::fs::hard_link(&temp_path, &dest).await {
                Ok(()) => {
                    if let Err(e) = tokio::fs::remove_file(&temp_path).await {
                        // Preserve the M1 promise that no `.anchor` temp remains on failure.
                        let _ = tokio::fs::remove_file(&dest).await;
                        return Err(DownloadError::Io(e.to_string()));
                    }
                    return Ok(Completed {
                        path: dest,
                        file_name: final_name,
                        size: written,
                    });
                }
                Err(e) if already_exists(&e) => {
                    // Someone took the name; pick the next free one and try again.
                    continue;
                }
                Err(e) => {
                    let _ = tokio::fs::remove_file(&temp_path).await;
                    return Err(DownloadError::Io(e.to_string()));
                }
            }
        }
        let _ = tokio::fs::remove_file(&temp_path).await;
        Err(DownloadError::Io("could not claim a free file name".into()))
    }

    /// Issue one GET. `range` is the `Range` header value, if any.
    pub(crate) async fn send(
        &self,
        url: &Url,
        range: Option<&str>,
        extra: &[(String, String)],
    ) -> Result<reqwest::Response, DownloadError> {
        self.send_with_options(url, range, extra, None, None, None, true)
            .await
    }

    /// Issue one HTTP GET or POST with optional `Range`, form body, `Accept-Encoding` override,
    /// and control over whether `self.config.headers` are included.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn send_with_options(
        &self,
        url: &Url,
        range: Option<&str>,
        extra: &[(String, String)],
        post_data: Option<&str>,
        post_content_type: Option<&str>,
        accept_encoding_override: Option<Option<&str>>,
        include_config_headers: bool,
    ) -> Result<reqwest::Response, DownloadError> {
        let mut request = if post_data.is_some() {
            self.client.post(url.clone())
        } else {
            self.client.get(url.clone())
        };
        request = request.header(ACCEPT, "*/*");
        // Identity keeps the wire bytes and the file bytes identical (I1) for normal transfers;
        // the 403 fallback ladder overrides or omits `Accept-Encoding` when servers fingerprint it.
        match accept_encoding_override {
            None => {
                request = request.header(ACCEPT_ENCODING, "identity");
            }
            Some(Some(val)) => {
                request = request.header(ACCEPT_ENCODING, val);
            }
            Some(None) => {}
        }
        if let Some(range) = range {
            request = request.header(RANGE, range);
        }

        let combined_headers: Vec<&(String, String)> = if include_config_headers {
            self.config.headers.iter().chain(extra.iter()).collect()
        } else {
            extra.iter().collect()
        };

        if let Some(body) = post_data {
            let ct = post_content_type
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .or_else(|| header_value(extra, "content-type"))
                .or_else(|| {
                    if include_config_headers {
                        header_value(&self.config.headers, "content-type")
                    } else {
                        None
                    }
                })
                .unwrap_or("application/x-www-form-urlencoded");
            request = request.header(reqwest::header::CONTENT_TYPE, ct);
            request = request.body(body.to_owned());
        }

        for (name, value) in combined_headers {
            if name.eq_ignore_ascii_case("range")
                || name.eq_ignore_ascii_case("accept-encoding")
                || name.eq_ignore_ascii_case("content-type")
                || name.eq_ignore_ascii_case("content-length")
            {
                // Never let a captured header override engine framing or body metadata.
                continue;
            }
            // The browser's User-Agent is replayed deliberately: signed links and some CDNs
            // scope a session to it.
            request = request.header(name.as_str(), value.as_str());
        }

        let response = request.send().await.map_err(DownloadError::from_reqwest)?;
        // Connection telemetry (ADR-0096): the local port tells a reused keep-alive socket
        // (same port) from a new one (different port) in the host log, and the version proves
        // the client never negotiates HTTP/2. No URL or header material is logged.
        if let Some(info) = response
            .extensions()
            .get::<hyper_util::client::legacy::connect::HttpInfo>()
        {
            tracing::debug!(
                http_version = ?response.version(),
                local_port = info.local_addr().port(),
                remote = %info.remote_addr(),
                "HTTP response"
            );
        } else {
            tracing::debug!(http_version = ?response.version(), "HTTP response");
        }
        Ok(response)
    }

    /// Issue one main-connection request and, on HTTP `403`, walk the 4-step header fallback
    /// sequence. Returns the final response along with the header set that succeeded (or `extra`
    /// if all retries returned 403).
    pub(crate) async fn send_with_403_retries(
        &self,
        url: &Url,
        range: Option<&str>,
        extra: &[(String, String)],
        post_data: Option<&str>,
        post_content_type: Option<&str>,
        origin_page: Option<&str>,
    ) -> Result<(reqwest::Response, Vec<(String, String)>), DownloadError> {
        let mut last = self
            .send_with_options(url, range, extra, post_data, post_content_type, None, true)
            .await?;
        if last.status() != reqwest::StatusCode::FORBIDDEN {
            return Ok((last, extra.to_vec()));
        }

        // Step 1: pare headers down to `{Cookie, Referer, User-Agent, Authorization}` (plus
        // `Content-Type` for POST) and advertise `gzip, deflate` on unranged requests.
        let step1_headers = essential_403_headers(extra, post_data.is_some());
        let step1_ae = if range.is_none() {
            Some(Some("gzip, deflate"))
        } else {
            None
        };
        last = self
            .send_with_options(
                url,
                range,
                &step1_headers,
                post_data,
                post_content_type,
                step1_ae,
                false,
            )
            .await?;
        if last.status() != reqwest::StatusCode::FORBIDDEN {
            return Ok((last, step1_headers));
        }

        // Step 2: at offset 0 (`None` or `bytes=0-`), retry without `Referer`.
        let step3_headers = if range.is_none() || range == Some("bytes=0-") {
            let step2_headers: Vec<(String, String)> = step1_headers
                .iter()
                .filter(|(k, _)| !k.eq_ignore_ascii_case("referer"))
                .cloned()
                .collect();
            last = self
                .send_with_options(
                    url,
                    range,
                    &step2_headers,
                    post_data,
                    post_content_type,
                    step1_ae,
                    false,
                )
                .await?;
            if last.status() != reqwest::StatusCode::FORBIDDEN {
                return Ok((last, step2_headers));
            }
            step2_headers
        } else {
            step1_headers.clone()
        };

        // Step 3: omit `Accept-Encoding` completely while keeping Step 2's trimmed headers.
        last = self
            .send_with_options(
                url,
                range,
                &step3_headers,
                post_data,
                post_content_type,
                Some(None),
                false,
            )
            .await?;
        if last.status() != reqwest::StatusCode::FORBIDDEN {
            return Ok((last, step3_headers));
        }

        // Step 4: if `User-Agent` was absent, Chrome, or Firefox, retry with IE11 UA and restored
        // `Referer` (`step1_headers` or `origin_page`).
        if should_try_ie11_ua_fallback(&self.config.headers, extra) {
            let mut step4_headers: Vec<(String, String)> = step1_headers
                .iter()
                .filter(|(k, _)| !k.eq_ignore_ascii_case("user-agent"))
                .cloned()
                .collect();
            step4_headers.push(("User-Agent".to_string(), IE11_FALLBACK_UA.to_string()));
            if header_value(&step4_headers, "referer").is_none()
                && let Some(page) = origin_page.map(str::trim).filter(|p| !p.is_empty())
            {
                step4_headers.push(("Referer".to_string(), page.to_string()));
            }
            last = self
                .send_with_options(
                    url,
                    range,
                    &step4_headers,
                    post_data,
                    post_content_type,
                    step1_ae,
                    false,
                )
                .await?;
            if last.status() != reqwest::StatusCode::FORBIDDEN {
                return Ok((last, step4_headers));
            }
        }

        Ok((last, extra.to_vec()))
    }

    /// Main-connection redirect follower with POST method preservation on 307/308, POST->GET
    /// downgrade on 301..=303, and the 4-step `403` retry sequence.
    pub(crate) async fn send_following_main(
        &self,
        start: &Url,
        range: Option<&str>,
        extra: &[(String, String)],
        post_data: Option<&str>,
        post_content_type: Option<&str>,
        origin_page: Option<&str>,
    ) -> Result<FollowOutcome, DownloadError> {
        let mut url = start.clone();
        let mut visited = vec![url.clone()];
        let mut hops = 0usize;
        let mut hop_headers = extra.to_vec();
        let mut active_post = post_data.map(str::to_owned);
        let mut active_ct = post_content_type.map(str::to_owned);
        let mut post_downgraded = false;

        loop {
            let (response, working_headers) = self
                .send_with_403_retries(
                    &url,
                    range,
                    &hop_headers,
                    active_post.as_deref(),
                    active_ct.as_deref(),
                    origin_page,
                )
                .await?;
            hop_headers = working_headers;

            let status = response.status();
            if !super::probe::is_redirect(status) {
                return Ok(FollowOutcome {
                    response,
                    final_url: url,
                    headers: hop_headers,
                    post_downgraded,
                });
            }
            if hops >= self.config.max_redirects {
                return Err(DownloadError::TooManyRedirects);
            }
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or(DownloadError::Network(
                    "redirect without a usable Location".into(),
                ))?;
            let next = url
                .join(location)
                .map_err(|e| DownloadError::Network(redact(&e.to_string())))?;
            ensure_supported_scheme(&next)?;
            if visited.contains(&next) {
                return Err(DownloadError::RedirectLoop);
            }
            tracing::info!(
                "Transfer redirect {} -> '{}'",
                hops + 1,
                redact(next.as_str())
            );
            visited.push(next.clone());
            hop_headers = super::probe::headers_for_hop(&hop_headers, &url, &next, status);
            if active_post.is_some() && matches!(status.as_u16(), 301..=303) {
                active_post = None;
                active_ct = None;
                post_downgraded = true;
            }
            url = next;
            hops += 1;
        }
    }

    /// Child-worker and range-verification redirect follower with optional POST support and no 403
    /// header-ladder retries: only the main connection runs the 403 header ladder.
    pub(crate) async fn send_following_with_post(
        &self,
        start: &Url,
        range: Option<&str>,
        extra: &[(String, String)],
        post_data: Option<&str>,
        post_content_type: Option<&str>,
    ) -> Result<(reqwest::Response, Url, Vec<(String, String)>), DownloadError> {
        let mut url = start.clone();
        let mut visited = vec![url.clone()];
        let mut hops = 0usize;
        let mut hop_headers = extra.to_vec();
        let mut active_post = post_data.map(str::to_owned);
        let mut active_ct = post_content_type.map(str::to_owned);
        loop {
            let response = self
                .send_with_options(
                    &url,
                    range,
                    &hop_headers,
                    active_post.as_deref(),
                    active_ct.as_deref(),
                    None,
                    true,
                )
                .await?;
            let status = response.status();
            if !super::probe::is_redirect(status) {
                return Ok((response, url, hop_headers));
            }
            if hops >= self.config.max_redirects {
                return Err(DownloadError::TooManyRedirects);
            }
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or(DownloadError::Network(
                    "redirect without a usable Location".into(),
                ))?;
            let next = url
                .join(location)
                .map_err(|e| DownloadError::Network(redact(&e.to_string())))?;
            ensure_supported_scheme(&next)?;
            if visited.contains(&next) {
                return Err(DownloadError::RedirectLoop);
            }
            tracing::info!(
                "Transfer redirect {} -> '{}'",
                hops + 1,
                redact(next.as_str())
            );
            visited.push(next.clone());
            hop_headers = super::probe::headers_for_hop(&hop_headers, &url, &next, status);
            if active_post.is_some() && matches!(status.as_u16(), 301..=303) {
                active_post = None;
                active_ct = None;
            }
            url = next;
            hops += 1;
        }
    }

    /// The transfer's GET, following redirects by hand and returning where the chain ended,
    /// with the headers that survived it.
    pub(crate) async fn send_following(
        &self,
        start: &Url,
        range: Option<&str>,
        extra: &[(String, String)],
    ) -> Result<(reqwest::Response, Url, Vec<(String, String)>), DownloadError> {
        self.send_following_with_post(start, range, extra, None, None)
            .await
    }

    /// Stream the body into `temp_path`, reporting progress as bytes land on disk.
    async fn transfer(
        &self,
        probe: &Probe,
        temp_path: &Path,
        progress: Option<&(dyn Fn(Progress) + Send + Sync)>,
        headers: &[(String, String)],
    ) -> Result<u64, DownloadError> {
        let mut file = tokio::fs::File::create(temp_path)
            .await
            .map_err(DownloadError::from_io)?;

        let declared = probe.total;
        let mut written: u64 = 0;
        let mut reported = 0u64;

        if let Some(total) = declared
            && total > 0
        {
            // Plan 4.5: preallocate so positional writes are safe and ENOSPC shows up early.
            // ADR-0097: the length is a shape, not a claim on the volume; mark the file sparse
            // first so only the bytes that arrive cost space.
            if let Err(e) = crate::sparse::mark_sparse(&file) {
                tracing::debug!(
                    path = %temp_path.display(),
                    error = %e,
                    "could not mark the temporary file sparse; it will be allocated as written"
                );
            }
            file.set_len(total).await.map_err(DownloadError::from_io)?;
        }

        let response = self.send(&probe.url, None, headers).await?;
        if !response.status().is_success() {
            return Err(classify_status(response.status()));
        }

        let mut stream = response.bytes_stream();
        while let Some(next) = stream.next().await {
            let chunk = match next {
                Ok(chunk) => chunk,
                // reqwest reports a short body as a body-decoding error. When we know how many
                // bytes were promised, that is a truncation (plan 4.8), not an opaque network
                // fault, and the test suite pins that distinction.
                Err(err) => {
                    return Err(match declared {
                        Some(total) if written < total => DownloadError::Truncated,
                        _ => DownloadError::from_reqwest(err),
                    });
                }
            };
            if chunk.is_empty() {
                continue;
            }
            let len = chunk.len() as u64;
            self.global_limiter.acquire(len).await;
            written += len;

            // Never write past what the server declared (I1, I4): an overlong body means the
            // resource changed under us.
            if let Some(total) = declared
                && written > total
            {
                return Err(DownloadError::Overlong);
            }

            file.write_all(&chunk)
                .await
                .map_err(DownloadError::from_io)?;

            // Progress counts only after the write returns (plan 4.5).
            if let Some(sink) = progress
                && written - reported >= PROGRESS_STEP
            {
                sink(Progress {
                    downloaded: written,
                    total: declared,
                });
                reported = written;
            }
        }

        // The final event always reports the exact size, even when no chunk crossed the step.
        if let Some(sink) = progress {
            sink(Progress {
                downloaded: written,
                total: declared,
            });
        }

        drop(file);

        // I4: a short body is never a finished file.
        if let Some(total) = declared
            && written != total
        {
            return Err(DownloadError::Truncated);
        }

        Ok(written)
    }

    /// A temp name that cannot collide with a real download and is recognisable in a folder.
    fn temp_path(&self, dest_dir: &Path, file_name: &str) -> PathBuf {
        let stem = Path::new(file_name)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "download".to_string());
        let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        dest_dir.join(format!("{stem}.{n}.anchor"))
    }
}
