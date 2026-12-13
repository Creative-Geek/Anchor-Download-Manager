#pragma once

#include <QString>

/// The window's half of the log output (ADR-0013): a log file that always exists, plus a console
/// when the user asked for one. The host owns `debug_mode` — the Settings checkbox writes it there
/// — so nothing here decides *whether* a run is a debug run; `setDebugEnabled` applies the host's
/// answer, and only the console follows it. The file is opened when the handler is installed and
/// written for the life of the process, so a problem reported after the fact has something to show.
/// Everything logged before the console arrives is held and replayed, so the console starts at the
/// first line of the run rather than at the first settings reply.
namespace Log {

/// Installs the Qt message handler and opens this window's log file. Call once, before anything
/// logs. Best effort: a data directory that cannot be written leaves the run on stderr alone.
void install();

/// `<data dir>/logs`: the folder the window, the host and the extension bridge all write into.
QString logsDir(const QString &dataDir);
/// `<data dir>/logs/anchor.log` — this window's log.
QString guiLogPath(const QString &dataDir);
/// `<data dir>/logs/anchor-host.log` — the daemon's log; the daemon writes this one itself.
QString hostLogPath(const QString &dataDir);
/// `<data dir>/logs/anchor-nm.log` — the extension bridge's log; the bridge writes it itself.
QString bridgeLogPath(const QString &dataDir);
/// `<data dir>/logs/anchor-speed.log` — the download window's transfer-rate samples. Its own file
/// on purpose (ADR-0034): the speed graph samples once a second for as long as a job runs, which
/// would drown the event lines in `anchor.log` and rotate them away.
QString speedLogPath(const QString &dataDir);

/// Applies the host's `debug_mode`: a console (the launching terminal when there is one, otherwise
/// a new window). A no-op when the value has not changed. The log file does not depend on it.
void setDebugEnabled(bool enabled);
bool debugEnabled();

/// Appends one transfer-rate sample to the speed log: the interval mean the download window's
/// speed graph plots, the byte totals behind it, and the connection count at that sample.
/// Written there only — never to the console, never to `anchor.log`.
///
/// The file is opened on the first sample, so a run that downloads nothing leaves none behind.
/// Temporary diagnostics (ADR-0034): the whole file, or the one call that fills it, can go once
/// the meter has been checked.
void sampleSpeed(const QString &jobId, qint64 bytesPerSecond, qint64 downloaded, qint64 total,
                 int connections);

/// A URL safe to log: no query, no fragment, no credentials. AGENTS.md keeps query strings,
/// cookies and auth headers out of logs, and the log file is a log like any other.
QString redactUrl(const QString &url);
/// The same rule for a message that may carry a URL mid-sentence: the query of every http(s) URL
/// inside `text` goes.
QString redactText(const QString &text);

/// A log rotates to `<name>.1` once it reaches this size; two previous files are kept
/// (`<name>.1`, `<name>.2`), and the oldest goes when a fourth would appear. The same limit and
/// the same count apply to the daemon's and the bridge's logs
/// (crates/anchor-host/src/debug_log.rs).
inline constexpr qint64 kMaxLogBytes = 4 * 1024 * 1024;

/// Testing seam: shrinks the rotation limit so a test can rotate without writing megabytes.
/// Nothing in the app calls this.
void setMaxLogBytesForTest(qint64 bytes);

/// Testing seam: releases the open file, so a test's temporary data directory can be removed
/// (the app keeps its log open until it exits). Nothing in the app calls this.
void closeForTest();

} // namespace Log
