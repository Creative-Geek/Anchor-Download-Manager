#include "AddFlow.h"

#include <QDir>
#include <QFileInfo>
#include <QJsonObject>
#include <QStandardPaths>

namespace AddFlow {

Category categoryForFileName(const QString &fileName)
{
    const QString suffix = QFileInfo(fileName).suffix().toLower();
    if (suffix == QStringLiteral("zip") || suffix == QStringLiteral("rar")
        || suffix == QStringLiteral("7z") || suffix == QStringLiteral("tar")
        || suffix == QStringLiteral("gz") || suffix == QStringLiteral("bz2")
        || suffix == QStringLiteral("xz") || suffix == QStringLiteral("iso")) {
        return Category::Compressed;
    }
    if (suffix == QStringLiteral("doc") || suffix == QStringLiteral("docx")
        || suffix == QStringLiteral("pdf") || suffix == QStringLiteral("txt")
        || suffix == QStringLiteral("xls") || suffix == QStringLiteral("xlsx")
        || suffix == QStringLiteral("ppt") || suffix == QStringLiteral("pptx")
        || suffix == QStringLiteral("epub")) {
        return Category::Documents;
    }
    if (suffix == QStringLiteral("mp3") || suffix == QStringLiteral("wav")
        || suffix == QStringLiteral("flac") || suffix == QStringLiteral("aac")
        || suffix == QStringLiteral("ogg") || suffix == QStringLiteral("m4a")) {
        return Category::Music;
    }
    if (suffix == QStringLiteral("exe") || suffix == QStringLiteral("msi")
        || suffix == QStringLiteral("apk") || suffix == QStringLiteral("dmg")
        || suffix == QStringLiteral("pkg")) {
        return Category::Programs;
    }
    if (suffix == QStringLiteral("mp4") || suffix == QStringLiteral("mkv")
        || suffix == QStringLiteral("avi") || suffix == QStringLiteral("mov")
        || suffix == QStringLiteral("wmv") || suffix == QStringLiteral("flv")
        || suffix == QStringLiteral("webm") || suffix == QStringLiteral("ts")
        || suffix == QStringLiteral("m4v")) {
        return Category::Video;
    }
    return Category::General;
}

QString categoryFolder(Category category)
{
    switch (category) {
    case Category::Compressed:
        return QStringLiteral("Compressed");
    case Category::Documents:
        return QStringLiteral("Documents");
    case Category::Music:
        return QStringLiteral("Music");
    case Category::Programs:
        return QStringLiteral("Programs");
    case Category::Video:
        return QStringLiteral("Video");
    case Category::General:
    case Category::Count:
        return QString();
    }
    return QString();
}

QString rememberPathLabel(const QString &categoryName)
{
    return QStringLiteral("Remember this path for \"%1\" category").arg(categoryName);
}

bool rememberPathEnabled(Category category)
{
    return category == Category::General;
}

QString baseDownloadDir(const QString &hostDefaultDir)
{
    const QString host = QDir::cleanPath(hostDefaultDir.trimmed());
    if (!host.isEmpty() && host != QStringLiteral(".")) {
        return host;
    }
    return systemDownloadDir();
}

QString systemDownloadDir()
{
    QString dir = QStandardPaths::writableLocation(QStandardPaths::DownloadLocation);
    if (dir.isEmpty()) {
        dir = QDir::homePath() + QStringLiteral("/Downloads");
    }
    return QDir::cleanPath(dir);
}

QString categoryDir(const QString &base, Category category)
{
    const QString folder = categoryFolder(category);
    if (folder.isEmpty()) {
        return QDir::cleanPath(base);
    }
    return QDir::cleanPath(QDir(base).filePath(folder));
}

QJsonObject rememberedPathUpdate(const QJsonObject &hostSettings, const QString &destDir,
                                 bool remember)
{
    if (!remember || destDir.isEmpty()) {
        return {};
    }

    // `set_settings` replaces the whole record and the host fills in whatever is missing from the
    // DTO's defaults, so an update built from anything less than a complete reply would reset the
    // values it does not carry.
    for (const char *key : {"max_conns_per_file", "max_concurrent_jobs", "speed_limit_global",
                            "debug_mode"}) {
        if (!hostSettings.contains(QLatin1String(key))) {
            return {};
        }
    }

    QJsonObject next = hostSettings;
    next.insert(QStringLiteral("default_download_dir"), destDir);
    return next;
}

ThirdChoice thirdChoiceFor(const TargetCheck &check, std::optional<qint64> probedSize)
{
    if (!check.resumableJobId.isEmpty()) {
        return ThirdChoice::Resume;
    }
    if (check.existingSize && probedSize && *check.existingSize == *probedSize) {
        return ThirdChoice::ShowCompleted;
    }
    return ThirdChoice::None;
}

namespace {

void splitName(const QString &name, QString &stem, QString &ext)
{
    const int dot = name.lastIndexOf(QLatin1Char('.'));
    if (dot > 0) {
        stem = name.left(dot);
        ext = name.mid(dot);
    } else {
        stem = name;
        ext = QString();
    }
}

bool isNumberedCopyOf(const QString &chosenName, const QString &serverName)
{
    QString chosenStem, chosenExt, serverStem, serverExt;
    splitName(chosenName, chosenStem, chosenExt);
    splitName(serverName, serverStem, serverExt);
    if (chosenExt.compare(serverExt, Qt::CaseInsensitive) != 0) {
        return false;
    }
    if (!chosenStem.startsWith(serverStem, Qt::CaseInsensitive)) {
        return false;
    }
    const QString suffix = chosenStem.mid(serverStem.size());
    if (!suffix.startsWith(QLatin1Char('_'))) {
        return false;
    }
    const QString digits = suffix.mid(1);
    if (digits.isEmpty()) {
        return false;
    }
    for (const QChar c : digits) {
        if (c < QLatin1Char('0') || c > QLatin1Char('9')) {
            return false;
        }
    }
    bool ok = false;
    const int number = digits.toInt(&ok);
    return ok && number >= 2;
}

} // namespace

bool serverNameDiffers(const QString &chosenName, const QString &serverName)
{
    if (chosenName.isEmpty() || serverName.isEmpty()) {
        return false;
    }
    if (serverName.compare(chosenName, Qt::CaseInsensitive) == 0) {
        return false;
    }
    return !isNumberedCopyOf(chosenName, serverName);
}

TargetAction targetActionFor(const TargetCheck &check, bool ownedByUs, ThirdChoice third)
{
    // A download of ours already targets the name (download-list collision), or there is
    // one of ours to resume: that is a duplicate question worth asking.
    if (ownedByUs || third == ThirdChoice::Resume) {
        return TargetAction::Ask;
    }
    // Do not match file sizes for an untracked file on disk: even one whose size happens to match
    // is a name to number, not an entry to show.
    if (check.exists && !check.suggestedName.isEmpty()) {
        return TargetAction::Numbered;
    }
    return TargetAction::Free;
}

ProvisionalStart provisionalStartFor(bool provisional, const QString &state)
{
    // P-37: the dialog created the job at open. If it already finished, Start reveals the
    // completed download; the destination check must not number the file it just published.
    if (provisional && state == QStringLiteral("Completed")) {
        return ProvisionalStart::ShowCompleted;
    }
    return ProvisionalStart::CheckTarget;
}

std::optional<qint64> sizeAfterLiveUpdate(std::optional<qint64> shown,
                                          std::optional<qint64> live)
{
    return live ? live : shown;
}

} // namespace AddFlow
