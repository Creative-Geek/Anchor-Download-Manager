#include "UpdateSignature.h"

#include <QCryptographicHash>
#include <QDebug>

#if defined(Q_OS_WIN)
#define NOMINMAX
#include <windows.h>
#include <bcrypt.h>
#endif

namespace {

// BCRYPT_RSAKEY_BLOB for the production key (RSA-4096, public exponent 65537). The matching
// private key is kept outside the repository and is never part of the public snapshot.
constexpr char kPublicKeyBase64[] =
    "UlNBMQAQAAADAAAAAAIAAAAAAAAAAAAAAQABnLMp/EuhWjW6gRUS+yuHB+RrVzZKABEA4VqV18zCH2OGnfv7CFEd"
    "vvt0pr4ElOBZxgsZhbv5lnpnEzyRyS5sqWfsz7KZeCLAea5+RbA1obsWx7epeyqZldDrQVq5EV22siTqrggqQV"
    "stBEiOu5oStdtHXGUjYy7LmpcC1rZeKugpOpYsMEGU3OJPwtshX/HjLpZPqzMqPzFha+iMtXwUM78elVmfIRZSYc"
    "qxW8wYJdz7GVgKyLG3fUw3ze+aYk/hHMk/GdnByLBp2+WM/Pls647pxOzBWqWlMSKfpGX/qRKlTY0Xx/z301nuyM"
    "+8++BXANy7qCwOKvuOURbk5lvSQ56eMdsDdWVMEBA4hf4ikMEpJSEX74EyCGddI+hzH7AwheM8OfZxRQda1SfBvis"
    "K29w0TToEZ4CBZgGlwJjsRahBrZyJCJj/RJCqValVD/a9sZD0q+LHfAEuXAP7/wlED9JVumi8hf6WayabkVwahm0C"
    "E/Ghu8dHJWPEvehP3URYrTxw9OVZfCsfGbPADPBvBGK2Ym5xj7Tub4SczkdxkufiLo+B4nf/2UZK4cnyMl1LzMzQ8"
    "BUm4kkUC5JAUZSAlhNuAWuE0U1D57nGhlrKUi4sBbeV2TR+SwBudVj3yQCifxyjhakrTcb3k6shOzn+3NoefsJmcD"
    "QzL2Fi2AmDgm0=";

} // namespace

QByteArray UpdateSignature::publicKey()
{
    return QByteArray::fromBase64(QByteArray(kPublicKeyBase64));
}

bool UpdateSignature::verify(const QByteArray &payload, const QByteArray &signature)
{
    return verifyWithKey(payload, signature, publicKey());
}

bool UpdateSignature::verifyWithKey(const QByteArray &payload, const QByteArray &signature,
                                    const QByteArray &publicKey)
{
#if defined(Q_OS_WIN)
    if (payload.isEmpty() || signature.isEmpty() || publicKey.isEmpty()) {
        return false;
    }

    BCRYPT_ALG_HANDLE algorithm = nullptr;
    BCRYPT_KEY_HANDLE key = nullptr;
    bool valid = false;

    const NTSTATUS opened = BCryptOpenAlgorithmProvider(&algorithm, BCRYPT_RSA_ALGORITHM, nullptr, 0);
    if (opened == 0) {
        QByteArray blob = publicKey;
        const NTSTATUS imported =
            BCryptImportKeyPair(algorithm, nullptr, BCRYPT_RSAPUBLIC_BLOB, &key,
                                reinterpret_cast<PUCHAR>(blob.data()),
                                static_cast<ULONG>(blob.size()), 0);
        if (imported == 0) {
            const QByteArray digest =
                QCryptographicHash::hash(payload, QCryptographicHash::Sha256);
            QByteArray sig = signature;
            BCRYPT_PKCS1_PADDING_INFO padding{};
            padding.pszAlgId = BCRYPT_SHA256_ALGORITHM;
            const NTSTATUS verified = BCryptVerifySignature(
                key, &padding,
                reinterpret_cast<PUCHAR>(const_cast<char *>(digest.constData())),
                static_cast<ULONG>(digest.size()), reinterpret_cast<PUCHAR>(sig.data()),
                static_cast<ULONG>(sig.size()), BCRYPT_PAD_PKCS1);
            valid = verified == 0;
            if (!valid) {
                qWarning() << "update signature: BCryptVerifySignature" << Qt::hex
                           << static_cast<quint32>(verified);
            }
        } else {
            qWarning() << "update signature: BCryptImportKeyPair" << Qt::hex
                       << static_cast<quint32>(imported);
        }
    } else {
        qWarning() << "update signature: BCryptOpenAlgorithmProvider" << Qt::hex
                   << static_cast<quint32>(opened);
    }

    if (key) {
        BCryptDestroyKey(key);
    }
    if (algorithm) {
        BCryptCloseAlgorithmProvider(algorithm, 0);
    }
    return valid;
#else
    Q_UNUSED(payload);
    Q_UNUSED(signature);
    Q_UNUSED(publicKey);
    return false;
#endif
}
