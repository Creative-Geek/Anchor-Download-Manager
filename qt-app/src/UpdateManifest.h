#pragma once

#include <QByteArray>
#include <QString>
#include <QStringList>
#include <QUrl>
#include <QVector>

/// One update note: the signed description of the current beta build and where to get it.
/// `installer.sha256` is the lower-case hex digest of the installer; the URL is HTTPS only.
struct UpdateInstaller {
    QUrl url;
    qint64 size = 0;
    QByteArray sha256;
};

struct UpdateManifest {
    enum class Platform { Windows, Linux, Unsupported };

    int schema = 0;
    QString channel;
    QString version;
    QString released;
    QString minimumVersion;
    /// Windows installer (`installer`, kept as the field older Windows clients read). Notes for
    /// the Linux beta also carry a `linux` package beside it; both are covered by one signature.
    UpdateInstaller installer;
    UpdateInstaller linuxInstaller;
    QString notes;
    QUrl notesUrl;
    int rollout = 100;
    QStringList yanked;

    static bool validInstaller(const UpdateInstaller &installer);
    const UpdateInstaller &installerFor(Platform platform) const;
    static Platform currentPlatform();

    /// `0.2.1` style only; a missing or non-numeric component is invalid.
    static bool parseVersion(const QString &text, QVector<int> *parts);
    /// -1 when `a` is older, 0 when equal, 1 when newer. Invalid versions compare as equal so a
    /// malformed note cannot win by accident; callers validate first.
    static int compareVersions(const QString &a, const QString &b);

    /// Parses the signed payload. `error` is a sentence suitable for a dialog.
    static bool parsePayload(const QByteArray &payload, UpdateManifest *out, QString *error);

    /// Verifies the envelope signature and then parses the payload. The production key is used
    /// unless `publicKey` is supplied.
    static bool verifyEnvelope(const QByteArray &body, UpdateManifest *out, QString *error);
    static bool verifyEnvelopeWithKey(const QByteArray &body, const QByteArray &publicKey,
                                      UpdateManifest *out, QString *error);

    /// The decision, kept out of the network code so it can be tested. `required` is true when the
    /// current build is below the minimum or has been withdrawn. `reason` is one of `channel`,
    /// `version`, `withdrawn`, `current`, `rollout` on refusal.
    static bool offered(const UpdateManifest &manifest, const QString &currentVersion,
                        const QString &channel, const QString &installId, bool *required,
                        QString *reason);

    static QString sizeText(qint64 bytes);
};
