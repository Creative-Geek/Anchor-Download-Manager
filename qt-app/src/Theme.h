#pragma once

#include <QColor>
#include <QPalette>
#include <QString>

/// The app's brand accent and its theme choice, in one place.
///
/// Windows rides on Qt's Windows 11 style: the style paints every accent-bearing control from
/// `QPalette::Accent`, and the Light/Dark choice is handed to it as a colour-scheme hint. On
/// Linux and macOS that hint alone does not rebuild the palette (Fusion keeps the palette it was
/// constructed with), so those platforms install an explicit light/dark palette (ADR-0108).
namespace Theme {

/// The theme the user chose in Settings. `System` follows the desktop; Light/Dark override it.
enum class Mode {
    System = 0, ///< follow the platform (the default)
    Light = 1,
    Dark = 2,
};

/// The saved choice (`theme/mode` in client settings); `System` when nothing was saved.
Mode mode();

/// Persists and applies a choice immediately. Open windows take the new palette through the
/// usual palette-change notification.
void setMode(Mode mode);

/// Applies a mode without persisting it (startup applies the saved one).
void applyMode(Mode mode);
/// Applies the saved mode; called once at startup, before the first window is created.
void applyMode();

/// Re-applies the theme when the desktop's colour scheme changes while the choice is System.
/// Call once at startup; the watcher lives for the application.
void installSystemWatcher();

/// Whether a choice resolves to dark, given the desktop's own scheme. Pure, for tests.
bool isDark(Mode mode, bool systemDark);

/// The light or dark application palette. The accent roles are added by `applyBrandAccent`
/// afterwards, so a caller that installs the palette must apply the accent too.
QPalette paletteFor(bool dark);

/// True when the desktop's own colour scheme is dark. Qt's hint first; on Linux the GNOME
/// `color-scheme` (then `gtk-theme`) setting, because the Fusion platform theme reports Unknown.
bool systemIsDark();

/// Applies the platform's UI font policy before the first widget is created.
///
/// Windows uses the native Tahoma 8 pt / 11 px UI font; the app's fixed pixel sizes are sized
/// against that font. macOS and Linux
/// deliberately keep Qt's native system font instead: Tahoma is not installed there, and shipping
/// it is not an option. Their layouts are **not yet verified or approved** (ADR-0027).
void applyApplicationFont();

/// The brand emerald for a dark or light application palette. Both ends are the icon's deeper
/// greens (`#16a34a` -> `#15803d`), dark enough for the white check and button text the Windows
/// 11 style draws on an accent fill; the light palette takes the deeper one.
QColor accentColor(bool dark);

/// Whether a style paints its controls from the palette, so one application-wide accent reaches
/// all of them. `windows11` (Windows 11) and `fusion` (the usual Linux style) do. The native
/// `windowsvista` and `macos` styles draw through the OS theme engine: they would keep the
/// system accent on their controls while the app's own paint (the speed graph, selected text)
/// followed ours, which is the half-branded state this gate avoids. Any other desktop style is
/// skipped for the same reason until it is checked.
bool styleHonoursAccent(const QString &styleName);

/// Applies the brand accent to the application palette: `Accent` (what the style paints) and
/// `Highlight` (text selection, and the speed graph's line). Call once at startup, before the
/// first window is created — and again after a theme switch, so the accent pair matches the new
/// palette's lightness. A style that does not honour the palette is left untouched.
void applyBrandAccent();

} // namespace Theme
