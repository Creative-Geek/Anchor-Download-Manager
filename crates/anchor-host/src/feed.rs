//! The change feed: one sampler for every subscribed connection, replacing the client's poll
//! (docs/protocol.md 2.15).
//!
//! The rules, in one place:
//!
//! - A job publishing a snapshot is the frame trigger (ADR-0032): the engine publishes per
//!   256 KiB written and per state change, so the frames follow the transfer's own pace. A fast
//!   download refreshes many times a second; a slow one a few; a stalled one stops.
//! - At most one frame per 100 ms: updates inside a 100 ms window are coalesced so fast
//!   transfers report about ten times a second and bytes inside that window ride the next frame.
//! - Frames are *whole-list snapshots*, never deltas, so a frame that is dropped or coalesced
//!   cannot desync a client — the next frame restates everything.
//! - The 300 ms tick is liveness and catch-up only: a new subscriber's first frame, a frame a
//!   slow subscriber could not take, and a job that can still move but has published nothing
//!   (which is how a stalled download still reaches `0 B/s` on screen).
//! - When nothing can move, frames are change-only and the feed is silent. A command that
//!   changes jobs pokes it.
//! - No subscriber, no sampling: a daemon with no window attached does no feed work at all.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anchor_core::Engine;
use anchor_proto::{Action, Event, JobSummaryDto, encode_message};
use tokio::sync::{mpsc, watch};

use crate::handlers::{PromptQueue, dto_from_snapshot};

/// Liveness and catch-up cadence, not the refresh rate (ADR-0032): a job's own publish wakes the
/// feed, and this tick only covers a new subscriber's first frame, a frame a slow client could
/// not take, and a job that can still move but has published nothing.
pub(crate) const FRAME_TICK: Duration = Duration::from_millis(300);

/// The states in which a job can change without a command from a client. A job in one of these
/// keeps the tick alive; anything else waits for a command, and commands poke the feed
/// (`settles_jobs`).
fn can_move_on_its_own(state: &str) -> bool {
    matches!(
        state,
        "Queued" | "Probing" | "Downloading" | "Pausing" | "Verifying"
    )
}

/// Requests that can change what the feed reports. They poke it, so a change becomes a frame
/// instead of something a client has to ask about.
pub(crate) fn settles_jobs(action: &Action) -> bool {
    matches!(
        action,
        Action::AddJob { .. }
            | Action::PauseJob { .. }
            | Action::ResumeJob { .. }
            | Action::CancelJob { .. }
            | Action::SetJobSpeedLimit { .. }
            | Action::RemoveJob { .. }
            | Action::RefreshJob { .. }
            | Action::PauseAll
            | Action::ResumeAll
            | Action::EnqueuePrompt { .. }
            | Action::PopPrompt
            | Action::SetSettings { .. }
    )
}

/// Progress cadence ceiling: skip sending progress frames until at least 100 ms have passed
/// since the previous report, so a fast transfer refreshes about ten times a second. Below this
/// ceiling the frames follow the data; above it they cover more bytes (ADR-0032).
pub(crate) const MIN_FRAME_GAP: Duration = Duration::from_millis(100);

/// Whether the 100 ms window from `last_frame_at` is still open at `now`, so a sample must wait.
fn within_gap(last_frame_at: Option<tokio::time::Instant>, now: tokio::time::Instant) -> bool {
    last_frame_at.is_some_and(|at| now.duration_since(at) < MIN_FRAME_GAP)
}

/// Waits until `at`, or forever when there is no deadline.
async fn wait_until(at: Option<tokio::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending::<()>().await,
    }
}

#[derive(Debug)]
pub(crate) enum FeedMsg {
    Subscribe { id: u64, tx: mpsc::Sender<String> },
    Unsubscribe { id: u64 },
    Poke,
}

/// What a connection holds to join and leave the feed.
#[derive(Clone)]
pub(crate) struct FeedHandle {
    tx: mpsc::UnboundedSender<FeedMsg>,
    next_id: Arc<AtomicU64>,
}

impl FeedHandle {
    /// Registers a connection's reply channel. Frames go into the same queue as replies, so the
    /// one writer task that owns the pipe serializes both.
    pub(crate) fn subscribe(&self, tx: mpsc::Sender<String>) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let _ = self.tx.send(FeedMsg::Subscribe { id, tx });
        id
    }

    pub(crate) fn unsubscribe(&self, id: u64) {
        let _ = self.tx.send(FeedMsg::Unsubscribe { id });
    }

    /// Tells the feed that a request that can settle jobs has just been served.
    pub(crate) fn poke(&self) {
        let _ = self.tx.send(FeedMsg::Poke);
    }
}

/// Starts the feed task. It ends when the host stops.
pub(crate) fn spawn(
    engine: Arc<Engine>,
    prompts: Arc<tokio::sync::Mutex<PromptQueue>>,
    stop_rx: watch::Receiver<()>,
) -> (FeedHandle, tokio::task::JoinHandle<()>) {
    let (tx, rx) = mpsc::unbounded_channel::<FeedMsg>();
    let handle = FeedHandle {
        tx,
        next_id: Arc::new(AtomicU64::new(1)),
    };
    let task = tokio::spawn(run(engine, prompts, stop_rx, rx));
    (handle, task)
}

enum Wake {
    Stop,
    QueueGone,
    Subscribe { id: u64, tx: mpsc::Sender<String> },
    Unsubscribe { id: u64 },
    Sample,
}

async fn run(
    engine: Arc<Engine>,
    prompts: Arc<tokio::sync::Mutex<PromptQueue>>,
    mut stop_rx: watch::Receiver<()>,
    mut rx: mpsc::UnboundedReceiver<FeedMsg>,
) {
    let mut subscribers: HashMap<u64, mpsc::Sender<String>> = HashMap::new();
    let mut last_jobs: Option<Vec<JobSummaryDto>> = None;
    let mut last_prompt_epoch = 0u64;
    let mut prompt_due = false;
    let mut can_move = false;
    // A frame is owed: a subscriber is new, or a previous frame could not be delivered.
    let mut due = false;

    let mut tick = tokio::time::interval(FRAME_TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Progress is the frame trigger (ADR-0032). The tick below is only liveness and catch-up.
    let mut progress = engine.progress_feed();
    // When the last frame went out; the 100 ms ceiling is measured from here.
    let mut last_frame_at: Option<tokio::time::Instant> = None;

    loop {
        let due_at = last_frame_at.map(|at| at + MIN_FRAME_GAP);
        let wake = tokio::select! {
            _ = stop_rx.changed() => Wake::Stop,
            msg = rx.recv() => match msg {
                None => Wake::QueueGone,
                Some(FeedMsg::Subscribe { id, tx }) => Wake::Subscribe { id, tx },
                Some(FeedMsg::Unsubscribe { id }) => Wake::Unsubscribe { id },
                Some(FeedMsg::Poke) => Wake::Sample,
            },
            // A job published progress or changed state: this is the refresh path (ADR-0032).
            wake = progress.changed(), if !subscribers.is_empty() => {
                if wake.is_err() { Wake::Stop } else { Wake::Sample }
            }
            // The 100 ms window closed: send what accumulated inside it.
            _ = wait_until(due_at), if due_at.is_some() && !subscribers.is_empty() => Wake::Sample,
            _ = tick.tick(), if !subscribers.is_empty() && (can_move || due || prompt_due) => Wake::Sample,
        };

        let mut sample = false;
        match wake {
            Wake::Stop | Wake::QueueGone => break,
            Wake::Subscribe { id, tx } => {
                subscribers.insert(id, tx);
                // A fresh subscriber hears about a waiting prompt once, whatever an earlier
                // subscriber was told.
                last_prompt_epoch = 0;
                prompt_due = false;
                due = true;
                sample = true;
            }
            Wake::Unsubscribe { id } => {
                subscribers.remove(&id);
            }
            Wake::Sample => sample = true,
        }

        if subscribers.is_empty() {
            // Nobody is listening: nothing to sample for, and the next subscriber must get a
            // frame even when the world did not move since the last one left.
            last_jobs = None;
            last_prompt_epoch = 0;
            prompt_due = false;
            can_move = false;
            due = false;
            continue;
        }
        if !sample {
            continue;
        }
        // Frame pacing ceiling (ADR-0032): at most one frame per 100 ms. A progress wake inside the
        // window is coalesced by the due-time arm above, which wakes us when the window closes.
        if within_gap(last_frame_at, tokio::time::Instant::now()) {
            continue;
        }

        let jobs: Vec<JobSummaryDto> = match engine.snapshot().await {
            Ok(snaps) => snaps.into_iter().map(dto_from_snapshot).collect(),
            Err(e) => {
                tracing::warn!("change feed: job snapshot failed: {e}");
                continue;
            }
        };
        let changed = last_jobs.as_ref() != Some(&jobs);
        can_move = jobs.iter().any(|job| can_move_on_its_own(&job.state));

        // A frame goes out when the world moved, when a subscriber is new or owed one, or when a
        // job can still move (that last one is the clock: it keeps arriving even when nothing
        // changed, which is exactly a stalled download).
        let mut sent_at = None;
        if changed || due || can_move {
            match encode_message(&Event::jobs_changed(jobs.clone())) {
                Ok(frame) => {
                    due = send_to_all(&mut subscribers, &frame);
                    last_jobs = Some(jobs);
                    sent_at = Some(tokio::time::Instant::now());
                }
                Err(e) => {
                    tracing::warn!("change feed: encoding a frame failed: {e}");
                    sent_at = Some(tokio::time::Instant::now());
                }
            }
        }
        // The deadline exists only while there is something left to send: a frame just sent (so
        // the 100 ms window is open), or a frame still owed (retry when it closes). With nothing
        // to say the window is closed and the next publish frames at once.
        last_frame_at = match (sent_at, due) {
            (Some(at), _) => Some(at),
            (None, true) => last_frame_at,
            (None, false) => None,
        };

        let (pending, epoch) = {
            let queue = prompts.lock().await;
            (queue.len(), queue.enqueued())
        };
        if prompt_nudge_due(pending, epoch, last_prompt_epoch, prompt_due) {
            if let Ok(frame) = encode_message(&Event::prompt_available()) {
                prompt_due = send_to_all(&mut subscribers, &frame);
            }
        } else {
            prompt_due = false;
        }
        last_prompt_epoch = epoch;
    }
}

/// Whether this sample owes the queue's subscribers a nudge.
///
/// `announced` is the enqueue count the last nudge carried, not the queue length: a pop and an
/// add between two samples leave the length unchanged, and the new handoff must still be
/// announced (P-23). `retry` is a nudge that could not be queued for at least one subscriber.
fn prompt_nudge_due(pending: usize, epoch: u64, announced: u64, retry: bool) -> bool {
    pending > 0 && (retry || epoch != announced)
}

/// Writes one frame to every subscriber. A full queue means that connection is behind: the frame
/// is dropped there — safe, because every frame is a whole-list snapshot — and `true` says a
/// catch-up frame is owed. A closed queue is a connection that is gone.
fn send_to_all(subscribers: &mut HashMap<u64, mpsc::Sender<String>>, frame: &str) -> bool {
    let mut catch_up = false;
    subscribers.retain(|_, tx| match tx.try_send(frame.to_string()) {
        Ok(()) => true,
        Err(mpsc::error::TrySendError::Full(_)) => {
            catch_up = true;
            true
        }
        Err(mpsc::error::TrySendError::Closed(_)) => false,
    });
    catch_up
}

#[cfg(test)]
mod tests {
    use super::{prompt_nudge_due, within_gap};
    use std::time::Duration;

    /// The ceiling itself, on an explicit clock reading: a sample inside the window waits, and the
    /// first instant after it does not. The integration test observes frames after transport,
    /// where scheduler jitter can only move arrivals closer together, so the rule is pinned here.
    #[test]
    fn the_100ms_window_closes_exactly_at_the_ceiling() {
        let sent_at = tokio::time::Instant::now();
        let at = |ms: u64| sent_at + Duration::from_millis(ms);
        assert!(
            within_gap(Some(sent_at), at(0)),
            "the window is open right after a frame"
        );
        assert!(
            within_gap(Some(sent_at), at(99)),
            "one millisecond before the ceiling"
        );
        assert!(
            !within_gap(Some(sent_at), at(100)),
            "the ceiling has passed"
        );
        assert!(
            !within_gap(Some(sent_at), at(5_000)),
            "a much later sample is not held back"
        );
        assert!(
            !within_gap(None, at(0)),
            "with no previous frame nothing waits"
        );
    }

    /// P-23: one prompt popped and another added between two samples leaves the queue the same
    /// length, which the old length comparison read as "nothing happened" — the second handoff
    /// then waited until some unrelated change. The queue's enqueue count is what makes it new.
    #[test]
    fn a_prompt_added_after_a_pop_is_announced() {
        assert!(prompt_nudge_due(1, 2, 1, false));
    }

    #[test]
    fn an_unchanged_queue_is_not_announced_again() {
        assert!(!prompt_nudge_due(1, 1, 1, false));
        assert!(!prompt_nudge_due(0, 2, 1, false), "nothing is waiting");
    }

    #[test]
    fn an_undelivered_nudge_is_retried() {
        assert!(prompt_nudge_due(1, 1, 1, true));
        assert!(
            !prompt_nudge_due(0, 1, 1, true),
            "nothing is waiting any more"
        );
    }
}
