#pragma once

#include "JobSummary.h"

/// Transfer-rate display rules for the download dialog and main table.
///
/// The host reports the engine's own figure (ADR-0039, ADR-0117), averaged over a 2.5-5 s window
/// and deliberately not capped to the speed limit (ADR-0118). Once a job has received a
/// nonzero figure,
/// that figure is the answer: a later `0` is the host saying the transfer has decayed to zero, not
/// an invitation to derive a second opinion. Deriving one from a single frame is what turned one
/// 256 KiB write into 2.6 MB/s.
///
/// The downloaded-delta derivation stays for a host that has never sent a rate. That is the only
/// case it serves now; its stall hold freezes the figure across a brief gap and zeroes it once the
/// silence is real. The per-figure `lastProgressMs` stamps in `JobSummary` / `SegmentSummary` are
/// that fallback's memory: carried across samples by `applySample` and never read off the wire.
namespace RateTracker {

/// Applies the sample to `job` in place, using `previous`'s `speed`, `downloaded`, progress
/// stamps and segment figures. `elapsedMs` is the time since the previous sample for this job;
/// pass 0 when there is none. `nowMs` is the caller's clock - the same one the progress stamps
/// are written with. Returns true when this call refreshed the sample, so the caller should reset
/// its timestamp for the next one (false means the figures were carried over unchanged).
bool applySample(JobSummary *job, const JobSummary *previous, qint64 elapsedMs, qint64 nowMs);

/// A time-weighted mean for a value that changes at irregular times.
///
/// The speed graph samples once a second, while the rate text can change several times inside
/// that second. Feeding every displayed value in and taking the mean at the tick makes the plotted
/// point describe the whole interval rather than whichever value happened to be on screen at the
/// tick. Twelve updates and one update produce the same answer for the same durations.
class IntervalAverage {
public:
    /// Starts a fresh interval at `value`.
    void reset(qint64 value, qint64 nowMs);

    /// Records `value` from `nowMs` onward, closing the previous value's span.
    void observe(qint64 value, qint64 nowMs);

    /// Closes the interval at `nowMs`, returns its mean, and starts a fresh one at the same
    /// value. A caller that has never observed a value gets that value (or zero) back.
    qint64 take(qint64 nowMs);

private:
    qint64 m_lastValue = 0;
    qint64 m_lastAtMs = 0;
    qint64 m_integral = 0;
    qint64 m_elapsedMs = 0;
    bool m_hasLast = false;
};

} // namespace RateTracker
