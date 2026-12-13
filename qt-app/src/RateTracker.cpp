#include "RateTracker.h"

#include <cmath>

namespace {

constexpr double kAlpha = 0.25;
/// Samples closer together than this keep the previous figure so the number and the ETA do not
/// jitter. It smooths the *figure*, not the feed: at high throughput progress frames arrive far
/// faster than this and the downloaded bytes still move on every one (ADR-0032). This is the
/// legacy fallback's floor; the host's own figure is already a multi-second average.
constexpr qint64 kMinSampleMs = 100;

/// How long a figure may hold after the bytes stop before it reads zero. The host's own window
/// already decays and zeroes (ADR-0117); this hold serves a host that has never sent a rate:
/// freeze briefly, then decay to zero.
constexpr qint64 kStallHoldMs = 2000;

qint64 smoothed(qint64 raw, qint64 previous)
{
    if (previous == 0) {
        return raw;
    }
    const double value =
        kAlpha * static_cast<double>(raw) + (1.0 - kAlpha) * static_cast<double>(previous);
    return static_cast<qint64>(std::llround(value));
}

/// Time since this figure last moved. A stamp of 0 means "never seen moving": fall back to the
/// sample gap, which keeps a figure that has never moved at rest.
qint64 sinceProgress(qint64 nowMs, qint64 lastProgressMs, qint64 elapsedMs)
{
    return lastProgressMs > 0 ? nowMs - lastProgressMs : elapsedMs;
}

/// The rate a figure reads when nothing has landed for this sample: hold across a brief gap,
/// zero once the silence is long enough to be a stall.
qint64 stalledOrHeld(qint64 nowMs, qint64 lastProgressMs, qint64 elapsedMs, qint64 held)
{
    return sinceProgress(nowMs, lastProgressMs, elapsedMs) < kStallHoldMs ? held : 0;
}

} // namespace

namespace RateTracker {

bool applySample(JobSummary *job, const JobSummary *previous, qint64 elapsedMs, qint64 nowMs)
{
    if (!job) {
        return false;
    }

    if (!job->isRunning()) {
        job->speed = 0;
        if (previous) {
            job->lastProgressMs = previous->lastProgressMs;
            job->hostSpeedSeen = previous->hostSpeedSeen;
        }
        return true;
    }

    const bool hostSeen = job->speed > 0 || job->hostSpeedSeen
        || (previous && previous->hostSpeedSeen);
    job->hostSpeedSeen = hostSeen;

    if (hostSeen) {
        // The host measured this figure itself (ADR-0039, ADR-0118). Keep it, including a zero:
        // the engine's window has already decayed the rate to the truth. Deriving a second figure
        // from this frame is what divided one 256 KiB write by a few milliseconds. The figure is
        // not capped; the limit is a target, and the meter is a measurement.
        const bool grew = previous == nullptr || job->downloaded > previous->downloaded;
        job->lastProgressMs = grew ? nowMs : (previous ? previous->lastProgressMs : 0);
        return true;
    }

    // No host rate has ever arrived: keep the legacy derivation for an older host.
    if (!previous) {
        job->speed = 0;
        return true;
    }

    if (elapsedMs < kMinSampleMs) {
        job->speed = previous->speed;
        job->lastProgressMs = previous->lastProgressMs;
        return false;
    }

    const qint64 delta = job->downloaded - previous->downloaded;
    if (delta > 0) {
        const double seconds = static_cast<double>(elapsedMs) / 1000.0;
        const qint64 raw =
            static_cast<qint64>(std::llround(static_cast<double>(delta) / seconds));
        job->speed = smoothed(raw, previous->speed);
        job->lastProgressMs = nowMs;
    } else {
        job->lastProgressMs = previous->lastProgressMs;
        job->speed =
            stalledOrHeld(nowMs, job->lastProgressMs, elapsedMs, previous->speed);
    }

    // Per-range speeds are measured here, from `done` deltas between samples (ADR-0017
    // decision 5). A range with a worker on it holds its last figure across a brief gap; once
    // the silence is a stall it reads zero like everything else, and a stopped range is zero
    // immediately.
    const bool sample = elapsedMs >= kMinSampleMs;
    const double seconds = static_cast<double>(elapsedMs) / 1000.0;
    for (SegmentSummary &segment : job->segments) {
        const SegmentSummary *prior = nullptr;
        for (const SegmentSummary &candidate : previous->segments) {
            if (candidate.start == segment.start) {
                prior = &candidate;
                break;
            }
        }
        if (!prior) {
            continue;
        }
        if (!sample) {
            segment.speed = prior->speed;
            segment.lastProgressMs = prior->lastProgressMs;
            continue;
        }
        if (!segment.isActive()) {
            segment.speed = 0;
            segment.lastProgressMs = prior->lastProgressMs;
            continue;
        }
        const qint64 delta = segment.done - prior->done;
        if (delta > 0) {
            const qint64 raw =
                seconds > 0.0
                    ? static_cast<qint64>(std::llround(static_cast<double>(delta) / seconds))
                    : 0;
            segment.speed = smoothed(raw, prior->speed);
            segment.lastProgressMs = nowMs;
        } else {
            segment.lastProgressMs = prior->lastProgressMs;
            segment.speed =
                stalledOrHeld(nowMs, segment.lastProgressMs, elapsedMs, prior->speed);
        }
    }

    return true;
}

void IntervalAverage::reset(qint64 value, qint64 nowMs)
{
    m_lastValue = value;
    m_lastAtMs = nowMs;
    m_integral = 0;
    m_elapsedMs = 0;
    m_hasLast = true;
}

void IntervalAverage::observe(qint64 value, qint64 nowMs)
{
    if (m_hasLast && nowMs > m_lastAtMs) {
        m_integral += m_lastValue * (nowMs - m_lastAtMs);
        m_elapsedMs += nowMs - m_lastAtMs;
    }
    m_lastValue = value;
    m_lastAtMs = nowMs;
    m_hasLast = true;
}

qint64 IntervalAverage::take(qint64 nowMs)
{
    if (!m_hasLast) {
        m_lastAtMs = nowMs;
        m_hasLast = true;
        return 0;
    }
    if (nowMs > m_lastAtMs) {
        m_integral += m_lastValue * (nowMs - m_lastAtMs);
        m_elapsedMs += nowMs - m_lastAtMs;
    }
    const qint64 average =
        m_elapsedMs > 0
            ? static_cast<qint64>(
                  std::llround(static_cast<double>(m_integral) / static_cast<double>(m_elapsedMs)))
            : m_lastValue;
    m_integral = 0;
    m_elapsedMs = 0;
    m_lastAtMs = nowMs;
    return average;
}

} // namespace RateTracker
