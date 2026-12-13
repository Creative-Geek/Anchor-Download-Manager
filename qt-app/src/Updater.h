#pragma once

#include "UpdateManifest.h"

#include <QNetworkAccessManager>
#include <QObject>
#include <QTimer>

class QFile;
class QNetworkReply;

/// Checks the signed beta update note, downloads the installer and verifies it. It never runs the
/// installer; the window pauses the jobs and hands the verified path to the installer.
class Updater : public QObject {
    Q_OBJECT
public:
    explicit Updater(QObject *parent = nullptr);

    /// Starts the daily schedule. The first check runs after a short delay so startup is not
    /// competing with a launch; turning the setting off cancels both timers.
    void setAutoCheck(bool enabled);
    bool autoCheck() const { return m_auto; }

    /// One check. `manual` decides whether refusals and failures are reported or kept silent.
    void check(bool manual);

    void downloadAndInstall(const UpdateManifest &manifest);
    void cancelDownload();

    bool isDownloading() const { return m_downloadReply != nullptr; }

signals:
    void updateAvailable(const UpdateManifest &manifest, bool required, bool manual);
    void upToDate();
    void checkFailed(const QString &message);
    void downloadProgress(qint64 received, qint64 total);
    void installReady(const QString &installerPath);
    void downloadFailed(const QString &message);

private:
    void onCheckFinished();
    void onDownloadFinished();
    QString updateUrl() const;
    QString installId() const;
    void failDownload(const QString &message);

    QNetworkAccessManager m_network;
    QNetworkReply *m_checkReply = nullptr;
    QNetworkReply *m_downloadReply = nullptr;
    QFile *m_file = nullptr;
    UpdateManifest m_manifest;
    QString m_target;
    QString m_part;
    bool m_manual = false;
    bool m_canceled = false;

    QTimer m_daily;
    QTimer m_first;
    bool m_auto = false;
    bool m_scheduled = false;
};
