#include "Updater.h"

#include "HostPaths.h"

#include <QCoreApplication>
#include <QCryptographicHash>
#include <QDebug>
#include <QDir>
#include <QFile>
#include <QFileInfo>
#include <QNetworkReply>
#include <QNetworkRequest>
#include <QSettings>
#include <QStandardPaths>
#include <QUuid>
#include <QUrl>

namespace {
constexpr auto kBetaUrl = "https://anchor.creativegeek.net/updates/beta.json";
constexpr int kCheckTimeoutMs = 10000;
constexpr int kDownloadTimeoutMs = 30000;
constexpr int kFirstCheckMs = 30000;
constexpr int kDailyMs = 24 * 60 * 60 * 1000;
} // namespace

Updater::Updater(QObject *parent)
    : QObject(parent)
{
    m_first.setSingleShot(true);
    m_first.setInterval(kFirstCheckMs);
    connect(&m_first, &QTimer::timeout, this, [this] {
        if (m_auto) {
            check(false);
        }
    });

    m_daily.setInterval(kDailyMs);
    connect(&m_daily, &QTimer::timeout, this, [this] {
        if (m_auto) {
            check(false);
        }
    });
}

void Updater::setAutoCheck(bool enabled)
{
    m_auto = enabled;
    if (!enabled) {
        m_daily.stop();
        m_first.stop();
        m_scheduled = false;
        return;
    }
    if (!m_daily.isActive()) {
        m_daily.start();
    }
    if (!m_scheduled) {
        m_scheduled = true;
        m_first.start();
    }
}

QString Updater::updateUrl() const
{
#ifndef NDEBUG
    const QByteArray overrideUrl = qgetenv("ANCHOR_UPDATE_URL");
    if (!overrideUrl.isEmpty()) {
        return QString::fromUtf8(overrideUrl);
    }
#endif
    return QString::fromLatin1(kBetaUrl);
}

QString Updater::installId() const
{
    QSettings settings(QStringLiteral("Anchor"), QStringLiteral("Anchor"));
    QString id = settings.value(QStringLiteral("update/installId")).toString();
    if (id.isEmpty()) {
        id = QUuid::createUuid().toString(QUuid::WithoutBraces);
        settings.setValue(QStringLiteral("update/installId"), id);
    }
    return id;
}

void Updater::check(bool manual)
{
    if (m_checkReply) {
        // A manual click during an automatic check upgrades the result to a visible one.
        if (manual) {
            m_manual = true;
        }
        return;
    }
    if (m_downloadReply) {
        return;
    }
    m_manual = manual;

    QNetworkRequest request{QUrl(updateUrl())};
    request.setTransferTimeout(kCheckTimeoutMs);
    request.setAttribute(QNetworkRequest::CacheLoadControlAttribute,
                         QNetworkRequest::AlwaysNetwork);
    request.setAttribute(QNetworkRequest::RedirectPolicyAttribute,
                         QNetworkRequest::NoLessSafeRedirectPolicy);
    request.setHeader(QNetworkRequest::UserAgentHeader,
                      QStringLiteral("AnchorDownloader/%1")
                          .arg(QCoreApplication::applicationVersion()));

    m_checkReply = m_network.get(request);
    connect(m_checkReply, &QNetworkReply::finished, this, &Updater::onCheckFinished);
}

void Updater::onCheckFinished()
{
    QNetworkReply *reply = m_checkReply;
    m_checkReply = nullptr;
    if (!reply) {
        return;
    }
    const QNetworkReply::NetworkError error = reply->error();
    const int status = reply->attribute(QNetworkRequest::HttpStatusCodeAttribute).toInt();
    const QByteArray body = reply->readAll();
    reply->deleteLater();

    if (error != QNetworkReply::NoError || status != 200) {
        if (m_manual) {
            emit checkFailed(tr("Could not check for updates. Check your connection and try again."));
        }
        return;
    }

    UpdateManifest manifest;
    QString parseError;
    if (!UpdateManifest::verifyEnvelope(body, &manifest, &parseError)) {
        if (m_manual) {
            emit checkFailed(parseError);
        }
        return;
    }

    bool required = false;
    QString reason;
    const bool offer = UpdateManifest::offered(manifest, QCoreApplication::applicationVersion(),
                                               QStringLiteral("beta"), installId(), &required,
                                               &reason);
    if (offer) {
        const UpdateInstaller &package =
            manifest.installerFor(UpdateManifest::currentPlatform());
        if (!UpdateManifest::validInstaller(package)) {
            if (m_manual) {
                emit checkFailed(tr("No update package is available for this build."));
            }
            return;
        }
        qInfo().noquote() << "update available:" << manifest.version
                          << (required ? "(required)" : "");
        emit updateAvailable(manifest, required, m_manual);
        return;
    }
    if (!m_manual) {
        return;
    }
    if (reason == QStringLiteral("current")) {
        emit upToDate();
    } else if (reason == QStringLiteral("rollout")) {
        emit checkFailed(tr("A new version is being rolled out. Try again later."));
    } else if (reason == QStringLiteral("withdrawn")) {
        emit checkFailed(tr("This build has been withdrawn. Check the website for the current "
                            "version."));
    } else {
        emit checkFailed(tr("No update is available for this build."));
    }
}

void Updater::downloadAndInstall(const UpdateManifest &manifest)
{
    if (m_downloadReply) {
        return;
    }

    const QString dir = QDir(HostPaths::dataDir()).filePath(QStringLiteral("updates"));
    if (!QDir().mkpath(dir)) {
        emit downloadFailed(tr("Could not create the update folder."));
        return;
    }

    const UpdateInstaller &package = manifest.installerFor(UpdateManifest::currentPlatform());
    if (!UpdateManifest::validInstaller(package)) {
        emit downloadFailed(tr("No update package is available for this build."));
        return;
    }

    m_manifest = manifest;
#if defined(Q_OS_WIN)
    m_target = QDir(dir).filePath(QStringLiteral("AnchorSetup-%1.exe").arg(manifest.version));
#else
    m_target = QDir(dir).filePath(
        QStringLiteral("anchor-%1-linux-x86_64.tar.gz").arg(manifest.version));
#endif
    m_part = m_target + QStringLiteral(".part");

    const QFileInfo existing(m_target);
    if (existing.exists() && existing.size() == package.size) {
        QFile file(m_target);
        if (file.open(QIODevice::ReadOnly)) {
            QCryptographicHash hash(QCryptographicHash::Sha256);
            if (hash.addData(&file)
                && hash.result().toHex() == package.sha256) {
                emit installReady(m_target);
                return;
            }
        }
    }

    QFile::remove(m_part);
    m_file = new QFile(m_part, this);
    if (!m_file->open(QIODevice::WriteOnly | QIODevice::Truncate)) {
        emit downloadFailed(tr("Could not write the update file."));
        m_file->deleteLater();
        m_file = nullptr;
        return;
    }

    m_canceled = false;
    QNetworkRequest request(package.url);
    request.setTransferTimeout(kDownloadTimeoutMs);
    request.setAttribute(QNetworkRequest::CacheLoadControlAttribute,
                         QNetworkRequest::AlwaysNetwork);
    request.setAttribute(QNetworkRequest::RedirectPolicyAttribute,
                         QNetworkRequest::NoLessSafeRedirectPolicy);
    request.setHeader(QNetworkRequest::UserAgentHeader,
                      QStringLiteral("AnchorDownloader/%1")
                          .arg(QCoreApplication::applicationVersion()));

    m_downloadReply = m_network.get(request);
    connect(m_downloadReply, &QNetworkReply::readyRead, this, [this] {
        if (m_file && m_downloadReply) {
            m_file->write(m_downloadReply->readAll());
        }
    });
    connect(m_downloadReply, &QNetworkReply::downloadProgress, this,
            [this, packageSize = package.size](qint64 received, qint64 total) {
                emit downloadProgress(received, total > 0 ? total : packageSize);
            });
    connect(m_downloadReply, &QNetworkReply::finished, this, &Updater::onDownloadFinished);
}

void Updater::failDownload(const QString &message)
{
    if (m_file) {
        m_file->close();
        m_file->deleteLater();
        m_file = nullptr;
    }
    QFile::remove(m_part);
    emit downloadFailed(message);
}

void Updater::onDownloadFinished()
{
    QNetworkReply *reply = m_downloadReply;
    m_downloadReply = nullptr;
    if (!reply) {
        return;
    }

    if (m_file) {
        m_file->flush();
        m_file->close();
        m_file->deleteLater();
        m_file = nullptr;
    }
    if (m_canceled) {
        m_canceled = false;
        QFile::remove(m_part);
        reply->deleteLater();
        return;
    }

    const QNetworkReply::NetworkError error = reply->error();
    const int status = reply->attribute(QNetworkRequest::HttpStatusCodeAttribute).toInt();
    reply->deleteLater();
    if (error != QNetworkReply::NoError || status != 200) {
        failDownload(tr("Could not download the update. Try again later."));
        return;
    }

    const UpdateInstaller &package =
        m_manifest.installerFor(UpdateManifest::currentPlatform());
    const QFileInfo part(m_part);
    if (!part.exists() || part.size() != package.size) {
        failDownload(tr("The update download was incomplete. Try again."));
        return;
    }

    QFile file(m_part);
    if (!file.open(QIODevice::ReadOnly)) {
        failDownload(tr("Could not read the update file."));
        return;
    }
    QCryptographicHash hash(QCryptographicHash::Sha256);
    if (!hash.addData(&file)) {
        failDownload(tr("Could not read the update file."));
        return;
    }
    file.close();
    if (hash.result().toHex() != package.sha256) {
        failDownload(tr("The update file failed its checksum. Nothing was installed."));
        return;
    }

    QFile::remove(m_target);
    if (!QFile::rename(m_part, m_target)) {
        failDownload(tr("Could not finish the update download."));
        return;
    }
    qInfo().noquote() << "update downloaded:" << m_manifest.version;
    emit installReady(m_target);
}

void Updater::cancelDownload()
{
    if (!m_downloadReply) {
        return;
    }
    m_canceled = true;
    m_downloadReply->abort();
}
