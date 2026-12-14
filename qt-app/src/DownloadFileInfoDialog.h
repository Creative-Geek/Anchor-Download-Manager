#pragma once

#include "AddTypes.h"

#include <QDialog>
#include <QJsonObject>

#include <functional>

class HostClient;
class QCheckBox;
class QComboBox;
class QLabel;
class QLineEdit;
class QPushButton;

/// "Download File Info" dialog template.
class DownloadFileInfoDialog : public QDialog {
    Q_OBJECT
public:
    /// What the dialog did, so the caller can select a row or open a file (ADR-0020).
    enum class Outcome {
        None,
        Added,
        Resumed,
        ShowCompleted,
    };

    /// `remainingBytesForJob` answers `total - downloaded` for a job id; ADR-0020's preflight
    /// counts what a resume still needs rather than the whole file.
    ///
    /// `hostSettings` is the host's last complete `settings` reply. Its `default_download_dir` is
    /// the root this dialog opens at (one folder, not a default plus a remembered one), and the
    /// same object is the base of the update "Remember this path" sends back.
    ///
    /// `hasOurEntryForTarget` answers whether a download of ours already targets a folder and
    /// name; the dialog passes the job it started itself as `excludeJobId`, because that row is
    /// not another download to warn about.
    DownloadFileInfoDialog(HostClient *client, const QString &url,
                           const QJsonObject &headers = {}, const QString &cookies = {},
                           const QString &prefillFileName = {},
                           const QString &prefillDestDir = {},
                           const QJsonObject &hostSettings = {},
                           std::function<std::optional<qint64>(const QString &jobId)>
                               remainingBytesForJob = {},
                           std::function<bool(const QString &destDir, const QString &fileName,
                                              const QString &excludeJobId)>
                               hasOurEntryForTarget = {},
                           const QString &originPage = {},
                           bool fromBrowser = false,
                           const QString &finalUrl = {},
                           std::optional<qint64> prefillSize = std::nullopt,
                           const QString &preResolvedPolicy = {},
                           const QString &displayUrl = {}, QWidget *parent = nullptr,
                           const QStringList &segmentUrls = {},
                           const QList<double> &segmentDurations = {},
                           std::optional<QString> postData = std::nullopt,
                           std::optional<QString> postContentType = std::nullopt,
                           std::optional<QString> priorPostData = std::nullopt,
                           std::optional<QString> priorPostContentType = std::nullopt);

    Outcome outcome() const { return m_outcome; }
    QString outcomeJobId() const { return m_outcomeJobId; }
    QString outcomeFilePath() const { return m_outcomeFilePath; }
    /// The capture URL, for the provisional job a just-added download window starts from.
    QString url() const { return m_url; }
    QString finalUrl() const { return m_finalUrl; }
    /// The live fields as edited in the dialog, for the duplicate-while-open check (P-29).
    QString currentDestDir() const { return m_destDir; }
    QString currentFileName() const { return m_fileName; }
    /// The target the accepted add used, so the caller can open its download window before the
    /// first job poll lands.
    QString pendingDestDir() const { return m_pendingDestDir; }
    QString pendingFileName() const { return m_pendingFileName; }
    /// True when the add used `Download Later`, which does not open a download progress window.
    bool pausedOnAdd() const { return m_pendingPaused; }
    /// The job row the host returned with the add (or with the dialog-time add at open). It
    /// already carries the probe's size and the final name, so the download window does not
    /// open with `(unknown)` while it waits for the first change-feed frame.
    QJsonObject addedJob() const { return m_addedJob; }
    /// True when the job was created at dialog open and Start applied its choices with
    /// `adopt_job`; that row's name/folder are stale and the dialog's pending values win.
    bool createdAtOpen() const { return m_createdAtOpen; }
    /// The job this dialog created when it opened, while it still exists. The main window uses
    /// it to defer that job's completion dialog until the dialog is answered (P-37).
    QString provisionalJobId() const { return m_provisionalJobId; }
    /// Fills the size panel when the running job learns its total. The job's total wins over a
    /// browser handoff's prefill, which is only the placeholder until then (ADR-0033, ADR-0107).
    void applyLiveSize(std::optional<qint64> bytes);

private slots:
    void browse();
    void startDownload();
    void downloadLater();
    void onProbeFinished(const ProbeResult &result);
    void onTargetChecked(const TargetCheck &check);
    /// The answer to the check that runs before the dialog-time job is created: a name taken by
    /// a file that is not ours is numbered here, before the job exists.
    void onOpeningTargetChecked(const TargetCheck &check);
    void onJobAdded(const QString &jobId);
    void onJobResumed(const QString &jobId);
    /// The dialog-time add's answer: names the job and fills what the transfer already knows.
    void onProvisionalAdded(const QString &jobId, const QJsonObject &job, const QString &error);

protected:
    /// Cancelling the Add dialog cancels the download it started when immediate-start is enabled.
    void reject() override;

private:
    void submit(bool paused);
    /// Sends `check_target` with the pending destination and asks what to do with it. Split out
    /// so Start can first ask whether the dialog-time job is already complete (P-37).
    void checkTarget();
    /// A `check_target` or `add_job` failure that belongs to this dialog: unlock it and say why.
    void showSubmitError(const QString &message);
    void setSubmitting(bool submitting);
    bool confirmLowSpace(std::optional<qint64> neededBytes,
                         std::optional<qint64> freeSpace);
    void setStatus(const QString &text, bool error = false);
    void setFileName(const QString &fileName);
    void setDestDir(const QString &destDir);
    void setProbedSize(std::optional<qint64> bytes);
    void updateSaveAsText();
    /// Keeps the right-hand icon/size panel in step with the name and the probe.
    void updateFilePanel();
    /// Updates the Remember label, its enabled state and the folder it displays for the selected
    /// category. The box is visible for every category; only General may write today (P-19).
    void updateRememberState();
    /// Sends the host the default folder this add used, so "Remember this path" overwrites the
    /// one stored default download folder. The guards —
    /// unticked box, no folder, an incomplete settings reply — are `AddFlow::rememberedPathUpdate`.
    void rememberGeneralPathOnHost();
    QString baseDownloadDir() const;
    QString categoryDir(int index) const;
    /// Creates the job the moment the dialog opens (the option is on): its first request is the
    /// transfer, in the folder the dialog is showing (P-37).
    void createProvisionalJob();
    /// Abandons the dialog-time job and its part file, for Cancel or a resume of another job.
    void cancelProvisional();

    HostClient *m_client = nullptr;
    std::function<std::optional<qint64>(const QString &jobId)> m_remainingBytesForJob;
    std::function<bool(const QString &destDir, const QString &fileName,
                       const QString &excludeJobId)>
        m_hasOurEntryForTarget;
    QString m_url;
    QJsonObject m_headers;
    QString m_cookies;
    /// The page the capture came from (parent web page); travels with the add so
    /// "Refresh download address" can reopen it later.
    QString m_originPage;
    /// Whether this dialog came from a browser handoff (a capture), which is what decides that
    /// the option-off path sends nothing before Start.
    bool m_fromBrowser = false;
    /// Where the browser's redirect chain ended, when the handoff knew it.
    QString m_finalUrl;
    QStringList m_segmentUrls;
    QList<double> m_segmentDurations;
    std::optional<QString> m_postData;
    std::optional<QString> m_postContentType;
    std::optional<QString> m_priorPostData;
    std::optional<QString> m_priorPostContentType;
    QJsonObject m_hostSettings;

    QLineEdit *m_urlEdit = nullptr;
    QComboBox *m_category = nullptr;
    QLineEdit *m_saveAs = nullptr;
    QLineEdit *m_description = nullptr;
    QCheckBox *m_rememberPath = nullptr;
    QLineEdit *m_rememberPathEdit = nullptr;
    QLabel *m_fileIcon = nullptr;
    QLabel *m_sizeLabel = nullptr;
    QPushButton *m_browseButton = nullptr;
    QPushButton *m_startButton = nullptr;
    QPushButton *m_laterButton = nullptr;
    QPushButton *m_cancelButton = nullptr;

    std::optional<qint64> m_probedSize;
    /// A URL-duplicate choice already made before this dialog opened (`rename`/`overwrite`).
    /// Start applies it without asking the file-exists question a second time.
    QString m_preResolvedPolicy;
    /// The last successful probe, replayed to `add_job` so the job does not ask the server again.
    std::optional<ProbeResult> m_probe;
    /// The job this dialog created when it opened (P-37). Empty with the option off, before the
    /// add lands, or when the host is away — Start then creates the job itself.
    QString m_provisionalJobId;
    bool m_startImmediately = true;
    bool m_createdAtOpen = false;
    /// The dialog-time add is in flight: Start waits for its row rather than adding a second job.
    bool m_provisionalPending = false;
    /// The dialog was dismissed before the add answered; the row it creates must be cancelled.
    bool m_rejected = false;
    bool m_probing = false;
    bool m_submitting = false;
    /// The General box's own state, kept when the category changes and the box is disabled for a
    /// category that has no storage yet. It is what the next General selection restores.
    bool m_rememberGeneralChecked = true;
    bool m_fileNameEdited = false;
    bool m_destDirEdited = false;
    QString m_destDir;
    QString m_fileName;
    QString m_pendingDestDir;
    QString m_pendingFileName;
    /// The host's job row from the add answer; the download window's first paint uses it.
    QJsonObject m_addedJob;
    bool m_pendingPaused = false;
    Outcome m_outcome = Outcome::None;
    QString m_outcomeJobId;
    QString m_outcomeFilePath;
};
