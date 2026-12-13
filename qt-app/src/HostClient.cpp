#include "HostClient.h"

#include "HostPaths.h"
#include "Log.h"

#include <QEventLoop>
#include <QFileInfo>
#include <QJsonArray>
#include <QJsonDocument>
#include <QStringList>
#include <QTimer>

#include <algorithm>
#include <cmath>
#include <utility>

namespace {

/// A request whose answer is news rather than a heartbeat: the `list_jobs` poll (a fallback
/// only, for a host without the change feed) and the handoff `pop_prompt`. Their request/reply
/// pairs are heartbeat-shaped, so the log leaves them out while they answer promptly (P-27).
bool isPollingAction(const QString &actionType)
{
    return actionType == QStringLiteral("list_jobs") || actionType == QStringLiteral("pop_prompt");
}

std::optional<qint64> optionalInt64(const QJsonValue &value)
{
    if (!value.isDouble()) {
        return std::nullopt;
    }
    return static_cast<qint64>(value.toDouble());
}

} // namespace

HostClient::HostClient(QObject *parent)
    : QObject(parent)
    , m_socket(new QLocalSocket(this))
{
    connect(m_socket, &QLocalSocket::connected, this, &HostClient::onConnected);
    connect(m_socket, &QLocalSocket::disconnected, this, &HostClient::onDisconnected);
    connect(m_socket, &QLocalSocket::readyRead, this, &HostClient::onReadyRead);
    connect(m_socket, &QLocalSocket::errorOccurred, this, &HostClient::onSocketError);

    // The fallback heartbeat: only started when a host refuses `subscribe` (one built before the
    // change feed), where it reproduces exactly what this client did before the feed existed.
    m_pollTimer.setInterval(300);
    connect(&m_pollTimer, &QTimer::timeout, this, &HostClient::onPollTimeout);

    m_retryTimer.setSingleShot(true);
    connect(&m_retryTimer, &QTimer::timeout, this, &HostClient::onRetryTimeout);

    m_requestTimer.setSingleShot(true);
    m_requestTimer.setInterval(2500);
    connect(&m_requestTimer, &QTimer::timeout, this, [this] {
        if (!m_jobRequestInFlight) {
            return;
        }
        m_jobRequestInFlight = false;
        m_jobRequestStalled = true;
        emit statusMessage(tr("The host did not answer list_jobs; retrying."));
    });

    // The slow-request watchdog (P-27). The request/reply trail used to be one line pair per poll,
    // which is a heartbeat rather than news and it buried the one line that matters: a request
    // that never came back. Every request is timed instead, and only one that stays out past the
    // stall threshold is named — by action and id, so the log still shows a wedge (P-21).
    m_slowRequestTimer.setInterval(500);
    connect(&m_slowRequestTimer, &QTimer::timeout, this, [this] {
        // Collect first, mark afterwards: touching the hash while iterating it can detach it.
        QStringList stalled;
        for (auto it = m_pending.constBegin(); it != m_pending.constEnd(); ++it) {
            const PendingRequest &request = it.value();
            // `list_jobs` has its own 2.5 s timer and its own status line above.
            if (request.warned || request.type == QStringLiteral("list_jobs")) {
                continue;
            }
            if (request.sent.elapsed() >= kStallThresholdMs) {
                stalled.append(it.key());
            }
        }
        for (const QString &id : stalled) {
            const auto found = m_pending.find(id);
            if (found == m_pending.end()) {
                continue;
            }
            found->warned = true;
            qWarning().noquote() << "no answer yet to" << found->type << "id" << id << "after"
                                 << found->sent.elapsed() << "ms";
        }
        if (m_pending.isEmpty()) {
            m_slowRequestTimer.stop();
        }
    });
}

void HostClient::start()
{
    if (m_started) {
        return;
    }
    m_started = true;

    // First run has no token yet. Spawn before waiting for it; the retry timer covers the
    // window between process creation and the host creating the token and the pipe.
    if (!QFileInfo::exists(HostPaths::tokenPath())) {
        spawnHostIfNeeded();
    }
    tryConnect();
}

void HostClient::refreshJobs()
{
    if (!m_authenticated || m_jobRequestInFlight) {
        return;
    }

    m_jobRequestInFlight = true;
    m_requestTimer.start();

    QJsonObject listAction;
    listAction.insert(QStringLiteral("type"), QStringLiteral("list_jobs"));
    sendRequest(listAction, [this](const QJsonObject &response) {
        m_jobRequestInFlight = false;
        m_requestTimer.stop();
        if (m_jobRequestStalled) {
            m_jobRequestStalled = false;
            qInfo().noquote()
                << "list_jobs is being answered again; the connection is moving";
        }

        if (response.value(QStringLiteral("status")).toString() != QStringLiteral("ok")) {
            emit errorOccurred(response.value(QStringLiteral("error"))
                                   .toString(tr("list_jobs failed.")));
            return;
        }

        QVector<JobSummary> jobs;
        const QJsonArray array = response.value(QStringLiteral("jobs")).toArray();
        jobs.reserve(array.size());
        for (const QJsonValue &value : array) {
            jobs.append(JobSummary::fromJson(value.toObject()));
        }
        emit jobsUpdated(jobs);
    });
}

void HostClient::subscribeToFeed()
{
    if (!m_authenticated || m_subscribed) {
        return;
    }

    QJsonObject action;
    action.insert(QStringLiteral("type"), QStringLiteral("subscribe"));
    sendRequest(action, [this](const QJsonObject &response) {
        if (response.value(QStringLiteral("status")).toString() != QStringLiteral("ok")) {
            // A host built before the change feed. Keep the old heartbeat so a mismatched pair
            // still moves; the next connection asks again.
            qWarning().noquote()
                << "the host does not offer the change feed; falling back to list_jobs polling:"
                << Log::redactText(response.value(QStringLiteral("error")).toString());
            m_pollTimer.start();
            return;
        }
        m_subscribed = true;
        qInfo().noquote() << "subscribed to the host's change feed";
    });
}

void HostClient::handleEvent(const QJsonObject &event)
{
    const QString name = event.value(QStringLiteral("event")).toString();
    if (name == QStringLiteral("jobs_changed")) {
        QVector<JobSummary> jobs;
        const QJsonArray array = event.value(QStringLiteral("jobs")).toArray();
        jobs.reserve(array.size());
        for (const QJsonValue &value : array) {
            jobs.append(JobSummary::fromJson(value.toObject()));
        }
        emit jobsUpdated(jobs);
        return;
    }
    if (name == QStringLiteral("prompt_available")) {
        emit promptAvailable();
        return;
    }
    if (!m_unknownEvents.contains(name)) {
        m_unknownEvents.insert(name);
        qWarning().noquote() << "ignoring an unknown event from anchor-host:" << name;
    }
}

void HostClient::pauseAll()
{
    if (!m_authenticated) {
        emit statusMessage(tr("Not connected to anchor-host."));
        return;
    }
    QJsonObject pauseAction;
    pauseAction.insert(QStringLiteral("type"), QStringLiteral("pause_all"));
    sendRequest(pauseAction, [this](const QJsonObject &response) {
        if (response.value(QStringLiteral("status")).toString() != QStringLiteral("ok")) {
            emit errorOccurred(response.value(QStringLiteral("error"))
                                   .toString(tr("pause_all failed.")));
        }
        // The change feed turns the settled state into a frame; nothing to ask for here.
    });
}

void HostClient::resumeAll()
{
    if (!m_authenticated) {
        emit statusMessage(tr("Not connected to anchor-host."));
        return;
    }
    QJsonObject resumeAction;
    resumeAction.insert(QStringLiteral("type"), QStringLiteral("resume_all"));
    sendRequest(resumeAction, [this](const QJsonObject &response) {
        if (response.value(QStringLiteral("status")).toString() != QStringLiteral("ok")) {
            emit errorOccurred(response.value(QStringLiteral("error"))
                                   .toString(tr("resume_all failed.")));
        }
        // The change feed turns the settled state into a frame; nothing to ask for here.
    });
}

void HostClient::pauseJob(const QString &jobId)
{
    QJsonObject action;
    action.insert(QStringLiteral("type"), QStringLiteral("pause_job"));
    action.insert(QStringLiteral("job_id"), jobId);
    sendJobAction(action, tr("pause_job failed."));
}

/// Abandons a transfer and its part file. `removeJob` alone only drops the row, so the two land
/// in order on the same socket (P-37's Cancel).
void HostClient::cancelJob(const QString &jobId)
{
    QJsonObject action;
    action.insert(QStringLiteral("type"), QStringLiteral("cancel_job"));
    action.insert(QStringLiteral("job_id"), jobId);
    sendJobAction(action, tr("cancel_job failed."));
}

void HostClient::resumeJob(const QString &jobId, JobAnswer onDone)
{
    if (!m_authenticated) {
        if (onDone) {
            onDone(jobId, tr("Not connected to anchor-host."));
        } else {
            emit statusMessage(tr("Not connected to anchor-host."));
        }
        return;
    }

    QJsonObject action;
    action.insert(QStringLiteral("type"), QStringLiteral("resume_job"));
    action.insert(QStringLiteral("job_id"), jobId);
    sendRequest(action, [this, jobId, onDone = std::move(onDone)](
                            const QJsonObject &response) {
        if (response.value(QStringLiteral("status")).toString() != QStringLiteral("ok")) {
            const QString error = response.value(QStringLiteral("error"))
                                      .toString(QStringLiteral("resume_job failed."));
            if (onDone) {
                onDone(jobId, error);
            } else {
                emit errorOccurred(error);
            }
            return;
        }
        if (onDone) {
            onDone(jobId, QString());
        }
    });
}

void HostClient::restartJob(const QString &jobId, bool restart, JobAnswer onDone)
{
    if (!m_authenticated) {
        if (onDone) {
            onDone(jobId, tr("Not connected to anchor-host."));
        } else {
            emit statusMessage(tr("Not connected to anchor-host."));
        }
        return;
    }

    QJsonObject action;
    action.insert(QStringLiteral("type"), QStringLiteral("restart_job"));
    action.insert(QStringLiteral("job_id"), jobId);
    action.insert(QStringLiteral("restart"), restart);
    sendRequest(action, [this, jobId, onDone = std::move(onDone)](
                            const QJsonObject &response) {
        if (response.value(QStringLiteral("status")).toString() != QStringLiteral("ok")) {
            const QString error = response.value(QStringLiteral("error"))
                                      .toString(QStringLiteral("restart_job failed."));
            if (onDone) {
                onDone(jobId, error);
            } else {
                emit errorOccurred(error);
            }
            return;
        }
        if (onDone) {
            onDone(jobId, QString());
        }
    });
}

void HostClient::removeJob(const QString &jobId, bool deleteFile)
{
    QJsonObject action;
    action.insert(QStringLiteral("type"), QStringLiteral("remove_job"));
    action.insert(QStringLiteral("job_id"), jobId);
    action.insert(QStringLiteral("delete_file"), deleteFile);
    sendJobAction(action, tr("remove_job failed."));
}

void HostClient::refreshJob(const QString &jobId, const QString &newUrl,
                            const QJsonObject &headers, const QString &cookies, JobAnswer onDone)
{
    if (!m_authenticated) {
        if (onDone) {
            onDone(jobId, tr("Not connected to anchor-host."));
        } else {
            emit statusMessage(tr("Not connected to anchor-host."));
        }
        return;
    }

    QJsonObject action;
    action.insert(QStringLiteral("type"), QStringLiteral("refresh_job"));
    action.insert(QStringLiteral("job_id"), jobId);
    action.insert(QStringLiteral("new_url"), newUrl);
    if (!headers.isEmpty()) {
        action.insert(QStringLiteral("headers"), headers);
    }
    if (!cookies.trimmed().isEmpty()) {
        action.insert(QStringLiteral("cookies"), cookies.trimmed());
    }
    sendRequest(action, [this, jobId, onDone = std::move(onDone)](
                            const QJsonObject &response) {
        if (response.value(QStringLiteral("status")).toString() != QStringLiteral("ok")) {
            const QString error = response.value(QStringLiteral("error"))
                                      .toString(QStringLiteral("refresh_job failed."));
            if (onDone) {
                onDone(jobId, error);
            } else {
                emit errorOccurred(error);
            }
            return;
        }
        if (onDone) {
            onDone(jobId, QString());
        }
    });
}

void HostClient::setJobSpeedLimit(const QString &jobId, qint64 bytesPerSecond)
{
    QJsonObject action;
    action.insert(QStringLiteral("type"), QStringLiteral("set_job_speed_limit"));
    action.insert(QStringLiteral("job_id"), jobId);
    action.insert(QStringLiteral("bytes_per_sec"),
                  static_cast<double>(std::max<qint64>(0, bytesPerSecond)));
    sendJobAction(action, tr("set_job_speed_limit failed."));
}

void HostClient::getSettings()
{
    if (!m_authenticated) {
        emit errorOccurred(tr("Not connected to anchor-host."));
        return;
    }
    QJsonObject action;
    action.insert(QStringLiteral("type"), QStringLiteral("get_settings"));
    sendRequest(action, [this](const QJsonObject &response) {
        if (response.value(QStringLiteral("status")).toString() != QStringLiteral("ok")) {
            emit errorOccurred(response.value(QStringLiteral("error"))
                                   .toString(tr("get_settings failed.")));
            return;
        }
        noteSettings(response.value(QStringLiteral("settings")).toObject());
    });
}

void HostClient::setSettings(const QJsonObject &settings)
{
    if (!m_authenticated) {
        emit errorOccurred(tr("Not connected to anchor-host."));
        return;
    }
    QJsonObject action;
    action.insert(QStringLiteral("type"), QStringLiteral("set_settings"));
    action.insert(QStringLiteral("settings"), settings);
    sendRequest(action, [this](const QJsonObject &response) {
        if (response.value(QStringLiteral("status")).toString() != QStringLiteral("ok")) {
            emit errorOccurred(response.value(QStringLiteral("error"))
                                   .toString(tr("set_settings failed.")));
            return;
        }
        noteSettings(response.value(QStringLiteral("settings")).toObject());
    });
}

void HostClient::noteSettings(const QJsonObject &settings)
{
    m_settings = settings;
    m_settingsReceived = true;
    // The whole object is safe to log (no cookies, no headers) and it is what the dialogs act on.
    qInfo().noquote() << "settings:"
                      << QString::fromUtf8(QJsonDocument(settings).toJson(QJsonDocument::Compact));
    emit settingsReceived(settings);
}

bool HostClient::waitForSettings(int timeoutMs)
{
    if (m_settingsReceived) {
        return true;
    }

    // A nested event loop: the bootstrap's own timers (spawn, retry, hello) keep running while the
    // window waits for the first answer.
    QEventLoop loop;
    QTimer timeout;
    timeout.setSingleShot(true);
    connect(&timeout, &QTimer::timeout, &loop, &QEventLoop::quit);
    connect(this, &HostClient::settingsReceived, &loop, &QEventLoop::quit);
    timeout.start(timeoutMs);
    loop.exec();
    return m_settingsReceived;
}

bool HostClient::debugMode() const
{
    return m_settings.value(QStringLiteral("debug_mode")).toBool(false);
}

void HostClient::probe(const QString &url, const QJsonObject &headers, const QString &cookies,
                       ProbeAnswer onDone, const std::optional<QString> &postData,
                       const std::optional<QString> &postContentType)
{
    ProbeResult failed;
    failed.url = url;
    if (!m_authenticated) {
        failed.error = tr("Not connected to anchor-host.");
        if (onDone) {
            onDone(failed);
        }
        return;
    }

    QJsonObject action;
    action.insert(QStringLiteral("type"), QStringLiteral("probe"));
    action.insert(QStringLiteral("url"), url);
    if (!headers.isEmpty()) {
        action.insert(QStringLiteral("headers"), headers);
    }
    if (!cookies.isEmpty()) {
        action.insert(QStringLiteral("cookies"), cookies);
    }
    if (postData) {
        action.insert(QStringLiteral("post_data"), *postData);
    }
    if (postContentType) {
        action.insert(QStringLiteral("post_content_type"), *postContentType);
    }

    sendRequest(action, [url, onDone = std::move(onDone)](const QJsonObject &response) {
        ProbeResult result;
        result.url = url;
        if (response.value(QStringLiteral("status")).toString() != QStringLiteral("ok")) {
            result.error = response.value(QStringLiteral("error"))
                               .toString(QStringLiteral("The host could not probe this URL."));
            if (onDone) {
                onDone(result);
            }
            return;
        }

        const QJsonObject object = response.value(QStringLiteral("result")).toObject();
        result.url = object.value(QStringLiteral("url")).toString(url);
        result.finalUrl = object.value(QStringLiteral("final_url")).toString();
        result.fileName = object.value(QStringLiteral("file_name")).toString();
        result.contentType = object.value(QStringLiteral("content_type")).toString();
        result.contentDisposition =
            object.value(QStringLiteral("content_disposition")).toString();
        result.etag = object.value(QStringLiteral("etag")).toString();
        result.lastModified = object.value(QStringLiteral("last_modified")).toString();
        result.totalLen = optionalInt64(object.value(QStringLiteral("total_len")));
        result.rangesHonoured =
            object.value(QStringLiteral("ranges_honoured")).toBool(false);
        result.error = object.value(QStringLiteral("error")).toString();
        if (onDone) {
            onDone(result);
        }
    });
}

void HostClient::checkTarget(const QString &destDir, const QString &fileName,
                             TargetAnswer onDone, const QString &jobId)
{
    if (!m_authenticated) {
        if (onDone) {
            onDone({}, tr("Not connected to anchor-host."));
        }
        return;
    }

    QJsonObject action;
    action.insert(QStringLiteral("type"), QStringLiteral("check_target"));
    if (!destDir.isEmpty()) {
        action.insert(QStringLiteral("dest_dir"), destDir);
    }
    action.insert(QStringLiteral("file_name"), fileName);
    if (!jobId.isEmpty()) {
        action.insert(QStringLiteral("job_id"), jobId);
    }

    sendRequest(action, [onDone = std::move(onDone)](const QJsonObject &response) {
        if (response.value(QStringLiteral("status")).toString() != QStringLiteral("ok")) {
            const QString error = response.value(QStringLiteral("error"))
                                      .toString(QStringLiteral("check_target failed."));
            if (onDone) {
                onDone({}, error);
            }
            return;
        }

        const QJsonObject object = response.value(QStringLiteral("result")).toObject();
        TargetCheck check;
        check.destDir = object.value(QStringLiteral("dest_dir")).toString();
        check.fileName = object.value(QStringLiteral("file_name")).toString();
        check.exists = object.value(QStringLiteral("exists")).toBool(false);
        check.existingSize = optionalInt64(object.value(QStringLiteral("existing_size")));
        check.suggestedName = object.value(QStringLiteral("suggested_name")).toString();
        check.resumableJobId =
            object.value(QStringLiteral("resumable_job_id")).toString();
        check.freeSpace = optionalInt64(object.value(QStringLiteral("free_space")));
        check.partRemaining = optionalInt64(object.value(QStringLiteral("part_remaining")));
        check.resumableRemaining =
            optionalInt64(object.value(QStringLiteral("resumable_remaining")));
        if (onDone) {
            onDone(check, QString());
        }
    });
}

void HostClient::addJob(const AddRequest &request, AddAnswer onDone)
{
    if (!m_authenticated) {
        if (onDone) {
            onDone({}, {}, tr("Not connected to anchor-host."));
        }
        return;
    }

    QJsonObject action;
    action.insert(QStringLiteral("type"), QStringLiteral("add_job"));
    action.insert(QStringLiteral("url"), request.url);
    if (!request.destDir.isEmpty()) {
        action.insert(QStringLiteral("dest_dir"), request.destDir);
    }
    if (!request.fileName.isEmpty()) {
        action.insert(QStringLiteral("file_name"), request.fileName);
    }
    if (!request.headers.isEmpty()) {
        action.insert(QStringLiteral("headers"), request.headers);
    }
    if (!request.cookies.isEmpty()) {
        action.insert(QStringLiteral("cookies"), request.cookies);
    }
    if (!request.originPage.isEmpty()) {
        action.insert(QStringLiteral("origin_page"), request.originPage);
    }
    if (!request.existsPolicy.isEmpty()) {
        action.insert(QStringLiteral("exists_policy"), request.existsPolicy);
    }
    // The dialog already asked the server. Replaying the answer is what lets a single-stream link
    // survive to the job.
    if (request.probe && request.probe->succeeded()) {
        const ProbeResult &probe = *request.probe;
        QJsonObject facts;
        facts.insert(QStringLiteral("url"), request.url);
        facts.insert(QStringLiteral("final_url"),
                     probe.finalUrl.isEmpty() ? request.url : probe.finalUrl);
        facts.insert(QStringLiteral("file_name"), probe.fileName);
        facts.insert(QStringLiteral("total_len"),
                     probe.totalLen ? QJsonValue(static_cast<double>(*probe.totalLen))
                                    : QJsonValue(QJsonValue::Null));
        facts.insert(QStringLiteral("ranges_honoured"), probe.rangesHonoured);
        facts.insert(QStringLiteral("content_type"), probe.contentType);
        facts.insert(QStringLiteral("content_disposition"), probe.contentDisposition);
        facts.insert(QStringLiteral("etag"), probe.etag);
        facts.insert(QStringLiteral("last_modified"), probe.lastModified);
        action.insert(QStringLiteral("facts"), facts);
    } else if (request.startImmediately) {
        // The option that starts the download with the dialog: the add's first request must be
        // the transfer, so the job starts from what the handoff already knew — the name — and
        // learns the size and range support from the transfer's own response (P-37).
        QJsonObject facts;
        facts.insert(QStringLiteral("url"), request.url);
        facts.insert(QStringLiteral("final_url"),
                     request.finalUrl.isEmpty() ? request.url : request.finalUrl);
        facts.insert(QStringLiteral("file_name"), request.fileName);
        // The browser's decoded total is already a fact: sending it means the job row and download
        // window have the size before the transfer's response arrives.
        facts.insert(QStringLiteral("total_len"),
                     request.totalSize
                         ? QJsonValue(static_cast<double>(*request.totalSize))
                         : QJsonValue(QJsonValue::Null));
        facts.insert(QStringLiteral("ranges_honoured"), false);
        action.insert(QStringLiteral("facts"), facts);
    }
    action.insert(QStringLiteral("paused"), request.paused);
    if (request.dialogCap) {
        // With immediate-start active while the Add dialog is still open, cap disk write-ahead to
        // 512 MiB at full speed, then throttle to a trickle until Start is clicked.
        constexpr qint64 kDialogWriteCap = 512LL * 1024 * 1024;
        action.insert(QStringLiteral("dialog_cap"),
                      static_cast<double>(kDialogWriteCap));
    }
    if (!request.segmentUrls.isEmpty()) {
        QJsonArray segs;
        for (const QString &segUrl : request.segmentUrls) {
            if (!segUrl.isEmpty()) {
                segs.append(segUrl);
            }
        }
        if (!segs.isEmpty()) {
            action.insert(QStringLiteral("segment_urls"), segs);
            if (request.segmentDurations.size() == request.segmentUrls.size()) {
                QJsonArray durs;
                for (double dur : request.segmentDurations) {
                    durs.append(std::isfinite(dur) && dur >= 0.0 ? dur : 0.0);
                }
                action.insert(QStringLiteral("segment_durations"), durs);
            }
        }
    }

    if (request.postData) {
        action.insert(QStringLiteral("post_data"), *request.postData);
    }
    if (request.postContentType) {
        action.insert(QStringLiteral("post_content_type"), *request.postContentType);
    }
    if (request.priorPostData) {
        action.insert(QStringLiteral("prior_post_data"), *request.priorPostData);
    }
    if (request.priorPostContentType) {
        action.insert(QStringLiteral("prior_post_content_type"), *request.priorPostContentType);
    }

    sendRequest(action, [onDone = std::move(onDone)](const QJsonObject &response) {
        if (response.value(QStringLiteral("status")).toString() != QStringLiteral("ok")) {
            const QString error = response.value(QStringLiteral("error"))
                                      .toString(QStringLiteral("add_job failed."));
            if (onDone) {
                onDone({}, {}, error);
            }
            return;
        }
        if (onDone) {
            onDone(response.value(QStringLiteral("job_id")).toString(),
                   response.value(QStringLiteral("job")).toObject(), QString());
        }
    });
}

void HostClient::adoptJob(const QString &jobId, const QString &destDir, const QString &fileName,
                          bool paused, JobAnswer onDone)
{
    if (!m_authenticated) {
        if (onDone) {
            onDone({}, tr("Not connected to anchor-host."));
        }
        return;
    }
    QJsonObject action;
    action.insert(QStringLiteral("type"), QStringLiteral("adopt_job"));
    action.insert(QStringLiteral("job_id"), jobId);
    action.insert(QStringLiteral("dest_dir"), destDir);
    action.insert(QStringLiteral("file_name"), fileName);
    action.insert(QStringLiteral("paused"), paused);
    sendRequest(action, [jobId, onDone = std::move(onDone)](const QJsonObject &response) {
        if (response.value(QStringLiteral("status")).toString() != QStringLiteral("ok")) {
            const QString error = response.value(QStringLiteral("error"))
                                      .toString(QStringLiteral("adopt_job failed."));
            if (onDone) {
                onDone({}, error);
            }
            return;
        }
        if (onDone) {
            onDone(jobId, QString());
        }
    });
}

void HostClient::getJob(const QString &jobId, JobDetailAnswer onDone)
{
    if (!m_authenticated) {
        if (onDone) {
            onDone({}, tr("Not connected to anchor-host."));
        }
        return;
    }
    QJsonObject action;
    action.insert(QStringLiteral("type"), QStringLiteral("get_job"));
    action.insert(QStringLiteral("job_id"), jobId);

    sendRequest(action, [onDone = std::move(onDone)](const QJsonObject &response) {
        if (response.value(QStringLiteral("status")).toString() != QStringLiteral("ok")) {
            const QString error = response.value(QStringLiteral("error"))
                                      .toString(QStringLiteral("get_job failed."));
            if (onDone) {
                onDone({}, error);
            }
            return;
        }
        if (onDone) {
            onDone(response.value(QStringLiteral("job")).toObject(), QString());
        }
    });
}

void HostClient::popPrompt()
{
    if (!m_authenticated) {
        return;
    }
    if (m_promptInFlight) {
        // A nudge that arrives while a pop is out is remembered: the host announces a queue
        // change, not the queue forever, so dropping it here would strand that handoff.
        m_promptQueued = true;
        return;
    }

    m_promptInFlight = true;
    QJsonObject action;
    action.insert(QStringLiteral("type"), QStringLiteral("pop_prompt"));
    sendRequest(action, [this](const QJsonObject &response) {
        m_promptInFlight = false;
        bool received = false;
        if (response.value(QStringLiteral("status")).toString() != QStringLiteral("ok")) {
            emit errorOccurred(response.value(QStringLiteral("error"))
                                   .toString(tr("pop_prompt failed.")));
        } else {
            DownloadPrompt prompt;
            // An empty queue is not an event (P-25). The host answers `pop_prompt` with no prompt
            // object at all when it has nothing to hand over, and handing the window an empty
            // prompt made its guard report a handoff with no URL — one false warning every poll
            // cycle, for as long as the window is open, with no browser anywhere.
            const QJsonValue value = response.value(QStringLiteral("prompt"));
            if (value.isObject()) {
                const QJsonObject object = value.toObject();
                prompt.id = object.value(QStringLiteral("id")).toString();
                prompt.url = object.value(QStringLiteral("url")).toString();
                prompt.fileName = object.value(QStringLiteral("file_name")).toString();
                prompt.destDir = object.value(QStringLiteral("dest_dir")).toString();
                prompt.cookies = object.value(QStringLiteral("cookies")).toString();
                prompt.headers = object.value(QStringLiteral("headers")).toObject();
                prompt.originPage = object.value(QStringLiteral("origin_page")).toString();
                prompt.finalUrl = object.value(QStringLiteral("final_url")).toString();
                prompt.size = optionalInt64(object.value(QStringLiteral("size")));
                prompt.mime = object.value(QStringLiteral("mime")).toString();
                const QJsonArray segArray =
                    object.value(QStringLiteral("segment_urls")).toArray();
                for (const QJsonValue &entry : segArray) {
                    const QString u = entry.toString().trimmed();
                    if (!u.isEmpty()) {
                        prompt.segmentUrls.append(u);
                    }
                }
                const QJsonArray durArray =
                    object.value(QStringLiteral("segment_durations")).toArray();
                for (const QJsonValue &entry : durArray) {
                    const double d = entry.toDouble(-1.0);
                    if (std::isfinite(d) && d >= 0.0) {
                        prompt.segmentDurations.append(d);
                    }
                }
                if (const QJsonValue v = object.value(QStringLiteral("post_data")); v.isString()) {
                    prompt.postData = v.toString();
                }
                if (const QJsonValue v = object.value(QStringLiteral("post_content_type"));
                    v.isString()) {
                    prompt.postContentType = v.toString();
                }
                if (const QJsonValue v = object.value(QStringLiteral("prior_post_data"));
                    v.isString()) {
                    prompt.priorPostData = v.toString();
                }
                if (const QJsonValue v = object.value(QStringLiteral("prior_post_content_type"));
                    v.isString()) {
                    prompt.priorPostContentType = v.toString();
                }
                prompt.extensionVersion =
                    object.value(QStringLiteral("extension_version")).toString();
                prompt.extensionOk =
                    object.value(QStringLiteral("extension_ok")).toBool(true);
                emit promptReceived(prompt);
                received = true;
            }
        }

        if (received) {
            // One nudge can stand for a burst (P-23): pull again at once, so N captures open N
            // dialogs instead of each waiting for another announcement. The empty answer ends it.
            m_promptQueued = false;
            popPrompt();
        } else if (m_promptQueued) {
            m_promptQueued = false;
            // The nudge that arrived while this pop was out: the queue changed again.
            popPrompt();
        }
    });
}

bool HostClient::isRoutinePoll(const QString &actionType)
{
    return isPollingAction(actionType);
}

bool HostClient::shutdownHost(int timeoutMs)
{
    if (!m_authenticated || m_socket->state() != QLocalSocket::ConnectedState) {
        return false;
    }

    // Set before the request goes out: the daemon stops within milliseconds of reading it, and the
    // disconnect that follows must not be read as "reconnect, or start another one" (ADR-0023).
    m_stopping = true;

    QJsonObject action;
    action.insert(QStringLiteral("type"), QStringLiteral("shutdown"));
    sendRequest(action, [this](const QJsonObject &) { emit shutdownAcknowledged(); });

    // The answer is the proof the request left this process. The daemon stops whether or not it
    // arrives — it is written before the daemon begins to stop — so a timeout is not a failure to
    // report, it just means leaving without having seen the reply. The nested loop is also what
    // flushes the frame.
    QEventLoop loop;
    QTimer timeout;
    timeout.setSingleShot(true);
    connect(&timeout, &QTimer::timeout, &loop, &QEventLoop::quit);
    connect(this, &HostClient::shutdownAcknowledged, &loop, &QEventLoop::quit);
    timeout.start(timeoutMs);
    loop.exec();

    m_socket->flush();
    if (m_socket->state() != QLocalSocket::UnconnectedState) {
        m_socket->disconnectFromServer();
    }
    return true;
}

void HostClient::sendJobAction(const QJsonObject &action, const QString &failure)
{
    if (!m_authenticated) {
        emit statusMessage(tr("Not connected to anchor-host."));
        return;
    }

    sendRequest(action, [this, failure](const QJsonObject &response) {
        if (response.value(QStringLiteral("status")).toString() != QStringLiteral("ok")) {
            emit errorOccurred(response.value(QStringLiteral("error")).toString(failure));
        }
        // The settled state arrives as a feed frame (or the fallback poll), so no refresh here.
    });
}
