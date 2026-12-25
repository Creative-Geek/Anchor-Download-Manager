#pragma once

#include "AddTypes.h"
#include "JobSummary.h"
#include "UpdateManifest.h"

#include <QHash>
#include <QJsonObject>
#include <QList>
#include <QMainWindow>
#include <QSet>
#include <QStringList>
#include <QVector>

#include <functional>
#include <optional>

class DownloadFileInfoDialog;
class DownloadWindow;
class HostClient;
class JobTableModel;
class QAction;
class QCloseEvent;
class QEvent;
class QLabel;
class QMessageBox;
class QModelIndex;
class QPoint;
class QProgressDialog;
class QScreen;
class QSystemTrayIcon;
class QTableView;
class QTreeWidget;
class RefreshWaitDialog;
class TaskbarProgress;
class Updater;

class MainWindow : public QMainWindow {
    Q_OBJECT
public:
    explicit MainWindow(HostClient *client, QWidget *parent = nullptr);

    /// True when this process was started by the bridge for a browser handoff
    /// (`--from-handoff`): it comes up with its tray icon and no main window, and the add dialog
    /// is what appears (P-28). A launch by the user passes nothing and opens the main window.
    static bool startedFromHandoff(const QStringList &arguments);

    /// False when the desktop has no system tray: a handoff start would then have no way back to
    /// a window, so `main` opens the main window instead.
    bool haveTray() const { return m_tray != nullptr; }

    /// True when a frame must announce this job's failure in a modal box before its progress
    /// window closes: a transition into the failed state, not a second frame of the same failure and
    /// not an expired link, which has its own prompt.
    static bool failureAlertWarranted(const JobSummary *previous, const JobSummary &job);

    /// The body of the "download from the beginning?" prompt, chosen by `restart_reason`: the
    /// resume-unsupported wording or the changed-file wording.
    static QString restartFromZeroText(const JobSummary &job);

    /// Closes and releases the update progress dialog when the download finishes successfully,
    /// taking the member through a reference so it is null afterwards. Closing a QProgressDialog
    /// emits `canceled()` synchronously, so its handler is detached first: a completed download
    /// must never run the cancel path, and the dialog must never be used after it is closed.
    static void releaseFinishedUpdateProgress(QProgressDialog *&dialog, QObject *context);

    void showFromTray();

protected:
    void closeEvent(QCloseEvent *event) override;
    void changeEvent(QEvent *event) override;
    bool eventFilter(QObject *watched, QEvent *event) override;

private slots:
    void onJobsUpdated(const QVector<JobSummary> &jobs);
    void onConnected();
    void onDisconnected();
    void onStatusMessage(const QString &message);
    void onError(const QString &message);
    void onSidebarSelectionChanged();
    void onRowActivated(const QModelIndex &index);
    void onHeaderClicked(int column);
    void onSelectionChanged();
    void onPromptReceived(const DownloadPrompt &prompt);
    void onPromptAvailable();
    void onSettingsReceived(const QJsonObject &settings);
    void addUrl();
    void openSettings();
    void showTableContextMenu(const QPoint &pos);
    void pauseSelected();
    void stopAll();
    void resumeSelected();
    void removeSelected();
    void refreshSelectedAddress();
    void checkForUpdates();
    void exportLogs();
    void onUpdateAvailable(const UpdateManifest &manifest, bool required, bool manual);
    void onUpdateCheckFailed(const QString &message);
    void onUpToDate();
    void onDownloadProgress(qint64 received, qint64 total);
    void onUpdateReady(const QString &installerPath);
    void onUpdateDownloadFailed(const QString &message);
    void onAbout();

private:
    void createActions();
    void createMenus();
    void createToolBar();
    void createCentralWidget();
    void createStatusBar();
    void createTray();
    /// Left click on the status-bar speed-limit chip: on with the last value (or the Settings
    /// default), off by writing zero. Needs a complete settings record, so a click before the
    /// first reply only asks for one.
    void toggleGlobalSpeedLimit();
    /// The global cap in the host's last settings reply, in bytes per second (0 = none).
    qint64 globalSpeedLimit() const;
    void updateSidebarIcons();
    void refreshIcons();
    void applyMenuStyle();
    void applyStatusBarStyle();
    void restoreSelection(const QStringList &jobIds);
    QStringList selectedJobIds() const;
    QVector<JobSummary> selectedJobs() const;
    void updateActions();
    void openJob(const JobSummary &job);
    void openJobFolder(const JobSummary &job);
    void showUpdateDialog(const UpdateManifest &manifest, bool required);
    void installUpdate(const QString &installerPath);
    int unfinishedDownloadCount() const;
    void openProperties(const JobSummary &job);
    /// "Refresh download address" flow: concurrency guard, confirmation prompt, browser launch,
    /// and the modeless waiting window.
    void startAddressRefresh(const JobSummary &job);
    /// Transition into a source result: close the download window, show the expired-link box, and
    /// on OK open the captured page and enter the refresh waiting state.
    void showExpiredRefreshError(const JobSummary &job);
    /// Opens the captured page and the modeless "Waiting for new data" window for `job`.
    void beginRefreshWait(const JobSummary &job, const QString &target);
    void stopAddressRefresh();
    /// Pastes a new address by hand instead of going through the browser.
    void pasteRefreshAddress(const JobSummary &job);
    void applyRefresh(const QString &jobId, const QString &url, const QJsonObject &headers,
                      const QString &cookies);
    /// True when a browser handoff was consumed as the new address of the waiting download.
    bool tryRefreshFromPrompt(const DownloadPrompt &prompt);
    void promptRefreshForExpired(const QVector<JobSummary> &previous,
                                 const QVector<JobSummary> &jobs);
    /// "Download from the beginning?" prompt shown when a resume reply returns the whole file; Yes
    /// sends `restart_job`, No leaves the job paused.
    void promptRestartFromZero(const QVector<JobSummary> &jobs);
    /// Informational notice shown once per job after a seam mismatch collapsed the download to one
    /// connection. It asks nothing; partial bytes are kept.
    void promptNotices(const QVector<JobSummary> &jobs);
    /// Queues failures introduced in this frame (announce each failure reason once, then close the
    /// progress window) and drops bookkeeping for jobs that left the list.
    void detectFailures(const QVector<JobSummary> &previous, const QVector<JobSummary> &jobs);
    /// Pops the next queued failure box, unless a dialog already owns the screen; called once the
    /// frame has been handled, and again from the frame that comes after that dialog closes.
    void showNextFailureAlert();
    /// The screen the user is looking at when a dialog pops on its own: the main window's while it
    /// is on screen, and otherwise — when minimized or in the tray — the cursor's screen.
    QScreen *screenForNewWindow() const;
    /// Shows an alert box raised by a poll or handoff and returns `exec()`'s result. Centers it
    /// on the active screen when the main window is hidden and brings it in front of the browser
    /// while staying a normal owned QMessageBox (no taskbar button, not always-on-top).
    int raiseAlertBox(QMessageBox &box);
    const JobSummary *findJob(const QString &jobId) const;
    /// Checks the download list for an existing address match before opening the File Info dialog.
    /// The key is the handoff's resolved address when the browser reported one (ADR-0145).
    /// Returns true when the duplicate dialog took over the flow; `onAdd` receives the name,
    /// folder, remembered size and pre-chosen exists policy for numbered/overwrite continuation.
    using DuplicateAdd = std::function<void(const QString &fileName, const QString &destDir,
                                            std::optional<qint64> prefillSize,
                                            const QString &policy)>;
    bool handleDuplicateUrl(const QString &url, const QString &finalUrl, const DuplicateAdd &onAdd);
    /// P-29: a capture for a URL whose Add dialog is still open asks the numbered-copy question
    /// over that dialog instead of opening a second one silently. Returns true when it handled the
    /// prompt (including Skip).
    bool handleDuplicateOpenDialog(const DownloadPrompt &prompt);
    void showPromptAddDialog(const DownloadPrompt &prompt, const QString &fileName,
                             const QString &destDir, const QString &policy);
    void showDownloadFileInfo(const QString &url, const QJsonObject &headers,
                              const QString &cookies, const QString &fileName,
                              const QString &destDir, const QString &originPage = {},
                              bool fromBrowser = false, const QString &finalUrl = {},
                              std::optional<qint64> prefillSize = std::nullopt,
                              const QString &preResolvedPolicy = {},
                              const QStringList &segmentUrls = {},
                              const QList<double> &segmentDurations = {},
                              std::optional<QString> postData = std::nullopt,
                              std::optional<QString> postContentType = std::nullopt,
                              std::optional<QString> priorPostData = std::nullopt,
                              std::optional<QString> priorPostContentType = std::nullopt);
    /// Applies an add dialog's outcome once it has closed, then lets it go. Called from the
    /// dialog's `finished` signal, so a burst of dialogs can be open at the same time (P-23).
    void handleAddDialogFinished(DownloadFileInfoDialog *dialog, int result);    /// Closes every open File Info dialog silently on Exit or session teardown, since none holds
    /// committed transfer state on disk.
    void closeAllAddDialogs();
    void showCompletedDownload(const QString &jobId, const QString &filePath);
    bool selectJobRow(const QString &jobId);
    void openDownloadWindow(const JobSummary &job);
    void closeDownloadWindow(const QString &jobId);
    void updateDownloadWindows(const QVector<JobSummary> &jobs);
    /// Gives every open add dialog the live total of its dialog-time job, so a size the transfer
    /// learns after the add reply replaces `(unknown)` (P-37).
    void updateAddDialogSizes(const QVector<JobSummary> &jobs);
    void trackCompletions(const QVector<JobSummary> &jobs);
    /// True while the job belongs to an open File Info dialog; suppress raising the completion
    /// dialog over the open File Info dialog until Start is clicked.
    bool completionBelongsToOpenAddDialog(const QString &jobId) const;
    bool shouldShowCompleteDialog(const JobSummary &job) const;
    void showDownloadCompleteDialog(const JobSummary &job);
    QPoint nextDownloadWindowPos();
    void closeAllDownloadWindows();
    /// The window's Exit (File → Exit, tray → Exit): ask when a transfer is in flight, then stop
    /// the daemon and quit. One function, so the two menus cannot drift (ADR-0023).
    void exitApp();
    bool hasActiveDownloads() const;
    bool confirmExitWhileDownloading();
    bool confirmRemove(const QVector<JobSummary> &jobs, bool *deleteFiles);
    void restoreTableState();
    void saveTableState() const;

    HostClient *m_client;
    JobTableModel *m_model;
    /// The host's last complete `settings` reply. The Add dialog reads its `default_download_dir`
    /// as the root it opens at and edits this object when "Remember this path" is checked, so the
    /// single default folder remains owned by the host (ADR-0022).
    QJsonObject m_hostSettings;
    QTreeWidget *m_sidebar = nullptr;
    QTableView *m_table = nullptr;
    QLabel *m_countLabel = nullptr;
    QLabel *m_speedLimitLabel = nullptr;
    QLabel *m_connectionLabel = nullptr;
    QSystemTrayIcon *m_tray = nullptr;
    TaskbarProgress *m_taskbar = nullptr;
    QAction *m_addAction = nullptr;
    QAction *m_pauseAction = nullptr;
    QAction *m_stopAllAction = nullptr;
    QAction *m_resumeAction = nullptr;
    QAction *m_removeAction = nullptr;
    QAction *m_refreshAction = nullptr;
    QAction *m_settingsAction = nullptr;
    Updater *m_updater = nullptr;
    QProgressDialog *m_updateProgress = nullptr;
    std::optional<UpdateManifest> m_pendingUpdate;
    bool m_pendingUpdateRequired = false;
    bool m_updateDialogOpen = false;
    bool m_extensionWarningShown = false;
    bool m_quitting = false;
    bool m_trayNoticeShown = false;
    /// The debug decision is a launch decision (ADR-0013), so only this run's first settings
    /// answer acts on it.
    bool m_debugDecisionApplied = false;
    /// The last nonzero global cap seen this run, so turning the chip off and on restores the
    /// user's value instead of the 2 MB/s default.
    qint64 m_lastGlobalLimit = 0;
    /// Whether the host's last settings answer had the global cap on; drives the chip's red.
    bool m_speedLimitOn = false;
    /// Every open File Info dialog, oldest first. They are unowned desktop windows, so hiding the
    /// main window leaves them visible, and each new one shifts its immediate predecessor up.
    QList<DownloadFileInfoDialog *> m_addDialogs;
    int m_cascadeIndex = 0;
    QHash<QString, DownloadWindow *> m_downloadWindows;
    /// Late server-name questions already answered, keyed `"<job id>\n<server name>"`, so a
    /// reopened download window does not ask the same question again.
    QSet<QString> m_lateNameHandled;
    // Per-job "Show download complete dialog" choice read from the download window before it
    // closes, and the IDs already announced so a feed frame never opens two completion dialogs.
    QHash<QString, bool> m_showCompleteForJob;
    QSet<QString> m_completedNotified;
    bool m_completionBaselineSeen = false;
    /// Single active download waiting for a refreshed address, its dialog, and expired job IDs
    /// already prompted so the feed never asks twice.
    QString m_refreshWaitingJobId;
    RefreshWaitDialog *m_refreshWaitDialog = nullptr;
    QSet<QString> m_expiryPrompted;
    bool m_refreshPromptOpen = false;
    /// The NeedsRestart jobs already asked, so a frame cannot ask twice.
    QSet<QString> m_restartPrompted;
    /// Jobs whose single-stream notice was already shown, so a frame cannot repeat it.
    QSet<QString> m_noticePrompted;
    /// Failures waiting for their alert box, already-announced IDs, and pre-existing failed rows
    /// loaded at startup (only failures seen during the current run are announced).
    QStringList m_pendingFailureAlerts;
    QSet<QString> m_failureAlerted;
    bool m_failureAlertOpen = false;
    bool m_failureBaselineSeen = false;
};
