#include "UpdateManifest.h"

#include "UpdateSignature.h"

#include <QCryptographicHash>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QJsonParseError>

namespace {

constexpr char kKeyId[] = "anchor-2026-01";

bool isHex(const QByteArray &text)
{
    for (const char c : text) {
        const bool digit = c >= '0' && c <= '9';
        const bool lower = c >= 'a' && c <= 'f';
        const bool upper = c >= 'A' && c <= 'F';
        if (!digit && !lower && !upper) {
            return false;
        }
    }
    return true;
}

bool parseInstaller(const QJsonObject &object, UpdateInstaller *out, QString *error,
                    const char *missingAddress, const char *incompleteDetails)
{
    out->url = QUrl(object.value(QStringLiteral("url")).toString());
    out->size = static_cast<qint64>(object.value(QStringLiteral("size")).toDouble(0));
    out->sha256 = object.value(QStringLiteral("sha256")).toString().trimmed().toLower().toLatin1();
    if (!out->url.isValid()
        || out->url.scheme().compare(QStringLiteral("https"), Qt::CaseInsensitive) != 0) {
        if (error) {
            *error = QString::fromLatin1(missingAddress);
        }
        return false;
    }
    if (out->size <= 0 || out->sha256.size() != 64 || !isHex(out->sha256)) {
        if (error) {
            *error = QString::fromLatin1(incompleteDetails);
        }
        return false;
    }
    return true;
}

} // namespace

bool UpdateManifest::validInstaller(const UpdateInstaller &installer)
{
    return installer.url.isValid()
        && installer.url.scheme().compare(QStringLiteral("https"), Qt::CaseInsensitive) == 0
        && installer.size > 0 && installer.sha256.size() == 64 && isHex(installer.sha256);
}

const UpdateInstaller &UpdateManifest::installerFor(Platform platform) const
{
    if (platform == Platform::Windows) {
        return installer;
    }
    if (platform == Platform::Linux) {
        return linuxInstaller;
    }
    static const UpdateInstaller empty;
    return empty;
}

UpdateManifest::Platform UpdateManifest::currentPlatform()
{
#if defined(Q_OS_WIN)
    return Platform::Windows;
#elif defined(Q_OS_LINUX)
    return Platform::Linux;
#else
    return Platform::Unsupported;
#endif
}

bool UpdateManifest::parseVersion(const QString &text, QVector<int> *parts)
{
    QString value = text.trimmed();
    const qsizetype dash = value.indexOf(QLatin1Char('-'));
    if (dash >= 0) {
        value = value.left(dash);
    }
    const qsizetype plus = value.indexOf(QLatin1Char('+'));
    if (plus >= 0) {
        value = value.left(plus);
    }
    const QStringList fields = value.split(QLatin1Char('.'));
    if (fields.size() != 3) {
        return false;
    }
    QVector<int> parsed;
    parsed.reserve(3);
    for (const QString &field : fields) {
        bool ok = false;
        const int number = field.toInt(&ok);
        if (!ok || number < 0) {
            return false;
        }
        parsed.append(number);
    }
    if (parts) {
        *parts = parsed;
    }
    return true;
}

int UpdateManifest::compareVersions(const QString &a, const QString &b)
{
    QVector<int> left;
    QVector<int> right;
    if (!parseVersion(a, &left) || !parseVersion(b, &right)) {
        return 0;
    }
    for (int i = 0; i < 3; ++i) {
        if (left[i] < right[i]) {
            return -1;
        }
        if (left[i] > right[i]) {
            return 1;
        }
    }
    return 0;
}

bool UpdateManifest::parsePayload(const QByteArray &payload, UpdateManifest *out, QString *error)
{
    QJsonParseError parseError{};
    const QJsonDocument document = QJsonDocument::fromJson(payload, &parseError);
    if (parseError.error != QJsonParseError::NoError || !document.isObject()) {
        if (error) {
            *error = QStringLiteral("The update information is not valid JSON.");
        }
        return false;
    }
    const QJsonObject object = document.object();

    UpdateManifest manifest;
    manifest.schema = object.value(QStringLiteral("schema")).toInt(-1);
    if (manifest.schema != 1) {
        if (error) {
            *error = QStringLiteral("The update information uses an unsupported format.");
        }
        return false;
    }

    manifest.channel = object.value(QStringLiteral("channel")).toString();
    manifest.version = object.value(QStringLiteral("version")).toString();
    manifest.released = object.value(QStringLiteral("released")).toString();
    manifest.minimumVersion = object.value(QStringLiteral("minimumVersion")).toString();

    QVector<int> ignored;
    if (manifest.channel.isEmpty() || !parseVersion(manifest.version, &ignored)) {
        if (error) {
            *error = QStringLiteral("The update information has no valid version.");
        }
        return false;
    }
    if (!manifest.minimumVersion.isEmpty() && !parseVersion(manifest.minimumVersion, &ignored)) {
        if (error) {
            *error = QStringLiteral("The update information has an invalid minimum version.");
        }
        return false;
    }

    const QJsonObject installer = object.value(QStringLiteral("installer")).toObject();
    if (!parseInstaller(installer, &manifest.installer, error,
                        "The update installer address is not a valid HTTPS address.",
                        "The update installer details are incomplete.")) {
        return false;
    }

    // The Linux package is an additive schema-1 field. Older Windows clients ignore it, so one
    // signed note serves both platforms; new notes carry both packages.
    const QJsonValue linuxValue = object.value(QStringLiteral("linux"));
    if (!linuxValue.isUndefined() && !linuxValue.isNull()) {
        if (!linuxValue.isObject()) {
            if (error) {
                *error = QStringLiteral("The Linux update package details are incomplete.");
            }
            return false;
        }
        if (!parseInstaller(linuxValue.toObject(), &manifest.linuxInstaller, error,
                            "The Linux update package address is not a valid HTTPS address.",
                            "The Linux update package details are incomplete.")) {
            return false;
        }
    }

    manifest.notes = object.value(QStringLiteral("notes")).toString();
    const QString notesUrl = object.value(QStringLiteral("notesUrl")).toString();
    if (!notesUrl.isEmpty()) {
        manifest.notesUrl = QUrl(notesUrl);
        if (!manifest.notesUrl.isValid()
            || manifest.notesUrl.scheme().compare(QStringLiteral("https"),
                                                 Qt::CaseInsensitive)
                   != 0) {
            if (error) {
                *error = QStringLiteral("The release notes address is not a valid HTTPS address.");
            }
            return false;
        }
    }

    manifest.rollout = object.value(QStringLiteral("rollout")).toInt(100);
    if (manifest.rollout < 0 || manifest.rollout > 100) {
        if (error) {
            *error = QStringLiteral("The update rollout value is invalid.");
        }
        return false;
    }

    const QJsonArray yanked = object.value(QStringLiteral("yanked")).toArray();
    for (const QJsonValue &value : yanked) {
        if (value.isString() && !value.toString().isEmpty()) {
            manifest.yanked.append(value.toString());
        }
    }

    if (out) {
        *out = manifest;
    }
    return true;
}

bool UpdateManifest::verifyEnvelopeWithKey(const QByteArray &body, const QByteArray &publicKey,
                                           UpdateManifest *out, QString *error)
{
    QJsonParseError parseError{};
    const QJsonDocument document = QJsonDocument::fromJson(body, &parseError);
    if (parseError.error != QJsonParseError::NoError || !document.isObject()) {
        if (error) {
            *error = QStringLiteral("The update file is not valid JSON.");
        }
        return false;
    }
    const QJsonObject object = document.object();
    const QByteArray payload =
        QByteArray::fromBase64(object.value(QStringLiteral("payload")).toString().toLatin1());
    const QByteArray signature =
        QByteArray::fromBase64(object.value(QStringLiteral("signature")).toString().toLatin1());
    if (payload.isEmpty() || signature.isEmpty()) {
        if (error) {
            *error = QStringLiteral("The update file is missing its signature.");
        }
        return false;
    }
    if (!UpdateSignature::verifyWithKey(payload, signature, publicKey)) {
        if (error) {
            *error = QStringLiteral("The update file failed verification. Nothing was installed.");
        }
        return false;
    }
    return parsePayload(payload, out, error);
}

bool UpdateManifest::verifyEnvelope(const QByteArray &body, UpdateManifest *out, QString *error)
{
    QJsonParseError parseError{};
    const QJsonDocument document = QJsonDocument::fromJson(body, &parseError);
    if (parseError.error != QJsonParseError::NoError || !document.isObject()) {
        if (error) {
            *error = QStringLiteral("The update file is not valid JSON.");
        }
        return false;
    }
    const QString keyId = document.object().value(QStringLiteral("keyId")).toString();
    if (!keyId.isEmpty() && keyId != QString::fromLatin1(kKeyId)) {
        if (error) {
            *error = QStringLiteral("The update file was signed with an unexpected key.");
        }
        return false;
    }
    return verifyEnvelopeWithKey(body, UpdateSignature::publicKey(), out, error);
}

bool UpdateManifest::offered(const UpdateManifest &manifest, const QString &currentVersion,
                             const QString &channel, const QString &installId, bool *required,
                             QString *reason)
{
    if (required) {
        *required = false;
    }
    if (reason) {
        reason->clear();
    }

    if (manifest.channel != channel) {
        if (reason) {
            *reason = QStringLiteral("channel");
        }
        return false;
    }

    QVector<int> ignored;
    if (!parseVersion(currentVersion, &ignored) || !parseVersion(manifest.version, &ignored)) {
        if (reason) {
            *reason = QStringLiteral("version");
        }
        return false;
    }

    if (manifest.yanked.contains(manifest.version)) {
        if (reason) {
            *reason = QStringLiteral("withdrawn");
        }
        return false;
    }

    const int compared = compareVersions(currentVersion, manifest.version);
    if (compared >= 0) {
        if (reason) {
            *reason = QStringLiteral("current");
        }
        return false;
    }

    const bool currentWithdrawn = manifest.yanked.contains(currentVersion);
    const bool belowMinimum =
        !manifest.minimumVersion.isEmpty()
        && compareVersions(currentVersion, manifest.minimumVersion) < 0;
    if (required) {
        *required = currentWithdrawn || belowMinimum;
    }

    if (manifest.rollout < 100) {
        const QByteArray bucketInput =
            installId.toUtf8() + QByteArrayLiteral(":") + manifest.version.toUtf8();
        const QByteArray digest =
            QCryptographicHash::hash(bucketInput, QCryptographicHash::Sha256);
        const quint32 value = (static_cast<quint32>(static_cast<unsigned char>(digest[0])) << 24)
                              | (static_cast<quint32>(static_cast<unsigned char>(digest[1])) << 16)
                              | (static_cast<quint32>(static_cast<unsigned char>(digest[2])) << 8)
                              | static_cast<quint32>(static_cast<unsigned char>(digest[3]));
        if (static_cast<int>(value % 100) >= manifest.rollout) {
            if (reason) {
                *reason = QStringLiteral("rollout");
            }
            return false;
        }
    }

    return true;
}

QString UpdateManifest::sizeText(qint64 bytes)
{
    const double megabytes = static_cast<double>(bytes) / (1024.0 * 1024.0);
    return QStringLiteral("%1 MB").arg(megabytes, 0, 'f', 1);
}
