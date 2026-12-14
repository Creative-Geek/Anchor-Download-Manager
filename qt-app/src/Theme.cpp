#include "Theme.h"
#include "MacAppearance.h"

#include <QApplication>
#include <QFont>
#include <QGuiApplication>
#include <QPalette>
#include <QSettings>
#include <QStyle>
#include <QStyleHints>

#if defined(Q_OS_LINUX)
#include <QProcess>
#endif

namespace Theme {

namespace {

QString modeKey(Mode mode)
{
    switch (mode) {
    case Mode::Light:
        return QStringLiteral("light");
    case Mode::Dark:
        return QStringLiteral("dark");
    case Mode::System:
        break;
    }
    return QStringLiteral("system");
}

} // namespace

Mode mode()
{
    const QSettings local(QStringLiteral("Anchor"), QStringLiteral("Anchor"));
    const QString key = local.value(QStringLiteral("theme/mode"), QStringLiteral("system"))
                            .toString();
    if (key == QStringLiteral("light")) {
        return Mode::Light;
    }
    if (key == QStringLiteral("dark")) {
        return Mode::Dark;
    }
    return Mode::System;
}

bool systemIsDark()
{
    const Qt::ColorScheme scheme = QGuiApplication::styleHints()->colorScheme();
    if (scheme == Qt::ColorScheme::Dark) {
        return true;
    }
    if (scheme == Qt::ColorScheme::Light) {
        return false;
    }

#if defined(Q_OS_LINUX)
    // Fusion reports Unknown on GNOME. The desktop's own key is the authority: it is what
    // Settings -> Appearance writes, and what the GTK theme follows.
    QProcess process;
    process.start(QStringLiteral("gsettings"),
                  {QStringLiteral("get"), QStringLiteral("org.gnome.desktop.interface"),
                   QStringLiteral("color-scheme")});
    if (process.waitForFinished(300)) {
        const QString value = QString::fromUtf8(process.readAllStandardOutput()).trimmed();
        if (value.contains(QStringLiteral("dark"), Qt::CaseInsensitive)) {
            return true;
        }
        if (value.contains(QStringLiteral("light"), Qt::CaseInsensitive)) {
            return false;
        }
        if (value.contains(QStringLiteral("default"), Qt::CaseInsensitive)) {
            QProcess theme;
            theme.start(QStringLiteral("gsettings"),
                        {QStringLiteral("get"), QStringLiteral("org.gnome.desktop.interface"),
                         QStringLiteral("gtk-theme")});
            if (theme.waitForFinished(300)) {
                return QString::fromUtf8(theme.readAllStandardOutput())
                    .contains(QStringLiteral("dark"), Qt::CaseInsensitive);
            }
        }
    }
#endif

    // No desktop preference to read: the palette Qt built is the last honest signal.
    return QApplication::palette().color(QPalette::Window).lightness() < 128;
}

QPalette paletteFor(bool dark)
{
    QPalette palette = QApplication::style()->standardPalette();

    if (dark) {
        const QColor window(0x1e, 0x1e, 0x1e);
        const QColor base(0x18, 0x18, 0x18);
        const QColor alternate(0x24, 0x24, 0x24);
        const QColor button(0x2a, 0x2a, 0x2a);
        const QColor text(0xe6, 0xe6, 0xe6);
        const QColor muted(0x9a, 0x9a, 0x9a);

        palette.setColor(QPalette::Window, window);
        palette.setColor(QPalette::WindowText, text);
        palette.setColor(QPalette::Base, base);
        palette.setColor(QPalette::AlternateBase, alternate);
        palette.setColor(QPalette::ToolTipBase, button);
        palette.setColor(QPalette::ToolTipText, text);
        palette.setColor(QPalette::Text, text);
        palette.setColor(QPalette::Button, button);
        palette.setColor(QPalette::ButtonText, text);
        palette.setColor(QPalette::BrightText, QColor(0xff, 0x6b, 0x6b));
        palette.setColor(QPalette::Link, QColor(0x6e, 0xe2, 0x9a));
        palette.setColor(QPalette::LinkVisited, QColor(0xc0, 0x84, 0xfc));
        palette.setColor(QPalette::PlaceholderText, muted);
        palette.setColor(QPalette::Light, button.lighter(150));
        palette.setColor(QPalette::Midlight, button.lighter(125));
        palette.setColor(QPalette::Mid, button.darker(130));
        palette.setColor(QPalette::Dark, button.darker(160));
        palette.setColor(QPalette::Shadow, Qt::black);
        palette.setColor(QPalette::Disabled, QPalette::WindowText, muted);
        palette.setColor(QPalette::Disabled, QPalette::Text, muted);
        palette.setColor(QPalette::Disabled, QPalette::ButtonText, muted);
        palette.setColor(QPalette::Disabled, QPalette::Highlight, button);
        palette.setColor(QPalette::Disabled, QPalette::HighlightedText, muted);
        return palette;
    }

    const QColor window(0xf3, 0xf3, 0xf3);
    const QColor text(0x1e, 0x1e, 0x1e);
    const QColor muted(0x8a, 0x8a, 0x8a);

    palette.setColor(QPalette::Window, window);
    palette.setColor(QPalette::WindowText, text);
    palette.setColor(QPalette::Base, Qt::white);
    palette.setColor(QPalette::AlternateBase, QColor(0xf7, 0xf7, 0xf7));
    palette.setColor(QPalette::ToolTipBase, QColor(0xff, 0xff, 0xdc));
    palette.setColor(QPalette::ToolTipText, text);
    palette.setColor(QPalette::Text, text);
    palette.setColor(QPalette::Button, QColor(0xf3, 0xf3, 0xf3));
    palette.setColor(QPalette::ButtonText, text);
    palette.setColor(QPalette::BrightText, Qt::red);
    palette.setColor(QPalette::Link, QColor(0x15, 0x80, 0x3d));
    palette.setColor(QPalette::LinkVisited, QColor(0x7c, 0x3a, 0xed));
    palette.setColor(QPalette::PlaceholderText, muted);
    palette.setColor(QPalette::Light, Qt::white);
    palette.setColor(QPalette::Midlight, QColor(0xe8, 0xe8, 0xe8));
    palette.setColor(QPalette::Mid, QColor(0xc8, 0xc8, 0xc8));
    palette.setColor(QPalette::Dark, QColor(0x9f, 0x9f, 0x9f));
    palette.setColor(QPalette::Shadow, QColor(0x50, 0x50, 0x50));
    palette.setColor(QPalette::Disabled, QPalette::WindowText, muted);
    palette.setColor(QPalette::Disabled, QPalette::Text, muted);
    palette.setColor(QPalette::Disabled, QPalette::ButtonText, muted);
    palette.setColor(QPalette::Disabled, QPalette::Highlight, QColor(0xd0, 0xd0, 0xd0));
    palette.setColor(QPalette::Disabled, QPalette::HighlightedText, QColor(0x70, 0x70, 0x70));
    return palette;
}

void applyMode(Mode mode)
{
    static bool applying = false;
    if (applying) {
        return;
    }
    applying = true;

#if defined(Q_OS_WIN)
    // System hands the scheme back to the desktop; an explicit Light/Dark is a client-side
    // override. Without the reset, switching from Dark back to System would keep the old hint
    // for the life of the process.
    QGuiApplication::styleHints()->setColorScheme(
        mode == Mode::System ? Qt::ColorScheme::Unknown
      : mode == Mode::Dark   ? Qt::ColorScheme::Dark
                             : Qt::ColorScheme::Light);
#endif

    const bool dark = isDark(mode, systemIsDark());

#if defined(Q_OS_MACOS)
    // macOS paints through the native platform theme, so the choice is applied to the system's own
    // appearance switch. Replacing the palette instead (what Fusion needs on Linux) makes the
    // native style drop every real bezel and produces broken colours, which is why System must be
    // handed back to the desktop rather than approximated.
    MacAppearance::apply(mode == Mode::Dark    ? MacAppearance::Kind::Dark
                         : mode == Mode::Light ? MacAppearance::Kind::Light
                                               : MacAppearance::Kind::System);
#elif defined(Q_OS_WIN)
    // The hint set above is what the Windows 11 style paints from. System already handed it back
    // to the desktop; setting it again from `dark` here would pin the current value and stop the
    // app from following a later desktop change.
#else
    // Fusion keeps the palette it was constructed with; install the chosen one explicitly.
    QApplication::setPalette(paletteFor(dark));
#endif

    applying = false;
}

bool isDark(Mode mode, bool systemDark)
{
    return mode == Mode::Dark || (mode == Mode::System && systemDark);
}

void installSystemWatcher()
{
    static bool installed = false;
    if (installed) {
        return;
    }
    installed = true;
    // Queued: the slot runs after the call that changed the scheme has finished, so the guard in
    // applyMode is clear and the accent can be re-applied against the settled palette.
    QObject::connect(
        QGuiApplication::styleHints(), &QStyleHints::colorSchemeChanged, qApp,
        [](Qt::ColorScheme) {
            if (mode() != Mode::System) {
                return;
            }
            applyMode(Mode::System);
            applyBrandAccent();
        },
        Qt::QueuedConnection);
}

void applyMode()
{
    applyMode(mode());
}

void setMode(Mode mode)
{
    QSettings local(QStringLiteral("Anchor"), QStringLiteral("Anchor"));
    local.setValue(QStringLiteral("theme/mode"), modeKey(mode));
    applyMode(mode);
    // The accent pair was chosen for the palette active at startup; pick it again for the new
    // lightness so selection and button text keep their contrast.
    applyBrandAccent();
}

void applyApplicationFont()
{
#if defined(Q_OS_WIN)
    // On Windows the dialog template uses Tahoma 8 pt, which resolves to an 11 px font at 96 DPI;
    // pixel measurements (button heights, edit heights, label rows) match that font metric.
    // The font is installed with Windows and is not redistributed.
    QFont font(QStringLiteral("Tahoma"));
    font.setPointSize(8);
    QApplication::setFont(font);
#endif
    // macOS and Linux keep the Qt/native system font. ADR-0027 records that half as unverified
    // and unapproved; do not replace it with Tahoma, which is neither installed nor licensed for
    // redistribution there.
}

QColor accentColor(bool dark)
{
    // Both ends are deep enough for the white check and button text the Windows 11 style draws
    // on an accent fill; the light palette takes the deeper one for contrast against white.
    return dark ? QColor(0x16, 0xa3, 0x4a) : QColor(0x15, 0x80, 0x3d);
}

bool styleHonoursAccent(const QString &styleName)
{
    const QString name = styleName.toLower();
    return name == QStringLiteral("windows11") || name == QStringLiteral("fusion");
}

void applyBrandAccent()
{
    if (!styleHonoursAccent(QApplication::style()->objectName())) {
        return;
    }

    QPalette palette = QApplication::palette();
    const bool dark = palette.color(QPalette::Window).lightness() < 128;
    const QColor accent = accentColor(dark);

    // The one role the Windows 11 style reads for everything it paints in the accent.
    palette.setColor(QPalette::Accent, accent);
    // The system palette already sets Highlight to the desktop's selection colour, so the accent
    // would otherwise stop at the controls the style paints and leave selected text (and the
    // speed graph, which reads Highlight) on the old colour.
    palette.setColor(QPalette::Highlight, accent);
    // Text on a selection (and the check inside a checked box) follows the accent, so it has to
    // contrast with it: black on the dark-mode green, white on the deeper light-mode one.
    palette.setColor(QPalette::HighlightedText, dark ? QColor(Qt::black) : QColor(Qt::white));

    QApplication::setPalette(palette);
}

} // namespace Theme
