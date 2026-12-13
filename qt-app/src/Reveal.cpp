#include "Reveal.h"

#include <QDesktopServices>
#include <QDir>
#include <QFileInfo>
#include <QProcess>
#include <QUrl>

namespace Reveal {

bool inFileManager(const QString &path)
{
#if defined(Q_OS_WIN)
    // Explorer wants the /select switch and the path as two command-line arguments: the switch
    // token `/select,`, then the path, quoted on its own when it contains a space. Passing
    // `/select,<path>` as one argument makes Qt quote the whole token, and Explorer then reads
    // the switch as a path and falls back to the default folder (Documents) — which is what a
    // user name with a space exposed.
    return QProcess::startDetached(QStringLiteral("explorer.exe"),
                                   {QStringLiteral("/select,"),
                                    QDir::toNativeSeparators(path)});
#else
    const QFileInfo info(path);
    return QDesktopServices::openUrl(
        QUrl::fromLocalFile(info.isDir() ? info.absoluteFilePath() : info.absolutePath()));
#endif
}

} // namespace Reveal
