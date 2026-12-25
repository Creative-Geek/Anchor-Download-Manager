#include "tst_anchor_qt.h"

#include "AddDialogFrame.h"
#include "AddFlow.h"
#include "DownloadCompleteDialog.h"
#include "DownloadWindow.h"
#include "DuplicateDialog.h"
#include "HostClient.h"
#include "JobSummary.h"
#include "MainWindow.h"
#include "RefreshWaitDialog.h"
#include "SettingsDialog.h"
#include "TaskbarProgress.h"

#include <QCheckBox>
#include <QDir>
#include <QFile>
#include <QJsonObject>
#include <QLabel>
#include <QLayout>
#include <QLineEdit>
#include <QMetaObject>
#include <QProgressDialog>
#include <QRadioButton>
#include <QSpinBox>
#include <QTabWidget>
#include <QTreeWidget>
#include <QtTest>

void TestAnchorQt::completedProvisionalIsShownNotNumbered()
{
    using AddFlow::ProvisionalStart;
    // P-37: a dialog-time download that finished while File Info was open is revealed as the
    // completed download. It must not go through check_target, which would number the file `_2`.
    QCOMPARE(AddFlow::provisionalStartFor(true, QStringLiteral("Completed")),
             ProvisionalStart::ShowCompleted);
    QCOMPARE(AddFlow::provisionalStartFor(true, QStringLiteral("Downloading")),
             ProvisionalStart::CheckTarget);
    QCOMPARE(AddFlow::provisionalStartFor(true, QStringLiteral("Verifying")),
             ProvisionalStart::CheckTarget);
    QCOMPARE(AddFlow::provisionalStartFor(false, QStringLiteral("Completed")),
             ProvisionalStart::CheckTarget);
}

void TestAnchorQt::addFlowCategoriesAndThirdChoice()
{
    using AddFlow::Category;
    QCOMPARE(AddFlow::categoryForFileName(QStringLiteral("file.zip")), Category::Compressed);
    QCOMPARE(AddFlow::categoryForFileName(QStringLiteral("FILE.ISO")), Category::Compressed);
    QCOMPARE(AddFlow::categoryForFileName(QStringLiteral("paper.pdf")), Category::Documents);
    QCOMPARE(AddFlow::categoryForFileName(QStringLiteral("song.mp3")), Category::Music);
    QCOMPARE(AddFlow::categoryForFileName(QStringLiteral("setup.exe")), Category::Programs);
    QCOMPARE(AddFlow::categoryForFileName(QStringLiteral("movie.mkv")), Category::Video);
    QCOMPARE(AddFlow::categoryForFileName(QStringLiteral("notes.xyz")), Category::General);
    QCOMPARE(AddFlow::categoryFolder(Category::General), QString());
    QCOMPARE(AddFlow::categoryFolder(Category::Video), QStringLiteral("Video"));

    // The Add dialog opens at the host's folder, falling back to the system Downloads folder
    // while the host has none (ADR-0022). Only a single default folder is kept, with no separate
    // remembered path.
    QCOMPARE(AddFlow::baseDownloadDir(QStringLiteral("D:/Media")),
             QStringLiteral("D:/Media"));
    QCOMPARE(AddFlow::baseDownloadDir(QString()), AddFlow::systemDownloadDir());
    QCOMPARE(AddFlow::baseDownloadDir(QStringLiteral("   ")), AddFlow::systemDownloadDir());

    // Anchor nests category folders under the base directory.
    QCOMPARE(AddFlow::categoryDir(QStringLiteral("D:/Media"), Category::General),
             QStringLiteral("D:/Media"));
    QCOMPARE(AddFlow::categoryDir(QStringLiteral("D:/Media"), Category::Video),
             QStringLiteral("D:/Media/Video"));

    // ADR-0020 decision 2: an unfinished owner resumes, a complete target is shown, and a
    // partial untracked file offers neither.
    TargetCheck owned;
    owned.resumableJobId = QStringLiteral("job-1");
    QCOMPARE(AddFlow::thirdChoiceFor(owned, 1024), ThirdChoice::Resume);

    TargetCheck complete;
    complete.exists = true;
    complete.existingSize = 1024;
    QCOMPARE(AddFlow::thirdChoiceFor(complete, 1024), ThirdChoice::ShowCompleted);

    TargetCheck partial = complete;
    partial.existingSize = 512;
    QCOMPARE(AddFlow::thirdChoiceFor(partial, 1024), ThirdChoice::None);

    TargetCheck unknown = complete;
    QCOMPARE(AddFlow::thirdChoiceFor(unknown, std::nullopt), ThirdChoice::None);

    // Late server name prompt: ask only for a non-empty different name; compare filenames
    // case-insensitively on Windows.
    QVERIFY(AddFlow::serverNameDiffers(QStringLiteral("gen"),
                                       QStringLiteral("report-50MB.docx")));
    QVERIFY(!AddFlow::serverNameDiffers(QStringLiteral("Report.docx"),
                                        QStringLiteral("report.docx")));
    QVERIFY(!AddFlow::serverNameDiffers(QString(), QStringLiteral("report.docx")));
    QVERIFY(!AddFlow::serverNameDiffers(QStringLiteral("gen"), QString()));

    // A collision-numbered chosen name is the server's name, not a late different name.
    QVERIFY(!AddFlow::serverNameDiffers(QStringLiteral("report_2.docx"),
                                        QStringLiteral("report.docx")));
    QVERIFY(!AddFlow::serverNameDiffers(QStringLiteral("Report_3.DOCX"),
                                        QStringLiteral("report.docx")));
    QVERIFY(!AddFlow::serverNameDiffers(QStringLiteral("archive.tar_2.gz"),
                                        QStringLiteral("archive.tar.gz")));
    QVERIFY(!AddFlow::serverNameDiffers(QStringLiteral("report_2.docx"),
                                        QStringLiteral("report_2.docx")));
    QVERIFY(AddFlow::serverNameDiffers(QStringLiteral("report_2.docx"),
                                       QStringLiteral("report_3.docx")));
    QVERIFY(AddFlow::serverNameDiffers(QStringLiteral("report_v2.docx"),
                                       QStringLiteral("report.docx")));
    QVERIFY(AddFlow::serverNameDiffers(QStringLiteral("report_2.docx"),
                                       QStringLiteral("report.txt")));
    QVERIFY(AddFlow::serverNameDiffers(QStringLiteral("report.docx"),
                                       QStringLiteral("report_2.docx")));

    // Ownership wins even when a file of the right size is present.
    TargetCheck ownedComplete = complete;
    ownedComplete.resumableJobId = QStringLiteral("job-2");
    QCOMPARE(AddFlow::thirdChoiceFor(ownedComplete, 1024), ThirdChoice::Resume);

    // An untracked file on disk is numbered silently even when its size matches the incoming
    // file; only a file targeted by one of our jobs prompts as a duplicate.
    TargetCheck untracked = complete;
    untracked.fileName = QStringLiteral("podcast-50MB.mp3");
    untracked.suggestedName = QStringLiteral("podcast-50MB_2.mp3");
    QCOMPARE(AddFlow::targetActionFor(untracked, /*ownedByUs=*/false,
                                      AddFlow::thirdChoiceFor(untracked, 1024)),
             AddFlow::TargetAction::Numbered);

    // A tracked download targeting that name triggers a download-list collision prompt.
    QCOMPARE(AddFlow::targetActionFor(untracked, /*ownedByUs=*/true, ThirdChoice::None),
             AddFlow::TargetAction::Ask);
    // Something of ours to resume is asked about too.
    QCOMPARE(AddFlow::targetActionFor(untracked, false, ThirdChoice::Resume),
             AddFlow::TargetAction::Ask);

    // Nothing in the way.
    TargetCheck free;
    free.fileName = untracked.fileName;
    QCOMPARE(AddFlow::targetActionFor(free, false, ThirdChoice::None),
             AddFlow::TargetAction::Free);
    // A taken name with no suggested alternative is left to the engine's publish-time bump.
    TargetCheck noSuggestion = untracked;
    noSuggestion.suggestedName.clear();
    QCOMPARE(AddFlow::targetActionFor(noSuggestion, false, ThirdChoice::None),
             AddFlow::TargetAction::Free);
}

void TestAnchorQt::duplicateDialogPreviewFollowsRenameChoice()
{
    TargetCheck check;
    check.fileName = QStringLiteral("backup-200MB.rar");
    check.suggestedName = QStringLiteral("backup-200MB_2.rar");
    check.exists = true;

    // The third radio's wording is computed dynamically: completed targets offer the completion
    // dialog, while unfinished owners offer a resume.
    DuplicateDialog completed(check, ThirdChoice::ShowCompleted, true);
    auto *third = completed.findChild<QRadioButton *>(QStringLiteral("thirdChoice"));
    auto *rename = completed.findChild<QRadioButton *>(QStringLiteral("renameChoice"));
    auto *preview = completed.findChild<QLabel *>(QStringLiteral("renamePreview"));
    QVERIFY(third);
    QVERIFY(rename);
    QVERIFY(preview);
    QCOMPARE(third->text(), QStringLiteral("Show the completed download"));
    // The preview names the numbered copy, so it must stay hidden while another choice is active.
    QVERIFY(preview->isHidden());
    QCOMPARE(completed.width(), 430);
    QVERIFY(completed.height() < 220);
    const int hiddenHeight = completed.height();

    // Choosing the rename option reveals it and grows the dialog by that row; choosing the
    // third choice hides it and removes the row again.
    rename->setChecked(true);
    QVERIFY(!preview->isHidden());
    QVERIFY(completed.height() > hiddenHeight);
    third->setChecked(true);
    QVERIFY(preview->isHidden());
    QCOMPARE(completed.height(), hiddenHeight);

    DuplicateDialog resume(check, ThirdChoice::Resume, true);
    auto *resumeThird = resume.findChild<QRadioButton *>(QStringLiteral("thirdChoice"));
    QVERIFY(resumeThird);
    QCOMPARE(resumeThird->text(), QStringLiteral("Resume the download"));
    QCOMPARE(resume.policy(), QStringLiteral("resume"));
    QCOMPARE(resume.width(), 430);

    // URL-duplicate prompt for an address already in the list: displays the address, combined
    // completed/resume third choice, numbered copy selected by default, and no extra preview row.
    DuplicateDialog urlDialog(check, ThirdChoice::ShowCompleted, true, nullptr,
                              DuplicateDialog::Mode::UrlDuplicate,
                              QStringLiteral("https://cdn.example.test/file.zip"));
    auto *urlThird = urlDialog.findChild<QRadioButton *>(QStringLiteral("thirdChoice"));
    auto *urlRename = urlDialog.findChild<QRadioButton *>(QStringLiteral("renameChoice"));
    auto *urlPreview = urlDialog.findChild<QLabel *>(QStringLiteral("renamePreview"));
    auto *urlAddress = urlDialog.findChild<QLineEdit *>(QStringLiteral("duplicateUrl"));
    QVERIFY(urlThird);
    QVERIFY(urlRename);
    QVERIFY(urlAddress);
    QVERIFY(!urlPreview);
    QCOMPARE(urlThird->text(),
             QStringLiteral("If existing file is complete, show download complete dialog; "
                            "otherwise resume it."));
    QVERIFY(urlRename->isChecked());
    QVERIFY(!urlThird->isChecked());
    QCOMPARE(urlAddress->text(), QStringLiteral("https://cdn.example.test/file.zip"));
    QCOMPARE(urlDialog.policy(), QStringLiteral("rename"));
}

void TestAnchorQt::rememberedPathUpdatesTheHostFolder()
{
    const QJsonObject host{
        {QStringLiteral("max_conns_per_file"), 8},
        {QStringLiteral("max_concurrent_jobs"), 3},
        {QStringLiteral("default_download_dir"), QStringLiteral("D:/Downloads")},
        {QStringLiteral("speed_limit_global"), 1048576},
        {QStringLiteral("debug_mode"), false},
    };

    // Ticked: the folder chosen for the add becomes the host's default download directory, while
    // the remaining settings travel unchanged.
    const QJsonObject update =
        AddFlow::rememberedPathUpdate(host, QStringLiteral("E:/Media"), true);
    QCOMPARE(update.size(), 5);
    QCOMPARE(update.value(QStringLiteral("default_download_dir")).toString(),
             QStringLiteral("E:/Media"));
    QCOMPARE(update.value(QStringLiteral("max_conns_per_file")).toInt(), 8);
    QCOMPARE(update.value(QStringLiteral("max_concurrent_jobs")).toInt(), 3);
    QCOMPARE(update.value(QStringLiteral("speed_limit_global")).toDouble(), double(1048576));
    QCOMPARE(update.value(QStringLiteral("debug_mode")).toBool(), false);

    // The first add that ticks the box on a host with no folder of its own still stores one.
    QJsonObject fresh = host;
    fresh.insert(QStringLiteral("default_download_dir"), QJsonValue::Null);
    QCOMPARE(AddFlow::rememberedPathUpdate(fresh, QStringLiteral("E:/Media"), true)
                 .value(QStringLiteral("default_download_dir"))
                 .toString(),
             QStringLiteral("E:/Media"));

    // Unticked writes nothing at all, leaving the next add at the previous default folder.
    QVERIFY(AddFlow::rememberedPathUpdate(host, QStringLiteral("E:/Media"), false).isEmpty());

    // No folder to store, or a reply that is not the whole record, sends nothing rather than
    // resetting the values it does not carry to the DTO's defaults (host `apply_settings`).
    QVERIFY(AddFlow::rememberedPathUpdate(host, QString(), true).isEmpty());
    QVERIFY(AddFlow::rememberedPathUpdate(
                QJsonObject{{QStringLiteral("default_download_dir"),
                             QStringLiteral("D:/Downloads")}},
                QStringLiteral("E:/Media"), true)
                .isEmpty());
}

void TestAnchorQt::rememberPathControlStates()
{
    using AddFlow::Category;
    // Show the checkbox for every category with its name in the label; currently only General
    // persists a custom folder on the host.
    QCOMPARE(AddFlow::rememberPathLabel(QStringLiteral("General")),
             QStringLiteral("Remember this path for \"General\" category"));
    QCOMPARE(AddFlow::rememberPathLabel(QStringLiteral("Compressed")),
             QStringLiteral("Remember this path for \"Compressed\" category"));
    QVERIFY(AddFlow::rememberPathEnabled(Category::General));
    QVERIFY(!AddFlow::rememberPathEnabled(Category::Compressed));
    QVERIFY(!AddFlow::rememberPathEnabled(Category::Documents));
    QVERIFY(!AddFlow::rememberPathEnabled(Category::Music));
    QVERIFY(!AddFlow::rememberPathEnabled(Category::Programs));
    QVERIFY(!AddFlow::rememberPathEnabled(Category::Video));
    QVERIFY(!AddFlow::rememberPathEnabled(Category::Count));
}

void TestAnchorQt::addDialogFrameMatchesWindowRules()
{
    // Top-level dialog frame flags: minimize button, no maximize button or thick resize frame,
    // and unowned on the desktop so Windows gives it its own taskbar button.
    const Qt::WindowFlags flags = AddDialogFrame::windowFlags();
    QVERIFY(flags.testFlag(Qt::Window));
    QVERIFY(flags.testFlag(Qt::WindowMinimizeButtonHint));
    QVERIFY(!flags.testFlag(Qt::WindowMaximizeButtonHint));
    // Without this the platform default puts a maximize box back on the frame.
    QVERIFY(flags.testFlag(Qt::CustomizeWindowHint));
    // Download progress windows stay normal non-topmost windows.
    QVERIFY(!flags.testFlag(Qt::WindowStaysOnTopHint));

    // File Info and Download Complete dialogs stay above other windows until minimized or closed,
    // while keeping the minimize button and omitting maximize.
    const Qt::WindowFlags onTop = AddDialogFrame::windowFlags(true);
    QCOMPARE(onTop & ~Qt::WindowStaysOnTopHint, flags);
    QVERIFY(onTop.testFlag(Qt::WindowStaysOnTopHint));
    QVERIFY(onTop.testFlag(Qt::WindowMinimizeButtonHint));
    QVERIFY(!onTop.testFlag(Qt::WindowMaximizeButtonHint));

    const QSize dialog(572, 216);

    // Centered on the available work area without remembering screen position between runs.
    QCOMPARE(AddDialogFrame::centeredOn(dialog, QRect(0, 0, 1920, 1040)), QPoint(674, 412));
    // A second monitor's work area centres it on that monitor.
    QCOMPARE(AddDialogFrame::centeredOn(dialog, QRect(1920, 0, 1920, 1040)), QPoint(2594, 412));
    // A work area smaller than the dialog still gets it at a corner rather than off screen.
    QCOMPARE(AddDialogFrame::centeredOn(dialog, QRect(0, 0, 320, 200)), QPoint(0, 0));

    // Stacking rule (P-23): a new File Info dialog nudges only its immediate predecessor upward by
    // that predecessor's full height plus 5 px, keeping the predecessor's left edge aligned.
    const QRect predecessor(100, 300, 576, 237);
    QCOMPARE(AddDialogFrame::predecessorAfterNew(predecessor, QRect(100, 200, 576, 237)),
             QPoint(100, 200 - 237 - 5));
    // dx stays 0 even when the new dialog is centred on another monitor: only y moves.
    QCOMPARE(AddDialogFrame::predecessorAfterNew(QRect(500, 40, 576, 237),
                                                 QRect(-100, 120, 576, 237)),
             QPoint(500, 120 - 237 - 5));
}

void TestAnchorQt::completeDialogGetsUnownedFloatingWindowShape()
{
    // The completion dialog is an unowned desktop window with its own taskbar button, a minimize
    // button, no maximize button, and stays above other windows until minimized or closed. Closing
    // it while the main window lives in the tray does not quit the app.
    JobSummary job;
    job.state = QStringLiteral("Completed");
    job.url = QStringLiteral("https://example.com/a.zip");
    job.destDir = QDir::tempPath();
    job.fileName = QStringLiteral("a.zip");
    job.total = 104857600;
    job.downloaded = 104857600;
    job.startedAt = 0;
    job.completedAt = 10;

    DownloadCompleteDialog dialog(job);
    // The dialog is its own window: the completed-dialog call site is what stopped passing the
    // main window as its parent, and this asserts the shape that parentlessness buys.
    QVERIFY(dialog.windowFlags().testFlag(Qt::Window));
    QVERIFY(dialog.windowFlags().testFlag(Qt::WindowStaysOnTopHint));
    QVERIFY(dialog.windowFlags().testFlag(Qt::WindowMinimizeButtonHint));
    QVERIFY(dialog.windowFlags().testFlag(Qt::WindowCloseButtonHint));
    QVERIFY(!dialog.windowFlags().testFlag(Qt::WindowMaximizeButtonHint));
    QVERIFY(!dialog.testAttribute(Qt::WA_QuitOnClose));
    QVERIFY(!dialog.isModal());

    // Fixed 460 x 215 layout: two-line summary, captions above the fields, and one 92 x 23 button
    // size. The label heights are pinned so the fixed 460 x 215 client is fully accounted for.
    dialog.ensurePolished();
    if (QLayout *layout = dialog.layout()) {
        layout->invalidate();
        layout->activate();
    }
    auto *summary = dialog.findChild<QLabel *>(QStringLiteral("completionSummary"));
    auto *addressLabel = dialog.findChild<QLabel *>(QStringLiteral("addressValueLabel"));
    auto *addressValue = dialog.findChild<QWidget *>(QStringLiteral("addressValue"));
    auto *pathLabel = dialog.findChild<QLabel *>(QStringLiteral("pathValueLabel"));
    auto *pathValue = dialog.findChild<QWidget *>(QStringLiteral("pathValue"));
    QVERIFY(summary);
    QVERIFY(addressLabel);
    QVERIFY(addressValue);
    QVERIFY(pathLabel);
    QVERIFY(pathValue);
#if defined(Q_OS_MACOS)
    // macOS keeps the platform's own control metrics, so the dialog is taller than the Windows
    // template while the template width is kept (ADR-0142). The shape this test is really about —
    // the width, the two-line summary, captions above their fields — has to survive either way.
    QCOMPARE(dialog.width(), 460);
    QVERIFY(dialog.height() >= 215);
#else
    QCOMPARE(dialog.size(), QSize(460, 215));
#endif
    QCOMPARE(summary->text(),
             QStringLiteral("Download complete\nDownloaded 100.00  MB (104857600 Bytes)"));
#if !defined(Q_OS_MACOS)
    QCOMPARE(summary->height(), 52);
#endif
    QCOMPARE(addressLabel->text(), QStringLiteral("Address"));
    QCOMPARE(pathLabel->text(), QStringLiteral("The file saved as"));
    QVERIFY(addressLabel->y() < addressValue->y());
    QVERIFY(pathLabel->y() < pathValue->y());
#if defined(Q_OS_MACOS)
    QVERIFY(addressValue->width() > 300);
    QVERIFY(pathValue->width() > 300);
#else
    QCOMPARE(addressValue->width(), 438);
    QCOMPARE(pathValue->width(), 438);
#endif
    auto *suppress = dialog.findChild<QWidget *>(QStringLiteral("suppressCheck"));
    QVERIFY(suppress);
#if !defined(Q_OS_MACOS)
    QCOMPARE(suppress->x(), 24);
#endif

    const QStringList buttonNames = {QStringLiteral("openButton"),
                                     QStringLiteral("openWithButton"),
                                     QStringLiteral("openFolderButton"),
                                     QStringLiteral("closeButton")};
    for (const QString &name : buttonNames) {
        auto *button = dialog.findChild<QWidget *>(name);
        QVERIFY2(button, qPrintable(name));
#if defined(Q_OS_MACOS)
        // Natural macOS command buttons: at least 92 px wide and at the platform's own height.
        QVERIFY(button->width() >= 92);
        QVERIFY(button->height() > 23);
#else
        QCOMPARE(button->size(), QSize(92, 23));
#endif
    }

    // ADR-0114: the shell's Open With chooser is Windows-only, so Linux hides the button
    // instead of offering a command that does nothing. Showing the dialog makes isVisible()
    // meaningful for a child that the layout would otherwise leave unshown.
    auto *openWith = dialog.findChild<QWidget *>(QStringLiteral("openWithButton"));
    QVERIFY(openWith);
    dialog.show();
    QTest::qWait(10);
#if defined(Q_OS_WIN)
    QVERIFY(openWith->isVisible());
#else
    QVERIFY(!openWith->isVisible());
#endif
}

void TestAnchorQt::settingsHidesTheWindowsOnlyDebugConsole()
{
    // ADR-0114: the debug console is a Windows console, so Linux removes the row instead of
    // offering a setting that cannot do anything. The hidden box still round-trips debug_mode.
    HostClient client;
    SettingsDialog dialog(&client);
    auto *debug = dialog.findChild<QCheckBox *>(QStringLiteral("debugCheck"));
    QVERIFY(debug);
    dialog.show();
    QTest::qWait(10);
#if defined(Q_OS_WIN)
    QVERIFY(debug->isVisible());
#else
    QVERIFY(!debug->isVisible());
#endif
}

void TestAnchorQt::settingsOpensOnTheRequestedTab()
{
    // The speed-limit chip's right click (owner, 2026-12-13) lands on Connection; an ordinary
    // Settings open still starts on General.
    HostClient client;
    SettingsDialog connection(&client, nullptr, SettingsDialog::Tab::Connection);
    auto *tabs = connection.findChild<QTabWidget *>(QStringLiteral("settingsTabs"));
    QVERIFY(tabs);
    QCOMPARE(tabs->currentIndex(), 2);
    QCOMPARE(tabs->tabText(2), QStringLiteral("Connection"));

    SettingsDialog general(&client);
    auto *generalTabs = general.findChild<QTabWidget *>(QStringLiteral("settingsTabs"));
    QVERIFY(generalTabs);
    QCOMPARE(generalTabs->currentIndex(), 0);
}

void TestAnchorQt::aboutCarriesTheLicenseTexts()
{
    // The About window's licenses box reads these three documents from build-time resources
    // (ADR-0147, ADR-0148); the installer ships the same files beside the executable.
    QFile gpl(QStringLiteral(":/legal/LICENSE"));
    QVERIFY(gpl.open(QIODevice::ReadOnly | QIODevice::Text));
    const QString gplText = QString::fromUtf8(gpl.readAll());
    QVERIFY(gplText.contains(QStringLiteral("GNU GENERAL PUBLIC LICENSE")));
    QVERIFY(gplText.contains(QStringLiteral("Version 3")));

    QFile notices(QStringLiteral(":/legal/THIRD-PARTY-NOTICES.md"));
    QVERIFY(notices.open(QIODevice::ReadOnly | QIODevice::Text));
    const QString text = QString::fromUtf8(notices.readAll());
    QVERIFY(text.contains(QStringLiteral("Qt 6")));
    QVERIFY(text.contains(QStringLiteral("Phosphor Icons")));
    QVERIFY(text.contains(QStringLiteral("Microsoft Visual C++ runtime")));

    QFile lgpl(QStringLiteral(":/legal/LGPL-3.0.txt"));
    QVERIFY(lgpl.open(QIODevice::ReadOnly | QIODevice::Text));
    QVERIFY(QString::fromUtf8(lgpl.readAll())
                .contains(QStringLiteral("GNU LESSER GENERAL PUBLIC LICENSE")));
}

void TestAnchorQt::downloadWindowRestoresSpeedLimiter()
{
    // A stopped job that had a limiter carries it back when its progress window is reopened.
    // The checked box and the editable value must both come back; restoring the tick through
    // the suppressed toggle path used to leave the number field greyed out.
    JobSummary job;
    job.id = QStringLiteral("job-1");
    job.fileName = QStringLiteral("file.bin");
    job.state = QStringLiteral("Paused");
    job.total = 100 * 1024;
    job.downloaded = 40 * 1024;
    job.speedLimit = 10 * 1024;

    DownloadWindow window(nullptr, job, QString());
    auto *enabled = window.findChild<QCheckBox *>(QStringLiteral("limitEnabled"));
    auto *value = window.findChild<QSpinBox *>(QStringLiteral("limitValue"));
    QVERIFY(enabled);
    QVERIFY(value);
    QVERIFY(enabled->isChecked());
    QVERIFY(value->isEnabled());
    QCOMPARE(value->value(), 10);
}

void TestAnchorQt::downloadWindowPutsMetricsInTheFirstTab()
{
    // Layout: the tab strip sits at the top, URL/status rows occupy the first tab's page, and
    // the connection table sits below the action buttons. Hiding details leaves the tabs and
    // metrics visible.
    JobSummary job;
    job.id = QStringLiteral("job-1");
    job.fileName = QStringLiteral("file.bin");
    job.state = QStringLiteral("Paused");

    DownloadWindow window(nullptr, job, QString());
    // Baseline 548x412 client size plus 14x8 padding. macOS keeps its own control metrics, so the
    // window grows to fit them rather than clipping at the Windows template (ADR-0142).
#if defined(Q_OS_MACOS)
    QCOMPARE(window.width(), 562);
    QVERIFY(window.height() >= 420);
#else
    QCOMPARE(window.size(), QSize(562, 420));
#endif
    auto *tabs = window.findChild<QTabWidget *>(QStringLiteral("tabs"));
    auto *url = window.findChild<QLabel *>(QStringLiteral("urlValue"));
    auto *table = window.findChild<QTreeWidget *>(QStringLiteral("connectionsTable"));
    auto *details = window.findChild<QWidget *>(QStringLiteral("detailsBlock"));
    QVERIFY(tabs);
    QVERIFY(url);
    QVERIFY(table);
    QVERIFY(details);
    QVERIFY(tabs->isAncestorOf(url));
    QVERIFY(!tabs->isAncestorOf(table));
    // Progress window is resizable and can be maximized.
    QVERIFY(window.windowFlags().testFlag(Qt::WindowMaximizeButtonHint));
    QVERIFY(window.minimumWidth() >= 480);
    QVERIFY(window.minimumHeight() >= 260);
    QVERIFY(window.maximumWidth() == QWIDGETSIZE_MAX);
    QVERIFY(!details->isHidden());
    QVERIFY(!tabs->isHidden());

    QMetaObject::invokeMethod(&window, "toggleDetails", Qt::DirectConnection);
    QVERIFY(details->isHidden());
    QVERIFY(!tabs->isHidden());
}

void TestAnchorQt::downloadWindowUsesProgressMetricsAndFreezesOnPause()
{
    JobSummary running;
    running.id = QStringLiteral("job-1");
    running.fileName = QStringLiteral("file.bin");
    running.state = QStringLiteral("Downloading");
    running.total = 200 * 1024 * 1024;
    running.downloaded = 93 * 1024 * 1024;
    running.speed = 22 * 1024 * 1024;

    DownloadWindow window(nullptr, running, QString());
    auto *status = window.findChild<QLabel *>(QStringLiteral("statusValue"));
    auto *size = window.findChild<QLabel *>(QStringLiteral("sizeValue"));
    auto *downloaded = window.findChild<QLabel *>(QStringLiteral("downloadedValue"));
    auto *rate = window.findChild<QLabel *>(QStringLiteral("rateValue"));
    auto *timeLeft = window.findChild<QLabel *>(QStringLiteral("timeLeftValue"));
    QVERIFY(status);
    QVERIFY(size);
    QVERIFY(downloaded);
    QVERIFY(rate);
    QVERIFY(timeLeft);

    // Readable size without raw byte count, and Downloaded with percentage.
    QCOMPARE(size->text(), QStringLiteral("200.00 MB"));
    QCOMPARE(downloaded->text(), QStringLiteral("93.00 MB (46.50 %)"));
    QCOMPARE(rate->text(), QStringLiteral("22.00 MB/sec"));
    QCOMPARE(timeLeft->text(), QStringLiteral("4 sec"));

    JobSummary paused = running;
    paused.state = QStringLiteral("Paused");
    paused.speed = 0;
    window.setJob(paused);
    QCOMPARE(status->text(), QStringLiteral("Pause"));
    // The last live rate and ETA stay in place while paused.
    QCOMPARE(rate->text(), QStringLiteral("22.00 MB/sec"));
    QCOMPARE(timeLeft->text(), QStringLiteral("4 sec"));
}

void TestAnchorQt::downloadWindowShowsDurationAndEstimateForHls()
{
    JobSummary running;
    running.id = QStringLiteral("hls-1");
    running.fileName = QStringLiteral("Lecture.mp4");
    running.state = QStringLiteral("Downloading");
    running.total = std::nullopt;
    running.estimatedTotal = qint64(35934699);
    running.durationSecs = 273.0;
    running.downloadedDurationSecs = 136.5;
    running.downloaded = qint64(17 * 1024 * 1024);
    running.speed = qint64(4 * 1024 * 1024);

    DownloadWindow window(nullptr, running, QString());
    auto *sizeCaption = window.findChild<QLabel *>(QStringLiteral("sizeCaption"));
    auto *sizeValue = window.findChild<QLabel *>(QStringLiteral("sizeValue"));
    auto *downloaded = window.findChild<QLabel *>(QStringLiteral("downloadedValue"));
    auto *timeLeft = window.findChild<QLabel *>(QStringLiteral("timeLeftValue"));
    QVERIFY(sizeCaption);
    QVERIFY(sizeValue);
    QVERIFY(downloaded);
    QVERIFY(timeLeft);

    QCOMPARE(sizeCaption->text(), QStringLiteral("Duration"));
    QCOMPARE(sizeValue->text(), QStringLiteral("4 min 33 sec (~34.27 MB)"));
    QCOMPARE(downloaded->text(), QStringLiteral("17.00 MB (50.00 %)"));
    QCOMPARE(timeLeft->text(), QStringLiteral("4 sec"));

    JobSummary completed = running;
    completed.state = QStringLiteral("Completed");
    completed.total = qint64(35934699);
    completed.downloaded = qint64(35934699);
    completed.downloadedDurationSecs = 273.0;
    completed.speed = 0;
    window.setJob(completed);

    QCOMPARE(sizeCaption->text(), QStringLiteral("File size"));
    QCOMPARE(sizeValue->text(), QStringLiteral("34.27 MB"));
    QCOMPARE(downloaded->text(), QStringLiteral("34.27 MB (100.00 %)"));
}

void TestAnchorQt::taskbarProgressTracksTheJobState()
{
    JobSummary job;
    job.state = QStringLiteral("Downloading");
    job.total = 100;
    job.downloaded = 40;

    auto value = TaskbarProgress::valueFor(job);
    QCOMPARE(static_cast<int>(value.state), static_cast<int>(TaskbarProgress::State::Normal));
    QCOMPARE(value.completed, qint64(40));
    QCOMPARE(value.total, qint64(100));

    // Before the probe has a Content-Length there is no fill to show; the bar runs as a marquee.
    job.total.reset();
    value = TaskbarProgress::valueFor(job);
    QCOMPARE(static_cast<int>(value.state),
             static_cast<int>(TaskbarProgress::State::Indeterminate));

    // Windows' copy dialog is the owner's model: paused is yellow at the last position.
    job.total = 100;
    job.state = QStringLiteral("Paused");
    value = TaskbarProgress::valueFor(job);
    QCOMPARE(static_cast<int>(value.state), static_cast<int>(TaskbarProgress::State::Paused));
    QCOMPARE(value.completed, qint64(40));

    // A failure keeps the button red. The resume question is the same kind of stop.
    job.state = QStringLiteral("Failed");
    value = TaskbarProgress::valueFor(job);
    QCOMPARE(static_cast<int>(value.state), static_cast<int>(TaskbarProgress::State::Error));
    job.state = QStringLiteral("NeedsRestart");
    value = TaskbarProgress::valueFor(job);
    QCOMPARE(static_cast<int>(value.state), static_cast<int>(TaskbarProgress::State::Error));

    // Finished and merely queued jobs have nothing to report.
    job.state = QStringLiteral("Completed");
    QCOMPARE(static_cast<int>(TaskbarProgress::valueFor(job).state),
             static_cast<int>(TaskbarProgress::State::None));
    job.state = QStringLiteral("Queued");
    QCOMPARE(static_cast<int>(TaskbarProgress::valueFor(job).state),
             static_cast<int>(TaskbarProgress::State::None));

    // The main window's button sums the running jobs with a known size and ignores paused ones.
    JobSummary running = job;
    running.id = QStringLiteral("a");
    running.state = QStringLiteral("Downloading");
    running.total = 100;
    running.downloaded = 25;
    JobSummary second = running;
    second.id = QStringLiteral("b");
    second.total = 300;
    second.downloaded = 125;
    JobSummary paused = running;
    paused.id = QStringLiteral("c");
    paused.state = QStringLiteral("Paused");
    paused.total = 1000;
    paused.downloaded = 500;

    value = TaskbarProgress::aggregateFor({running, second, paused});
    QCOMPARE(static_cast<int>(value.state), static_cast<int>(TaskbarProgress::State::Normal));
    QCOMPARE(value.completed, qint64(150));
    QCOMPARE(value.total, qint64(400));
    QCOMPARE(static_cast<int>(TaskbarProgress::aggregateFor({paused}).state),
             static_cast<int>(TaskbarProgress::State::None));

    JobSummary unknown = running;
    unknown.total.reset();
    QCOMPARE(static_cast<int>(TaskbarProgress::aggregateFor({unknown}).state),
             static_cast<int>(TaskbarProgress::State::Indeterminate));
}

void TestAnchorQt::refreshAddressFollowsExpiryAndSpliceRules()
{
    // Open the Referer page when available, falling back to the download's own URL when none
    // is known (including literal "Unknown").
    JobSummary job;
    job.id = QStringLiteral("job-1");
    job.fileName = QStringLiteral("backup-200MB.rar");
    job.url = QStringLiteral("https://cdn.example.com/signed/backup-200MB.rar?token=abc");

    bool hasOrigin = true;
    QCOMPARE(RefreshWaitDialog::resolveTargetUrl(job, &hasOrigin), job.url);
    QVERIFY(!hasOrigin);

    job.referer = QStringLiteral("Unknown");
    QCOMPARE(RefreshWaitDialog::resolveTargetUrl(job, &hasOrigin), job.url);
    QVERIFY(!hasOrigin);

    job.referer = QStringLiteral("https://github.com/org/repo/releases/tag/v1");
    QCOMPARE(RefreshWaitDialog::resolveTargetUrl(job, &hasOrigin), job.referer);
    QVERIFY(hasOrigin);

    // First choice is the origin page (the tab the capture came from), falling back to Referer
    // when missing.
    job.originPage = QStringLiteral("https://github.com/org/repo/releases/tag/v2");
    QCOMPARE(RefreshWaitDialog::resolveTargetUrl(job, &hasOrigin), job.originPage);
    QVERIFY(hasOrigin);

    // Step 4: the two message bodies differ only in the first sentence.
    QVERIFY(RefreshWaitDialog::confirmationText(true).startsWith(
        QStringLiteral("ADM will open a web page in your browser where it captured this "
                       "download.")));
    QVERIFY(RefreshWaitDialog::confirmationText(false).startsWith(
        QStringLiteral("Please start the download of the same file from your browser "
                       "manually")));
    QCOMPARE(RefreshWaitDialog::waitingBodyText(job.fileName),
             QStringLiteral("ADM is waiting for the new address to resume the file:\n"
                            "backup-200MB.rar"));
    // The user is about to work in the browser; this window stays above it.
    RefreshWaitDialog waiting(QStringLiteral("job-1"), job.fileName);
    QVERIFY(waiting.windowFlags().testFlag(Qt::WindowStaysOnTopHint));

    // Section 4.2, corrected by the owner's live observation: the same file name is taken without
    // asking, even from another site (a re-signed link often moves host). A different file — even
    // on the same site — asks, because splicing it would lose the browser's copy.
    QVERIFY(RefreshWaitDialog::candidateMatchesAutomatically(
        job, QStringLiteral("https://other.example.org/dl?id=9"),
        QStringLiteral("BACKUP-200MB.rar")));
    QVERIFY(!RefreshWaitDialog::candidateMatchesAutomatically(
        job, QStringLiteral("https://cdn.example.com/other-name.bin"), QStringLiteral("x.bin")));
    QVERIFY(!RefreshWaitDialog::candidateMatchesAutomatically(
        job, QStringLiteral("https://other.example.org/dl?id=9"), QStringLiteral("x.bin")));
    // Same site, different file: ask.
    QVERIFY(!RefreshWaitDialog::candidateMatchesAutomatically(
        job, QStringLiteral("https://cdn.example.com/another.rar"), QStringLiteral("another.rar")));

    // §2.5 / ADR-0043: a refresh resumes against the address the browser ended on, not the page
    // the chain started at. A handoff with no redirect carries no final address, so its own URL is
    // the address.
    QCOMPARE(RefreshWaitDialog::spliceAddress(
                 QStringLiteral("https://send.now/d/1pv7T"),
                 QStringLiteral("https://dl11526.usercdn.com/d/ozy5tg/backup-200MB.rar")),
             QStringLiteral("https://dl11526.usercdn.com/d/ozy5tg/backup-200MB.rar"));
    QCOMPARE(RefreshWaitDialog::spliceAddress(
                 QStringLiteral("https://cdn.example.com/signed/backup-200MB.rar?token=abc"),
                 QString()),
             QStringLiteral("https://cdn.example.com/signed/backup-200MB.rar?token=abc"));

    // Raise the expired-link box whenever an attempt ends on a source result, whether running
    // with partial bytes or resumed from paused 0-byte state. The first frame acts as a baseline.
    JobSummary running;
    running.id = QStringLiteral("job-1");
    running.state = QStringLiteral("Downloading");
    running.downloaded = 600 * 1024;
    JobSummary expired = running;
    expired.state = QStringLiteral("Failed");
    expired.failKind = QStringLiteral("source_changed");
    expired.lastActivated = 10;
    JobSummary stopped;
    stopped.id = QStringLiteral("job-1");
    stopped.state = QStringLiteral("Paused");
    stopped.downloaded = 0;
    JobSummary stoppedExpired = stopped;
    stoppedExpired.state = QStringLiteral("Failed");
    stoppedExpired.failKind = QStringLiteral("source_changed");
    stoppedExpired.lastActivated = 10;

    QVERIFY(RefreshWaitDialog::expiryPromptWarranted(&running, expired));
    QVERIFY(RefreshWaitDialog::expiryPromptWarranted(&stopped, stoppedExpired));
    QVERIFY(RefreshWaitDialog::expiryPromptWarranted(&stopped, expired));
    QVERIFY(!RefreshWaitDialog::expiryPromptWarranted(&running, running));
    QVERIFY(!RefreshWaitDialog::expiryPromptWarranted(nullptr, expired));
    QVERIFY(!RefreshWaitDialog::expiryPromptWarranted(&expired, expired));
    JobSummary retried = expired;
    retried.lastActivated = expired.lastActivated + 1;
    QVERIFY(RefreshWaitDialog::expiryPromptWarranted(&expired, retried));

    // An ordinary failure is not a source result and has its own box.
    JobSummary plainFailure = running;
    plainFailure.state = QStringLiteral("Failed");
    QVERIFY(!RefreshWaitDialog::expiryPromptWarranted(&running, plainFailure));

    // The expired-link box carries the header, the file name, the diagnosis and what OK does.
    const QString expiredBody = RefreshWaitDialog::expiredText(job.fileName);
    QVERIFY(expiredBody.startsWith(QStringLiteral("Cannot resume downloading the file:\n"
                                                   "backup-200MB.rar\n"
                                                   "It's possible that the address of the file")));
    QVERIFY(expiredBody.contains(QStringLiteral("ADM will open a web page in your browser")));
    QVERIFY(!expiredBody.contains(QStringLiteral("Paste address")));

    // The from-zero box carries the reason's own question: non-resumable prompt for ranges or
    // changed-file prompt for last_modified. Both have Yes (start over) and No (keep bytes).
    JobSummary resumeAsk;    resumeAsk.restartReason = QStringLiteral("ranges");
    QVERIFY(MainWindow::restartFromZeroText(resumeAsk).startsWith(
        QStringLiteral("When trying to resume the download")));
    JobSummary changedFile;
    changedFile.restartReason = QStringLiteral("last_modified");
    QCOMPARE(MainWindow::restartFromZeroText(changedFile),
             QStringLiteral("The file last modified date has been changed on the server.\n"
                            "Would you like to download this file from the beginning?"));
    // A resume seam that keeps failing prompts cleanly (ADR-0078): Yes starts over, No keeps
    // the bytes and pauses.
    JobSummary corruptReply;
    corruptReply.restartReason = QStringLiteral("corruption");
    QCOMPARE(MainWindow::restartFromZeroText(corruptReply),
             QStringLiteral("Cannot download this file, maybe this server doesn't support "
                            "download resume. Would you like to download the file from the "
                            "beginning?"));
    // A host from before the reason existed asks the only question it could ask.
    QCOMPARE(MainWindow::restartFromZeroText(JobSummary()),
             MainWindow::restartFromZeroText(resumeAsk));

    // Releasing the update progress dialog on success must not run the cancel path, and must
    // leave nothing to dereference: closing a QProgressDialog emits canceled() synchronously,
    // which used to null the member and then have the caller use it — a SIGSEGV on every
    // completed in-app update.
    {
        QWidget parent;
        QProgressDialog *progress = new QProgressDialog(QStringLiteral("Downloading..."),
                                                       QStringLiteral("Cancel"), 0, 100, &parent);
        bool cancelled = false;
        QObject::connect(progress, &QProgressDialog::canceled, &parent,
                         [&cancelled] { cancelled = true; });
        QProgressDialog *member = progress;
        MainWindow::releaseFinishedUpdateProgress(member, &parent);
        QVERIFY(member == nullptr);
        QVERIFY(!cancelled);
        QWidget parent2;
        QProgressDialog *bare = nullptr;
        MainWindow::releaseFinishedUpdateProgress(bare, &parent2); // a no-op, never a crash
        QVERIFY(bare == nullptr);
    }

    // The list now carries the Referer and the page the capture came from.
    QJsonObject object;
    object.insert(QStringLiteral("id"), QStringLiteral("job-1"));
    object.insert(QStringLiteral("state"), QStringLiteral("Failed"));
    object.insert(QStringLiteral("fail_kind"), QStringLiteral("source_changed"));
    object.insert(QStringLiteral("restart_reason"), QStringLiteral("last_modified"));
    object.insert(QStringLiteral("referer"), QStringLiteral("https://example.com/page"));
    object.insert(QStringLiteral("origin_page"), QStringLiteral("https://example.com/landing"));
    QCOMPARE(JobSummary::fromJson(object).failKind, QStringLiteral("source_changed"));
    QVERIFY(JobSummary::fromJson(object).sourceResult());
    QCOMPARE(JobSummary::fromJson(object).restartReason, QStringLiteral("last_modified"));
    QVERIFY(JobSummary::fromJson(QJsonObject()).failKind.isEmpty());
    QVERIFY(JobSummary::fromJson(QJsonObject()).restartReason.isEmpty());
    // The collapse notice is a separate one-shot code, never a question.
    QJsonObject noticeObject;
    noticeObject.insert(QStringLiteral("notice"), QStringLiteral("single_stream"));
    QCOMPARE(JobSummary::fromJson(noticeObject).notice, QStringLiteral("single_stream"));
    QVERIFY(JobSummary::fromJson(QJsonObject()).notice.isEmpty());
    QCOMPARE(JobSummary::fromJson(object).referer, QStringLiteral("https://example.com/page"));
    QCOMPARE(JobSummary::fromJson(object).originPage,
             QStringLiteral("https://example.com/landing"));
    QVERIFY(JobSummary::fromJson(QJsonObject()).originPage.isEmpty());
}

void TestAnchorQt::aFailureIsAnnouncedOncePerFailure()
{
    JobSummary running;
    running.id = QStringLiteral("job-1");
    running.state = QStringLiteral("Downloading");
    JobSummary failed = running;
    failed.state = QStringLiteral("Failed");
    failed.stateDetail = QStringLiteral("network error: connection refused");

    // Announce a failure reason once in an alert box, then close the progress window. Only
    // failures observed during the current run are announced.
    QVERIFY(MainWindow::failureAlertWarranted(&running, failed));
    // A row that was already failed — the next frame of the same failure, or one restored from
    // disk at launch — is not announced again.
    QVERIFY(!MainWindow::failureAlertWarranted(&failed, failed));
    // A download that appears already failed has no earlier frame to compare with; it is a
    // failure this run saw begin, so it is announced.
    QVERIFY(MainWindow::failureAlertWarranted(nullptr, failed));
    // Resuming a stopped or expired row and failing again repeats the box.
    JobSummary paused = running;
    paused.state = QStringLiteral("Paused");
    QVERIFY(MainWindow::failureAlertWarranted(&paused, failed));
    JobSummary expired = running;
    expired.state = QStringLiteral("Failed");
    expired.failKind = QStringLiteral("source_changed");
    expired.lastActivated = 1;
    QVERIFY(MainWindow::failureAlertWarranted(&expired, failed));

    // A new attempt failing inside one host frame is a new failure; the same failure a frame
    // later is not announced again.
    JobSummary retriedFailure = failed;
    retriedFailure.lastActivated = failed.lastActivated + 1;
    QVERIFY(MainWindow::failureAlertWarranted(&failed, retriedFailure));

    // An expired link is not this box: it has its own prompt, and Case A stays quiet.
    JobSummary needsRefresh = running;
    needsRefresh.state = QStringLiteral("Failed");
    needsRefresh.failKind = QStringLiteral("source_changed");
    QVERIFY(!MainWindow::failureAlertWarranted(&running, needsRefresh));
    QVERIFY(!MainWindow::failureAlertWarranted(&failed, needsRefresh));
    QVERIFY(!MainWindow::failureAlertWarranted(nullptr, needsRefresh));
    // Nor is a transfer that is doing fine.
    QVERIFY(!MainWindow::failureAlertWarranted(&running, running));
    QVERIFY(!MainWindow::failureAlertWarranted(nullptr, running));
}
