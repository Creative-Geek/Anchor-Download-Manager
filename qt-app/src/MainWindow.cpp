#include "MainWindow.h"

#include "AboutDialog.h"
#include "AddDialogFrame.h"
#include "AddUrlDialog.h"
#include "DownloadFileInfoDialog.h"
#include "DuplicateDialog.h"
#include "Foreground.h"
#include "HostClient.h"
#include "HostPaths.h"
#include "Icons.h"
#include "JobTableModel.h"
#include "Log.h"
#include "SettingsDialog.h"
#include "TaskbarProgress.h"
#include "UpdateDialog.h"
#include "Updater.h"

#include <QAbstractItemView>
#include <QCloseEvent>
#include <QContextMenuEvent>
#include <QCoreApplication>
#include <QDesktopServices>
#include <QDir>
#include <QEvent>
#include <QFile>
#include <QFileInfo>
#include <QKeyEvent>
#include <QLabel>
#include <QMessageBox>
#include <QMouseEvent>
#include <QPointer>
#include <QProcess>
#include <QProgressDialog>
#include <QPushButton>
#include <QScreen>
#include <QSettings>
#include <QStatusBar>
#include <QSystemTrayIcon>
#include <QTableView>
#include <QTimer>
#include <QTreeWidget>
#include <QUrl>
#include <QWindow>

#include <algorithm>

#if defined(Q_OS_WIN)
#define NOMINMAX
#include <windows.h>
#endif

namespace {

/// Full outer window rect including the Windows resize frame (`GetWindowRect`). On Windows Qt's
/// frame geometry is the DWM *visible* frame, which is about 8 px smaller than the outer rect.
QRect outerFrame(QWidget *window)
{
#if defined(Q_OS_WIN)
    RECT rect{};
    if (::GetWindowRect(reinterpret_cast<HWND>(window->winId()), &rect)) {
        return QRect(QPoint(rect.left, rect.top),
                     QSize(rect.right - rect.left, rect.bottom - rect.top));
    }
#endif
    if (QWindow *handle = window->windowHandle()) {
        return handle->frameGeometry();
    }
    return window->frameGeometry();
}

} // namespace

MainWindow::MainWindow(HostClient *client, QWidget *parent)
    : QMainWindow(parent)
    , m_client(client)
    , m_model(new JobTableModel(this))
{
    setWindowTitle(tr("Anchor Download Manager"));
    setWindowIcon(Icons::brandIcon());
    resize(1040, 620);

    m_taskbar = new TaskbarProgress(this);

    createActions();
    createMenus();
    createToolBar();
    createCentralWidget();
    createStatusBar();
    createTray();

    connect(m_client, &HostClient::jobsUpdated, this, &MainWindow::onJobsUpdated);
    connect(m_client, &HostClient::connected, this, &MainWindow::onConnected);
    connect(m_client, &HostClient::disconnected, this, &MainWindow::onDisconnected);
    connect(m_client, &HostClient::statusMessage, this, &MainWindow::onStatusMessage);
    connect(m_client, &HostClient::errorOccurred, this, &MainWindow::onError);
    connect(m_client, &HostClient::promptReceived, this, &MainWindow::onPromptReceived);
    connect(m_client, &HostClient::promptAvailable, this, &MainWindow::onPromptAvailable);
    connect(m_client, &HostClient::settingsReceived, this, &MainWindow::onSettingsReceived);

    // The updater is beta-only and client-local: it writes its own QSettings keys, never the
    // host's settings record. The check is scheduled after the window is up (Updater.cpp).
    m_updater = new Updater(this);
    connect(m_updater, &Updater::updateAvailable, this, &MainWindow::onUpdateAvailable);
    connect(m_updater, &Updater::upToDate, this, &MainWindow::onUpToDate);
    connect(m_updater, &Updater::checkFailed, this, &MainWindow::onUpdateCheckFailed);
    connect(m_updater, &Updater::downloadProgress, this, &MainWindow::onDownloadProgress);
    connect(m_updater, &Updater::installReady, this, &MainWindow::onUpdateReady);
    connect(m_updater, &Updater::downloadFailed, this, &MainWindow::onUpdateDownloadFailed);
    m_updater->setAutoCheck(
        QSettings(QStringLiteral("Anchor"), QStringLiteral("Anchor"))
            .value(QStringLiteral("update/autoCheck"), true)
            .toBool());

    // Column layout and sort widths/indicator below are first-run defaults before persisted
    // settings are loaded.
    connect(qApp, &QCoreApplication::aboutToQuit, this, &MainWindow::saveTableState);
    // On logoff or any quit that bypasses Exit, close open File Info dialogs silently.
    connect(qApp, &QCoreApplication::aboutToQuit, this, &MainWindow::closeAllAddDialogs);
}

bool MainWindow::startedFromHandoff(const QStringList &arguments)
{
    return arguments.contains(QStringLiteral("--from-handoff"));
}

void MainWindow::showFromTray()
{
    showNormal();
    raise();
    activateWindow();

    if (m_pendingUpdate) {
        const UpdateManifest manifest = *m_pendingUpdate;
        const bool required = m_pendingUpdateRequired;
        m_pendingUpdate.reset();
        m_pendingUpdateRequired = false;
        QTimer::singleShot(0, this, [this, manifest, required] {
            showUpdateDialog(manifest, required);
        });
    }
}

void MainWindow::closeEvent(QCloseEvent *event)
{
    if (!m_quitting && m_tray) {
        hide();
        event->ignore();
        if (!m_trayNoticeShown) {
            m_tray->showMessage(tr("Anchor is still running"),
                                tr("Downloads continue in the background. Use the tray "
                                   "icon to show the window or exit."),
                                QSystemTrayIcon::Information, 3500);
            m_trayNoticeShown = true;
        }
        return;
    }
    QMainWindow::closeEvent(event);
}

void MainWindow::changeEvent(QEvent *event)
{
    QMainWindow::changeEvent(event);
    if (event->type() == QEvent::PaletteChange
        || event->type() == QEvent::ApplicationPaletteChange) {
        refreshIcons();
    }
}

bool MainWindow::eventFilter(QObject *watched, QEvent *event)
{
    if (m_speedLimitLabel && watched == m_speedLimitLabel) {
        // Left click turns the global cap on or off; right click opens Settings where it is set.
        if (event->type() == QEvent::MouseButtonRelease) {
            auto *mouse = static_cast<QMouseEvent *>(event);
            if (mouse->button() == Qt::LeftButton) {
                toggleGlobalSpeedLimit();
                return true;
            }
        }
        if (event->type() == QEvent::ContextMenu) {
            SettingsDialog dialog(m_client, this, SettingsDialog::Tab::Connection);
            dialog.exec();
            return true;
        }
    }

    if (m_table && event->type() == QEvent::ContextMenu
        && (watched == m_table || watched == m_table->viewport())) {
        auto *menuEvent = static_cast<QContextMenuEvent *>(event);
        QPoint pos = menuEvent->pos();
        if (watched == m_table) {
            pos = m_table->viewport()->mapFrom(m_table, pos);
        }
        showTableContextMenu(pos);
        return true;
    }

    if (watched == m_table && event->type() == QEvent::KeyPress) {
        auto *key = static_cast<QKeyEvent *>(event);
        const bool activateKey = key->key() == Qt::Key_Return
            || key->key() == Qt::Key_Enter || key->key() == Qt::Key_Space;
        if (activateKey && !key->modifiers().testFlag(Qt::ControlModifier)) {
            const QModelIndex current = m_table->currentIndex();
            if (current.isValid()) {
                onRowActivated(current);
                return true;
            }
        }
    }
    return QMainWindow::eventFilter(watched, event);
}

void MainWindow::onJobsUpdated(const QVector<JobSummary> &jobs)
{
    const QStringList selection = selectedJobIds();
    const QVector<JobSummary> previous = m_model->allJobs();
    m_model->setJobs(jobs);
    restoreSelection(selection);
    updateActions();
    // Feed the download windows the model's rows, which carry the derived transfer rate and
    // per-range speeds (the host always sends speed 0).
    updateDownloadWindows(m_model->allJobs());
    // The main taskbar button shows aggregate progress across running downloads, while each
    // download window manages its own taskbar button (TaskbarProgress.cpp).
    m_taskbar->apply(TaskbarProgress::aggregateFor(jobs));
    updateAddDialogSizes(jobs);
    trackCompletions(jobs);
    promptRefreshForExpired(previous, jobs);
    promptRestartFromZero(jobs);
    promptNotices(jobs);
    detectFailures(previous, jobs);

    const int count = static_cast<int>(jobs.size());
    m_countLabel->setText(count == 1 ? tr("1 download") : tr("%1 downloads").arg(count));
}

void MainWindow::onConnected()
{
    m_connectionLabel->setText(tr("Host: connected"));
    updateActions();
    statusBar()->showMessage(tr("Connected to anchor-host."), 3000);
    // Keep the status-bar speed-limit chip in step with the host's settings (ADR-0013).
    m_client->getSettings();
}

void MainWindow::onDisconnected()
{
    m_connectionLabel->setText(tr("Host: disconnected"));
    updateActions();
}

void MainWindow::onStatusMessage(const QString &message)
{
    qInfo().noquote() << "status:" << message;
    statusBar()->showMessage(message, 5000);
}

void MainWindow::onError(const QString &message)
{
    qWarning().noquote() << "error:" << Log::redactText(message);
    statusBar()->showMessage(message, 8000);
}

void MainWindow::onSettingsReceived(const QJsonObject &settings)
{
    m_hostSettings = settings;

    // ADR-0013: `debug_mode` decides the console, and a change takes effect at the next launch,
    // so only this run's first answer is applied — ticking the box in Settings must not pop a
    // console while the window is up. The log file does not wait for this: it is always written.
    // A `SettingsDialog` reply still updates `m_hostSettings`, which is what the Add dialog reads.
    if (!m_debugDecisionApplied) {
        m_debugDecisionApplied = true;
        Log::setDebugEnabled(settings.value(QStringLiteral("debug_mode")).toBool(false));
        qInfo().noquote() << "debug output" << (Log::debugEnabled() ? "on" : "off")
                          << "for this launch";
    }

    const qint64 limit = static_cast<qint64>(
        settings.value(QStringLiteral("speed_limit_global")).toDouble(0.0));
    if (limit > 0) {
        m_lastGlobalLimit = limit;
        m_speedLimitLabel->setText(tr("Speed limit: %1 KB/s").arg(limit / 1024));
    } else {
        m_speedLimitLabel->setText(tr("Speed limit: none"));
    }
    // The chip's value is red while the global cap is on (owner, 2026-12-13). Its colour lives
    // in the status-bar stylesheet, so the whole bar is restyled rather than the one label.
    m_speedLimitOn = limit > 0;
    applyStatusBarStyle();
}

qint64 MainWindow::globalSpeedLimit() const
{
    return static_cast<qint64>(
        m_hostSettings.value(QStringLiteral("speed_limit_global")).toDouble(0.0));
}

void MainWindow::toggleGlobalSpeedLimit()
{
    // `set_settings` replaces the whole record, so a click before the first complete settings
    // reply only asks for one; defaults here could overwrite what the host holds.
    if (!m_hostSettings.contains(QStringLiteral("max_conns_per_file"))) {
        m_client->getSettings();
        return;
    }

    const qint64 current = globalSpeedLimit();
    qint64 next = 0;
    if (current > 0) {
        m_lastGlobalLimit = current;
        next = 0;
    } else {
        next = m_lastGlobalLimit > 0 ? m_lastGlobalLimit
                                     : SettingsDialog::kDefaultGlobalLimitBytes;
    }

    QJsonObject update = m_hostSettings;
    update.insert(QStringLiteral("speed_limit_global"), static_cast<double>(next));
    qInfo().noquote() << "speed-limit chip:" << (next > 0 ? "on" : "off")
                      << (next > 0 ? QStringLiteral("%1 KB/s").arg(next / 1024) : QString());
    m_client->setSettings(update);
}

void MainWindow::openSettings()
{
    SettingsDialog dialog(m_client, this);
    dialog.exec();
    if (m_updater) {
        m_updater->setAutoCheck(
            QSettings(QStringLiteral("Anchor"), QStringLiteral("Anchor"))
                .value(QStringLiteral("update/autoCheck"), true)
                .toBool());
    }
}

void MainWindow::checkForUpdates()
{
    if (!m_updater) {
        return;
    }
    statusBar()->showMessage(tr("Checking for updates..."), 3000);
    m_updater->check(true);
}

int MainWindow::unfinishedDownloadCount() const
{
    int count = 0;
    for (const JobSummary &job : m_model->allJobs()) {
        if (job.isUnfinished()) {
            ++count;
        }
    }
    return count;
}

void MainWindow::onUpdateAvailable(const UpdateManifest &manifest, bool required, bool manual)
{
    if (!manual && !isVisible() && m_tray) {
        m_pendingUpdate = manifest;
        m_pendingUpdateRequired = required;
        m_tray->showMessage(tr("Anchor update"),
                            tr("Version %1 is available. Open Anchor to install it.")
                                .arg(manifest.version));
        return;
    }
    showUpdateDialog(manifest, required);
}

void MainWindow::showUpdateDialog(const UpdateManifest &manifest, bool required)
{
    if (m_updateDialogOpen) {
        return;
    }
    m_updateDialogOpen = true;
    const bool accepted =
        UpdateDialog::ask(this, manifest, unfinishedDownloadCount(), required);
    m_updateDialogOpen = false;
    if (!accepted || !m_updater) {
        return;
    }

    m_updateProgress = new QProgressDialog(
        tr("Downloading Anchor %1...").arg(manifest.version), tr("Cancel"), 0, 100, this);
    m_updateProgress->setWindowTitle(tr("Anchor update"));
    m_updateProgress->setWindowModality(Qt::WindowModal);
    m_updateProgress->setMinimumDuration(0);
    m_updateProgress->setAutoClose(false);
    m_updateProgress->setAutoReset(false);
    m_updateProgress->setValue(0);
    connect(m_updateProgress, &QProgressDialog::canceled, this, [this] {
        // Null the member first: cancelDownload() can synchronously run the failure/ready path,
        // which reads this member, and it must never see a dialog that is about to be deleted.
        if (QProgressDialog *progress = m_updateProgress) {
            m_updateProgress = nullptr;
            if (m_updater) {
                m_updater->cancelDownload();
            }
            progress->deleteLater();
        }
    });
    m_updateProgress->show();
    m_updater->downloadAndInstall(manifest);
}

void MainWindow::onUpdateCheckFailed(const QString &message)
{
    QMessageBox::information(this, tr("Anchor update"), message);
}

void MainWindow::onUpToDate()
{
    QMessageBox::information(this, tr("Anchor update"),
                             tr("You are using the latest version of Anchor."));
}

void MainWindow::onDownloadProgress(qint64 received, qint64 total)
{
    if (!m_updateProgress) {
        return;
    }
    if (total > 0) {
        m_updateProgress->setMaximum(static_cast<int>(total));
        m_updateProgress->setValue(static_cast<int>(received));
    } else {
        m_updateProgress->setRange(0, 0);
    }
}

void MainWindow::releaseFinishedUpdateProgress(QProgressDialog *&dialog, QObject *context)
{
    QProgressDialog *progress = dialog;
    dialog = nullptr;
    if (!progress) {
        return;
    }
    // Everything below runs on the pointer taken above; the member is already null, so a signal
    // raised by close() - or a handler that runs re-entrantly - can never see a closing dialog.
    disconnect(progress, &QProgressDialog::canceled, context, nullptr);
    progress->close();
    progress->deleteLater();
}

void MainWindow::onUpdateReady(const QString &installerPath)
{
    // The download finished, so this is not a cancel: detach the cancel handler and release the
    // dialog before installing.
    releaseFinishedUpdateProgress(m_updateProgress, this);
    installUpdate(installerPath);
}

void MainWindow::installUpdate(const QString &installerPath)
{
    m_client->pauseAll();
    QMessageBox::information(
        this, tr("Anchor update"),
        tr("Anchor will close, install the update, and reopen. Unfinished downloads resume from "
           "their checkpoints."));
#if defined(Q_OS_WIN)
    QTimer::singleShot(1500, this, [this, installerPath] {
        const bool started =
            QProcess::startDetached(installerPath,
                                    {QStringLiteral("/SILENT"),
                                     QStringLiteral("/CLOSEAPPLICATIONS"),
                                     QStringLiteral("/NORESTART"),
                                     QStringLiteral("/RELAUNCH")});
        if (!started) {
            QMessageBox::critical(this, tr("Anchor update"),
                                  tr("The update could not be started. Download the latest "
                                     "version from the Anchor website."));
            return;
        }
        m_quitting = true;
        QCoreApplication::quit();
    });
#else
    // The Linux package is a tarball; prepare its installer while the window can still report
    // a failure, then hand the final replace-and-relaunch to a detached shell after this process
    // exits. The helper waits for this PID, so the host's lifeline and checkpoints close first.
    const QString updatesDir = QDir(HostPaths::dataDir()).filePath(QStringLiteral("updates"));
    if (!QDir().mkpath(updatesDir)) {
        QMessageBox::critical(this, tr("Anchor update"),
                              tr("The update could not be prepared. Download the latest "
                                 "version from the Anchor website."));
        return;
    }
    const QString stageDir = QDir(updatesDir).filePath(QStringLiteral("install-stage"));
    QDir(stageDir).removeRecursively();
    if (!QDir().mkpath(stageDir)) {
        QMessageBox::critical(this, tr("Anchor update"),
                              tr("The update could not be prepared. Download the latest "
                                 "version from the Anchor website."));
        return;
    }
    QProcess tar;
    tar.start(QStringLiteral("tar"), {QStringLiteral("-xzf"), installerPath,
                                      QStringLiteral("-C"), stageDir});
    if (!tar.waitForStarted(5000) || !tar.waitForFinished(60000)
        || tar.exitStatus() != QProcess::NormalExit || tar.exitCode() != 0) {
        tar.kill();
        tar.waitForFinished(1000);
        QMessageBox::critical(this, tr("Anchor update"),
                              tr("The update package could not be opened. Download the latest "
                                 "version from the Anchor website."));
        return;
    }
    QString installerDir;
    const QFileInfoList dirs =
        QDir(stageDir).entryInfoList(QDir::Dirs | QDir::NoDotAndDotDot, QDir::Name);
    for (const QFileInfo &dir : dirs) {
        if (QFileInfo::exists(QDir(dir.absoluteFilePath()).filePath(QStringLiteral("install.sh")))) {
            installerDir = dir.absoluteFilePath();
            break;
        }
    }
    if (installerDir.isEmpty()
        && QFileInfo::exists(QDir(stageDir).filePath(QStringLiteral("install.sh")))) {
        installerDir = stageDir;
    }
    if (installerDir.isEmpty()) {
        QMessageBox::critical(this, tr("Anchor update"),
                              tr("The update package is missing its installer. Download the "
                                 "latest version from the Anchor website."));
        return;
    }

    const QString scriptPath = QDir(updatesDir).filePath(QStringLiteral("anchor-linux-update.sh"));
    const QString logPath = QDir(updatesDir).filePath(QStringLiteral("linux-update.log"));
    QFile script(scriptPath);
    if (!script.open(QIODevice::WriteOnly | QIODevice::Truncate)) {
        QMessageBox::critical(this, tr("Anchor update"),
                              tr("The update could not be prepared. Download the latest "
                                 "version from the Anchor website."));
        return;
    }
    static const char kHelper[] =
        "#!/bin/sh\n"
        "app_pid=\"$1\"\n"
        "installer=\"$2\"\n"
        "log=\"$3\"\n"
        "i=0\n"
        "while kill -0 \"$app_pid\" 2>/dev/null && [ \"$i\" -lt 150 ]; do\n"
        "  sleep 0.1\n"
        "  i=$((i+1))\n"
        "done\n"
        "if kill -0 \"$app_pid\" 2>/dev/null; then kill -TERM \"$app_pid\" 2>/dev/null || true; fi\n"
        "{\n"
        "  printf '%s\\n' \"Anchor update: installing $installer\"\n"
        "  ANCHOR_NO_OPEN=1 ANCHOR_NO_LAUNCH=1 sh \"$installer/install.sh\"\n"
        "} >\"$log\" 2>&1\n"
        "status=$?\n"
        "if [ \"$status\" -ne 0 ]; then\n"
        "  printf '%s\\n' \"Anchor update failed with status $status\" >>\"$log\"\n"
        "  exit \"$status\"\n"
        "fi\n"
        "nohup \"$HOME/.local/lib/anchor/anchor\" >/dev/null 2>&1 &\n"
        "exit 0\n";
    script.write(kHelper);
    script.close();

    const QString appPid = QString::number(QCoreApplication::applicationPid());
    QTimer::singleShot(1500, this, [this, scriptPath, appPid, installerDir, logPath] {
        const bool started = QProcess::startDetached(
            QStringLiteral("/bin/sh"), {scriptPath, appPid, installerDir, logPath});
        if (!started) {
            QMessageBox::critical(this, tr("Anchor update"),
                                  tr("The update could not be started. Download the latest "
                                     "version from the Anchor website."));
            return;
        }
        m_client->shutdownHost();
        m_quitting = true;
        QCoreApplication::quit();
    });
#endif
}

void MainWindow::onUpdateDownloadFailed(const QString &message)
{
    if (m_updateProgress) {
        m_updateProgress->close();
        m_updateProgress->deleteLater();
        m_updateProgress = nullptr;
    }
    QMessageBox::warning(this, tr("Anchor update"), message);
}

void MainWindow::onPromptAvailable()
{
    // A nudge only says that the queue changed; the prompts themselves are pulled. The client
    // keeps pulling until the queue is empty, so a burst opens one dialog per capture (P-23).
    m_client->popPrompt();
}

void MainWindow::onPromptReceived(const DownloadPrompt &prompt)
{
    if (!prompt.isValid()) {
        qWarning().noquote() << "a browser handoff arrived with no url; ignored";
        return;
    }

    // The handoff trail: the URL without its query, never the cookies or headers themselves.
    qInfo().noquote() << "browser handoff for" << Log::redactUrl(prompt.url)
                      << "file" << prompt.fileName
                      << "cookies" << !prompt.cookies.isEmpty()
                      << "headers" << !prompt.headers.isEmpty()
                      << "dest" << QDir::toNativeSeparators(prompt.destDir);
    // A redirect chain's end is the address a refresh will splice (ADR-0043); naming it in the
    // trail is what shows whether the page or the file's own address reached the host.
    if (!prompt.finalUrl.isEmpty() && prompt.finalUrl != prompt.url) {
        qInfo().noquote() << "handoff resolved to" << Log::redactUrl(prompt.finalUrl);
    }

    // A loaded older extension cannot update itself under load-unpacked. Tell the user once per
    // session, at the moment a handoff proves it is still the old one.
    if (!prompt.extensionOk && !m_extensionWarningShown) {
        m_extensionWarningShown = true;
        QMessageBox::information(
            this, tr("Browser extension"),
            tr("Your Anchor browser extension is from an older build. Reload it from "
               "chrome://extensions (Developer mode, then Reload on Anchor) so captures keep "
               "working with this version."));
    }

    // Suppress opening the File Info dialog while waiting for a refreshed address and splice the
    // handoff into the waiting download instead.
    if (tryRefreshFromPrompt(prompt)) {
        return;
    }

    // P-29: a capture for the URL an Add dialog is already showing asks the numbered-copy
    // question over that dialog; it must not silently replace or duplicate it.
    if (handleDuplicateOpenDialog(prompt)) {
        return;
    }

    // Check existing download records before opening the File Info dialog. A matching entry shows
    // the duplicate prompt directly; numbered or overwrite choices continue into the File Info
    // dialog.
    if (handleDuplicateUrl(prompt.url, prompt.finalUrl, [this, prompt](const QString &fileName,
                                                                     const QString &destDir,
                                                                     std::optional<qint64> prefillSize,
                                                                     const QString &policy) {
            showDownloadFileInfo(prompt.url, prompt.headers, prompt.cookies, fileName, destDir,
                                 prompt.originPage, true, prompt.finalUrl, prefillSize, policy,
                                 prompt.segmentUrls, prompt.segmentDurations, prompt.postData,
                                 prompt.postContentType, prompt.priorPostData,
                                 prompt.priorPostContentType);
        })) {
        return;
    }

    showPromptAddDialog(prompt, prompt.fileName, prompt.destDir, {});
}

void MainWindow::showPromptAddDialog(const DownloadPrompt &prompt, const QString &fileName,
                                     const QString &destDir, const QString &policy)
{
    showDownloadFileInfo(prompt.url, prompt.headers, prompt.cookies, fileName, destDir,
                         prompt.originPage, true, prompt.finalUrl, prompt.size, policy,
                         prompt.segmentUrls, prompt.segmentDurations, prompt.postData,
                         prompt.postContentType, prompt.priorPostData,
                         prompt.priorPostContentType);
}

bool MainWindow::handleDuplicateOpenDialog(const DownloadPrompt &prompt)
{
    DownloadFileInfoDialog *open = nullptr;
    const QString address = JobSummary::handoffAddress(prompt.url, prompt.finalUrl);
    for (DownloadFileInfoDialog *dialog : m_addDialogs) {
        if (dialog && JobSummary::handoffAddress(dialog->url(), dialog->finalUrl()) == address) {
            open = dialog;
        }
    }
    if (!open) {
        return false;
    }

    const QString baseDir =
        open->currentDestDir().isEmpty() ? prompt.destDir : open->currentDestDir();
    const QString baseName =
        open->currentFileName().isEmpty() ? prompt.fileName : open->currentFileName();

    QPointer<DownloadFileInfoDialog> guard(open);
    m_client->checkTarget(baseDir, baseName,
                          [this, prompt, guard, baseDir, baseName](const TargetCheck &check,
                                                                   const QString &error) {
        DownloadFileInfoDialog *parent = guard.data();
        if (!parent) {
            return;
        }
        if (!error.isEmpty()) {
            // No authoritative numbered name: let the ordinary dialog ask on Start instead of
            // inventing a name the publisher may reject.
            qWarning().noquote() << "duplicate while the add dialog is open: target check failed:"
                                 << error;
            showPromptAddDialog(prompt, {}, {}, {});
            return;
        }

        const QString numbered = check.suggestedName.isEmpty() ? baseName : check.suggestedName;
        const QString shown = numbered.isEmpty() ? tr("a numbered copy")
                                                 : QDir::toNativeSeparators(numbered);
        QMessageBox box(parent);
        box.setWindowTitle(tr("Duplicate download link"));
        box.setIcon(QMessageBox::Question);
        box.setText(tr("This link is already in an open Add dialog."));
        box.setInformativeText(
            tr("Download another copy as %1, or skip the duplicate?").arg(shown));
        QPushButton *copy = box.addButton(tr("Download a numbered copy"), QMessageBox::AcceptRole);
        box.addButton(tr("Skip"), QMessageBox::RejectRole);
        box.setDefaultButton(copy);
        box.exec();
        if (box.clickedButton() != copy) {
            qInfo().noquote() << "duplicate while the add dialog is open: skipped";
            return;
        }

        const QString destDir = check.destDir.isEmpty() ? baseDir : check.destDir;
        qInfo().noquote() << "duplicate while the add dialog is open: adding a numbered copy as"
                          << numbered;
        showPromptAddDialog(prompt, numbered, destDir, QStringLiteral("rename"));
    });
    return true;
}

void MainWindow::addUrl()
{
    AddUrlDialog dialog(this);
    if (dialog.exec() != QDialog::Accepted) {
        return;
    }

    const QString url = dialog.url();
    const QJsonObject headers = dialog.headers();
    if (handleDuplicateUrl(url, {}, [this, url, headers](const QString &fileName,
                                                        const QString &destDir,
                                                        std::optional<qint64> prefillSize,
                                                        const QString &policy) {
            showDownloadFileInfo(url, headers, QString(), fileName, destDir, QString(), false, {},
                                 prefillSize, policy);
        })) {
        return;
    }

    showDownloadFileInfo(url, headers, QString(), QString(), QString());
}

bool MainWindow::handleDuplicateUrl(const QString &url, const QString &finalUrl,
                                    const DuplicateAdd &onAdd)
{
    const JobSummary *found = JobSummary::findDuplicateForUrl(m_model->allJobs(), url, finalUrl);
    if (!found) {
        return false;
    }

    // Copy before the asynchronous check: the model can replace its rows before the answer
    // arrives, and the dialog still needs the entry it was opened for.
    const JobSummary duplicate = *found;
    const QString target = QDir(duplicate.destDir).filePath(duplicate.fileName);
    const std::optional<qint64> remembered = duplicate.knownSize();
    const QString transferUrl = duplicate.url.isEmpty() ? url : duplicate.url;

    qInfo().noquote() << "duplicate URL in the download list:"
                      << Log::redactUrl(JobSummary::handoffAddress(url, finalUrl))
                      << "added as" << Log::redactUrl(url)
                      << "job" << duplicate.id << "state" << duplicate.state
                      << "target" << QDir::toNativeSeparators(target);

    m_client->checkTarget(duplicate.destDir, duplicate.fileName,
                          [this, onAdd, duplicate, remembered, transferUrl, target](
                              const TargetCheck &check, const QString &error) {
        if (!error.isEmpty()) {
            qWarning().noquote() << "duplicate URL target check failed:" << error;
            // The entry is still a duplicate; without the target check there is no reliable
            // numbered name, so let the ordinary add path ask on Start rather than invent one.
            onAdd({}, {}, remembered, {});
            return;
        }

        ThirdChoice third = ThirdChoice::None;
        if (duplicate.state != QStringLiteral("Completed")
            && !check.resumableJobId.isEmpty()) {
            third = ThirdChoice::Resume;
        } else if (duplicate.state == QStringLiteral("Completed")) {
            // One radio represents both outcomes for completed records: a matching file shows the
            // completed dialog, while a missing file (or different-sized replacement) resumes from
            // 0% (ADR-0102).
            const bool completeOnDisk =
                check.exists
                && (!remembered
                    || (check.existingSize && *check.existingSize == *remembered));
            third = completeOnDisk ? ThirdChoice::ShowCompleted : ThirdChoice::Resume;
        }

        DuplicateDialog dialog(check, third, true, this,
                               DuplicateDialog::Mode::UrlDuplicate, transferUrl);
        if (dialog.exec() != QDialog::Accepted) {
            return;
        }

        const QString policy = dialog.policy();
        if (policy == QStringLiteral("show")) {
            showCompletedDownload(duplicate.id, target);
            return;
        }
        if (policy == QStringLiteral("resume")) {
            m_client->resumeJob(duplicate.id);
            // Open the download progress window for the resumed job, matching Resume from the list.
            openDownloadWindow(duplicate);
            return;
        }

        if (policy == QStringLiteral("overwrite")) {
            onAdd(duplicate.fileName, check.destDir.isEmpty() ? duplicate.destDir : check.destDir,
                  remembered, policy);
            return;
        }

        const QString numbered =
            check.suggestedName.isEmpty() ? duplicate.fileName : check.suggestedName;
        onAdd(numbered, check.destDir.isEmpty() ? duplicate.destDir : check.destDir, remembered,
              QStringLiteral("rename"));
    });
    return true;
}

void MainWindow::showDownloadFileInfo(const QString &url, const QJsonObject &headers,
                                      const QString &cookies, const QString &fileName,
                                      const QString &destDir, const QString &originPage,
                                      bool fromBrowser, const QString &finalUrl,
                                      std::optional<qint64> prefillSize,
                                      const QString &preResolvedPolicy,
                                      const QStringList &segmentUrls,
                                      const QList<double> &segmentDurations,
                                      std::optional<QString> postData,
                                      std::optional<QString> postContentType,
                                      std::optional<QString> priorPostData,
                                      std::optional<QString> priorPostContentType)
{
    // ADR-0020's resume preflight counts what is still missing, so the dialog can ask the
    // model for a job's remaining bytes.
    auto remainingBytesForJob = [this](const QString &jobId) -> std::optional<qint64> {
        for (const JobSummary &job : m_model->allJobs()) {
            if (job.id != jobId) {
                continue;
            }
            if (!job.total) {
                return std::nullopt;
            }
            return std::max<qint64>(0, *job.total - job.downloaded);
        }
        return std::nullopt;
    };

    auto hasOurEntryForTarget = [this](const QString &destDir, const QString &fileName,
                                       const QString &excludeJobId) -> bool {
        const QString target =
            QDir::cleanPath(QDir(destDir).filePath(fileName));
        for (const JobSummary &job : m_model->allJobs()) {
            if (!excludeJobId.isEmpty() && job.id == excludeJobId) {
                continue;
            }
            // Name collision checks skip completed entries: a completed row whose file is gone
            // does not occupy the name, and one whose file is present is handled by the disk
            // check (silent numbering). Only an unfinished download can own the name.
            if (job.isFinished()) {
                continue;
            }
            if (QDir::cleanPath(QDir(job.destDir).filePath(job.fileName)) == target) {
                return true;
            }
        }
        return false;
    };

    // No parent: Windows gives a taskbar button only to an unowned top-level window, so
    // hiding the main window to the tray leaves the File Info dialog on screen.
    auto *dialog = new DownloadFileInfoDialog(m_client, url, headers, cookies, fileName, destDir,
                                              m_hostSettings, remainingBytesForJob,
                                              hasOurEntryForTarget, originPage, fromBrowser,
                                              finalUrl, prefillSize, preResolvedPolicy,
                                              finalUrl, nullptr, segmentUrls, segmentDurations,
                                              std::move(postData), std::move(postContentType),
                                              std::move(priorPostData),
                                              std::move(priorPostContentType));

    // Center each new File Info dialog on the available work area (it remembers no position) and
    // raise it to the foreground.
    if (QScreen *screen = screenForNewWindow()) {
        // The dialog fixes itself to its layout, so centre on the size it settled on.
        const QSize size = dialog->size().expandedTo(dialog->minimumSizeHint());
        dialog->move(AddDialogFrame::centeredOn(size, screen->availableGeometry()));
    }

    // Track one predecessor pointer: show the new dialog, then move that single predecessor up
    // by its own height plus 5 px; older dialogs do not cascade with it.
    DownloadFileInfoDialog *predecessor =
        m_addDialogs.isEmpty() ? nullptr : m_addDialogs.constLast();
    m_addDialogs.append(dialog);
    connect(dialog, &QDialog::finished, this, [this, dialog](int result) {
        handleAddDialogFinished(dialog, result);
    });

    dialog->show();
    if (predecessor) {
        const QRect oldFrame = outerFrame(predecessor);
        const QPoint target =
            AddDialogFrame::predecessorAfterNew(oldFrame, outerFrame(dialog));
        // `move` speaks Qt's frame coordinates while the stacking formula uses outer window
        // rects, so apply the delta instead of treating the target as a Qt position. The x delta
        // is zero: the predecessor keeps its left edge.
        predecessor->move(predecessor->pos() + (target - oldFrame.topLeft()));
    }
    // P-24: the handoff can arrive while this window is minimized to the taskbar, and the dialog
    // still has to open in front — the tray path already behaves that way and must keep doing so.
    Foreground::bringToFront(dialog);
}

void MainWindow::handleAddDialogFinished(DownloadFileInfoDialog *dialog, int result)
{
    m_addDialogs.removeAll(dialog);

    const auto outcome = dialog->outcome();
    const QString jobId = dialog->outcomeJobId();
    const QString filePath = dialog->outcomeFilePath();
    const QString pendingFileName = dialog->pendingFileName();
    const QString pendingDestDir = dialog->pendingDestDir();
    const QString dialogUrl = dialog->url();
    const bool pausedOnAdd = dialog->pausedOnAdd();

    qInfo().noquote() << "add dialog finished:" << (result == QDialog::Accepted ? "accepted"
                                                                               : "dismissed")
                      << "outcome" << static_cast<int>(outcome) << "job" << jobId;

    if (result == QDialog::Accepted) {
        switch (outcome) {
        case DownloadFileInfoDialog::Outcome::Added: {
            statusBar()->showMessage(tr("The download was added."), 5000);
            // Open the download window immediately on Start Download; Download Later queues
            // silently. The add reply carries the job row, so the first paint already has the
            // probe's size instead of `(unknown)` until the change feed's next frame.
            if (!pausedOnAdd) {
                JobSummary job = JobSummary::fromJson(dialog->addedJob());
                if (job.id.isEmpty()) {
                    job.id = jobId;
                    job.url = dialogUrl;
                    job.fileName = pendingFileName;
                    job.destDir = pendingDestDir;
                    job.state = QStringLiteral("Probing");
                } else {
                    job.id = jobId;
                    // A dialog-time job was created at open; Start's adopt changed its name and
                    // folder after that row was taken, so the dialog's pending values win.
                    if (dialog->createdAtOpen()) {
                        if (!pendingFileName.isEmpty()) {
                            job.fileName = pendingFileName;
                        }
                        if (!pendingDestDir.isEmpty()) {
                            job.destDir = pendingDestDir;
                        }
                    }
                    // Nothing has reached the socket yet: show "Connecting..." rather than
                    // "Downloading" while the first response is pending.
                    if (job.downloaded == 0 && job.state == QStringLiteral("Downloading")
                        && job.connections.isEmpty()) {
                        job.state = QStringLiteral("Probing");
                    }
                }
                openDownloadWindow(job);
            }
            break;
        }
        case DownloadFileInfoDialog::Outcome::Resumed:
            statusBar()->showMessage(tr("The existing download was resumed."), 5000);
            break;
        case DownloadFileInfoDialog::Outcome::ShowCompleted:
            // The dialog-time download finished while the File Info dialog was still open: reveal
            // the completion dialog on Start and mark it announced so the next poll does not repeat
            // it.
            if (!jobId.isEmpty()) {
                m_completedNotified.insert(jobId);
            }
            showCompletedDownload(jobId, filePath);
            break;
        case DownloadFileInfoDialog::Outcome::None:
            break;
        }
    }

    dialog->deleteLater();
}

void MainWindow::closeAllAddDialogs()
{
    // Close a copy: each close emits `finished`, which takes the dialog out of the live list.
    const QList<DownloadFileInfoDialog *> dialogs = m_addDialogs;
    for (DownloadFileInfoDialog *dialog : dialogs) {
        dialog->close();
    }
}

void MainWindow::showCompletedDownload(const QString &jobId, const QString &filePath)
{
    const JobSummary *match = nullptr;
    if (!jobId.isEmpty()) {
        for (const JobSummary &job : m_model->allJobs()) {
            if (job.id == jobId) {
                match = &job;
                break;
            }
        }
    }
    if (!match) {
        const QString wanted = QDir::cleanPath(filePath);
        for (const JobSummary &job : m_model->allJobs()) {
            if (job.state != QStringLiteral("Completed")) {
                continue;
            }
            if (QDir::cleanPath(QDir(job.destDir).filePath(job.fileName)) == wanted) {
                match = &job;
                break;
            }
        }
    }

    if (match) {
        selectJobRow(match->id);
        // ADR-0026: the duplicate dialog's complete-target choice opens the completion dialog. File
        // Properties was only the stand-in before the completion dialog existed in the Qt app. A
        // non-completed match keeps the inspector fallback.
        if (match->state == QStringLiteral("Completed")) {
            showDownloadCompleteDialog(*match);
        } else {
            openProperties(*match);
        }
        return;
    }
    if (!filePath.isEmpty()) {
        QDesktopServices::openUrl(QUrl::fromLocalFile(filePath));
    }
}

bool MainWindow::selectJobRow(const QString &jobId)
{
    // The row may be hidden by the sidebar filter; ADR-0020 wants it selected in front of the
    // user, so the filter returns to All Downloads first.
    if (m_sidebar && m_model->filter() != QStringLiteral("all")) {
        for (int i = 0; i < m_sidebar->topLevelItemCount(); ++i) {
            QTreeWidgetItem *item = m_sidebar->topLevelItem(i);
            if (item->data(0, Qt::UserRole).toString() == QStringLiteral("all")) {
                m_sidebar->setCurrentItem(item);
                break;
            }
        }
    }

    for (int row = 0; row < m_model->rowCount(); ++row) {
        const JobSummary *job = m_model->jobAt(row);
        if (job && job->id == jobId) {
            m_table->setCurrentIndex(m_model->index(row, 0));
            m_table->selectRow(row);
            m_table->scrollTo(m_model->index(row, 0), QAbstractItemView::PositionAtCenter);
            return true;
        }
    }
    return false;
}

void MainWindow::onAbout()
{
    AboutDialog dialog(this);
    dialog.exec();
}
