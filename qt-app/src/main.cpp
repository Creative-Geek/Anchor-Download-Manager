#include "HostClient.h"
#include "HostPaths.h"
#include "Icons.h"
#include "Log.h"
#include "MainWindow.h"
#include "SingleInstance.h"
#include "Theme.h"

#include <QApplication>
#include <QDir>
#include <QLockFile>
#include <QRegularExpression>

#if defined(Q_OS_WIN)
#define NOMINMAX
#include <windows.h>
#include <shobjidl.h>
#endif

/// How long the window waits for the host's first `settings` before opening anyway. ADR-0013 has
/// the debug console decided before the window opens; a host that is slower than this is picked up
/// by the window's own settings handling, and `Log` replays what arrived in the meantime.
constexpr int kSettingsWaitMs = 400;

int main(int argc, char *argv[])
{
#if defined(Q_OS_WIN)
    // A stable taskbar identity. Without it Windows groups the button by executable path and may
    // use the shortcut's icon (or the generic exe icon) instead of the embedded app mark.
    SetCurrentProcessExplicitAppUserModelID(L"Anchor.DownloadManager");

    // Use Qt's Windows 11 style on every Windows version. Windows 11 already picks it; on
    // Windows 10 it is the only Qt style that paints from the palette, so it is what lets the
    // system's dark mode reach the app — the Vista style always replaces the dark palette with
    // the light one. Set before QApplication so the style is chosen at construction, not swapped
    // in after the platform palette was built for the Vista style.
    qputenv("QT_STYLE_OVERRIDE", "windows11");
#endif

    QApplication app(argc, argv);

    // Windows uses Tahoma 8; macOS/Linux keep the native system font. Set before the first widget
    // so every layout is measured against the font it will actually display (ADR-0027).
    Theme::applyApplicationFont();

    // The saved theme (ADR-0095): Light/Dark overrides the scheme Qt reads from the platform, so
    // the Windows 11 style repaints from the choice instead of the desktop's. Before the accent,
    // which reads the resulting palette.
    Theme::applyMode();

    // The brand accent replaces the desktop accent for everything the Windows 11 style paints.
    // Before the first window, so no widget is ever shown in the old colour (Theme.cpp).
    Theme::applyBrandAccent();

    // Follow a desktop light/dark change while the choice is System (ADR-0163).
    Theme::installSystemWatcher();

    QApplication::setApplicationName(QStringLiteral("Anchor"));
    QApplication::setOrganizationName(QStringLiteral("Anchor"));
    // From CMake, which reads the Cargo workspace version (ADR-0147); the installer and the
    // executable's version resource come from the same value.
    QApplication::setApplicationVersion(QStringLiteral(ANCHOR_VERSION));
    QApplication::setQuitOnLastWindowClosed(false);
    QApplication::setWindowIcon(Icons::brandIcon());

    QString user = qEnvironmentVariable("USERNAME", QStringLiteral("default"));
    user.replace(QRegularExpression(QStringLiteral("[^A-Za-z0-9_.-]")), QStringLiteral("_"));
    const QString instanceKey = QStringLiteral("anchor-qt-") + user;

    // Windows named pipes allow several server instances with one name, so QLocalServer
    // alone is not an exclusive guard. The lock file is the authority; the pipe only
    // carries the "show" request to the process that owns it.
    const QString dataDir = HostPaths::dataDir();
    QDir().mkpath(dataDir);
    QLockFile instanceLock(QDir(dataDir).filePath(QStringLiteral("qt.lock")));
    instanceLock.setStaleLockTime(30000);
    if (!instanceLock.tryLock(200)) {
        SingleInstance::notify(instanceKey);
        return 0;
    }

    SingleInstance instance(instanceKey);
    if (!instance.isPrimary()) {
        SingleInstance::notify(instanceKey);
        return 0;
    }

    // The log file is always kept and the handler feeds it from the first line, but it is opened
    // only once this process is the one that owns the data directory: a second launch that just
    // hands the request over has no business rotating or appending to the running window's file.
    Log::install();

    qInfo().noquote() << "Anchor" << QApplication::applicationVersion() << "starting; data"
                      << QDir::toNativeSeparators(dataDir) << "logs"
                      << QDir::toNativeSeparators(Log::logsDir(dataDir));

    HostClient client;
    MainWindow window(&client);
    QObject::connect(&instance, &SingleInstance::showRequested, &window,
                     &MainWindow::showFromTray);

    client.start();
    if (client.waitForSettings(kSettingsWaitMs)) {
        Log::setDebugEnabled(client.debugMode());
    }

    // A handoff that starts this process asked for a download, not for the browser to be covered
    // With a tray icon available, a background launch opens the tray icon only and waits for add
    // dialogs. Without a tray there would be no way back to the window, so a tray-less desktop
    // still opens it.
    if (MainWindow::startedFromHandoff(QCoreApplication::arguments()) && window.haveTray()) {
        qInfo().noquote() << "started by a browser handoff: coming up in the tray";
    } else {
        window.show();
    }

    return app.exec();
}
