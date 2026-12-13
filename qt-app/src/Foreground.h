#pragma once

class QWidget;

/// Putting a window in front of whatever is in front now.
namespace Foreground {

/// Shows `window` (restoring it when it is minimized), raises it and gives it the focus, doing
/// whatever the platform needs beyond Qt's own calls.
///
/// Add dialogs request foreground activation (`DS_SETFOREGROUND`) and arrive in front even
/// when the main window is minimized to the taskbar. Windows refuses a plain
/// `SetForegroundWindow` to a process that is not the foreground process — which is exactly what a
/// handoff looks like, since the browser is — so on Windows the call handles the foreground lock.
void bringToFront(QWidget *window);

} // namespace Foreground
