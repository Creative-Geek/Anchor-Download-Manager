//! Segment table and partitioning logic (plan 4.1, 4.4, invariant I3).
//!
//! Invariant I3: Segments always partition `[0, total_len)` exactly: no gaps, no overlaps.

use crate::DownloadError;
use crate::hls::{HlsFragment, TsSegmentPattern};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegState {
    Idle,
    Active(usize),
    Complete,
    Failed(u32),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    pub start: u64,
    pub end: u64, // inclusive (fragment index when fragmented)
    pub done: u64,
    pub state: SegState,
    pub fragment_url: Option<String>,
    pub duration_secs: Option<f64>,
    pub frag_len: Option<u64>,
    pub byte_range: Option<(u64, u64)>,
}

impl Segment {
    pub fn new_range(start: u64, end: u64) -> Self {
        Self {
            start,
            end,
            done: 0,
            state: SegState::Idle,
            fragment_url: None,
            duration_secs: None,
            frag_len: None,
            byte_range: None,
        }
    }

    pub fn is_fragment(&self) -> bool {
        self.fragment_url.is_some()
    }

    pub fn len(&self) -> u64 {
        if self.is_fragment() {
            self.frag_len.unwrap_or(0)
        } else if self.end >= self.start {
            self.end - self.start + 1
        } else {
            0
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn remaining(&self) -> u64 {
        self.len().saturating_sub(self.done)
    }

    pub fn is_complete(&self) -> bool {
        if self.is_fragment() {
            self.state == SegState::Complete
                || self.frag_len.is_some_and(|l| l > 0 && self.done >= l)
        } else {
            self.done >= self.len()
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SegmentTable {
    total_len: u64,
    segments: Vec<Segment>,
    /// True while the job's total is still unknown. The in-memory table needs a finite end to
    /// write against, so it uses one segment `0..u64::MAX`; the store keeps the established
    /// `[0, 0, done]` placeholder instead (see [`Self::to_stored`]).
    open_ended: bool,
    fragmented: bool,
    ts_pattern: Option<TsSegmentPattern>,
}

impl SegmentTable {
    pub fn new(total_len: u64) -> Self {
        let segments = if total_len == 0 {
            Vec::new()
        } else {
            vec![Segment::new_range(0, total_len - 1)]
        };
        Self {
            total_len,
            segments,
            open_ended: false,
            fragmented: false,
            ts_pattern: None,
        }
    }

    /// The table for a transfer whose total has not been declared yet: one segment with no
    /// known end. The caller seeds `done` from the bytes already on disk. NO worker may split
    /// it; a clean end of the body is what fixes the total (ADR-0058).
    pub fn open_ended() -> Self {
        Self {
            total_len: u64::MAX,
            segments: vec![Segment::new_range(0, u64::MAX - 1)],
            open_ended: true,
            fragmented: false,
            ts_pattern: None,
        }
    }

    /// Builds a fragmented table (HLS `.m3u8` fragments or numbered sequential `.ts`), restoring
    /// any previously completed prefix from SQLite `stored` segments.
    pub(crate) fn from_fragments(
        fragments: Vec<HlsFragment>,
        stored: &[crate::store::StoredSegment],
        ts_pattern: Option<TsSegmentPattern>,
    ) -> Self {
        let last_complete = stored.iter().rposition(|s| {
            let l = s.end.saturating_sub(s.start) + 1;
            s.end >= s.start && s.done >= l && s.done > 0
        });
        let segments = fragments
            .into_iter()
            .enumerate()
            .map(|(i, frag)| {
                let (done, frag_len, state) = match stored.get(i) {
                    Some(st) => {
                        let st_len = st.end.saturating_sub(st.start) + 1;
                        if st.end >= st.start && st.done >= st_len && st.done > 0 {
                            (st_len, Some(st_len), SegState::Complete)
                        } else if last_complete.is_some_and(|lc| i < lc) && st.end >= st.start {
                            (0, Some(st_len), SegState::Idle)
                        } else {
                            (0, frag.byte_range.map(|(_, l)| l), SegState::Idle)
                        }
                    }
                    None => (0, frag.byte_range.map(|(_, l)| l), SegState::Idle),
                };
                Segment {
                    start: i as u64,
                    end: i as u64,
                    done,
                    state,
                    fragment_url: Some(frag.url),
                    duration_secs: frag.duration_secs,
                    frag_len,
                    byte_range: frag.byte_range,
                }
            })
            .collect();
        Self {
            total_len: 0,
            segments,
            open_ended: false,
            fragmented: true,
            ts_pattern,
        }
    }

    pub fn is_open_ended(&self) -> bool {
        self.open_ended
    }

    pub fn is_fragmented(&self) -> bool {
        self.fragmented
    }

    pub fn has_ts_pattern(&self) -> bool {
        self.ts_pattern.is_some()
    }

    /// Appends the next sequential `.ts` fragment if one is generated by `ts_pattern` and all
    /// current fragments are complete.
    pub fn advance_ts_pattern(&mut self) -> Option<u64> {
        let pat = self.ts_pattern.as_ref()?;
        if !self.segments.iter().all(Segment::is_complete) {
            return None;
        }
        let idx = self.segments.len() as u64;
        let url = pat.url_for_index(pat.start_index.saturating_add(idx));
        self.segments.push(Segment {
            start: idx,
            end: idx,
            done: 0,
            state: SegState::Idle,
            fragment_url: Some(url),
            duration_secs: None,
            frag_len: None,
            byte_range: None,
        });
        Some(idx)
    }

    /// Ends a sequential `.ts` stream after `failed_start` (> 0) returned HTTP 404/410.
    pub fn finish_ts_pattern(&mut self, failed_start: u64) -> bool {
        if self.ts_pattern.is_none() || failed_start == 0 {
            return false;
        }
        if let Some(pos) = self.segments.iter().position(|s| s.start == failed_start) {
            self.segments.remove(pos);
        }
        self.ts_pattern = None;
        true
    }

    pub fn total_duration_secs(&self) -> Option<f64> {
        if !self.fragmented || self.ts_pattern.is_some() {
            return None;
        }
        let mut sum = 0.0;
        let mut any = false;
        for s in &self.segments {
            if let Some(d) = s.duration_secs {
                sum += d;
                any = true;
            }
        }
        any.then_some(sum)
    }

    pub fn downloaded_duration_secs(&self) -> Option<f64> {
        let _total = self.total_duration_secs()?;
        let mut sum = 0.0;
        for s in &self.segments {
            let Some(d) = s.duration_secs else {
                continue;
            };
            if s.is_complete() {
                sum += d;
            } else if let Some(len) = s.frag_len
                && len > 0
                && s.done > 0
            {
                let frac = (s.done as f64 / len as f64).clamp(0.0, 1.0);
                sum += d * frac;
            }
        }
        Some(sum)
    }

    pub fn estimated_total_bytes(&self) -> Option<u64> {
        if !self.fragmented || self.ts_pattern.is_some() || self.segments.is_empty() {
            return None;
        }
        let total_done = self.total_done();
        if total_done == 0 {
            return None;
        }
        if let Some(total_dur) = self.total_duration_secs()
            && let Some(done_dur) = self.downloaded_duration_secs()
            && total_dur > 0.0
            && done_dur > 0.0
        {
            let est = ((total_done as f64) * (total_dur / done_dur)).round() as u64;
            return Some(est.max(total_done));
        }
        let done_frags = self.segments.iter().filter(|s| s.is_complete()).count();
        if done_frags == 0 {
            return None;
        }
        let est =
            ((total_done as f64 / done_frags as f64) * self.segments.len() as f64).round() as u64;
        Some(est.max(total_done))
    }

    /// The source declared a larger total while the pass is running: the bytes between the old
    /// total and the new one become one idle tail segment, so the partition still covers
    /// `[0, total)` exactly and nothing already written moves (G3, ADR-0065).
    ///
    /// Returns `Ok(false)` when there is nothing to do — the table is open-ended (its total is not
    /// known until the body ends) or the declared total is not above the recorded one.
    pub fn grow_to(&mut self, total: u64) -> Result<bool, DownloadError> {
        if self.open_ended || total <= self.total_len {
            return Ok(false);
        }
        let old = self.total_len;
        if self
            .segments
            .last()
            .is_none_or(|s| s.end.saturating_add(1) != old)
        {
            return Err(DownloadError::Io(
                "the plan does not end at the recorded total".into(),
            ));
        }
        self.segments.push(Segment::new_range(old, total - 1));
        self.total_len = total;
        Ok(true)
    }

    pub fn from_segments(total_len: u64, segments: Vec<Segment>) -> Result<Self, DownloadError> {
        let table = Self {
            total_len,
            segments,
            open_ended: false,
            fragmented: false,
            ts_pattern: None,
        };
        table
            .check_invariants()
            .map_err(|e| DownloadError::Io(e.to_string()))?;
        Ok(table)
    }

    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }

    pub fn segments_mut(&mut self) -> &mut [Segment] {
        &mut self.segments
    }

    pub fn total_len(&self) -> u64 {
        self.total_len
    }

    pub fn total_done(&self) -> u64 {
        self.segments.iter().map(|s| s.done).sum()
    }

    pub fn is_complete(&self) -> bool {
        self.segments.iter().all(|s| s.is_complete())
    }

    /// Invariant I3 check: exact partition of `[0, total_len)` without gaps or overlaps,
    /// and `done <= len` for every segment.
    pub fn check_invariants(&self) -> Result<(), &'static str> {
        if self.fragmented {
            for (i, s) in self.segments.iter().enumerate() {
                if s.start != i as u64 {
                    return Err("fragment index mismatch");
                }
                if let Some(len) = s.frag_len
                    && s.done > len
                {
                    return Err("fragment done exceeds length");
                }
            }
            return Ok(());
        }
        if self.total_len == 0 {
            if self.segments.is_empty() {
                return Ok(());
            }
            return Err("zero-length table must have no segments");
        }
        if self.segments.is_empty() {
            return Err("non-empty table has no segments");
        }
        if self.segments[0].start != 0 {
            return Err("first segment does not start at 0");
        }
        let mut expected_start = 0;
        for s in &self.segments {
            if s.start != expected_start {
                return Err("gap or overlap in segment partition");
            }
            if s.end < s.start {
                return Err("inverted segment range");
            }
            if s.done > s.len() {
                return Err("segment done exceeds length");
            }
            expected_start = s.end.saturating_add(1);
        }
        if self.segments.last().unwrap().end != self.total_len - 1 {
            return Err("last segment does not reach total_len - 1");
        }
        Ok(())
    }

    /// Dynamic splitting (plan 4.4): split segment at `index` from its remaining portion.
    /// Handshake requirement: only the remaining range `[start + done, end]` is split in half.
    /// Minimum split size is respected.
    pub fn split(
        &mut self,
        index: usize,
        min_split_size: u64,
    ) -> Result<Option<usize>, DownloadError> {
        if index >= self.segments.len() {
            return Ok(None);
        }
        let seg = &self.segments[index];
        let remaining = seg.remaining();
        if remaining < 2 * min_split_size {
            return Ok(None);
        }
        let split_offset = (seg.start + seg.done) + remaining / 2;
        let original_end = seg.end;
        self.segments[index].end = split_offset - 1;
        let new_seg = Segment::new_range(split_offset, original_end);
        self.segments.insert(index + 1, new_seg);
        self.check_invariants()
            .map_err(|e| DownloadError::Io(e.to_string()))?;
        Ok(Some(index + 1))
    }

    /// Folds an idle, untouched segment back into the segment below it. This is what a refused
    /// ranged child hands its tail back with: the child never wrote anything, so the survivor
    /// keeps its prefix and simply streams the tail itself, up to the end its own request asked
    /// for (`WorkerBounds::asked_end`). Returns the survivor's new inclusive end.
    ///
    /// Refuses when the child is not idle, has written anything, is complete, is not the
    /// immediate successor, or the segment below it is complete — except that a predecessor whose
    /// worker holds its body open at the slice end (`pred_held_open`) can take the tail back: its
    /// row was marked complete because its slice was written, not because its request ran out
    /// (ADR-0053).
    pub fn merge_tail(&mut self, child_start: u64, pred_held_open: bool) -> Option<u64> {
        if self.fragmented {
            return None;
        }
        let idx = self.segments.iter().position(|s| s.start == child_start)?;
        if idx == 0 {
            return None;
        }
        let child_end = {
            let child = &self.segments[idx];
            if child.state != SegState::Idle || child.done != 0 || child.is_complete() {
                return None;
            }
            let pred = &self.segments[idx - 1];
            if pred.end.saturating_add(1) != child.start || (pred.is_complete() && !pred_held_open)
            {
                return None;
            }
            child.end
        };
        self.segments[idx - 1].end = child_end;
        // The row is no longer complete once its end grows; the caller puts the live slot back on
        // it.
        self.segments[idx - 1].state = SegState::Idle;
        self.segments.remove(idx);
        self.check_invariants().is_ok().then_some(child_end)
    }

    /// Single-stream collapse, keep-the-first-connection branch: the plan becomes ONE segment owned
    /// by `slot`, whose first `keep` bytes are already on disk.
    /// Every other connection is dropped by the caller and its bytes above `keep` are overwritten
    /// by the surviving stream. Used when that response is still open and reaches the file end
    /// (ADR-0077).
    pub fn collapse_into_first(&mut self, keep: u64, slot: usize) -> Result<(), DownloadError> {
        let end = self
            .segments
            .last()
            .map(|s| s.end)
            .ok_or_else(|| DownloadError::Io("an empty plan cannot collapse".into()))?;
        let mut first = Segment::new_range(0, end);
        first.done = keep;
        first.state = SegState::Active(slot);
        self.segments = vec![first];
        self.check_invariants()
            .map_err(|e| DownloadError::Io(e.to_string()))
    }

    /// Advance `done` for segment at `index` by `bytes` (invariant I1, I3).
    pub fn advance(&mut self, index: usize, bytes: u64) -> Result<(), DownloadError> {
        if index >= self.segments.len() {
            return Err(DownloadError::Io("invalid segment index".into()));
        }
        let seg = &mut self.segments[index];
        if seg.done + bytes > seg.len() {
            return Err(DownloadError::Overlong);
        }
        seg.done += bytes;
        if seg.is_complete() {
            seg.state = SegState::Complete;
        }
        Ok(())
    }

    pub(crate) fn to_stored(&self) -> Vec<crate::store::StoredSegment> {
        if self.fragmented {
            let mut out = Vec::new();
            let mut cum_off = 0u64;
            for s in &self.segments {
                let Some(len) = s.frag_len else {
                    break;
                };
                if len == 0 {
                    if !s.is_complete() {
                        break;
                    }
                    continue;
                }
                out.push(crate::store::StoredSegment {
                    start: cum_off,
                    end: cum_off + len - 1,
                    done: s.done.min(len),
                    state: s.state,
                });
                cum_off = cum_off.saturating_add(len);
            }
            return out;
        }
        if self.open_ended {
            // The store's unknown-length convention is one `[0, 0]` row whose `done` is the
            // bytes written. A `[0, u64::MAX-1]` row would not tile any real total and would
            // poison a later restore (see ADR-0058).
            return vec![crate::store::StoredSegment {
                start: 0,
                end: 0,
                done: self.total_done(),
                state: SegState::Idle,
            }];
        }
        self.segments
            .iter()
            .map(|s| crate::store::StoredSegment {
                start: s.start,
                end: s.end,
                done: s.done,
                // The live state rides with the mirror for the snapshot path only; the store's
                // columns stay (start, end, done) (ADR-0017 decision 4).
                state: s.state,
            })
            .collect()
    }

    pub(crate) fn from_stored(
        total_len: u64,
        stored: &[crate::store::StoredSegment],
    ) -> Result<Self, DownloadError> {
        if stored.is_empty() {
            return Ok(Self::new(total_len));
        }
        let segments = stored
            .iter()
            .map(|s| {
                let len = if s.end >= s.start {
                    s.end - s.start + 1
                } else {
                    0
                };
                let state = if s.done >= len {
                    SegState::Complete
                } else {
                    SegState::Idle
                };
                let mut seg = Segment::new_range(s.start, s.end);
                seg.done = s.done;
                seg.state = state;
                seg
            })
            .collect();
        Self::from_segments(total_len, segments)
    }

    pub fn find_by_start(&self, start: u64) -> Option<(usize, &Segment)> {
        self.segments
            .iter()
            .enumerate()
            .find(|(_, s)| s.start == start)
    }

    pub fn find_by_start_mut(&mut self, start: u64) -> Option<(usize, &mut Segment)> {
        self.segments
            .iter_mut()
            .enumerate()
            .find(|(_, s)| s.start == start)
    }

    pub fn advance_by_start(&mut self, start: u64, bytes: u64) -> Result<(), DownloadError> {
        let (idx, _) = self
            .find_by_start(start)
            .ok_or_else(|| DownloadError::Io("segment not found".into()))?;
        self.advance(idx, bytes)
    }

    pub fn insert_after(&mut self, start: u64, new_seg: Segment) -> Result<usize, DownloadError> {
        let (idx, _) = self
            .find_by_start(start)
            .ok_or_else(|| DownloadError::Io("segment not found".into()))?;
        self.segments.insert(idx + 1, new_seg);
        self.check_invariants()
            .map_err(|e| DownloadError::Io(e.to_string()))?;
        Ok(idx + 1)
    }
}

// ---------------------------------------------------------------- telemetry (step 6, ADR-0017)

/// How one telemetry range is progressing.
///
/// Distinct from [`SegState`] because a range on the wire may be a *bucket* of several
/// segments: it then has no single connection, and [`SegmentState::Partial`] says "bytes are on
/// disk, no worker is attached" without claiming which pass left them there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentState {
    /// Nothing on disk for this range.
    Idle,
    /// Some bytes on disk, no worker attached.
    Partial,
    /// A worker is streaming this range right now.
    Active,
    /// The whole range is on disk.
    Complete,
    /// The last attempt on this range failed (no engine path sets `SegState::Failed` today; the
    /// mapping is total so a future one cannot silently read as idle).
    Failed,
}

impl SegmentState {
    /// The wire name the IPC payload carries (ADR-0017 decision 2).
    pub fn as_str(self) -> &'static str {
        match self {
            SegmentState::Idle => "idle",
            SegmentState::Partial => "partial",
            SegmentState::Active => "active",
            SegmentState::Complete => "complete",
            SegmentState::Failed => "failed",
        }
    }
}

/// One byte range of a job as the Connections tab draws it (step 6, ADR-0017).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentTelemetry {
    pub start: u64,
    /// Inclusive end offset, matching [`Segment::end`].
    pub end: u64,
    pub done: u64,
    pub state: SegmentState,
}

impl SegmentTelemetry {
    /// Bytes in this range; `end` is inclusive.
    pub fn len(&self) -> u64 {
        if self.end >= self.start {
            self.end - self.start + 1
        } else {
            0
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Live status of one connection slot (`Info` column in the download dialog).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionState {
    /// Worker spawned and awaiting HTTP response headers (`Connecting...`).
    Connecting,
    /// Worker is actively streaming response body bytes (`Receiving data...`).
    Receiving,
    /// Slot finished its assigned work and no further splittable range remains (`Completed.`).
    Completed,
    /// Slot is currently inactive or closed (`Disconnect.`).
    Disconnected,
}

impl ConnectionState {
    /// Status string displayed in the connection table's `Info` column.
    pub fn info_str(self) -> &'static str {
        match self {
            ConnectionState::Connecting => "Connecting...",
            ConnectionState::Receiving => "Receiving data...",
            ConnectionState::Completed => "Completed.",
            ConnectionState::Disconnected => "Disconnect.",
        }
    }
}

/// Per-connection-slot telemetry for the download dialog's connection table (`N.`, `Downloaded`,
/// `Info`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectionTelemetry {
    /// 1-based connection slot index (`1..=N`).
    pub id: usize,
    /// Cumulative bytes written by this connection slot across all segments it has worked on.
    pub downloaded: u64,
    /// Live state of this connection slot.
    pub state: ConnectionState,
}

/// Cap on the ranges one snapshot carries (I8).
///
/// Worker ranges are never merged and the table holds at most one per live worker, so any run
/// within the engine's connection ceiling (16, plan 4.4) plus its idle runs rides verbatim.
/// A measured run of 64 ranges is about 3 KiB of JSON per job per poll.
pub const TELEMETRY_CAP: usize = 64;

/// Builds the bounded telemetry list a snapshot carries (step 6, ADR-0017).
///
/// Every range a worker is on stays verbatim, so counting `Active` rows gives the live
/// connection count. The rest fold into contiguous buckets, which keeps the list an exact
/// partition of `[0, total)` (I3) with exact byte sums, whatever the segment count.
pub(crate) fn telemetry(
    segments: &[crate::store::StoredSegment],
    running: bool,
) -> Vec<SegmentTelemetry> {
    if segments.is_empty() {
        return Vec::new();
    }
    let has_worker =
        |s: &crate::store::StoredSegment| running && matches!(s.state, SegState::Active(_));

    // Maximal runs of consecutive ranges without a worker on them. One bucket per run always
    // fits the budget while the connection ceiling holds (at most 16 workers, so at most 17
    // runs, against a budget of at least 48).
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (i, s) in segments.iter().enumerate() {
        if has_worker(s) {
            continue;
        }
        match runs.last_mut() {
            Some(r) if r.1 == i => r.1 = i + 1,
            _ => runs.push((i, i + 1)),
        }
    }

    let kept = segments.len() - runs.iter().map(|(a, b)| b - a).sum::<usize>();
    let budget = TELEMETRY_CAP.saturating_sub(kept).max(1);
    debug_assert!(
        runs.len() <= budget,
        "the connection ceiling must keep idle runs within the telemetry budget"
    );

    // Bucket size in segments, grown until the buckets fit the budget.
    let longest = runs.iter().map(|(a, b)| b - a).max().unwrap_or(1);
    let mut per_bucket = (segments.len() - kept).div_ceil(budget).max(1);
    while per_bucket < longest
        && runs
            .iter()
            .map(|(a, b)| (b - a).div_ceil(per_bucket))
            .sum::<usize>()
            > budget
    {
        per_bucket += 1;
    }

    let mut out: Vec<SegmentTelemetry> = Vec::with_capacity(kept + budget);
    let mut run_idx = 0usize;
    let mut cursor = 0usize;
    while cursor < segments.len() {
        if has_worker(&segments[cursor]) {
            let s = &segments[cursor];
            out.push(SegmentTelemetry {
                start: s.start,
                end: s.end,
                done: s.done,
                state: SegmentState::Active,
            });
            cursor += 1;
            continue;
        }
        let (a, b) = runs[run_idx];
        run_idx += 1;
        let mut i = a;
        while i < b {
            let j = (i + per_bucket).min(b);
            out.push(bucket(&segments[i..j], running));
            i = j;
        }
        cursor = b;
    }
    out
}

/// Folds a contiguous group of ranges into one, keeping byte coverage and sums exact.
///
/// The state is what the group's bytes say: a worker on any part makes the whole range active
/// (the engine only merges ranges no worker is on, so this is the verbatim case too), and a
/// group with no worker reads as finished, partial or untouched by its bytes.
fn bucket(parts: &[crate::store::StoredSegment], running: bool) -> SegmentTelemetry {
    let done: u64 = parts.iter().map(|s| s.done).sum();
    let complete = |s: &crate::store::StoredSegment| {
        let len = s.end.saturating_sub(s.start) + 1;
        s.end >= s.start && s.done >= len
    };
    let state = if running && parts.iter().any(|s| matches!(s.state, SegState::Active(_))) {
        SegmentState::Active
    } else if parts.iter().any(|s| matches!(s.state, SegState::Failed(_))) {
        SegmentState::Failed
    } else if parts.iter().all(complete) {
        SegmentState::Complete
    } else if done > 0 {
        SegmentState::Partial
    } else {
        SegmentState::Idle
    };
    SegmentTelemetry {
        start: parts[0].start,
        end: parts[parts.len() - 1].end,
        done,
        state,
    }
}

#[cfg(test)]
mod telemetry_tests {
    use super::*;
    use crate::store::StoredSegment;

    fn seg(start: u64, len: u64, done: u64, state: SegState) -> StoredSegment {
        StoredSegment::from_row(start, start + len - 1, done).with_state(state)
    }

    /// SEG3 (plan step 6): with many splits the wire list stays bounded, and stays an exact
    /// partition with exact byte sums — the tab can draw every byte exactly once.
    #[test]
    fn seg3_telemetry_is_bounded_and_exact_with_many_splits() {
        // 300 one-byte ranges: a quarter finished, one range in every sixteen carrying a worker.
        let stored: Vec<StoredSegment> = (0..300u64)
            .map(|i| {
                let state = if i % 16 == 5 {
                    SegState::Active(1)
                } else if i % 4 == 0 {
                    SegState::Complete
                } else {
                    SegState::Idle
                };
                let done = if i % 16 == 5 {
                    0
                } else {
                    u64::from(i % 4 == 0)
                };
                seg(i, 1, done, state)
            })
            .collect();
        let expected_done: u64 = stored.iter().map(|s| s.done).sum();

        let rows = telemetry(&stored, true);
        assert!(
            rows.len() <= TELEMETRY_CAP,
            "payload must stay bounded, got {} rows",
            rows.len()
        );
        assert_eq!(rows[0].start, 0, "the list must start at offset 0");
        assert_eq!(rows[rows.len() - 1].end, 299, "and reach the last byte");
        for pair in rows.windows(2) {
            assert_eq!(
                pair[0].end + 1,
                pair[1].start,
                "ranges must tile the file with no gap or overlap"
            );
        }
        assert_eq!(
            rows.iter().map(|r| r.done).sum::<u64>(),
            expected_done,
            "bucketing must not lose or invent bytes"
        );
        let active_rows = rows
            .iter()
            .filter(|r| r.state == SegmentState::Active)
            .count();
        assert_eq!(
            active_rows,
            stored
                .iter()
                .filter(|s| matches!(s.state, SegState::Active(_)))
                .count(),
            "every worker range must stay its own row: the count is the connection count"
        );
    }

    /// SEG3: a bucket's state is what its own bytes say — no range may read finished because a
    /// neighbour is, nor idle while bytes are on disk.
    #[test]
    fn seg3_bucket_state_reflects_its_bytes() {
        // 100 finished two-byte ranges, then 100 half-done, then 100 untouched: more than the
        // cap, so the reduction has to fold each group.
        let stored: Vec<StoredSegment> = (0..300u64)
            .map(|i| match i {
                ..100 => seg(i * 2, 2, 2, SegState::Complete),
                100..200 => seg(i * 2, 2, 1, SegState::Idle),
                _ => seg(i * 2, 2, 0, SegState::Idle),
            })
            .collect();

        let rows = telemetry(&stored, true);
        assert!(rows.len() <= TELEMETRY_CAP);
        assert!(
            rows.iter().any(|r| r.state == SegmentState::Complete),
            "a bucket of finished ranges reads finished"
        );
        assert!(
            rows.iter().any(|r| r.state == SegmentState::Partial),
            "a bucket with bytes on disk and no worker reads partial"
        );
        assert!(
            rows.iter().any(|r| r.state == SegmentState::Idle),
            "a bucket of untouched ranges reads idle"
        );
        assert!(
            rows.iter()
                .all(|r| r.state != SegmentState::Complete || r.done == r.len()),
            "a finished range must have every byte on disk"
        );
    }

    /// SEG3: a bucket holding a worker is active, and the file's bytes are never double-counted.
    #[test]
    fn seg3_bucket_with_a_worker_reads_active() {
        let mut stored: Vec<StoredSegment> = (0..300u64)
            .map(|i| seg(i, 1, u64::from(i % 4 == 0), SegState::Idle))
            .collect();
        // One worker in the middle of the table.
        stored[150] = seg(150, 1, 0, SegState::Active(3));

        let rows = telemetry(&stored, true);
        assert!(rows.len() <= TELEMETRY_CAP);
        let active: Vec<_> = rows
            .iter()
            .filter(|r| r.state == SegmentState::Active)
            .collect();
        assert_eq!(active.len(), 1, "the worker range must ride verbatim");
        assert_eq!(active[0].start, 150);
        assert_eq!(active[0].end, 150);
        let sum: u64 = rows.iter().map(|r| r.done).sum();
        let expected: u64 = (0..300u64).filter(|i| i % 4 == 0).count() as u64;
        assert_eq!(sum, expected, "bucketing must not invent or lose bytes");
    }

    /// A stopped job reports no worker ranges, so the tab's connection count cannot claim
    /// connections that are gone (ADR-0017 decision 6).
    #[test]
    fn seg3_stopped_job_reports_no_worker_ranges() {
        let stored: Vec<StoredSegment> = (0..8u64)
            .map(|i| {
                let done = i * 10;
                seg(i * 100, 100, done, SegState::Active(1))
            })
            .collect();

        let rows = telemetry(&stored, false);
        assert!(
            rows.iter().all(|r| r.state != SegmentState::Active),
            "no range may read as active once the job stopped"
        );
        assert_eq!(rows.len(), 8, "a small table rides verbatim");
    }

    /// Small tables ride the wire exactly as the engine holds them.
    #[test]
    fn seg3_small_table_rides_verbatim() {
        let stored = vec![
            seg(0, 10, 10, SegState::Complete),
            seg(10, 4, 2, SegState::Active(2)),
            seg(14, 86, 0, SegState::Idle),
        ];
        let rows = telemetry(&stored, true);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].state, SegmentState::Complete);
        assert_eq!(rows[1].state, SegmentState::Active);
        assert_eq!(rows[1].done, 2);
        assert_eq!(rows[2].state, SegmentState::Idle);
        assert_eq!(rows[2].len(), 86);
    }

    /// A ranged child the server refused never wrote a byte, so its tail goes straight back to
    /// the segment below it and the survivor streams it on the same open request.
    #[test]
    fn a_refused_child_hands_its_tail_back_to_the_survivor() {
        let mut table = SegmentTable::new(1_000);
        assert_eq!(table.split(0, 100).unwrap(), Some(1));
        assert_eq!(table.segments().len(), 2);

        assert_eq!(table.merge_tail(500, false), Some(999));
        assert_eq!(table.segments().len(), 1);
        assert_eq!(table.segments()[0].end, 999);
        assert_eq!(
            table.segments()[0].done,
            0,
            "the survivor's prefix is untouched"
        );
        table.check_invariants().unwrap();
    }

    /// A slice that is fully written is only "complete" as a row: its worker is holding the body
    /// open at the slice end, so a refused child's tail can go back to it.
    #[test]
    fn a_held_open_slice_takes_its_tail_back() {
        let mut table = SegmentTable::new(1_000);
        table.split(0, 100).unwrap();
        table.advance(0, 500).unwrap();
        assert!(table.segments()[0].is_complete());

        assert_eq!(table.merge_tail(500, true), Some(999));
        assert_eq!(table.segments().len(), 1);
        assert_eq!(table.segments()[0].done, 500);
        assert!(!table.segments()[0].is_complete(), "the tail is open again");
        table.check_invariants().unwrap();
    }

    /// Anything the child may have written, or a completed child, stays its own: folding it back
    /// would silently drop counted bytes.
    #[test]
    fn only_an_untouched_idle_child_can_be_folded_back() {
        let mut table = SegmentTable::new(1_000);
        table.split(0, 100).unwrap();

        table.segments_mut()[1].state = SegState::Active(1);
        assert_eq!(
            table.merge_tail(500, false),
            None,
            "an active child streams itself"
        );

        table.segments_mut()[1].state = SegState::Idle;
        table.segments_mut()[1].done = 10;
        assert_eq!(table.merge_tail(500, false), None, "its bytes are counted");

        table.segments_mut()[1].done = 0;
        table.segments_mut()[1].state = SegState::Complete;
        assert_eq!(
            table.merge_tail(500, false),
            None,
            "a complete child owns its tail"
        );

        assert_eq!(
            table.merge_tail(0, false),
            None,
            "the first segment has no predecessor"
        );
        assert_eq!(table.merge_tail(999, false), None, "not a segment start");
    }

    /// Single-stream collapse when the first connection's open response carries the tail: the plan
    /// becomes ONE segment owned by that slot, and the bytes below `keep` stay counted (ADR-0077).
    #[test]
    fn a_corruption_collapse_keeps_the_prefix_on_one_connection() {
        let mut table = SegmentTable::new(1_000);
        table.split(0, 100).unwrap();
        table.advance(0, 300).unwrap();

        table.collapse_into_first(300, 2).unwrap();
        assert_eq!(table.segments().len(), 1);
        assert_eq!(table.segments()[0].start, 0);
        assert_eq!(table.segments()[0].end, 999);
        assert_eq!(table.segments()[0].done, 300);
        assert_eq!(table.segments()[0].state, SegState::Active(2));
        assert!(!table.is_complete(), "the tail is still to fetch");
        table.check_invariants().unwrap();
    }
}
