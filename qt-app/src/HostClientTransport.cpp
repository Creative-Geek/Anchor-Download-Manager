#include "HostClient.h"

#include "HostPaths.h"
#include "Log.h"

#include <QDir>
#include <QFile>
#include <QJsonDocument>
#include <QJsonParseError>

#include <utility>

namespace {

/// How many times the bootstrap starts `anchor-host` before it stops and says so. The host
/// binds its pipe immediately, so a few tries cover a slow first start; more than that means
/// the host is up without listening (or is not the build this GUI expects).
constexpr int kMaxSpawnAttempts = 5;

QJsonObject errorResponse(const QString &message)
{
    QJsonObject response;
    response.insert(QStringLiteral("status"), QStringLiteral("error"));
    response.insert(QStringLiteral("error"), message);
    return response;
}

} // namespace

void HostClient::tryConnect()
{
    if (m_socket->state() != QLocalSocket::UnconnectedState) {
        return;
    }

    const QString token = readToken();
    if (token.isEmpty()) {
        // The host creates the token before listening. Keep spawning on a cooldown while
        // the first start is in progress.
        qWarning().noquote() << "no auth token yet at" << HostPaths::tokenPath();
        spawnHostIfNeeded();
        scheduleRetry(250);
        return;
    }

    m_socket->connectToServer(HostPaths::serverName());
}

void HostClient::onConnected()
{
    m_buffer.clear();
    sendHello();
}

void HostClient::sendHello()
{
    const QString token = readToken();
    if (token.isEmpty()) {
        emit statusMessage(tr("anchor-host has not created its token yet."));
        m_socket->disconnectFromServer();
        scheduleRetry(300);
        return;
    }

    QJsonObject hello;
    hello.insert(QStringLiteral("type"), QStringLiteral("hello"));
    hello.insert(QStringLiteral("token"), token);
    hello.insert(QStringLiteral("client_version"), QStringLiteral("anchor-qt"));

    sendRequest(hello, [this](const QJsonObject &response) {
        if (response.value(QStringLiteral("status")).toString() != QStringLiteral("ok")) {
            emit errorOccurred(response.value(QStringLiteral("error"))
                                   .toString(tr("The host rejected the hello.")));
            m_socket->disconnectFromServer();
            return;
        }

        m_authenticated = true;
        m_spawnAttempts = 0;
        m_spawnCooldown.invalidate();
        qInfo().noquote() << "authenticated with anchor-host as anchor-qt";
        emit connected();
        emit statusMessage(tr("Connected to anchor-host."));
        // The first paint, then the feed: from here changes arrive as pushes (or, on a host
        // without the feed, the fallback poll takes over).
        refreshJobs();
        subscribeToFeed();
    });
}

void HostClient::sendRequest(const QJsonObject &action,
                             std::function<void(const QJsonObject &)> onDone)
{
    if (m_socket->state() != QLocalSocket::ConnectedState) {
        if (onDone) {
            onDone(errorResponse(tr("Not connected to anchor-host.")));
        }
        return;
    }

    const QString id = QString::number(m_nextId++);
    const QString type = action.value(QStringLiteral("type")).toString();
    QJsonObject request;
    request.insert(QStringLiteral("v"), 1);
    request.insert(QStringLiteral("id"), id);
    request.insert(QStringLiteral("action"), action);

    PendingRequest pending;
    pending.onDone = onDone;
    pending.type = type;
    pending.sent.start();
    pending.announced = !isRoutinePoll(type);
    m_pending.insert(id, pending);
    m_slowRequestTimer.start();

    // A request whose answer is news is logged on the way out and on the way back, so a request
    // with no matching reply stays visible. The polls are not: they answer several times a second
    // and they are only named when one stops answering (P-27). The URL, when the action has one,
    // goes in with its query stripped (never the token, cookies or headers).
    if (pending.announced) {
        const QString rawUrl = action.value(QStringLiteral("url"))
                                   .toString(action.value(QStringLiteral("new_url")).toString());
        const QString detail = Log::redactUrl(rawUrl);
        qInfo().noquote() << "->" << type << "id" << id << detail;
    }

    const QByteArray frame = QJsonDocument(request).toJson(QJsonDocument::Compact) + '\n';
    if (m_socket->write(frame) != frame.size()) {
        m_pending.remove(id);
        emit errorOccurred(tr("Could not write to anchor-host."));
        if (onDone) {
            onDone(errorResponse(tr("Could not write to anchor-host.")));
        }
    }
}

void HostClient::handleResponse(const QJsonObject &response)
{
    const QString id = response.value(QStringLiteral("id")).toString();
    const QString status = response.value(QStringLiteral("status")).toString();
    const auto it = m_pending.find(id);
    if (it == m_pending.end()) {
        qWarning().noquote() << "<- id" << id << "arrived with no request waiting";
        return;
    }
    const PendingRequest request = it.value();
    m_pending.erase(it);

    if (status == QStringLiteral("ok")) {
        const qint64 elapsed = request.sent.elapsed();
        if (request.announced) {
            qInfo().noquote() << "<- ok id" << id;
        } else if (elapsed >= kStallThresholdMs / 2) {
            // A poll that took real time is news either way: the connection is moving again after
            // a stall the watchdog named, or it is slow enough to explain a later gap.
            qInfo().noquote() << "<- ok id" << id << "after" << elapsed << "ms";
        }
    } else {
        qWarning().noquote() << "<-" << (status.isEmpty() ? QStringLiteral("error") : status)
                             << "id" << id << request.type
                             << Log::redactText(response.value(QStringLiteral("error")).toString());
    }

    if (request.onDone) {
        request.onDone(response);
    }
}

void HostClient::onReadyRead()
{
    m_buffer.append(m_socket->readAll());
    for (;;) {
        const qsizetype newline = m_buffer.indexOf('\n');
        if (newline < 0) {
            break;
        }
        const QByteArray line = m_buffer.left(newline).trimmed();
        m_buffer.remove(0, newline + 1);
        if (line.isEmpty()) {
            continue;
        }

        QJsonParseError parseError{};
        const QJsonDocument document = QJsonDocument::fromJson(line, &parseError);
        if (parseError.error != QJsonParseError::NoError || !document.isObject()) {
            emit statusMessage(tr("Ignored a malformed response from anchor-host."));
            continue;
        }

        // Two kinds of line arrive on a subscribed connection, both dispatched with one hop (P-21):
        // a response (`id` + `status`) and a pushed event (an `event` name, no id, docs/protocol.md
        // 2.15). Handing the parsed object to the event loop instead of running it here is what
        // keeps a reply's nested loop (the add dialog) from stranding the lines behind it.
        const QJsonObject object = document.object();
        const bool isEvent = object.contains(QStringLiteral("event"));
        QMetaObject::invokeMethod(
            this,
            [this, object, isEvent] {
                if (isEvent) {
                    handleEvent(object);
                } else {
                    handleResponse(object);
                }
            },
            Qt::QueuedConnection);
    }
}

void HostClient::onSocketError(QLocalSocket::LocalSocketError socketError)
{
    qWarning().noquote() << "socket error" << static_cast<int>(socketError)
                         << (m_authenticated ? "(authenticated)" : "(not authenticated yet)");

    if (socketError == QLocalSocket::PeerClosedError) {
        scheduleRetry(500);
        return;
    }

    if (!m_authenticated) {
        spawnHostIfNeeded();
        scheduleRetry(300);
        return;
    }

    emit statusMessage(tr("Lost the anchor-host connection; reconnecting."));
    scheduleRetry(1000);
}

void HostClient::onDisconnected()
{
    const bool hadConnection = m_authenticated;
    m_authenticated = false;
    m_subscribed = false;
    m_pollTimer.stop();
    m_requestTimer.stop();
    m_slowRequestTimer.stop();
    m_jobRequestInFlight = false;
    m_promptInFlight = false;
    m_promptQueued = false;
    m_pending.clear();
    m_buffer.clear();

    qInfo().noquote() << "disconnected from anchor-host; retrying";
    if (hadConnection) {
        emit disconnected();
    }
    scheduleRetry(500);
}

void HostClient::onRetryTimeout()
{
    tryConnect();
}

void HostClient::onPollTimeout()
{
    refreshJobs();
}

void HostClient::scheduleRetry(int delayMs)
{
    // The daemon going away because the window's Exit asked it to is the expected end, not a
    // connection to re-establish (ADR-0023).
    if (m_stopping) {
        return;
    }
    if (!m_retryTimer.isActive()) {
        m_retryTimer.start(delayMs);
    }
}

void HostClient::spawnHostIfNeeded()
{
    if (m_stopping) {
        return;
    }

    // A host that starts but cannot bind its pipe answers no connection, which used to mean
    // "start another host" on every failed connect: dozens of processes, none listening. The
    // bootstrap tries a few times and then reports it, so the window keeps retrying to connect
    // (which recovers on its own once a host really is listening) without launching anything.
    if (m_spawnAttempts >= kMaxSpawnAttempts) {
        return;
    }

    if (m_spawnCooldown.isValid() && m_spawnCooldown.elapsed() < 5000) {
        return;
    }

    QString error;
    // The returned process object is the lifeline (ADR-0024): keep it alive for as long as the
    // host is meant to run, and never close or write its stdin channel.
    QProcess *started = HostPaths::spawnHost(&error);
    if (!started) {
        m_spawnAttempts = kMaxSpawnAttempts;
        qWarning().noquote() << "could not start anchor-host:" << error;
        emit errorOccurred(error);
        return;
    }
    if (started != m_hostProcess) {
        if (m_hostProcess) {
            m_hostProcess->deleteLater();
        }
        m_hostProcess = started;
        m_hostProcess->setParent(this);
        connect(m_hostProcess, &QProcess::errorOccurred, this, [this](QProcess::ProcessError) {
            qWarning().noquote() << "anchor-host" << HostPaths::hostExecutable()
                                 << "failed to start:" << m_hostProcess->errorString();
        });
        connect(m_hostProcess, &QProcess::finished, this,
                [this](int exitCode, QProcess::ExitStatus) {
                    // A host this window started has ended: the app is closing (Exit sent
                    // `shutdown`), or it saw the lifeline close, or it stopped on its own. The
                    // reconnect logic decides what happens next; this line is how the log shows
                    // which of those it was.
                    qInfo().noquote() << "anchor-host exited with code" << exitCode;
                });
    }

    m_spawnCooldown.start();
    ++m_spawnAttempts;
    qInfo().noquote() << "started anchor-host" << HostPaths::hostExecutable()
                      << "(attempt" << m_spawnAttempts << ")";

    if (m_spawnAttempts >= kMaxSpawnAttempts) {
        emit errorOccurred(tr("anchor-host was started %1 times but is not listening on the "
                              "IPC pipe \"%2\"; giving up. Check ANCHOR_IPC and that \"%3\" is "
                              "the host build this GUI expects.")
                               .arg(QString::number(kMaxSpawnAttempts), HostPaths::serverName(),
                                    QDir::toNativeSeparators(HostPaths::hostExecutable())));
    }
}

QString HostClient::readToken() const
{
    QFile file(HostPaths::tokenPath());
    if (!file.open(QIODevice::ReadOnly | QIODevice::Text)) {
        return {};
    }
    return QString::fromUtf8(file.readAll()).trimmed();
}
