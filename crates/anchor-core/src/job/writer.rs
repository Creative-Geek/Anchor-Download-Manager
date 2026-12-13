//! Background positional writer and HTTP range worker tasks.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_util::StreamExt;
use reqwest::StatusCode;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::mpsc;
use url::Url;

use crate::limiter::SharedLimiter;
use crate::{DownloadError, Engine, classify_status};

#[derive(Debug, Clone)]
pub(crate) struct FragmentReq {
    pub(crate) url: String,
    pub(crate) byte_range: Option<(u64, u64)>,
}

pub(crate) enum WriterCommand {
    Write {
        start: u64,
        offset: u64,
        data: bytes::Bytes,
    },
    FragmentLength {
        start: u64,
        len: u64,
    },
    ResetFragment {
        start: u64,
    },
    Finished {
        start: u64,
    },
    Stalled {
        start: u64,
    },
    Failed {
        start: u64,
        error: DownloadError,
    },
    Sync,
    /// Moves the part file to the folder the user chose, under the live workers (P-37). The
    /// writer closes its handle, renames (same volume) or copies the bytes that have arrived
    /// (another volume), reopens, and reports through [`ActorEvent::Relocated`].
    Relocate {
        new_path: PathBuf,
    },
}

pub(crate) enum ActorEvent {
    Written {
        start: u64,
        offset: u64,
        len: u64,
    },
    /// A connection was answered with a redirect and followed it, landing somewhere else. The job
    /// adopts the address and the headers that survived the chain: rewrite the endpoint on
    /// that connection and re-dispatch the same slot, and keep the address the row ended at
    /// (ADR-0063).
    WorkerHop {
        start: u64,
        url: Url,
        headers: Vec<(String, String)>,
    },
    WorkerCookies {
        set_cookies: Vec<String>,
    },
    WorkerStreaming {
        start: u64,
    },
    WorkerFinished {
        start: u64,
    },
    WorkerStalled {
        start: u64,
    },
    WorkerFailed {
        start: u64,
        error: DownloadError,
    },
    /// A resumed reply's first bytes did not match the bytes already stored at the seam: the
    /// server is serving a different file than the one on disk. The worker wrote nothing; the
    /// actor retries twice and then asks the corruption restart prompt (ADR-0073).
    WorkerSeamMismatch {
        start: u64,
    },
    /// A split live response read ahead past its slice end: the bytes at `at` are the parent's
    /// copy of the first bytes the new child is downloading. The actor compares them with the
    /// child's stored start (ADR-0075).
    WorkerSeamTail {
        start: u64,
        at: u64,
        bytes: bytes::Bytes,
    },
    /// A 429/503 for this connection. `retry_after` is the server's own ask, recorded for the
    /// log only: the scheduler ignores the header (ADR-0050), requeues the range on the same tick,
    /// and uses no wait from here.
    WorkerThrottled {
        start: u64,
        retry_after: Option<std::time::Duration>,
    },
    /// A ranged child was answered with the whole file: the server ignores `Range`. It names the
    /// range the child was opened for, so the scheduler can hand that tail back to the connection
    /// that is still streaming instead of restarting the pass.
    WorkerRangeIgnored {
        start: u64,
    },
    /// A piece's reply declared its total and/or its `Last-Modified`. The actor compares them with
    /// the job's: a larger total appends the tail the file grew by (G3, ADR-0065), and a validator
    /// that no longer matches asks the from-the-beginning question (G18, ADR-0070).
    WorkerReply {
        start: u64,
        total: Option<u64>,
        last_modified: Option<String>,
    },
    WriterError(DownloadError),
    Synced(Result<(), DownloadError>),
    /// The writer finished moving the part file (P-37); `Err` means it stayed where it was.
    Relocated(Result<(), DownloadError>),
}

#[derive(Debug)]
pub(crate) struct WorkerBounds {
    /// Next byte offset this worker will commit to the positional writer.
    pub(crate) current_offset: u64,
    /// Inclusive end byte offset this worker commits to now (shrunk in place on a dynamic split).
    pub(crate) current_end: u64,
    /// Inclusive end the worker's own request asked the server for. A split lowers
    /// `current_end`; a refused child hands its tail back by raising `current_end` up to this
    /// again, and once an adjacent child is proven to stream the actor lowers `asked_end` to
    /// `current_end` so this worker finishes and frees its slot (ADR-0054).
    pub(crate) asked_end: u64,
    /// True while the reader sits at the end of its slice with the response held open (idle slot),
    /// waiting for the actor to hand a refused child's range back.
    pub(crate) holding: bool,
    /// True for the one worker of a transfer whose total is not known yet: the body's clean end
    /// is the end of the file, not a truncation. No split may touch such a worker (ADR-0058).
    pub(crate) open_ended: bool,
    /// A dynamic split left bytes past `current_end` in this live response. The worker reads up
    /// to 64 of them and reports them as `WorkerSeamTail`, so the actor can compare the parent's
    /// copy with the child's independently received bytes during read-ahead comparison (ADR-0075).
    pub(crate) split_tail: bool,
    /// Set at the split, cleared once that split's seam resolves. While set, the scheduler does
    /// not clamp this response's `asked_end` or let it finish: a mismatch needs this very stream
    /// to carry the rest of the file from the same revision (ADR-0077). It is armed before the
    /// child can stream, so event ordering cannot release it early.
    pub(crate) hold_for_seam: bool,
}

pub(crate) struct WorkerHandle {
    pub(crate) slot: usize,
    pub(crate) bounds: Arc<std::sync::Mutex<WorkerBounds>>,
    /// Wakes the reader when its bounds change: a split lowers `current_end`, and a refused
    /// child's tail raises it again so the idle body carries on.
    pub(crate) shrink_notify: Arc<tokio::sync::Notify>,
    pub(crate) abort_handle: tokio::task::AbortHandle,
    pub(crate) streaming: bool,
}

pub(super) fn parse_content_range_start(header: &str) -> Option<u64> {
    let s = header.trim();
    let s = s.strip_prefix("bytes ")?;
    let (range_part, _) = s.split_once('/')?;
    let (start_str, _) = range_part.split_once('-')?;
    start_str.trim().parse::<u64>().ok()
}

#[allow(clippy::too_many_arguments)]
async fn write_chunk_to_disk(
    file: &mut Option<tokio::fs::File>,
    runs: &mut Vec<(u64, u64)>,
    event_tx: &mpsc::Sender<ActorEvent>,
    cap_rx: &mut tokio::sync::watch::Receiver<Option<u64>>,
    written_bytes: &mut u64,
    start: u64,
    disk_offset: u64,
    report_offset: u64,
    data: &[u8],
) -> bool {
    let len = data.len() as u64;
    *written_bytes = written_bytes.saturating_add(len);
    let over_cap = (*cap_rx.borrow_and_update()).is_some_and(|cap| *written_bytes > cap);
    if over_cap {
        tracing::debug!(
            written_bytes = *written_bytes,
            len,
            "writer trickle: budget still open past the cap"
        );
        tokio::select! {
            biased;
            _ = cap_rx.changed() => {}
            _ = trickle(len) => {}
        }
    }
    let Some(f) = file.as_mut() else {
        return false;
    };
    #[cfg(feature = "failpoints")]
    if disk_offset >= 4 * 1024 * 1024 && fail::eval("writer_disk_full", |_| ()).is_some() {
        let _ = event_tx
            .send(ActorEvent::WriterError(DownloadError::DiskFull(
                "no storage space".into(),
            )))
            .await;
        return false;
    }
    if let Err(e) = f.seek(std::io::SeekFrom::Start(disk_offset)).await {
        tracing::warn!(offset = disk_offset, error = %e, "writer seek failed");
        let _ = event_tx
            .send(ActorEvent::WriterError(DownloadError::from_io(e)))
            .await;
        return false;
    }
    if let Err(e) = f.write_all(data).await {
        tracing::warn!(offset = disk_offset, len, error = %e, "writer write failed");
        let _ = event_tx
            .send(ActorEvent::WriterError(DownloadError::from_io(e)))
            .await;
        return false;
    }
    add_range(runs, disk_offset, disk_offset.saturating_add(len));
    event_tx
        .send(ActorEvent::Written {
            start,
            offset: report_offset,
            len,
        })
        .await
        .is_ok()
}

fn fragment_disk_base(frag_lens: &HashMap<u64, u64>, start: u64) -> Option<u64> {
    let mut off = 0u64;
    for i in 0..start {
        off = off.saturating_add(*frag_lens.get(&i)?);
    }
    Some(off)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn positional_writer(
    file: tokio::fs::File,
    path: PathBuf,
    total: Option<u64>,
    initial_written: u64,
    initial_ranges: Vec<(u64, u64)>,
    fragmented: bool,
    mut frag_lens: HashMap<u64, u64>,
    mut cap_rx: tokio::sync::watch::Receiver<Option<u64>>,
    mut park_rx: tokio::sync::watch::Receiver<bool>,
    mut cmd_rx: mpsc::Receiver<WriterCommand>,
    event_tx: mpsc::Sender<ActorEvent>,
) {
    let mut file = Some(file);
    let mut path = path;
    // The ranges that hold bytes, sorted and non-overlapping. A relocation carries only these:
    // the holes between them carry no information, and with a sparse destination they must stay
    // holes (ADR-0097). The checkpointed ranges come in from the caller; this pass adds its own.
    let mut runs = initial_ranges;
    // Total bytes written across all segments: what the dialog budget counts against (ADR-0055).
    let mut written_bytes: u64 = initial_written;
    let mut staged: HashMap<u64, Vec<(u64, bytes::Bytes)>> = HashMap::new();
    tracing::debug!(
        dialog_cap_present = cap_rx.borrow().is_some(),
        fragmented,
        "positional writer spawned"
    );

    while let Some(cmd) = cmd_rx.recv().await {
        // The dialog's park stops the disk too: hold the command that is already in hand until
        // Start (or a teardown) releases the park. The worker readers have stopped, so this is
        // the last in-flight chunk; nothing else can arrive behind it (P-37, ADR-0058).
        loop {
            let parked = *park_rx.borrow();
            if !parked {
                break;
            }
            if park_rx.changed().await.is_err() {
                return;
            }
        }
        match cmd {
            WriterCommand::Write {
                start,
                offset,
                data,
            } => {
                if !fragmented {
                    if !write_chunk_to_disk(
                        &mut file,
                        &mut runs,
                        &event_tx,
                        &mut cap_rx,
                        &mut written_bytes,
                        start,
                        offset,
                        offset,
                        &data,
                    )
                    .await
                    {
                        return;
                    }
                } else if !staged.contains_key(&start)
                    && let Some(base) = fragment_disk_base(&frag_lens, start)
                {
                    if !write_chunk_to_disk(
                        &mut file,
                        &mut runs,
                        &event_tx,
                        &mut cap_rx,
                        &mut written_bytes,
                        start,
                        base.saturating_add(offset),
                        offset,
                        &data,
                    )
                    .await
                    {
                        return;
                    }
                } else {
                    staged.entry(start).or_default().push((offset, data));
                }
            }
            WriterCommand::FragmentLength { start, len } => {
                if !fragmented {
                    continue;
                }
                frag_lens.insert(start, len);
                let mut ready: Vec<u64> = staged
                    .keys()
                    .copied()
                    .filter(|&k| fragment_disk_base(&frag_lens, k).is_some())
                    .collect();
                ready.sort_unstable();
                for k in ready {
                    if let Some(base) = fragment_disk_base(&frag_lens, k)
                        && let Some(chunks) = staged.remove(&k)
                    {
                        for (local_off, data) in chunks {
                            if !write_chunk_to_disk(
                                &mut file,
                                &mut runs,
                                &event_tx,
                                &mut cap_rx,
                                &mut written_bytes,
                                k,
                                base.saturating_add(local_off),
                                local_off,
                                &data,
                            )
                            .await
                            {
                                return;
                            }
                        }
                    }
                }
            }
            WriterCommand::ResetFragment { start } => {
                staged.remove(&start);
            }
            WriterCommand::Finished { start } => {
                if event_tx
                    .send(ActorEvent::WorkerFinished { start })
                    .await
                    .is_err()
                {
                    return;
                }
            }
            WriterCommand::Stalled { start } => {
                if event_tx
                    .send(ActorEvent::WorkerStalled { start })
                    .await
                    .is_err()
                {
                    return;
                }
            }
            WriterCommand::Failed { start, error } => {
                if event_tx
                    .send(ActorEvent::WorkerFailed { start, error })
                    .await
                    .is_err()
                {
                    return;
                }
            }
            WriterCommand::Sync => {
                let started = std::time::Instant::now();
                let res = match file.as_mut() {
                    Some(f) => f
                        .sync_all()
                        .await
                        .map_err(|e| DownloadError::Io(e.to_string())),
                    None => Ok(()),
                };
                tracing::debug!(
                    ms = started.elapsed().as_millis() as u64,
                    ok = res.is_ok(),
                    "writer sync_all returned"
                );
                if event_tx.send(ActorEvent::Synced(res)).await.is_err() {
                    return;
                }
            }
            WriterCommand::Relocate { new_path } => {
                let Some(f) = file.take() else { return };
                match swap_part(f, &path, &new_path, total, &runs).await {
                    Ok(f) => {
                        path = new_path;
                        file = Some(f);
                        if event_tx.send(ActorEvent::Relocated(Ok(()))).await.is_err() {
                            return;
                        }
                    }
                    Err(e) => {
                        // The bytes did not move: carry on writing the original file.
                        match tokio::fs::OpenOptions::new().write(true).open(&path).await {
                            Ok(f) => {
                                file = Some(f);
                                if event_tx.send(ActorEvent::Relocated(Err(e))).await.is_err() {
                                    return;
                                }
                            }
                            Err(e) => {
                                let _ = event_tx
                                    .send(ActorEvent::WriterError(DownloadError::from_io(e)))
                                    .await;
                                return;
                            }
                        }
                    }
                }
            }
        }
    }
}

/// The write rate a dialog-time download falls back to once it passes its budget: fast enough
/// that a server's read timeout never fires, slow enough that an abandoned dialog costs a few
/// megabytes an hour rather than filling the disk (P-37).
const DIALOG_TRICKLE_BPS: u64 = 32 * 1024;

/// Where a dialog-time transfer stops reading: the full-speed cap plus a sixteenth of it, with a
/// floor so a small cap still has a trickle stretch. For the default 512 MiB cap that is 32 MiB
/// of trickle, about seventeen minutes at the trickle rate. Past this the response is parked,
/// not closed, until Start or a cancel (P-37).
pub(super) fn dialog_park_at(cap: u64) -> u64 {
    cap.saturating_add((cap / 16).max(64 * 1024))
}

/// Sleeps as long as `len` bytes may take at the dialog trickle rate, capped at two seconds a
/// chunk so the writer still answers Sync, Relocate and the shutdown signal.
pub(super) async fn trickle(len: u64) {
    let secs = (len as f64 / DIALOG_TRICKLE_BPS as f64).min(2.0);
    if secs > 0.0 {
        tokio::time::sleep(std::time::Duration::from_secs_f64(secs)).await;
    }
}

/// Closes the writer's handle, moves the part file, and reopens it at its new path (P-37).
async fn swap_part(
    file: tokio::fs::File,
    old: &Path,
    new: &Path,
    total: Option<u64>,
    ranges: &[(u64, u64)],
) -> Result<tokio::fs::File, DownloadError> {
    file.sync_all().await.map_err(DownloadError::from_io)?;
    // Closing the handle is the point: Windows will not rename a file another handle still holds.
    drop(file);
    crate::relocate::relocate_part(old, new, total, ranges).await?;
    tokio::fs::OpenOptions::new()
        .write(true)
        .open(new)
        .await
        .map_err(DownloadError::from_io)
}

/// Adds `[start, end)` to a sorted, non-overlapping run list, merging anything it touches.
fn add_range(runs: &mut Vec<(u64, u64)>, start: u64, end: u64) {
    if end <= start {
        return;
    }
    let mut lo = start;
    let mut hi = end;
    let mut out = Vec::with_capacity(runs.len() + 1);
    let mut placed = false;
    for &(s, e) in runs.iter() {
        if e < lo {
            out.push((s, e));
        } else if s > hi {
            if !placed {
                out.push((lo, hi));
                placed = true;
            }
            out.push((s, e));
        } else {
            lo = lo.min(s);
            hi = hi.max(e);
        }
    }
    if !placed {
        out.push((lo, hi));
    }
    *runs = out;
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_worker_task(
    engine: Engine,
    url: Url,
    headers: Vec<(String, String)>,
    post: Option<(String, Option<String>)>,
    start: u64,
    fetch_start: u64,
    fetch_end: u64,
    open_ended: bool,
    fragment: Option<FragmentReq>,
    part_path: Option<PathBuf>,
    writer_tx: mpsc::Sender<WriterCommand>,
    event_tx: mpsc::Sender<ActorEvent>,
    bounds: Arc<std::sync::Mutex<WorkerBounds>>,
    shrink_notify: Arc<tokio::sync::Notify>,
    stall_timeout: std::time::Duration,
    job_limiter: SharedLimiter,
    park_rx: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::AbortHandle {
    tokio::spawn(async move {
        if let Some(frag) = fragment {
            let frag_url = match Url::parse(&frag.url) {
                Ok(u) => u,
                Err(e) => {
                    let _ = event_tx
                        .send(ActorEvent::WorkerFailed {
                            start,
                            error: DownloadError::Network(e.to_string()),
                        })
                        .await;
                    return;
                }
            };
            let range_hdr = frag
                .byte_range
                .map(|(off, len)| format!("bytes={off}-{}", off + len.saturating_sub(1)));
            let (response, _, _) = match engine
                .send_following(&frag_url, range_hdr.as_deref(), &headers)
                .await
            {
                Ok(triple) => triple,
                Err(e) => {
                    let _ = event_tx
                        .send(ActorEvent::WorkerFailed { start, error: e })
                        .await;
                    return;
                }
            };

            let status = response.status();
            if status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::SERVICE_UNAVAILABLE
            {
                let retry_after = response
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|h| h.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok())
                    .map(std::time::Duration::from_secs);
                let _ = event_tx
                    .send(ActorEvent::WorkerThrottled { start, retry_after })
                    .await;
                return;
            }
            if !(status.is_success() || status == StatusCode::PARTIAL_CONTENT) {
                let _ = event_tx
                    .send(ActorEvent::WorkerFailed {
                        start,
                        error: classify_status(status),
                    })
                    .await;
                return;
            }

            let set_cookies: Vec<String> = response
                .headers()
                .get_all(reqwest::header::SET_COOKIE)
                .iter()
                .filter_map(|v| v.to_str().ok().map(str::to_string))
                .collect();
            if !set_cookies.is_empty() {
                let _ = event_tx
                    .send(ActorEvent::WorkerCookies { set_cookies })
                    .await;
            }

            let declared_len = frag
                .byte_range
                .map(|(_, len)| len)
                .or_else(|| response.content_length())
                .or_else(|| {
                    response
                        .headers()
                        .get(reqwest::header::CONTENT_LENGTH)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.trim().parse::<u64>().ok())
                });
            if let Some(len) = declared_len {
                if let Ok(mut b) = bounds.lock() {
                    b.current_end = len.saturating_sub(1);
                    b.asked_end = b.current_end;
                    b.open_ended = false;
                }
                let _ = writer_tx
                    .send(WriterCommand::FragmentLength { start, len })
                    .await;
                let _ = event_tx
                    .send(ActorEvent::WorkerReply {
                        start,
                        total: Some(len),
                        last_modified: None,
                    })
                    .await;
                if len == 0 {
                    let _ = writer_tx.send(WriterCommand::Finished { start }).await;
                    return;
                }
            } else if let Ok(mut b) = bounds.lock() {
                b.open_ended = true;
                b.current_end = u64::MAX - 1;
                b.asked_end = b.current_end;
            }

            let frag_end = declared_len
                .map(|l| l.saturating_sub(1))
                .unwrap_or(u64::MAX - 1);
            stream_worker_body(
                engine,
                response,
                start,
                frag_end,
                0,
                true,
                None,
                writer_tx,
                event_tx,
                bounds,
                shrink_notify,
                stall_timeout,
                job_limiter,
                park_rx,
            )
            .await;
            return;
        }

        // A resumed piece re-requests the last few bytes it already has and compares them before
        // writing (seam check). A fresh piece has no stored tail, so the window is empty and the
        // request is unchanged.
        let overlap = crate::SEAM_CHECK_BYTES.min(fetch_start.saturating_sub(start));
        let request_start = fetch_start - overlap;
        // Slot 0 on a stored-plan pass uses an open-ended request (`Range: bytes=X-`) so a
        // refused child can fold its tail back into slot 0 without opening a new request
        // (ADR-0080). Every other worker uses a closed range; a split always produces a closed
        // child.
        let range_hdr = if open_ended {
            format!("bytes={request_start}-")
        } else {
            format!("bytes={request_start}-{fetch_end}")
        };
        // Every connection resolves its own chain: answer a piece's `302` by following it on
        // that connection and re-dispatching the same slot, never by failing the job; only the
        // pass's first request used to follow, so a redirect on any later connection ended the
        // pass with an error (G1, ADR-0063).
        let (response, landed, chain_headers) = match engine
            .send_following_with_post(
                &url,
                Some(&range_hdr),
                &headers,
                post.as_ref().map(|(d, _)| d.as_str()),
                post.as_ref().and_then(|(_, ct)| ct.as_deref()),
            )
            .await
        {
            Ok(triple) => triple,
            Err(e) => {
                let _ = event_tx
                    .send(ActorEvent::WorkerFailed { start, error: e })
                    .await;
                return;
            }
        };
        if landed != url || chain_headers.as_slice() != headers.as_slice() {
            // The job adopts the landing address and the scoped headers, so the rest of the pass
            // and every later pass ask the target instead of walking the hop again.
            let _ = event_tx
                .send(ActorEvent::WorkerHop {
                    start,
                    url: landed,
                    headers: chain_headers,
                })
                .await;
        }

        let status = response.status();
        if status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::SERVICE_UNAVAILABLE {
            let retry_after = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|h| h.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                .map(std::time::Duration::from_secs);
            let _ = event_tx
                .send(ActorEvent::WorkerThrottled { start, retry_after })
                .await;
            return;
        }
        if status == StatusCode::OK {
            let _ = event_tx
                .send(ActorEvent::WorkerRangeIgnored { start })
                .await;
            return;
        }
        if status != StatusCode::PARTIAL_CONTENT {
            let _ = event_tx
                .send(ActorEvent::WorkerFailed {
                    start,
                    error: classify_status(status),
                })
                .await;
            return;
        }

        // Validate Content-Range start matches the request (which may include the seam window)
        let valid_range = response
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|cr| cr.to_str().ok())
            .and_then(parse_content_range_start)
            .map(|s| s == request_start)
            .unwrap_or(false);

        if !valid_range {
            let _ = writer_tx
                .send(WriterCommand::Failed {
                    start,
                    error: DownloadError::Network("lying or malformed Content-Range".into()),
                })
                .await;
            return;
        }

        let declared = response
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|cr| cr.to_str().ok())
            .and_then(super::pass::content_range_total);
        let last_modified = response
            .headers()
            .get(reqwest::header::LAST_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        if declared.is_some() || last_modified.is_some() {
            // What this reply says about the file's identity and size. A piece cannot judge that
            // itself: the actor compares both with what the job recorded (G3, G18).
            let _ = event_tx
                .send(ActorEvent::WorkerReply {
                    start,
                    total: declared,
                    last_modified,
                })
                .await;
        }

        stream_worker_body(
            engine,
            response,
            start,
            fetch_end,
            request_start,
            false,
            part_path,
            writer_tx,
            event_tx,
            bounds,
            shrink_notify,
            stall_timeout,
            job_limiter,
            park_rx,
        )
        .await;
    })
    .abort_handle()
}

/// Starts a worker on an already-open response. The first-response ramp uses this for the
/// connection whose headers proved range support: its body is the file's stream from byte 0, so
/// no second request is spent and a single-use link keeps working.
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_response_worker(
    engine: Engine,
    response: reqwest::Response,
    start: u64,
    fetch_end: u64,
    request_start: u64,
    part_path: Option<PathBuf>,
    writer_tx: mpsc::Sender<WriterCommand>,
    event_tx: mpsc::Sender<ActorEvent>,
    bounds: Arc<std::sync::Mutex<WorkerBounds>>,
    shrink_notify: Arc<tokio::sync::Notify>,
    stall_timeout: std::time::Duration,
    job_limiter: SharedLimiter,
    park_rx: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::AbortHandle {
    tokio::spawn(async move {
        stream_worker_body(
            engine,
            response,
            start,
            fetch_end,
            request_start,
            false,
            part_path,
            writer_tx,
            event_tx,
            bounds,
            shrink_notify,
            stall_timeout,
            job_limiter,
            park_rx,
        )
        .await;
    })
    .abort_handle()
}

/// The body loop shared by every worker, whether it opened its own ranged request or is the
/// ramp's first response. Bounds are read under the lock at each chunk: a dynamic split can
/// shrink `current_end` and wake `shrink_notify` while the stream is in flight.
#[allow(clippy::too_many_arguments)]
async fn stream_worker_body(
    engine: Engine,
    response: reqwest::Response,
    start: u64,
    fetch_end: u64,
    request_start: u64,
    is_fragment: bool,
    part_path: Option<PathBuf>,
    writer_tx: mpsc::Sender<WriterCommand>,
    event_tx: mpsc::Sender<ActorEvent>,
    bounds: Arc<std::sync::Mutex<WorkerBounds>>,
    shrink_notify: Arc<tokio::sync::Notify>,
    stall_timeout: std::time::Duration,
    job_limiter: SharedLimiter,
    mut park_rx: tokio::sync::watch::Receiver<bool>,
) {
    let mut stream = response.bytes_stream();
    // Bytes already read from the body but not yet written because the commit window ended in the
    // middle of the chunk. Keep the remainder rather than re-fetching a handed-back tail.
    let mut pending = bytes::Bytes::new();

    // Resume seam check: the first bytes of a resumed reply must reproduce the bytes already stored
    // just before the resume position. A fresh piece has an empty window and is left as it was;
    // a missing reference file passes. Nothing is written until the window has been compared.
    let fetch_start = {
        let b = bounds.lock().unwrap_or_else(|p| p.into_inner());
        b.current_offset
    };
    let overlap = fetch_start.saturating_sub(request_start);
    if overlap > 0 {
        let expected = read_seam_reference(part_path.as_deref(), request_start, overlap).await;
        let mut prefix = Vec::with_capacity(overlap as usize);
        while (prefix.len() as u64) < overlap {
            match tokio::time::timeout(stall_timeout, stream.next()).await {
                Err(_) => {
                    drop(stream);
                    let _ = writer_tx.send(WriterCommand::Stalled { start }).await;
                    return;
                }
                Ok(None) => {
                    drop(stream);
                    let _ = writer_tx
                        .send(WriterCommand::Failed {
                            start,
                            error: DownloadError::Truncated,
                        })
                        .await;
                    return;
                }
                Ok(Some(Err(e))) => {
                    drop(stream);
                    let _ = writer_tx
                        .send(WriterCommand::Failed {
                            start,
                            error: DownloadError::from_reqwest(e),
                        })
                        .await;
                    return;
                }
                Ok(Some(Ok(bytes))) => {
                    if bytes.is_empty() {
                        continue;
                    }
                    let need = overlap as usize - prefix.len();
                    let take = need.min(bytes.len());
                    prefix.extend_from_slice(&bytes[..take]);
                    if take < bytes.len() {
                        pending = bytes.slice(take..);
                    }
                }
            }
        }
        if let Some(expected) = expected {
            if prefix.as_slice() != &expected[..] {
                drop(stream);
                let _ = event_tx
                    .send(ActorEvent::WorkerSeamMismatch { start })
                    .await;
                return;
            }
        }
    }
    let _ = event_tx.send(ActorEvent::WorkerStreaming { start }).await;

    loop {
        // The dialog's budget is spent: stop polling the body and leave the response open until
        // Start lifts the cap. The writer has already drained everything it accepted; this is the
        // backpressure that stops the disk from growing (P-37, ADR-0058).
        loop {
            let parked = *park_rx.borrow();
            if !parked {
                break;
            }
            if park_rx.changed().await.is_err() {
                return;
            }
        }
        while !pending.is_empty() {
            let (offset, take) = {
                let mut b = bounds.lock().unwrap_or_else(|p| p.into_inner());
                let available = (b.current_end + 1).saturating_sub(b.current_offset);
                let take = (pending.len() as u64).min(available);
                if take == 0 {
                    (0, 0)
                } else {
                    let offset = b.current_offset;
                    b.current_offset += take;
                    (offset, take)
                }
            };
            if take == 0 {
                break;
            }
            job_limiter.acquire(take).await;
            engine.global_limiter.acquire(take).await;
            let to_send = pending.slice(..take as usize);
            pending = pending.slice(take as usize..);
            if writer_tx
                .send(WriterCommand::Write {
                    start,
                    offset,
                    data: to_send,
                })
                .await
                .is_err()
            {
                return;
            }
        }
        // A split lowered this worker's end while its response still holds the child's first
        // bytes. Read a 64-byte window past the new end and report it; the child's own copy is
        // compared with it once written (ADR-0075). Keep the bytes in `pending` so
        // a handed-back range can still write them without re-fetching.
        let split_at = {
            let mut b = bounds.lock().unwrap_or_else(|p| p.into_inner());
            if b.split_tail && b.current_offset > b.current_end {
                b.split_tail = false;
                Some(b.current_end + 1)
            } else {
                None
            }
        };
        if let Some(at) = split_at {
            let mut tail = Vec::with_capacity(crate::SEAM_CHECK_BYTES as usize);
            if !pending.is_empty() {
                // A chunk already crossed the new end: those unread bytes are the tail. Do not
                // read again, and keep them in `pending` in order for a handed-back range.
                let take = (crate::SEAM_CHECK_BYTES as usize).min(pending.len());
                tail.extend_from_slice(&pending[..take]);
            } else {
                let mut extra = bytes::Bytes::new();
                while (tail.len() as u64) < crate::SEAM_CHECK_BYTES {
                    match tokio::time::timeout(stall_timeout, stream.next()).await {
                        Ok(Some(Ok(chunk))) if !chunk.is_empty() => {
                            let need = crate::SEAM_CHECK_BYTES as usize - tail.len();
                            let take = need.min(chunk.len());
                            tail.extend_from_slice(&chunk[..take]);
                            if take < chunk.len() {
                                extra = chunk.slice(take..);
                                break;
                            }
                        }
                        Ok(Some(Ok(_))) => continue,
                        Ok(Some(Err(_))) | Ok(None) | Err(_) => break,
                    }
                }
                if !tail.is_empty() {
                    let mut combined = Vec::with_capacity(tail.len() + extra.len());
                    combined.extend_from_slice(&tail);
                    combined.extend_from_slice(&extra);
                    pending = bytes::Bytes::from(combined);
                }
            }
            if !tail.is_empty() {
                let _ = event_tx
                    .send(ActorEvent::WorkerSeamTail {
                        start,
                        at,
                        bytes: bytes::Bytes::from(tail),
                    })
                    .await;
            } else {
                // The response had no bytes past the new end: trivial pass, no seam to compare.
                // Release the held response so the
                // parent finishes instead of waiting forever (ADR-0077).
                let mut b = bounds.lock().unwrap_or_else(|p| p.into_inner());
                b.hold_for_seam = false;
                b.asked_end = b.current_end;
                drop(b);
            }
        }
        let notified = shrink_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let (reached_end, extendable) = {
            let mut b = bounds.lock().unwrap_or_else(|p| p.into_inner());
            let reached = b.current_offset > b.current_end;
            let ext = b.current_end < b.asked_end;
            if reached && ext {
                b.holding = true;
            }
            (reached, ext)
        };
        if reached_end {
            if !extendable {
                break;
            }
            // The slice is written while the adjacent split child is still connecting and has not
            // streamed a byte yet: hold the response open until that child either reaches streaming
            // (releasing this slot to steal new work) or is
            // refused (folding its tail back into this open body).
            notified.await;
            if let Ok(mut b) = bounds.lock() {
                b.holding = false;
            }
            continue;
        }

        tokio::select! {
            biased;
            _ = shrink_notify.notified() => {
                continue;
            }
            chunk_res = tokio::time::timeout(stall_timeout, stream.next()) => {
                match chunk_res {
                    Err(_) => {
                        drop(stream);
                        let _ = writer_tx.send(WriterCommand::Stalled { start }).await;
                        return;
                    }
                    Ok(None) => {
                        let (incomplete, open_ended, current_offset) = {
                            let b = bounds.lock().unwrap_or_else(|p| p.into_inner());
                            (
                                b.current_offset <= b.current_end,
                                b.open_ended,
                                b.current_offset,
                            )
                        };
                        drop(stream);
                        if incomplete && !open_ended {
                            let _ = writer_tx
                                .send(WriterCommand::Failed {
                                    start,
                                    error: DownloadError::Truncated,
                                })
                                .await;
                        } else {
                            if is_fragment && open_ended {
                                let _ = writer_tx
                                    .send(WriterCommand::FragmentLength {
                                        start,
                                        len: current_offset,
                                    })
                                    .await;
                            }
                            let _ = writer_tx.send(WriterCommand::Finished { start }).await;
                        }
                        return;
                    }
                    Ok(Some(Err(e))) => {
                        drop(stream);
                        let _ = writer_tx
                            .send(WriterCommand::Failed {
                                start,
                                error: DownloadError::from_reqwest(e),
                            })
                            .await;
                        return;
                    }
                    Ok(Some(Ok(bytes))) => {
                        if !bytes.is_empty() {
                            // A chunk can cross the commit window and the rest of it must not be
                            // dropped: with a normal split the child re-fetches that range, but a
                            // handed-back tail is never re-requested. Keep the remainder and let
                            // the loop top write it, now or after the window grows.
                            pending = bytes;
                        }
                    }
                }
            }
        }
    }

    // Release or recycle the HTTP stream BEFORE notifying the actor that this worker is
    // finished (P-35). On natural completion (`current_end == fetch_end`), polling once and
    // dropping `stream` ensures hyper has returned the warm keep-alive socket to reqwest's
    // idle pool before `schedule_workers` spawns the replacement worker. On a mid-stream split
    // (`current_end < fetch_end`), dropping `stream` tears down the dirty socket immediately
    // instead of returning it to a keep-alive pool.
    let natural_eof = {
        let b = bounds.lock().unwrap_or_else(|p| p.into_inner());
        b.current_end == fetch_end
    };
    if natural_eof {
        let _ = futures_util::FutureExt::now_or_never(stream.next());
    }
    drop(stream);
    let _ = writer_tx.send(WriterCommand::Finished { start }).await;
}

/// Reads the bytes a resumed reply must reproduce at the seam, or `None` when the part file
/// cannot supply them. Treat a reference file that cannot be opened as a pass, not a failure.
pub(super) async fn read_seam_reference(
    path: Option<&Path>,
    at: u64,
    len: u64,
) -> Option<bytes::Bytes> {
    let path = path?;
    let mut file = tokio::fs::File::open(path).await.ok()?;
    file.seek(std::io::SeekFrom::Start(at)).await.ok()?;
    let mut buf = vec![0u8; len as usize];
    file.read_exact(&mut buf).await.ok()?;
    Some(bytes::Bytes::from(buf))
}

#[cfg(test)]
mod tests {
    use super::add_range;

    #[test]
    fn a_run_list_merges_neighbours_and_keeps_gaps() {
        let mut runs = Vec::new();
        add_range(&mut runs, 0, 10);
        add_range(&mut runs, 10, 20);
        assert_eq!(runs, vec![(0, 20)]);

        add_range(&mut runs, 40, 50);
        assert_eq!(runs, vec![(0, 20), (40, 50)]);

        add_range(&mut runs, 20, 40);
        assert_eq!(runs, vec![(0, 50)], "adjacent ranges join into one");

        add_range(&mut runs, 5, 15);
        assert_eq!(runs, vec![(0, 50)], "an enclosed range changes nothing");
    }
}
