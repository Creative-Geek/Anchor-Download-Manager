#pragma once

#include <QString>
#include <QStringList>

class QProcess;

/// Paths and process details shared by the Qt client and the native host.
///
/// The production layout puts `anchor.exe` and `anchor-host.exe` in one directory. During
/// development `ANCHOR_HOST_EXE` points at `target/debug/anchor-host.exe`, and
/// `ANCHOR_DATA_DIR` / `ANCHOR_IPC` isolate a test instance from the real host.
namespace HostPaths {

QString dataDir();
QString tokenPath();
QString serverName();
QString hostExecutable();
QStringList hostArguments();

/// True when `directory` is the executable folder inside a Mac app bundle
/// (`…/Anchor.app/Contents/MacOS`). Exposed so the test pins the layout rule the release package
/// depends on; the lookup treats a bundle as sibling-only and never searches above it.
bool isBundleLayout(const QString &directory);

/// Starts the host with no console window and returns the process object, or nullptr with
/// `error` filled when the executable is missing or the process could not be created. The
/// caller keeps the returned object: the pipe Qt holds as its stdin **is** the lifeline the
/// host stops on (ADR-0024), so nothing may close it while the host is meant to run.
QProcess *spawnHost(QString *error);

} // namespace HostPaths
