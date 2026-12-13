#pragma once

#include "JobStateTable.h"

#include <QDir>
#include <QFileInfo>
#include <QJsonArray>
#include <QJsonObject>
#include <QJsonValue>
#include <QMetaType>
#include <QString>
#include <QUrl>
#include <QVector>

#include <optional>

/// One byte range of a job (`list_jobs`, docs/protocol.md 2.6 / ADR-0017). `end` is
/// inclusive, mirroring the engine's segment table. `speed` is measured on this side from
/// `done` deltas between frames (the engine sends no per-range rate); 0 means the range is
/// not moving. `lastProgressMs` is the stall rule's memory — the clock when `done` last
/// increased (RateTracker.h), never read off the wire.
struct SegmentSummary {
    qint64 start = 0;
    qint64 end = 0;
    qint64 done = 0;
    QString state;
    qint64 speed = 0;
    qint64 lastProgressMs = 0;

    qint64 length() const { return end >= start ? end - start + 1 : 0; }

    double ratio() const {
        const qint64 len = length();
        if (len <= 0) {
            return 0.0;
        }
        const double value = static_cast<double>(done) / static_cast<double>(len);
        return value < 0.0 ? 0.0 : (value > 1.0 ? 1.0 : value);
    }

    bool isActive() const { return state == QStringLiteral("active"); }
    bool isComplete() const { return state == QStringLiteral("complete"); }
};

/// One connection slot of a job (`list_jobs`, docs/protocol.md 2.6 / P-35). `id` is 1-based
/// (`1..=N`), `downloaded` is the cumulative byte total across all slices handled by this slot,
/// and `status` is the slot status string (`"Connecting..."`, `"Receiving data..."`,
/// `"Completed."`, `"Disconnect."`).
struct ConnectionSummary {
    int id = 1;
    qint64 downloaded = 0;
    QString status;
};

/// One row of `list_jobs` (docs/protocol.md 2.6). This is the only job shape the main
/// window needs; the download dialog gets the same fields from `get_job`.
struct JobSummary {
    QString id;
    /// The address the transfer is currently using (the redirect target once it is known).
    QString url;
    /// The address the user added, before any redirect. It stays as the second lookup candidate
    /// (ADR-0145) and as the refresh/fallback path; the transfer address is the primary key.
    QString originalUrl;
    QString fileName;
    /// The server's late `Content-Disposition` name, when it differs from `fileName`. The
    /// download window asks Yes/No and adopts it.
    QString serverFileName;
    QString destDir;
    QString state;
    QString stateDetail;
    /// The failure kind when `state` is `Failed` (host field `fail_kind`, ADR-0071). Empty for
    /// every other state and for an older host.
    QString failKind;
    /// Which `NeedsRestart` question the job waits for (host field `restart_reason`):
    /// `ranges` (non-resumable warning) or `last_modified` (file changed warning). Empty otherwise.
    QString restartReason;
    /// A one-shot informational notice (host field `notice`): `single_stream` after a corruption
    /// mismatch collapsed the download to one connection (ADR-0077). Empty otherwise.
    QString notice;
    qint64 downloaded = 0;
    std::optional<qint64> total;
    std::optional<qint64> estimatedTotal;
    std::optional<double> durationSecs;
    std::optional<double> downloadedDurationSecs;
    qint64 speed = 0;
    int priority = 1;
    qint64 createdAt = 0;
    qint64 lastActivated = 0;
    std::optional<qint64> startedAt;
    std::optional<qint64> completedAt;
    std::optional<qint64> speedLimit;
    QString referer;
    /// The page the download was started from (parent web page), when a browser capture
    /// knew it; the first choice for "Refresh download address".
    QString originPage;
    QVector<SegmentSummary> segments;
    QVector<ConnectionSummary> connections;
    /// The stall rule's memory (RateTracker.h): the clock when `downloaded` last increased.
    /// Carried across samples; never read off the wire.
    qint64 lastProgressMs = 0;
    /// True once this job's host has reported a nonzero transfer rate. Carried across samples;
    /// never read off the wire. From then on the host's figure — including a zero — is the
    /// answer, and the window does not derive a second opinion (ADR-0117).
    bool hostSpeedSeen = false;

    /// True when the destination still holds the file this entry published: it exists, and when
    /// the entry knows its size, the file is that size. A file moved elsewhere, and a different
    /// file that later took the same name, both read as "not here" (ADR-0100).
    bool fileMatchesOnDisk() const
    {
        const QFileInfo info(QDir(destDir).filePath(fileName));
        if (!info.exists() || !info.isFile()) {
            return false;
        }
        return !total || info.size() == *total;
    }

    static JobSummary fromJson(const QJsonObject &o) {
        JobSummary job;
        job.id = o.value(QStringLiteral("id")).toString();
        job.url = o.value(QStringLiteral("url")).toString();
        job.originalUrl = o.value(QStringLiteral("original_url")).toString();
        job.fileName = o.value(QStringLiteral("file_name")).toString();
        job.serverFileName = o.value(QStringLiteral("server_file_name")).toString();
        job.destDir = o.value(QStringLiteral("dest_dir")).toString();
        job.state = o.value(QStringLiteral("state")).toString();
        job.stateDetail = o.value(QStringLiteral("state_detail")).toString();
        job.failKind = o.value(QStringLiteral("fail_kind")).toString();
        job.restartReason = o.value(QStringLiteral("restart_reason")).toString();
        job.notice = o.value(QStringLiteral("notice")).toString();
        job.downloaded = integral(o.value(QStringLiteral("downloaded")));
        job.total = optionalIntegral(o.value(QStringLiteral("total")));
        job.estimatedTotal = optionalIntegral(o.value(QStringLiteral("estimated_total")));
        job.durationSecs = optionalDouble(o.value(QStringLiteral("duration_secs")));
        job.downloadedDurationSecs =
            optionalDouble(o.value(QStringLiteral("downloaded_duration_secs")));
        job.speed = integral(o.value(QStringLiteral("speed")));
        job.priority = static_cast<int>(integral(o.value(QStringLiteral("priority"))));
        job.createdAt = integral(o.value(QStringLiteral("created_at")));
        job.lastActivated = integral(o.value(QStringLiteral("last_activated")));
        job.startedAt = optionalIntegral(o.value(QStringLiteral("started_at")));
        job.completedAt = optionalIntegral(o.value(QStringLiteral("completed_at")));
        job.speedLimit = optionalIntegral(o.value(QStringLiteral("speed_limit")));
        job.referer = o.value(QStringLiteral("referer")).toString();
        job.originPage = o.value(QStringLiteral("origin_page")).toString();

        const QJsonArray segmentArray = o.value(QStringLiteral("segments")).toArray();
        job.segments.reserve(segmentArray.size());
        for (const QJsonValue &value : segmentArray) {
            const QJsonObject object = value.toObject();
            SegmentSummary segment;
            segment.start = integral(object.value(QStringLiteral("start")));
            segment.end = integral(object.value(QStringLiteral("end")));
            segment.done = integral(object.value(QStringLiteral("done")));
            segment.state = object.value(QStringLiteral("state")).toString();
            job.segments.append(segment);
        }

        const QJsonArray connectionArray = o.value(QStringLiteral("connections")).toArray();
        job.connections.reserve(connectionArray.size());
        for (const QJsonValue &value : connectionArray) {
            const QJsonObject object = value.toObject();
            ConnectionSummary connection;
            connection.id = static_cast<int>(integral(object.value(QStringLiteral("id"))));
            connection.downloaded = integral(object.value(QStringLiteral("downloaded")));
            connection.status = object.value(QStringLiteral("status")).toString();
            job.connections.append(connection);
        }

        // A host built before the field existed sends 0; creation time is the best
        // available last-try date, matching the store's legacy-row migration.
        if (job.lastActivated == 0) {
            job.lastActivated = job.createdAt;
        }
        return job;
    }

    /// One comparable form for addresses that count as the same download: ignore the fragment
    /// (which the browser never sends), normalize the path, and fold case in the scheme and host.
    static QString comparableUrl(const QString &text)
    {
        const QString trimmed = text.trimmed();
        if (trimmed.isEmpty()) {
            return {};
        }
        const QUrl parsed(trimmed);
        if (!parsed.isValid()) {
            return trimmed;
        }
        QUrl normalized = parsed.adjusted(QUrl::NormalizePathSegments | QUrl::RemoveFragment);
        normalized.setScheme(normalized.scheme().toLower());
        normalized.setHost(normalized.host().toLower());
        return normalized.toString(QUrl::FullyEncoded);
    }

    /// The address a task is keyed on (ADR-0145): the handoff's post-redirect target when Chrome
    /// reported one, else the address the browser sent — a shared front door the handoff has
    /// already resolved past is not part of a download's identity.
    static QString handoffAddress(const QString &url, const QString &finalUrl)
    {
        return comparableUrl(finalUrl.isEmpty() ? url : finalUrl);
    }

    /// True when this entry answers to `wanted`: the address the transfer ended at, or the address
    /// the entry was added with. The second keeps entries written before ADR-0145 — and jobs whose
    /// engine probe followed further redirects — matchable.
    bool matchesAddress(const QString &wanted) const
    {
        return comparableUrl(url) == wanted
               || (!originalUrl.isEmpty() && comparableUrl(originalUrl) == wanted);
    }

    /// Finds the latest non-cancelled entry keyed on the handoff's own address (ADR-0145). A
    /// cancelled task is skipped rather than treated as an active duplicate record.
    static const JobSummary *findDuplicateForUrl(const QVector<JobSummary> &jobs,
                                                 const QString &url,
                                                 const QString &finalUrl = {})
    {
        const QString wanted = handoffAddress(url, finalUrl);
        if (wanted.isEmpty()) {
            return nullptr;
        }

        const JobSummary *best = nullptr;
        for (const JobSummary &job : jobs) {
            if (job.state == QStringLiteral("Cancelled")) {
                continue;
            }
            if (!job.matchesAddress(wanted)) {
                continue;
            }
            if (!best || job.lastActivated >= best->lastActivated) {
                best = &job;
            }
        }
        return best;
    }

    /// The size a duplicate entry carries even when the server never declared a length: a
    /// completed job's byte count is its file's size. The Add dialog copies this size when the
    /// user chooses a numbered duplicate.
    std::optional<qint64> knownSize() const
    {
        if (total) {
            return total;
        }
        return isComplete() ? std::optional<qint64>(downloaded) : std::nullopt;
    }

    /// Finished rather than Unfinished. The row flags live in one place
    /// (qt-app/src/JobStateTable.h) so the table, download window and speed graph agree.
    bool isFinished() const {
        const JobStateRow *row = JobStateTable::find(state);
        return row && row->finished;
    }

    /// A source result: the attempt ended because the reply was not the file (expired address,
    /// sign-in page). ADR-0071 — it is a result, not a state. The host marks it in `fail_kind`;
    /// the `NeedsRefresh` check keeps a newer frontend working against an older host.
    bool sourceResult() const {
        return (state == QStringLiteral("Failed")
                && failKind == QStringLiteral("source_changed"))
            || state == QStringLiteral("NeedsRefresh");
    }

    /// A completed download whose output file is on disk. `Failed` — including a
    /// source result — is unfinished for this purpose even though it is terminal.
    bool isComplete() const { return state == QStringLiteral("Completed"); }

    bool isUnfinished() const { return !isFinished(); }

    bool isActive() const {
        const JobStateRow *row = JobStateTable::find(state);
        return row && row->active;
    }

    /// Bytes may be moving: transferring, probing or verifying. `Pausing` and `Queued` are
    /// deliberately absent. The same flag gates the derived rate, `Time left:` and the
    /// download window speed graph.
    bool isRunning() const {
        const JobStateRow *row = JobStateTable::find(state);
        return row && row->runs;
    }

    /// Ranges the host reports as actively transferring: the live connection count, since the
    /// engine never merges a range a worker is on (ADR-0017).
    int activeConnections() const {
        int count = 0;
        for (const SegmentSummary &segment : segments) {
            if (segment.isActive()) {
                ++count;
            }
        }
        return count;
    }

    /// Download window's status line; the display strings live in JobStateTable.
    QString dialogStatusText() const {
        if (sourceResult()) {
            // The host's sentence names the expired address; fall back to the generic header if a
            // frame carries none.
            return !stateDetail.isEmpty() ? stateDetail
                                          : QStringLiteral("Cannot resume downloading the file");
        }
        const JobStateRow *row = JobStateTable::find(state);
        if (!row) {
            return state.isEmpty() ? QStringLiteral("Connecting...") : state;
        }
        if (row->usesStateDetail && !stateDetail.isEmpty()) {
            return stateDetail;
        }
        return !row->dialogStatus.isEmpty() ? row->dialogStatus : state;
    }

    /// The `Resume capability:` value. The host does not report range support per job, so a
    /// known total length (which only a range-capable probe settles) stands in for `Yes`.
    QString resumeCapabilityText() const {
        return total && *total > 0 ? QStringLiteral("Yes") : QStringLiteral("Unknown");
    }

    std::optional<qint64> etaTargetBytes() const {
        return total ? total : estimatedTotal;
    }

    double progressFraction() const {
        if (total && *total > 0) {
            const double value = static_cast<double>(downloaded) / static_cast<double>(*total);
            return value < 0.0 ? 0.0 : (value > 1.0 ? 1.0 : value);
        }
        if (durationSecs && *durationSecs > 0.0) {
            const double doneSecs = downloadedDurationSecs.value_or(0.0);
            const double value = doneSecs / *durationSecs;
            return value < 0.0 ? 0.0 : (value > 1.0 ? 1.0 : value);
        }
        return 0.0;
    }

    /// The main window's Status column: the raw state for most rows, or `Complete`/`Error`/the
    /// percentage for formatted states mapped in JobStateTable.
    QString statusLabel() const {
        if (sourceResult()) {
            return QStringLiteral("Link expired");
        }
        const JobStateRow *row = JobStateTable::find(state);
        if (!row) {
            return state.isEmpty() ? QStringLiteral("Unknown") : state;
        }
        if (row->showsPercent && ((total && *total > 0) || (durationSecs && *durationSecs > 0.0))) {
            return QString::number(progressFraction() * 100.0, 'f', 2) + QLatin1Char('%');
        }
        return !row->statusLabel.isEmpty() ? row->statusLabel : state;
    }

private:
    static qint64 integral(const QJsonValue &value) {
        return value.isDouble() ? static_cast<qint64>(value.toDouble()) : 0;
    }

    static std::optional<qint64> optionalIntegral(const QJsonValue &value) {
        if (!value.isDouble()) {
            return std::nullopt;
        }
        return static_cast<qint64>(value.toDouble());
    }

    static std::optional<double> optionalDouble(const QJsonValue &value) {
        if (!value.isDouble()) {
            return std::nullopt;
        }
        return value.toDouble();
    }
};

Q_DECLARE_METATYPE(JobSummary)
Q_DECLARE_METATYPE(QVector<JobSummary>)
