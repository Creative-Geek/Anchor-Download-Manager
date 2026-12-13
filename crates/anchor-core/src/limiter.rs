//! Token-bucket rate limiting for per-job and global speed caps (plan 4.9).
//!
//! Uses `tokio::time::Instant` so tests can run deterministically under
//! `tokio::time::pause()` without wall-clock jitter (Q3, Q4).
//!
//! ADR-0015: the rate is changeable at runtime. Two rules make that work:
//!
//! 1. **No lock is held across a sleep.** Waiting is done outside the bucket's lock, so
//!    `set_rate` never blocks behind a sleeper.
//! 2. **Sleepers re-evaluate.** `SharedLimiter` wakes its waiters on a rate change (a `watch`
//!    generation) instead of letting them sleep out a wait computed from the old rate.
//!
//! A rate of 0 means unlimited, which is the "limiter off" state for both the global limiter
//! and a per-download one.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::Instant;

/// A token bucket rate limiter with configurable rate and burst capacity.
#[derive(Debug, Clone)]
pub struct TokenBucket {
    rate: u64, // bytes per second; 0 = unlimited
    capacity: u64,
    tokens: f64,
    last: Instant,
}

impl TokenBucket {
    /// Creates a new token bucket with the given bytes-per-second rate and maximum burst capacity.
    pub fn new(rate: u64, capacity: u64) -> Self {
        Self {
            rate,
            capacity,
            tokens: capacity as f64,
            last: Instant::now(),
        }
    }

    pub fn rate(&self) -> u64 {
        self.rate
    }

    pub fn capacity(&self) -> u64 {
        self.capacity
    }

    /// Changes the rate and the burst the bucket can hold. A change starts a **fresh credit** at
    /// the new rate and drops any debt the old rate left behind: changing a limit must never be
    /// paid for at the new rate (ADR-0051). Rate 0 is unlimited and holds no credit.
    pub fn set_rate(&mut self, rate: u64) {
        self.rate = rate;
        self.capacity = burst_for(rate);
        self.tokens = self.capacity as f64;
        self.last = Instant::now();
    }

    /// Available token count right now (clamped between 0 and capacity).
    pub fn available(&mut self) -> u64 {
        self.replenish(Instant::now());
        self.tokens.max(0.0) as u64
    }

    /// Replenishes tokens based on elapsed virtual/wall time.
    pub fn replenish(&mut self, now: Instant) {
        if now > self.last {
            let elapsed = (now - self.last).as_secs_f64();
            self.tokens = (self.tokens + elapsed * (self.rate as f64)).min(self.capacity as f64);
            self.last = now;
        }
    }

    /// Attempts to acquire `bytes` tokens without blocking. Returns true if acquired.
    pub fn try_acquire(&mut self, bytes: u64) -> bool {
        if self.rate == 0 {
            return true;
        }
        let now = Instant::now();
        self.replenish(now);
        if self.tokens >= bytes as f64 {
            self.tokens -= bytes as f64;
            true
        } else {
            false
        }
    }

    /// One non-blocking attempt at `bytes`: `None` when the tokens were taken (or the bucket is
    /// unlimited), `Some(wait)` with the time to wait before trying again otherwise.
    ///
    /// `bytes` is never larger than the bucket: [`Self::acquire`] and [`SharedLimiter::acquire`]
    /// slice a request into pieces of about 100 ms, so nothing is ever let through on credit
    /// (ADR-0051).
    fn poll_acquire(&mut self, bytes: u64) -> Option<Duration> {
        if self.rate == 0 {
            return None;
        }
        self.replenish(Instant::now());
        if self.tokens >= bytes as f64 {
            self.tokens -= bytes as f64;
            return None;
        }
        let needed = bytes as f64 - self.tokens;
        Some(Duration::from_secs_f64(
            (needed / self.rate as f64).max(0.001),
        ))
    }

    /// Acquires `bytes`, paced in slices of about 100 ms of the configured rate, so a request
    /// bigger than the bucket waits for its credit instead of borrowing it.
    pub async fn acquire(&mut self, bytes: u64) {
        if self.rate == 0 {
            return; // unlimited: nothing is charged and nothing waits
        }
        let mut left = bytes;
        while left > 0 {
            let slice = left.min(slice_for(self.rate));
            match self.poll_acquire(slice) {
                None => left -= slice,
                Some(wait) => tokio::time::sleep(wait).await,
            }
        }
    }
}

/// The largest single grant: about 100 ms of the configured rate. It keeps every wait short and
/// makes it impossible for a request to outgrow the bucket (ADR-0051).
fn slice_for(rate: u64) -> u64 {
    (rate / 10).max(1)
}

/// Burst a limiter allows: two seconds of traffic, which keeps a bursty request stream honest
/// while still letting a single read through.
fn burst_for(rate: u64) -> u64 {
    rate.saturating_mul(2)
}

/// A thread-safe shared token bucket for global and per-job rate limits.
///
/// The inner lock is a `std::sync::Mutex` on purpose: every critical section is a handful of
/// arithmetic operations, and no guard is ever held across an `await` (ADR-0015).
#[derive(Debug, Clone)]
pub struct SharedLimiter {
    inner: Arc<Mutex<TokenBucket>>,
    /// Bumped on every rate change; waiters select on it so a change releases them promptly.
    change: Arc<watch::Sender<u64>>,
}

impl SharedLimiter {
    pub fn new(rate: u64, capacity: u64) -> Self {
        let (change, _) = watch::channel(0u64);
        Self {
            inner: Arc::new(Mutex::new(TokenBucket::new(rate, capacity))),
            change: Arc::new(change),
        }
    }

    fn lock(&self) -> MutexGuard<'_, TokenBucket> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The rate in bytes per second (0 = unlimited).
    pub fn rate(&self) -> u64 {
        self.lock().rate()
    }

    /// Changes the rate and burst at runtime (0 = unlimited) and wakes every waiter, so each
    /// one re-evaluates against the new rate instead of sleeping out an old wait (ADR-0015).
    pub fn set_rate(&self, rate: u64) {
        self.lock().set_rate(rate);
        self.change
            .send_modify(|generation| *generation = generation.wrapping_add(1));
    }

    /// Acquires `bytes` at the current rate, paced in slices of about 100 ms each. A rate change
    /// while this request waits lets the rest through: bytes already in hand are in flight, and a
    /// change must not stall them — the new rate shapes the next read (ADR-0051).
    pub async fn acquire(&self, bytes: u64) {
        if self.rate() == 0 {
            return; // unlimited: nothing is charged and nothing waits
        }
        // Subscribe before the first attempt: a change between the attempt and the wait is
        // then still observed, so the wait is never stale.
        let mut changes = self.change.subscribe();
        let mut left = bytes;
        while left > 0 {
            // Slice and poll under one lock, so a concurrent rate change cannot leave `slice`
            // larger than the new bucket can ever hold.
            let (slice, wait) = {
                let mut bucket = self.lock();
                let slice = left.min(slice_for(bucket.rate()));
                (slice, bucket.poll_acquire(slice))
            };
            match wait {
                None => left -= slice,
                Some(wait) => {
                    tokio::select! {
                        _ = tokio::time::sleep(wait) => {}
                        _ = changes.changed() => return,
                    }
                }
            }
        }
    }

    pub async fn try_acquire(&self, bytes: u64) -> bool {
        self.lock().try_acquire(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A request bigger than the bucket is paced in slices; credit is never borrowed, so nothing
    /// has to be "repaid" by a later request.
    #[tokio::test(start_paused = true)]
    async fn a_large_request_is_paced_in_slices_instead_of_borrowed() {
        let mut bucket = TokenBucket::new(1024, 2048);
        assert!(bucket.try_acquire(2048), "drain the bucket");

        bucket.acquire(4096).await;

        assert!(
            bucket.tokens >= 0.0,
            "credit must never go negative, saw {}",
            bucket.tokens
        );
    }

    /// Enabling a limit on a previously unlimited job starts with a full window of credit rather
    /// than an empty bucket, and a change drops whatever the old rate left behind (ADR-0051).
    #[test]
    fn a_rate_change_starts_fresh_credit_and_drops_debt() {
        let mut bucket = TokenBucket::new(0, 0);
        assert_eq!(bucket.available(), 0, "an unlimited bucket holds no credit");

        bucket.set_rate(200 * 1024);
        assert_eq!(
            bucket.available(),
            400 * 1024,
            "enabling a limit must start with two seconds of credit, not wait for them"
        );

        assert!(bucket.try_acquire(400 * 1024), "spend the window");
        assert_eq!(bucket.available(), 0);

        bucket.set_rate(1024 * 1024);
        assert_eq!(
            bucket.available(),
            2 * 1024 * 1024,
            "a change starts a fresh window instead of carrying the old state"
        );
    }

    #[tokio::test]
    async fn rate_zero_is_unlimited() {
        let limiter = SharedLimiter::new(0, 0);
        assert_eq!(limiter.rate(), 0);
        limiter.acquire(1024 * 1024).await;
        assert!(limiter.try_acquire(1024 * 1024).await);
    }
}
