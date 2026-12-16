#pragma once

#include "AddTypes.h"

#include <QJsonObject>
#include <QString>

#include <optional>

/// Small, GUI-free decisions shared by the add dialogs, so they can be tested without a
/// window system.
namespace AddFlow {

/// Category dropdown order; the value doubles as the combo box row so the dialog needs no second
/// mapping.
enum class Category {
    Compressed = 0,
    Documents,
    Music,
    Programs,
    Video,
    General,
    Count,
};

Category categoryForFileName(const QString &fileName);

/// The folder under the default download directory, or an empty string for General.
QString categoryFolder(Category category);

/// The Remember box's text for a category name, e.g.
/// `Remember this path for "Compressed" category`. The dialog passes its translated category
/// name, so the label follows the combo box without a second category list.
QString rememberPathLabel(const QString &categoryName);

/// Whether the Remember box may write a folder today: Anchor has one host default (`General`), so
/// only General's rule (ADR-0022) writes it; the box stays visible for every category either way.
bool rememberPathEnabled(Category category);

/// The root the Add dialog opens at: one shared default download directory matching what the
/// browser handoff uses as its fallback; `systemDownloadDir` stands in only while the host has no
/// folder of its own.
QString baseDownloadDir(const QString &hostDefaultDir);

/// The system Downloads folder: resolved via `FOLDERID_Downloads` when nothing is stored, and used
/// as the Settings field's placeholder and the Add dialog's starting folder until the host has a
/// default of its own.
QString systemDownloadDir();

/// The folder an add proposes for `category` under `base`: `base` itself for General, and the
/// category's folder inside it otherwise.
QString categoryDir(const QString &base, Category category);

/// The settings update "Remember this path" sends, or an empty object when nothing may be sent.
/// Accepting the dialog with the box ticked overwrites the single default download directory, while
/// an unticked box writes nothing at all. `hostSettings` is the host's last complete `get_settings`
/// reply and `destDir` the folder the add used.
///
/// An update is only built from a complete reply, because `set_settings` replaces every value it
/// carries and the host fills anything missing from the DTO's defaults (host
/// `handlers/settings.rs`): sending one field would reset the other four.
QJsonObject rememberedPathUpdate(const QJsonObject &hostSettings, const QString &destDir,
                                 bool remember);

/// ADR-0020 decision 2: what the duplicate dialog's third radio can act on.
ThirdChoice thirdChoiceFor(const TargetCheck &check, std::optional<qint64> probedSize);

/// What Start does when `check_target` reports the destination.
enum class TargetAction {
    /// Nothing is in the way: add under the chosen name.
    Free,
    /// A file is there that no download of ours targets. Treat it as a name to number (`_2`,
    /// `_3`, ...) rather than a duplicate download and ask nothing. The caller takes
    /// `check.suggestedName`.
    Numbered,
    /// A download of ours already targets the name, or there is something to resume or show, so
    /// show the duplicate prompt.
    Ask,
};

/// `third` is `thirdChoiceFor`'s answer; it decides on its own that there is something to ask
/// about beyond a plain file on disk.
TargetAction targetActionFor(const TargetCheck &check, bool ownedByUs, ThirdChoice third);

/// What Start does when the dialog-time job may already have finished while the dialog was open.
/// A completed job is revealed as the completed download; numbering its published file again
/// would create a `_2` that no row owns.
enum class ProvisionalStart {
    CheckTarget,
    ShowCompleted,
};
ProvisionalStart provisionalStartFor(bool provisional, const QString &state);

/// The size the add dialog should show after a live job update. The job's total wins when it has
/// one, even over a browser handoff's prefill; the prefill fills the gap only until then
/// (ADR-0033, ADR-0107).
std::optional<qint64> sizeAfterLiveUpdate(std::optional<qint64> shown,
                                          std::optional<qint64> live);

/// True when the server's late filename should trigger the adopt/keep prompt: a non-empty server
/// name that differs from the name the user started with. Windows filenames are case-insensitive,
/// so `Report.docx` and `report.docx` are the same name. A chosen name that is a numbered copy of
/// the server name (`report_2.docx` beside `report.docx`) is the same file and asks nothing: the
/// chosen name already carries the collision suffix the add flow gave it.
bool serverNameDiffers(const QString &chosenName, const QString &serverName);

} // namespace AddFlow
