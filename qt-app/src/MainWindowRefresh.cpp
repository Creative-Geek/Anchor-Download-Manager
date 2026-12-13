#include "MainWindow.h"

#include "AddDialogFrame.h"
#include "AddUrlDialog.h"
#include "Foreground.h"
#include "HostClient.h"
#include "Log.h"
#include "RefreshWaitDialog.h"

#include <QDebug>
#include <QDesktopServices>
#include <QMessageBox>
#include <QScreen>
#include <QStatusBar>
#include <QSystemTrayIcon>
#include <QTimer>
#include <QUrl>

namespace {

/// Words for a rejected refresh. The host's text is the engine's (`refresh rejected: ...`),
/// mapped to user-facing messages where specific explanations apply.
QString refreshFailureText(const QString &error)
{
    if (error.contains(QStringLiteral("web page instead of a file"), Qt::CaseInsensitive)) {
        return QObject::tr("The web site sent a web page instead of a file when ADM requested "
                           "this file a second time. Probably this site uses temporary links and "
                           "does not allow requesting the same address twice.");
    }
    if (error.contains(QStringLiteral("size mismatch"), Qt::CaseInsensitive)) {
        return QObject::tr("The new address points to a file of a different size, so it cannot "
                           "continue this download.");
    }
    if (error.contains(QStringLiteral("part file does not match its checkpoint"),
                       Qt::CaseInsensitive)) {
        return QObject::tr("The part of this file already on disk no longer matches its "
                           "download record, so it cannot be continued. Remove this download "
                           "and start it again.");
    }
    if (error.contains(QStringLiteral("content mismatch"), Qt::CaseInsensitive)) {
        return QObject::tr("The file at the new address is different from the part already "
                           "downloaded, so it cannot continue this download.");
    }
    if (error.contains(QStringLiteral("ignores ranges"), Qt::CaseInsensitive)
        || error.contains(QStringLiteral("range not honoured"), Qt::CaseInsensitive)) {
        return QObject::tr("The server at the new address does not support resuming, so it "
                           "cannot continue this download.");
    }
    return error.isEmpty() ? QObject::tr("The new address could not be used.") : error;
}

} // namespace

void MainWindow::refreshSelectedAddress()
{
    const QVector<JobSummary> jobs = selectedJobs();
    if (jobs.size() != 1 || !jobs.first().isUnfinished()) {
        statusBar()->showMessage(
            tr("Select one unfinished download to refresh its address."), 4000);
        return;
    }
    startAddressRefresh(jobs.first());
}

void MainWindow::startAddressRefresh(const JobSummary &job)
{
    if (job.isFinished() || m_refreshPromptOpen) {
        return;
    }

    if (!m_refreshWaitingJobId.isEmpty()) {
        QMessageBox box(this);
        box.setWindowTitle(tr("ADM"));
        box.setIcon(QMessageBox::Information);
        box.setText(RefreshWaitDialog::concurrencyGuardText());
        box.setStandardButtons(QMessageBox::Ok);
        box.exec();
        if (m_refreshWaitDialog) {
            m_refreshWaitDialog->raise();
            m_refreshWaitDialog->activateWindow();
        }
        return;
    }

    bool hasOriginPage = false;
    const QString target = RefreshWaitDialog::resolveTargetUrl(job, &hasOriginPage);

    // MessageBox titled with the file name carrying OK / Cancel. Paste belongs to RefreshWaitDialog
    // below.
    QMessageBox box(this);
    box.setWindowTitle(job.fileName);
    box.setIcon(QMessageBox::Information);
    box.setText(RefreshWaitDialog::confirmationText(hasOriginPage));
    box.setStandardButtons(QMessageBox::Ok | QMessageBox::Cancel);
    box.setDefaultButton(QMessageBox::Ok);

    m_refreshPromptOpen = true;
    // A menu click vouches for the foreground, so this confirmation can be owned and modal.
    raiseAlertBox(box);
    m_refreshPromptOpen = false;

    if (box.standardButton(box.clickedButton()) != QMessageBox::Ok) {
        return;
    }
    beginRefreshWait(job, target);
}

void MainWindow::showExpiredRefreshError(const JobSummary &job)
{
    if (m_refreshPromptOpen) {
        return;
    }
    if (!m_refreshWaitingJobId.isEmpty()) {
        QMessageBox box(this);
        box.setWindowTitle(tr("ADM"));
        box.setIcon(QMessageBox::Information);
        box.setText(RefreshWaitDialog::concurrencyGuardText());
        box.setStandardButtons(QMessageBox::Ok);
        box.exec();
        if (m_refreshWaitDialog) {
            m_refreshWaitDialog->raise();
            m_refreshWaitDialog->activateWindow();
        }
        return;
    }

    // Close the download window and put the expired-link box in its place; it carries the
    // diagnosis and opens the captured page, while the waiting window (with Paste) appears after OK.
    closeDownloadWindow(job.id);

    QMessageBox box(this);
    box.setWindowTitle(job.fileName);
    box.setIcon(QMessageBox::NoIcon);
    box.setText(RefreshWaitDialog::expiredText(job.fileName));
    box.setStandardButtons(QMessageBox::Ok | QMessageBox::Cancel);
    box.setDefaultButton(QMessageBox::Ok);

    m_refreshPromptOpen = true;
    const int answer = raiseAlertBox(box);
    m_refreshPromptOpen = false;
    if (answer != QMessageBox::Ok) {
        return;
    }

    const QString target = RefreshWaitDialog::resolveTargetUrl(job);
    beginRefreshWait(job, target);
}

void MainWindow::beginRefreshWait(const JobSummary &job, const QString &target)
{
    // A browser opened on the page (or, with no page known, on the address itself) is what lets
    // the extension see the new download and hand it back.
    const QUrl url(target);
    if (url.isValid() && !url.host().isEmpty()) {
        QDesktopServices::openUrl(url);
    }

    auto *dialog = new RefreshWaitDialog(job.id, job.fileName);
    m_refreshWaitDialog = dialog;
    m_refreshWaitingJobId = job.id;
    connect(dialog, &RefreshWaitDialog::stopWaitingRequested, this,
            &MainWindow::stopAddressRefresh);
    connect(dialog, &RefreshWaitDialog::pasteAddressRequested, this, [this, id = job.id] {
        if (const JobSummary *waiting = findJob(id)) {
            pasteRefreshAddress(*waiting);
        }
    });
    connect(dialog, &QObject::destroyed, this, [this, dialog] {
        if (m_refreshWaitDialog == dialog) {
            m_refreshWaitDialog = nullptr;
            m_refreshWaitingJobId.clear();
        }
    });
    // The wait window opens just as the page opens in the browser (above), and it carries the
    // always-on-top band: the user has to keep it in sight while finding and re-clicking the
    // file in the browser. Centre it on the screen the user is on and force it in front.
    if (QScreen *screen = screenForNewWindow()) {
        const QSize size = dialog->size().expandedTo(dialog->minimumSizeHint());
        dialog->move(AddDialogFrame::centeredOn(size, screen->availableGeometry()));
    }
    Foreground::bringToFront(dialog);
}

void MainWindow::stopAddressRefresh()
{
    // Cancel leaves the list entry untouched on disk; idempotent across both the Cancel button and
    // window close events.
    m_refreshWaitingJobId.clear();
}

void MainWindow::pasteRefreshAddress(const JobSummary &job)
{
    AddUrlDialog dialog(this);
    dialog.setWindowTitle(tr("Refresh download address"));
    if (dialog.url().isEmpty()) {
        dialog.setUrl(job.url);
    }
    if (dialog.exec() == QDialog::Accepted) {
        applyRefresh(job.id, dialog.url(), dialog.headers(), QString());
    }
}

void MainWindow::applyRefresh(const QString &jobId, const QString &url,
                              const QJsonObject &headers, const QString &cookies)
{
    const JobSummary *known = findJob(jobId);
    const QString fileName = known ? known->fileName : QString();
    const QString before = known ? known->state : QString();

    m_client->refreshJob(
        jobId, url, headers, cookies,
        [this, fileName, before](const QString &id, const QString &error) {
            if (!error.isEmpty()) {
                qWarning().noquote() << "refresh failed:" << Log::redactText(error);
                // The waiting window stays: the user can click the download in the browser again.
                if (m_refreshWaitDialog && m_refreshWaitingJobId.isEmpty()) {
                    m_refreshWaitingJobId = m_refreshWaitDialog->jobId();
                }
                QMessageBox box(this);
                box.setWindowTitle(fileName.isEmpty() ? tr("ADM")
                                                      : fileName);
                box.setIcon(QMessageBox::Warning);
                box.setText(refreshFailureText(error));
                box.setStandardButtons(QMessageBox::Ok);
                box.exec();
                return;
            }

            if (m_refreshWaitDialog && m_refreshWaitDialog->jobId() == id) {
                RefreshWaitDialog *waiting = m_refreshWaitDialog;
                m_refreshWaitDialog = nullptr;
                m_refreshWaitingJobId.clear();
                waiting->close();
            }

            // Toast on the tray icon when present, and always show in the status bar.
            const QString received = tr("New link address for this file was received successfully.");
            statusBar()->showMessage(received, 6000);
            if (m_tray) {
                m_tray->showMessage(tr("ADM"), received,
                                    QSystemTrayIcon::Information, 4000);
            }

            // An expired download restarts automatically once the address is accepted; a stopped or
            // failed one only updates the address and needs an explicit resume after splicing.
            if (before == QStringLiteral("Paused") || before == QStringLiteral("Failed")) {
                m_client->resumeJob(id);
            }

            // Resuming is never silent or hidden in the background: the expired prompt replaced the
            // download window, so reopen its progress window once the job runs again.
            if (const JobSummary *running = findJob(id)) {
                openDownloadWindow(*running);
            }
        });
}

bool MainWindow::tryRefreshFromPrompt(const DownloadPrompt &prompt)
{
    if (m_refreshWaitingJobId.isEmpty()) {
        return false;
    }
    const JobSummary *waiting = findJob(m_refreshWaitingJobId);
    if (!waiting) {
        m_refreshWaitingJobId.clear();
        return false;
    }
    const JobSummary job = *waiting;

    if (!RefreshWaitDialog::candidateMatchesAutomatically(job, prompt.url, prompt.fileName)) {
        // Declining keeps the handoff moving forward as an ordinary new download.
        QMessageBox box(this);
        box.setWindowTitle(job.fileName);
        box.setIcon(QMessageBox::Question);
        box.setText(tr("Is this the new address for your expired download?"));
        box.setStandardButtons(QMessageBox::Yes | QMessageBox::No);
        // A handoff, not a menu click, raises this question: it lands in the middle of the browser
        // session, so it comes up through the same front machinery as every unprompted alert.
        if (raiseAlertBox(box) != QMessageBox::Yes) {
            return false;
        }
    }

    // The slot is released while the host validates, so a second handoff cannot splice twice;
    // `applyRefresh` puts it back if the host refuses.
    m_refreshWaitingJobId.clear();
    applyRefresh(job.id, RefreshWaitDialog::spliceAddress(prompt.url, prompt.finalUrl),
                 prompt.headers, prompt.cookies);
    return true;
}

void MainWindow::promptRefreshForExpired(const QVector<JobSummary> &previous,
                                         const QVector<JobSummary> &jobs)
{
    QHash<QString, const JobSummary *> before;
    before.reserve(previous.size());
    for (const JobSummary &job : previous) {
        before.insert(job.id, &job);
    }

    QStringList expired;
    for (const JobSummary &job : jobs) {
        const bool needsRefresh = job.sourceResult();
        const bool freshExpiry = needsRefresh
            && RefreshWaitDialog::expiryPromptWarranted(before.value(job.id, nullptr), job);
        if (!needsRefresh || freshExpiry) {
            m_expiryPrompted.remove(job.id);
        }

        if (freshExpiry && !m_expiryPrompted.contains(job.id)
            && m_refreshWaitingJobId.isEmpty() && !m_refreshPromptOpen) {
            m_expiryPrompted.insert(job.id);
            expired.append(job.id);
        }
    }

    // After the feed handler has returned: the expired-link box is modal.
    for (const QString &id : expired) {
        QTimer::singleShot(0, this, [this, id] {
            const JobSummary *job = findJob(id);
            if (job && job->sourceResult()) {
                showExpiredRefreshError(*job);
            }
        });
    }
}

QString MainWindow::restartFromZeroText(const JobSummary &job)
{
    if (job.restartReason == QStringLiteral("last_modified")) {
        // File modified on server prompt: Yes discards partial bytes, No keeps them.
        return tr("The file last modified date has been changed on the server.\n"
                  "Would you like to download this file from the beginning?");
    }
    if (job.restartReason == QStringLiteral("corruption")) {
        // Seam mismatch prompt: the 64-byte resume-seam check failed three times. Yes starts over,
        // No keeps the partial bytes (ADR-0078).
        return tr("Cannot download this file, maybe this server doesn't support download resume. "
                  "Would you like to download the file from the beginning?");
    }
    // Non-resumable server prompt (also the fallback when an older host omits `restart_reason`).
    return tr("When trying to resume the download, Anchor got a response from "
              "the server that it doesn't support resuming the download.\n\n"
              "It's possible that it's a temporary error of the server, and you "
              "will be able to resume the file at a later time, but at this time "
              "Anchor can download this file from the beginning.\n\n"
              "Do you want to download this file from the beginning?");
}

void MainWindow::promptRestartFromZero(const QVector<JobSummary> &jobs)
{
    QStringList waiting;
    for (const JobSummary &job : jobs) {
        const bool needsRestart = job.state == QStringLiteral("NeedsRestart");
        if (!needsRestart) {
            m_restartPrompted.remove(job.id);
            continue;
        }
        if (!m_restartPrompted.contains(job.id)) {
            m_restartPrompted.insert(job.id);
            waiting.append(job.id);
        }
    }

    // Defer until the feed handler returns because the restart confirmation dialog is modal.
    for (const QString &id : waiting) {
        QTimer::singleShot(0, this, [this, id] {
            const JobSummary *job = findJob(id);
            if (!job || job->state != QStringLiteral("NeedsRestart")) {
                return;
            }

            QMessageBox box(this);
            box.setWindowTitle(job->fileName);
            box.setIcon(job->restartReason == QStringLiteral("ranges")
                            ? QMessageBox::Question
                            : QMessageBox::Information);
            box.setText(MainWindow::restartFromZeroText(*job));
            box.setStandardButtons(QMessageBox::Yes | QMessageBox::No);
            box.setDefaultButton(QMessageBox::Yes);
            const bool restart = raiseAlertBox(box) == QMessageBox::Yes;
            const bool corruption = job->restartReason == QStringLiteral("corruption");

            m_client->restartJob(job->id, restart,
                                 [](const QString &, const QString &error) {
                                     if (!error.isEmpty()) {
                                         qWarning().noquote()
                                             << "restart answer failed:" << error;
                                     }
                                 });
            if (!restart && corruption) {
                // Choosing No pauses the job and closes its progress window (not an abort: partial
                // bytes stay on disk, and a later Resume asks again). ADR-0078.
                closeDownloadWindow(job->id);
            }
        });
    }
}

void MainWindow::promptNotices(const QVector<JobSummary> &jobs)
{
    QStringList waiting;
    for (const JobSummary &job : jobs) {
        if (job.notice.isEmpty()) {
            continue;
        }
        if (!m_noticePrompted.contains(job.id)) {
            m_noticePrompted.insert(job.id);
            waiting.append(job.id);
        }
    }

    // Informational notices after automatic collapse or restart; shown as plain message boxes.
    for (const QString &id : waiting) {
        QTimer::singleShot(0, this, [this, id] {
            const JobSummary *job = findJob(id);
            if (!job || job->notice.isEmpty()) {
                return;
            }
            const bool restarted = job->notice == QStringLiteral("from_beginning");
            QMessageBox box(this);
            box.setWindowTitle(job->fileName);
            box.setIcon(QMessageBox::Information);
            box.setText(restarted
                            ? tr("Anchor started to download the file from the beginning because "
                                 "newly received data did not match the data already downloaded.")
                            : tr("Anchor continued the file using one connection because newly "
                                 "received data in several connections did not match the same "
                                 "data downloaded earlier.\n\nThe bytes already downloaded were "
                                 "kept."));
            box.setStandardButtons(QMessageBox::Ok);
            raiseAlertBox(box);
        });
    }
}
