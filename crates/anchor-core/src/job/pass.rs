//! One download pass: identity, the first response, and source learning. The body itself is
//! streamed by the single transfer loop in `transfer.rs` (ADR-0058).

use reqwest::StatusCode;
use reqwest::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use url::Url;

use crate::engine::parse_unsatisfied_total;
use crate::hls::{
    HlsFragment, M3u8Playlist, TsSegmentPattern, is_hls_source, is_m3u8_url_or_mime,
    merge_set_cookie_headers, parse_m3u8,
};
use crate::segments::{ConnectionState, ConnectionTelemetry, SegState, SegmentTable};
use crate::{DownloadError, FailKind, JobState, classify_status};

use super::Actor;
use super::writer::parse_content_range_start;

enum ManifestResolve {
    Fragments(Vec<HlsFragment>),
    FailedAlready,
    Unavailable,
}

impl Actor {
    /// Runs download attempts until the job leaves `Downloading`. Returns `true` when the
    /// engine is shutting down and the actor must exit.
    pub(super) async fn run_download(&mut self) -> bool {
        let mut attempt: u32 = 0;
        let mut last_downloaded = self.downloaded();

        while self.job.state == JobState::Downloading {
            match Box::pin(self.download_once()).await {
                Ok(true) => return true,
                Ok(false) => {
                    let current = self.downloaded();
                    tracing::debug!(
                        job_id = %self.job.id,
                        done = current,
                        "attempt loop continues: one pass returned"
                    );
                    if current > last_downloaded {
                        attempt = 0;
                        last_downloaded = current;
                    }
                }
                Err(e) => {
                    let current = self.downloaded();
                    if current > last_downloaded {
                        attempt = 0;
                        last_downloaded = current;
                    }

                    if e.is_retryable() && attempt < self.engine.config.max_retries {
                        let delay = crate::backoff(self.engine.config.retry_backoff, attempt);
                        tracing::info!(
                            job_id = %self.job.id,
                            attempt,
                            retriable_error = %e,
                            delay_ms = delay.as_millis() as u64,
                            "attempt retried with backoff"
                        );
                        if !delay.is_zero() {
                            tokio::select! {
                                biased;
                                _ = self.stop.changed() => return true,
                                _ = tokio::time::sleep(delay) => {}
                            }
                        }
                        attempt += 1;
                        continue;
                    }

                    self.fail(e).await;
                    return false;
                }
            }
        }
        false
    }

    /// One segment that starts at zero with every byte committed: the live response can carry the
    /// rest, so no piece-by-piece plan is needed (ADR-0058). A job with no segment at all counts
    /// as a prefix at offset zero.
    fn single_prefix(segments: &[crate::store::StoredSegment], offset: u64) -> bool {
        segments.len() <= 1
            && segments
                .first()
                .is_none_or(|s| s.start == 0 && s.done == offset)
    }

    pub(super) fn is_hls_job(&self) -> bool {
        !self.segment_urls.is_empty()
            || is_hls_source(&self.job.url, None)
            || is_hls_source(&self.job.original_url, None)
    }

    pub(super) fn update_hls_telemetry(&mut self, table: &SegmentTable) {
        if !table.is_fragmented() {
            return;
        }
        self.hls_duration_secs = table.total_duration_secs();
        self.hls_downloaded_duration_secs = table.downloaded_duration_secs();
        self.hls_estimated_total = table.estimated_total_bytes();
    }

    async fn resolve_m3u8_fragments(
        &mut self,
        fail_on_error: bool,
    ) -> Result<ManifestResolve, DownloadError> {
        let mut next_url =
            match Url::parse(&self.job.url).or_else(|_| Url::parse(&self.job.original_url)) {
                Ok(u) => u,
                Err(e) => {
                    return if fail_on_error {
                        Err(DownloadError::Network(e.to_string()))
                    } else {
                        Ok(ManifestResolve::Unavailable)
                    };
                }
            };

        for _depth in 0..3 {
            let (resp, final_url, _) = match self
                .engine
                .send_following(&next_url, None, &self.headers)
                .await
            {
                Ok(v) => v,
                Err(e) => {
                    return if fail_on_error {
                        Err(e)
                    } else {
                        Ok(ManifestResolve::Unavailable)
                    };
                }
            };
            if merge_set_cookie_headers(&mut self.headers, resp.headers()) {
                let _ = self
                    .store
                    .update_url(&self.job.id, &self.job.url, &self.headers);
            }

            let status = resp.status();
            if !status.is_success() {
                if !fail_on_error {
                    return Ok(ManifestResolve::Unavailable);
                }
                if matches!(
                    status,
                    StatusCode::UNAUTHORIZED
                        | StatusCode::FORBIDDEN
                        | StatusCode::GONE
                        | StatusCode::NOT_FOUND
                ) {
                    let _ = self.fsync_checkpoint().await;
                    let err = DownloadError::NeedsRefresh(status.as_u16());
                    self.set_state(
                        JobState::Failed(FailKind::SourceChanged),
                        Some(err.to_string()),
                    );
                    self.publish();
                    self.finish_all(Err(err));
                    return Ok(ManifestResolve::FailedAlready);
                }
                return Err(classify_status(status));
            }

            let content_type = resp
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let content_disposition = resp
                .headers()
                .get(CONTENT_DISPOSITION)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            if self.is_html_for_non_html_target(
                content_type.as_deref(),
                content_disposition.as_deref(),
            ) {
                if !fail_on_error {
                    return Ok(ManifestResolve::Unavailable);
                }
                if self.downloaded() > 0 {
                    let _ = self.fsync_checkpoint().await;
                }
                self.fail(DownloadError::NotTheFile(
                    "The server sent a web page instead of the HLS playlist. The address may have expired, or the site wants a sign-in."
                        .into(),
                ))
                .await;
                return Ok(ManifestResolve::FailedAlready);
            }

            let body = match resp.text().await {
                Ok(b) => b,
                Err(e) => {
                    return if fail_on_error {
                        Err(DownloadError::Network(e.to_string()))
                    } else {
                        Ok(ManifestResolve::Unavailable)
                    };
                }
            };
            let parsed = match parse_m3u8(&body, &final_url) {
                Ok(p) => p,
                Err(e) => {
                    return if fail_on_error {
                        Err(e)
                    } else {
                        Ok(ManifestResolve::Unavailable)
                    };
                }
            };
            match parsed {
                M3u8Playlist::Master(variants) => {
                    let Some(best) = variants.into_iter().next() else {
                        return if fail_on_error {
                            Err(DownloadError::NotTheFile(
                                "HLS master playlist contained no variants.".into(),
                            ))
                        } else {
                            Ok(ManifestResolve::Unavailable)
                        };
                    };
                    next_url = match Url::parse(&best.url) {
                        Ok(u) => u,
                        Err(e) => {
                            return if fail_on_error {
                                Err(DownloadError::Network(e.to_string()))
                            } else {
                                Ok(ManifestResolve::Unavailable)
                            };
                        }
                    };
                }
                M3u8Playlist::Media {
                    fragments,
                    encrypted,
                    ..
                } => {
                    if encrypted {
                        if !fail_on_error {
                            return Ok(ManifestResolve::Unavailable);
                        }
                        self.fail(DownloadError::NotTheFile(
                            "This HLS stream is encrypted and cannot be downloaded directly."
                                .into(),
                        ))
                        .await;
                        return Ok(ManifestResolve::FailedAlready);
                    }
                    return Ok(ManifestResolve::Fragments(fragments));
                }
            }
        }

        if fail_on_error {
            Err(DownloadError::NotTheFile(
                "HLS playlist exceeded maximum nesting depth.".into(),
            ))
        } else {
            Ok(ManifestResolve::Unavailable)
        }
    }

    async fn prepare_hls_table(&mut self) -> Result<Option<SegmentTable>, DownloadError> {
        let has_m3u8_source = is_m3u8_url_or_mime(&self.job.url, None)
            || is_m3u8_url_or_mime(&self.job.original_url, None);

        if !self.segment_urls.is_empty() {
            let has_durations = self.segment_durations.len() == self.segment_urls.len()
                && self
                    .segment_durations
                    .iter()
                    .any(|&d| d.is_finite() && d > 0.0);

            if !has_durations
                && has_m3u8_source
                && let ManifestResolve::Fragments(fragments) =
                    Box::pin(self.resolve_m3u8_fragments(false)).await?
                && fragments
                    .iter()
                    .map(|f| f.url.as_str())
                    .eq(self.segment_urls.iter().map(String::as_str))
            {
                return Ok(Some(SegmentTable::from_fragments(
                    fragments,
                    &self.job.segments,
                    None,
                )));
            }

            let fragments = self
                .segment_urls
                .iter()
                .enumerate()
                .map(|(i, url)| HlsFragment {
                    url: url.clone(),
                    duration_secs: if has_durations {
                        self.segment_durations
                            .get(i)
                            .copied()
                            .filter(|&d| d.is_finite() && d > 0.0)
                    } else {
                        None
                    },
                    byte_range: None,
                })
                .collect();
            return Ok(Some(SegmentTable::from_fragments(
                fragments,
                &self.job.segments,
                None,
            )));
        }

        if has_m3u8_source {
            return match Box::pin(self.resolve_m3u8_fragments(true)).await? {
                ManifestResolve::Fragments(fragments) => Ok(Some(SegmentTable::from_fragments(
                    fragments,
                    &self.job.segments,
                    None,
                ))),
                ManifestResolve::FailedAlready | ManifestResolve::Unavailable => Ok(None),
            };
        }

        let pat = TsSegmentPattern::parse(&self.job.url)
            .or_else(|| TsSegmentPattern::parse(&self.job.original_url))
            .ok_or_else(|| {
                DownloadError::Io("expected an HLS playlist or sequential segment pattern".into())
            })?;
        let completed_prefix = self
            .job
            .segments
            .iter()
            .filter(|s| {
                let l = s.end.saturating_sub(s.start) + 1;
                s.end >= s.start && s.done >= l && s.done > 0
            })
            .count();
        let fragments = (0..=completed_prefix)
            .map(|i| HlsFragment {
                url: pat.url_for_index(pat.start_index.saturating_add(i as u64)),
                duration_secs: None,
                byte_range: None,
            })
            .collect();
        Ok(Some(SegmentTable::from_fragments(
            fragments,
            &self.job.segments,
            Some(pat),
        )))
    }

    /// One pass: settle the source, then stream from the committed offset until the body ends or
    /// a command interrupts it. Returns `Ok(true)` only on engine shutdown.
    pub(super) async fn download_once(&mut self) -> Result<bool, DownloadError> {
        if self.is_hls_job() {
            self.ensure_part().await?;
            let Some(table) = Box::pin(self.prepare_hls_table()).await? else {
                return Ok(false);
            };
            if table.is_complete() {
                self.publish_final().await?;
                return Ok(false);
            }
            self.update_hls_telemetry(&table);
            self.publish();
            return self.transfer_pass_with_table(table, None, 0, 0).await;
        }
        // No preflight probe before a resume: every resume is judged by the answer to its own ranged
        // request. A job that arrived with nothing to go on probes first (ADR-0040), and so does
        // the one state that cannot be asked piece by piece: a plan that never learned its total.
        let offset = self.downloaded();
        let unplannable_resume =
            offset > 0 && self.job.total_len.is_none() && self.job.segments.len() > 1;
        let probes_first = (!self.trusted_source && offset == 0) || unplannable_resume;
        if probes_first && !self.validate_identity().await? {
            return Ok(false);
        }
        self.ensure_part().await?;
        if self.is_complete() {
            self.publish_final().await?;
            return Ok(false);
        }

        let offset = self.downloaded();
        // A stored split plan is resumed by asking each piece for its own range. One open-ended
        // request from the sum of the done bytes would start in the middle of a hole whenever the
        // plan has more than one segment. A single prefix is instead carried by the live request,
        // so the first body is never asked for twice (ADR-0058).
        let single_prefix = Self::single_prefix(&self.job.segments, offset);
        let resume_plan = offset > 0 && self.job.total_len.is_some() && !single_prefix;

        // The pass's first request. A piece-by-piece resume opens its first incomplete piece — a
        // request the plan would make anyway — and that reply is its identity check, so the check
        // still costs nothing (ADR-0066). A single prefix asks from its committed offset, and a
        // fresh transfer asks with no range at all. `bytes=0-` belongs to a deliberate full restart,
        // which we do not send here.
        let (range, live_offset, request_start) = if resume_plan {
            let (seg_start, from, _end) = self
                .first_incomplete_piece()
                .ok_or_else(|| DownloadError::Io("the plan has no incomplete piece".into()))?;
            // Re-request the bytes just before the resume point and compare them before writing.
            // Within this piece only: a fresh piece has no stored tail of its own.
            let overlap = crate::SEAM_CHECK_BYTES.min(from.saturating_sub(seg_start));
            let request_start = from - overlap;
            // Slot 0 on a resume is open-ended (`Range: bytes=offset-`) so it can absorb
            // any refused child connection without a new request (ADR-0080).
            (Some(format!("bytes={request_start}-")), from, request_start)
        } else if offset > 0 {
            let overlap = crate::SEAM_CHECK_BYTES.min(offset);
            let request_start = offset - overlap;
            (
                Some(format!("bytes={request_start}-")),
                offset,
                request_start,
            )
        } else {
            (None, 0u64, 0u64)
        };

        let url = Url::parse(&self.job.url).map_err(|e| DownloadError::Network(e.to_string()))?;
        self.job.connections = vec![ConnectionTelemetry {
            id: 1,
            downloaded: offset,
            state: ConnectionState::Connecting,
        }];
        if !resume_plan {
            // The single request that is about to open is the whole remainder; a plan's pieces
            // are marked active by the transfer loop as it spawns them.
            if let Some(s) = self.job.segments.first_mut() {
                s.state = SegState::Active(0);
            }
        }
        self.publish();

        let mut outcome = self
            .engine
            .send_following_main(
                &url,
                range.as_deref(),
                &self.headers,
                self.job.post_data.as_deref(),
                self.job.post_content_type.as_deref(),
                self.job.origin_page.as_deref(),
            )
            .await?;
        let mut used_original_fallback = false;

        let primary_status = outcome.response.status();
        let primary_is_empty_416 = primary_status == StatusCode::RANGE_NOT_SATISFIABLE
            && offset == 0
            && outcome
                .response
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_unsatisfied_total)
                == Some(0);
        let primary_is_refreshable = !primary_is_empty_416
            && (primary_status == StatusCode::UNAUTHORIZED
                || primary_status == StatusCode::FORBIDDEN
                || primary_status == StatusCode::GONE
                || ((primary_status == StatusCode::NOT_FOUND
                    || primary_status == StatusCode::RANGE_NOT_SATISFIABLE)
                    && self.downloaded() > 0));
        let primary_is_html = (primary_status.is_success()
            || primary_status == StatusCode::PARTIAL_CONTENT)
            && self.is_html_for_non_html_target(
                outcome
                    .response
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok()),
                outcome
                    .response
                    .headers()
                    .get(reqwest::header::CONTENT_DISPOSITION)
                    .and_then(|v| v.to_str().ok()),
            );

        if (primary_is_refreshable || primary_is_html)
            && let Some(fb_in) = self.original_url_fallback_inputs()
            && let Ok(fb) = self
                .engine
                .send_following_main(
                    &fb_in.url,
                    range.as_deref(),
                    &fb_in.headers,
                    fb_in.post_data.as_deref(),
                    fb_in.post_content_type.as_deref(),
                    self.job.origin_page.as_deref(),
                )
                .await
        {
            let fb_status = fb.response.status();
            let fb_is_html = self.is_html_for_non_html_target(
                fb.response
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok()),
                fb.response
                    .headers()
                    .get(reqwest::header::CONTENT_DISPOSITION)
                    .and_then(|v| v.to_str().ok()),
            );
            if (fb_status.is_success() || fb_status == StatusCode::PARTIAL_CONTENT) && !fb_is_html {
                outcome = fb;
                used_original_fallback = true;
            }
        }

        let response = outcome.response;
        let final_url = outcome.final_url;
        let chain_headers = outcome.headers;
        let post_downgraded = outcome.post_downgraded;
        if response.status() == StatusCode::RANGE_NOT_SATISFIABLE && offset == 0 {
            // Open-ended bytes=0- against a zero-byte resource yields `bytes */0`.
            let empty = response
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_unsatisfied_total);
            if empty == Some(0) {
                self.adopt_declared_total(0).await?;
                self.persist_adopted_total()?;
                self.publish_final().await?;
                return Ok(false);
            }
        }
        if !(response.status().is_success() || response.status() == StatusCode::PARTIAL_CONTENT) {
            if let Some(c) = self.job.connections.first_mut() {
                c.state = ConnectionState::Disconnected;
            }
            let status = response.status();
            let is_refreshable = status == StatusCode::UNAUTHORIZED
                || status == StatusCode::FORBIDDEN
                || status == StatusCode::GONE
                || ((status == StatusCode::NOT_FOUND
                    || status == StatusCode::RANGE_NOT_SATISFIABLE)
                    && self.downloaded() > 0);
            if is_refreshable {
                let _ = self.fsync_checkpoint().await;
                let err = DownloadError::NeedsRefresh(status.as_u16());
                self.set_state(
                    JobState::Failed(FailKind::SourceChanged),
                    Some(err.to_string()),
                );
                self.publish();
                self.finish_all(Err(err));
                return Ok(false);
            }
            return Err(classify_status(status));
        }

        // A login page or an error page is never the file, even when it arrives with a 200 and
        // a plausible length. The browser already asked for this link; a second request that
        // lands on the site's sign-in page indicates an expired link, and writing that page as the
        // user's archive would publish junk.
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok());
        let content_disposition = response
            .headers()
            .get(reqwest::header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok());
        if self.is_html_for_non_html_target(content_type, content_disposition) {
            if self.downloaded() > 0 {
                let _ = self.fsync_checkpoint().await;
            }
            // A web page is not the file. The owner's ruling (ADR-0071 decision 5): no
            // save-as-html offer — the attempt fails with a sentence and the bytes are kept, so a
            // later resume starts again from where this one stopped.
            self.fail(DownloadError::NotTheFile(
                "The server sent a web page instead of the file. The address may have expired, or the site wants a sign-in.".into(),
            ))
            .await;
            return Ok(false);
        }

        self.persist_followed_context(
            &final_url,
            chain_headers,
            post_downgraded,
            used_original_fallback,
        );

        if range.is_some() && response.status() == StatusCode::OK && offset > 0 {
            // Range ignored on a resume (R8): the body starts at byte 0. Do not throw the bytes
            // away: ask first, and only a Yes restarts. Keep the checkpoint and wait for the answer
            // (ADR-0059).
            let _ = self.fsync_checkpoint().await;
            self.job.accepts_ranges = Some(false);
            self.job.state_detail = Some(crate::RESTART_DETAIL_RESUME_UNSUPPORTED.into());
            self.set_state(JobState::NeedsRestart, self.job.state_detail.clone());
            self.publish();
            return Ok(false);
        }

        // The answer to a resume is also its identity check: no separate request was sent, so the
        // validators and the declared total are read here (G2, ADR-0064/ADR-0066).
        if offset > 0 && !self.judge_resume_answer(&response).await? {
            return Ok(false);
        }

        // A job created from the dialog's thin facts starts with no size. The transfer's own
        // response is where the size and range support come from; adopting them here is what
        // lets the dialog show the size and a later resume pick up where this pass stops (P-37).
        self.learn_source_from_response(&response).await?;

        // One transfer loop for every shape (ADR-0058): a known total with or without range
        // support, a first response that proves ranges (the ramp), a resumed prefix, a resumed
        // plan whose first piece is this response, and a body whose total is not known until it
        // ends. The response opened here is never re-requested, and every other connection grows
        // from it under the one ramp gate (ADR-0082).
        self.transfer_pass(response, live_offset, request_start)
            .await
    }

    /// The piece a piece-by-piece resume opens first: the lowest-start segment that still owes
    /// bytes, as `(segment_start, from, end)` — `from` is where its committed prefix ends, so the
    /// request it makes is the one the transfer would have made (ADR-0066).
    fn first_incomplete_piece(&self) -> Option<(u64, u64, u64)> {
        self.job
            .segments
            .iter()
            .filter(|s| s.start.saturating_add(s.done) <= s.end)
            .min_by_key(|s| s.start)
            .map(|s| (s.start, s.start.saturating_add(s.done), s.end))
    }

    /// Judges the answer to a resume: it is the identity check, read from the reply that carries
    /// the bytes, so the resume costs no request of its own. A changed `Last-Modified` asks the
    /// from-the-beginning question once per run (ADR-0070); a smaller total asks for a refresh; a
    /// changed ETag on a same-size or growing reply does not fail (ADR-0137); a total above the
    /// plan is adopted (ADR-0065).
    async fn judge_resume_answer(
        &mut self,
        response: &reqwest::Response,
    ) -> Result<bool, DownloadError> {
        let last_modified = response
            .headers()
            .get(reqwest::header::LAST_MODIFIED)
            .and_then(|v| v.to_str().ok());
        // Compare every reply, skip URLs with a query string, learn the value when the job has
        // none, and ask at most once per run.
        let last_modified_changed = !self.job.url.contains('?')
            && self.job.last_modified.is_some()
            && last_modified.is_some_and(|v| self.job.last_modified.as_deref() != Some(v));
        if last_modified_changed && !self.source_change_asked {
            self.source_change_asked = true;
            let _ = self.fsync_checkpoint().await;
            let detail = crate::RESTART_DETAIL_LAST_MODIFIED.to_string();
            self.set_state(JobState::NeedsRestart, Some(detail));
            self.publish();
            return Ok(false);
        }
        if self.job.last_modified.is_none()
            && !self.job.url.contains('?')
            && let Some(value) = last_modified
        {
            self.job.last_modified = Some(value.to_string());
        }
        let declared = response
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(content_range_total);
        let smaller = matches!(
            (declared, self.job.total_len),
            (Some(declared), Some(recorded)) if declared < recorded
        );
        if smaller {
            let _ = self.fsync_checkpoint().await;
            let err = DownloadError::NeedsRefresh(0);
            self.job.state_detail =
                Some("the file is smaller than the recorded size; refresh required".into());
            self.set_state(
                JobState::Failed(FailKind::SourceChanged),
                self.job.state_detail.clone(),
            );
            self.publish();
            self.finish_all(Err(err));
            return Ok(false);
        }
        if let (Some(declared), Some(recorded)) = (declared, self.job.total_len)
            && declared > recorded
        {
            // The file grew after the checkpoint: adopt the new end so this pass fetches the tail
            // instead of publishing the old length as Complete (G3). One prefix stays one piece;
            // a plan gains one tail piece and keeps every piece it already has (ADR-0065).
            if self.job.segments.len() <= 1 {
                self.adopt_declared_total(declared).await?;
            } else {
                self.job
                    .segments
                    .push(crate::store::StoredSegment::from_row(
                        recorded,
                        declared - 1,
                        0,
                    ));
                self.job.total_len = Some(declared);
            }
            self.persist_adopted_total()?;
            self.publish();
        }
        Ok(true)
    }

    /// A dialog-time job has no probe result, so its first response is the only place its size and
    /// range support come from. Adopting them keeps the dialog's size label honest, lets a resume
    /// continue instead of restarting, and leaves the row complete after a restart (P-37).
    async fn learn_source_from_response(
        &mut self,
        response: &reqwest::Response,
    ) -> Result<(), DownloadError> {
        let status = response.status();
        // Store the first reply's Last-Modified and compare every later one (ADR-0070).
        // A job that arrived without one learns it here; one that has it keeps it, so a later
        // change can be seen.
        if self.job.last_modified.is_none()
            && let Some(lm) = response
                .headers()
                .get(reqwest::header::LAST_MODIFIED)
                .and_then(|v| v.to_str().ok())
        {
            self.job.last_modified = Some(lm.to_string());
        }
        let content_length = response
            .headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok());
        let content_range = response
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok());
        let transfer_encoding = response
            .headers()
            .get(reqwest::header::TRANSFER_ENCODING)
            .and_then(|v| v.to_str().ok());
        let content_encoding = response
            .headers()
            .get(reqwest::header::CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok());
        let declared_total = if status == StatusCode::PARTIAL_CONTENT {
            content_range.and_then(content_range_total)
        } else {
            content_length.and_then(|v| v.trim().parse::<u64>().ok())
        };
        // A browser handoff may carry a size hint learned from an encoded response (for example
        // the gzip Content-Length), while the transfer itself asks for identity bytes. Before any
        // body is written, the transfer's declared total is authoritative: adopt it even when it
        // disagrees with the hint. With bytes on disk the mismatch is identity evidence, not a
        // correction, and is left to validation/refresh.
        let starts_at_zero = status != StatusCode::PARTIAL_CONTENT
            || content_range.and_then(parse_content_range_start) == Some(0);
        let ranges = status == StatusCode::PARTIAL_CONTENT
            || response
                .headers()
                .get(reqwest::header::ACCEPT_RANGES)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("bytes"));

        // The size gap has been hard to see from the outside: a job that started with thin facts
        // must either adopt this response's length or keep `(unknown)`. One line per response is
        // enough to tell which happened without logging any header or body content.
        tracing::debug!(
            status = status.as_u16(),
            http_version = ?response.version(),
            content_length,
            content_range,
            transfer_encoding,
            content_encoding,
            declared_total = ?declared_total,
            total = ?self.job.total_len,
            ranges,
            "transfer response source facts"
        );

        let mut changed = false;
        if let Some(total) = declared_total {
            let previous = self.job.total_len;
            let stale_unverified = self.downloaded() == 0
                && starts_at_zero
                && previous.is_some_and(|recorded| recorded != total);
            if previous.is_none() || stale_unverified {
                if previous.is_some() {
                    tracing::info!(
                        job_id = %self.job.id,
                        previous = ?previous,
                        corrected = total,
                        "corrected a stale size hint from the first transfer response"
                    );
                }
                self.adopt_declared_total(total).await?;
                changed = true;
            }
        }
        if ranges && self.job.accepts_ranges != Some(true) {
            self.job.accepts_ranges = Some(true);
            changed = true;
        }

        // Late-name check: a job that started under a placeholder or URL-derived name learns the
        // server's suggested name from this response. The name is not applied here; the download
        // window prompts the user, and Yes sends an adopt. Bytes already written remain valid because
        // the final name is only applied during assembly.
        let mut name_question = false;
        if let Some(server_name) = response
            .headers()
            .get(CONTENT_DISPOSITION)
            .and_then(|value| value.to_str().ok())
            .and_then(crate::filename::server_filename)
        {
            if self.job.file_name.to_lowercase() == server_name.to_lowercase() {
                // The chosen name already is the server's; a previous pass's question is stale.
                self.server_file_name = None;
            } else if self.server_file_name.as_deref() != Some(server_name.as_str()) {
                self.server_file_name = Some(server_name);
                name_question = true;
            }
        }

        if changed {
            self.persist_adopted_total()?;
        }
        if name_question {
            self.publish();
        }
        Ok(())
    }
}

/// `bytes 100-199/5000` -> `5000`. A `*` total (server does not know) is `None`.
pub(super) fn content_range_total(value: &str) -> Option<u64> {
    let (unit, rest) = value.split_once(' ')?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (_, total) = rest.trim().split_once('/')?;
    total.trim().parse::<u64>().ok().filter(|total| *total > 0)
}
