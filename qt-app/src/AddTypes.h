#pragma once

#include <QJsonObject>
#include <QMetaType>
#include <QString>
#include <QStringList>
#include <QtGlobal>

#include <optional>

/// The read-only answer from `probe` (docs/protocol.md 2.12).
struct ProbeResult {
    QString url;
    QString finalUrl;
    QString fileName;
    QString contentType;
    /// The raw `Content-Disposition`, replayed to `add_job` so the job does not probe again.
    QString contentDisposition;
    QString etag;
    QString lastModified;
    QString error;
    std::optional<qint64> totalLen;
    bool rangesHonoured = false;

    bool succeeded() const { return error.isEmpty(); }
};

/// The read-only answer from `check_target` (docs/protocol.md 2.8).
struct TargetCheck {
    QString destDir;
    QString fileName;
    QString suggestedName;
    QString resumableJobId;
    bool exists = false;
    std::optional<qint64> existingSize;
    std::optional<qint64> freeSpace;
    /// Bytes of the job's declared length not yet on the destination volume (ADR-0097): the
    /// part file's real allocation is subtracted. Empty when the request named no job.
    std::optional<qint64> partRemaining;
    /// The same figure for the job the check offers to resume.
    std::optional<qint64> resumableRemaining;
};

/// One browser handoff from `pop_prompt` (docs/protocol.md 2.13).
struct DownloadPrompt {
    QString id;
    QString url;
    QString fileName;
    QString destDir;
    QString cookies;
    QJsonObject headers;
    /// The page the capture came from (parent web page); empty for a typed URL.
    QString originPage;
    /// Where the browser's redirect chain ended, when the extension saw it (P-37).
    QString finalUrl;
    /// The browser's decoded total (`DownloadItem.totalBytes`), so the dialog can show it before
    /// any request. Zero means unknown.
    std::optional<qint64> size;
    QString mime;
    QStringList segmentUrls;
    QList<double> segmentDurations;
    /// Serialized POST request body captured by the extension, if applicable.
    std::optional<QString> postData;
    /// Content-Type of `postData`.
    std::optional<QString> postContentType;
    /// Original POST body preserved across a 301/302/303 downgrade to GET.
    std::optional<QString> priorPostData;
    /// Content-Type of `priorPostData`.
    std::optional<QString> priorPostContentType;
    /// Version the browser extension reported; empty for an old extension that sends none.
    QString extensionVersion;
    /// False when the host judged the extension older than itself. Older hosts omit the field,
    /// which parses as true.
    bool extensionOk = true;

    bool isValid() const { return !id.isEmpty(); }
};

/// What the duplicate dialog's third radio can do (ADR-0020 decision 2). It is computed from
/// the target check before the dialog opens, so the label says what OK will actually do.
enum class ThirdChoice {
    None,
    Resume,
    ShowCompleted,
};

/// Everything one add needs after the two dialogs have collected it.
struct AddRequest {
    QString url;
    QString destDir;
    QString fileName;
    QString cookies;
    QString existsPolicy;
    QJsonObject headers;
    /// The page the download was started from, when a browser capture supplied one.
    QString originPage;
    /// Where the browser's chain ended, when the handoff knew it: the job starts there, so a
    /// tunnel's hop is not walked again (P-37).
    QString finalUrl;
    /// The dialog's probe, so the job starts from its facts instead of asking the server again.
    std::optional<ProbeResult> probe;
    /// The size the dialog already knows (the browser's decoded total prefill, or a completed
    /// probe). It travels in the add's facts when there is no probe, so the job row — and the
    /// download window's first paint — has the size instead of `(unknown)`.
    std::optional<qint64> totalSize;
    /// "Start downloading immediately": the job's first request must be the transfer itself, so
    /// the add carries only the name the handoff knew and no probe (P-37).
    bool startImmediately = false;
    /// The dialog is still open and owns this job's write budget (P-37). Only the add that
    /// happens when the dialog opens sets it; Start lifts it through `adopt_job`.
    bool dialogCap = false;
    bool paused = false;
    QStringList segmentUrls;
    QList<double> segmentDurations;
    std::optional<QString> postData;
    std::optional<QString> postContentType;
    std::optional<QString> priorPostData;
    std::optional<QString> priorPostContentType;
};

Q_DECLARE_METATYPE(ProbeResult)
Q_DECLARE_METATYPE(TargetCheck)
Q_DECLARE_METATYPE(DownloadPrompt)
