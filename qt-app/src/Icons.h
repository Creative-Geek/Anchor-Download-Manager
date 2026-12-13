#pragma once

#include <QColor>
#include <QIcon>
#include <QPixmap>
#include <QString>

/// The application's one icon entry point. Every glyph is an SVG from the bundled Phosphor
/// Duotone set; the theme colour is substituted into the asset at render time, so the same file
/// works in the Windows light and dark palettes and at every DPI.
namespace Icons {

/// A toolbar/menu action glyph: add, pause, resume, remove, refresh or settings.
QIcon action(const QString &name);

/// The sidebar's folder plus badge. `kind` is the sidebar key (`all`, `cat:Video`, ...). The
/// badge sits in a transparent cut-out so the icon is identical on selected and unselected rows.
QIcon sidebar(const QString &kind);

/// The file-type glyph for a download row. Only the file name is inspected; no disk access.
QIcon fileType(const QString &fileName);

/// A neutral menu glyph such as `folder-open` or `properties`.
QIcon menu(const QString &name);

/// The Anchor tile for the window, taskbar and tray.
QIcon brandIcon();

/// The transparent Anchor mark for About, at `size` logical pixels and the current DPI.
QPixmap brandMark(int size);

/// Drop the cached colours after a palette change; the caller re-applies the icons.
void clearCache();

} // namespace Icons
