//! The transfer-rate figure the engine reports (ADR-0039, ADR-0117).
//!
//! Bytes confirmed by file writes drive the reported transfer rate across two sliding windows:
//! the previous full 2500 ms window plus the current one, yielding a 2.5–5 s average.
//! The UI reporter is gated to one update per 100 ms in the host feed, while every write pass still
//! adds its bytes to the counters; the gate belongs to the report, not the accounting. The figure
//! decays as windows slide and reaches zero only after a full empty window (>=5 s after the last
//! byte). The meter samples unthrottled speed rather than clamping to an active bandwidth limit
//! (ADR-0118).

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Bookkeeping window: each 2500 ms flush folds the current window into the previous one so
/// previous + current yields a 2.5–5 s average.
const FLUSH: Duration = Duration::from_millis(2500);

/// Minimum elapsed time in the first window before computing a speed figure, preventing sub-100 ms
/// initial socket bursts from producing multi-megabyte spikes in rate estimates.
const MIN_FIRST_WINDOW: Duration = Duration::from_millis(100);

/// Minimum pass observation window before `floor_rate` can promote the split floor from the slow
/// threshold to broadband (ADR-0079), matching a 1 s estimator warmup on fresh or resumed passes.
const FLOOR_WARMUP: Duration = Duration::from_secs(1);

#[derive(Debug)]
struct Inner {
    /// Bytes the previous full window confirmed.
    prev_bytes: u64,
    /// How long that window actually spanned; 2500 ms on a regular flush.
    prev_ms: u64,
    /// Bytes the current window has confirmed so far.
    cur_bytes: u64,
    /// When the current window started.
    cur_start: Instant,
    /// The last written-byte total seen, so each sample adds only what is new.
    last_total: u64,
    /// The last figure computed, for readers that do not have the total (the split floor).
    rate: u64,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            prev_bytes: 0,
            prev_ms: 0,
            cur_bytes: 0,
            cur_start: Instant::now(),
            last_total: 0,
            rate: 0,
        }
    }
}

impl Inner {
    fn reset(&mut self, now: Instant, downloaded: u64) {
        self.prev_bytes = 0;
        self.prev_ms = 0;
        self.cur_bytes = 0;
        self.cur_start = now;
        self.last_total = downloaded;
        self.rate = 0;
    }

    /// The figure over the previous window plus the current one. The denominator is never just
    /// the few milliseconds since the newest write: a burst is always spread over the window that
    /// was already on file, which is what keeps one 256 KiB chunk from reading as megabytes per
    /// second, and before `prev_ms` exists the first 100 ms accumulates bytes without dividing by
    /// a sub-100 ms span.
    fn figure(&self, now: Instant) -> u64 {
        let elapsed = now.saturating_duration_since(self.cur_start);
        if self.prev_ms == 0 && elapsed < MIN_FIRST_WINDOW {
            return 0;
        }
        let denom = self
            .prev_ms
            .saturating_add(u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX));
        if denom == 0 {
            return 0;
        }
        let numer = self.prev_bytes.saturating_add(self.cur_bytes);
        ((u128::from(numer) * 1000 + u128::from(denom) / 2) / u128::from(denom)) as u64
    }

    fn flush_if_due(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.cur_start);
        if elapsed < FLUSH {
            return;
        }
        self.prev_bytes = self.cur_bytes;
        self.prev_ms = u64::try_from(elapsed.as_millis())
            .unwrap_or(u64::MAX)
            .max(1);
        self.cur_bytes = 0;
        self.cur_start = now;
    }
}

/// One job's transfer-rate figure. Cheap to read (a lock and a subtraction) and safe to share
/// between the actor that owns the job and the connection policy that uses the split floor.
#[derive(Debug, Default)]
pub struct RateMeter {
    inner: Mutex<Inner>,
}

impl RateMeter {
    pub fn new() -> Self {
        Self::default()
    }

    /// A meter for a job that already has `downloaded` bytes. The resumed bytes are the starting
    /// point, not a burst: the first sample must not count them as if they had just arrived.
    pub fn with_total(downloaded: u64) -> Self {
        let meter = Self::new();
        meter.lock().last_total = downloaded;
        meter
    }

    /// Samples the written-byte total and returns the figure. Every call accounts for the bytes
    /// since the last sample; the 100 ms refresh ceiling belongs to the feed that publishes the
    /// result, not to the accounting. A chunk that arrives inside that window is still counted,
    /// and the next frame carries it.
    pub fn read(&self, downloaded: u64) -> u64 {
        self.read_at(Instant::now(), downloaded)
    }

    fn read_at(&self, now: Instant, downloaded: u64) -> u64 {
        let mut inner = self.lock();

        if downloaded < inner.last_total {
            // A restart from zero or a restored plan: the old total is no longer comparable.
            inner.reset(now, downloaded);
        } else {
            let delta = downloaded - inner.last_total;
            inner.cur_bytes = inner.cur_bytes.saturating_add(delta);
            inner.last_total = downloaded;
        }

        inner.rate = inner.figure(now);
        inner.flush_if_due(now);
        inner.rate
    }

    /// Measured rate gated for adaptive split-floor selection (ADR-0079): returns zero during the
    /// initial 1 s warmup so early chunk bursts do not raise the split floor before connections
    /// finish ramping up.
    pub(crate) fn floor_rate(&self) -> u64 {
        self.floor_rate_at(Instant::now())
    }

    fn floor_rate_at(&self, now: Instant) -> u64 {
        let inner = self.lock();
        if inner.prev_ms == 0 && now.saturating_duration_since(inner.cur_start) < FLOOR_WARMUP {
            return 0;
        }
        inner.rate
    }

    /// Starts a fresh window when a transfer pass enters its active loop so prior connect/prompt
    /// delays or pre-pause speeds do not skew the new pass's startup rate or split floor.
    pub(crate) fn reset_for_pass(&self, downloaded: u64) {
        self.lock().reset(Instant::now(), downloaded);
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Test-only: last computed rate without taking a sample.
    #[cfg(test)]
    pub(crate) fn last_rate(&self) -> u64 {
        self.lock().rate
    }

    /// Test-only: pins the figure as if a full flush window had produced it. The connection
    /// policy's unit tests need a mature rate without waiting for real bytes to move.
    #[cfg(test)]
    pub(crate) fn seed_for_test(&self, rate: u64) {
        let mut inner = self.lock();
        inner.prev_ms = u64::try_from(FLUSH.as_millis()).unwrap_or(2500);
        inner.rate = rate;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meter_at(t0: Instant) -> RateMeter {
        RateMeter {
            inner: Mutex::new(Inner {
                cur_start: t0,
                ..Inner::default()
            }),
        }
    }

    /// The previous window plus the current one: the figure halves as the first empty window
    /// rolls in, reads zero after the second, and never uses a tiny denominator.
    #[test]
    fn the_flush_window_decays_then_zeroes() {
        let t0 = Instant::now();
        let meter = meter_at(t0);

        assert_eq!(meter.read_at(t0, 0), 0);
        assert_eq!(
            meter.read_at(t0 + Duration::from_millis(2500), 256_000),
            102_400,
            "256 KB over the first 2.5 s window"
        );
        assert_eq!(
            meter.read_at(t0 + Duration::from_millis(5000), 256_000),
            51_200,
            "the same bytes over the previous window plus an empty current one"
        );
        assert_eq!(
            meter.read_at(t0 + Duration::from_millis(7500), 256_000),
            0,
            "both windows empty: the figure is zero"
        );
    }

    /// The bug this replaces: a chunk arriving just after a sample was divided by the tiny gap
    /// since that sample. The previous window always stays in the denominator, so the burst is
    /// spread over 2.5 s instead of reported as megabytes per second.
    #[test]
    fn a_burst_is_spread_over_the_previous_window() {
        let t0 = Instant::now();
        let meter = meter_at(t0);

        assert_eq!(meter.read_at(t0, 0), 0);
        assert_eq!(
            meter.read_at(t0 + Duration::from_millis(2500), 256_000),
            102_400
        );
        assert_eq!(
            meter.read_at(t0 + Duration::from_millis(2600), 512_000),
            196_923,
            "512 KB over 2.6 s, not 256 KB over 0.1 s"
        );
    }

    /// A resumed plan starts from its bytes, not from zero: the first sample must not credit the
    /// whole part file as a burst.
    #[test]
    fn a_resumed_total_is_not_a_burst() {
        let t0 = Instant::now();
        let meter = RateMeter {
            inner: Mutex::new(Inner {
                cur_start: t0,
                last_total: 1_000_000,
                ..Inner::default()
            }),
        };

        assert_eq!(meter.read_at(t0, 1_000_000), 0);
        assert_eq!(
            meter.read_at(t0 + Duration::from_millis(100), 1_001_000),
            10_000,
            "1 KB over 100 ms"
        );
    }

    /// Every publish is accounted for. The 100 ms ceiling belongs to the feed that sends frames,
    /// not to the meter: a chunk inside that window is not skipped.
    #[test]
    fn every_publish_updates_the_figure() {
        let t0 = Instant::now();
        let meter = meter_at(t0);

        assert_eq!(meter.read_at(t0, 0), 0);
        assert_eq!(
            meter.read_at(t0 + Duration::from_millis(100), 1_000),
            10_000
        );
        assert_eq!(
            meter.read_at(t0 + Duration::from_millis(150), 2_000),
            13_333,
            "the bytes from the second chunk are in the figure, not deferred"
        );
        assert_eq!(meter.last_rate(), 13_333);
        assert_eq!(meter.last_rate(), 13_333, "reading changes nothing");
    }

    /// A restarted job's total goes backwards; the old windows must not be paid for by the new
    /// run.
    #[test]
    fn a_total_that_goes_back_resets_the_windows() {
        let t0 = Instant::now();
        let meter = meter_at(t0);

        assert_eq!(meter.read_at(t0, 0), 0);
        assert_eq!(
            meter.read_at(t0 + Duration::from_millis(1000), 1_000),
            1_000
        );
        assert_eq!(
            meter.read_at(t0 + Duration::from_millis(1100), 500),
            0,
            "a restart starts a fresh window"
        );
        assert_eq!(
            meter.read_at(t0 + Duration::from_millis(1200), 600),
            1_000,
            "100 bytes over the new 100 ms window"
        );
    }

    /// Sub-100 ms initial writes still credit `cur_bytes` without producing a divide-by-few-ms
    /// burst, and `floor_rate` waits until the 1 s warmup elapses (or a full flush exists).
    #[test]
    fn initial_burst_respects_startup_and_floor_warmup() {
        let t0 = Instant::now();
        let meter = meter_at(t0);

        assert_eq!(meter.read_at(t0 + Duration::from_millis(5), 65_536), 0);
        assert_eq!(
            meter.floor_rate_at(t0 + Duration::from_millis(5)),
            0,
            "floor stays zero inside 100 ms"
        );

        assert_eq!(
            meter.read_at(t0 + Duration::from_millis(100), 65_536),
            655_360,
            "bytes written before 100 ms are still in the numerator once the 100 ms window opens"
        );
        assert_eq!(
            meter.floor_rate_at(t0 + Duration::from_millis(100)),
            0,
            "split floor still stays zero before the 1 s warmup elapses"
        );

        assert_eq!(
            meter.read_at(t0 + Duration::from_millis(1000), 131_072),
            131_072
        );
        assert_eq!(
            meter.floor_rate_at(t0 + Duration::from_millis(1000)),
            131_072,
            "split floor promotes once 1 s has elapsed"
        );
    }
}
