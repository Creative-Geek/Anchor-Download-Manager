#include "Log.h"

#include "HostPaths.h"

#include <QDateTime>
#include <QDir>
#include <QFile>
#include <QFileInfo>
#include <QMutex>
#include <QMutexLocker>
#include <QRegularExpression>
#include <QStringList>
#include <QUrl>

#include <cstdio>
#include <utility>

#if defined(Q_OS_WIN)
#define NOMINMAX
#include <windows.h>
#endif

namespace {

/// Lines held while no console exists yet: the answer to "is this a debug run?" is still on its
/// way, or the run is a quiet one. Bounded, so a long quiet run keeps the tail of them and nothing
/// more. The file receives every line as it happens and does not depend on them.
constexpr int kPendingCapacity = 400;

QMutex g_mutex;
QFile g_file;
/// Bytes in the open log file: the line that would cross `g_maxBytes` rotates first.
qint64 g_bytesWritten = 0;
qint64 g_maxBytes = Log::kMaxLogBytes;
QStringList g_pending;
bool g_installed = false;
bool g_debug = false;
bool g_fileReady = false;
/// The speed log (ADR-0034): a second file under the same lock, same limit, same history, opened
/// on the first sample rather than with the handler, so a run that downloads nothing leaves none.
QFile g_speedFile;
qint64 g_speedBytesWritten = 0;
bool g_speedReady = false;
bool g_speedOpened = false;
/// True inside the handler, so a sink that logs cannot recurse into itself.
bool g_inHandler = false;

QString levelTag(QtMsgType type)
{
    switch (type) {
    case QtDebugMsg:
        return QStringLiteral("D");
    case QtInfoMsg:
        return QStringLiteral("I");
    case QtWarningMsg:
        return QStringLiteral("W");
    case QtCriticalMsg:
        return QStringLiteral("E");
    case QtFatalMsg:
        return QStringLiteral("F");
    }
    return QStringLiteral("?");
}

QString formatLine(QtMsgType type, const QString &message)
{
    // ISO with the offset, because the host's own log carries its timestamps in UTC (the `Z` on
    // the tracing lines): with both sides stated, the two files can be read side by side.
    const QString stamp = QDateTime::currentDateTime().toString(Qt::ISODateWithMs);
    return QStringLiteral("[%1] [%2] %3\n").arg(stamp, levelTag(type), message);
}

/// Attaches a console for the debug output: the launching terminal when there is one, otherwise a
/// new console window. A process that already has one (a dev run started from a console, or the
/// test runner) keeps it.
///
/// Returns true when this call created or attached the console, which is also when the lines held
/// so far have somewhere to go.
bool attachConsole()
{
#if defined(Q_OS_WIN)
    if (::GetConsoleWindow() != nullptr) {
        return false;
    }

    // Someone redirected stderr (a harness capturing the output, a script writing a file). Their
    // sink is better than a console they cannot see, and re-pointing the streams at one would
    // send the output somewhere else than where it was asked to go.
    const HANDLE existing = ::GetStdHandle(STD_ERROR_HANDLE);
    if (existing != nullptr && existing != INVALID_HANDLE_VALUE) {
        const DWORD type = ::GetFileType(existing);
        if (type == FILE_TYPE_DISK || type == FILE_TYPE_PIPE) {
            return false;
        }
    }

    if (::AttachConsole(ATTACH_PARENT_PROCESS) == 0 && ::AllocConsole() == 0) {
        return false;
    }
    ::SetConsoleTitleW(L"Anchor debug log");
    // A windowed launch starts with no valid std handles, so the CRT streams have to be pointed at
    // the console before anything writes to them.
    FILE *stream = nullptr;
    freopen_s(&stream, "CONOUT$", "w", stdout);
    freopen_s(&stream, "CONOUT$", "w", stderr);
    return true;
#else
    return false;
#endif
}

/// Shifts the historical copies down one and moves the full file out of the way: `.2` goes, `.1`
/// becomes `.2`, and the file that filled up becomes `.1`. Two previous files are kept.
void rotateFiles(const QString &path)
{
    QFile::remove(path + QStringLiteral(".2"));
    QFile::rename(path + QStringLiteral(".1"), path + QStringLiteral(".2"));
    QFile::rename(path, path + QStringLiteral(".1"));
}

/// Opens the window's log for appending, rotating one that already outgrew the limit (a restart
/// after a long run). Best effort: a failure leaves the run on stderr alone.
void openLogFile(const QString &path)
{
    const QFileInfo info(path);
    QDir().mkpath(info.absolutePath());
    if (info.exists() && info.size() >= g_maxBytes) {
        rotateFiles(path);
    }
    g_file.setFileName(path);
    g_fileReady = g_file.open(QIODevice::WriteOnly | QIODevice::Append | QIODevice::Text);
    g_bytesWritten = g_fileReady ? QFileInfo(path).size() : 0;
}

/// Opens the speed log for appending, rotating one that already outgrew the limit. A file that
/// does not exist yet gets the column header once, so the samples read without the source.
void openSpeedLog(const QString &path)
{
    const QFileInfo info(path);
    QDir().mkpath(info.absolutePath());
    const bool fresh = !info.exists() || info.size() == 0;
    if (info.exists() && info.size() >= g_maxBytes) {
        rotateFiles(path);
    }
    g_speedFile.setFileName(path);
    g_speedReady = g_speedFile.open(QIODevice::WriteOnly | QIODevice::Append | QIODevice::Text);
    g_speedBytesWritten = g_speedReady ? QFileInfo(path).size() : 0;
    if (!g_speedReady || !fresh) {
        return;
    }
    const QByteArray header =
        QByteArrayLiteral("# speed graph samples: <time> job=<id> rate=<bytes/sec> "
                          "downloaded=<bytes> total=<bytes> conns=<n>\n");
    g_speedFile.write(header);
    g_speedBytesWritten += header.size();
}

/// Keeps the tail of the lines that had nowhere to go, so a console attached later can still show
/// the start of the run.
void holdLine(const QString &line)
{
    g_pending.append(line);
    while (g_pending.size() > kPendingCapacity) {
        g_pending.removeFirst();
    }
}

/// Writes one line to the console and to the log file. The file is always written; the console is
/// whatever stderr is — a real console when the debug setting attached one, nothing otherwise.
/// A file that has reached the limit is closed, shifted into the history, and reopened, so a long
/// run never outgrows the cap.
void writeLine(const QString &line)
{
    const QByteArray bytes = line.toUtf8();
    std::fputs(bytes.constData(), stderr);
    std::fflush(stderr);

    if (!g_fileReady) {
        holdLine(line);
        return;
    }

    // The `> 0` guard lets one line larger than the whole limit through instead of rotating an
    // empty file forever.
    if (g_bytesWritten > 0 && g_bytesWritten + bytes.size() > g_maxBytes) {
        g_file.flush();
        g_file.close();
        g_fileReady = false;
        rotateFiles(g_file.fileName());
        g_fileReady = g_file.open(QIODevice::WriteOnly | QIODevice::Append | QIODevice::Text);
        g_bytesWritten = 0;
        if (!g_fileReady) {
            holdLine(line);
            return;
        }
    }

    g_file.write(bytes);
    g_file.flush();
    g_bytesWritten += bytes.size();
}

void handler(QtMsgType type, const QMessageLogContext &, const QString &message)
{
    QMutexLocker locker(&g_mutex);
    if (g_inHandler) {
        return;
    }
    g_inHandler = true;
    writeLine(formatLine(type, message));
    g_inHandler = false;
}

/// Replays the held lines into a console this call attached. An existing console already received
/// them through stderr, and the file has had them all along.
void replayPending(bool consoleIsNew)
{
    if (consoleIsNew) {
        for (const QString &line : std::as_const(g_pending)) {
            std::fputs(line.toUtf8().constData(), stderr);
        }
        std::fflush(stderr);
    }
    g_pending.clear();
}

} // namespace

namespace Log {

void install()
{
    QMutexLocker locker(&g_mutex);
    if (g_installed) {
        return;
    }
    g_installed = true;
    qInstallMessageHandler(handler);
    // The log file is kept for every run, whether or not a console was asked for: the run that
    // misbehaves is usually the one nobody was watching.
    openLogFile(guiLogPath(HostPaths::dataDir()));
}

QString logsDir(const QString &dataDir)
{
    return QDir(dataDir).filePath(QStringLiteral("logs"));
}

QString guiLogPath(const QString &dataDir)
{
    return QDir(logsDir(dataDir)).filePath(QStringLiteral("anchor.log"));
}

QString hostLogPath(const QString &dataDir)
{
    return QDir(logsDir(dataDir)).filePath(QStringLiteral("anchor-host.log"));
}

QString bridgeLogPath(const QString &dataDir)
{
    return QDir(logsDir(dataDir)).filePath(QStringLiteral("anchor-nm.log"));
}

QString speedLogPath(const QString &dataDir)
{
    return QDir(logsDir(dataDir)).filePath(QStringLiteral("anchor-speed.log"));
}

void sampleSpeed(const QString &jobId, qint64 bytesPerSecond, qint64 downloaded, qint64 total,
                 int connections)
{
    QMutexLocker locker(&g_mutex);
    if (!g_speedOpened) {
        g_speedOpened = true;
        openSpeedLog(speedLogPath(HostPaths::dataDir()));
    }
    if (!g_speedReady) {
        return;
    }

    const QString stamp = QDateTime::currentDateTime().toString(Qt::ISODateWithMs);
    const QByteArray bytes = QStringLiteral("%1 job=%2 rate=%3 downloaded=%4 total=%5 conns=%6\n")
                                 .arg(stamp, jobId)
                                 .arg(bytesPerSecond)
                                 .arg(downloaded)
                                 .arg(total)
                                 .arg(connections)
                                 .toUtf8();

    // The same `> 0` guard as the event log: one oversized line goes through instead of rotating
    // an empty file forever.
    if (g_speedBytesWritten > 0 && g_speedBytesWritten + bytes.size() > g_maxBytes) {
        g_speedFile.flush();
        g_speedFile.close();
        g_speedReady = false;
        rotateFiles(g_speedFile.fileName());
        g_speedReady =
            g_speedFile.open(QIODevice::WriteOnly | QIODevice::Append | QIODevice::Text);
        g_speedBytesWritten = 0;
        if (!g_speedReady) {
            return;
        }
    }

    g_speedFile.write(bytes);
    g_speedFile.flush();
    g_speedBytesWritten += bytes.size();
}

void setDebugEnabled(bool enabled)
{
    QMutexLocker locker(&g_mutex);
    if (enabled == g_debug) {
        return;
    }
    g_debug = enabled;

    // The file is always open; only the console follows the setting.
    if (!enabled) {
        return;
    }

    const bool consoleIsNew = attachConsole();
    replayPending(consoleIsNew);
}

bool debugEnabled()
{
    QMutexLocker locker(&g_mutex);
    return g_debug;
}

void setMaxLogBytesForTest(qint64 bytes)
{
    QMutexLocker locker(&g_mutex);
    if (bytes > 0) {
        g_maxBytes = bytes;
    }
}

void closeForTest()
{
    QMutexLocker locker(&g_mutex);
    if (g_fileReady) {
        g_file.flush();
        g_file.close();
        g_fileReady = false;
    }
    if (g_speedReady) {
        g_speedFile.flush();
        g_speedFile.close();
        g_speedReady = false;
    }
}

QString redactUrl(const QString &url)
{
    if (url.isEmpty()) {
        return {};
    }
    const QUrl parsed(url);
    if (!parsed.isValid()) {
        return QStringLiteral("(unparsable URL)");
    }
    QUrl safe = parsed;
    safe.setQuery(QString());
    safe.setFragment(QString());
    safe.setUserInfo(QString());
    return safe.toString();
}

QString redactText(const QString &text)
{
    // A message can carry a URL mid-sentence (an engine error, say), where `redactUrl` cannot see
    // it. Everything up to the query separator stays; the query and what follows it goes.
    static const QRegularExpression queryInText(
        QStringLiteral("(https?://[^\\s?#\"'<>]+)[?#][^\\s\"'<>]*"));
    QString safe = text;
    safe.replace(queryInText, QStringLiteral("\\1"));
    return safe;
}

} // namespace Log
