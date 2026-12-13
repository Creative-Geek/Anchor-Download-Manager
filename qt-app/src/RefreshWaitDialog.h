#pragma once

#include "JobSummary.h"

#include <QDialog>
#include <QString>

class QLabel;
class QPushButton;

/// Modeless "Waiting for new data" window shown during "Refresh download address".
class RefreshWaitDialog : public QDialog {
    Q_OBJECT
public:
    explicit RefreshWaitDialog(const QString &jobId, const QString &fileName,
                               QWidget *parent = nullptr);

    QString jobId() const { return m_jobId; }
    QString fileName() const { return m_fileName; }
    QLabel *messageLabel() const { return m_messageLabel; }
    QPushButton *stopButton() const { return m_stopButton; }
    QPushButton *pasteButton() const { return m_pasteButton; }

    /// Origin URL resolution: Referer (or Parent Web Page) -> Download Address fallback.
    static QString resolveTargetUrl(const JobSummary &job, bool *hasOriginPage = nullptr);

    /// Confirmation MessageBox body (variant for known vs missing origin page/referer).
    static QString confirmationText(bool hasOriginPage);

    /// The expired-link error body: shown when an attempt ends on a source result before its
    /// progress window closes. The file name is the second line.
    static QString expiredText(const QString &fileName);

    /// Single-refresh concurrency guard alert.
    static QString concurrencyGuardText();

    /// Waiting window static body.
    static QString waitingBodyText(const QString &fileName);

    /// The address a refresh splices (ADR-0043): the address the browser ended on after
    /// redirects, never the page the chain started at. A handoff with no redirect carries no
    /// separate final address; its own URL is the address.
    static QString spliceAddress(const QString &url, const QString &finalUrl);

    /// Candidate matching verification: true when the captured browser handoff matches the waiting
    /// task by filename or domain without needing user confirmation.
    static bool candidateMatchesAutomatically(const JobSummary &waitingJob,
                                              const QString &candidateUrl,
                                              const QString &candidateFileName);

    /// True when a feed frame brings a job into a source result from any other condition. A row
    /// already stopped with its expiry sentence on the first frame is a baseline and does not
    /// prompt (ADR-0071).
    static bool expiryPromptWarranted(const JobSummary *previous, const JobSummary &current);

signals:
    void stopWaitingRequested();
    void pasteAddressRequested();

protected:
    void reject() override;

private:
    QString m_jobId;
    QString m_fileName;
    QLabel *m_messageLabel = nullptr;
    QPushButton *m_stopButton = nullptr;
    QPushButton *m_pasteButton = nullptr;
};
