#include "AddDialogFrame.h"

#include <algorithm>

namespace AddDialogFrame {

Qt::WindowFlags windowFlags(bool stayOnTop)
{
    // Match DownloadWindow's base frame flags. CustomizeWindowHint is what makes the absent hints
    // actually absent: without it the platform default puts the maximize box back on the frame.
    const Qt::WindowFlags base = Qt::Window | Qt::CustomizeWindowHint | Qt::WindowTitleHint
        | Qt::WindowSystemMenuHint | Qt::WindowMinimizeButtonHint | Qt::WindowCloseButtonHint;
    // The Add and Complete dialogs stay above every other program's window until minimized or
    // closed, while the progress window stays a normal window. The hint is what survives a
    // restore from the taskbar, which is why the flag is chosen over a one-off native topmost
    // call.
    return stayOnTop ? base | Qt::WindowStaysOnTopHint : base;
}

QPoint centeredOn(const QSize &dialogSize, const QRect &available)
{
    // The work area's middle by its own width and height, not QRect::center(), whose truncation of
    // right() puts an even-width area half a pixel off.
    const QPoint middle(available.left() + available.width() / 2,
                        available.top() + available.height() / 2);
    const int maxX = available.left() + std::max(0, available.width() - dialogSize.width());
    const int maxY = available.top() + std::max(0, available.height() - dialogSize.height());
    const int x = std::clamp(middle.x() - dialogSize.width() / 2, available.left(), maxX);
    const int y = std::clamp(middle.y() - dialogSize.height() / 2, available.top(), maxY);
    return QPoint(x, y);
}

QPoint predecessorAfterNew(const QRect &predecessorFrame, const QRect &newFrame)
{
    // Shift immediate predecessor up by its height + 5 px (`newY = rectNew.top - height - 5;
    // newX = rectOld.left`). The 5 px gap is fixed pixels and does not scale with DPI.
    return QPoint(predecessorFrame.left(), newFrame.top() - predecessorFrame.height() - 5);
}

} // namespace AddDialogFrame
