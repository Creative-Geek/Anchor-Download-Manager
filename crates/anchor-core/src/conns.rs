//! Connection policy for a segmented download: how many workers one job may run, and when the
//! next one may start. `ConnectionBudget` is the state of that policy; `schedule_workers` is the
//! only thing that starts workers, pre-splits idle segments or steals tail work.
//!
//! A 429/503 belongs to that one connection, not to the job (ADR-0050): the refused connection
//! restarts on the next scheduler tick, every other connection keeps streaming, the configured
//! count is left alone, and no `Retry-After` is read.
//!
//! The one hold left is the short pace before a re-probe, which only matters when the connection
//! limit is raised while a job runs.
//!
//! `job.rs` owns the select loop and asks; the re-probe policy lives here rather than in that
//! loop.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The pace between two accepted probes: a connection the server accepted is proven, and the next
/// probe goes out one scheduler step later instead of in the same call.
const PROBE_BASE: Duration = Duration::from_millis(50);

/// Scratch block size: the unit the first-split heuristic counts in. It is separate from the
/// minimum slice (116,800 = ten of these in the fast profile) because the formula adds one block
/// to the source slot's downloaded counter and multiplies the sum by ten (ADR-0056).
const FIRST_SPLIT_BLOCK: u64 = 11_680;

/// The broadband and slow split floors differ by a factor of ten, and the broadband floor also
/// serves as the rate threshold so the ratio alone governs the split policy (ADR-0079).
const SLOW_SPEED_FLOOR_DIVISOR: u64 = 10;

use crate::rate::RateMeter;

use tokio::sync::{Notify, mpsc};
use url::Url;

use crate::Engine;
use crate::job::{
    ActorEvent, FragmentReq, WorkerBounds, WorkerHandle, WriterCommand, spawn_worker_task,
};
use crate::limiter::SharedLimiter;
use crate::segments::{ConnectionState, ConnectionTelemetry, SegState, Segment, SegmentTable};

/// The state that decides how fast a job may start connections: the cap the engine has proven it
/// may use, and — for the pace between probes — the instant before which scheduling waits.
pub(crate) struct ConnectionBudget {
    /// Upper bound on concurrent workers for this job: `job_connection_limit()` clamped to
    /// 1..=32. A refusal never lowers it (ADR-0050); it rises one connection at a time when the
    /// limit is raised while the job runs and that extra connection streams bytes.
    host_cap: usize,
    /// While this instant is in the future, `schedule_workers` returns early: the short pace
    /// before the next probe. A 429/503 does not open one (ADR-0050).
    hold_until: Option<Instant>,
    /// Set when this pass placed the first chunk's first split, so the ten-times-progress
    /// heuristic runs once and every later split takes the midpoint (ADR-0056).
    first_split_done: bool,
    /// Collapsed single-stream mode after repeated seam mismatches: exactly one worker, no
    /// pre-splits and no dynamic splits for the rest of the pass (ADR-0077).
    single_stream: bool,
    /// Active POST payload `(data, content_type)` for direct POST downloads, where child range
    /// workers also issue POST + body.
    pub(crate) post: Option<(String, Option<String>)>,
    /// The job's shared rate meter: the split floor is chosen from the figure it holds, which is
    /// read at every split decision (ADR-0079).
    rate: Arc<RateMeter>,
    /// The broadband floor from the engine's configuration (116,800 by default). The slow floor
    /// is a tenth of it.
    broadband_floor: u64,
}

impl ConnectionBudget {
    /// Start from the job's configured connection limit, with no throttle open. A new pass is
    /// therefore a clean slate: pause → resume re-attempts the full count (ADR-0016 decision 6).
    pub(crate) fn new(engine: &Engine, rate: Arc<RateMeter>) -> Self {
        Self {
            host_cap: engine
                .job_connection_limit()
                .clamp(1, crate::MAX_CONNECTIONS_PER_FILE),
            hold_until: None,
            first_split_done: false,
            single_stream: false,
            post: None,
            rate,
            broadband_floor: engine.config.min_split_size.max(SLOW_SPEED_FLOOR_DIVISOR),
        }
    }

    /// Adaptive split floor: the broadband value when the measured rate exceeds it after warmup,
    /// and a tenth of it otherwise. On a fresh pass where the speed estimator reads zero, start on
    /// the small floor so a small file or slower server can still scale up, then raise it once the
    /// rate proves out (ADR-0079).
    pub(crate) fn split_floor(&self) -> u64 {
        if self.rate.floor_rate() > self.broadband_floor {
            self.broadband_floor
        } else {
            (self.broadband_floor / SLOW_SPEED_FLOOR_DIVISOR).max(1)
        }
    }

    /// Ramp gate: a new connection starts only while **more slices are
    /// streaming with work left than children are still connecting**. That is what turns the climb
    /// into waves — one child, wait for it to stream, then two, then four — and it is the only rule
    /// there is: a live transfer and a stored plan both grow this way (ADR-0082).
    pub(crate) fn may_start(&self, streaming_with_work: usize, connecting: usize) -> bool {
        streaming_with_work > connecting
    }

    /// Single-stream mode after a corruption mismatch: keep the bytes, drop the other connections, and
    /// carry the rest of the file over one stream (ADR-0077). No probe, no re-ramp.
    pub(crate) fn collapse_to_one(&mut self) {
        self.single_stream = true;
        self.host_cap = 1;
        self.hold_until = None;
    }

    /// How many workers may run right now: the proven cap, or exactly one more while a probe is
    /// due — the cap is below the job's ceiling and no hold is open (ADR-0016 decision 3). A
    /// collapsed job is held at exactly one, with no probe.
    pub(crate) fn allowed_workers(&self, limit: usize) -> usize {
        if self.single_stream {
            return 1;
        }
        let base = self.host_cap.min(limit);
        if base < limit && !self.held() {
            base + 1
        } else {
            base
        }
    }

    /// Whether the connections in flight are above the proven cap, i.e. a probe is under way.
    pub(crate) fn probe_in_flight(&self, active: usize) -> bool {
        active > self.host_cap
    }

    /// The silence patience a newly spawned worker gets: 30 s, or 300 s when the task is
    /// single-stream.
    /// Single-stream mode means the task cannot use byte ranges at all — the server refused them,
    /// or a seam mismatch collapsed it — so a restart costs the whole file. A job that is merely configured
    /// for one connection keeps the short threshold: its server still honours ranges, so a retry
    /// resumes where the silence began (ADR-0083).
    pub(crate) fn stall_patience(&self, base: Duration) -> Duration {
        if self.single_stream { base * 10 } else { base }
    }

    /// A probe reached streaming: the extra connection is real, so the cap rises by one (never
    /// above the ceiling) and the next probe waits one base step.
    pub(crate) fn on_probe_accepted(&mut self, limit: usize) {
        let prev = self.host_cap;
        self.host_cap = (self.host_cap + 1).min(limit.clamp(1, crate::MAX_CONNECTIONS_PER_FILE));
        self.hold_until = Some(Instant::now() + PROBE_BASE);
        tracing::debug!(
            prev_cap = prev,
            new_cap = self.host_cap,
            "probed connection accepted; connection cap rises"
        );
    }

    /// Whether scheduling is being held back (the `select!` arm's condition).
    pub(crate) fn held(&self) -> bool {
        self.hold_until.is_some_and(|until| Instant::now() < until)
    }

    /// The `select!` arm: sleep until the open hold expires, or never wake when there is none, so
    /// the loop keeps serving commands and worker events while a job is held back.
    pub(crate) async fn wait_for_hold(&self) {
        if let Some(until) = self.hold_until {
            let now = Instant::now();
            if until > now {
                tokio::time::sleep(until - now).await;
            }
        } else {
            std::future::pending().await
        }
    }

    /// The hold has been served: scheduling may resume (a re-probe, if one is due).
    pub(crate) fn clear_hold(&mut self) {
        self.hold_until = None;
    }
}

/// Picks the lowest connection slot (`0..N`) not currently held by an active worker, creating
/// the slot entry if needed and setting its status to `Connecting...`.
fn claim_connection_slot(
    active_workers: &HashMap<u64, WorkerHandle>,
    connections: &mut Vec<ConnectionTelemetry>,
) -> usize {
    let mut slot = 0usize;
    while active_workers.values().any(|w| w.slot == slot) {
        slot += 1;
    }
    if slot >= connections.len() {
        connections.push(ConnectionTelemetry {
            id: slot + 1,
            downloaded: 0,
            state: ConnectionState::Connecting,
        });
    } else {
        connections[slot].state = ConnectionState::Connecting;
    }
    slot
}

#[allow(clippy::too_many_arguments)]
fn start_worker_on_range(
    slot: usize,
    start: u64,
    fetch_start: u64,
    fetch_end: u64,
    fragment: Option<FragmentReq>,
    stall_timeout: std::time::Duration,
    part_path: &Path,
    active_workers: &mut HashMap<u64, WorkerHandle>,
    engine: &Engine,
    url: &Url,
    headers: &[(String, String)],
    post: Option<(String, Option<String>)>,
    writer_tx: &mpsc::Sender<WriterCommand>,
    event_tx: &mpsc::Sender<ActorEvent>,
    job_limiter: &SharedLimiter,
    park_rx: &tokio::sync::watch::Receiver<bool>,
) {
    let open_ended =
        fragment.as_ref().is_some_and(|f| f.byte_range.is_none()) && fetch_end == u64::MAX - 1;
    // A worker started on a stored slice or a split always asks for a closed range: the open-ended
    // request belongs to the pass's first live response (slot 0), which is the survivor that
    // absorbs a refused child's tail (ADR-0080, ADR-0082).
    let bounds = Arc::new(Mutex::new(WorkerBounds {
        current_offset: fetch_start,
        current_end: fetch_end,
        asked_end: fetch_end,
        holding: false,
        open_ended,
        split_tail: false,
        hold_for_seam: false,
    }));
    tracing::debug!(
        slot,
        start,
        fetch_start,
        fetch_end,
        fragmented = fragment.is_some(),
        stall_timeout_ms = stall_timeout.as_millis(),
        "worker spawned on range"
    );
    let shrink_notify = Arc::new(Notify::new());
    let abort_handle = spawn_worker_task(
        engine.clone(),
        url.clone(),
        headers.to_vec(),
        post,
        start,
        fetch_start,
        fetch_end,
        false,
        fragment,
        Some(part_path.to_path_buf()),
        writer_tx.clone(),
        event_tx.clone(),
        bounds.clone(),
        shrink_notify.clone(),
        stall_timeout,
        job_limiter.clone(),
        park_rx.clone(),
    );
    active_workers.insert(
        start,
        WorkerHandle {
            slot,
            bounds,
            shrink_notify,
            abort_handle,
            streaming: false,
        },
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn schedule_workers(
    table: &mut SegmentTable,
    active_workers: &mut HashMap<u64, WorkerHandle>,
    connections: &mut Vec<ConnectionTelemetry>,
    budget: &mut ConnectionBudget,
    children_allowed: bool,
    engine: &Engine,
    url: &Url,
    headers: &[(String, String)],
    part_path: &Path,
    writer_tx: &mpsc::Sender<WriterCommand>,
    event_tx: &mpsc::Sender<ActorEvent>,
    job_limiter: SharedLimiter,
    park_rx: &tokio::sync::watch::Receiver<bool>,
) {
    if *park_rx.borrow() {
        // The dialog's budget is spent: the workers are parked with their responses open, and a
        // new connection would only connect to wait (P-37, ADR-0058).
        return;
    }
    if budget.held() {
        return;
    }
    let fragmented = table.is_fragmented();
    if !children_allowed && !(fragmented && active_workers.is_empty()) {
        // The server has told us it will not serve pieces (ADR-0053): the worker that is still
        // streaming owns the rest of the file, and nothing here may open another request.
        return;
    }
    let allowed = budget.allowed_workers(engine.job_connection_limit());
    let loop_cap = if !children_allowed || budget.single_stream {
        1
    } else {
        allowed
    };
    // Quiet threshold: 30 s, or 300 s for a task that cannot use byte ranges (ADR-0083).
    let stall_timeout = budget.stall_patience(engine.config.stall_timeout);

    // The floor is re-read from the current rate at every scheduling call (ADR-0079).
    let min_split = budget.split_floor();

    // 1. Start idle slices one wave at a time, gated by the same concurrency rule used for dynamic
    // splits. A slice opens only while more slices are streaming with work left than children are
    // still connecting, so a stored plan's remaining pieces join gradually rather than all at once
    // (ADR-0082). A pass with nothing in flight always opens one worker to recover from connection
    // loss.
    while active_workers.len() < loop_cap {
        let (streaming_with_work, connecting) =
            ramp_counters(active_workers, min_split, fragmented);
        // If nothing is carrying bytes or connecting, always re-dispatch one worker so a stalled or
        // parked survivor cannot strand an idle slice (ADR-0082).
        let nothing_in_flight = connecting == 0 && streaming_with_work == 0;
        if !nothing_in_flight && !budget.may_start(streaming_with_work, connecting) {
            break;
        }
        let Some(idx) = table
            .segments()
            .iter()
            .position(|s| s.state == SegState::Idle && !s.is_complete())
        else {
            break;
        };
        let seg = &table.segments()[idx];
        let fragment = seg.fragment_url.as_ref().map(|u| FragmentReq {
            url: u.clone(),
            byte_range: seg.byte_range,
        });
        let (start, fetch_start, fetch_end) = if fragment.is_some() {
            let end = seg
                .frag_len
                .map(|l| l.saturating_sub(1))
                .unwrap_or(u64::MAX - 1);
            (seg.start, 0, end)
        } else {
            (seg.start, seg.start + seg.done, seg.end)
        };
        let slot = claim_connection_slot(active_workers, connections);
        table.segments_mut()[idx].state = SegState::Active(slot);
        start_worker_on_range(
            slot,
            start,
            fetch_start,
            fetch_end,
            fragment,
            stall_timeout,
            part_path,
            active_workers,
            engine,
            url,
            headers,
            budget.post.clone(),
            writer_tx,
            event_tx,
            &job_limiter,
            park_rx,
        );
    }

    if fragmented {
        return;
    }

    // 2. Dynamic tail splitting for active streaming workers (largest-remaining selection,
    // applied synchronously against `WorkerBounds` with zero round-trip delay, P-35). The same
    // counters are re-read before every start, so children go out in waves - one, then two, then
    // four - and a child never waits on the previous one's *success*, only on it reaching the
    // streaming state. The first split of the first chunk uses the ten-times-progress heuristic;
    // every later one is the midpoint (ADR-0056).
    while !budget.single_stream && active_workers.len() < allowed {
        let (streaming_with_work, connecting) = ramp_counters(active_workers, min_split, false);
        if !budget.may_start(streaming_with_work, connecting) {
            break;
        }
        let candidate = table
            .segments()
            .iter()
            .enumerate()
            .filter_map(|(idx, s)| {
                let w = active_workers.get(&s.start)?;
                if !w.streaming {
                    return None;
                }
                let b = w.bounds.lock().unwrap_or_else(|p| p.into_inner());
                let live_offset = b.current_offset.max(s.start + s.done);
                let live_rem = (b.current_end + 1).saturating_sub(live_offset);
                (live_rem >= 2 * min_split).then_some((idx, s.start, s.done, live_rem))
            })
            .max_by_key(|&(_, _, _, live_rem)| live_rem);

        let Some((idx, start, seg_done, _)) = candidate else {
            break;
        };

        let Some(split) = active_workers.get(&start).and_then(|worker| {
            let mut b = worker.bounds.lock().unwrap_or_else(|p| p.into_inner());
            let live_offset = b.current_offset.max(start + seg_done);
            let remaining = (b.current_end + 1).saturating_sub(live_offset);
            if remaining < 2 * min_split {
                return None;
            }
            let midpoint = live_offset + remaining / 2;
            let split_offset = if start == 0 && !budget.first_split_done {
                // First split of the task's initial chunk: starts at
                // `start + (downloaded + FIRST_SPLIT_BLOCK) * 10`, clamped to the midpoint
                // (116,800 when nothing has been read yet, 233,600 after one block).
                budget.first_split_done = true;
                let downloaded = live_offset.saturating_sub(start);
                start
                    .saturating_add(
                        downloaded
                            .saturating_add(FIRST_SPLIT_BLOCK)
                            .saturating_mul(10),
                    )
                    .min(midpoint)
                    // The parent keeps at least one minimum slice even when the heuristic's
                    // fixed block is smaller than a configured minimum (the default is equal).
                    .max(live_offset.saturating_add(min_split))
            } else {
                midpoint
            };
            let new_victim_end = split_offset - 1;
            let orig_end = b.current_end;
            b.current_end = new_victim_end;
            // The parent's response still holds the child's first bytes; the worker reads a
            // 64-byte window past its new end and reports it for the seam comparison
            // (ADR-0075). Hold it open until that seam resolves: on a mismatch the
            // collapse needs this same response to carry the rest of the file (ADR-0077).
            b.split_tail = true;
            b.hold_for_seam = true;
            worker.shrink_notify.notify_one();
            Some((split_offset, new_victim_end, orig_end))
        }) else {
            break;
        };

        let (split_offset, new_victim_end, orig_end) = split;
        if let Some(seg) = table.segments_mut().get_mut(idx) {
            seg.end = new_victim_end;
        }
        let slot = claim_connection_slot(active_workers, connections);
        let mut new_seg = Segment::new_range(split_offset, orig_end);
        new_seg.state = SegState::Active(slot);
        let _ = table.insert_after(start, new_seg);
        start_worker_on_range(
            slot,
            split_offset,
            split_offset,
            orig_end,
            None,
            stall_timeout,
            part_path,
            active_workers,
            engine,
            url,
            headers,
            budget.post.clone(),
            writer_tx,
            event_tx,
            &job_limiter,
            park_rx,
        );
    }
}

/// Two ramp counters: slices that are streaming and still have enough work left to be split
/// again, and children whose response has not started streaming yet.
///
/// Count every streaming slice with bytes left; the `2 * min_split` floor is the same one the
/// splitter applies before subdividing, so a slice too small to split cannot open a child here
/// either.
fn ramp_counters(
    active_workers: &HashMap<u64, WorkerHandle>,
    min_split: u64,
    fragmented: bool,
) -> (usize, usize) {
    let mut streaming_with_work = 0usize;
    let mut connecting = 0usize;
    for worker in active_workers.values() {
        if !worker.streaming {
            connecting += 1;
            continue;
        }
        if fragmented {
            streaming_with_work += 1;
            continue;
        }
        let bounds = worker.bounds.lock().unwrap_or_else(|p| p.into_inner());
        let remaining = (bounds.current_end + 1).saturating_sub(bounds.current_offset);
        if remaining >= 2 * min_split {
            streaming_with_work += 1;
        }
    }
    (streaming_with_work, connecting)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn budget() -> ConnectionBudget {
        ConnectionBudget {
            host_cap: 8,
            hold_until: None,
            first_split_done: false,
            single_stream: false,
            post: None,
            rate: Arc::new(RateMeter::new()),
            broadband_floor: 116_800,
        }
    }

    /// Use the broadband floor while the measured rate is above it, and a tenth of it otherwise. A
    /// fresh pass has no rate yet, so it starts on the small floor (ADR-0079).
    #[test]
    fn the_split_floor_follows_the_measured_rate() {
        let budget = budget();
        assert_eq!(budget.split_floor(), 11_680, "no rate sampled yet");

        // The meter is fed by the actor; seeding it here is the same figure a fast pass holds.
        budget.rate.seed_for_test(116_801);
        assert_eq!(
            budget.split_floor(),
            116_800,
            "one byte per second above the threshold is broadband"
        );

        budget.rate.seed_for_test(116_800);
        assert_eq!(
            budget.split_floor(),
            11_680,
            "the threshold itself uses <= and stays on the slow floor"
        );
    }

    /// A connection starts only while `slices streaming with work left > children connecting`. The
    /// waves fall out of the same predicate: one child, then two, then four. There is no second,
    /// ungated shape: a stored plan grows by this rule too (ADR-0082).
    #[test]
    fn a_connection_opens_only_while_slices_outnumber_connecting_children() {
        let budget = budget();
        // One slice streaming, nothing connecting: the first child starts.
        assert!(budget.may_start(1, 0));
        // It is connecting and nothing else streams yet, so the next one waits for it.
        assert!(!budget.may_start(1, 1));
        // Two slices streaming: two children go out together, the third waits.
        assert!(budget.may_start(2, 0));
        assert!(budget.may_start(2, 1));
        assert!(!budget.may_start(2, 2));
        // Four slices streaming: four at once.
        assert!(budget.may_start(4, 3));
        assert!(!budget.may_start(4, 4));
        // No slice has work left to split: nothing starts, whatever is connecting.
        assert!(!budget.may_start(0, 0));
    }

    /// Quiet patience follows the range-capability state, not the connection setting: 30 s for a
    /// normal task, 300 s once the task is single-stream (ADR-0083).
    #[test]
    fn the_quiet_patience_is_ten_times_only_for_a_single_stream_task() {
        let base = std::time::Duration::from_secs(30);
        let mut budget = budget();
        assert_eq!(budget.stall_patience(base), base, "a multi-connection task");
        budget.collapse_to_one();
        assert_eq!(
            budget.stall_patience(base),
            base * 10,
            "single-stream mode, where a restart costs the whole file"
        );
    }

    /// Per-file connection ceiling is 32, clamping larger configured limits (ADR-0069).
    #[test]
    fn the_connection_ceiling_is_thirty_two() {
        let mut capped = ConnectionBudget {
            host_cap: crate::MAX_CONNECTIONS_PER_FILE - 1,
            hold_until: None,
            first_split_done: false,
            single_stream: false,
            post: None,
            rate: Arc::new(RateMeter::new()),
            broadband_floor: 116_800,
        };
        capped.on_probe_accepted(64);
        assert_eq!(capped.host_cap, crate::MAX_CONNECTIONS_PER_FILE);
    }

    /// A single-stream collapse pins the pass to one worker and stops the probe from opening a
    /// second one (ADR-0077).
    #[test]
    fn a_collapsed_budget_allows_exactly_one_worker() {
        let mut collapsed = budget();
        collapsed.collapse_to_one();
        assert_eq!(collapsed.allowed_workers(8), 1);
        assert!(!collapsed.held());
        collapsed.on_probe_accepted(8);
        assert_eq!(collapsed.allowed_workers(8), 1);
    }
}
