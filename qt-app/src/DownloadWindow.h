#pragma once

#include "JobSummary.h"
#include "RateTracker.h"

#include <QElapsedTimer>
#include <QVector>
#include <QWidget>

class HostClient;
class PrimaryProgressBar;
class QCheckBox;
class QLabel;
class QPushButton;
class QSpinBox;
class QTabWidget;
class QTimer;
class QTreeWidget;
class SegmentProgressBar;
class SpeedGraphWidget;
class TaskbarProgress;

/// Modeless top-level download progress window (one per download).
///
/// Opens at 562x420 client, resizable (maximize included) down to a 480x260 client minimum, with
/// its own taskbar button. The tab control sits at the top and the Download status page owns the
/// metrics; the progress bar and buttons are frame-level below it, and the connection details
/// (caption, segment bar, table and speed graph) form a frame-level block below the buttons.
/// `<< Hide details` hides only that block. `Cancel` and the title-bar `X` are the same action:
/// pause the job (non-destructively) and close the window.
class DownloadWindow : public QWidget {
    Q_OBJECT
public:
    DownloadWindow(HostClient *client, const JobSummary &job, const QString &baseDownloadDir,
                   QWidget *parent = nullptr);

    QString jobId() const { return m_job.id; }

    /// Called from the main window's job poll with the freshest row for this job.
    void setJob(const JobSummary &job);

    /// Marks the server-name question as already answered for this job, so reopening the window
    /// does not ask it again. The main window owns the set because the download window is deleted
    /// on close.
    void setNameQuestionHandled(bool handled);

    /// The "Options on completion" choice, read by the main window before this window closes
    /// on completion so it knows whether to show the completion dialog.
    bool showCompleteDialog() const;

signals:
    /// Emitted as the window closes, so the main window can drop it from its map.
    void closing(const QString &jobId);
    /// The late server-name question was answered (Yes or No), so the main window can remember
    /// not to ask it again after this window is gone.
    void lateNameAnswered(const QString &jobId, const QString &serverName);

protected:
    void closeEvent(QCloseEvent *event) override;
    void showEvent(QShowEvent *event) override;

private slots:
    void toggleDetails();
    void togglePause();
    void cancelDownload();
    void onLimitToggled(bool enabled);
    void onLimitValueChanged(int kilobytes);
    void onGraphTick();

private:
    void buildUi();
    void refresh();
    void refreshTitle();
    void refreshMetrics();
    /// The Transfer rate text, including the `(Limited)` suffix while this job has a cap.
    QString displayedRate() const;
    void refreshConnections();
    void refreshButtons();
    void refreshSpeedLimiter();
    /// Late server-name prompt, shown over the download window when the transfer's response
    /// names the file differently from the name the job started with.
    void maybeAskLateName();
    void setExpanded(bool expanded);
    void applyOuterSize();
    void applySpeedLimit();
    /// Shows the Apply button only while the spinner holds a value the job does not have yet
    /// (and the limiter is ticked). Called on every edit and toggle, never on a timer.
    void updateLimitApplyButton();
    bool canPause() const;
    bool canResume() const;

    HostClient *m_client = nullptr;
    JobSummary m_job;
    /// The add dialog's root folder (the host's default download directory), used for the
    /// category the server's extension implies when Yes moves the file.
    QString m_baseDownloadDir;
    QVector<qint64> m_history;
    /// The displayed rate integrated over the graph's current one-second interval. The graph
    /// plots the mean, not one instant (ADR-0117).
    RateTracker::IntervalAverage m_speedAverage;
    QElapsedTimer m_speedClock;
    QString m_lastRate;
    QString m_lastTimeLeft;

    PrimaryProgressBar *m_progress = nullptr;
    QLabel *m_urlValue = nullptr;
    QLabel *m_statusValue = nullptr;
    QLabel *m_sizeCaption = nullptr;
    QLabel *m_sizeValue = nullptr;
    QLabel *m_downloadedValue = nullptr;
    QLabel *m_rateValue = nullptr;
    QLabel *m_timeLeftValue = nullptr;
    QLabel *m_resumeValue = nullptr;
    QPushButton *m_detailsButton = nullptr;
    QPushButton *m_pauseButton = nullptr;
    QPushButton *m_cancelButton = nullptr;
    QTabWidget *m_tabs = nullptr;
    QWidget *m_details = nullptr;
    SegmentProgressBar *m_segmentBar = nullptr;
    QTreeWidget *m_connectionsTable = nullptr;
    SpeedGraphWidget *m_graph = nullptr;

    QCheckBox *m_limitEnabled = nullptr;
    QSpinBox *m_limitValue = nullptr;
    QPushButton *m_applyLimit = nullptr;
    QLabel *m_limitRate = nullptr;
    QCheckBox *m_limitRemember = nullptr;
    QCheckBox *m_showComplete = nullptr;

    QTimer *m_graphTimer = nullptr;
    TaskbarProgress *m_taskbar = nullptr;
    bool m_expanded = true;
    bool m_limitApplying = false;
    /// The limit the job actually has, in bytes per second (0 = none). The Apply button is shown
    /// only while the spinner differs from it, so the field can be edited without taking effect.
    qint64 m_appliedLimit = 0;
    /// The question is modal and runs a nested event loop, during which the feed can call
    /// `setJob` again; this keeps one box on screen. `m_nameQuestionHandled` is carried across
    /// a reopened window by the main window.
    bool m_nameQuestionOpen = false;
    bool m_nameQuestionHandled = false;
    int m_expandedWidth = 0;
    int m_expandedHeight = 0;
};
