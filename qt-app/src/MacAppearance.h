#pragma once

/// The macOS appearance override. Qt's palette route (what Linux needs) is wrong here: it replaces
/// the platform palette and the native style stops painting its real controls. The system's own
/// appearance switch is the only mechanism that restyles native controls, menus and sheets
/// together, so Light/Dark are applied to NSApp and System hands the decision back to the desktop.
namespace MacAppearance {

enum class Kind { System, Light, Dark };

void apply(Kind kind);

} // namespace MacAppearance
