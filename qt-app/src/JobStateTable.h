#pragma once

#include <QString>
#include <QVector>

/// One row of the engine-state -> UI-presentation table.
///
/// The engine reports ten states (`JobState`) and the UI presents each of them in three places at
/// once: the main window's Status column, the download dialog's Status line, and what the
/// transfer-rate figure, the `Time left:` figure, and the speed graph are allowed to show. Keeping
/// one row per state means those four can never drift apart, and the whole mapping is pinned by
/// `jobStateMappingMatchesDisplayRules` in the tests.
struct JobStateRow {
    /// The engine's `state` string as it arrives on the wire.
    QString state;

    /// The main window's Status column. `Downloading` shows a percentage instead once the
    /// total is known; an empty string falls back to the raw state.
    QString statusLabel;

    /// True when the row shows `NN.NN%` rather than `statusLabel`, once a total is known.
    bool showsPercent = false;

    /// Download dialog Status line. Empty falls back to the raw state.
    QString dialogStatus;

    /// True when the host's `state_detail` should be preferred over `dialogStatus` (`Failed`,
    /// where it names the transport error or the expiry sentence).
    bool usesStateDetail = false;

    /// Bytes may be moving: transferring, probing or verifying. This is the gate for the derived
    /// transfer rate, the `Time left:` figure, and the speed graph — the graph runs while it is
    /// true and scrolls a flat line while a running job stalls.
    bool runs = false;

    /// The job occupies one of the engine's download slots.
    bool active = false;

    /// Complete or Cancelled rather than Unfinished: the sidebar filters, the removal
    /// confirmation and the completion dialog all key off this.
    bool finished = false;
};

namespace JobStateTable {

/// The row for an engine state, or `nullptr` when this build does not know the state (a
/// newer host); callers then fall back to showing the raw state string.
inline const JobStateRow *find(const QString &state)
{
    // Ordered as crates/anchor-core's JobState.
    static const QVector<JobStateRow> rows = {
        // Waiting in the queue: no socket yet, so nothing to measure or draw.
        {QStringLiteral("Queued"), QStringLiteral("Queued"), false,
         QStringLiteral("Waiting in queue"), false, /*runs=*/false, /*active=*/true,
         /*finished=*/false},
        // The probe is opening connections; a rate is measured but stays 0 until bytes land.
        {QStringLiteral("Probing"), QStringLiteral("Connecting..."), false,
         QStringLiteral("Connecting..."), false, /*runs=*/true, /*active=*/true,
         /*finished=*/false},
        // Downloading and Paused show the Status column as a percentage.
        {QStringLiteral("Downloading"), QStringLiteral("Downloading"), true,
         QStringLiteral("Downloading"), false, /*runs=*/true, /*active=*/true,
         /*finished=*/false},
        // Pausing still holds its slot while the workers stop and the parts are synced.
        {QStringLiteral("Pausing"), QStringLiteral("Pausing"), false, QStringLiteral("Paused"),
         false, /*runs=*/false, /*active=*/true, /*finished=*/false},
        {QStringLiteral("Paused"), QStringLiteral("Paused"), true, QStringLiteral("Pause"),
         false, /*runs=*/false, /*active=*/false, /*finished=*/false},
        // Assembly: the graph keeps scrolling flat while the parts are joined.
        {QStringLiteral("Verifying"), QStringLiteral("Verifying"), false,
         QStringLiteral("Download complete, appending all downloaded parts into one file..."),
         false, /*runs=*/true, /*active=*/true, /*finished=*/false},
        {QStringLiteral("Completed"), QStringLiteral("Complete"), false,
         QStringLiteral("Download complete"), false, /*runs=*/false, /*active=*/false,
         /*finished=*/true},
        // The host's detail names the transport error; without one, fall back to "Cannot connect".
        // A source result (ADR-0071) is still `Failed` on the wire; JobSummary formats it as
        // "Link expired" from `fail_kind` before this table is consulted.
        {QStringLiteral("Failed"), QStringLiteral("Error"), false,
         QStringLiteral("Cannot connect"), true, /*runs=*/false, /*active=*/false,
         /*finished=*/false},
        // The server ignored Range on a resume: the transfer keeps its bytes and waits for the
        // user's yes/no. The host's detail names the reason until the prompt is answered.
        {QStringLiteral("NeedsRestart"), QStringLiteral("Cannot resume"), false,
         QStringLiteral("Cannot resume downloading the file"), true, /*runs=*/false,
         /*active=*/false, /*finished=*/false},
        {QStringLiteral("Cancelled"), QStringLiteral("Cancelled"), false,
         QStringLiteral("Cancelled"), false, /*runs=*/false, /*active=*/false,
         /*finished=*/true},
    };

    for (const JobStateRow &row : rows) {
        if (row.state == state) {
            return &row;
        }
    }
    return nullptr;
}

} // namespace JobStateTable
