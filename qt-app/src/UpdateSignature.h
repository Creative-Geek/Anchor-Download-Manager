#pragma once

#include <QByteArray>

/// The update note is signed with an offline RSA key. The app carries only the public half;
/// `scripts/make-update-note.ps1` holds the signing half outside the repository.
///
/// Verification is portable RSA PKCS#1 v1.5 with SHA-256; the same code runs on every platform,
/// so the Windows and Linux updaters share one trust path and one set of tests.
class UpdateSignature {
public:
    /// The production public key as a BCRYPT_RSAKEY_BLOB-shaped blob, base64 encoded in the source.
    static QByteArray publicKey();

    /// Verifies `signature` over `payload` with the production key.
    static bool verify(const QByteArray &payload, const QByteArray &signature);

    /// The same check with an explicit key, for tests and for a future key rotation.
    static bool verifyWithKey(const QByteArray &payload, const QByteArray &signature,
                              const QByteArray &publicKey);
};
