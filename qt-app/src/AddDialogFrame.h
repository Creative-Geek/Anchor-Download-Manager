#pragma once

#include <QPoint>
#include <QRect>
#include <QSize>
#include <Qt>

/// Download File Info dialog frame and placement rules, kept out of the dialog class so a
/// headless test can hold the acceptance rules that need no window.
namespace AddDialogFrame {

/// Add dialog frame flags: own taskbar button, a minimize box, and no maximize box.
///
/// Uses `WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX` with `WS_MAXIMIZEBOX` and
/// `WS_THICKFRAME` clear, plus `WS_EX_APPWINDOW`. Windows gives a window the taskbar button only
/// when it has no owner, so the dialog is created without a parent — `MainWindow::showDownloadFileInfo`
/// does that.
///
/// `stayOnTop` adds the always-on-top band, which the Add and Complete dialogs carry and the
/// progress window does not: both stay above every other program's window until they are minimized
/// or closed.
Qt::WindowFlags windowFlags(bool stayOnTop = false);

/// Where a new Add dialog opens: centred on the work area it is given (like `DS_CENTER` for an
/// unowned dialog), computed fresh each time rather than remembered. The result is kept inside
/// that work area, so a desktop smaller than the dialog still places it at a corner rather than
/// off screen.
QPoint centeredOn(const QSize &dialogSize, const QRect &available);

/// Where a new Add dialog leaves its immediate predecessor: shifted up by the predecessor's own
/// full height plus 5 px, with its left edge unchanged. Only the predecessor moves — the dialogs
/// before it keep their places, even when that walks them off the top of the monitor.
QPoint predecessorAfterNew(const QRect &predecessorFrame, const QRect &newFrame);

} // namespace AddDialogFrame
