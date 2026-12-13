#include "RefreshWaitDialog.h"

#include "Icons.h"

#include <QFileInfo>
#include <QHBoxLayout>
#include <QLabel>
#include <QPushButton>
#include <QUrl>
#include <QVBoxLayout>

RefreshWaitDialog::RefreshWaitDialog(const QString &jobId, const QString &fileName, QWidget *parent)
    : QDialog(parent)
    , m_jobId(jobId)
    , m_fileName(fileName)
{
    // Modeless top-level waiting window.
    // The waiting window must stay above the browser page the user is about to use. It is the one
    // refresh surface that remains on screen while the user finds and re-clicks the file.
    setWindowFlags(Qt::Window | Qt::CustomizeWindowHint | Qt::WindowTitleHint
                   | Qt::WindowSystemMenuHint | Qt::WindowCloseButtonHint
                   | Qt::WindowStaysOnTopHint);
    setModal(false);
    setAttribute(Qt::WA_DeleteOnClose);
    setWindowTitle(tr("Waiting for new data"));
    setWindowIcon(Icons::brandIcon());
    resize(380, 105);

    auto *root = new QVBoxLayout(this);
    root->setContentsMargins(12, 10, 12, 10);
    root->setSpacing(10);

    m_messageLabel = new QLabel(waitingBodyText(fileName), this);
    m_messageLabel->setWordWrap(true);
    m_messageLabel->setTextInteractionFlags(Qt::TextSelectableByMouse);
    root->addWidget(m_messageLabel, 1);

    auto *buttons = new QHBoxLayout;
    buttons->addStretch(1);

    m_stopButton = new QPushButton(tr("Stop waiting"), this);
    m_stopButton->setDefault(true);
    buttons->addWidget(m_stopButton);

    m_pasteButton = new QPushButton(tr("Paste address..."), this);
    buttons->addWidget(m_pasteButton);

    buttons->addStretch(1);
    root->addLayout(buttons);

    connect(m_stopButton, &QPushButton::clicked, this, [this] {
        emit stopWaitingRequested();
        close();
    });
    connect(m_pasteButton, &QPushButton::clicked, this, &RefreshWaitDialog::pasteAddressRequested);
}

void RefreshWaitDialog::reject()
{
    emit stopWaitingRequested();
    QDialog::reject();
}

bool RefreshWaitDialog::expiryPromptWarranted(const JobSummary *previous,
                                              const JobSummary &current)
{
    // Raise the expired-link box on transition into a source result, whether the download was
    // running with bytes on disk or came from a paused row being resumed (Case A
    // and Case B). The first frame is only a baseline: a job restored already stopped with its
    // expiry sentence does not pop a box simply because the app started.
    if (!current.sourceResult() || !previous) {
        return false;
    }
    if (!previous->sourceResult()) {
        return true;
    }
    // A second Resume can fail inside one host frame (source result -> Downloading -> source
    // result with no intermediate poll). The engine stamps `last_activated` on every new attempt,
    // so a changed stamp is a new failure that deserves a new box.
    return previous->lastActivated != current.lastActivated;
}

QString RefreshWaitDialog::resolveTargetUrl(const JobSummary &job, bool *hasOriginPage)
{
    // Lookup priority: the parent web page, then the Referer, then the download's own address.
    auto usable = [](const QString &value) {
        const QString trimmed = value.trimmed();
        return !trimmed.isEmpty()
            && trimmed.compare(QStringLiteral("Unknown"), Qt::CaseInsensitive) != 0;
    };
    for (const QString &candidate : {job.originPage, job.referer}) {
        if (usable(candidate)) {
            if (hasOriginPage) {
                *hasOriginPage = true;
            }
            return candidate.trimmed();
        }
    }
    if (hasOriginPage) {
        *hasOriginPage = false;
    }
    return job.url.trimmed();
}

QString RefreshWaitDialog::confirmationText(bool hasOriginPage)
{
    if (hasOriginPage) {
        return tr("ADM will open a web page in your browser where it captured this download. "
                  "Please start the download of the same file from your browser again, and ADM "
                  "will try to capture a new address or new session data to resume this download");
    }
    return tr("Please start the download of the same file from your browser manually, and ADM "
              "will try to capture a new address or new session data to resume this download");
}

QString RefreshWaitDialog::expiredText(const QString &fileName)
{
    // Header, file name, diagnosis, then the action that OK triggers; Paste belongs to the waiting
    // window while this prompt only offers OK and Cancel.
    return tr("Cannot resume downloading the file:\n"
              "%1\n"
              "It's possible that the address of the file is not valid anymore or your session "
              "has expired.\n"
              "\n"
              "ADM will open a web page in your browser where it captured this download. Please "
              "start the download of the same file from your browser again, and ADM will try to "
              "capture a new address or new session data to resume this download")
        .arg(fileName);
}

QString RefreshWaitDialog::concurrencyGuardText()
{
    return tr("ADM is waiting for a new address for another expired download. Only one expired "
              "download should use this feature at the same time.");
}

QString RefreshWaitDialog::waitingBodyText(const QString &fileName)
{
    return tr("ADM is waiting for the new address to resume the file:\n%1").arg(fileName);
}

QString RefreshWaitDialog::spliceAddress(const QString &url, const QString &finalUrl)
{
    // Copy the incoming handoff's download address into the waiting task and route that task to it
    // (ADR-0043). For a browser handoff that is the post-redirect address whose response headers
    // arrived; re-requesting an initial one-shot chain link would return a web page instead of a
    // file.
    return finalUrl.isEmpty() ? url : finalUrl;
}

bool RefreshWaitDialog::candidateMatchesAutomatically(const JobSummary &waitingJob,
                                                      const QString &candidateUrl,
                                                      const QString &candidateFileName)
{
    // The file name is the only silent match. A shared host is not: a site serves many files, and
    // accepting one of those would splice the wrong address and overwrite a different download, so
    // non-matching names on the same host must confirm. A re-signed link keeps its file name even
    // when the address moves to another site, which is the refresh case that must stay silent.
    const QString waitingName = QFileInfo(waitingJob.fileName).fileName().trimmed();
    if (waitingName.isEmpty()) {
        return false;
    }
    QString incomingName = QFileInfo(candidateFileName).fileName().trimmed();
    if (incomingName.isEmpty()) {
        incomingName = QFileInfo(QUrl(candidateUrl).path()).fileName().trimmed();
    }
    return !incomingName.isEmpty() && waitingName.compare(incomingName, Qt::CaseInsensitive) == 0;
}
