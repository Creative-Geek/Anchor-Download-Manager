#include "Format.h"

#include <QLocale>

#include <cmath>

namespace {

const char *const kSizeUnits[] = {"KB", "MB", "GB", "TB", "PB"};
const char *const kRateUnits[] = {"KB/sec", "MB/sec", "GB/sec", "TB/sec"};

double scaled(qint64 bytes, const char *const units[], int unitCount, int *unitOut)
{
    double value = static_cast<double>(bytes) / 1024.0;
    int unit = 0;
    while (value >= 1024.0 && unit < unitCount - 1) {
        value /= 1024.0;
        ++unit;
    }
    *unitOut = unit;
    return value;
}

} // namespace

namespace Format {

QString size(qint64 bytes)
{
    if (bytes < 0) {
        return {};
    }
    if (bytes < 1024) {
        return QStringLiteral("%1 Bytes").arg(bytes);
    }
    int unit = 0;
    const double value = scaled(bytes, kSizeUnits, 5, &unit);
    return QString::number(value, 'f', 2) + QLatin1Char(' ')
        + QString::fromLatin1(kSizeUnits[unit]);
}

QString sizeWithBytes(qint64 bytes)
{
    if (bytes < 0) {
        return {};
    }
    const QString exact = QLocale(QLocale::English).toString(bytes);
    return QStringLiteral("%1 (%2 bytes)").arg(size(bytes), exact);
}

QString sizeOrUnknown(const std::optional<qint64> &bytes)
{
    return bytes ? size(*bytes) : QStringLiteral("(unknown)");
}

QString sizeWithBytesOrUnknown(const std::optional<qint64> &bytes)
{
    return bytes ? sizeWithBytes(*bytes) : QStringLiteral("(unknown)");
}

QString durationVerbose(double seconds)
{
    if (!std::isfinite(seconds) || seconds < 0.0) {
        return {};
    }
    const qint64 totalSeconds = static_cast<qint64>(std::llround(seconds));
    if (totalSeconds < 60) {
        return QStringLiteral("%1 sec").arg(totalSeconds);
    }
    if (totalSeconds < 3600) {
        const qint64 minutes = totalSeconds / 60;
        const qint64 rest = totalSeconds % 60;
        return rest == 0 ? QStringLiteral("%1 min").arg(minutes)
                         : QStringLiteral("%1 min %2 sec").arg(minutes).arg(rest);
    }
    const qint64 hours = totalSeconds / 3600;
    const qint64 minutes = (totalSeconds % 3600) / 60;
    const qint64 rest = totalSeconds % 60;
    if (rest == 0) {
        return minutes == 0 ? QStringLiteral("%1 hr").arg(hours)
                            : QStringLiteral("%1 hr %2 min").arg(hours).arg(minutes);
    }
    return QStringLiteral("%1 hr %2 min %3 sec").arg(hours).arg(minutes).arg(rest);
}

QString durationWithEstimatedSize(double durationSecs, const std::optional<qint64> &estimatedBytes)
{
    const QString dur = durationVerbose(durationSecs);
    if (dur.isEmpty()) {
        return {};
    }
    if (estimatedBytes && *estimatedBytes > 0) {
        return QStringLiteral("%1 (~%2)").arg(dur, size(*estimatedBytes));
    }
    return dur;
}

QString speed(qint64 bytesPerSecond)
{
    if (bytesPerSecond <= 0) {
        return {};
    }
    if (bytesPerSecond < 1024) {
        return QStringLiteral("%1 B/sec").arg(bytesPerSecond);
    }
    int unit = 0;
    const double value = scaled(bytesPerSecond, kRateUnits, 4, &unit);
    return QString::number(value, 'f', 2) + QLatin1Char(' ')
        + QString::fromLatin1(kRateUnits[unit]);
}

QString eta(qint64 seconds)
{
    if (seconds < 0) {
        return QStringLiteral("(unknown)");
    }
    if (seconds < 60) {
        return QStringLiteral("%1 sec").arg(seconds);
    }
    if (seconds < 3600) {
        const qint64 minutes = seconds / 60;
        const qint64 rest = seconds % 60;
        return rest == 0 ? QStringLiteral("%1 min").arg(minutes)
                         : QStringLiteral("%1 min %2 sec").arg(minutes).arg(rest);
    }
    const qint64 hours = seconds / 3600;
    const qint64 minutes = (seconds % 3600) / 60;
    return QStringLiteral("%1 hr %2 min").arg(hours).arg(minutes);
}

QString etaFor(qint64 downloaded, const std::optional<qint64> &total, qint64 bytesPerSecond)
{
    if (!total || bytesPerSecond <= 0) {
        return QStringLiteral("(unknown)");
    }
    const qint64 remaining = *total - downloaded;
    if (remaining <= 0) {
        return QStringLiteral("0 sec");
    }
    return eta(remaining / bytesPerSecond);
}

QString completionSummary(qint64 bytes)
{
    const qint64 clamped = bytes > 0 ? bytes : 0;
    // The live control reads `Downloaded 200.00  MB (209715200 Bytes)`: two spaces between the
    // amount and unit, and byte count printed without thousands separators.
    QString human = size(clamped);
    const qsizetype space = human.indexOf(QLatin1Char(' '));
    if (space >= 0) {
        human.insert(space, QLatin1Char(' '));
    }
    return QStringLiteral("Downloaded %1 (%2 Bytes)")
        .arg(human, QString::number(clamped));
}

} // namespace Format
