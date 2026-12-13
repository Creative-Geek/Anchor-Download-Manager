//! The one transfer loop: every shape of a download body, stored plans and live responses.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::mpsc;
use url::Url;

use crate::conns::{ConnectionBudget, schedule_workers};
use crate::segments::{ConnectionState, ConnectionTelemetry, SegState, SegmentTable};
use crate::store::StoredSegment;
use crate::{AdoptRequest, DownloadError, FailKind, JobState, Progress};

use super::adopt::part_path_for;
use super::writer::{
    ActorEvent, WorkerBounds, WorkerHandle, WriterCommand, dialog_park_at, positional_writer,
    spawn_response_worker,
};
use super::{Actor, Command, PendingRelocate};

/// Publish the dialog's park state to every worker: once the write budget has spent its trickle
/// stretch, the readers stop polling their bodies and the responses stay open (P-37, ADR-0058).
fn refresh_park(tx: &tokio::sync::watch::Sender<bool>, cap: Option<u64>, table: &SegmentTable) {
    let parked = cap.is_some_and(|cap| table.total_done() >= dialog_park_at(cap));
    if *tx.borrow() != parked {
        tx.send_replace(parked);
    }
}

/// One DEBUG line every time the pass's workers drop to zero streaming while the table still
/// holds unfinished ranges — the shape of a "free" second where nothing is written and the
/// download window shows conns=0. `why` names what the scheduler had available at that instant.
fn log_zero_streaming(
    job_id: &str,
    why: &str,
    active: usize,
    streaming: usize,
    held: bool,
    table: &SegmentTable,
) {
    if streaming > 0 {
        return;
    }
    let idle_worth: Vec<u64> = table
        .segments()
        .iter()
        .filter(|s| s.state == SegState::Idle && !s.is_complete())
        .map(|s| s.start + s.done)
        .collect();
    tracing::debug!(
        job_id = %job_id,
        idle_reason = why,
        workers = active,
        held,
        idle_fetch_starts = ?idle_worth,
        "no streaming workers while work remains"
    );
}

impl Actor {
    /// Releases every worker that is parked at its slice end when nothing else is in flight. A
    /// survivor holding an open body with no work left would otherwise keep the only connection
    /// while a refused range waits for a slot; release a finished slot and retry the range
    /// (ADR-0050, ADR-0082).
    fn release_parked_workers(active_workers: &std::collections::HashMap<u64, WorkerHandle>) {
        let all_parked = !active_workers.is_empty()
            && active_workers.values().all(|w| {
                let b = w.bounds.lock().unwrap_or_else(|p| p.into_inner());
                b.holding && b.current_offset > b.current_end
            });
        if !all_parked {
            return;
        }
        for w in active_workers.values() {
            let mut b = w.bounds.lock().unwrap_or_else(|p| p.into_inner());
            b.asked_end = b.current_end;
            drop(b);
            w.shrink_notify.notify_one();
        }
    }

    /// Folds a refused child's range back into the connection below it when that connection still
    /// holds its response open at its slice end (idle-slot handoff).
    /// Returns the survivor's new end, or `None` when nothing can carry the tail and the pass must
    /// fall back.
    fn hand_back_tail(
        table: &mut SegmentTable,
        active_workers: &mut std::collections::HashMap<u64, WorkerHandle>,
        start: u64,
        only_if_holding: bool,
    ) -> Option<u64> {
        let pred_start = table
            .segments()
            .iter()
            .find(|s| s.end.saturating_add(1) == start)
            .map(|s| s.start)?;
        let child_end = table
            .segments()
            .iter()
            .find(|s| s.start == start)
            .map(|s| s.end)?;
        let w = active_workers.get(&pred_start)?;
        let (usable, holding) = {
            let b = w.bounds.lock().unwrap_or_else(|p| p.into_inner());
            let at_edge = b.holding || b.current_offset <= b.current_end + 1;
            (
                child_end <= b.asked_end && at_edge && (!only_if_holding || b.holding),
                b.holding,
            )
        };
        if !usable {
            return None;
        }
        let end = table.merge_tail(start, holding)?;
        let mut b = w.bounds.lock().unwrap_or_else(|p| p.into_inner());
        b.current_end = end;
        drop(b);
        if let Some((_, seg)) = table.find_by_start_mut(pred_start) {
            seg.state = SegState::Active(w.slot);
        }
        // The reader stopped at its slice end and holds the response open: this is its only
        // wake-up.
        w.shrink_notify.notify_one();
        Some(end)
    }

    /// Once a child at `start` is streaming its own `206` body (or has written bytes that cannot
    /// be folded back), no connection below `start` can ever fold across `start` again. Clamping
    /// `asked_end` to `start - 1` wakes a parent that already finished its
    /// slice so it emits `WorkerFinished` and reuses its slot to split remaining work.
    ///
    /// The direct parent is left open while its split seam is still pending: if that seam fails,
    /// the collapse needs this very response to carry the rest of the file from the same revision
    /// (ADR-0077). Slot 0 is kept alive for the same reason.
    fn clamp_predecessors_at(
        active_workers: &std::collections::HashMap<u64, WorkerHandle>,
        start: u64,
        pending_seams: &HashMap<u64, (u64, Vec<u8>)>,
    ) {
        if start == 0 {
            return;
        }
        let max_end = start - 1;
        for (&pred_start, pred) in active_workers {
            if pred.slot == 0 {
                // Connection 0 is the open-ended survivor (ADR-0080): its asked_end covers the file end so a refused or failed child can fold its
                // tail back into it.
                continue;
            }
            if pred_start < start {
                let mut b = pred.bounds.lock().unwrap_or_else(|p| p.into_inner());
                if b.hold_for_seam
                    || (pending_seams.contains_key(&start)
                        && b.current_end.saturating_add(1) == start)
                {
                    continue;
                }
                if b.asked_end > max_end {
                    b.asked_end = max_end.max(b.current_end);
                    drop(b);
                    pred.shrink_notify.notify_one();
                }
            }
        }
    }

    /// A split child ended before its first bytes were checked. Treat an empty child as a pass,
    /// drop the pending tail, and release the parent's held response (ADR-0077).
    fn drop_pending_seam(
        active_workers: &std::collections::HashMap<u64, WorkerHandle>,
        seam_tails: &mut HashMap<u64, (u64, Vec<u8>)>,
        start: u64,
    ) {
        seam_tails.remove(&start);
        // A split arms the parent's hold before the child can stream. If this child ended before
        // its seam was checked, release that hold so the response can finish (treat an empty child
        // as a pass; ADR-0077).
        let mut released = false;
        for w in active_workers.values() {
            let mut b = w.bounds.lock().unwrap_or_else(|p| p.into_inner());
            if b.hold_for_seam && b.current_end.saturating_add(1) == start {
                b.hold_for_seam = false;
                released = true;
            }
        }
        if released {
            Self::clamp_predecessors_at(active_workers, start, seam_tails);
        }
    }

    /// When segment `start` finishes writing its slice (`seg.is_complete()`), run the slice-end
    /// check: if the adjacent next segment is idle and untouched, fold it back into
    /// `start` immediately; otherwise, unless an untouched child is still connecting on that
    /// adjacent segment, release `start` so its worker finishes and frees its slot.
    fn settle_completed_slice(
        table: &mut SegmentTable,
        active_workers: &mut std::collections::HashMap<u64, WorkerHandle>,
        start: u64,
        seg_end: u64,
        pending_seams: &HashMap<u64, (u64, Vec<u8>)>,
    ) {
        if table.is_fragmented() {
            return;
        }
        let next_start = seg_end.saturating_add(1);
        if Self::hand_back_tail(table, active_workers, next_start, false).is_some() {
            return;
        }
        let child_connecting = table.segments().iter().any(|s| {
            s.start == next_start
                && !s.is_complete()
                && s.done == 0
                && active_workers
                    .get(&next_start)
                    .is_some_and(|w| !w.streaming)
        });
        if !child_connecting && let Some(w) = active_workers.get(&start) {
            let mut b = w.bounds.lock().unwrap_or_else(|p| p.into_inner());
            // The split seam for this child is still pending: keep the response open so a
            // mismatch can collapse onto it (ADR-0077).
            if b.hold_for_seam
                || (pending_seams.contains_key(&next_start)
                    && b.current_end.saturating_add(1) == next_start)
            {
                return;
            }
            if b.asked_end > b.current_end {
                b.asked_end = b.current_end;
                drop(b);
                w.shrink_notify.notify_one();
            }
        }
    }

    async fn drain_writer(
        event_rx: &mut mpsc::Receiver<ActorEvent>,
        table: &mut SegmentTable,
        job_segments: &mut Vec<StoredSegment>,
        job_connections: &mut [ConnectionTelemetry],
    ) -> Result<(), DownloadError> {
        while let Some(ev) = event_rx.recv().await {
            match ev {
                ActorEvent::Written { start, offset, len } => {
                    if let Some((_, seg)) = table.find_by_start_mut(start) {
                        let expected_offset = if seg.is_fragment() {
                            seg.done
                        } else {
                            seg.start + seg.done
                        };
                        if offset == expected_offset {
                            let available = if seg.is_fragment() {
                                seg.frag_len.unwrap_or(u64::MAX).saturating_sub(seg.done)
                            } else {
                                seg.len().saturating_sub(seg.done)
                            };
                            let take = len.min(available);
                            if take > 0 {
                                if let SegState::Active(slot) = seg.state {
                                    if let Some(conn) = job_connections.get_mut(slot) {
                                        conn.downloaded += take;
                                    }
                                }
                                seg.done += take;
                                if seg.is_complete() {
                                    seg.state = SegState::Complete;
                                }
                            }
                        }
                    }
                    *job_segments = table.to_stored();
                }
                ActorEvent::Synced(res) => {
                    return res;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Compares a split parent's read-ahead with the child's stored bytes. `None` when the file
    /// cannot supply them yet (the caller keeps the tail and waits for the write).
    async fn compare_seam_bytes(path: &Path, at: u64, expected: &[u8], want: u64) -> Option<bool> {
        let mut file = tokio::fs::File::open(path).await.ok()?;
        file.seek(std::io::SeekFrom::Start(at)).await.ok()?;
        let mut got = vec![0u8; want as usize];
        file.read_exact(&mut got).await.ok()?;
        Some(got.as_slice() == &expected[..want as usize])
    }

    /// Ends the pass because the source is not the file the job started against: the workers are
    /// stopped, the bytes already written are kept and checkpointed, and the row is put in `state`
    /// with `detail`. Used by the refresh path (401/403/410, 404/416), by a reply whose
    /// `Last-Modified` no longer matches what the job recorded (G18, ADR-0070), and by a seam
    /// mismatch (ADR-0074/0075).
    #[allow(clippy::too_many_arguments)]
    async fn end_pass_for_source(
        &mut self,
        table: &mut SegmentTable,
        active_workers: &mut HashMap<u64, WorkerHandle>,
        writer_tx: mpsc::Sender<WriterCommand>,
        event_rx: &mut mpsc::Receiver<ActorEvent>,
        park_tx: tokio::sync::watch::Sender<bool>,
        writer_handle: tokio::task::JoinHandle<()>,
        state: JobState,
        detail: String,
        finish: Option<DownloadError>,
    ) -> Result<bool, DownloadError> {
        for (_, w) in active_workers.drain() {
            if let Some(conn) = self.job.connections.get_mut(w.slot) {
                conn.state = ConnectionState::Disconnected;
            }
            w.abort_handle.abort();
        }
        let _ = park_tx.send_replace(false);
        let _ = writer_tx.send(WriterCommand::Sync).await;
        drop(writer_tx);
        let sync = Self::drain_writer(
            event_rx,
            table,
            &mut self.job.segments,
            &mut self.job.connections,
        )
        .await;
        // ADR-0098: a failed flush leaves the last durable plan in place; the table is not saved.
        if sync.is_ok() {
            let _ = self.store_plan(table.to_stored());
        } else {
            self.job.segments = self.durable_segments.clone();
        }
        let _ = writer_handle.await;
        self.set_state(state, Some(detail));
        self.publish();
        if let Some(err) = finish {
            self.finish_all(Err(err));
        }
        Ok(false)
    }

    /// Drop branch after a seam collision. With a verified `keep`, the prefix stays and the
    /// single connection starts there (ADR-0098); otherwise the job starts over from byte 0 on
    /// one connection and single-stream mode stays latched. The pass ends here; the attempt loop
    /// begins a fresh one from the saved plan (ADR-0078).
    #[allow(clippy::too_many_arguments)]
    async fn end_pass_for_restart(
        &mut self,
        table: &mut SegmentTable,
        active_workers: &mut HashMap<u64, WorkerHandle>,
        writer_tx: mpsc::Sender<WriterCommand>,
        event_rx: &mut mpsc::Receiver<ActorEvent>,
        park_tx: tokio::sync::watch::Sender<bool>,
        writer_handle: tokio::task::JoinHandle<()>,
        keep: Option<u64>,
    ) -> Result<bool, DownloadError> {
        for (_, w) in active_workers.drain() {
            if let Some(conn) = self.job.connections.get_mut(w.slot) {
                conn.state = ConnectionState::Disconnected;
            }
            w.abort_handle.abort();
        }
        let _ = park_tx.send_replace(false);
        let _ = writer_tx.send(WriterCommand::Sync).await;
        drop(writer_tx);
        let _ = Self::drain_writer(
            event_rx,
            table,
            &mut self.job.segments,
            &mut self.job.connections,
        )
        .await;
        let _ = writer_handle.await;
        if let Some(keep) = keep
            && let Some(plan) = Self::rewind_plan(table, keep)
        {
            // ADR-0098: the prefix at `keep` was verified against the server, so the prefix and
            // the tail are one revision. Keep it and continue on one connection from there.
            self.job.segments = plan.clone();
            self.single_stream = true;
            self.notice = Some(crate::NOTICE_SINGLE_STREAM);
            self.seam_failures = 0;
            let _ = self.store_plan(plan);
            self.publish();
            return Ok(false);
        }
        self.reset_segments().await?;
        self.single_stream = true;
        self.notice = Some(crate::NOTICE_SINGLE_STREAM);
        self.publish();
        Ok(false)
    }

    /// The plan after a verified rewind: the written prefix from byte 0, then one segment for the
    /// rest. Only segments whose bytes really complete are kept complete; a partial segment is
    /// truncated at `keep`. The bytes between `keep` and the old seam are re-downloaded.
    fn rewind_plan(table: &SegmentTable, keep: u64) -> Option<Vec<StoredSegment>> {
        let total = table.total_len();
        if keep == 0 || keep >= total {
            return None;
        }
        let mut plan = Vec::new();
        for s in table.segments() {
            if s.start >= keep {
                break;
            }
            let end = s.end.min(keep - 1);
            if end < s.start {
                break;
            }
            plan.push(StoredSegment::from_row(s.start, end, end - s.start + 1));
        }
        plan.push(StoredSegment::from_row(keep, total - 1, 0));
        Some(plan)
    }

    /// A rewind point is safe when the 64 bytes just below it on disk still match the server's
    /// current bytes there. A hole left by a full volume matches below its edge; a changed file
    /// does not match anywhere, so the caller falls through to the restart.
    async fn rewind_point_matches(&self, keep: u64) -> bool {
        if keep == 0 {
            return false;
        }
        let seam = crate::SEAM_CHECK_BYTES.min(keep);
        let at = keep - seam;
        let Some(expected) =
            super::writer::read_seam_reference(Some(&self.job.part_path), at, seam).await
        else {
            return false;
        };
        let Ok(url) = Url::parse(&self.job.url) else {
            return false;
        };
        let range = format!("bytes={at}-{}", keep - 1);
        let Ok((response, _, _)) = self
            .engine
            .send_following_with_post(
                &url,
                Some(&range),
                &self.headers,
                self.job.post_data.as_deref(),
                self.job.post_content_type.as_deref(),
            )
            .await
        else {
            return false;
        };
        if response.status() != reqwest::StatusCode::PARTIAL_CONTENT {
            return false;
        }
        let mut stream = response.bytes_stream();
        let mut got = Vec::with_capacity(seam as usize);
        while (got.len() as u64) < seam {
            match futures_util::StreamExt::next(&mut stream).await {
                Some(Ok(chunk)) => got.extend_from_slice(&chunk),
                _ => return false,
            }
        }
        got.truncate(seam as usize);
        got.as_slice() == expected.as_ref()
    }

    /// The rewind target for a resume-seam mismatch: the end of the contiguous prefix from byte
    /// 0, stepped back until the bytes below the point match the server. A later segment's failure
    /// cannot skip an earlier hole; the single stream starts at the first gap and rebuilds
    /// everything after it. `None` means every step disagreed, which is what a changed file looks
    /// like.
    async fn seam_rewind_target(&self, table: &SegmentTable) -> Option<u64> {
        let first = table.segments().iter().find(|s| s.done < s.len())?;
        let prefix_end = first.start.saturating_add(first.done);
        // 64 KiB is one write's worth of doubt; a bigger hole costs a bigger step (up to 32 MiB
        // on the fourth), and a changed file fails every step and falls through to the restart.
        let mut step = 64 * 1024u64;
        for _ in 0..4 {
            let keep = prefix_end.saturating_sub(step).max(first.start);
            if keep > 0 && self.rewind_point_matches(keep).await {
                return Some(keep);
            }
            if keep <= first.start {
                break;
            }
            step = step.saturating_mul(8);
        }
        None
    }

    /// Single-stream collapse after a split-seam mismatch (keeps slot 0 and pins its end to
    /// `size-1`). The first connection's open response
    /// is extended to the file end, every other connection is dropped, and the pass keeps running:
    /// the bytes already written are kept and the tail arrives from the same stream, so the file
    /// stays one revision (ADR-0077).
    ///
    /// Returns `false` when no open first response reaches the file end. A fresh tail would then
    /// be the server's CURRENT revision, which can differ from the kept prefix: the caller asks
    /// the corruption restart prompt instead of risking a mixed file (ADR-0078).
    async fn collapse_to_single_stream(
        &mut self,
        table: &mut SegmentTable,
        active_workers: &mut HashMap<u64, WorkerHandle>,
        seam_tails: &mut HashMap<u64, (u64, Vec<u8>)>,
        budget: &mut ConnectionBudget,
        keep: u64,
    ) -> Result<bool, DownloadError> {
        let file_end = table
            .segments()
            .last()
            .map(|s| s.end)
            .unwrap_or_else(|| table.total_len().saturating_sub(1));

        // Keep slot 0 only while it is streaming and owns the first chunk. Here that is the
        // worker at start 0 whose own request still reaches the file end; its open body carries
        // the tail, so the bytes above the seam are the same revision as the prefix.
        let survivor = active_workers.get(&0).and_then(|w| {
            let b = w.bounds.lock().unwrap_or_else(|p| p.into_inner());
            (b.asked_end >= file_end && b.current_offset <= keep)
                // `current_offset` is the exact write position of the open response. The table
                // must agree with it, or its `Written` events would be discarded.
                .then_some((w.slot, w.shrink_notify.clone(), b.current_offset))
        });
        let Some((slot, notify, survivor_offset)) = survivor else {
            return Ok(false);
        };

        // Drop every other connection. Their bytes above `keep` are overwritten by the survivor,
        // so a stale revision cannot be stitched into the finished file.
        for w in active_workers.values() {
            if w.slot == slot {
                continue;
            }
            if let Some(conn) = self.job.connections.get_mut(w.slot) {
                conn.state = ConnectionState::Disconnected;
            }
            w.abort_handle.abort();
        }
        active_workers.retain(|_, w| w.slot == slot);

        {
            let w = active_workers
                .get(&0)
                .ok_or_else(|| DownloadError::Io("the surviving connection disappeared".into()))?;
            let mut b = w.bounds.lock().unwrap_or_else(|p| p.into_inner());
            b.current_end = file_end;
            b.asked_end = b.asked_end.max(file_end);
            b.split_tail = false;
            b.hold_for_seam = false;
            b.holding = false;
        }
        notify.notify_one();
        table.collapse_into_first(survivor_offset, slot)?;

        seam_tails.clear();
        budget.collapse_to_one();
        self.single_stream = true;
        self.notice = Some(crate::NOTICE_SINGLE_STREAM);
        self.seam_failures = 0;
        self.job.segments = stored_segments_for_snapshot(table, active_workers);
        // Flush first, then commit (ADR-0098); a failed flush keeps the last durable plan.
        let _ = self.fsync_checkpoint().await;
        self.publish();
        tracing::warn!(
            job_id = %self.job.id,
            kept = survivor_offset,
            "a split seam collapsed the download to one connection; bytes kept"
        );
        Ok(true)
    }

    /// The one transfer loop (ADR-0058). `response` is the pass's first reply and becomes worker 0;
    /// it is never re-requested. `live_offset` is where its body starts: 0 for a fresh plain `GET`,
    /// the checkpoint offset for a resumed `bytes=<offset>-` reply. The table is the stored plan
    /// (one segment for a fresh job or a single-prefix resume, several for a piece-by-piece resume),
    /// or one open-ended segment when the total is not known yet. Every other connection starts from
    /// a slice of that table, under the one ramp gate (ADR-0082).
    pub(super) async fn transfer_pass(
        &mut self,
        response: reqwest::Response,
        live_offset: u64,
        request_start: u64,
    ) -> Result<bool, DownloadError> {
        let total = self.job.total_len;
        let open_ended = total.is_none();
        let table_len = total.unwrap_or(u64::MAX);
        tracing::info!(
            job_id = %self.job.id,
            live_offset,
            open_ended,
            segments = self.job.segments.len(),
            done = table_total(&self.job.segments),
            dialog_cap = self.dialog_cap.is_some(),
            "transfer pass starts"
        );

        let mut table = if open_ended {
            let mut table = SegmentTable::open_ended();
            if let Some(seg) = table.segments_mut().first_mut() {
                // Bytes already on disk are part of the unknown total; the body writes on
                // from here, so the segment's `done` starts at the offset too.
                seg.done = live_offset;
            }
            table
        } else {
            SegmentTable::from_stored(table_len, &self.job.segments)?
        };
        if table.is_complete() {
            tracing::info!(job_id = %self.job.id, "transfer pass ends: table already complete at entry");
            self.publish_final().await?;
            return Ok(false);
        }

        if open_ended {
            let Some(seg) = table.segments_mut().first_mut() else {
                return Err(DownloadError::Io(
                    "the open-ended table has no segment".into(),
                ));
            };
            seg.state = SegState::Active(0);
        } else {
            let idx = table
                .segments()
                .iter()
                .position(|s| !s.is_complete() && s.start <= live_offset && live_offset <= s.end)
                .ok_or_else(|| {
                    DownloadError::Io(
                        "the stored plan does not cover the live response's offset".into(),
                    )
                })?;
            let seg = &mut table.segments_mut()[idx];
            if seg.start.saturating_add(seg.done) != live_offset {
                return Err(DownloadError::Io(
                    "the stored plan does not match the live response's offset".into(),
                ));
            }
            seg.state = SegState::Active(0);
        }

        self.transfer_pass_with_table(table, Some(response), live_offset, request_start)
            .await
    }

    pub(super) async fn transfer_pass_with_table(
        &mut self,
        mut table: SegmentTable,
        response: Option<reqwest::Response>,
        live_offset: u64,
        request_start: u64,
    ) -> Result<bool, DownloadError> {
        let fragmented = table.is_fragmented();
        let total = self.job.total_len;
        let open_ended = !fragmented && total.is_none();
        if table.is_complete() {
            tracing::info!(job_id = %self.job.id, "transfer pass ends: table already complete at entry");
            self.publish_final().await?;
            return Ok(false);
        }

        let live_range = response.as_ref().and_then(|_| {
            table
                .segments()
                .iter()
                .find(|s| matches!(s.state, SegState::Active(0)))
                .map(|s| (s.start, s.end))
        });

        self.job.connections = if response.is_some() {
            vec![ConnectionTelemetry {
                id: 1,
                downloaded: live_offset,
                state: ConnectionState::Connecting,
            }]
        } else {
            Vec::new()
        };

        let file = tokio::fs::OpenOptions::new()
            .write(true)
            .open(&self.job.part_path)
            .await
            .map_err(|e| DownloadError::Io(e.to_string()))?;
        if let Some(total) = total {
            // A thin handoff starts its part file before the response declares a size. Once the
            // ramp knows `total`, size it now so a pause between worker writes leaves a file the
            // resume path accepts. An open-ended body has no total to size to; it grows with the
            // writes (ADR-0058). Mark it sparse first (ADR-0097): the length is a shape, and
            // only written ranges may cost the volume.
            if let Err(e) = crate::sparse::mark_sparse(&file) {
                tracing::debug!(
                    path = %self.job.part_path.display(),
                    error = %e,
                    "could not mark the part file sparse; it will be allocated as written"
                );
            }
            file.set_len(total).await.map_err(DownloadError::from_io)?;
        }

        let (writer_tx, writer_rx) = mpsc::channel(64);
        let (event_tx, mut event_rx) = mpsc::channel(64);
        let (cap_tx, cap_rx) = tokio::sync::watch::channel(self.dialog_cap);
        let (park_tx, park_rx) = tokio::sync::watch::channel(false);
        refresh_park(&park_tx, self.dialog_cap, &table);
        let initial_ranges = if fragmented {
            let mut ranges = Vec::new();
            let mut off = 0u64;
            for s in table.segments() {
                let Some(len) = s.frag_len else { break };
                if s.done > 0 {
                    ranges.push((off, off.saturating_add(s.done)));
                }
                off = off.saturating_add(len);
            }
            ranges
        } else {
            table
                .segments()
                .iter()
                .filter(|s| s.done > 0)
                .map(|s| (s.start, s.start.saturating_add(s.done)))
                .collect()
        };
        let initial_frag_lens: HashMap<u64, u64> = table
            .segments()
            .iter()
            .filter_map(|s| s.frag_len.map(|l| (s.start, l)))
            .collect();
        let writer_handle = tokio::spawn(positional_writer(
            file,
            self.job.part_path.clone(),
            total,
            table.total_done(),
            initial_ranges,
            fragmented,
            initial_frag_lens,
            cap_rx,
            park_rx.clone(),
            writer_rx,
            event_tx.clone(),
        ));

        let mut active_workers: HashMap<u64, WorkerHandle> = HashMap::new();
        // Split live responses whose read-ahead tail is waiting for the child's first bytes, keyed
        // by the child's start offset: `(parent's start, tail)` (ADR-0075/0077).
        // The parent's start lets the actor release that held response once the seam resolves.
        let mut seam_tails: HashMap<u64, (u64, Vec<u8>)> = HashMap::new();
        self.rate.reset_for_pass(table.total_done());
        let mut budget = ConnectionBudget::new(&self.engine, self.rate.clone());
        budget.post = self
            .job
            .post_data
            .as_ref()
            .map(|d| (d.clone(), self.job.post_content_type.clone()));
        if self.single_stream || (!fragmented && self.job.accepts_ranges == Some(false)) {
            // Single-stream mode survives the pass boundary: a paused/resumed job that already
            // collapsed never re-opens the connections that served mixed bytes (ADR-0077). A
            // non-range download is also strictly single-stream (ADR-0081).
            budget.collapse_to_one();
        }
        let mut reported = table.total_done();
        let mut bytes_since_checkpoint: u64 = 0;
        let mut sync_in_flight = false;

        let mut url =
            Url::parse(&self.job.url).map_err(|e| DownloadError::Network(e.to_string()))?;

        if let (Some(response), Some((start, fetch_end))) = (response, live_range) {
            // Slot 0's request is open-ended (GET or bytes=offset-), so its request asked for the
            // whole remainder of the file. `asked_end` covers the file end so a refused or failed
            // child can fold its tail back into slot 0 without a new request (ADR-0080).
            let total_end = total.map(|t| t.saturating_sub(1)).unwrap_or(fetch_end);
            let bounds = Arc::new(std::sync::Mutex::new(WorkerBounds {
                current_offset: live_offset,
                current_end: fetch_end,
                asked_end: total_end,
                holding: false,
                open_ended,
                split_tail: false,
                hold_for_seam: false,
            }));
            let shrink_notify = Arc::new(tokio::sync::Notify::new());
            // Quiet threshold for this first stream: 30 s, or 300 s when the task is
            // single-stream (ADR-0081).
            let stall_timeout = budget.stall_patience(self.engine.config.stall_timeout);
            let abort_handle = spawn_response_worker(
                self.engine.clone(),
                response,
                start,
                fetch_end,
                request_start,
                Some(self.job.part_path.clone()),
                writer_tx.clone(),
                event_tx.clone(),
                bounds.clone(),
                shrink_notify.clone(),
                stall_timeout,
                self.job_limiter.clone(),
                park_rx.clone(),
            );
            active_workers.insert(
                start,
                WorkerHandle {
                    slot: 0,
                    bounds,
                    shrink_notify,
                    abort_handle,
                    streaming: false,
                },
            );
        }

        let is_fragmented = table.is_fragmented();
        let has_ts_pattern = table.has_ts_pattern();
        let children_allowed_for = |job_total: Option<u64>, accepts_ranges: Option<bool>| {
            (accepts_ranges != Some(false) && job_total.is_some())
                || (is_fragmented && !has_ts_pattern)
        };

        schedule_workers(
            &mut table,
            &mut active_workers,
            &mut self.job.connections,
            &mut budget,
            children_allowed_for(self.job.total_len, self.job.accepts_ranges),
            &self.engine,
            &url,
            &self.headers,
            &self.job.part_path,
            &writer_tx,
            &event_tx,
            self.job_limiter.clone(),
            &park_rx,
        );
        self.job.segments = stored_segments_for_snapshot(&table, &active_workers);
        self.publish();

        // The 1 s progress floor (ADR-0051): armed by this pass and dropped with it, so a paused
        // or finished job never pings the GUI.
        let mut next_heartbeat = tokio::time::Instant::now() + crate::PROGRESS_HEARTBEAT;
        loop {
            tokio::select! {
                biased;
                _ = self.stop.changed() => {
                    tracing::info!(job_id = %self.job.id, done = table.total_done(), "transfer pass ends: engine stopping");
                    for (_, w) in active_workers.drain() {
                        w.abort_handle.abort();
                    }
                    let _ = park_tx.send_replace(false);
                    let _ = writer_tx.send(WriterCommand::Sync).await;
                    drop(writer_tx);
                    let sync = Self::drain_writer(
                        &mut event_rx,
                        &mut table,
                        &mut self.job.segments,
                        &mut self.job.connections,
                    )
                    .await;
                    // ADR-0098: the shutdown keeps only a plan the file backs.
                    if sync.is_ok() {
                        let _ = self.store_plan(table.to_stored());
                    } else {
                        self.job.segments = self.durable_segments.clone();
                    }
                    let _ = writer_handle.await;
                    return Ok(true);
                }
                _ = tokio::time::sleep_until(next_heartbeat) => {
                    // The heartbeat keeps a stalled job publishing so its figure decays and
                    // zeroes even when no write fires. The meter itself gates samples to a 100 ms
                    // report cadence; the write path publishes the fresh figure too.
                    self.publish();
                    if let Some(cb) = &self.progress {
                        cb(Progress {
                            downloaded: table.total_done(),
                            total: self.job.total_len,
                        });
                    }
                    next_heartbeat =
                        tokio::time::Instant::now() + crate::PROGRESS_HEARTBEAT;
                }
                cmd = self.rx.recv() => {
                    match cmd {
                        Some(Command::RestartCompleted(reply)) => {
                            // A running pass is not completed; the reset is a no-op here.
                            let _ = reply.send(self.restart_completed().await);
                            continue;
                        }
                        Some(Command::Adopt(req, reply)) => {
                            if self.pending_relocate.is_some() {
                                let _ = reply.send(Err(DownloadError::Io(
                                    "a file move is already in progress".into(),
                                )));
                                continue;
                            }
                            let new_part = part_path_for(&req.dest_dir, &self.job.id);
                            if new_part == self.job.part_path {
                                let res = self.apply_location(req, new_part);
                                if res.is_ok() {
                                    // Start lifts the dialog's budget immediately, waking any
                                    // in-flight trickle sleep without waiting behind queued writes.
                                    let _ = cap_tx.send(None);
                                }
                                self.publish();
                                let _ = reply.send(res);
                            } else {
                                // Lift the trickle while the writer drains its queue to reach the
                                // move; if the move fails, the cap is restored when `Relocated`
                                // reports the error.
                                let _ = cap_tx.send(None);
                                if writer_tx
                                    .send(WriterCommand::Relocate {
                                        new_path: new_part.clone(),
                                    })
                                    .await
                                    .is_err()
                                {
                                    let _ = cap_tx.send(self.dialog_cap);
                                    let _ = reply.send(Err(DownloadError::Io(
                                        "the writer stopped before the move".into(),
                                    )));
                                } else {
                                    // The writer answers with `Relocated`; the caller's reply waits
                                    // for it so Start stays disabled while the copy runs.
                                    self.pending_relocate = Some(PendingRelocate {
                                        dest_dir: req.dest_dir,
                                        part_path: new_part,
                                        file_name: req.file_name,
                                        checksum: req.checksum,
                                        reply,
                                    });
                                }
                            }
                            let _ = park_tx.send_replace(false);
                        }
                        Some(Command::Pause(reply)) => {
                            if self.pending_relocate.is_some() {
                                let _ = reply.send(Err(DownloadError::Io(
                                    "a file move is in progress".into(),
                                )));
                                continue;
                            }
                            tracing::info!(job_id = %self.job.id, done = table.total_done(), "transfer pass ends: pause");
                            for (_, w) in active_workers.drain() {
                                if let Some(conn) = self.job.connections.get_mut(w.slot) {
                                    conn.state = ConnectionState::Disconnected;
                                }
                                w.abort_handle.abort();
                            }
                            let _ = park_tx.send_replace(false);
                            let _ = writer_tx.send(WriterCommand::Sync).await;
                            drop(writer_tx);
                            let sync_res = Self::drain_writer(
                                &mut event_rx,
                                &mut table,
                                &mut self.job.segments,
                                &mut self.job.connections,
                            )
                            .await;
                            let _ = writer_handle.await;
                            let stored = table.to_stored();
                            // ADR-0098: only a plan the file backs can be saved. A failed flush
                            // keeps the last durable checkpoint and rolls the display back to it.
                            let cp_res = if sync_res.is_ok() {
                                self.store_plan(stored)
                            } else {
                                self.job.segments = self.durable_segments.clone();
                                sync_res
                            };
                            self.set_state(JobState::Paused, None);
                            self.publish();
                            let _ = reply.send(cp_res);
                            return Ok(false);
                        }
                        Some(Command::Queue(reply)) => {
                            if self.pending_relocate.is_some() {
                                let _ = reply.send(Err(DownloadError::Io(
                                    "a file move is in progress".into(),
                                )));
                                continue;
                            }
                            tracing::info!(job_id = %self.job.id, done = table.total_done(), "transfer pass ends: queue");
                            for (_, w) in active_workers.drain() {
                                if let Some(conn) = self.job.connections.get_mut(w.slot) {
                                    conn.state = ConnectionState::Disconnected;
                                }
                                w.abort_handle.abort();
                            }
                            let _ = park_tx.send_replace(false);
                            let _ = writer_tx.send(WriterCommand::Sync).await;
                            drop(writer_tx);
                            let sync_res = Self::drain_writer(
                                &mut event_rx,
                                &mut table,
                                &mut self.job.segments,
                                &mut self.job.connections,
                            )
                            .await;
                            let _ = writer_handle.await;
                            let stored = table.to_stored();
                            let cp_res = if sync_res.is_ok() {
                                self.store_plan(stored)
                            } else {
                                self.job.segments = self.durable_segments.clone();
                                sync_res
                            };
                            self.set_state(JobState::Queued, None);
                            self.publish();
                            let _ = reply.send(cp_res);
                            return Ok(false);
                        }
                        Some(Command::Cancel(reply)) => {
                            if self.pending_relocate.is_some() {
                                let _ = reply.send(Err(DownloadError::Io(
                                    "a file move is in progress".into(),
                                )));
                                continue;
                            }
                            for (_, w) in active_workers.drain() {
                                if let Some(conn) = self.job.connections.get_mut(w.slot) {
                                    conn.state = ConnectionState::Disconnected;
                                }
                                w.abort_handle.abort();
                            }
                            let _ = park_tx.send_replace(false);
                            drop(writer_tx);
                            let _ = writer_handle.await;
                            let _ = tokio::fs::remove_file(&self.job.part_path).await;
                            self.set_state(JobState::Cancelled, None);
                            self.publish();
                            self.finish_all(Err(DownloadError::Io("cancelled".into())));
                            let _ = reply.send(Ok(()));
                            return Ok(false);
                        }
                        Some(Command::Join(reply)) => {
                            self.joiners.push(reply);
                        }
                        Some(Command::Resume(reply)) => {
                            let _ = reply.send(Ok(()));
                        }
                        Some(Command::RestartFromZero { reply, .. }) => {
                            // The decision is only taken while the actor is idle in NeedsRestart;
                            // a pass that is still running has nothing to answer.
                            let _ = reply.send(Ok(()));
                        }
                        Some(Command::SetSpeedLimit(bytes_per_sec, reply)) => {
                            // Workers already running share this limiter, so the change bites
                            // without tearing the pass down (ADR-0015).
                            self.job_limiter.set_rate(bytes_per_sec);
                            let limit = (bytes_per_sec > 0).then_some(bytes_per_sec);
                            self.job.speed_limit = limit;
                            let res = self.store.set_speed_limit(&self.job.id, limit);
                            self.publish();
                            let _ = reply.send(res);
                        }
                        Some(Command::Refresh(req, reply)) => {
                            if self.pending_relocate.is_some() {
                                let _ = reply.send(Err(DownloadError::Io(
                                    "a file move is in progress".into(),
                                )));
                                continue;
                            }
                            tracing::info!(job_id = %self.job.id, done = table.total_done(), "transfer pass ends: refresh");
                            for (_, w) in active_workers.drain() {
                                if let Some(conn) = self.job.connections.get_mut(w.slot) {
                                    conn.state = ConnectionState::Disconnected;
                                }
                                w.abort_handle.abort();
                            }
                            let _ = park_tx.send_replace(false);
                            let _ = writer_tx.send(WriterCommand::Sync).await;
                            drop(writer_tx);
                            let sync = Self::drain_writer(
                                &mut event_rx,
                                &mut table,
                                &mut self.job.segments,
                                &mut self.job.connections,
                            )
                            .await;
                            let _ = writer_handle.await;
                            // ADR-0098: a refresh reads the part file, so it must not run on a
                            // plan the disk could not flush; report the flush error instead.
                            let res = match sync {
                                Ok(()) => match self.store_plan(table.to_stored()) {
                                    Ok(()) => self.apply_refresh(req).await,
                                    Err(e) => Err(e),
                                },
                                Err(e) => {
                                    self.job.segments = self.durable_segments.clone();
                                    Err(e)
                                }
                            };
                            let _ = reply.send(res);
                            return Ok(false);
                        }
                        None => {
                            tracing::info!(job_id = %self.job.id, done = table.total_done(), "transfer pass ends: actors dropped");
                            for (_, w) in active_workers.drain() {
                                w.abort_handle.abort();
                            }
                            let _ = park_tx.send_replace(false);
                            let _ = writer_tx.send(WriterCommand::Sync).await;
                            drop(writer_tx);
                            let sync = Self::drain_writer(
                                &mut event_rx,
                                &mut table,
                                &mut self.job.segments,
                                &mut self.job.connections,
                            )
                            .await;
                            if sync.is_ok() {
                                let _ = self.store_plan(table.to_stored());
                            } else {
                                self.job.segments = self.durable_segments.clone();
                            }
                            let _ = writer_handle.await;
                            return Ok(true);
                        }
                    }
                }
                _ = budget.wait_for_hold(), if budget.held() => {
                    tracing::debug!(
                        job_id = %self.job.id,
                        "budget hold released; scheduling resumes"
                    );
                    budget.clear_hold();
                    schedule_workers(
                        &mut table,
                        &mut active_workers,
                        &mut self.job.connections,
                        &mut budget,
                        children_allowed_for(self.job.total_len, self.job.accepts_ranges),
                        &self.engine,
                        &url,
                        &self.headers,
                        &self.job.part_path,
                        &writer_tx,
                        &event_tx,
                        self.job_limiter.clone(),
                            &park_rx,
                    );
                    self.job.segments = stored_segments_for_snapshot(&table, &active_workers);
                    self.publish();
                }
                ev = event_rx.recv() => {
                    let Some(ev) = ev else { break };
                    match ev {
                        ActorEvent::WorkerSeamTail { start, at, bytes } => {
                            if !active_workers.contains_key(&start) {
                                // A stale tail from a connection the collapse already dropped.
                                continue;
                            }
                            // The parent read ahead past its slice: compare its copy with the
                            // child's stored start. An empty child passes when it has no data yet,
                            // so store the tail and wait for the child's write.
                            let (done, end) = table
                                .segments()
                                .iter()
                                .find(|s| s.start == at)
                                .map(|s| (s.done, s.end))
                                .unwrap_or((0, at.saturating_sub(1)));
                            let want = (bytes.len() as u64).min(end.saturating_sub(at) + 1);
                            if want == 0 {
                                // The child's range is empty: there is no seam to compare, so
                                // release the parent's held response instead of leaving it open.
                                if let Some(w) = active_workers.get(&start) {
                                    let mut b =
                                        w.bounds.lock().unwrap_or_else(|p| p.into_inner());
                                    b.hold_for_seam = false;
                                    b.asked_end = b.current_end;
                                    drop(b);
                                    w.shrink_notify.notify_one();
                                }
                                continue;
                            }
                            if done < want {
                                seam_tails.insert(at, (start, bytes.to_vec()));
                                continue;
                            }
                            let same = Self::compare_seam_bytes(
                                &self.job.part_path, at, &bytes, want,
                            )
                            .await
                            .unwrap_or(true); // a missing reference file passes
                            if !same {
                                tracing::warn!(
                                    job_id = %self.job.id,
                                    parent = start,
                                    at,
                                    "the split response served different bytes at the seam"
                                );
                                let _ = self.fsync_checkpoint().await;
                                let collapsed = self
                                    .collapse_to_single_stream(
                                        &mut table,
                                        &mut active_workers,
                                        &mut seam_tails,
                                        &mut budget,
                                        at,
                                    )
                                    .await?;
                                if !collapsed {
                                    // Drop branch: no first connection is left to carry the tail, so
                                    // start over from zero on one connection.
                                    return self
                                        .end_pass_for_restart(
                                            &mut table,
                                            &mut active_workers,
                                            writer_tx,
                                            &mut event_rx,
                                            park_tx,
                                            writer_handle,
                                            None,
                                        )
                                        .await;
                                }
                                continue;
                            }
                            // The child already wrote its first bytes and the seam matched (or had
                            // no reference): release the parent's held response so it can finish.
                            if let Some(w) = active_workers.get(&start) {
                                let mut b = w
                                    .bounds
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner());
                                b.hold_for_seam = false;
                                b.asked_end = b.current_end;
                                drop(b);
                                w.shrink_notify.notify_one();
                            }
                        }
                        ActorEvent::Written { start, offset, len } => {
                            let active_slot = active_workers.get(&start).map(|w| w.slot);
                            let mut completed_end = None;
                            if let Some((_, seg)) = table.find_by_start_mut(start) {
                                let expected_offset = if seg.is_fragment() {
                                    seg.done
                                } else {
                                    seg.start + seg.done
                                };
                                if offset == expected_offset {
                                    let available = if seg.is_fragment() {
                                        seg.frag_len
                                            .unwrap_or(u64::MAX)
                                            .saturating_sub(seg.done)
                                    } else {
                                        seg.len().saturating_sub(seg.done)
                                    };
                                    let take = len.min(available);
                                    if take > 0 {
                                        let slot = active_slot.or(match seg.state {
                                            SegState::Active(s) => Some(s),
                                            _ => None,
                                        });
                                        if let Some(s) = slot {
                                            if let Some(conn) = self.job.connections.get_mut(s) {
                                                conn.downloaded += take;
                                            }
                                        }
                                        seg.done += take;
                                        if seg.is_complete() {
                                            seg.state = SegState::Complete;
                                            completed_end = Some(seg.end);
                                        }
                                        bytes_since_checkpoint += take;
                                    }
                                }
                            }
                            if let Some(seg_end) = completed_end {
                                Self::settle_completed_slice(
                                    &mut table,
                                    &mut active_workers,
                                    start,
                                    seg_end,
                                    &seam_tails,
                                );
                                if table.has_ts_pattern() {
                                    table.advance_ts_pattern();
                                }
                            }
                            self.update_hls_telemetry(&table);
                            self.job.segments = stored_segments_for_snapshot(&table, &active_workers);
                            self.publish();
                            refresh_park(&park_tx, self.dialog_cap, &table);
                            let cur_done = table.total_done();
                            if let Some(cb) = &self.progress {
                                if cur_done - reported >= crate::PROGRESS_STEP {
                                    cb(Progress {
                                        downloaded: cur_done,
                                        total: self.job.total_len.or(self.hls_estimated_total),
                                    });
                                    reported = cur_done;
                                }
                            }
                            if bytes_since_checkpoint >= self.engine.config.checkpoint_bytes
                                && !sync_in_flight
                                && writer_tx.send(WriterCommand::Sync).await.is_ok()
                            {
                                sync_in_flight = true;
                                bytes_since_checkpoint = 0;
                            }
                            // A split parent's read-ahead is waiting for this child's first
                            // bytes; compare as soon as they are written.
                            if let Some((parent, expected)) = seam_tails.get(&start).cloned() {
                                let (done, end) = table
                                    .segments()
                                    .iter()
                                    .find(|s| s.start == start)
                                    .map(|s| (s.done, s.end))
                                    .unwrap_or((0, start));
                                let want =
                                    (expected.len() as u64).min(end.saturating_sub(start) + 1);
                                if want > 0 && done >= want {
                                    let same = Self::compare_seam_bytes(
                                        &self.job.part_path,
                                        start,
                                        &expected,
                                        want,
                                    )
                                    .await
                                    .unwrap_or(true); // a missing reference is a pass
                                    seam_tails.remove(&start);
                                    if !same {
                                        tracing::warn!(
                                            job_id = %self.job.id,
                                            at = start,
                                            "the split response served different bytes at the seam"
                                        );
                                        let _ = self.fsync_checkpoint().await;
                                        let collapsed = self
                                            .collapse_to_single_stream(
                                                &mut table,
                                                &mut active_workers,
                                                &mut seam_tails,
                                                &mut budget,
                                                start,
                                            )
                                            .await?;
                                        if !collapsed {
                                            // Drop back to a fresh single-stream transfer from byte zero.
                                            return self
                                                .end_pass_for_restart(
                                                    &mut table,
                                                    &mut active_workers,
                                                    writer_tx,
                                                    &mut event_rx,
                                                    park_tx,
                                                    writer_handle,
                                                    None,
                                                )
                                                .await;
                                        }
                                        continue;
                                    }
                                    // The seam matched: the parent's open response is no longer
                                    // needed for a collapse, so let it finish.
                                    if let Some(w) = active_workers.get(&parent) {
                                        let mut b = w
                                            .bounds
                                            .lock()
                                            .unwrap_or_else(|p| p.into_inner());
                                        b.hold_for_seam = false;
                                        b.asked_end = b.current_end;
                                        drop(b);
                                        w.shrink_notify.notify_one();
                                    }
                                }
                            }
                            if table.is_complete() {
                                tracing::info!(job_id = %self.job.id, done = table.total_done(), "transfer pass ends: table complete (after write)");
                                for (_, w) in active_workers.drain() {
                                    if let Some(conn) = self.job.connections.get_mut(w.slot) {
                                        conn.state = ConnectionState::Completed;
                                    }
                                    w.abort_handle.abort();
                                }
                                let _ = park_tx.send_replace(false);
                                let _ = writer_tx.send(WriterCommand::Sync).await;
                                drop(writer_tx);
                                let sync = Self::drain_writer(
                                    &mut event_rx,
                                    &mut table,
                                    &mut self.job.segments,
                                    &mut self.job.connections,
                                )
                                .await;
                                let _ = writer_handle.await;
                                // ADR-0098: a file is complete only when its bytes are flushed.
                                // A full volume stops here as Failed(Disk) with the durable plan.
                                if let Err(e) = sync {
                                    self.job.segments = self.durable_segments.clone();
                                    return Err(e);
                                }
                                let _ = self.store_plan(table.to_stored());
                                if self.stopped() {
                                    return Ok(true);
                                }
                                if let Some(cb) = &self.progress {
                                    cb(Progress {
                                        downloaded: table.total_done(),
                                        total: self.job.total_len,
                                    });
                                }
                                self.publish_final().await?;
                                return Ok(false);
                            }
                        }
                        ActorEvent::WorkerStreaming { start } => {
                            let answered_probe = budget.probe_in_flight(active_workers.len());
                            if let Some(w) = active_workers.get_mut(&start) {
                                w.streaming = true;
                                if let Some(conn) = self.job.connections.get_mut(w.slot) {
                                    conn.state = ConnectionState::Receiving;
                                }
                            }
                            Self::clamp_predecessors_at(&active_workers, start, &seam_tails);
                            tracing::debug!(
                                job_id = %self.job.id,
                                start,
                                workers = active_workers.len(),
                                streaming = active_workers.values().filter(|w| w.streaming).count(),
                                "worker reached streaming"
                            );
                            if answered_probe {
                                // The re-probe connection is real: accept it and pace the next
                                // one (ADR-0016 decision 4).
                                budget.on_probe_accepted(self.engine.job_connection_limit());
                            }
                            schedule_workers(
                                &mut table,
                                &mut active_workers,
                                &mut self.job.connections,
                                &mut budget,
                                children_allowed_for(self.job.total_len, self.job.accepts_ranges),
                                &self.engine,
                                &url,
                                &self.headers,
                                &self.job.part_path,
                                &writer_tx,
                                &event_tx,
                                self.job_limiter.clone(),
                                    &park_rx,
                            );
                            self.job.segments = stored_segments_for_snapshot(&table, &active_workers);
                            self.publish();
                        }
                        ActorEvent::WorkerCookies { set_cookies } => {
                            if crate::hls::merge_set_cookie_values(&mut self.headers, &set_cookies)
                            {
                                let _ = self.store.update_url(
                                    &self.job.id,
                                    &self.job.url,
                                    &self.headers,
                                );
                            }
                        }
                        ActorEvent::WorkerHop {
                            start,
                            url: landed,
                            headers: scoped,
                        } => {
                            // A connection followed a redirect on itself: rewrite the endpoint there
                            // and re-dispatches the same slot. The job adopts the address it landed
                            // at and the headers the chain scoped, so the rest of this pass and
                            // every later pass ask the target instead of walking the hop again
                            // (G1, ADR-0063).
                            if landed == url && scoped == self.headers {
                                continue;
                            }
                            tracing::info!(
                                job_id = %self.job.id,
                                start,
                                from = %super::sanitize_host(&url),
                                to = %super::sanitize_host(&landed),
                                "a connection followed a redirect; the job adopts the address"
                            );
                            if landed != url {
                                self.job.url = landed.to_string();
                                let _ =
                                    self.store
                                        .update_url(&self.job.id, &self.job.url, &scoped);
                                url = landed;
                            }
                            self.headers = scoped;
                            self.publish();
                        }
                        ActorEvent::WorkerReply {
                            start,
                            total: declared,
                            last_modified,
                        } => {
                            if table.is_fragmented() {
                                if let Some(len) = declared
                                    && let Some((_, seg)) = table.find_by_start_mut(start)
                                {
                                    seg.frag_len = Some(len);
                                    self.update_hls_telemetry(&table);
                                    self.publish();
                                }
                                continue;
                            }
                            // A reply's own facts. Record the first reply's Last-Modified and
                            // compare every later one; a mismatch asks "download from the
                            // beginning?", at most once per run, and never for a URL with a query
                            // string (G18, ADR-0070). The recorded value is memory-only, so a
                            // restored job learns it again from its first reply.
                            if !self.job.url.contains('?')
                                && let Some(reply) = last_modified.as_deref()
                            {
                                match self.job.last_modified.as_deref() {
                                    None => self.job.last_modified = Some(reply.to_string()),
                                    Some(recorded)
                                        if recorded != reply && !self.source_change_asked =>
                                    {
                                        self.source_change_asked = true;
                                        let _ = self.fsync_checkpoint().await;
                                        tracing::info!(
                                            job_id = %self.job.id,
                                            start,
                                            "a reply's Last-Modified changed; asking before more"
                                        );
                                        let detail = crate::RESTART_DETAIL_LAST_MODIFIED.to_string();
                                        return self
                                            .end_pass_for_source(
                                                &mut table,
                                                &mut active_workers,
                                                writer_tx,
                                                &mut event_rx,
                                                park_tx,
                                                writer_handle,
                                                JobState::NeedsRestart,
                                                detail,
                                                None,
                                            )
                                            .await;
                                    }
                                    _ => {}
                                }
                            }

                            // A total above the plan's means the file grew: the bytes between the
                            // old and new end become one idle tail, and the scheduler picks it up
                            // on this tick (G3, ADR-0065). A smaller total needs no word here:
                            // that piece's range cannot be filled, and the server's own answer (a
                            // short body, or a 416 once bytes exist) routes the job to its refresh
                            // question.
                            if let Some(declared) = declared
                                && let Some(recorded) = self.job.total_len
                                && declared > recorded
                            {
                                match table.grow_to(declared) {
                                    Ok(true) => {
                                        self.job.total_len = Some(declared);
                                        self.job.segments = stored_segments_for_snapshot(
                                            &table,
                                            &active_workers,
                                        );
                                        let _ = self
                                            .store
                                            .checkpoint(&self.job.id, table.to_stored());
                                        let _ = self.store.set_source_facts(
                                            &self.job.id,
                                            self.job.total_len,
                                            self.job.accepts_ranges,
                                        );
                                        tracing::info!(
                                            job_id = %self.job.id,
                                            start,
                                            from = recorded,
                                            to = declared,
                                            "the source declares a larger total; its tail is added"
                                        );
                                        schedule_workers(
                                            &mut table,
                                            &mut active_workers,
                                            &mut self.job.connections,
                                            &mut budget,
                                            children_allowed_for(
                                                self.job.total_len,
                                                self.job.accepts_ranges,
                                            ),
                                            &self.engine,
                                            &url,
                                            &self.headers,
                                            &self.job.part_path,
                                            &writer_tx,
                                            &event_tx,
                                            self.job_limiter.clone(),
                                            &park_rx,
                                        );
                                        self.publish();
                                    }
                                    Ok(false) => {}
                                    Err(e) => tracing::warn!(
                                        job_id = %self.job.id,
                                        error = %e,
                                        "a larger declared total could not be planned"
                                    ),
                                }
                            }
                        }
                        ActorEvent::WorkerFinished { start } => {
                            Self::drop_pending_seam(&active_workers, &mut seam_tails, start);
                            let (finished_slot, last_offset) =
                                if let Some(w) = active_workers.remove(&start) {
                                    let last = w
                                        .bounds
                                        .lock()
                                        .unwrap_or_else(|p| p.into_inner())
                                        .current_offset;
                                    tracing::debug!(
                                        job_id = %self.job.id,
                                        start,
                                        fetched_to = last,
                                        workers = active_workers.len(),
                                        "worker finished its range"
                                    );
                                    if let Some(conn) = self.job.connections.get_mut(w.slot) {
                                        conn.state = ConnectionState::Completed;
                                    }
                                    (Some(w.slot), Some(last))
                                } else {
                                    tracing::debug!(job_id = %self.job.id, start, "worker finished (already removed)");
                                    (None, None)
                                };
                            if let Some((_, seg)) = table.find_by_start_mut(start) {
                                if seg.is_fragment() {
                                    let last = last_offset.unwrap_or(seg.done);
                                    if seg.frag_len.is_none() {
                                        seg.frag_len = Some(last);
                                    }
                                    if (seg.frag_len == Some(0) && seg.done == 0)
                                        || seg.is_complete()
                                    {
                                        seg.state = SegState::Complete;
                                    } else if let Some(fl) = seg.frag_len
                                        && last >= fl
                                    {
                                        // Staged behind an earlier fragment in positional_writer;
                                        // keep Active so scheduler will not re-fetch it while it
                                        // waits to flush.
                                        if let Some(s) = finished_slot {
                                            seg.state = SegState::Active(s);
                                        }
                                    } else {
                                        seg.state = SegState::Idle;
                                    }
                                } else if seg.is_complete() {
                                    seg.state = SegState::Complete;
                                } else {
                                    seg.state = SegState::Idle;
                                }
                            }
                            if table.has_ts_pattern() {
                                table.advance_ts_pattern();
                            }
                            self.update_hls_telemetry(&table);
                            if table.is_open_ended() {
                                // A body with no declared total ends where it ends. All writes are
                                // already on the writer's queue (Written precedes Finished on the
                                // same sender), so drain, then the byte count is the total the file
                                // always had (ADR-0058).
                                tracing::info!(
                                    job_id = %self.job.id,
                                    done = table.total_done(),
                                    "open-ended body ended; adopting its total"
                                );
                                for (_, w) in active_workers.drain() {
                                    w.abort_handle.abort();
                                }
                                let _ = park_tx.send_replace(false);
                                let _ = writer_tx.send(WriterCommand::Sync).await;
                                drop(writer_tx);
                                let sync = Self::drain_writer(
                                    &mut event_rx,
                                    &mut table,
                                    &mut self.job.segments,
                                    &mut self.job.connections,
                                )
                                .await;
                                let _ = writer_handle.await;
                                if let Err(e) = sync {
                                    // ADR-0098: the adopted total must not include bytes the
                                    // volume did not flush.
                                    self.job.segments = self.durable_segments.clone();
                                    return Err(e);
                                }
                                let total = table.total_done();
                                self.adopt_declared_total(total).await?;
                                self.persist_adopted_total()?;
                                if let Some(cb) = &self.progress {
                                    cb(Progress {
                                        downloaded: total,
                                        total: self.job.total_len,
                                    });
                                }
                                self.publish_final().await?;
                                return Ok(false);
                            }
                            if table.is_complete() {
                                tracing::info!(job_id = %self.job.id, done = table.total_done(), "transfer pass ends: table complete (after finished)");
                                for (_, w) in active_workers.drain() {
                                    if let Some(conn) = self.job.connections.get_mut(w.slot) {
                                        conn.state = ConnectionState::Completed;
                                    }
                                    w.abort_handle.abort();
                                }
                                let _ = park_tx.send_replace(false);
                                let _ = writer_tx.send(WriterCommand::Sync).await;
                                drop(writer_tx);
                                let sync = Self::drain_writer(
                                    &mut event_rx,
                                    &mut table,
                                    &mut self.job.segments,
                                    &mut self.job.connections,
                                )
                                .await;
                                let _ = writer_handle.await;
                                if let Err(e) = sync {
                                    self.job.segments = self.durable_segments.clone();
                                    return Err(e);
                                }
                                let _ = self.store_plan(table.to_stored());
                                if self.stopped() {
                                    return Ok(true);
                                }
                                if let Some(cb) = &self.progress {
                                    cb(Progress {
                                        downloaded: table.total_done(),
                                        total: self.job.total_len,
                                    });
                                }
                                self.publish_final().await?;
                                return Ok(false);
                            }
                            schedule_workers(
                                &mut table,
                                &mut active_workers,
                                &mut self.job.connections,
                                &mut budget,
                                children_allowed_for(
                                    self.job.total_len,
                                    self.job.accepts_ranges,
                                ),
                                &self.engine,
                                &url,
                                &self.headers,
                                &self.job.part_path,
                                &writer_tx,
                                &event_tx,
                                self.job_limiter.clone(),
                                &park_rx,
                            );
                            self.job.segments = stored_segments_for_snapshot(&table, &active_workers);
                            self.publish();
                            log_zero_streaming(
                                &self.job.id,
                                "after a worker finished",
                                active_workers.len(),
                                active_workers.values().filter(|w| w.streaming).count(),
                                budget.held(),
                                &table,
                            );
                        }
                        ActorEvent::WorkerStalled { start } => {
                            Self::drop_pending_seam(&active_workers, &mut seam_tails, start);
                            // No chunk arrived on this stream for the whole stall timeout:
                            // `current_offset` marks where the silence starts, so the pause can
                            // be told apart from a schedule that found nothing to spawn.
                            if let Some(w) = active_workers.get(&start) {
                                let b = w.bounds.lock().unwrap_or_else(|p| p.into_inner());
                                tracing::info!(
                                    job_id = %self.job.id,
                                    start,
                                    fetched_to = b.current_offset,
                                    end = b.current_end,
                                    streaming = b.current_offset <= b.current_end,
                                    "worker stalled (no chunk for the stall timeout)"
                                );
                            }
                            if let Some(w) = active_workers.remove(&start) {
                                if let Some(conn) = self.job.connections.get_mut(w.slot) {
                                    conn.state = ConnectionState::Disconnected;
                                }
                            }
                            if let Some((_, seg)) = table.find_by_start_mut(start) {
                                if !seg.is_complete() {
                                    if seg.is_fragment() {
                                        seg.done = 0;
                                        let _ = writer_tx
                                            .send(WriterCommand::ResetFragment { start })
                                            .await;
                                    }
                                    seg.state = SegState::Idle;
                                }
                            }
                            if Self::hand_back_tail(&mut table, &mut active_workers, start, true)
                                .is_none()
                            {
                                Self::clamp_predecessors_at(&active_workers, start, &seam_tails);
                            }
                            schedule_workers(
                                &mut table,
                                &mut active_workers,
                                &mut self.job.connections,
                                &mut budget,
                                children_allowed_for(self.job.total_len, self.job.accepts_ranges),
                                &self.engine,
                                &url,
                                &self.headers,
                                &self.job.part_path,
                                &writer_tx,
                                &event_tx,
                                self.job_limiter.clone(),
                                    &park_rx,
                            );
                            self.job.segments = stored_segments_for_snapshot(&table, &active_workers);
                            self.publish();
                        }
                        ActorEvent::WorkerSeamMismatch { start } => {
                            if !active_workers.contains_key(&start) {
                                // A stale mismatch from a connection the collapse already dropped.
                                continue;
                            }
                            Self::drop_pending_seam(&active_workers, &mut seam_tails, start);
                            if let Some(w) = active_workers.remove(&start) {
                                if let Some(conn) = self.job.connections.get_mut(w.slot) {
                                    conn.state = ConnectionState::Disconnected;
                                }
                            }
                            if let Some((_, seg)) = table.find_by_start_mut(start) {
                                if !seg.is_complete() {
                                    seg.state = SegState::Idle;
                                }
                            }
                            self.seam_failures = self.seam_failures.saturating_add(1);
                            tracing::warn!(
                                job_id = %self.job.id,
                                start,
                                failures = self.seam_failures,
                                "a resumed reply did not reproduce the stored seam"
                            );
                            self.job.segments =
                                stored_segments_for_snapshot(&table, &active_workers);
                            self.publish();
                            if self.seam_failures > 2 {
                                let _ = self.fsync_checkpoint().await;
                                if start == 0 {
                                    // The failing connection owns the first chunk and was resuming:
                                    // latch single-stream mode, then the corruption restart prompt
                                    // decides (Yes starts over from zero on one connection; No
                                    // keeps the bytes and pauses, ADR-0059/ADR-0078).
                                    self.single_stream = true;
                                    self.notice = None;
                                    return self
                                        .end_pass_for_source(
                                            &mut table,
                                            &mut active_workers,
                                            writer_tx,
                                            &mut event_rx,
                                            park_tx,
                                            writer_handle,
                                            JobState::NeedsRestart,
                                            crate::RESTART_DETAIL_CORRUPTION.into(),
                                            None,
                                        )
                                        .await;
                                }
                                // Keep the first connection's stream and carry on; with no such
                                // stream, drop and start over.
                                let done = table
                                    .find_by_start_mut(start)
                                    .map(|(_, s)| s.done)
                                    .unwrap_or(0);
                                let keep =
                                    start + done.saturating_sub(crate::SEAM_CHECK_BYTES.min(done));
                                let collapsed = self
                                    .collapse_to_single_stream(
                                        &mut table,
                                        &mut active_workers,
                                        &mut seam_tails,
                                        &mut budget,
                                        keep,
                                    )
                                    .await?;
                                if !collapsed {
                                    // ADR-0098: no live first stream to carry the tail, but the
                                    // prefix may still be the same revision. Step back to a point
                                    // the server agrees with; only a file that disagrees
                                    // everywhere starts over from zero.
                                    let rewind = self.seam_rewind_target(&table).await;
                                    return self
                                        .end_pass_for_restart(
                                            &mut table,
                                            &mut active_workers,
                                            writer_tx,
                                            &mut event_rx,
                                            park_tx,
                                            writer_handle,
                                            rewind,
                                        )
                                        .await;
                                }
                                continue;
                            }
                            // The first two failures are the silent lossless rewind: nothing was
                            // written, so the segment goes back to the scheduler and is asked for
                            // again. Re-run the scheduler now; no event would otherwise wake it
                            // for a pass with no live worker.
                            schedule_workers(
                                &mut table,
                                &mut active_workers,
                                &mut self.job.connections,
                                &mut budget,
                                children_allowed_for(
                                    self.job.total_len,
                                    self.job.accepts_ranges,
                                ),
                                &self.engine,
                                &url,
                                &self.headers,
                                &self.job.part_path,
                                &writer_tx,
                                &event_tx,
                                self.job_limiter.clone(),
                                &park_rx,
                            );
                            self.job.segments =
                                stored_segments_for_snapshot(&table, &active_workers);
                            self.publish();
                            continue;
                        }
                        ActorEvent::WorkerFailed { start, error } => {
                            Self::drop_pending_seam(&active_workers, &mut seam_tails, start);
                            if let Some(w) = active_workers.remove(&start) {
                                let last = w
                                    .bounds
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner())
                                    .current_offset;
                                tracing::info!(
                                    job_id = %self.job.id,
                                    start,
                                    fetched_to = last,
                                    refusal = %error,
                                    "worker failed"
                                );
                                if let Some(conn) = self.job.connections.get_mut(w.slot) {
                                    conn.state = ConnectionState::Disconnected;
                                }
                            } else {
                                tracing::info!(job_id = %self.job.id, start, refusal = %error, "worker failed (already removed)");
                            }
                            if table.has_ts_pattern()
                                && matches!(error, DownloadError::Http(404 | 410))
                                && start > 0
                            {
                                table.finish_ts_pattern(start);
                                if table.is_complete() {
                                    tracing::info!(
                                        job_id = %self.job.id,
                                        done = table.total_done(),
                                        "sequential TS stream ended cleanly at 404/410"
                                    );
                                    for (_, w) in active_workers.drain() {
                                        if let Some(conn) = self.job.connections.get_mut(w.slot) {
                                            conn.state = ConnectionState::Completed;
                                        }
                                        w.abort_handle.abort();
                                    }
                                    let _ = park_tx.send_replace(false);
                                    let _ = writer_tx.send(WriterCommand::Sync).await;
                                    drop(writer_tx);
                                    let sync = Self::drain_writer(
                                        &mut event_rx,
                                        &mut table,
                                        &mut self.job.segments,
                                        &mut self.job.connections,
                                    )
                                    .await;
                                    let _ = writer_handle.await;
                                    if let Err(e) = sync {
                                        self.job.segments = self.durable_segments.clone();
                                        return Err(e);
                                    }
                                    let _ = self.store_plan(table.to_stored());
                                    if self.stopped() {
                                        return Ok(true);
                                    }
                                    if let Some(cb) = &self.progress {
                                        cb(Progress {
                                            downloaded: table.total_done(),
                                            total: self.job.total_len.or(self.hls_estimated_total),
                                        });
                                    }
                                    self.publish_final().await?;
                                    return Ok(false);
                                }
                            }
                            if let Some((_, seg)) = table.find_by_start_mut(start) {
                                if !seg.is_complete() {
                                    if seg.is_fragment() {
                                        seg.done = 0;
                                        let _ = writer_tx
                                            .send(WriterCommand::ResetFragment { start })
                                            .await;
                                    }
                                    seg.state = SegState::Idle;
                                }
                            }
                            let is_refreshable = match &error {
                                DownloadError::NeedsRefresh(_) => true,
                                DownloadError::Http(code) if *code == 401 || *code == 403 || *code == 410 => true,
                                DownloadError::Http(code) if (*code == 404 || *code == 416) && table.total_done() > 0 => true,
                                _ => false,
                            };
                            // A refusal on one connection while a sibling still streams is a
                            // property of that connection, not evidence about the address: judge
                            // a download once, at session end
                            // (docs/adr/0041-an-expired-link-is-decided-at-the-end.md, decision 2),
                            // and a refused child never fails the job (ADR-0028 decision 3). The
                            // range goes back to the scheduler on this tick; nothing is held and
                            // the connection count is left alone (ADR-0050). A pixeldrain-style cap
                            // (403 + max_concurrent_downloads, 2026-10-28) must cost the job
                            // nothing.
                            if is_refreshable && active_workers.values().any(|w| w.streaming) {
                                if let Some(end) = Self::hand_back_tail(
                                    &mut table,
                                    &mut active_workers,
                                    start,
                                    true,
                                ) {
                                    tracing::info!(
                                        job_id = %self.job.id,
                                        end,
                                        "refused child's tail handed back to the streaming connection"
                                    );
                                    self.job.segments =
                                        stored_segments_for_snapshot(&table, &active_workers);
                                    self.publish();
                                    continue;
                                }
                                Self::clamp_predecessors_at(&active_workers, start, &seam_tails);
                                tracing::info!(
                                    job_id = %self.job.id,
                                    start,
                                    refused = %error,
                                    survivors = active_workers.len(),
                                    "a refused connection while the pass is still streaming; range requeued"
                                );
                                schedule_workers(
                                    &mut table,
                                    &mut active_workers,
                                    &mut self.job.connections,
                                    &mut budget,
                                    children_allowed_for(
                                        self.job.total_len,
                                        self.job.accepts_ranges,
                                    ),
                                    &self.engine,
                                    &url,
                                    &self.headers,
                                    &self.job.part_path,
                                    &writer_tx,
                                    &event_tx,
                                    self.job_limiter.clone(),
                                    &park_rx,
                                );
                                self.job.segments = stored_segments_for_snapshot(&table, &active_workers);
                                self.publish();
                                continue;
                            }
                            if is_refreshable {
                                tracing::info!(
                                    job_id = %self.job.id,
                                    done = table.total_done(),
                                    "transfer pass ends: refused connection while every sibling is gone"
                                );
                                let refresh_err = match error {
                                    DownloadError::NeedsRefresh(c) => DownloadError::NeedsRefresh(c),
                                    DownloadError::Http(c) => DownloadError::NeedsRefresh(c),
                                    _ => DownloadError::NeedsRefresh(0),
                                };
                                let detail = refresh_err.to_string();
                                return self
                                    .end_pass_for_source(
                                        &mut table,
                                        &mut active_workers,
                                        writer_tx,
                                        &mut event_rx,
                                        park_tx,
                                        writer_handle,
                                        JobState::Failed(FailKind::SourceChanged),
                                        detail,
                                        Some(refresh_err),
                                    )
                                    .await;
                            } else if error.is_retryable() {
                                if Self::hand_back_tail(
                                    &mut table,
                                    &mut active_workers,
                                    start,
                                    true,
                                )
                                .is_none()
                                {
                                    Self::clamp_predecessors_at(&active_workers, start, &seam_tails);
                                }
                                schedule_workers(
                                    &mut table,
                                    &mut active_workers,
                                    &mut self.job.connections,
                                    &mut budget,
                                    children_allowed_for(
                                        self.job.total_len,
                                        self.job.accepts_ranges,
                                    ),
                                    &self.engine,
                                    &url,
                                    &self.headers,
                                    &self.job.part_path,
                                    &writer_tx,
                                    &event_tx,
                                    self.job_limiter.clone(),
                                    &park_rx,
                                );
                                self.job.segments = stored_segments_for_snapshot(&table, &active_workers);
                                self.publish();
                                log_zero_streaming(
                                    &self.job.id,
                                    "after a worker failed (replacement due)",
                                    active_workers.len(),
                                    active_workers.values().filter(|w| w.streaming).count(),
                                    budget.held(),
                                    &table,
                                );
                            } else {
                                tracing::info!(
                                    job_id = %self.job.id,
                                    done = table.total_done(),
                                    reason = %error,
                                    "transfer pass ends: unrecoverable worker failure"
                                );
                                for (_, w) in active_workers.drain() {
                                    if let Some(conn) = self.job.connections.get_mut(w.slot) {
                                        conn.state = ConnectionState::Disconnected;
                                    }
                                    w.abort_handle.abort();
                                }
                                let _ = park_tx.send_replace(false);
                                drop(writer_tx);
                                let _ = writer_handle.await;
                                return Err(error);
                            }
                        }
                        ActorEvent::WorkerThrottled { start, retry_after } => {
                            Self::drop_pending_seam(&active_workers, &mut seam_tails, start);
                            if let Some(w) = active_workers.remove(&start) {
                                if let Some(conn) = self.job.connections.get_mut(w.slot) {
                                    conn.state = ConnectionState::Disconnected;
                                }
                            }
                            // Ignore `Retry-After` and hold nothing on a refusal (ADR-0050): keep
                            // the value in the log to show what the server wanted, and requeue the
                            // range on this tick.
                            tracing::info!(
                                job_id = %self.job.id,
                                start,
                                ignored_retry_after_ms = retry_after.map(|d| d.as_millis()),
                                "server refused a connection with a throttle status; range requeued"
                            );
                            if let Some((_, seg)) = table.find_by_start_mut(start) {
                                if !seg.is_complete() {
                                    seg.state = SegState::Idle;
                                }
                            }
                            // Ignore `Retry-After` and hold nothing on a refusal (ADR-0050): the
                            // range goes back to the scheduler on this tick and the survivor keeps
                            // streaming. When the survivor's open body already reaches the end of
                            // the refused range, the tail goes back into it: that costs nothing and
                            // it is the only thing that finishes a host which will never allow a
                            // second request (ADR-0084). Otherwise the range is retried, and a
                            // survivor with nothing left to do releases its slot so the retry can
                            // have it (ADR-0082).
                            if let Some(end) =
                                Self::hand_back_tail(&mut table, &mut active_workers, start, true)
                            {
                                tracing::info!(
                                    job_id = %self.job.id,
                                    end,
                                    "refused range handed back to the connection that is still open"
                                );
                            }
                            Self::release_parked_workers(&active_workers);
                            schedule_workers(
                                &mut table,
                                &mut active_workers,
                                &mut self.job.connections,
                                &mut budget,
                                children_allowed_for(
                                    self.job.total_len,
                                    self.job.accepts_ranges,
                                ),
                                &self.engine,
                                &url,
                                &self.headers,
                                &self.job.part_path,
                                &writer_tx,
                                &event_tx,
                                self.job_limiter.clone(),
                                &park_rx,
                            );
                            self.job.segments = stored_segments_for_snapshot(&table, &active_workers);
                            self.publish();
                            log_zero_streaming(
                                &self.job.id,
                                "after a refused connection was requeued",
                                active_workers.len(),
                                active_workers.values().filter(|w| w.streaming).count(),
                                budget.held(),
                                &table,
                            );
                        }
                        ActorEvent::WorkerRangeIgnored { start } => {
                            // The server answered a ranged request with the whole file. That is
                            // evidence about the server, not the address: drop this child only,
                            // remember the fact for the rest of this pass, and hand its tail to
                            // the connection that is still streaming (ADR-0053). The bytes that
                            // connection already has are never re-asked for.
                            tracing::info!(
                                job_id = %self.job.id,
                                start,
                                done = table.total_done(),
                                "server answered a ranged request with the whole file; dropping that child"
                            );
                            if let Some(w) = active_workers.remove(&start) {
                                if let Some(conn) = self.job.connections.get_mut(w.slot) {
                                    conn.state = ConnectionState::Completed;
                                }
                                w.abort_handle.abort();
                            }
                            if let Some((_, seg)) = table.find_by_start_mut(start) {
                                if !seg.is_complete() {
                                    seg.state = SegState::Idle;
                                }
                            }
                            // Memory only, for the rest of this pass: never persist the no-ranges
                            // flag, so the next resume asks again and re-derives the fact from the
                            // reply.
                            self.job.accepts_ranges = Some(false);

                            // The survivor's own request covers this tail; extend its commit window
                            // back to the end it asked for. If nothing can carry it, the pass
                            // restarts instead.
                            let handed_back = Self::hand_back_tail(&mut table, &mut active_workers, start, false);
                            // The child never had a seam to check; release the parent's hold now
                            // that its tail has been handed back (ADR-0077).
                            Self::drop_pending_seam(&active_workers, &mut seam_tails, start);

                            let Some(end) = handed_back else {
                                // Nothing is streaming that can carry the tail. With bytes on
                                // disk this is the same from-zero decision as a resume answered
                                // with the whole file; without bytes there is nothing to lose
                                // (ADR-0059).
                                for (_, w) in active_workers.drain() {
                                    w.abort_handle.abort();
                                }
                                let _ = park_tx.send_replace(false);
                                let _ = writer_tx.send(WriterCommand::Sync).await;
                                drop(writer_tx);
                                let sync = Self::drain_writer(
                                    &mut event_rx,
                                    &mut table,
                                    &mut self.job.segments,
                                    &mut self.job.connections,
                                )
                                .await;
                                let _ = writer_handle.await;
                                // ADR-0098: a failed flush keeps the durable plan; the question
                                // about starting over is asked from what the file really holds.
                                if sync.is_ok() {
                                    let stored = table.to_stored();
                                    self.job.segments = stored.clone();
                                    let _ = self.store_plan(stored);
                                } else {
                                    self.job.segments = self.durable_segments.clone();
                                }
                                if table.total_done() > 0 {
                                    self.job.accepts_ranges = Some(false);
                                    self.job.state_detail =
                                        Some(crate::RESTART_DETAIL_RESUME_UNSUPPORTED.into());
                                    self.set_state(
                                        JobState::NeedsRestart,
                                        self.job.state_detail.clone(),
                                    );
                                    self.publish();
                                    return Ok(false);
                                }
                                self.reset_segments().await?;
                                return Ok(false);
                            };

                            tracing::info!(
                                job_id = %self.job.id,
                                end,
                                "refused child's tail handed back to the streaming connection"
                            );
                            self.job.segments = stored_segments_for_snapshot(&table, &active_workers);
                            self.publish();
                            log_zero_streaming(
                                &self.job.id,
                                "after a refused range was handed back",
                                active_workers.len(),
                                active_workers.values().filter(|w| w.streaming).count(),
                                budget.held(),
                                &table,
                            );
                        }
                        ActorEvent::WriterError(e) => {
                            tracing::info!(
                                job_id = %self.job.id,
                                done = table.total_done(),
                                reason = %e,
                                "transfer pass ends: writer error"
                            );
                            for (_, w) in active_workers.drain() {
                                if let Some(conn) = self.job.connections.get_mut(w.slot) {
                                    conn.state = ConnectionState::Disconnected;
                                }
                                w.abort_handle.abort();
                            }
                            let _ = park_tx.send_replace(false);
                            drop(writer_tx);
                            let _ = writer_handle.await;
                            return Err(e);
                        }
                        ActorEvent::Relocated(res) => {
                            let Some(p) = self.pending_relocate.take() else {
                                continue;
                            };
                            match res {
                                Ok(()) => {
                                    let req = AdoptRequest {
                                        dest_dir: p.dest_dir,
                                        file_name: p.file_name,
                                        checksum: p.checksum,
                                    };
                                    let store_res = self.apply_location(req, p.part_path);
                                    if store_res.is_err() {
                                        let _ = cap_tx.send(self.dialog_cap);
                                    }
                                    self.publish();
                                    let _ = p.reply.send(store_res);
                                }
                                // The bytes stayed in the old folder; the job is untouched and
                                // Start hears why the move could not happen.
                                Err(e) => {
                                    let _ = cap_tx.send(self.dialog_cap);
                                    let _ = p.reply.send(Err(e));
                                }
                            }
                            refresh_park(&park_tx, self.dialog_cap, &table);
                        }
                        ActorEvent::Synced(res) => {
                            sync_in_flight = false;
                            if res.is_ok() {
                                // ADR-0098: this is the durable point a failed pass rolls back
                                // to. Only a successful flush may move it.
                                let _ = self.store_plan(table.to_stored());
                            }
                        }
                    }
                }
            }
        }
        Ok(false)
    }
}

fn stored_segments_for_snapshot(
    table: &SegmentTable,
    active_workers: &HashMap<u64, WorkerHandle>,
) -> Vec<StoredSegment> {
    let mut stored = table.to_stored();
    if table.is_fragmented() {
        return stored;
    }
    for seg in &mut stored {
        if matches!(seg.state, SegState::Active(_)) {
            let any_streaming = active_workers
                .iter()
                .any(|(&s, w)| w.streaming && s >= seg.start && s <= seg.end);
            if !any_streaming {
                seg.state = SegState::Idle;
            }
        }
    }
    stored
}

/// Bytes counted done across the actor's stored mirror (pass-start logging only).
pub(super) fn table_total(segments: &[StoredSegment]) -> u64 {
    segments.iter().map(|s| s.done).sum()
}
