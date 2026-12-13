#include "DownloadFileInfoDialog.h"

#include "AddFlow.h"
#include "DuplicateDialog.h"
#include "HostClient.h"
#include "Log.h"

#include <QCheckBox>
#include <QComboBox>
#include <QDir>
#include <QFile>
#include <QFileInfo>
#include <QLineEdit>
#include <QMessageBox>
#include <QPointer>
#include <QPushButton>
#include <QSettings>
#include <QSignalBlocker>
#include <QTimer>

void DownloadFileInfoDialog::startDownload()
{
    submit(false);
}

/// The option that starts the download with the dialog (P-37). The add carries the name the
/// handoff knew and no probe, so the job's first request is the transfer itself.
void DownloadFileInfoDialog::createProvisionalJob()
{
    if (!m_provisionalJobId.isEmpty() || !m_client->isConnected()) {
        return;
    }
    AddRequest request;
    request.url = m_url;
    request.destDir = m_destDir;
    request.fileName = m_fileName;
    request.headers = m_headers;
    request.cookies = m_cookies;
    request.originPage = m_originPage;
    request.finalUrl = m_finalUrl;
    request.totalSize = m_probedSize;
    request.startImmediately = true;
    request.dialogCap = true;
    request.segmentUrls = m_segmentUrls;
    request.segmentDurations = m_segmentDurations;
    request.postData = m_postData;
    request.postContentType = m_postContentType;
    request.priorPostData = m_priorPostData;
    request.priorPostContentType = m_priorPostContentType;

    m_createdAtOpen = true;
    m_provisionalPending = true;
    setStatus(tr("Connecting..."));
    qInfo().noquote() << "dialog-time download for" << Log::redactUrl(m_url) << "in"
                      << QDir::toNativeSeparators(m_destDir);

    QPointer<DownloadFileInfoDialog> self(this);
    m_client->addJob(request, [self](const QString &jobId, const QJsonObject &job,
                                     const QString &error) {
        if (self) {
            self->onProvisionalAdded(jobId, job, error);
        }
    });
}

void DownloadFileInfoDialog::onProvisionalAdded(const QString &jobId, const QJsonObject &job,
                                                const QString &error)
{
    if (!error.isEmpty()) {
        // The dialog stays usable: Start falls back to creating the job itself.
        m_createdAtOpen = false;
        m_provisionalPending = false;
        setStatus(tr("The download could not start: %1").arg(error), true);
        return;
    }
    m_provisionalPending = false;
    m_addedJob = job;
    if (m_rejected) {
        // The user dismissed the dialog while the add was in flight: the row it just created
        // must not outlive it.
        m_client->cancelJob(jobId);
        m_client->removeJob(jobId, false);
        return;
    }
    m_provisionalJobId = jobId;
    const QString name = job.value(QStringLiteral("file_name")).toString();
    if (!name.isEmpty() && !m_fileNameEdited) {
        setFileName(name);
    }
    const QJsonValue total = job.value(QStringLiteral("total"));
    if (total.isDouble()) {
        setProbedSize(static_cast<qint64>(total.toDouble()));
    }
    setStatus(tr("Downloading..."));

    // The feed usually fills the size as soon as the transfer learns the total; this read is a
    // fallback for a frame that raced the add reply. It uses the same live-total-wins rule.
    QPointer<DownloadFileInfoDialog> self(this);
    const QString id = jobId;
    QTimer::singleShot(700, this, [self, id] {
        if (!self || self->m_provisionalJobId != id) {
            return;
        }
        self->m_client->getJob(id, [self](const QJsonObject &detail, const QString &err) {
            if (!self || !err.isEmpty() || self->m_provisionalJobId.isEmpty()) {
                return;
            }
            const QJsonValue total = detail.value(QStringLiteral("total"));
            if (total.isDouble()) {
                self->applyLiveSize(static_cast<qint64>(total.toDouble()));
            }
        });
    });
}

void DownloadFileInfoDialog::cancelProvisional()
{
    if (m_provisionalJobId.isEmpty()) {
        return;
    }
    const QString id = m_provisionalJobId;
    m_provisionalJobId.clear();
    m_createdAtOpen = false;
    qInfo().noquote() << "cancelling the dialog-time download" << id;
    // Cancel removes the part file; remove drops the row but keeps a file that already
    // published (a download that finished while the dialog was still open).
    m_client->cancelJob(id);
    m_client->removeJob(id, false);
}

void DownloadFileInfoDialog::reject()
{
    m_rejected = true;
    if (m_outcome == Outcome::None) {
        cancelProvisional();
    }
    QDialog::reject();
}

void DownloadFileInfoDialog::downloadLater()
{
    submit(true);
}

void DownloadFileInfoDialog::onProbeFinished(const ProbeResult &result)
{
    m_probing = false;
    setProbedSize(result.totalLen);
    m_probe = result.succeeded() ? std::optional<ProbeResult>(result) : std::nullopt;

    qInfo().noquote() << "probe finished for" << Log::redactUrl(m_url)
                      << "size" << (result.totalLen ? QString::number(*result.totalLen)
                                                    : QStringLiteral("unknown"))
                      << "resumable" << result.rangesHonoured
                      << "error" << result.error;

    if (!result.error.isEmpty()) {
        setStatus(tr("The server did not answer the probe: %1").arg(result.error), true);
    } else {
        setStatus(tr("The server supports resuming: %1")
                      .arg(result.rangesHonoured ? tr("yes") : tr("no")));
    }

    if (!result.fileName.isEmpty() && !m_fileNameEdited) {
        setFileName(result.fileName);
        const int category = static_cast<int>(AddFlow::categoryForFileName(result.fileName));
        if (m_category->currentIndex() != category) {
            const QSignalBlocker blocker(m_category);
            m_category->setCurrentIndex(category);
            updateRememberState();
        }
        if (!m_destDirEdited) {
            setDestDir(categoryDir(category));
        }
    }
}

void DownloadFileInfoDialog::onOpeningTargetChecked(const TargetCheck &check)
{
    // Pre-resolve collisions before drawing the add dialog so Save As already shows the numbered
    // name and nothing extra is asked.
    if (!check.destDir.isEmpty()) {
        setDestDir(check.destDir);
    }
    const bool ours = !check.resumableJobId.isEmpty()
        || (m_hasOurEntryForTarget
            && m_hasOurEntryForTarget(m_destDir, m_fileName, QString()));
    if (AddFlow::targetActionFor(check, ours, ThirdChoice::None)
        == AddFlow::TargetAction::Numbered) {
        qInfo().noquote() << "the target name is taken by a file that is not ours; saving as"
                          << check.suggestedName;
        setFileName(check.suggestedName);
    }
    createProvisionalJob();
}

void DownloadFileInfoDialog::onTargetChecked(const TargetCheck &result)
{
    if (!m_submitting) {
        return;
    }

    TargetCheck check = result;
    // The job this dialog started owns the target it is writing to. Resuming it is not a choice,
    // and the duplicate dialog must not present it as another download (P-37).
    if (!m_provisionalJobId.isEmpty() && check.resumableJobId == m_provisionalJobId) {
        check.resumableJobId.clear();
    }

    if (!check.destDir.isEmpty()) {
        m_pendingDestDir = check.destDir;
    }
    if (!check.fileName.isEmpty()) {
        m_pendingFileName = check.fileName;
    }

    const ThirdChoice third = AddFlow::thirdChoiceFor(check, m_probedSize);
    // The job this dialog started is not another download. Excluding its own row is what keeps a
    // first-ever download from being described as "already in your download list".
    const bool ownedByUs = !check.resumableJobId.isEmpty()
        || (m_hasOurEntryForTarget
            && m_hasOurEntryForTarget(m_pendingDestDir, m_pendingFileName, m_provisionalJobId));

    qInfo().noquote() << "destination checked:" << QDir::toNativeSeparators(
                             QDir(m_pendingDestDir).filePath(m_pendingFileName))
                      << "exists" << check.exists
                      << "third choice" << static_cast<int>(third)
                      << "ours" << ownedByUs;

    QString policy = m_preResolvedPolicy;
    bool policyFromDialog = false;
    const AddFlow::TargetAction action = AddFlow::targetActionFor(check, ownedByUs, third);
    if (policy.isEmpty() && action == AddFlow::TargetAction::Numbered) {
        // A file on disk that no download of ours targets is not a duplicate download: number it
        // (`_2`, `_3`, ...) and ask nothing. Asking here is what made a first-ever download look like
        // a repeat.
        qInfo().noquote() << "the target name is taken by a file that is not ours; using"
                          << check.suggestedName;
        m_pendingFileName = check.suggestedName;
        policy = QStringLiteral("rename");
    } else if (policy.isEmpty() && action == AddFlow::TargetAction::Ask) {
        DuplicateDialog duplicate(check, third, ownedByUs, this);
        if (duplicate.exec() != QDialog::Accepted) {
            setSubmitting(false);
            setStatus(tr("Ready."));
            return;
        }
        policy = duplicate.policy();
        policyFromDialog = true;
    }

    if (policyFromDialog && policy == QStringLiteral("rename")
        && !check.suggestedName.isEmpty() && check.suggestedName != m_pendingFileName) {
        // The question is answered at Start; the running job must take the numbered name now,
        // not at publication time (ADR-0101). This is what made the row and the file disagree
        // until the download finished.
        qInfo().noquote() << "the duplicate dialog chose a numbered copy; using"
                          << check.suggestedName;
        m_pendingFileName = check.suggestedName;
    }

    if (policy == QStringLiteral("show")) {
        // ADR-0026 (refining ADR-0020 decision 2): the caller selects the completed row and
        // opens the completion dialog; a matching file with no row stays the open-the-file fallback.
        cancelProvisional();
        m_outcome = Outcome::ShowCompleted;
        m_outcomeFilePath = QDir(m_pendingDestDir).filePath(m_pendingFileName);
        m_submitting = false;
        accept();
        return;
    }

    if (policy == QStringLiteral("resume")) {
        if (check.resumableJobId.isEmpty()) {
            showSubmitError(tr("There is nothing to resume."));
            return;
        }
        // ADR-0020: the space preflight on a resume counts total - downloaded. ADR-0097: the
        // answer's `resumable_remaining` is that figure with the part file's real allocation
        // subtracted, which is exact for a sparse file and for one created before the change.
        const std::optional<qint64> needed = check.resumableRemaining
            ? check.resumableRemaining
            : (m_remainingBytesForJob ? m_remainingBytesForJob(check.resumableJobId)
                                      : m_probedSize);
        if (!confirmLowSpace(needed, check.freeSpace)) {
            setSubmitting(false);
            setStatus(tr("Ready."));
            return;
        }
        m_outcome = Outcome::Resumed;
        m_outcomeJobId = check.resumableJobId;
        setStatus(tr("Resuming the download..."));
        // The dialog-time transfer is the duplicate: it goes, and the older one continues.
        cancelProvisional();
        QPointer<DownloadFileInfoDialog> self(this);
        m_client->resumeJob(check.resumableJobId,
                            [self](const QString &jobId, const QString &error) {
                                if (!self || !self->isVisible()) {
                                    return;
                                }
                                if (!error.isEmpty()) {
                                    self->showSubmitError(error);
                                    return;
                                }
                                self->onJobResumed(jobId);
                            });
        return;
    }

    if (!confirmLowSpace(check.partRemaining ? check.partRemaining : m_probedSize,
                         check.freeSpace)) {
        setSubmitting(false);
        setStatus(tr("Ready."));
        return;
    }

    if (!m_provisionalJobId.isEmpty() && policy == QStringLiteral("overwrite")) {
        // The job already exists, so the policy cannot travel with the add: do what the add
        // would have. A previous attempt of ours that owns the target goes first, then the
        // file itself, so publish finds the name free.
        if (!check.resumableJobId.isEmpty()) {
            m_client->removeJob(check.resumableJobId, true);
        }
        const QString target = QDir(m_pendingDestDir).filePath(m_pendingFileName);
        if (QFile::exists(target) && !QFile::remove(target)) {
            showSubmitError(tr("The existing file could not be replaced."));
            return;
        }
    }

    if (!m_provisionalJobId.isEmpty()) {
        // The dialog started this download; Start only applies the choices to it, and the
        // transfer keeps the connection it already has (P-37).
        qInfo().noquote() << "adopting the dialog-time job" << m_provisionalJobId
                          << "policy" << (policy.isEmpty() ? QStringLiteral("none") : policy);
        setStatus(m_pendingPaused ? tr("Queueing the download...")
                                  : tr("Starting the download..."));
        QPointer<DownloadFileInfoDialog> self(this);
        m_client->adoptJob(m_provisionalJobId, m_pendingDestDir, m_pendingFileName,
                           m_pendingPaused, [self](const QString &jobId, const QString &error) {
                               if (!self || !self->isVisible()) {
                                   return;
                               }
                               if (!error.isEmpty()) {
                                   self->showSubmitError(error);
                                   return;
                               }
                               self->onJobAdded(jobId);
                           });
        return;
    }

    AddRequest request;
    request.url = m_url;
    request.destDir = m_pendingDestDir;
    request.fileName = m_pendingFileName;
    request.headers = m_headers;
    request.cookies = m_cookies;
    request.originPage = m_originPage;
    request.finalUrl = m_finalUrl;
    request.existsPolicy = policy;
    request.paused = m_pendingPaused;
    request.probe = m_probe;
    request.totalSize = m_probedSize;
    // Start creates the job itself only when the dialog did not (the option is off, the host
    // was away at open, or the dialog-time add failed): its first request is the transfer.
    request.startImmediately = true;
    request.segmentUrls = m_segmentUrls;
    request.segmentDurations = m_segmentDurations;
    request.postData = m_postData;
    request.postContentType = m_postContentType;
    request.priorPostData = m_priorPostData;
    request.priorPostContentType = m_priorPostContentType;

    qInfo().noquote() << (m_pendingPaused ? "queueing" : "starting")
                      << QDir::toNativeSeparators(
                             QDir(m_pendingDestDir).filePath(m_pendingFileName))
                      << "policy" << (policy.isEmpty() ? QStringLiteral("none") : policy);

    m_outcome = Outcome::Added;
    setStatus(m_pendingPaused ? tr("Adding the download to the queue...")
                              : tr("Starting the download..."));
    QPointer<DownloadFileInfoDialog> self(this);
    m_client->addJob(request, [self](const QString &jobId, const QJsonObject &job,
                                     const QString &error) {
        if (!self || !self->isVisible()) {
            return;
        }
        if (!error.isEmpty()) {
            self->showSubmitError(error);
            return;
        }
        self->m_addedJob = job;
        self->onJobAdded(jobId);
    });
}

bool DownloadFileInfoDialog::confirmLowSpace(std::optional<qint64> neededBytes,
                                             std::optional<qint64> freeSpace)
{
    if (!neededBytes || *neededBytes <= 0 || !freeSpace || *freeSpace >= *neededBytes) {
        return true;
    }

    const QFileInfo destination(m_pendingDestDir);
    const QString drive = destination.absolutePath().left(2);
    QMessageBox box(this);
    box.setWindowTitle(tr("ADM"));
    box.setIcon(QMessageBox::Warning);
    box.setText(tr("The size of %1 is %2 bytes.\n\nThere is no disk space left on drive "
                   "'%3' where you want to save this file.\n\nIf you don't free some disk "
                   "space while downloading, the file will be saved in a temporary "
                   "directory as %4")
                    .arg(m_pendingFileName)
                    .arg(*neededBytes)
                    .arg(drive, QDir(m_pendingDestDir)
                                   .filePath(m_pendingFileName + QStringLiteral(".anchor"))));
    QPushButton *continueButton =
        box.addButton(tr("Continue anyway"), QMessageBox::AcceptRole);
    box.addButton(QMessageBox::Cancel);
    box.exec();
    return box.clickedButton() == continueButton;
}

void DownloadFileInfoDialog::onJobAdded(const QString &jobId)
{
    if (!m_submitting) {
        return;
    }
    m_outcomeJobId = jobId;
    m_outcome = Outcome::Added;
    m_submitting = false;
    qInfo().noquote() << "job added:" << jobId;
    accept();
}

void DownloadFileInfoDialog::onJobResumed(const QString &jobId)
{
    if (!m_submitting) {
        return;
    }
    if (m_outcome == Outcome::Resumed) {
        m_outcomeJobId = jobId;
    }
    m_submitting = false;
    qInfo().noquote() << "job resumed:" << jobId;
    accept();
}

void DownloadFileInfoDialog::showSubmitError(const QString &message)
{
    setSubmitting(false);
    setStatus(message, true);
    QMessageBox::warning(this, tr("ADM"), message);
}

void DownloadFileInfoDialog::submit(bool paused)
{
    if (m_submitting) {
        return;
    }
    if (m_provisionalPending) {
        // Start must not create a second job while the dialog-time one is still being created.
        setStatus(tr("Connecting..."));
        return;
    }

    qInfo().noquote() << (paused ? "Download Later pressed" : "Start Download pressed");

    QString path = m_saveAs->text().trimmed();
    if (path.isEmpty()) {
        QMessageBox::warning(this, tr("ADM"),
                             tr("Please enter a file name."));
        m_saveAs->setFocus();
        return;
    }

    path = QDir::fromNativeSeparators(path);
    path = QDir::isAbsolutePath(path) ? path : QDir(m_destDir).filePath(path);
    const bool directoryOnly = path.endsWith(QLatin1Char('/'))
        || QFileInfo(path).isDir();
    if (directoryOnly) {
        m_destDir = QDir(path).absolutePath();
        if (m_fileName.isEmpty()) {
            QMessageBox::warning(this, tr("ADM"),
                                 tr("Please enter a file name."));
            m_saveAs->setFocus();
            return;
        }
    } else {
        const QFileInfo info(path);
        m_destDir = info.absolutePath();
        m_fileName = info.fileName();
    }

    if (m_fileName.isEmpty()) {
        QMessageBox::warning(this, tr("ADM"),
                             tr("Please enter a file name."));
        m_saveAs->setFocus();
        return;
    }
    if (m_destDir.isEmpty()) {
        m_destDir = categoryDir(m_category->currentIndex());
    }
    updateSaveAsText();

    if (m_category->currentIndex() == static_cast<int>(AddFlow::Category::General)) {
        QSettings settings;
        settings.setValue(QStringLiteral("add/rememberGeneralPath"),
                          m_rememberPath->isChecked());
        if (m_rememberPath->isChecked()) {
            rememberGeneralPathOnHost();
        }
    }

    m_pendingDestDir = m_destDir;
    m_pendingFileName = m_fileName;
    m_pendingPaused = paused;
    setSubmitting(true);

    if (!m_provisionalJobId.isEmpty()) {
        // The dialog-time download may have finished while the dialog was open. Start must not
        // number the file it just published (the `_2` phantom) or adopt a completed job; it
        // reveals the completed download. A job that is still running goes through the normal
        // destination check.
        setStatus(tr("Checking the download..."));
        QPointer<DownloadFileInfoDialog> self(this);
        const QString jobId = m_provisionalJobId;
        m_client->getJob(jobId, [self, jobId](const QJsonObject &detail, const QString &error) {
            if (!self || !self->isVisible()) {
                return;
            }
            const QString state =
                error.isEmpty() ? detail.value(QStringLiteral("state")).toString() : QString();
            if (AddFlow::provisionalStartFor(true, state)
                == AddFlow::ProvisionalStart::ShowCompleted) {
                const JobSummary job = JobSummary::fromJson(detail);
                self->m_outcome = Outcome::ShowCompleted;
                self->m_outcomeJobId = jobId;
                self->m_outcomeFilePath = QDir(job.destDir).filePath(job.fileName);
                self->m_submitting = false;
                self->accept();
                return;
            }
            self->checkTarget();
        });
        return;
    }

    checkTarget();
}

void DownloadFileInfoDialog::checkTarget()
{
    setStatus(tr("Checking the destination..."));
    QPointer<DownloadFileInfoDialog> self(this);
    m_client->checkTarget(m_pendingDestDir, m_pendingFileName,
                          [self](const TargetCheck &check, const QString &error) {
                              if (!self || !self->isVisible()) {
                                  return;
                              }
                              if (!error.isEmpty()) {
                                  self->showSubmitError(error);
                                  return;
                              }
                              self->onTargetChecked(check);
                          },
                          m_provisionalJobId);
}
