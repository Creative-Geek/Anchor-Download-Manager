#include "Foreground.h"

#include <QWidget>

#if defined(Q_OS_WIN)
#define NOMINMAX
#include <windows.h>
#endif

namespace Foreground {

void bringToFront(QWidget *window)
{
    if (!window) {
        return;
    }

    if (window->isMinimized()) {
        window->showNormal();
    } else {
        window->show();
    }
    window->raise();
    window->activateWindow();

#if defined(Q_OS_WIN)
    const HWND handle = reinterpret_cast<HWND>(window->winId());
    if (!handle || GetForegroundWindow() == handle) {
        return;
    }

    // Windows denies the foreground to a process that is not the foreground one. Attaching to the
    // foreground window's input queue lifts that restriction for the duration of the call, which is
    // what lets a handoff raised by this process (or by the host on our behalf) come up in front of
    // the browser's window.
    const HWND foreground = GetForegroundWindow();
    const DWORD foregroundThread = foreground ? GetWindowThreadProcessId(foreground, nullptr) : 0;
    const DWORD thisThread = GetCurrentThreadId();
    const bool attached = foregroundThread != 0 && foregroundThread != thisThread
        && AttachThreadInput(thisThread, foregroundThread, TRUE) != FALSE;
    ::SetForegroundWindow(handle);
    if (attached) {
        ::AttachThreadInput(thisThread, foregroundThread, FALSE);
    }

    if (GetForegroundWindow() != handle) {
        // Still refused — an always-on-top or full-screen window holds the foreground. A topmost
        // flip is the remaining way to lift the dialog over it, and it is the same thing the tray
        // path does today: never leave this dialog behind a minimized window.
        ::SetWindowPos(handle, HWND_TOPMOST, 0, 0, 0, 0,
                       SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW);
        // The flip back is what leaves a normal dialog at the top of the *normal* band. A window
        // that means to stay on top (Add or Complete dialogs) keeps the flag instead: stripping it
        // here would cause an always-on-top dialog to lose that band the first time the browser
        // refused the foreground.
        if (!window->windowFlags().testFlag(Qt::WindowStaysOnTopHint)) {
            ::SetWindowPos(handle, HWND_NOTOPMOST, 0, 0, 0, 0,
                           SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW);
        }
    }
#endif
}

} // namespace Foreground
