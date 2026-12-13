#include "Icons.h"

#include "FileTypes.h"

#include <QApplication>
#include <QByteArray>
#include <QDebug>
#include <QFile>
#include <QGuiApplication>
#include <QHash>
#include <QList>
#include <QPainter>
#include <QPalette>
#include <QPointF>
#include <QRectF>
#include <QScreen>
#include <QSvgRenderer>

namespace Icons {

namespace {

bool darkTheme()
{
    return QApplication::palette().color(QPalette::Window).lightness() < 128;
}

QColor themed(const char *dark, const char *light)
{
    return QColor(QString::fromLatin1(darkTheme() ? dark : light));
}

QByteArray loadSvg(const QString &path)
{
    QFile file(path);
    if (!file.open(QIODevice::ReadOnly)) {
        qWarning() << "Anchor icon asset missing:" << path;
        return {};
    }
    return file.readAll();
}

QByteArray colorized(const QByteArray &svg, const QColor &color)
{
    if (svg.isEmpty() || !color.isValid()) {
        return svg;
    }
    QByteArray data = svg;
    data.replace("currentColor", color.name(QColor::HexRgb).toUtf8());
    return data;
}

QPixmap render(const QByteArray &svg, int size)
{
    if (svg.isEmpty() || size <= 0) {
        return {};
    }
    QSvgRenderer renderer(svg);
    if (!renderer.isValid()) {
        qWarning() << "Anchor icon SVG did not parse";
        return {};
    }
    QPixmap pixmap(size, size);
    pixmap.fill(Qt::transparent);
    QPainter painter(&pixmap);
    painter.setRenderHint(QPainter::Antialiasing, true);
    renderer.render(&painter, QRectF(0, 0, size, size));
    return pixmap;
}

QIcon makeIcon(const QByteArray &svg, const QList<int> &sizes)
{
    QIcon icon;
    for (const int size : sizes) {
        const QPixmap pixmap = render(svg, size);
        if (!pixmap.isNull()) {
            icon.addPixmap(pixmap);
        }
    }
    return icon;
}

QHash<QString, QIcon> &actionCache()
{
    static QHash<QString, QIcon> cache;
    return cache;
}

QHash<QString, QIcon> &sidebarCache()
{
    static QHash<QString, QIcon> cache;
    return cache;
}

QHash<QString, QIcon> &fileCache()
{
    static QHash<QString, QIcon> cache;
    return cache;
}

QHash<QString, QIcon> &menuCache()
{
    static QHash<QString, QIcon> cache;
    return cache;
}

QIcon &brandCache()
{
    static QIcon icon;
    return icon;
}

struct ActionStyle {
    const char *asset;
    const char *dark;
    const char *light;
};

bool actionStyle(const QString &name, ActionStyle *style)
{
    if (name == QStringLiteral("add")) {
        *style = {"add.svg", "#4ade80", "#16a34a"};
    } else if (name == QStringLiteral("pause")) {
        *style = {"pause.svg", "#fbbf24", "#b45309"};
    } else if (name == QStringLiteral("resume")) {
        *style = {"resume.svg", "#38bdf8", "#0284c7"};
    } else if (name == QStringLiteral("stop")) {
        // Paint Stop All in the warm colour and Stop in the neutral one; the amber reads as "stop
        // everything" without colliding with the pause/resume pair.
        *style = {"stop.svg", "#fb923c", "#c2410c"};
    } else if (name == QStringLiteral("remove")) {
        *style = {"remove.svg", "#f87171", "#dc2626"};
    } else if (name == QStringLiteral("refresh")) {
        *style = {"refresh.svg", "#60a5fa", "#2563eb"};
    } else if (name == QStringLiteral("settings")) {
        *style = {"settings.svg", "#c084fc", "#7c3aed"};
    } else {
        return false;
    }
    return true;
}

struct KindStyle {
    const char *asset;
    const char *dark;
    const char *light;
};

KindStyle kindStyle(FileTypes::Kind kind)
{
    switch (kind) {
    case FileTypes::Kind::Archive:
        return {"file-archive.svg", "#fbbf24", "#b45309"};
    case FileTypes::Kind::Video:
        return {"file-video.svg", "#c084fc", "#7c3aed"};
    case FileTypes::Kind::Audio:
        return {"file-audio.svg", "#f472b6", "#be185d"};
    case FileTypes::Kind::Image:
        return {"file-image.svg", "#2dd4bf", "#0f766e"};
    case FileTypes::Kind::Pdf:
        return {"file-pdf.svg", "#f87171", "#b91c1c"};
    case FileTypes::Kind::Document:
        return {"file-document.svg", "#60a5fa", "#1d4ed8"};
    case FileTypes::Kind::Spreadsheet:
        return {"file-spreadsheet.svg", "#4ade80", "#15803d"};
    case FileTypes::Kind::Slides:
        return {"file-slides.svg", "#fb923c", "#c2410c"};
    case FileTypes::Kind::Code:
        return {"file-code.svg", "#a78bfa", "#6d28d9"};
    case FileTypes::Kind::Program:
        return {"file-program.svg", "#4ade80", "#15803d"};
    case FileTypes::Kind::Generic:
        break;
    }
    return {"file-generic.svg", "#94a3b8", "#64748b"};
}

struct BadgeStyle {
    const char *asset;
    const char *dark;
    const char *light;
};

BadgeStyle badgeStyle(const QString &kind)
{
    if (kind == QStringLiteral("unfinished")) {
        return {"badge-clock.svg", "#60a5fa", "#2563eb"};
    }
    if (kind == QStringLiteral("finished")) {
        return {"badge-check.svg", "#4ade80", "#15803d"};
    }
    if (kind == QStringLiteral("video")) {
        return {"badge-video.svg", "#c084fc", "#7c3aed"};
    }
    if (kind == QStringLiteral("music")) {
        return {"badge-music.svg", "#f472b6", "#be185d"};
    }
    if (kind == QStringLiteral("documents")) {
        return {"badge-document.svg", "#60a5fa", "#1d4ed8"};
    }
    if (kind == QStringLiteral("programs")) {
        return {"badge-program.svg", "#fbbf24", "#b45309"};
    }
    if (kind == QStringLiteral("compressed")) {
        return {"badge-archive.svg", "#fb923c", "#c2410c"};
    }
    if (kind == QStringLiteral("other")) {
        return {"badge-file.svg", "#94a3b8", "#64748b"};
    }
    return {"badge-download.svg", "#4ade80", "#15803d"};
}

QString normalizedSidebarKind(QString kind)
{
    if (kind.startsWith(QStringLiteral("cat:"))) {
        kind = kind.mid(4);
    }
    return kind.toLower();
}

} // namespace

QIcon action(const QString &name)
{
    ActionStyle style;
    if (!actionStyle(name, &style)) {
        return {};
    }
    const QString key = name + (darkTheme() ? QStringLiteral("|d") : QStringLiteral("|l"));
    if (const auto it = actionCache().constFind(key); it != actionCache().constEnd()) {
        return it.value();
    }

    const QByteArray svg =
        colorized(loadSvg(QStringLiteral(":/icons/phosphor/") + QLatin1String(style.asset)),
                  themed(style.dark, style.light));
    const QIcon icon =
        makeIcon(svg, {16, 20, 24, 28, 30, 32, 40, 48, 64});
    actionCache().insert(key, icon);
    return icon;
}

QIcon sidebar(const QString &kind)
{
    const QString normalized = normalizedSidebarKind(kind);
    const BadgeStyle badge = badgeStyle(normalized);
    const QString key =
        normalized + (darkTheme() ? QStringLiteral("|d") : QStringLiteral("|l"));
    if (const auto it = sidebarCache().constFind(key); it != sidebarCache().constEnd()) {
        return it.value();
    }

    const QByteArray svg =
        colorized(loadSvg(QStringLiteral(":/icons/phosphor/") + QLatin1String(badge.asset)),
                  themed(badge.dark, badge.light));
    const QIcon icon = makeIcon(svg, {20, 24, 28, 30, 32, 40, 48, 64});
    sidebarCache().insert(key, icon);
    return icon;
}

QIcon fileType(const QString &fileName)
{
    const FileTypes::Kind kind = FileTypes::kindForFileName(fileName);
    const QString key = QString::number(static_cast<int>(kind))
        + (darkTheme() ? QStringLiteral("|d") : QStringLiteral("|l"));
    if (const auto it = fileCache().constFind(key); it != fileCache().constEnd()) {
        return it.value();
    }

    const KindStyle style = kindStyle(kind);
    const QByteArray svg =
        colorized(loadSvg(QStringLiteral(":/icons/phosphor/") + QLatin1String(style.asset)),
                  themed(style.dark, style.light));
    const QIcon icon = makeIcon(svg, {16, 20, 24, 32, 40, 48, 64});
    fileCache().insert(key, icon);
    return icon;
}

QIcon menu(const QString &name)
{
    const QString key = name + (darkTheme() ? QStringLiteral("|d") : QStringLiteral("|l"));
    if (const auto it = menuCache().constFind(key); it != menuCache().constEnd()) {
        return it.value();
    }
    const QColor color = themed("#d4d4d4", "#3f3f46");
    const QByteArray svg =
        colorized(loadSvg(QStringLiteral(":/icons/phosphor/") + name + QStringLiteral(".svg")),
                  color);
    const QIcon icon = makeIcon(svg, {16, 20, 24, 32});
    menuCache().insert(key, icon);
    return icon;
}

QIcon brandIcon()
{
    if (!brandCache().isNull()) {
        return brandCache();
    }
    const QByteArray svg = loadSvg(QStringLiteral(":/brand/anchor-emerald-icon-dark.svg"));
    brandCache() = makeIcon(svg, {16, 24, 32, 48, 64, 128, 256});
    return brandCache();
}

QPixmap brandMark(int size)
{
    const QString asset = darkTheme() ? QStringLiteral(":/brand/anchor-emerald-mark-on-dark.svg")
                                      : QStringLiteral(":/brand/anchor-emerald-mark-on-light.svg");
    const QScreen *screen = QGuiApplication::primaryScreen();
    const qreal ratio = screen ? screen->devicePixelRatio() : 1.0;
    QPixmap pixmap = render(loadSvg(asset), qRound(size * ratio));
    if (!pixmap.isNull()) {
        pixmap.setDevicePixelRatio(ratio);
    }
    return pixmap;
}

void clearCache()
{
    actionCache().clear();
    sidebarCache().clear();
    fileCache().clear();
    menuCache().clear();
    brandCache() = QIcon();
}

} // namespace Icons
