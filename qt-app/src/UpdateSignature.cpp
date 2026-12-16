#include "UpdateSignature.h"

#include <QCryptographicHash>
#include <QDebug>

#include <cstdint>
#include <cstring>
#include <vector>

namespace {

// The public key is carried in the compact BCRYPT_RSAKEY_BLOB-shaped container the signing
// tooling already produces: a 24-byte header naming the modulus bit length, exponent length and
// modulus length, then the big-endian exponent and modulus bytes. Parsing it here keeps the
// verifier portable; the same code runs on every platform and in every test.
constexpr char kRsaPublicMagic[] = "RSA1";
constexpr qsizetype kBlobHeaderSize = 24;
constexpr qsizetype kMaxModulusBytes = 1024; // 8192 bits
constexpr qsizetype kMaxExponentBytes = 32;
constexpr quint32 kMaxModulusBits = kMaxModulusBytes * 8;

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

quint32 readU32le(const unsigned char *p)
{
    return quint32(p[0]) | (quint32(p[1]) << 8) | (quint32(p[2]) << 16)
        | (quint32(p[3]) << 24);
}

// Little-endian base 2^32 limbs.
using Limbs = std::vector<quint32>;

Limbs fromBigEndian(const QByteArray &bytes, qsizetype limbs)
{
    Limbs out(static_cast<size_t>(limbs), 0);
    for (qsizetype i = 0; i < bytes.size(); ++i) {
        const quint8 byte = static_cast<quint8>(bytes.at(bytes.size() - 1 - i));
        const qsizetype limb = i / 4;
        const int shift = static_cast<int>((i % 4) * 8);
        out[static_cast<size_t>(limb)] |= quint32(byte) << shift;
    }
    return out;
}

QByteArray toBigEndian(const Limbs &value, qsizetype byteLength)
{
    QByteArray out(byteLength, '\0');
    for (qsizetype i = 0; i < byteLength; ++i) {
        const qsizetype limb = i / 4;
        const int shift = static_cast<int>((i % 4) * 8);
        const quint32 word = limb < static_cast<qsizetype>(value.size())
            ? value[static_cast<size_t>(limb)]
            : 0;
        out[byteLength - 1 - i] = static_cast<char>((word >> shift) & 0xFF);
    }
    return out;
}

int compare(const Limbs &a, const Limbs &b)
{
    const qsizetype n = static_cast<qsizetype>(a.size());
    for (qsizetype i = n - 1; i >= 0; --i) {
        const quint32 left = a[static_cast<size_t>(i)];
        const quint32 right = b[static_cast<size_t>(i)];
        if (left != right) {
            return left < right ? -1 : 1;
        }
    }
    return 0;
}

// Both inputs are below `modulus` and have the same limb count. The low-word wrap after a carry
// is intentional: when the sum carries out of the top limb it is in [2^(32k), 2*modulus), so the
// wrapped low limbs are below the modulus and subtracting it yields the right value.
void addModuloInPlace(Limbs &a, const Limbs &b, const Limbs &modulus)
{
    quint64 carry = 0;
    for (size_t i = 0; i < a.size(); ++i) {
        const quint64 sum = quint64(a[i]) + b[i] + carry;
        a[i] = quint32(sum);
        carry = sum >> 32;
    }
    if (carry == 0 && compare(a, modulus) < 0) {
        return;
    }
    quint64 borrow = 0;
    for (size_t i = 0; i < a.size(); ++i) {
        const quint64 subtrahend = quint64(modulus[i]) + borrow;
        if (quint64(a[i]) >= subtrahend) {
            a[i] = quint32(quint64(a[i]) - subtrahend);
            borrow = 0;
        } else {
            a[i] = quint32((quint64(1) << 32) + a[i] - subtrahend);
            borrow = 1;
        }
    }
}

Limbs multiplyModulo(const Limbs &a, const Limbs &b, const Limbs &modulus)
{
    Limbs result(modulus.size(), 0);
    for (qsizetype limb = static_cast<qsizetype>(b.size()) - 1; limb >= 0; --limb) {
        const quint32 word = b[static_cast<size_t>(limb)];
        for (int bit = 31; bit >= 0; --bit) {
            addModuloInPlace(result, result, modulus);
            if ((word >> bit) & 1U) {
                addModuloInPlace(result, a, modulus);
            }
        }
    }
    return result;
}

Limbs powerModulo(const Limbs &base, const QByteArray &exponent, const Limbs &modulus)
{
    Limbs result(modulus.size(), 0);
    result[0] = 1;
    const Limbs expLimbs =
        fromBigEndian(exponent, (static_cast<qsizetype>(exponent.size()) + 3) / 4);
    for (qsizetype limb = static_cast<qsizetype>(expLimbs.size()) - 1; limb >= 0; --limb) {
        const quint32 word = expLimbs[static_cast<size_t>(limb)];
        for (int bit = 31; bit >= 0; --bit) {
            result = multiplyModulo(result, result, modulus);
            if ((word >> bit) & 1U) {
                result = multiplyModulo(result, base, modulus);
            }
        }
    }
    return result;
}

struct RsaPublicKey {
    QByteArray exponent;
    QByteArray modulus;
};

bool parsePublicKey(const QByteArray &blob, RsaPublicKey *key)
{
    if (blob.size() < kBlobHeaderSize) {
        return false;
    }
    const auto *p = reinterpret_cast<const unsigned char *>(blob.constData());
    if (std::memcmp(p, kRsaPublicMagic, 4) != 0) {
        return false;
    }
    const quint32 bitLength = readU32le(p + 4);
    const quint32 cbPublicExp = readU32le(p + 8);
    const quint32 cbModulus = readU32le(p + 12);
    const quint32 cbPrime1 = readU32le(p + 16);
    const quint32 cbPrime2 = readU32le(p + 20);
    if (bitLength == 0 || bitLength > kMaxModulusBits) {
        return false;
    }
    if (cbPublicExp == 0 || cbPublicExp > kMaxExponentBytes) {
        return false;
    }
    if (cbModulus == 0 || cbModulus > kMaxModulusBytes) {
        return false;
    }
    if (cbPrime1 != 0 || cbPrime2 != 0) {
        return false;
    }
    const quint64 total =
        quint64(kBlobHeaderSize) + quint64(cbPublicExp) + quint64(cbModulus);
    if (total != quint64(blob.size())) {
        return false;
    }
    key->exponent = blob.mid(kBlobHeaderSize, static_cast<qsizetype>(cbPublicExp));
    key->modulus = blob.mid(kBlobHeaderSize + static_cast<qsizetype>(cbPublicExp),
                             static_cast<qsizetype>(cbModulus));
    return true;
}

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
    RsaPublicKey key;
    if (payload.isEmpty() || signature.isEmpty() || !parsePublicKey(publicKey, &key)) {
        return false;
    }

    const qsizetype modulusBytes = key.modulus.size();
    if (signature.size() != modulusBytes) {
        return false;
    }

    const qsizetype limbs = (modulusBytes + 3) / 4;
    const Limbs modulus = fromBigEndian(key.modulus, limbs);
    if ((modulus[0] & 1U) == 0) {
        return false;
    }
    const Limbs sig = fromBigEndian(signature, limbs);
    if (compare(sig, modulus) >= 0) {
        return false;
    }

    // EMSA-PKCS1-v1_5: 00 01 FF..FF 00 DigestInfo(SHA-256) <digest>. Comparing the complete
    // expected block rejects every malformed padding shape.
    static const unsigned char kDigestInfoPrefix[] = {
        0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65,
        0x03, 0x04, 0x02, 0x01, 0x05, 0x00, 0x04, 0x20,
    };
    constexpr qsizetype kPrefixLen = sizeof(kDigestInfoPrefix);
    constexpr qsizetype kHashLen = 32;
    if (modulusBytes < 3 + 8 + kPrefixLen + kHashLen) {
        return false;
    }

    const QByteArray digest = QCryptographicHash::hash(payload, QCryptographicHash::Sha256);
    if (digest.size() != kHashLen) {
        return false;
    }

    const qsizetype psLen = modulusBytes - 3 - kPrefixLen - kHashLen;
    QByteArray expected(modulusBytes, '\0');
    expected[0] = char(0x00);
    expected[1] = char(0x01);
    for (qsizetype i = 0; i < psLen; ++i) {
        expected[2 + i] = char(0xFF);
    }
    expected[2 + psLen] = char(0x00);
    std::memcpy(expected.data() + 2 + psLen + 1, kDigestInfoPrefix, size_t(kPrefixLen));
    std::memcpy(expected.data() + 2 + psLen + 1 + kPrefixLen, digest.constData(),
                size_t(kHashLen));

    const Limbs result = powerModulo(sig, key.exponent, modulus);
    return toBigEndian(result, modulusBytes) == expected;
}
