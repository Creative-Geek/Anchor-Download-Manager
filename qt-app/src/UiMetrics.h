#pragma once

#include <QFont>
#include <QLayout>
#include <QSize>
#include <QWidget>

/// The dialog templates are Windows pixel metrics: every control has a pinned height, a pinned
/// point size and every window a fixed size. Qt's macOS style draws a real system control only at
/// the height and size the platform asks for — pin it to anything else and the style silently
/// falls back to a generic bezel (square fields, grey gradient buttons), which is what made the
/// dialogs look decades older than the rest of the desktop. The templates' 8 pt text is likewise
/// unreadable beside macOS's 13 pt system font.
///
/// So these pins are Windows/Linux behaviour and are no-ops on macOS, where the platform's own
/// metrics drive the layout.
namespace UiMetrics {

#if defined(Q_OS_MACOS)
inline constexpr bool useNativeMetrics = true;
#else
inline constexpr bool useNativeMetrics = false;
#endif

/// Pins a control to the template height, except on macOS, which keeps the style's own.
inline void pinHeight(QWidget *widget, int height)
{
    if (!useNativeMetrics) {
        widget->setFixedHeight(height);
    }
}

/// Pins a control's box, except on macOS where both dimensions belong to the style.
inline void pinSize(QWidget *widget, const QSize &size)
{
    if (!useNativeMetrics) {
        widget->setFixedSize(size);
    }
}

/// Pins a label to a small template point size, except on macOS, which keeps the system size.
inline void pinPointSize(QWidget *widget, qreal points)
{
    if (!useNativeMetrics) {
        QFont font = widget->font();
        font.setPointSizeF(points);
        widget->setFont(font);
    }
}

/// macOS: keep the template's width so the window does not jump when a name or size arrives, and
/// take the height the platform's own controls need. Windows keeps its fixed template size.
inline void sizeToContent(QWidget *window, QLayout *layout, int width)
{
    if (!useNativeMetrics) {
        return;
    }
    layout->activate();
    window->setFixedWidth(width);
    window->adjustSize();
    window->setFixedHeight(window->height());
}

} // namespace UiMetrics
