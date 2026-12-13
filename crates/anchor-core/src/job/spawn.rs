//! Job creation, file-exists policy enforcement, and crash-recovery restoration.

use std::path::Path;
use std::sync::Arc;

use reqwest::StatusCode;
use tokio::sync::{mpsc, watch};
use url::Url;

use crate::store::{Store, StoredJob, StoredSegment};
use crate::{
    DownloadError, DownloadRequest, Engine, ExistsPolicy, JobHandle, JobState, filename,
    free_destination_avoiding,
};

use super::{JobHandleInner, JobMap, actor, initial_segments, now, sanitize_host};

/// Marks an already-published target as a completed job: the same reconcile `spawn_restored` does
/// after a crash (plan 4.5 step 4 / R9), reused for AF3d — "the file is already here, and its size
/// matches the probe, so nothing needs fetching".
fn adopt_completed(store: &Store, stored: &mut StoredJob) {
    stored.state = JobState::Completed;
    stored.completed_at = Some(now());
    stored.state_detail = None;
    if let Some(total) = stored.total_len
        && stored.segments.iter().map(|s| s.done).sum::<u64>() < total
    {
        stored.segments = vec![StoredSegment::from_row(0, total.saturating_sub(1), total)];
        let _ = store.checkpoint(&stored.id, stored.segments.clone());
    }
    let _ = store.set_state(&stored.id, JobState::Completed, None, stored.completed_at);
    let _ = store.delete_request_context(&stored.id);
}

/// The job that already owns `dest_dir/file_name` and has something to continue (ADR-0018
/// decisions 2 and 3). `Downloading`/`Pausing`/`Probing`/`Queued` count too: the user asked to
/// resume what is already there, and handing back the live job beats starting a second one on the
/// same file. A `Completed` or `Cancelled` job is not resume material.
pub(crate) async fn find_resumable(
    jobs: &JobMap,
    dest_dir: &Path,
    file_name: &str,
) -> Option<String> {
    let handles: Vec<JobHandle> = {
        let map = jobs.lock().await;
        map.values().cloned().collect()
    };
    let mut best: Option<(String, i64)> = None;
    for handle in handles {
        let Ok(snap) = handle.snapshot().await else {
            continue;
        };
        if snap.dest_dir != dest_dir || !snap.file_name.eq_ignore_ascii_case(file_name) {
            continue;
        }
        if !is_unfinished(&snap.state) {
            continue;
        }
        // Newest first, so a re-add resumes the most recent attempt.
        if best.as_ref().is_none_or(|(_, at)| snap.created_at > *at) {
            best = Some((snap.id.clone(), snap.created_at));
        }
    }
    best.map(|(id, _)| id)
}

/// A job that still has bytes to fetch, so its target name is spoken for. One list, used by
/// [`find_resumable`] (what can be continued) and by [`unfinished_targets`] (what a numbered
/// duplicate must skip). A `Completed` or `Cancelled` job is neither.
fn is_unfinished(state: &JobState) -> bool {
    matches!(
        state,
        JobState::Paused
            | JobState::Queued
            | JobState::Downloading
            | JobState::Pausing
            | JobState::Probing
            | JobState::NeedsRestart
    )
}

/// The file names in `dest_dir` that unfinished downloads of ours have reserved (ADR-0020).
///
/// Their bytes are in `<job id>.anchor`, so the name they will publish to is not on disk yet and
/// a directory listing cannot see it. `free_destination_avoiding` takes this list so a numbered
/// duplicate cannot race one of them for the same target.
pub(crate) async fn unfinished_targets(jobs: &JobMap, dest_dir: &Path) -> Vec<String> {
    let handles: Vec<JobHandle> = {
        let map = jobs.lock().await;
        map.values().cloned().collect()
    };
    let mut names = Vec::new();
    for handle in handles {
        let Ok(snap) = handle.snapshot().await else {
            continue;
        };
        if snap.dest_dir == dest_dir && is_unfinished(&snap.state) && !snap.file_name.is_empty() {
            names.push(snap.file_name.clone());
        }
    }
    names
}

pub(crate) async fn spawn_new(
    engine: Engine,
    req: DownloadRequest,
    store: Store,
    jobs: JobMap,
) -> Result<JobHandle, DownloadError> {
    tokio::fs::create_dir_all(&req.dest_dir)
        .await
        .map_err(|e| DownloadError::Io(e.to_string()))?;
    let url = Url::parse(&req.url).map_err(|e| DownloadError::Network(e.to_string()))?;
    let start_url = url.clone();
    let prior_headers = req.headers.clone();
    let is_hls_req = !req.segment_urls.is_empty() || crate::hls::is_hls_source(&req.url, None);
    // The add dialog already asked the server; asking again spends a link whose server allows only
    // one stream. Pre-resolved HLS segment lists likewise do not need a separate HTTP probe.
    let (mut probe, post_downgraded) = match req.probe.clone() {
        Some(facts) => (facts, false),
        None if is_hls_req => (
            crate::Probe {
                url: url.clone(),
                total: None,
                ranges_honoured: false,
                content_disposition: None,
                content_type: None,
                etag: None,
                last_modified: None,
            },
            false,
        ),
        None => {
            engine
                .probe_for_job(
                    url,
                    &req.headers,
                    req.post_data.as_deref(),
                    req.post_content_type.as_deref(),
                    req.origin_page.as_deref(),
                )
                .await?
        }
    };
    let is_hls =
        is_hls_req || crate::hls::is_hls_source(probe.url.as_str(), probe.content_type.as_deref());
    if is_hls {
        // Manifest/first-segment Content-Length and range support belong to one chunk, never the
        // assembled MP4 stream.
        probe.total = None;
        probe.ranges_honoured = false;
    }
    // The job runs against the address the probe ended at, so its saved headers are scoped to
    // that address the way the redirect scoped them: no `Cookie` or `Authorization` for a site
    // the handoff never named. Known gap: cookies from any separate browser store for the final
    // host are not added automatically.
    let mut req = req;
    if post_downgraded {
        if req.prior_post_data.is_none() {
            req.prior_post_data = req.post_data.take();
            req.prior_post_content_type = req.post_content_type.take();
        } else {
            req.post_data = None;
            req.post_content_type = None;
        }
    }
    req.headers = crate::engine::headers_for_hop(
        &req.headers,
        &start_url,
        &probe.url,
        StatusCode::TEMPORARY_REDIRECT,
    );
    let mut file_name = if let Some(ref custom) = req.file_name {
        let sanitized = filename::sanitize(custom);
        if sanitized.is_empty() || sanitized == "download" {
            filename::resolve_filename(
                probe.content_disposition.as_deref(),
                &probe.url,
                probe.content_type.as_deref(),
            )
        } else {
            sanitized
        }
    } else {
        filename::resolve_filename(
            probe.content_disposition.as_deref(),
            &probe.url,
            probe.content_type.as_deref(),
        )
    };
    if is_hls {
        file_name = crate::hls::normalize_hls_filename(&file_name);
    }

    // File-exists policy (ADR-0018, step 7): applied here, where the real name is finally known.
    // `Auto` (absent on the wire) is the historical path below, unchanged.
    let target = req.dest_dir.join(&file_name);
    match req.exists_policy {
        ExistsPolicy::Auto => {}
        ExistsPolicy::Rename => {
            // A numbered name must skip the targets unfinished downloads of ours have reserved:
            // their names are not on disk (the bytes are in `<job id>.anchor`), so the disk walk
            // alone would hand back a name another job is going to publish to (ADR-0020).
            let reserved = unfinished_targets(&jobs, &req.dest_dir).await;
            let (_, free) = free_destination_avoiding(&req.dest_dir, &file_name, &reserved).await?;
            if free != file_name {
                tracing::info!(
                    "AddJob(rename): '{}' is taken; using '{free}'",
                    target.display()
                );
                file_name = free;
            }
        }
        ExistsPolicy::Overwrite => {
            if let Some(owner) = find_resumable(&jobs, &req.dest_dir, &file_name).await {
                // The old attempt must go first (job row, part file), or it could publish over
                // the new download later. `remove` deletes the part file, never the final file of
                // a non-completed job.
                tracing::info!("AddJob(overwrite): removing previous attempt {owner}");
                engine.remove(&owner, true).await?;
            }
            match tokio::fs::remove_file(&target).await {
                Ok(()) => tracing::info!("AddJob(overwrite): removed '{}'", target.display()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(DownloadError::from_io(e)),
            }
        }
        ExistsPolicy::Resume => {
            if let Some(owner) = find_resumable(&jobs, &req.dest_dir, &file_name).await {
                // AF3e: the same job continues with the same part file — no duplicate, no second
                // part file. `resume_job` queues it only when it is paused, so a job already
                // running is simply handed back (AF3e's "no duplicate job" for a live add too).
                tracing::info!(
                    "AddJob(resume): job {owner} already owns '{}'",
                    target.display()
                );
                engine.resume_job(&owner).await?;
                return engine.job(&owner).await;
            }
            // AF3d: an already complete target is adopted as a completed job — no body byte is
            // read, so nothing is fetched. The same evidence `spawn_restored` uses after a crash:
            // the size of the file equals what the probe of *this URL* declares.
            let complete_at_probe_size = match (tokio::fs::metadata(&target).await, probe.total) {
                (Ok(meta), Some(total)) => meta.len() == total,
                _ => false,
            };
            if complete_at_probe_size {
                let id = new_id();
                let segments = match probe.total {
                    // A zero-byte file has no segments at all (same rule as `initial_segments`).
                    Some(0) => Vec::new(),
                    Some(total) => vec![StoredSegment::from_row(0, total - 1, total)],
                    None => initial_segments(None),
                };
                let created_at = now();
                let mut stored = StoredJob {
                    id: id.clone(),
                    url: probe.url.to_string(),
                    original_url: req.url.clone(),
                    dest_dir: req.dest_dir.clone(),
                    file_name: file_name.clone(),
                    part_path: req.dest_dir.join(format!("{id}.anchor")),
                    total_len: probe.total,
                    etag: probe.etag.clone(),
                    last_modified: probe.last_modified.clone(),
                    accepts_ranges: probe.ranges_honoured.then_some(true),
                    checksum: req.checksum.clone(),
                    speed_limit: req.speed_limit,
                    priority: req.priority,
                    state: JobState::Downloading,
                    state_detail: None,
                    created_at,
                    last_activated: created_at,
                    started_at: Some(created_at),
                    completed_at: None,
                    segments,
                    connections: Vec::new(),
                    headers: req
                        .headers
                        .iter()
                        .filter(|(k, _)| k.eq_ignore_ascii_case("referer"))
                        .cloned()
                        .collect(),
                    prior_headers: Vec::new(),
                    post_data: None,
                    post_content_type: None,
                    prior_post_data: None,
                    prior_post_content_type: None,
                    origin_page: req.origin_page.clone(),
                };
                store.insert(stored.clone())?;
                let host = sanitize_host(&probe.url);
                let _ =
                    store.insert_source_history(&id, now(), &host, Some("adopted existing file"));
                adopt_completed(&store, &mut stored);
                tracing::info!(
                    "AddJob(resume): '{}' is already complete at {} bytes; adopted as job {id}",
                    target.display(),
                    probe.total.unwrap_or(0)
                );
                return spawn_actor(engine, store, jobs, stored, ActorOpts::default()).await;
            }
            // AF3f: nothing to resume. Nothing was created and nothing was deleted.
            tracing::warn!(
                "AddJob(resume): nothing to resume at '{}' (probe size {:?})",
                target.display(),
                probe.total
            );
            return Err(DownloadError::NothingToResume(file_name));
        }
    }
    let id = new_id();
    let part_path = req.dest_dir.join(format!("{id}.anchor"));
    let initial_host = sanitize_host(&probe.url);
    let active_count = crate::active_job_count(&jobs).await;
    let initial_state = if req.paused {
        JobState::Paused
    } else if active_count < engine.max_concurrent_jobs() {
        JobState::Downloading
    } else {
        JobState::Queued
    };
    let state_detail = if req.paused {
        Some("added paused".into())
    } else {
        None
    };
    let created_at = now();
    let stored = StoredJob {
        id: id.clone(),
        url: probe.url.to_string(),
        original_url: req.url.clone(),
        dest_dir: req.dest_dir.clone(),
        file_name,
        part_path,
        total_len: probe.total,
        etag: probe.etag.clone(),
        last_modified: probe.last_modified.clone(),
        accepts_ranges: probe.ranges_honoured.then_some(true),
        checksum: req.checksum.clone(),
        speed_limit: req.speed_limit,
        priority: req.priority,
        state: initial_state,
        state_detail,
        created_at,
        last_activated: created_at,
        started_at: (initial_state == JobState::Downloading).then_some(created_at),
        completed_at: None,
        segments: initial_segments(probe.total),
        connections: Vec::new(),
        headers: req.headers.clone(),
        prior_headers,
        post_data: req.post_data,
        post_content_type: req.post_content_type,
        prior_post_data: req.prior_post_data,
        prior_post_content_type: req.prior_post_content_type,
        origin_page: req.origin_page.clone(),
    };
    store.insert(stored.clone())?;
    if !stored.headers.is_empty()
        || !stored.prior_headers.is_empty()
        || stored.post_data.is_some()
        || stored.prior_post_data.is_some()
    {
        let _ = store.save_request_context(&id, stored.request_context());
    }
    let _ = store.insert_source_history(&id, now(), &initial_host, Some("initial source"));
    tracing::info!(
        "Spawned download actor: job_id={}, file='{}', dest='{}', state={:?}",
        id,
        stored.file_name,
        stored.dest_dir.display(),
        stored.state
    );
    let trusted_source = req.probe.is_some();
    spawn_actor(
        engine,
        store,
        jobs,
        stored,
        ActorOpts {
            progress: req.progress,
            headers: req.headers,
            trusted_source,
            dialog_cap: req.dialog_cap,
            segment_urls: req.segment_urls,
            segment_durations: req.segment_durations,
        },
    )
    .await
}

pub(crate) async fn spawn_restored(
    engine: Engine,
    store: Store,
    jobs: JobMap,
    mut stored: StoredJob,
) -> Result<JobHandle, DownloadError> {
    if !matches!(
        stored.state,
        JobState::Completed | JobState::Cancelled | JobState::Failed(_) | JobState::NeedsRestart
    ) {
        // Plan 4.5 step 4 / R9 reconcile: if the final file already exists and its size
        // matches the declared total, publication succeeded before the crash. Mark it
        // completed instead of re-downloading.
        let final_path = stored.dest_dir.join(&stored.file_name);
        let already_published = match (tokio::fs::metadata(&final_path).await, stored.total_len) {
            (Ok(meta), Some(total)) => meta.len() == total,
            (Ok(_), None) => true,
            _ => false,
        };

        if already_published {
            stored.state = JobState::Completed;
            if stored.started_at.is_none() {
                stored.started_at = Some(stored.created_at);
            }
            if stored.completed_at.is_none() {
                stored.completed_at = Some(now());
            }
            stored.state_detail = None;
            if let Some(total) = stored.total_len {
                if stored.segments.iter().map(|s| s.done).sum::<u64>() < total {
                    stored.segments =
                        vec![StoredSegment::from_row(0, total.saturating_sub(1), total)];
                    let _ = store.checkpoint(&stored.id, stored.segments.clone());
                }
            }
            let _ = store.set_activity(&stored.id, stored.last_activated, stored.started_at);
            let _ = store.set_state(&stored.id, JobState::Completed, None, stored.completed_at);
            let _ = store.delete_request_context(&stored.id);
            stored
                .headers
                .retain(|(k, _)| k.eq_ignore_ascii_case("referer"));
        } else {
            // Plan 4.6: a job interrupted by a crash or shutdown waits for an explicit resume.
            stored.state = JobState::Paused;
            store.set_state(
                &stored.id,
                JobState::Paused,
                Some("interrupted; restored paused".into()),
                None,
            )?;
            stored.state_detail = Some("interrupted; restored paused".into());
        }
    }
    let headers = stored.headers.clone();
    spawn_actor(
        engine,
        store,
        jobs,
        stored,
        ActorOpts {
            headers,
            ..ActorOpts::default()
        },
    )
    .await
}

/// What distinguishes one job's start from another's; the default is a restored job's.
#[derive(Default)]
struct ActorOpts {
    progress: Option<crate::ProgressFn>,
    headers: Vec<(String, String)>,
    trusted_source: bool,
    dialog_cap: Option<u64>,
    segment_urls: Vec<String>,
    segment_durations: Vec<f64>,
}

async fn spawn_actor(
    engine: Engine,
    store: Store,
    jobs: JobMap,
    stored: StoredJob,
    opts: ActorOpts,
) -> Result<JobHandle, DownloadError> {
    let ActorOpts {
        progress,
        headers,
        trusted_source,
        dialog_cap,
        segment_urls,
        segment_durations,
    } = opts;
    let stop = engine
        .life
        .as_ref()
        .map(|life| life.stop.subscribe())
        .ok_or(DownloadError::NotImplemented)?;
    let actor_guard = engine.life.as_ref().and_then(|life| life.actor_guard());
    // The actor gets an engine without the lifecycle handle so it never keeps the engine alive.
    let mut actor_engine = engine;
    actor_engine.life = None;

    let (snap_tx, snap_rx) = watch::channel(stored.snapshot());
    let (tx, rx) = mpsc::channel(16);
    // The rate meter starts from the bytes the job already has: a resumed part file is not a
    // burst. The actor feeds it from the bytes it writes; the connection policy reads the same
    // figure for the split floor (ADR-0079), and the published snapshot carries it (ADR-0117).
    let written = stored.segments.iter().map(|s| s.done).sum();
    let rate = std::sync::Arc::new(crate::rate::RateMeter::with_total(written));
    let handle = JobHandle {
        inner: Arc::new(JobHandleInner {
            id: stored.id.clone(),
            store: store.clone(),
            tx,
            snapshots: snap_rx,
        }),
    };
    // The map is locked only to insert a handle; job state never lives behind it. Insert
    // inline so a job is visible through `Engine::snapshot` as soon as `enqueue` returns.
    jobs.lock().await.insert(stored.id.clone(), handle.clone());
    tokio::spawn(async move {
        let _guard = actor_guard;
        actor(
            actor_engine,
            store,
            stored,
            headers,
            progress,
            rx,
            stop,
            snap_tx,
            trusted_source,
            dialog_cap,
            rate,
            segment_urls,
            segment_durations,
        )
        .await;
    });
    Ok(handle)
}

fn new_id() -> String {
    format!(
        "job-{}-{}",
        now(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )
}

static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
