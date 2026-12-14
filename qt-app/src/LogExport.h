#pragma once

#include <QString>
#include <QStringList>

/// Packs the redacted log folder for a support report.
///
/// The logs are written by the window, the host and the browser bridge under
/// `<data dir>/logs`; the archive is one zip so a tester can attach it to an issue. The folder
/// contents are already redacted (no cookies, no request headers), so no filtering happens here.
namespace LogExport {

/// The archiver invocation that writes `zipPath` from the contents of `logsDir`.
///
/// Separate from `pack` so the argument shape can be tested without running the archiver.
QStringList archiveArguments(const QString &logsDir, const QString &zipPath);

/// Writes one zip archive. Returns an empty string on success, or a user-readable reason.
QString pack(const QString &logsDir, const QString &zipPath);

} // namespace LogExport
