#pragma once

#include "AddTypes.h"
#include "JobSummary.h"

#include <QByteArray>
#include <QElapsedTimer>
#include <QHash>
#include <QJsonObject>
#include <QLocalSocket>
#include <QObject>
#include <QProcess>
#include <QSet>
#include <QTimer>

#include <functional>

/// How long a request may stay unanswered before the log names it (P-27). The same 2.5 s the
/// `list_jobs` timer has used since P-20: past that the connection is not slow, it is wedged.
/// Both halves of the stall rule read it: a sent-but-unanswered request in full
/// (HostClient.cpp), a reply waiting inside another request's batch at half
/// (HostClientTransport.cpp).
inline constexpr qint64 kStallThresholdMs = 2500;

/// The Qt client's single connection to anchor-host.
///
/// One connection serves every window. The host pushes changes to connections that ask with
/// `subscribe` (docs/protocol.md 2.15), so the window no longer polls: the feed's whole-list
/// `jobs_changed` frames arrive with the job's own progress (every 256 KiB written, ADR-0032),
/// per command, and on a ~300 ms liveness tick while a job can still move (the clock the stall
/// rule reads). The 300 ms `list_jobs` timer is kept only as the fallback for a host built before
/// the feed existed. Connection bootstrap follows the host's first-run order: spawn the host if the
/// token or pipe is absent, wait for `auth_token`, then send `hello` as `anchor-qt`.
class HostClient : public QObject {
    Q_OBJECT
public:
    explicit HostClient(QObject *parent = nullptr);

    /// Answers travel back to the request that asked (P-23): several add dialogs can be open at
    /// once, probing and checking different URLs, and no dialog may act on another's answer.
    /// `error` is empty on success.
    using ProbeAnswer = std::function<void(const ProbeResult &)>;
    using TargetAnswer = std::function<void(const TargetCheck &, const QString &error)>;
    using JobAnswer = std::function<void(const QString &jobId, const QString &error)>;
    /// `add_job`'s answer carries the row the engine just created, so a dialog that creates its
    /// job on open (P-37) can show the name and size without another round trip.
    using AddAnswer =
        std::function<void(const QString &jobId, const QJsonObject &job, const QString &error)>;

    void start();
    void refreshJobs();
    void pauseAll();
    /// Kept for protocol compatibility (`resume_all`); not wired to UI actions because there is
    /// no Resume All command.
    void resumeAll();
    void pauseJob(const QString &jobId);
    void cancelJob(const QString &jobId);
    void resumeJob(const QString &jobId, JobAnswer onDone = {});
    /// Answers the server's "download from the beginning?" question for a `NeedsRestart` job.
    /// `restart` true resets the plan; false leaves the job paused with its bytes.
    void restartJob(const QString &jobId, bool restart, JobAnswer onDone = {});
    void removeJob(const QString &jobId, bool deleteFile);
    void refreshJob(const QString &jobId, const QString &newUrl,
                    const QJsonObject &headers = {}, const QString &cookies = {},
                    JobAnswer onDone = {});
    /// The runtime per-download throttle (`set_job_speed_limit`, ADR-0015); `0` clears it.
    void setJobSpeedLimit(const QString &jobId, qint64 bytesPerSecond);
    void probe(const QString &url, const QJsonObject &headers, const QString &cookies,
               ProbeAnswer onDone, const std::optional<QString> &postData = std::nullopt,
               const std::optional<QString> &postContentType = std::nullopt);
    /// The dialog's own job may be named so the answer says how much of its declared length is
    /// still to be written into the destination (ADR-0097).
    void checkTarget(const QString &destDir, const QString &fileName, TargetAnswer onDone,
                     const QString &jobId = {});
    void addJob(const AddRequest &request, AddAnswer onDone);
    /// Applies the file-info dialog's choices to the job it created at open (P-37).
    void adoptJob(const QString &jobId, const QString &destDir, const QString &fileName,
                  bool paused, JobAnswer onDone = {});
    /// One job's row, for a dialog that needs the size the transfer reported after the add.
    using JobDetailAnswer = std::function<void(const QJsonObject &job, const QString &error)>;
    void getJob(const QString &jobId, JobDetailAnswer onDone);
    void popPrompt();

    /// Host-owned settings (`get_settings` / `set_settings`, ADR-0013). The answer to either
    /// arrives as `settingsReceived` with the effective values after clamping.
    void getSettings();
    void setSettings(const QJsonObject &settings);

    /// Waits up to `timeoutMs` for the first settings answer, running the event loop while it does
    /// (ADR-0013 reads `debug_mode` before the window opens, so the console and the log file exist
    /// from the first line). False when no answer arrived in time.
    bool waitForSettings(int timeoutMs);

    /// Asks the daemon to stop and waits up to `timeoutMs` for its answer (ADR-0023).
    ///
    /// The window's Exit is the whole application leaving and the daemon is part of the
    /// application, so Exit sends this and the daemon goes with it; nothing downloads on with no
    /// window on screen to stop or watch it. Closing the window to the tray does not send it —
    /// downloads continue there.
    ///
    /// True when the request was sent. A timeout still counts: the daemon stops whether or not its
    /// answer came back, and the caller leaves either way. False when there was nothing to ask
    /// (not connected), which is not a reason to hold the exit up.
    bool shutdownHost(int timeoutMs = 1000);

    bool isConnected() const { return m_authenticated; }

    /// Routine polls whose request line and answer line are a heartbeat rather than news: the
    /// explicit `list_jobs` refresh and the handoff `pop_prompt` (P-27). The log leaves them out
    /// while they answer promptly, and still names one that goes unanswered — the shape P-21 is
    /// read from.
    static bool isRoutinePoll(const QString &actionType);
    /// `debug_mode` from the last settings answer; false until one arrives.
    bool debugMode() const;
    /// True while a `pop_prompt` is still waiting for its answer. A nudge that arrives in the
    /// meantime is remembered, and the pop repeats once this one lands, so a handoff is never
    /// stranded by the overlap. An empty queue answers with no prompt object and is not an event
    /// (P-25).
    bool promptInFlight() const { return m_promptInFlight; }

signals:
    void connected();
    void disconnected();
    void jobsUpdated(const QVector<JobSummary> &jobs);
    void statusMessage(const QString &message);
    void errorOccurred(const QString &message);
    void promptReceived(const DownloadPrompt &prompt);
    /// A browser handoff is waiting in the host's queue (`prompt_available`, docs/protocol.md
    /// 2.15). A nudge, not the prompt: the window answers it by calling `popPrompt`.
    void promptAvailable();
    void settingsReceived(const QJsonObject &settings);
    /// The daemon answered a `shutdown` request (ADR-0023). `shutdownHost` waits on it; the daemon
    /// stops with or without it, so nothing else acts on it.
    void shutdownAcknowledged();

private slots:
    void onConnected();
    void onDisconnected();
    void onReadyRead();
    void onSocketError(QLocalSocket::LocalSocketError socketError);
    void onRetryTimeout();
    void onPollTimeout();

private:
    void tryConnect();
    void sendHello();
    /// Asks this connection to receive change frames (docs/protocol.md 2.15). A host that
    /// refuses it (one built before the feed) starts the 300 ms `list_jobs` fallback instead.
    void subscribeToFeed();
    void handleEvent(const QJsonObject &event);
    void sendRequest(const QJsonObject &action,
                     std::function<void(const QJsonObject &)> onDone = {});
    void sendJobAction(const QJsonObject &action, const QString &failure);
    void handleResponse(const QJsonObject &response);
    void noteSettings(const QJsonObject &settings);
    void scheduleRetry(int delayMs);
    void spawnHostIfNeeded();
    QString readToken() const;

    QLocalSocket *m_socket;
    /// The pre-feed heartbeat, kept for one case only: a host that answers `subscribe` with an
    /// error (an older build). A host with the feed never starts it.
    QTimer m_pollTimer;
    QTimer m_retryTimer;
    QTimer m_requestTimer;
    /// Watches requests that are still unanswered, whatever their kind (P-27). One tick a second
    /// names a request that has been out long enough to be a wedge; the per-poll heartbeat that
    /// used to fill the log is gone, and this is what is left in its place.
    QTimer m_slowRequestTimer;
    QElapsedTimer m_spawnCooldown;
    QByteArray m_buffer;

    /// One request waiting for its answer. The action type and the send clock travel with it so
    /// the log can tell "still moving" from "wedged" without a line per poll.
    struct PendingRequest {
        std::function<void(const QJsonObject &)> onDone;
        QString type;
        QElapsedTimer sent;
        /// True when this request's own `->`/`<-` pair is worth logging (not a routine poll).
        bool announced = false;
        /// True once the slow-request watchdog has named it.
        bool warned = false;
    };
    /// The host process this window started, when it started one (ADR-0024). The pipe it holds as
    /// the child's stdin is the lifeline: nothing writes to it and nothing closes it while the host
    /// is meant to run. A host this window attached to (an isolated one, a leftover) is not here.
    QProcess *m_hostProcess = nullptr;
    QHash<QString, PendingRequest> m_pending;
    qint64 m_nextId = 1;
    /// Host processes started since the last successful hello. A connect failure must not
    /// mean "start another host" forever (see `spawnHostIfNeeded`).
    int m_spawnAttempts = 0;
    bool m_started = false;
    bool m_authenticated = false;
    /// True once this connection's `subscribe` was accepted: the feed is the update path.
    bool m_subscribed = false;
    bool m_jobRequestInFlight = false;
    bool m_promptInFlight = false;
    /// A `prompt_available` nudge that arrived while a `pop_prompt` was out; the pop repeats.
    bool m_promptQueued = false;
    /// Event names already reported as unknown, so a future host's new frames cannot flood the log.
    QSet<QString> m_unknownEvents;
    /// Set once the window's Exit has asked the daemon to stop: the daemon going away is then the
    /// expected end, not a connection to retry or a host to spawn again (ADR-0023).
    bool m_stopping = false;
    /// Set when the 300 ms poll stops being answered, so the log shows the stall and its end.
    bool m_jobRequestStalled = false;
    bool m_settingsReceived = false;
    QJsonObject m_settings;
};
