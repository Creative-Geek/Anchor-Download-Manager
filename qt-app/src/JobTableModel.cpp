#include "JobTableModel.h"

#include "FileTypes.h"
#include "Format.h"
#include "Icons.h"
#include "RateTracker.h"

#include <QBrush>
#include <QColor>
#include <QDateTime>
#include <QDir>
#include <QSet>
#include <QStringList>

#include <algorithm>
#include <utility>

namespace {

QString formatBytes(qint64 bytes)
{
    if (bytes < 0) {
        return {};
    }
    static const char *const units[] = {"B", "KB", "MB", "GB", "TB"};
    double value = static_cast<double>(bytes);
    int unit = 0;
    while (value >= 1024.0 && unit < 4) {
        value /= 1024.0;
        ++unit;
    }
    if (unit == 0) {
        return QString::number(bytes) + QStringLiteral(" B");
    }
    const int precision = value >= 100.0 ? 0 : 1;
    return QString::number(value, 'f', precision) + QLatin1Char(' ')
        + QString::fromLatin1(units[unit]);
}

QString formatLastTry(qint64 seconds)
{
    if (seconds <= 0) {
        return {};
    }
    return QDateTime::fromSecsSinceEpoch(seconds).toString(QStringLiteral("yyyy-MM-dd HH:mm"));
}

} // namespace

JobTableModel::JobTableModel(QObject *parent)
    : QAbstractTableModel(parent)
{
}

int JobTableModel::rowCount(const QModelIndex &parent) const
{
    return parent.isValid() ? 0 : m_visible.size();
}

int JobTableModel::columnCount(const QModelIndex &parent) const
{
    return parent.isValid() ? 0 : ColumnCount;
}

QVariant JobTableModel::data(const QModelIndex &index, int role) const
{
    if (!index.isValid() || index.row() < 0 || index.row() >= m_visible.size()) {
        return {};
    }

    const JobSummary &job = m_visible.at(index.row());
    if (role == Qt::UserRole) {
        return job.id;
    }
    if (role == Qt::ToolTipRole) {
        QStringList lines;
        if (!job.url.isEmpty()) {
            lines << job.url;
        }
        if (!job.fileName.isEmpty()) {
            lines << QDir(job.destDir).filePath(job.fileName);
        }
        if (!job.stateDetail.isEmpty()) {
            lines << job.stateDetail;
        }
        return lines.join(QLatin1Char('\n'));
    }
    if (role == Qt::DecorationRole && index.column() == FileName) {
        return Icons::fileType(job.fileName);
    }
    if (role == Qt::ForegroundRole) {
        if (job.state == QStringLiteral("Failed") || job.sourceResult()
            || job.state == QStringLiteral("NeedsRestart")) {
            return QBrush(QColor(QStringLiteral("#b00020")));
        }
        if (job.state == QStringLiteral("Cancelled")) {
            return QBrush(QColor(QStringLiteral("#777777")));
        }
        return {};
    }
    if (role == Qt::TextAlignmentRole) {
        return static_cast<int>(Qt::AlignLeft | Qt::AlignVCenter);
    }
    if (role != Qt::DisplayRole) {
        return {};
    }

    switch (index.column()) {
    case FileName:
        return job.fileName;
    case Size:
        if (job.total) {
            return formatBytes(*job.total);
        }
        if (job.durationSecs && *job.durationSecs > 0.0) {
            return Format::durationWithEstimatedSize(*job.durationSecs, job.estimatedTotal);
        }
        return QString();
    case Status:
        return job.statusLabel();
    case TimeLeft: {
        // Derived from poll deltas in the model; the host always reports speed 0.
        // Pausing/Paused keep the last live estimate rather than blanking the column.
        if (job.state == QStringLiteral("Pausing") || job.state == QStringLiteral("Paused")) {
            return m_lastTimeLeft.value(job.id);
        }
        const std::optional<qint64> etaTotal = job.etaTargetBytes();
        if (!etaTotal || job.speed <= 0) {
            return {};
        }
        return Format::etaFor(job.downloaded, etaTotal, job.speed);
    }
    case TransferRate:
        return job.speed > 0 ? formatBytes(job.speed) + QStringLiteral("/s") : QString();
    case LastTry:
        return formatLastTry(job.lastActivated);
    case Description:
        return {};
    default:
        return {};
    }
}

QVariant JobTableModel::headerData(int section, Qt::Orientation orientation, int role) const
{
    if (role != Qt::DisplayRole || orientation != Qt::Horizontal) {
        return {};
    }
    switch (section) {
    case FileName:
        return tr("File Name");
    case Size:
        return tr("Size");
    case Status:
        return tr("Status");
    case TimeLeft:
        return tr("Time left");
    case TransferRate:
        return tr("Transfer rate");
    case LastTry:
        return tr("Last Try");
    case Description:
        return tr("Description");
    default:
        return {};
    }
}

void JobTableModel::setJobs(const QVector<JobSummary> &jobs)
{
    if (!m_clock.isValid()) {
        m_clock.start();
    }
    const qint64 nowMs = m_clock.elapsed();

    // Measure each job's transfer rate and per-range speeds from the previous sample before the
    // rows are replaced. The progress stamps that drive the stall rule live inside the summaries
    // themselves, so they travel with
    // the carried figures.
    QVector<JobSummary> derived = jobs;
    QHash<QString, qint64> samples;
    samples.reserve(derived.size());
    for (JobSummary &job : derived) {
        const JobSummary *previous = nullptr;
        for (const JobSummary &candidate : m_all) {
            if (candidate.id == job.id) {
                previous = &candidate;
                break;
            }
        }
        const qint64 last = m_lastSampleMs.value(job.id, nowMs);
        const qint64 elapsed = previous ? nowMs - last : 0;
        if (RateTracker::applySample(&job, previous, elapsed, nowMs)) {
            samples.insert(job.id, nowMs);
        } else {
            samples.insert(job.id, last);
        }
        const std::optional<qint64> etaTotal = job.etaTargetBytes();
        if (job.isRunning() && etaTotal && job.speed > 0) {
            const QString timeLeft = Format::etaFor(job.downloaded, etaTotal, job.speed);
            if (timeLeft != QStringLiteral("(unknown)")) {
                m_lastTimeLeft.insert(job.id, timeLeft);
            }
        }
    }
    m_lastSampleMs = samples;

    // Drop the cache for jobs the host no longer lists.
    QSet<QString> liveIds;
    for (const JobSummary &job : derived) {
        liveIds.insert(job.id);
    }
    for (auto it = m_lastTimeLeft.begin(); it != m_lastTimeLeft.end();) {
        if (!liveIds.contains(it.key())) {
            it = m_lastTimeLeft.erase(it);
        } else {
            ++it;
        }
    }

    QVector<JobSummary> newVisible = filtered(derived);
    sortJobs(newVisible);

    bool sameRows = newVisible.size() == m_visible.size();
    if (sameRows) {
        for (int row = 0; row < newVisible.size(); ++row) {
            if (newVisible.at(row).id != m_visible.at(row).id) {
                sameRows = false;
                break;
            }
        }
    }

    m_all = std::move(derived);
    if (sameRows) {
        m_visible = std::move(newVisible);
        if (!m_visible.isEmpty()) {
            emit dataChanged(index(0, 0), index(m_visible.size() - 1, ColumnCount - 1));
        }
        return;
    }

    beginResetModel();
    m_visible = std::move(newVisible);
    endResetModel();
}

void JobTableModel::setFilter(const QString &filter)
{
    if (m_filter == filter) {
        return;
    }
    beginResetModel();
    m_filter = filter;
    rebuild();
    endResetModel();
}

void JobTableModel::refreshIcons()
{
    if (!m_visible.isEmpty()) {
        emit dataChanged(index(0, 0), index(m_visible.size() - 1, ColumnCount - 1),
                         QList<int>{Qt::DecorationRole});
    }
}

void JobTableModel::sort(int column, Qt::SortOrder order)
{
    if (column < 0 || column >= ColumnCount
        || (m_sortColumn == column && m_sortOrder == order)) {
        return;
    }

    beginResetModel();
    m_sortColumn = column;
    m_sortOrder = order;
    sortJobs(m_visible);
    endResetModel();
}

const JobSummary *JobTableModel::jobAt(int row) const
{
    if (row < 0 || row >= m_visible.size()) {
        return nullptr;
    }
    return &m_visible.at(row);
}

void JobTableModel::rebuild()
{
    m_visible = filtered(m_all);
    sortJobs(m_visible);
}

QVector<JobSummary> JobTableModel::filtered(const QVector<JobSummary> &jobs) const
{
    QVector<JobSummary> visible;
    visible.reserve(jobs.size());
    for (const JobSummary &job : jobs) {
        if (matches(job)) {
            visible.append(job);
        }
    }
    return visible;
}

void JobTableModel::sortJobs(QVector<JobSummary> &jobs) const
{
    const auto compare = [this](const JobSummary &a, const JobSummary &b) {
        switch (m_sortColumn) {
        case FileName:
            return a.fileName.compare(b.fileName, Qt::CaseInsensitive);
        case Size: {
            const qint64 left = a.total.value_or(-1);
            const qint64 right = b.total.value_or(-1);
            return left < right ? -1 : (left > right ? 1 : 0);
        }
        case Status:
            return a.statusLabel().compare(b.statusLabel(), Qt::CaseInsensitive);
        case TimeLeft:
            return 0;
        case TransferRate:
            return a.speed < b.speed ? -1 : (a.speed > b.speed ? 1 : 0);
        case LastTry:
            return a.lastActivated < b.lastActivated
                ? -1
                : (a.lastActivated > b.lastActivated ? 1 : 0);
        case Description:
            return 0;
        default:
            return 0;
        }
    };

    std::stable_sort(jobs.begin(), jobs.end(),
                     [this, &compare](const JobSummary &a, const JobSummary &b) {
                         const int result = compare(a, b);
                         return m_sortOrder == Qt::AscendingOrder ? result < 0 : result > 0;
                     });
}

bool JobTableModel::matches(const JobSummary &job) const
{
    if (m_filter == QStringLiteral("all")) {
        return true;
    }
    if (m_filter == QStringLiteral("unfinished")) {
        return job.isUnfinished();
    }
    if (m_filter == QStringLiteral("finished")) {
        return job.isFinished();
    }
    if (m_filter.startsWith(QStringLiteral("cat:"))) {
        return FileTypes::categoryForFileName(job.fileName) == m_filter.mid(4);
    }
    return true;
}
