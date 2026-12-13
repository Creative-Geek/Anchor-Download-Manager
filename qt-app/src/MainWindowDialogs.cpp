#include "MainWindow.h"

#include "AddDialogFrame.h"
#include "AddFlow.h"
#include "DownloadCompleteDialog.h"
#include "DownloadFileInfoDialog.h"
#include "DownloadWindow.h"
#include "Foreground.h"
#include "HostClient.h"

#include <QApplication>
#include <QCursor>
#include <QGuiApplication>
#include <QMessageBox>
#include <QScreen>
#include <QSettings>
#include <QTimer>

namespace {

QString lateNameKey(const QString &jobId, const QString &serverName)
{
    return jobId + QLatin1Char('\n') + serverName;
}

} // namespace

bool MainWindow::failureAlertWarranted(const JobSummary *previous, const JobSummary &job)
{
    // A source result has its own prompt (the expired-link box), not the failure box (ADR-0071).
    if (job.state != QStringLiteral("Failed") || job.sourceResult()) {
        return false;
    }
    if (!previous || previous->state != QStringLiteral("Failed")
        || previous->sourceResult()) {
        return true;
    }
    // One box per failure, not one per frame. A second Resume can fail inside one host frame
    // (Failed -> Downloading -> Failed with no intermediate poll); the engine stamps
    // `last_activated` on every new attempt, so a changed stamp is a new failure.
    return previous->lastActivated != job.lastActivated;
}

void MainWindow::detectFailures(const QVector<JobSummary> &previous, const QVector<JobSummary> &jobs)
{
    if (m_quitting) {
        // A box would sit in front of the exit and hold the app open.
        return;
    }

    QSet<QString> present;
    present.reserve(jobs.size());
    for (const JobSummary &job : jobs) {
        present.insert(job.id);
    }

    // Drop the bookkeeping of jobs that left the list, so neither container grows without bound.
    for (auto it = m_failureAlerted.begin(); it != m_failureAlerted.end();) {
        if (present.contains(*it)) {
            ++it;
        } else {
            it = m_failureAlerted.erase(it);
        }
    }
    for (int i = m_pendingFailureAlerts.size() - 1; i >= 0; --i) {
        if (!present.contains(m_pendingFailureAlerts.at(i))) {
            m_pendingFailureAlerts.removeAt(i);
        }
    }

    if (!m_failureBaselineSeen) {
        // Rows restored by the host were already failed before this run; launching the app is not
        // the moment to announce them all (only alert on failures observed during this session).
        for (const JobSummary &job : jobs) {
            if (job.state == QStringLiteral("Failed")) {
                m_failureAlerted.insert(job.id);
            }
        }
        m_failureBaselineSeen = true;
        return;
    }

    QHash<QString, const JobSummary *> before;
    before.reserve(previous.size());
    for (const JobSummary &job : previous) {
        before.insert(job.id, &job);
    }

    for (const JobSummary &job : jobs) {
        const JobSummary *previous = before.value(job.id, nullptr);
        // A new attempt failing inside one host frame is a new failure; forget the earlier
        // attempt's bookkeeping so it is announced again when it comes back.
        if (previous && job.state == QStringLiteral("Failed") && !job.sourceResult()
            && previous->lastActivated != job.lastActivated) {
            m_failureAlerted.remove(job.id);
        }
        if (!failureAlertWarranted(previous, job)) {
            if (job.state != QStringLiteral("Failed")) {
                m_failureAlerted.remove(job.id);
            }
            continue;
        }
        if (m_failureAlerted.contains(job.id)) {
            continue;
        }
        m_failureAlerted.insert(job.id);
        m_pendingFailureAlerts.append(job.id);
    }

    if (!m_pendingFailureAlerts.isEmpty()) {
        QTimer::singleShot(0, this, &MainWindow::showNextFailureAlert);
    }
}

void MainWindow::showNextFailureAlert()
{
    if (m_quitting || m_failureAlertOpen || m_pendingFailureAlerts.isEmpty()) {
        return;
    }
    if (QApplication::activeModalWidget()) {
        // An add dialog or a confirmation owns the screen; the next frame comes back here.
        return;
    }

    const QString id = m_pendingFailureAlerts.takeFirst();
    const JobSummary *job = findJob(id);
    if (!job || job->state != QStringLiteral("Failed")) {
        // Resumed or removed while it waited its turn.
        if (!m_pendingFailureAlerts.isEmpty()) {
            QTimer::singleShot(0, this, &MainWindow::showNextFailureAlert);
        }
        return;
    }
    const JobSummary failed = *job;

    // State the reason once in a modal box titled with the filename, then close the progress
    // window. The reason is the engine's sentence, the same one File Properties
    // keeps afterwards.
    m_failureAlertOpen = true;
    QMessageBox box(this);
    box.setWindowTitle(failed.fileName.isEmpty() ? tr("Download failed") : failed.fileName);
    box.setIcon(QMessageBox::Critical);
    box.setText(failed.stateDetail.isEmpty() ? tr("Cannot connect") : failed.stateDetail);
    box.setStandardButtons(QMessageBox::Ok);
    raiseAlertBox(box);
    m_failureAlertOpen = false;

    // The reason has been stated, so close the progress window.
    const JobSummary *after = findJob(id);
    if (after && after->state == QStringLiteral("Failed")) {
        closeDownloadWindow(id);
    }

    if (!m_pendingFailureAlerts.isEmpty()) {
        QTimer::singleShot(0, this, &MainWindow::showNextFailureAlert);
    }
}

int MainWindow::raiseAlertBox(QMessageBox &box)
{
    // An alert box raised by the poll or a handoff — not a click on one of our menus — can come
    // up while the browser holds the foreground and the main window is minimized or in the tray: a
    // plain exec() leaves it behind the browser. It stays a normal owned MessageBox with no
    // taskbar button and never parks always-on-top, but it must sit on the active screen when the
    // main window is hidden and come up in front.
    if (!isVisible() || isMinimized()) {
        if (QScreen *screen = screenForNewWindow()) {
            box.move(AddDialogFrame::centeredOn(box.sizeHint(), screen->availableGeometry()));
        }
    }
    box.show();
    Foreground::bringToFront(&box);
    return box.exec();
}

QScreen *MainWindow::screenForNewWindow() const
{
    // The screen the user is looking at: the main window's while it is on screen, and otherwise,
    // for a handoff or a completion, the screen holding the cursor.
    const bool mainWindowOnScreen = isVisible() && !isMinimized();
    QScreen *screen =
        mainWindowOnScreen ? QGuiApplication::screenAt(frameGeometry().center()) : nullptr;
    if (!screen) {
        screen = QGuiApplication::screenAt(QCursor::pos());
    }
    if (!screen) {
        screen = QGuiApplication::primaryScreen();
    }
    return screen;
}

QPoint MainWindow::nextDownloadWindowPos()
{
    // Cascade each new progress window by +26 px on both axes, wrapping so a burst does not walk
    // off screen.
    const int step = (m_cascadeIndex % 8) * 26;
    ++m_cascadeIndex;
    return frameGeometry().topLeft() + QPoint(60 + step, 60 + step);
}

void MainWindow::openDownloadWindow(const JobSummary &job)
{
    if (job.id.isEmpty()) {
        return;
    }
    const QString base = AddFlow::baseDownloadDir(
        m_hostSettings.value(QStringLiteral("default_download_dir")).toString());
    const bool nameHandled =
        m_lateNameHandled.contains(lateNameKey(job.id, job.serverFileName));
    if (DownloadWindow *existing = m_downloadWindows.value(job.id)) {
        existing->setJob(job);
        existing->setNameQuestionHandled(nameHandled);
        existing->show();
        existing->raise();
        existing->activateWindow();
        return;
    }

    auto *window = new DownloadWindow(m_client, job, base);
    window->setNameQuestionHandled(nameHandled);
    m_downloadWindows.insert(job.id, window);
    connect(window, &DownloadWindow::lateNameAnswered, this,
            [this](const QString &id, const QString &serverName) {
                m_lateNameHandled.insert(lateNameKey(id, serverName));
            });
    // Forget the window as soon as it starts closing, so a force-close from a later poll does
    // not reach a half-destroyed widget.
    connect(window, &DownloadWindow::closing, this,
            [this](const QString &id) { m_downloadWindows.remove(id); });
    connect(window, &QObject::destroyed, this, [this, id = job.id] {
        m_downloadWindows.remove(id);
    });
    window->move(nextDownloadWindowPos());
    window->show();
    window->raise();
    window->activateWindow();
}

void MainWindow::closeDownloadWindow(const QString &jobId)
{
    DownloadWindow *window = m_downloadWindows.value(jobId);
    if (window) {
        window->close();
    }
}

void MainWindow::updateDownloadWindows(const QVector<JobSummary> &jobs)
{
    if (m_downloadWindows.isEmpty()) {
        return;
    }

    QHash<QString, const JobSummary *> byId;
    byId.reserve(jobs.size());
    for (const JobSummary &job : jobs) {
        byId.insert(job.id, &job);
    }

    const QStringList openIds = m_downloadWindows.keys();
    for (const QString &id : openIds) {
        DownloadWindow *window = m_downloadWindows.value(id);
        if (!window) {
            continue;
        }
        const JobSummary *job = byId.value(id, nullptr);
        if (!job) {
            // The job was removed from the list; its window goes away with it.
            window->close();
            continue;
        }
        window->setJob(*job);
        // Remember this job's completion-dialog choice now, because the window is destroyed
        // the moment the job completes.
        m_showCompleteForJob.insert(id, window->showCompleteDialog());
        // Close the progress window once file assembly finishes.
        if (job->state == QStringLiteral("Completed")
            || job->state == QStringLiteral("Cancelled")) {
            window->close();
        }
    }
}

bool MainWindow::completionBelongsToOpenAddDialog(const QString &jobId) const
{
    for (DownloadFileInfoDialog *dialog : m_addDialogs) {
        if (dialog && dialog->provisionalJobId() == jobId) {
            return true;
        }
    }
    return false;
}

void MainWindow::updateAddDialogSizes(const QVector<JobSummary> &jobs)
{
    for (DownloadFileInfoDialog *dialog : m_addDialogs) {
        if (!dialog) {
            continue;
        }
        const QString id = dialog->provisionalJobId();
        if (id.isEmpty()) {
            continue;
        }
        for (const JobSummary &job : jobs) {
            if (job.id == id) {
                dialog->applyLiveSize(job.total);
                break;
            }
        }
    }
}

void MainWindow::trackCompletions(const QVector<JobSummary> &jobs)
{
    QSet<QString> present;
    present.reserve(jobs.size());
    for (const JobSummary &job : jobs) {
        present.insert(job.id);
    }

    // Drop state for jobs that have left the list, so neither map grows without bound.
    for (auto it = m_showCompleteForJob.begin(); it != m_showCompleteForJob.end();) {
        if (present.contains(it.key())) {
            ++it;
        } else {
            it = m_showCompleteForJob.erase(it);
        }
    }
    for (auto it = m_completedNotified.begin(); it != m_completedNotified.end();) {
        if (present.contains(*it)) {
            ++it;
        } else {
            it = m_completedNotified.erase(it);
        }
    }

    if (!m_completionBaselineSeen) {
        // Jobs that were already complete when the app started must not pop a dialog.
        for (const JobSummary &job : jobs) {
            if (job.state == QStringLiteral("Completed")) {
                m_completedNotified.insert(job.id);
            }
        }
        m_completionBaselineSeen = true;
        return;
    }

    for (const JobSummary &job : jobs) {
        if (job.state != QStringLiteral("Completed")) {
            continue;
        }
        if (m_completedNotified.contains(job.id)) {
            continue;
        }
        // A dialog-time download that finishes while its File Info dialog is still open waits for
        // Start rather than popping the completion dialog on top of File Info.
        if (completionBelongsToOpenAddDialog(job.id)) {
            continue;
        }
        m_completedNotified.insert(job.id);
        if (shouldShowCompleteDialog(job)) {
            showDownloadCompleteDialog(job);
        }
    }
}

bool MainWindow::shouldShowCompleteDialog(const JobSummary &job) const
{
    QSettings settings(QStringLiteral("Anchor"), QStringLiteral("Anchor"));
    if (settings.value(QStringLiteral("completedDialog/suppress"), false).toBool()) {
        return false;
    }
    // The download window's "Show download complete dialog" choice; a job with no open window
    // keeps the default enabled.
    return m_showCompleteForJob.value(job.id, true);
}

void MainWindow::showDownloadCompleteDialog(const JobSummary &job)
{
    // Modeless: the job poll keeps running while this notification dialog is open. Unowned on the
    // desktop so the dialog carries its own taskbar button and stays visible when the main window
    // is minimized or in the tray.
    auto *dialog = new DownloadCompleteDialog(job);
    dialog->setAttribute(Qt::WA_DeleteOnClose);
    connect(dialog, &QDialog::finished, this, [dialog] {
        if (dialog->suppressFutureDialogs()) {
            QSettings settings(QStringLiteral("Anchor"), QStringLiteral("Anchor"));
            settings.setValue(QStringLiteral("completedDialog/suppress"), true);
        }
    });

    // Centered on the active screen like other newly created modeless dialogs.
    if (QScreen *screen = screenForNewWindow()) {
        const QSize size = dialog->size().expandedTo(dialog->minimumSizeHint());
        dialog->move(AddDialogFrame::centeredOn(size, screen->availableGeometry()));
    }

    // A completion happens while the browser, not this app, holds the foreground, so a plain
    // show/raise/activate would leave the dialog behind it. The bring-to-front helper lifts it, and
    // its always-on-top flags keep it visible until minimized or closed.
    Foreground::bringToFront(dialog);
}

void MainWindow::closeAllDownloadWindows()
{
    const QStringList openIds = m_downloadWindows.keys();
    for (const QString &id : openIds) {
        if (DownloadWindow *window = m_downloadWindows.value(id)) {
            window->close();
        }
    }
    m_downloadWindows.clear();
}
