#pragma once

#include <QString>

#include <optional>

/// Shared number formatting for the download dialog and main table.
///
/// Divides by 1024 and labels units KB/MB/GB (`100.00 MB (104,857,600 bytes)`), two decimals
/// throughout.
namespace Format {

/// `100.00 MB`, or `512 Bytes` below 1 KB. Empty for a negative count.
QString size(qint64 bytes);

/// `100.00 MB (104,857,600 bytes)`.
QString sizeWithBytes(qint64 bytes);

/// `100.00 MB`, or `(unknown)`.
QString sizeOrUnknown(const std::optional<qint64> &bytes);

/// `100.00 MB (104,857,600 bytes)`, or `(unknown)`.
QString sizeWithBytesOrUnknown(const std::optional<qint64> &bytes);

/// `8 sec` / `4 min 33 sec` / `1 hr 2 min 5 sec`. Empty when negative.
QString durationVerbose(double seconds);

/// `4 min 33 sec (~34.27 MB)`, or `4 min 33 sec` when `estimatedBytes` is missing/non-positive.
QString durationWithEstimatedSize(double durationSecs,
                                    const std::optional<qint64> &estimatedBytes);

/// `6.84 MB/sec`, or empty when the rate is not positive (blanked while paused).
QString speed(qint64 bytesPerSecond);

/// `8 sec` / `2 min 10 sec` / `1 hr 2 min`.
QString eta(qint64 seconds);

/// The `Time left:` value: `(unknown)` without a total or a rate.
QString etaFor(qint64 downloaded, const std::optional<qint64> &total, qint64 bytesPerSecond);

/// The completion summary's second line: `Downloaded 150.00  MB (157286400 Bytes)`, with two
/// spaces before the unit and no grouping on the byte count, duration, or trailing period.
QString completionSummary(qint64 bytes);

} // namespace Format
