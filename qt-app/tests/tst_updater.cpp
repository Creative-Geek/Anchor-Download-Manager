#include "tst_anchor_qt.h"

#include "UpdateManifest.h"

#include <QJsonDocument>
#include <QJsonObject>
#include <QtTest>

namespace {

// Test-only key. The private half is not in the repository; this key signs fixtures, never an
// update note a user would install.
constexpr char kTestPublicKey[] =
    "UlNBMQAQAAADAAAAAAIAAAAAAAAAAAAAAQAB0av4am6iohDo7mJGuZcnZJ+nsuviTa1aSkoXFAjNX7FGjuRhuuDlWTQ+"
    "Y2Dr3IoIwf9Ii3YFqQpJQ1ajbP5R6QS4e2Qs64QpId4Gcef+56epCfjSQR7N8QwuHRgX5SxnpBqAFh0QFgr/v"
    "9xMKaI/i9D3lQP+t6iu86/2PH3nSQYVLd2qQTaajSU7VVbY9Dm656OZar5b+7kiRE4jxvhx0orU0ASbylZN2LI"
    "8OuCmZ6PcEFl3QdOZwcjqJc9XivFtjGKcOcScDc8KxEwBQGSjrfLQgwDez1/pwlRokXto3hg01tpdcd2Rv8+2f"
    "MT9J9nJrRWV+Qvy8x3O39I0rJ3djd+xq/ix7t45cgReyjCuo0a7+0HfbSvvndKcG3ZYhwuNQ2Wt0Ag1Mstl/BQ"
    "iuBiRiSe0JwhAO1ad/8tKSWFFJA5ESrXbjEvyMxb8+Hko5EYgMxk0aG+o2PJ63e3I0NMpUcHg94lDUjmfhtV9dC"
    "/KuY/g4G43nYRF5BT7aNTtHWJnOuwE5+S4NFL1kqhPdUPY2XM1iEX3K19vtpBdlD3zuXTkuE157Qlr4qr+gzcWz"
    "yh8xvnN838v1CPpg7hvQAQBYwnbkobvzbDo/aKV0Uulw16FbWYb307scxai2h87/wA7Uf+m4AsFj1LhXY918XZX"
    "XAWCXJgTen6KYt6F5nb64ME=";

constexpr char kTestPayload[] =
    "{\"schema\":1,\"channel\":\"beta\",\"version\":\"0.2.2\",\"released\":\"2026-12-20\","
    "\"minimumVersion\":\"0.2.1\",\"installer\":{\"url\":\"https://example.com/AnchorSetup-0.2.2.exe\","
    "\"size\":123,\"sha256\":\"0000000000000000000000000000000000000000000000000000000000000000\"},"
    "\"notes\":\"Test update.\",\"notesUrl\":\"https://example.com/releases/0.2.2\","
    "\"rollout\":100,\"yanked\":[]}";

constexpr char kTestSignature[] =
    "crksxQmP8l6NZLOK3pvvHbV9r8ZBCiqqv2UHB3dBCAiMSg6VapWe6/9gzUMNSyU/3VCwvZ3KTGOJDs7+M510ze"
    "CPTLi1kW+SVP8FaaMKizow8BGozOVLYhaKX/aW0/aAh9ga7H9Q8F5AG1KSEW8KBGxrbV38796vlNqL73FSe35B"
    "V5Z/LCpw5E919aegYkyoLyMgk1/7MIPAbp1WbbCr8+O1RonFz5MdbTEyp7dyzPyZlVRKhlmj7lZSSgmYI7QM7il"
    "6m4l/2btHmfTvUZg9pVzSe6mfUfOAcqMtghOXXQVXkfQs4Q+4CXiZ8lmRX3cN7C+xgsgEkrBdwF7DVhPjdWjvyU"
    "8SGu9jFI4hVpi8Mr8fqcFxlf72VlOrCVKWeqxgtB0V+EOfV2xJUHsHgOXlkcikLfkDcLCPExFhporjAlXOvXl6U"
    "vkngndjLNmE2VphvHspy6i7P2SbMdWGoLJz/pCAAkiYl0ZyUs1CnHgomMKV2ujn2a7ZDgHLYlZn4G0MMq+geLy6"
    "uCYKbIzDx1KUdWFXtYRMW/IJEt26fUOX9GsPCkXmFKbKk9/iMrwGem3zJP3MhZOnAxLcoT6CfI6UhC1VFjuEBXr"
    "qEVtqtmJjFG7PgEakrnTjMTQU3d7P+WJPs7Qex3pD9NwwzyX1S9TE1pgRua/gg5YgCyvq5N3qqNs=";

QByteArray envelope(const QByteArray &payload, const QByteArray &signature)
{
    const QJsonObject object{{QStringLiteral("payload"), QString::fromLatin1(payload.toBase64())},
                             {QStringLiteral("signature"),
                              QString::fromLatin1(signature.toBase64())},
                             {QStringLiteral("keyId"), QStringLiteral("test")}};
    return QJsonDocument(object).toJson(QJsonDocument::Compact);
}

UpdateManifest baseManifest()
{
    UpdateManifest manifest;
    manifest.schema = 1;
    manifest.channel = QStringLiteral("beta");
    manifest.version = QStringLiteral("0.2.2");
    manifest.minimumVersion = QStringLiteral("0.2.1");
    manifest.installer.url = QUrl(QStringLiteral("https://example.com/AnchorSetup-0.2.2.exe"));
    manifest.installer.size = 123;
    manifest.installer.sha256 = QByteArray(64, '0');
    manifest.notes = QStringLiteral("Test update.");
    manifest.rollout = 100;
    return manifest;
}

} // namespace

void TestAnchorQt::updateVersionComparison()
{
    QVERIFY(UpdateManifest::compareVersions(QStringLiteral("0.2.1"),
                                            QStringLiteral("0.2.2")) < 0);
    QVERIFY(UpdateManifest::compareVersions(QStringLiteral("0.2.10"),
                                            QStringLiteral("0.2.9")) > 0);
    QCOMPARE(UpdateManifest::compareVersions(QStringLiteral("0.2.1"),
                                             QStringLiteral("0.2.1")), 0);

    QVector<int> parts;
    QVERIFY(UpdateManifest::parseVersion(QStringLiteral("0.2.1-beta.1"), &parts));
    QCOMPARE(parts.size(), 3);
    QVERIFY(!UpdateManifest::parseVersion(QStringLiteral("0.2"), &parts));
    QVERIFY(!UpdateManifest::parseVersion(QStringLiteral("0.x.1"), &parts));
}

void TestAnchorQt::updateManifestParsing()
{
    UpdateManifest manifest;
    QString error;
    QVERIFY2(UpdateManifest::parsePayload(QByteArray(kTestPayload), &manifest, &error),
             qPrintable(error));
    QCOMPARE(manifest.version, QStringLiteral("0.2.2"));
    QCOMPARE(manifest.channel, QStringLiteral("beta"));
    QCOMPARE(manifest.installer.size, 123);
    QCOMPARE(manifest.installer.sha256.size(), 64);
    QVERIFY(manifest.notesUrl.isValid());

    QJsonObject bad = QJsonDocument::fromJson(QByteArray(kTestPayload)).object();
    bad.insert(QStringLiteral("installer"),
               QJsonObject{{QStringLiteral("url"), QStringLiteral("http://example.com/x.exe")},
                           {QStringLiteral("size"), 123},
                           {QStringLiteral("sha256"), QString(64, QLatin1Char('0'))}});
    QVERIFY(!UpdateManifest::parsePayload(QJsonDocument(bad).toJson(), &manifest, &error));

    // The Linux package is additive: a note without it still parses for older Windows clients,
    // and a note with it exposes both packages and validates the second block's details.
    QVERIFY(!manifest.linuxInstaller.url.isValid());
    QJsonObject withLinux = QJsonDocument::fromJson(QByteArray(kTestPayload)).object();
    withLinux.insert(
        QStringLiteral("linux"),
        QJsonObject{{QStringLiteral("url"),
                     QStringLiteral("https://example.com/anchor-0.2.2-linux-x86_64.tar.gz")},
                    {QStringLiteral("size"), 456},
                    {QStringLiteral("sha256"), QString(64, QLatin1Char('0'))}});
    UpdateManifest linuxManifest;
    QVERIFY2(UpdateManifest::parsePayload(QJsonDocument(withLinux).toJson(), &linuxManifest,
                                          &error),
             qPrintable(error));
    QCOMPARE(linuxManifest.installerFor(UpdateManifest::Platform::Windows).size, 123);
    QCOMPARE(linuxManifest.installerFor(UpdateManifest::Platform::Linux).size, 456);
    QVERIFY(UpdateManifest::validInstaller(
        linuxManifest.installerFor(UpdateManifest::Platform::Linux)));
    QCOMPARE(linuxManifest.installerFor(UpdateManifest::Platform::Unsupported).size, 0);
#if defined(Q_OS_LINUX)
    QVERIFY(UpdateManifest::currentPlatform() == UpdateManifest::Platform::Linux);
#elif defined(Q_OS_WIN)
    QVERIFY(UpdateManifest::currentPlatform() == UpdateManifest::Platform::Windows);
#endif

    QJsonObject badLinux = QJsonDocument::fromJson(QByteArray(kTestPayload)).object();
    badLinux.insert(
        QStringLiteral("linux"),
        QJsonObject{{QStringLiteral("url"),
                     QStringLiteral("http://example.com/anchor-0.2.2-linux-x86_64.tar.gz")},
                    {QStringLiteral("size"), 456},
                    {QStringLiteral("sha256"), QString(64, QLatin1Char('0'))}});
    QVERIFY(!UpdateManifest::parsePayload(QJsonDocument(badLinux).toJson(), &manifest, &error));
    badLinux.insert(QStringLiteral("linux"), QStringLiteral("not an object"));
    QVERIFY(!UpdateManifest::parsePayload(QJsonDocument(badLinux).toJson(), &manifest, &error));
}

void TestAnchorQt::updateEnvelopeSignature()
{
    const QByteArray payload(kTestPayload);
    const QByteArray signature = QByteArray::fromBase64(kTestSignature);
    const QByteArray publicKey = QByteArray::fromBase64(kTestPublicKey);

    UpdateManifest manifest;
    QString error;
    QVERIFY2(UpdateManifest::verifyEnvelopeWithKey(envelope(payload, signature), publicKey,
                                                    &manifest, &error),
             qPrintable(error));
    QCOMPARE(manifest.version, QStringLiteral("0.2.2"));

    QByteArray tamperedPayload = payload;
    tamperedPayload.replace("0.2.2", "0.2.3");
    QVERIFY(!UpdateManifest::verifyEnvelopeWithKey(envelope(tamperedPayload, signature), publicKey,
                                                    &manifest, &error));

    QByteArray tamperedSignature = signature;
    tamperedSignature[0] = static_cast<char>(tamperedSignature[0] ^ 0x01);
    QVERIFY(!UpdateManifest::verifyEnvelopeWithKey(envelope(payload, tamperedSignature), publicKey,
                                                    &manifest, &error));

    // A corrupted key blob or truncated signature is refused, not treated as a smaller key.
    QByteArray badKey = publicKey;
    badKey[0] = 'X';
    QVERIFY(!UpdateManifest::verifyEnvelopeWithKey(envelope(payload, signature), badKey,
                                                    &manifest, &error));
    QVERIFY(!UpdateManifest::verifyEnvelopeWithKey(envelope(payload, signature.left(64)),
                                                    publicKey, &manifest, &error));
}

void TestAnchorQt::updateOfferDecision()
{
    UpdateManifest manifest = baseManifest();
    bool required = false;
    QString reason;

    QVERIFY(UpdateManifest::offered(manifest, QStringLiteral("0.2.1"), QStringLiteral("beta"),
                                    QStringLiteral("id"), &required, &reason));
    QVERIFY(!required);

    QVERIFY(!UpdateManifest::offered(manifest, QStringLiteral("0.2.2"), QStringLiteral("beta"),
                                     QStringLiteral("id"), &required, &reason));
    QCOMPARE(reason, QStringLiteral("current"));

    QVERIFY(!UpdateManifest::offered(manifest, QStringLiteral("0.2.1"), QStringLiteral("stable"),
                                     QStringLiteral("id"), &required, &reason));
    QCOMPARE(reason, QStringLiteral("channel"));

    manifest.yanked = {QStringLiteral("0.2.1")};
    QVERIFY(UpdateManifest::offered(manifest, QStringLiteral("0.2.1"), QStringLiteral("beta"),
                                    QStringLiteral("id"), &required, &reason));
    QVERIFY(required);

    manifest.yanked = {QStringLiteral("0.2.2")};
    QVERIFY(!UpdateManifest::offered(manifest, QStringLiteral("0.2.1"), QStringLiteral("beta"),
                                     QStringLiteral("id"), &required, &reason));
    QCOMPARE(reason, QStringLiteral("withdrawn"));

    manifest = baseManifest();
    manifest.minimumVersion = QStringLiteral("0.2.2");
    QVERIFY(UpdateManifest::offered(manifest, QStringLiteral("0.2.1"), QStringLiteral("beta"),
                                    QStringLiteral("id"), &required, &reason));
    QVERIFY(required);

    manifest = baseManifest();
    manifest.rollout = 0;
    QVERIFY(!UpdateManifest::offered(manifest, QStringLiteral("0.2.1"), QStringLiteral("beta"),
                                     QStringLiteral("id"), &required, &reason));
    QCOMPARE(reason, QStringLiteral("rollout"));
}
