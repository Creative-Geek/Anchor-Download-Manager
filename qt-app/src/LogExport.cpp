#include "LogExport.h"

#include <QDir>
#include <QProcess>
#include <QStandardPaths>

namespace LogExport {

QStringList archiveArguments(const QString &logsDir, const QString &zipPath)
{
    // bsdtar ships with Windows 10 1803 and later. `-a` picks the archive format from the `.zip`
    // extension, and `-C` + `.` keeps the archive's entries as bare file names rather than the
    // machine's full path. Arguments go straight to the process, so spaces need no shell quoting.
    return {
        QStringLiteral("-a"),
        QStringLiteral("-c"),
        QStringLiteral("-f"),
        QDir::toNativeSeparators(zipPath),
        QStringLiteral("-C"),
        QDir::toNativeSeparators(logsDir),
        QStringLiteral("."),
    };
}

QString pack(const QString &logsDir, const QString &zipPath)
{
#if defined(Q_OS_WIN)
    const QString tar = QStandardPaths::findExecutable(QStringLiteral("tar.exe"));
    if (tar.isEmpty()) {
        return QStringLiteral("The Windows tar tool was not found.");
    }

    QProcess process;
    process.setProgram(tar);
    process.setArguments(archiveArguments(logsDir, zipPath));
    process.start();
    if (!process.waitForStarted(5000)) {
        return QStringLiteral("The archiver could not be started.");
    }
    if (!process.waitForFinished(60000)) {
        process.kill();
        process.waitForFinished();
        return QStringLiteral("The archiver took too long.");
    }
    if (process.exitStatus() != QProcess::NormalExit || process.exitCode() != 0) {
        const QString error = QString::fromLocal8Bit(process.readAllStandardError()).trimmed();
        return error.isEmpty() ? QStringLiteral("The archiver failed.") : error;
    }
    return {};
#else
    Q_UNUSED(logsDir);
    Q_UNUSED(zipPath);
    return QStringLiteral("Exporting logs is not available on this platform yet.");
#endif
}

} // namespace LogExport
