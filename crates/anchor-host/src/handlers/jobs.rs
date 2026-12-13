//! Job actions: add, pause/resume/cancel, remove, refresh, speed limit, list and detail.
//!
//! Each function is one arm of the old `process_request` match, moved here verbatim; the
//! dispatch table in `super` calls them.

use std::collections::HashMap;
use std::path::PathBuf;

use anchor_core::{DownloadRequest, FailKind, JobSnapshot, JobState};
use anchor_proto::{ConnectionDto, JobSummaryDto, Response, ResponseData, SegmentDto};

use super::Dispatch;
use super::settings::persisted_default_dir;
use crate::{HostConfig, redact_url};

/// The `Action::AddJob` payload, so `add_job` takes two arguments instead of eight; the
/// fields borrow straight from the request.
pub(crate) struct NewJob<'a> {
    pub(crate) url: &'a str,
    pub(crate) dest_dir: &'a Option<String>,
    pub(crate) file_name: &'a Option<String>,
    pub(crate) headers: &'a Option<HashMap<String, String>>,
    pub(crate) cookies: &'a Option<String>,
    pub(crate) origin_page: &'a Option<String>,
    pub(crate) checksum: &'a Option<(String, String)>,
    pub(crate) paused: &'a Option<bool>,
    pub(crate) exists_policy: &'a Option<String>,
    /// The add dialog's probe answer, when it has one.
    pub(crate) facts: Option<&'a anchor_proto::ProbeResultDto>,
    /// The open dialog's write budget while it is still on screen (P-37).
    pub(crate) dialog_cap: Option<u64>,
    /// Pre-resolved HLS media segment URLs supplied by the extension.
    pub(crate) segment_urls: Option<&'a [String]>,
    /// Per-segment `#EXTINF` durations (seconds) parallel to `segment_urls`.
    pub(crate) segment_durations: Option<&'a [f64]>,
    /// Serialized form body for a POST-initiated download, if applicable.
    pub(crate) post_data: Option<&'a str>,
    /// Content-Type of `post_data`.
    pub(crate) post_content_type: Option<&'a str>,
    /// Original POST body preserved across a 301/302/303 downgrade to GET.
    pub(crate) prior_post_data: Option<&'a str>,
    /// Content-Type of `prior_post_data`.
    pub(crate) prior_post_content_type: Option<&'a str>,
}

pub(crate) async fn add_job(d: &Dispatch<'_>, job: NewJob<'_>) -> Response {
    let Dispatch { id, engine, .. } = *d;
    let NewJob {
        url,
        dest_dir,
        file_name,
        headers,
        cookies,
        origin_page,
        checksum,
        paused,
        exists_policy,
        facts,
        dialog_cap,
        segment_urls,
        segment_durations,
        post_data,
        post_content_type,
        prior_post_data,
        prior_post_content_type,
    } = job;
    let clean_url = redact_url(url);
    let out_dir = match dest_dir {
        Some(d) if !d.trim().is_empty() => PathBuf::from(d),
        _ => match persisted_default_dir(engine).await {
            Some(dir) => PathBuf::from(dir),
            None => HostConfig::default_download_dir(),
        },
    };

    tracing::info!(
        "IPC AddJob: url='{clean_url}', dest='{}', file={:?}, paused={:?}",
        out_dir.display(),
        file_name,
        paused
    );

    let mut dl_req = DownloadRequest::new(url.to_string(), out_dir);
    if let Some(name) = file_name {
        if !name.trim().is_empty() {
            dl_req = dl_req.with_file_name(name.clone());
        }
    }
    if let Some(p) = paused {
        dl_req = dl_req.paused(*p);
    }
    if let Some(h) = headers {
        for (k, v) in h {
            if !k.eq_ignore_ascii_case("cookie") {
                dl_req = dl_req.with_header(k, v);
            }
        }
    }
    if let Some(c) = cookies {
        let trimmed = c.trim();
        if !trimmed.is_empty() {
            dl_req = dl_req.with_header("Cookie", trimmed);
        }
    }
    if let Some(page) = origin_page {
        dl_req = dl_req.with_origin_page(page.clone());
    }
    if let Some((algo, hex)) = checksum {
        dl_req = dl_req.with_checksum(algo.clone(), hex.clone());
    }
    // File-exists policy (ADR-0018): absent = the historical no-clobber bump.
    let policy = anchor_core::ExistsPolicy::from_wire(exists_policy.as_deref());
    if policy != anchor_core::ExistsPolicy::Auto {
        tracing::info!("IPC AddJob exists_policy: {}", policy.as_str());
        dl_req = dl_req.with_exists_policy(policy);
    }
    // The dialog's probe is the add's only look at the server: reusing it is what keeps a
    // single-use link alive.
    if let Some(f) = facts {
        match url::Url::parse(&f.final_url) {
            Ok(final_url) if f.error.is_none() => {
                dl_req = dl_req.with_probe(anchor_core::Probe {
                    url: final_url,
                    total: f.total_len,
                    ranges_honoured: f.ranges_honoured,
                    content_disposition: f.content_disposition.clone(),
                    content_type: f.content_type.clone(),
                    etag: f.etag.clone(),
                    last_modified: f.last_modified.clone(),
                });
            }
            _ => tracing::warn!("IPC AddJob facts ignored: unusable final_url"),
        }
    }
    // A job created by a dialog that is still on screen writes at full speed only to a point
    // (P-37); Start's adopt_job lifts the budget.
    if let Some(cap) = dialog_cap {
        dl_req = dl_req.with_dialog_cap(cap);
    }
    if let Some(urls) = segment_urls
        && !urls.is_empty()
    {
        dl_req = dl_req.with_segment_urls(urls.to_vec());
        if let Some(durations) = segment_durations
            && durations.len() == urls.len()
        {
            dl_req = dl_req.with_segment_durations(durations.to_vec());
        }
    }
    if let Some(body) = post_data {
        dl_req = dl_req.with_post_data(body, post_content_type.map(str::to_string));
    }
    if let Some(body) = prior_post_data {
        dl_req = dl_req.with_prior_post_data(body, prior_post_content_type.map(str::to_string));
    }

    match engine.enqueue(dl_req).await {
        Ok(handle) => {
            tracing::info!(
                "IPC AddJob succeeded: job_id={}, url='{clean_url}'",
                handle.id()
            );
            // The dialog that created the job at open (P-37) reads its name and size from this
            // row, so it does not need a second call before it can show them.
            let job = handle
                .snapshot()
                .await
                .ok()
                .map(|s| Box::new(dto_from_snapshot(s)));
            Response::ok(
                id,
                ResponseData::JobAdded {
                    job_id: handle.id().to_string(),
                    job,
                },
            )
        }
        Err(e) => {
            tracing::error!("IPC AddJob failed: url='{clean_url}', error='{e}'");
            Response::error(id, e.to_string())
        }
    }
}

/// `Action::AdoptJob`: the file-info dialog's Start, applied to the job it created at open
/// (P-37). The job keeps running; only the name, folder and checksum it will finish with change,
/// and a folder change moves the bytes under the live transfer.
pub(crate) async fn adopt_job(
    d: &Dispatch<'_>,
    job_id: &str,
    dest_dir: &str,
    file_name: &str,
    checksum: &Option<(String, String)>,
    paused: bool,
) -> Response {
    let Dispatch { id, engine, .. } = *d;
    let dest = dest_dir.trim();
    let name = file_name.trim();
    if dest.is_empty() || name.is_empty() {
        return Response::error(id, "AdoptJob needs a folder and a file name");
    }
    tracing::info!(
        "IPC AdoptJob: job_id={job_id}, dest='{}', name='{name}'",
        dest
    );
    let handle = match engine.job(job_id).await {
        Ok(h) => h,
        Err(e) => {
            tracing::error!("IPC AdoptJob failed for {job_id}: {e}");
            return Response::error(id, e.to_string());
        }
    };
    let req = anchor_core::AdoptRequest {
        dest_dir: PathBuf::from(dest),
        file_name: name.to_string(),
        checksum: checksum.clone(),
    };
    match handle.adopt(req).await {
        Ok(()) => {
            // Start means "run it now", Download Later means "queue it": the job may have paused
            // itself (a failure while the dialog was open) or never started.
            let res = if paused {
                handle.pause().await
            } else {
                handle.resume().await
            };
            match res {
                Ok(()) => Response::ok(id, ResponseData::Empty),
                // The adopt already took effect: say so, or the caller would think the name and
                // folder it chose were not applied.
                Err(e) => Response::error(
                    id,
                    format!(
                        "the file name and folder were applied, but the job could not be {}: {e}",
                        if paused { "queued" } else { "started" }
                    ),
                ),
            }
        }
        Err(e) => {
            tracing::error!("IPC AdoptJob failed for {job_id}: {e}");
            Response::error(id, e.to_string())
        }
    }
}

pub(crate) async fn pause_job(d: &Dispatch<'_>, job_id: &str) -> Response {
    let Dispatch { id, engine, .. } = *d;
    tracing::info!("IPC PauseJob: {job_id}");
    match engine.job(job_id).await {
        Ok(handle) => match handle.pause().await {
            Ok(()) => Response::ok(id, ResponseData::Empty),
            Err(e) => {
                tracing::error!("IPC PauseJob failed for {job_id}: {e}");
                Response::error(id, e.to_string())
            }
        },
        Err(e) => {
            tracing::error!("IPC PauseJob job not found {job_id}: {e}");
            Response::error(id, e.to_string())
        }
    }
}

pub(crate) async fn resume_job(d: &Dispatch<'_>, job_id: &str) -> Response {
    let Dispatch { id, engine, .. } = *d;
    tracing::info!("IPC ResumeJob: {job_id}");
    // Through the queue: a resume waits for a free slot instead of exceeding the
    // concurrent-download limit (ADR-0014).
    match engine.resume_job(job_id).await {
        Ok(()) => Response::ok(id, ResponseData::Empty),
        Err(e) => {
            tracing::error!("IPC ResumeJob failed for {job_id}: {e}");
            Response::error(id, e.to_string())
        }
    }
}

pub(crate) async fn restart_job(d: &Dispatch<'_>, job_id: &str, restart: bool) -> Response {
    let Dispatch { id, engine, .. } = *d;
    tracing::info!("IPC RestartJob: {job_id} restart={restart}");
    match engine.restart_from_zero(job_id, restart).await {
        Ok(()) => Response::ok(id, ResponseData::Empty),
        Err(e) => {
            tracing::error!("IPC RestartJob failed for {job_id}: {e}");
            Response::error(id, e.to_string())
        }
    }
}

pub(crate) async fn cancel_job(d: &Dispatch<'_>, job_id: &str) -> Response {
    let Dispatch { id, engine, .. } = *d;
    tracing::info!("IPC CancelJob: {job_id}");
    match engine.job(job_id).await {
        Ok(handle) => match handle.cancel().await {
            Ok(()) => Response::ok(id, ResponseData::Empty),
            Err(e) => {
                tracing::error!("IPC CancelJob failed for {job_id}: {e}");
                Response::error(id, e.to_string())
            }
        },
        Err(e) => {
            tracing::error!("IPC CancelJob job not found {job_id}: {e}");
            Response::error(id, e.to_string())
        }
    }
}

pub(crate) async fn set_job_speed_limit(
    d: &Dispatch<'_>,
    job_id: &str,
    bytes_per_sec: &u64,
) -> Response {
    let Dispatch { id, engine, .. } = *d;
    // Per-download runtime limit (ADR-0015). 0 clears it. Applied through the job actor,
    // so it bites a running download immediately and is persisted for a later start.
    tracing::info!("IPC SetJobSpeedLimit: {job_id} = {bytes_per_sec} B/s");
    match engine.set_job_speed_limit(job_id, *bytes_per_sec).await {
        Ok(()) => Response::ok(id, ResponseData::Empty),
        Err(e) => {
            tracing::error!("IPC SetJobSpeedLimit failed for {job_id}: {e}");
            Response::error(id, e.to_string())
        }
    }
}

pub(crate) async fn remove_job(d: &Dispatch<'_>, job_id: &str, delete_file: &bool) -> Response {
    let Dispatch { id, engine, .. } = *d;
    tracing::info!("IPC RemoveJob: {job_id} (delete_file={delete_file})");
    match engine.remove(job_id, *delete_file).await {
        Ok(()) => Response::ok(id, ResponseData::Empty),
        Err(e) => {
            tracing::error!("IPC RemoveJob failed for {job_id}: {e}");
            Response::error(id, e.to_string())
        }
    }
}

pub(crate) async fn refresh_job(
    d: &Dispatch<'_>,
    job_id: &str,
    new_url: &str,
    headers: &Option<HashMap<String, String>>,
    cookies: &Option<String>,
) -> Response {
    let Dispatch { id, engine, .. } = *d;
    let clean_url = redact_url(new_url);
    tracing::info!("IPC RefreshJob: {job_id} with new_url='{clean_url}'");
    match engine.job(job_id).await {
        Ok(handle) => {
            let mut refresh_req = anchor_core::RefreshRequest::new(new_url.to_string());
            if let Some(h) = headers {
                for (k, v) in h {
                    if !k.eq_ignore_ascii_case("cookie") {
                        refresh_req = refresh_req.with_header(k, v);
                    }
                }
            }
            if let Some(c) = cookies {
                let trimmed = c.trim();
                if !trimmed.is_empty() {
                    refresh_req = refresh_req.with_header("Cookie", trimmed);
                }
            }
            match handle.refresh(refresh_req).await {
                Ok(()) => Response::ok(id, ResponseData::Empty),
                Err(e) => {
                    tracing::error!("IPC RefreshJob failed for {job_id}: {e}");
                    Response::error(id, e.to_string())
                }
            }
        }
        Err(e) => {
            tracing::error!("IPC RefreshJob job not found {job_id}: {e}");
            Response::error(id, e.to_string())
        }
    }
}

pub(crate) async fn pause_all(d: &Dispatch<'_>) -> Response {
    let Dispatch { id, engine, .. } = *d;
    tracing::info!("IPC PauseAll");
    match engine.pause_all().await {
        Ok(()) => Response::ok(id, ResponseData::Empty),
        Err(e) => {
            tracing::error!("IPC PauseAll failed: {e}");
            Response::error(id, e.to_string())
        }
    }
}

pub(crate) async fn resume_all(d: &Dispatch<'_>) -> Response {
    let Dispatch { id, engine, .. } = *d;
    tracing::info!("IPC ResumeAll");
    match engine.resume_all().await {
        Ok(()) => Response::ok(id, ResponseData::Empty),
        Err(e) => {
            tracing::error!("IPC ResumeAll failed: {e}");
            Response::error(id, e.to_string())
        }
    }
}

pub(crate) async fn list_jobs(d: &Dispatch<'_>) -> Response {
    let Dispatch { id, engine, .. } = *d;
    match engine.snapshot().await {
        Ok(snapshots) => {
            let dtos = snapshots.into_iter().map(dto_from_snapshot).collect();
            Response::ok(id, ResponseData::JobList { jobs: dtos })
        }
        Err(e) => Response::error(id, e.to_string()),
    }
}

pub(crate) async fn get_job(d: &Dispatch<'_>, job_id: &str) -> Response {
    let Dispatch { id, engine, .. } = *d;
    match engine.job(job_id).await {
        Ok(handle) => match handle.snapshot().await {
            Ok(snap) => Response::ok(
                id,
                ResponseData::JobDetail {
                    job: Some(Box::new(dto_from_snapshot(snap))),
                },
            ),
            Err(e) => Response::error(id, e.to_string()),
        },
        Err(_) => Response::ok(id, ResponseData::JobDetail { job: None }),
    }
}

/// Stable wire name for a failure kind. `Failed` jobs carry this so a client can distinguish a
/// `"source_changed"` link-expired result from any other stop without parsing the message (ADR-0071).
fn fail_kind_str(kind: FailKind) -> &'static str {
    match kind {
        FailKind::Network => "network",
        FailKind::Disk => "disk",
        FailKind::Http(_) => "http",
        FailKind::SourceChanged => "source_changed",
        FailKind::Io => "io",
        FailKind::ChecksumMismatch => "checksum",
    }
}

pub(crate) fn dto_from_snapshot(snap: JobSnapshot) -> JobSummaryDto {
    let state_str = match snap.state {
        JobState::Queued => "Queued",
        JobState::Probing => "Probing",
        JobState::Downloading => "Downloading",
        JobState::Pausing => "Pausing",
        JobState::Paused => "Paused",
        JobState::Verifying => "Verifying",
        JobState::NeedsRestart => "NeedsRestart",
        JobState::Completed => "Completed",
        JobState::Failed(_) => "Failed",
        JobState::Cancelled => "Cancelled",
    };
    let fail_kind = match snap.state {
        JobState::Failed(kind) => Some(fail_kind_str(kind).to_string()),
        _ => None,
    };
    let restart_reason = snap.restart_reason().map(str::to_string);
    JobSummaryDto {
        id: snap.id,
        url: snap.url,
        original_url: snap.original_url,
        file_name: snap.file_name,
        server_file_name: snap.server_file_name,
        dest_dir: snap.dest_dir.to_string_lossy().into_owned(),
        downloaded: snap.downloaded,
        total: snap.total,
        estimated_total: snap.estimated_total,
        duration_secs: snap.duration_secs,
        downloaded_duration_secs: snap.downloaded_duration_secs,
        state: state_str.into(),
        state_detail: snap.detail,
        fail_kind,
        restart_reason,
        notice: snap.notice.clone(),
        // The rate meter's last window is meaningless once the job stops; leaving it in the frame
        // would make an otherwise settled job keep changing (and wake the feed).
        speed: if snap.state.reports_speed() {
            snap.speed
        } else {
            0
        },
        priority: snap.priority as u8,
        created_at: snap.created_at,
        last_activated: snap.last_activated,
        started_at: snap.started_at,
        completed_at: snap.completed_at,
        speed_limit: snap.speed_limit,
        referer: snap.referer,
        origin_page: snap.origin_page,
        segments: snap
            .segments
            .iter()
            .map(|s| SegmentDto {
                start: s.start,
                end: s.end,
                done: s.done,
                state: s.state.as_str().to_string(),
            })
            .collect(),
        connections: snap
            .connections
            .iter()
            .map(|c| ConnectionDto {
                id: c.id,
                downloaded: c.downloaded,
                status: c.state.info_str().to_string(),
            })
            .collect(),
    }
}
