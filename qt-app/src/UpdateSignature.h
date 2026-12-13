#pragma once

#include <QByteArray>

/// The update note is signed with an offline RSA key. The app carries only the public half;
/// `scripts/make-update-note.ps1` holds the signing half outside the repository.
///
/// Verification is Windows CNG (BCrypt) with PKCS#1 v1.5 and SHA-256. On other platforms the
/// updater is not shipped, so the stub refuses everything rather than inventing a second trust
/// path.
class UpdateSignature {
public:
    /// The production public key as a BCRYPT_RSAKEY_BLOB, base64 encoded in the source.
    static QByteArray publicKey();

    /// Verifies `signature` over `payload` with the production key.
    static bool verify(const QByteArray &payload, const QByteArray &signature);

    /// The same check with an explicit key, for tests and for a future key rotation.
    static bool verifyWithKey(const QByteArray &payload, const QByteArray &signature,
                              const QByteArray &publicKey);
};
