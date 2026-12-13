//! Source identity validation, URL refresh, and byte-window content sampling.

use reqwest::StatusCode;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use url::Url;

use crate::{DownloadError, FailKind, JobState, RefreshRequest};

use super::{Actor, now, sanitize_host};

pub(super) struct FallbackInputs {
    pub url: Url,
    pub headers: Vec<(String, String)>,
    pub post_data: Option<String>,
    pub post_content_type: Option<String>,
}

struct FallbackProbe {
    probe: crate::Probe,
    orig_url: Url,
    orig_headers: Vec<(String, String)>,
    downgraded: bool,
}

impl Actor {
    pub(super) fn promote_post_downgrade(&mut self) {
        if self.job.prior_post_data.is_none() {
            self.job.prior_post_data = self.job.post_data.take();
            self.job.prior_post_content_type = self.job.post_content_type.take();
        } else {
            self.job.post_data = None;
            self.job.post_content_type = None;
        }
    }

    pub(super) fn original_url_fallback_inputs(&self) -> Option<FallbackInputs> {
        if self.job.original_url.is_empty() || self.job.original_url == self.job.url {
            return None;
        }
        let url = Url::parse(&self.job.original_url).ok()?;
        let headers = if self.job.prior_headers.is_empty() {
            self.headers.clone()
        } else {
            self.job.prior_headers.clone()
        };
        let (post_data, post_content_type) = if self.job.prior_post_data.is_some() {
            (
                self.job.prior_post_data.clone(),
                self.job.prior_post_content_type.clone(),
            )
        } else {
            (
                self.job.post_data.clone(),
                self.job.post_content_type.clone(),
            )
        };
        Some(FallbackInputs {
            url,
            headers,
            post_data,
            post_content_type,
        })
    }

    pub(super) fn persist_followed_context(
        &mut self,
        final_url: &Url,
        next_headers: Vec<(String, String)>,
        post_downgraded: bool,
        from_original_fallback: bool,
    ) {
        let url_changed = final_url.as_str() != self.job.url;
        if self.job.prior_headers.is_empty()
            && !from_original_fallback
            && url_changed
            && self.job.url == self.job.original_url
        {
            self.job.prior_headers = self.headers.clone();
        }
        if post_downgraded {
            self.promote_post_downgrade();
        } else if from_original_fallback
            && self.job.post_data.is_none()
            && self.job.prior_post_data.is_some()
        {
            // Restored original_url kept POST active without a 301..=303 downgrade, so future
            // child range workers against `final_url` must also replay the POST body.
            self.job.post_data = self.job.prior_post_data.clone();
            self.job.post_content_type = self.job.prior_post_content_type.clone();
        }
        let headers_changed = next_headers != self.headers;
        if url_changed || headers_changed || post_downgraded || from_original_fallback {
            self.job.url = final_url.to_string();
            self.headers = next_headers;
            self.job.headers = self.headers.clone();
            let _ = self
                .store
                .update_url(&self.job.id, &self.job.url, &self.headers);
            let _ = self
                .store
                .save_request_context(&self.job.id, self.job.request_context());
        }
    }

    async fn try_original_url_probe(&mut self) -> Option<FallbackProbe> {
        let fb_in = self.original_url_fallback_inputs()?;
        let (probe, downgraded) = self
            .engine
            .probe_for_job(
                fb_in.url.clone(),
                &fb_in.headers,
                fb_in.post_data.as_deref(),
                fb_in.post_content_type.as_deref(),
                self.job.origin_page.as_deref(),
            )
            .await
            .ok()?;
        if self.downloaded() > 0
            && self.is_html_for_non_html_target(
                probe.content_type.as_deref(),
                probe.content_disposition.as_deref(),
            )
        {
            return None;
        }
        Some(FallbackProbe {
            probe,
            orig_url: fb_in.url,
            orig_headers: fb_in.headers,
            downgraded,
        })
    }

    fn adopt_fallback_probe(&mut self, fb: FallbackProbe) -> crate::Probe {
        let hop_status = if fb.downgraded {
            StatusCode::FOUND
        } else {
            StatusCode::TEMPORARY_REDIRECT
        };
        let next_headers = crate::engine::headers_for_hop(
            &fb.orig_headers,
            &fb.orig_url,
            &fb.probe.url,
            hop_status,
        );
        self.persist_followed_context(&fb.probe.url, next_headers, fb.downgraded, true);
        fb.probe
    }

    /// Compares the live resource with the stored identity. Returns `false` when the source
    /// changed; the attempt ends stopped with a source result and the part file is kept, so a
    /// resume retries and a refresh can apply a new address (ADR-0071).
    pub(super) async fn validate_identity(&mut self) -> Result<bool, DownloadError> {
        let url = Url::parse(&self.job.url).map_err(|e| DownloadError::Network(e.to_string()))?;
        let probe = match self
            .engine
            .probe_for_job(
                url.clone(),
                &self.headers,
                self.job.post_data.as_deref(),
                self.job.post_content_type.as_deref(),
                self.job.origin_page.as_deref(),
            )
            .await
        {
            Ok((p, downgraded)) => {
                if self.downloaded() > 0
                    && self.is_html_for_non_html_target(
                        p.content_type.as_deref(),
                        p.content_disposition.as_deref(),
                    )
                {
                    if let Some(fb) = self.try_original_url_probe().await {
                        self.adopt_fallback_probe(fb)
                    } else {
                        let _ = self.fsync_checkpoint().await;
                        self.job.state_detail = Some(
                            "The web site sent a web page instead of a file when Anchor requested this file a second time. Probably this site uses temporary links and does not allow requesting the same address twice.".into(),
                        );
                        self.set_state(
                            JobState::Failed(FailKind::SourceChanged),
                            self.job.state_detail.clone(),
                        );
                        self.publish();
                        self.finish_all(Err(DownloadError::NeedsRefresh(0)));
                        return Ok(false);
                    }
                } else {
                    if downgraded || p.url != url {
                        let hop_status = if downgraded {
                            StatusCode::FOUND
                        } else {
                            StatusCode::TEMPORARY_REDIRECT
                        };
                        let next_headers =
                            crate::engine::headers_for_hop(&self.headers, &url, &p.url, hop_status);
                        self.persist_followed_context(&p.url, next_headers, downgraded, false);
                    }
                    p
                }
            }
            Err(e) => {
                let refreshable = matches!(
                    e,
                    DownloadError::NeedsRefresh(_)
                        | DownloadError::Http(401)
                        | DownloadError::Http(403)
                        | DownloadError::Http(410)
                ) || (self.downloaded() > 0
                    && matches!(e, DownloadError::Http(404) | DownloadError::Http(416)));
                if !refreshable {
                    return Err(e);
                }
                if let Some(fb) = self.try_original_url_probe().await {
                    self.adopt_fallback_probe(fb)
                } else {
                    match e {
                        DownloadError::NeedsRefresh(_) => {
                            let _ = self.fsync_checkpoint().await;
                            self.set_state(
                                JobState::Failed(FailKind::SourceChanged),
                                Some(e.to_string()),
                            );
                            self.publish();
                            self.finish_all(Err(e));
                            return Ok(false);
                        }
                        DownloadError::Http(code) if code == 401 || code == 403 || code == 410 => {
                            let _ = self.fsync_checkpoint().await;
                            let err = DownloadError::NeedsRefresh(code);
                            self.set_state(
                                JobState::Failed(FailKind::SourceChanged),
                                Some(err.to_string()),
                            );
                            self.publish();
                            self.finish_all(Err(err));
                            return Ok(false);
                        }
                        DownloadError::Http(404) if self.downloaded() > 0 => {
                            let _ = self.fsync_checkpoint().await;
                            let err = DownloadError::NeedsRefresh(404);
                            self.set_state(
                                JobState::Failed(FailKind::SourceChanged),
                                Some("HTTP 404: mid-job address expired".into()),
                            );
                            self.publish();
                            self.finish_all(Err(err));
                            return Ok(false);
                        }
                        DownloadError::Http(416) if self.downloaded() > 0 => {
                            let _ = self.fsync_checkpoint().await;
                            let err = DownloadError::NeedsRefresh(416);
                            self.set_state(
                                JobState::Failed(FailKind::SourceChanged),
                                Some("range invalid".into()),
                            );
                            self.publish();
                            self.finish_all(Err(err));
                            return Ok(false);
                        }
                        other => return Err(other),
                    }
                }
            }
        };
        // Prompt to restart on a changed Last-Modified for a job that already has bytes, once per
        // run. The reply path asks the same question (job/pass.rs::judge_resume_answer); this
        // probe is only used by the one resume shape that cannot be judged piece by piece (a plan
        // with no total), where the job already has bytes (unlike the HTTP path, which does not
        // require a recorded size). A job with no bytes has nothing to restart, so it learns the
        // value instead.
        let last_modified_changed = self.downloaded() > 0
            && self.job.last_modified.is_some()
            && probe.last_modified.is_some()
            && self.job.last_modified != probe.last_modified;
        if last_modified_changed && !self.source_change_asked {
            self.source_change_asked = true;
            let _ = self.fsync_checkpoint().await;
            self.job.state_detail = Some(crate::RESTART_DETAIL_LAST_MODIFIED.into());
            self.set_state(JobState::NeedsRestart, self.job.state_detail.clone());
            self.publish();
            // Wait for the answer exactly as the 200-ignores-Range path does; no joiners finish.
            return Ok(false);
        }
        // A size the job never recorded is not a change: the source declaring it is how a thin
        // handoff (or a chunked first response) finally learns it (I5, P-37). A smaller declared
        // total stays a change (ADR-0137); a changed ETag on a same-size resource does not fail,
        // and a larger total is handled on the reply path (ADR-0065).
        let learn_total = match (probe.total, self.job.total_len) {
            (Some(total), None) if total >= self.downloaded() => Some(total),
            _ => None,
        };
        let smaller = matches!(
            (probe.total, self.job.total_len),
            (Some(declared), Some(recorded)) if declared < recorded
        ) || (probe.total != self.job.total_len
            && learn_total.is_none()
            && self.job.total_len.is_none());
        if smaller {
            self.job.state_detail = Some("source changed; refresh required".into());
            self.set_state(
                JobState::Failed(FailKind::SourceChanged),
                self.job.state_detail.clone(),
            );
            self.publish();
            self.finish_all(Err(DownloadError::NeedsRefresh(0)));
            return Ok(false);
        }
        // A missing `Accept-Ranges` is not evidence about the server: only a reply that proves
        // ranges sets the fact, and a refusal clears it for the rest of the running job. Nothing
        // about "no ranges" is persisted.
        self.job.accepts_ranges = probe.ranges_honoured.then_some(true);
        if let Some(total) = learn_total {
            // Ranges matter only when there are bytes to keep; without them the stream path
            // restarts from zero and learns the size from the transfer instead.
            if self.downloaded() == 0 || probe.ranges_honoured {
                self.adopt_declared_total(total).await?;
                self.persist_adopted_total()?;
                self.publish();
            }
        }
        Ok(true)
    }

    /// A reply that is a page, not the file. The disposition comes first: an explicit
    /// `attachment` is the server saying "save this", so a `text/html` transport label on top of
    /// it is a mislabeled file, not browsing. A stricter reader here refused a ZIP that the
    /// browser saved (ADR-0140).
    pub(super) fn is_html_for_non_html_target(
        &self,
        content_type: Option<&str>,
        content_disposition: Option<&str>,
    ) -> bool {
        if crate::filename::is_attachment(content_disposition) {
            return false;
        }
        let Some(ct) = content_type else {
            return false;
        };
        let mime = ct.split(';').next().unwrap_or("").trim();
        if !mime.eq_ignore_ascii_case("text/html") {
            return false;
        }
        let lower = self.job.file_name.to_ascii_lowercase();
        !lower.ends_with(".html") && !lower.ends_with(".htm")
    }

    pub(super) async fn apply_refresh(&mut self, req: RefreshRequest) -> Result<(), DownloadError> {
        let new_url = Url::parse(&req.url).map_err(|e| DownloadError::Network(e.to_string()))?;
        let mut effective_headers: Vec<(String, String)> = self
            .headers
            .iter()
            .filter(|(k, _)| !req.headers.iter().any(|(rk, _)| rk.eq_ignore_ascii_case(k)))
            .cloned()
            .collect();
        effective_headers.extend(req.headers.clone());

        let probe = match self.engine.probe(new_url, &effective_headers).await {
            Ok(p) => p,
            Err(DownloadError::NeedsRefresh(code)) => return Err(DownloadError::Http(code)),
            Err(e) => return Err(e),
        };

        if self.downloaded() > 0
            && self.is_html_for_non_html_target(
                probe.content_type.as_deref(),
                probe.content_disposition.as_deref(),
            )
        {
            return Err(DownloadError::RefreshRejected(
                "The web site sent a web page instead of a file".into(),
            ));
        }

        // 1. Length validation (U2). A job that never recorded a size (thin handoff facts, or
        // a response that declared nothing) can learn it here: the declared total is the only
        // evidence it has, and the bytes on disk bound what it may claim.
        let adopt_total = match (probe.total, self.job.total_len) {
            (Some(total), None) if total >= self.downloaded() => Some(total),
            (declared, recorded) if declared == recorded => None,
            _ => return Err(DownloadError::RefreshRejected("size mismatch".into())),
        };

        // 2. Range capability validation (U10)
        if (self.downloaded() > 0 || self.job.segments.len() > 1) && !probe.ranges_honoured {
            return Err(DownloadError::RefreshRejected(
                "server ignores ranges".into(),
            ));
        }

        // 3. Content sampling against disk (U3, U3b, U9)
        if self.downloaded() > 0 && !req.force {
            self.verify_samples(&probe.url, &effective_headers).await?;
        }

        // 4. ETag hint / warning (U4)
        if self.job.etag.is_some() && probe.etag.is_some() && self.job.etag != probe.etag {
            self.job.state_detail = Some(format!(
                "warning: ETag changed from {:?} to {:?}",
                self.job.etag.as_deref().unwrap_or(""),
                probe.etag.as_deref().unwrap_or("")
            ));
        }

        // 5. Atomic application
        // Only a proven range reply records the fact; a missing `Accept-Ranges` proves nothing, so
        // the resumed pass re-tries from its offset and reacts to the answer (ADR-0053).
        self.job.accepts_ranges = probe.ranges_honoured.then_some(true);
        if let Some(total) = adopt_total {
            // Disk before database: adoption may grow the part file, and a full volume must
            // leave the job exactly as it was (same URL, no size) so the bytes survive.
            self.adopt_declared_total(total).await?;
            self.persist_adopted_total()?;
        }
        let sanitized_host = sanitize_host(&probe.url);
        self.job.url = probe.url.to_string();
        if probe.etag.is_some() {
            self.job.etag = probe.etag;
        }
        if probe.last_modified.is_some() {
            self.job.last_modified = probe.last_modified;
        }
        // Clear stale active POST payload once the user supplies a fresh address; `prior_post_data`
        // remains intact so `original_url` fallback can still replay the original submission.
        self.job.post_data = None;
        self.job.post_content_type = None;
        self.headers = effective_headers;
        self.job.headers = self.headers.clone();
        self.store
            .update_url(&self.job.id, &self.job.url, &self.headers)?;
        self.store
            .save_request_context(&self.job.id, self.job.request_context())?;
        self.store.insert_source_history(
            &self.job.id,
            now(),
            &sanitized_host,
            Some("address refreshed"),
        )?;

        // A successful refresh is an explicit user action that has just supplied a working
        // address, so a stopped job goes back to work from its bytes (ADR-0071 decision 6). The
        // exact failure kind is not needed — and is not round-tripped across a restart — so any
        // stopped failure qualifies. A paused job stays paused.
        if matches!(self.job.state, JobState::Failed(_)) {
            self.set_state(JobState::Downloading, self.job.state_detail.clone());
        }
        self.publish();
        Ok(())
    }

    async fn verify_samples(
        &self,
        url: &Url,
        headers: &[(String, String)],
    ) -> Result<(), DownloadError> {
        let total_downloaded = self.downloaded();
        if total_downloaded == 0 {
            return Ok(());
        }

        let mut sample_windows: Vec<(u64, u64)> = Vec::new();

        // Window 1: start of the first written segment
        let first_seg = self.job.segments.iter().find(|s| s.done > 0);
        if let Some(s) = first_seg {
            let len = s.done.min(64 * 1024);
            sample_windows.push((s.start, len));
        }

        // Window 2: tail of largest completed run
        let largest_seg = self
            .job
            .segments
            .iter()
            .filter(|s| s.done > 0)
            .max_by_key(|s| s.done);
        if let Some(s) = largest_seg {
            let len = s.done.min(64 * 1024);
            let start = s.start + s.done - len;
            sample_windows.push((start, len));

            // Window 3: midpoint of largest run
            if s.done > 128 * 1024 {
                let mid_len = (s.done / 2).min(64 * 1024);
                let mid_start = s.start + (s.done / 4);
                sample_windows.push((mid_start, mid_len));
            }
        }

        sample_windows.sort_unstable();
        sample_windows.dedup();

        let mut file = tokio::fs::File::open(&self.job.part_path)
            .await
            .map_err(|e| DownloadError::Io(e.to_string()))?;

        for (start, len) in sample_windows {
            if len == 0 {
                continue;
            }
            file.seek(std::io::SeekFrom::Start(start))
                .await
                .map_err(|e| DownloadError::Io(e.to_string()))?;
            let mut disk_buf = vec![0u8; len as usize];
            file.read_exact(&mut disk_buf)
                .await
                .map_err(|e| DownloadError::Io(e.to_string()))?;

            let range_hdr = format!("bytes={}-{}", start, start + len - 1);
            let response = self.engine.send(url, Some(&range_hdr), headers).await?;
            let status = response.status();
            if status != StatusCode::PARTIAL_CONTENT {
                // Name what actually answered. "The server cannot resume" is a conclusion the
                // status alone does not support: a block page, a redirect and a spent link all
                // reach this branch, and the owner's log is where the difference is read.
                let content_type = response
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or("none");
                return Err(DownloadError::RefreshRejected(format!(
                    "sampling range not honoured for bytes={start}-{end} \
                     (server answered HTTP {status}, content-type: {content_type})",
                    end = start + len - 1,
                )));
            }
            let remote_bytes = response
                .bytes()
                .await
                .map_err(DownloadError::from_reqwest)?;
            if remote_bytes.as_ref() != &disk_buf[..] {
                return Err(DownloadError::RefreshRejected("content mismatch".into()));
            }
        }

        Ok(())
    }
}
