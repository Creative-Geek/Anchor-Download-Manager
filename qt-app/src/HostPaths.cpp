#include "HostPaths.h"

#include <QCoreApplication>
#include <QDir>
#include <QFileInfo>
#include <QObject>
#include <QProcess>

#if defined(Q_OS_WIN)
#define NOMINMAX
#include <windows.h>
#endif

namespace {

QString hostBinaryName()
{
#if defined(Q_OS_WIN)
    return QStringLiteral("anchor-host.exe");
#else
    return QStringLiteral("anchor-host");
#endif
}

QString siblingHostExecutable()
{
    return QDir(QCoreApplication::applicationDirPath()).filePath(hostBinaryName());
}

} // namespace

namespace HostPaths {

bool isBundleLayout(const QString &directory)
{
    if (directory.isEmpty()) {
        return false;
    }
    // Split on both separators: the rule describes a macOS path, but the test and any cross-build
    // check may run it on Windows, where QDir would otherwise see one long name.
    QString normalised = QDir::cleanPath(directory);
    normalised.replace(QLatin1Char('\\'), QLatin1Char('/'));
    const QStringList parts = normalised.split(QLatin1Char('/'), Qt::SkipEmptyParts);
    if (parts.size() < 3) {
        return false;
    }
    const int last = parts.size() - 1;
    return parts.at(last) == QStringLiteral("MacOS")
        && parts.at(last - 1) == QStringLiteral("Contents")
        && parts.at(last - 2).endsWith(QStringLiteral(".app"), Qt::CaseInsensitive);
}

QString dataDir()
{
    const QString overrideDir = qEnvironmentVariable("ANCHOR_DATA_DIR");
    if (!overrideDir.isEmpty()) {
        return QDir(overrideDir).absolutePath();
    }

#if defined(Q_OS_WIN)
    QString base = qEnvironmentVariable("LOCALAPPDATA");
    if (base.isEmpty()) {
        base = QDir::homePath() + QStringLiteral("/AppData/Local");
    }
    return QDir(base).filePath(QStringLiteral("anchor"));
#else
    return QDir::homePath() + QStringLiteral("/.anchor");
#endif
}

QString tokenPath()
{
    return QDir(dataDir()).filePath(QStringLiteral("auth_token"));
}

QString serverName()
{
    const QString custom = qEnvironmentVariable("ANCHOR_IPC");
#if defined(Q_OS_WIN)
    if (!custom.isEmpty()) {
        const QString pipePrefix = QStringLiteral("\\\\.\\pipe\\");
        if (custom.startsWith(pipePrefix, Qt::CaseInsensitive)) {
            return custom.mid(pipePrefix.size());
        }
        return custom;
    }
    QString user = qEnvironmentVariable("USERNAME");
    if (user.isEmpty()) {
        user = QStringLiteral("default");
    }
    return QStringLiteral("anchor-") + user;
#else
    if (!custom.isEmpty()) {
        return custom;
    }
    return QDir::homePath() + QStringLiteral("/.anchor/anchor.sock");
#endif
}

QString hostExecutable()
{
    const QString overrideExe = qEnvironmentVariable("ANCHOR_HOST_EXE");
    if (!overrideExe.isEmpty()) {
        return QDir::cleanPath(overrideExe);
    }

    const QString sibling = siblingHostExecutable();
    if (QFileInfo::exists(sibling)) {
        return sibling;
    }

    if (isBundleLayout(QCoreApplication::applicationDirPath())) {
        // Inside a bundle the host is the sibling above or it is missing; see isBundleLayout().
        return sibling;
    }

    // A Visual Studio build puts the executable in build/<preset>/<Config>; Ninja puts it
    // in build/<preset>. Try both depths before falling back to a staged layout.
    const QString appDir = QCoreApplication::applicationDirPath();
    const QStringList roots = {
        QStringLiteral("../../../../"),
        QStringLiteral("../../../"),
        QStringLiteral("../../"),
        QStringLiteral("../"),
    };
    for (const QString &root : roots) {
        for (const QString &profile : {QStringLiteral("debug"), QStringLiteral("release")}) {
            const QString candidate = QDir::cleanPath(
                QDir(appDir).absoluteFilePath(root + QStringLiteral("target/") + profile + QLatin1Char('/')
                                               + hostBinaryName()));
            if (QFileInfo::exists(candidate)) {
                return candidate;
            }
        }
    }

    // The host may have been built from the repository root while the app runs from a
    // separate build directory.
    for (const QString &profile : {QStringLiteral("debug"), QStringLiteral("release")}) {
        const QString candidate = QDir::cleanPath(
            QDir::currentPath() + QStringLiteral("/target/") + profile + QLatin1Char('/')
            + hostBinaryName());
        if (QFileInfo::exists(candidate)) {
            return candidate;
        }
    }

    return sibling;
}

QStringList hostArguments()
{
    QStringList arguments;
    const QString customDataDir = qEnvironmentVariable("ANCHOR_DATA_DIR");
    if (!customDataDir.isEmpty()) {
        arguments << QStringLiteral("--data-dir") << QDir::toNativeSeparators(customDataDir);
    }
    const QString customIpc = qEnvironmentVariable("ANCHOR_IPC");
    if (!customIpc.isEmpty()) {
        // The host binds the address exactly as it is given and only the full form is
        // bindable, so normalise it here. `serverName()` accepts both spellings and strips the
        // pipe prefix for QLocalSocket; a bare name must not reach the host, which would start
        // without listening and leave the GUI starting hosts that answer nothing.
#if defined(Q_OS_WIN)
        arguments << QStringLiteral("--ipc")
                  << QStringLiteral("\\\\.\\pipe\\") + serverName();
#else
        arguments << QStringLiteral("--ipc") << serverName();
#endif
    }
    // ADR-0024: the app owns the daemon, and the pipe Qt holds as the child's stdin is what says
    // so — it is never written to, and its closing (an exit, a crash, a kill) stops the host. The
    // host refuses to start in daemon mode without it or an explicit `--standalone`.
    arguments << QStringLiteral("--lifeline-stdin");
    return arguments;
}

QProcess *spawnHost(QString *error)
{
    const QString executable = hostExecutable();
    if (!QFileInfo::exists(executable)) {
        if (error) {
            *error = QObject::tr("anchor-host was not found at %1. Set ANCHOR_HOST_EXE to "
                                 "the built host executable.")
                         .arg(executable);
        }
        return nullptr;
    }

    auto *process = new QProcess;
    process->setProgram(executable);
    process->setArguments(hostArguments());
    // stdin stays a pipe Qt manages: that is the lifeline (ADR-0024). Nothing is ever written to
    // it, and it is deliberately never closed while the host is meant to run.
    process->setInputChannelMode(QProcess::ManagedInputChannel);
#if defined(Q_OS_WIN)
    // The child is a console-subsystem binary; without this a console window flashes for every
    // start (P-20's finding, the same flag the settings dialog's registration run uses).
    process->setCreateProcessArgumentsModifier([](QProcess::CreateProcessArguments *arguments) {
        arguments->flags |= CREATE_NO_WINDOW;
    });
#endif
    process->start();
    return process;
}

} // namespace HostPaths
