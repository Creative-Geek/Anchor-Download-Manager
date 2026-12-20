#include "tst_anchor_qt.h"

#include "AddFlow.h"
#include "FilePropertiesDialog.h"
#include "FileTypes.h"
#include "Format.h"
#include "HostPaths.h"
#include "JobStateTable.h"
#include "JobSummary.h"
#include "JobTableModel.h"
#include "Log.h"
#include "LogExport.h"
#include "MainWindow.h"
#include "RateTracker.h"
#include "Theme.h"

#include <QApplication>
#include <QDir>
#include <QFile>
#include <QFileInfo>
#include <QFont>
#include <QJsonArray>
#include <QJsonObject>
#include <QLabel>
#include <QLineEdit>
#include <QPalette>
#include <QTemporaryDir>
#include <QtTest>

void TestAnchorQt::initTestCase()
{
    // main() does this before creating the first window. The tests use QTEST_MAIN, so mirror it
    // here; otherwise every layout assertion would run under Segoe UI while production runs under
    // Tahoma on Windows.
    Theme::applyApplicationFont();
}

void TestAnchorQt::platformFontPolicy()
{
#if defined(Q_OS_WIN)
    // Assert the requested policy, not QFontInfo: ctest runs offscreen, where Qt has no platform
    // font database and resolves no family at all. The real Windows platform resolves Tahoma.
    const QFont font = QApplication::font();
    QCOMPARE(font.family(), QStringLiteral("Tahoma"));
    QCOMPARE(font.pointSize(), 8);
#else
    QSKIP("The Windows Tahoma 8pt font is implemented; the macOS/Linux native-font half is "
          "unverified and unapproved (ADR-0027).");
#endif
}

void TestAnchorQt::jobSummaryParsesTimestamps()
{
    QJsonObject object;
    object.insert(QStringLiteral("id"), QStringLiteral("job-1"));
    object.insert(QStringLiteral("url"), QStringLiteral("https://cdn.example.test/file.zip"));
    object.insert(QStringLiteral("original_url"),
                  QStringLiteral("https://example.test/file.zip"));
    object.insert(QStringLiteral("file_name"), QStringLiteral("file.zip"));
    object.insert(QStringLiteral("state"), QStringLiteral("Downloading"));
    object.insert(QStringLiteral("downloaded"), 512);
    object.insert(QStringLiteral("total"), 1024);
    object.insert(QStringLiteral("created_at"), 1000);
    object.insert(QStringLiteral("last_activated"), 1010);
    object.insert(QStringLiteral("started_at"), 1010);
    object.insert(QStringLiteral("completed_at"), QJsonValue::Null);

    QJsonArray connections;
    QJsonObject c1;
    c1.insert(QStringLiteral("id"), 1);
    c1.insert(QStringLiteral("downloaded"), 300);
    c1.insert(QStringLiteral("status"), QStringLiteral("Receiving data..."));
    connections.append(c1);
    QJsonObject c2;
    c2.insert(QStringLiteral("id"), 2);
    c2.insert(QStringLiteral("downloaded"), 212);
    c2.insert(QStringLiteral("status"), QStringLiteral("Connecting..."));
    connections.append(c2);
    object.insert(QStringLiteral("connections"), connections);

    const JobSummary job = JobSummary::fromJson(object);
    QCOMPARE(job.id, QStringLiteral("job-1"));
    QCOMPARE(job.url, QStringLiteral("https://cdn.example.test/file.zip"));
    QCOMPARE(job.originalUrl, QStringLiteral("https://example.test/file.zip"));
    QCOMPARE(job.downloaded, qint64(512));
    QVERIFY(job.total.has_value());
    QCOMPARE(*job.total, qint64(1024));
    QCOMPARE(job.lastActivated, qint64(1010));
    QVERIFY(job.startedAt.has_value());
    QCOMPARE(*job.startedAt, qint64(1010));
    QVERIFY(!job.completedAt.has_value());
    QCOMPARE(job.progressFraction(), 0.5);
    QVERIFY(job.isUnfinished());
    QCOMPARE(job.connections.size(), 2);
    QCOMPARE(job.connections.at(0).id, 1);
    QCOMPARE(job.connections.at(0).downloaded, qint64(300));
    QCOMPARE(job.connections.at(0).status, QStringLiteral("Receiving data..."));
    QCOMPARE(job.connections.at(1).id, 2);
    QCOMPARE(job.connections.at(1).downloaded, qint64(212));
    QCOMPARE(job.connections.at(1).status, QStringLiteral("Connecting..."));
}

void TestAnchorQt::completedEntryNeedsItsOwnFileOnDisk()
{
    QTemporaryDir dir;
    QVERIFY(dir.isValid());
    const QString path = dir.filePath(QStringLiteral("file.bin"));
    QFile file(path);
    QVERIFY(file.open(QIODevice::WriteOnly));
    file.write(QByteArray(1024, 'x'));
    file.close();

    JobSummary job;
    job.fileName = QStringLiteral("file.bin");
    job.destDir = dir.path();
    job.total = 1024;
    QVERIFY(job.fileMatchesOnDisk());

    // A different file that took the name (the reported 1.5 GB / 3.8 GB case) is not this entry.
    QVERIFY(file.open(QIODevice::WriteOnly | QIODevice::Truncate));
    file.write(QByteArray(2048, 'y'));
    file.close();
    QVERIFY(!job.fileMatchesOnDisk());

    // A moved file is not there at all.
    QVERIFY(QFile::remove(path));
    QVERIFY(!job.fileMatchesOnDisk());

    // An entry with no recorded size still only needs a file at the path.
    job.total.reset();
    QVERIFY(file.open(QIODevice::WriteOnly));
    file.close();
    QVERIFY(job.fileMatchesOnDisk());
}

void TestAnchorQt::liveSizeOverridesAStalePrefill()
{
    // ADR-0033: a browser hint can be the compressed length; the job's corrected total wins.
    QVERIFY(AddFlow::sizeAfterLiveUpdate(std::nullopt, 123) == std::optional<qint64>(123));
    QVERIFY(AddFlow::sizeAfterLiveUpdate(100, 123) == std::optional<qint64>(123));
    // With no live total yet, the prefill is still the only size to show.
    QVERIFY(AddFlow::sizeAfterLiveUpdate(100, std::nullopt) == std::optional<qint64>(100));
    QVERIFY(!AddFlow::sizeAfterLiveUpdate(std::nullopt, std::nullopt).has_value());
    QVERIFY(AddFlow::sizeAfterLiveUpdate(std::nullopt, 0) == std::optional<qint64>(0));
}

void TestAnchorQt::themePalettesHaveTheRightLightness()
{
    // ADR-0108: Linux installs these palettes explicitly; the dark one must actually be dark,
    // and text must contrast with the field it sits on.
    const QPalette light = Theme::paletteFor(false);
    const QPalette dark = Theme::paletteFor(true);
    QVERIFY(light.color(QPalette::Window).lightness() >= 128);
    QVERIFY(dark.color(QPalette::Window).lightness() < 128);
    QVERIFY(light.color(QPalette::Text).lightness() < light.color(QPalette::Base).lightness());
    QVERIFY(dark.color(QPalette::Text).lightness() > dark.color(QPalette::Base).lightness());
}

void TestAnchorQt::themeModeResolvesAgainstTheDesktop()
{
    // ADR-0163: System follows whatever the desktop reports; Light and Dark ignore it.
    QVERIFY(!Theme::isDark(Theme::Mode::Light, true));
    QVERIFY(Theme::isDark(Theme::Mode::Dark, false));
    QVERIFY(Theme::isDark(Theme::Mode::System, true));
    QVERIFY(!Theme::isDark(Theme::Mode::System, false));
}

void TestAnchorQt::logExportArchiveArgumentsKeepTheFolderAndDestination()
{
    const QStringList args = LogExport::archiveArguments(
        QStringLiteral("C:/data/anchor/logs"), QStringLiteral("C:/out/Anchor-logs.zip"));
    QVERIFY(args.contains(QStringLiteral("-a")));
    QCOMPARE(args.at(args.indexOf(QStringLiteral("-C")) + 1),
             QDir::toNativeSeparators(QStringLiteral("C:/data/anchor/logs")));
    QCOMPARE(args.at(args.indexOf(QStringLiteral("-f")) + 1),
             QDir::toNativeSeparators(QStringLiteral("C:/out/Anchor-logs.zip")));
    QCOMPARE(args.last(), QStringLiteral("."));
}

void TestAnchorQt::logExportWritesOneZip()
{
    // The helper shells out to the bsdtar that ships with Windows; a machine without it skips
    // rather than failing the suite, matching the runtime error the action would show.
    QTemporaryDir dir;
    QVERIFY(dir.isValid());
    const QString logs = dir.filePath(QStringLiteral("logs"));
    QVERIFY(QDir().mkpath(logs));
    QFile log(QDir(logs).filePath(QStringLiteral("anchor.log")));
    QVERIFY(log.open(QIODevice::WriteOnly));
    log.write("redacted line\n");
    log.close();

    const QString zip = dir.filePath(QStringLiteral("Anchor-logs.zip"));
    const QString error = LogExport::pack(logs, zip);
    if (error.contains(QStringLiteral("not available"))
        || error.contains(QStringLiteral("not found"))) {
        QSKIP(qPrintable(error));
    }
    QVERIFY2(error.isEmpty(), qPrintable(error));

    QFile archive(zip);
    QVERIFY(archive.open(QIODevice::ReadOnly));
    QCOMPARE(archive.read(2), QByteArray("PK"));
}

void TestAnchorQt::jobSummaryFallsBackToCreatedAt()
{
    QJsonObject object;
    object.insert(QStringLiteral("id"), QStringLiteral("legacy"));
    object.insert(QStringLiteral("state"), QStringLiteral("Paused"));
    object.insert(QStringLiteral("created_at"), 1000);

    const JobSummary job = JobSummary::fromJson(object);
    QCOMPARE(job.lastActivated, qint64(1000));
    QVERIFY(!job.startedAt.has_value());
    QVERIFY(!job.completedAt.has_value());
    QVERIFY(job.isUnfinished());
}

void TestAnchorQt::duplicateLookupUsesTheResolvedHandoffAddress()
{
    JobSummary older;
    older.id = QStringLiteral("older");
    older.url = QStringLiteral("https://example.test/file.zip");
    older.originalUrl = older.url;
    older.total = 100;
    older.lastActivated = 10;

    JobSummary newer;
    newer.id = QStringLiteral("newer");
    newer.url = QStringLiteral("https://example.test/file.zip");
    newer.originalUrl = newer.url;
    newer.total = 200;
    newer.lastActivated = 20;

    const QVector<JobSummary> jobs{older, newer};
    const JobSummary *found = JobSummary::findDuplicateForUrl(
        jobs, QStringLiteral("https://example.test/file.zip"));
    QVERIFY(found);
    QCOMPARE(found->id, QStringLiteral("newer"));
    QVERIFY(found->knownSize().has_value());
    QCOMPARE(*found->knownSize(), qint64(200));

    // A handoff that already resolved past its front door is keyed on the resolved address
    // (ADR-0145). The entry still answers to the address it was added with, so a caller that has
    // no resolved address to offer — a typed add — keeps finding it.
    JobSummary redirected;
    redirected.id = QStringLiteral("redirected");
    redirected.url = QStringLiteral("https://cdn.example.test/download/file.zip");
    redirected.originalUrl = QStringLiteral("https://example.test/file.zip");
    redirected.total = 300;
    redirected.lastActivated = 40;
    // The vector has to outlive the pointer: a braced initializer here would destroy it at the
    // end of the statement and leave `found` dangling.
    const QVector<JobSummary> redirectedOnly{redirected};
    found = JobSummary::findDuplicateForUrl(redirectedOnly,
                                            QStringLiteral("https://example.test/file.zip"));
    QVERIFY(found);
    QCOMPARE(found->id, QStringLiteral("redirected"));

    // The same handoff, now carrying the address Chrome reported, matches on that address.
    found = JobSummary::findDuplicateForUrl(
        redirectedOnly, QStringLiteral("https://example.test/file.zip"),
        QStringLiteral("https://cdn.example.test/download/file.zip"));
    QVERIFY(found);
    QCOMPARE(found->id, QStringLiteral("redirected"));

    // Regression, 2026-12-04: two parts of one archive arrive through the same front door, and
    // each handoff resolved to its own address. Part 2 is not a duplicate of part 1.
    JobSummary part1;
    part1.id = QStringLiteral("part1");
    part1.url = QStringLiteral("https://edge01.example.test/f/part-one");
    part1.originalUrl = QStringLiteral("https://filehost.example.test/download");
    part1.total = 700;
    part1.lastActivated = 10;
    const QVector<JobSummary> parts{part1};
    QVERIFY(!JobSummary::findDuplicateForUrl(
        parts, QStringLiteral("https://filehost.example.test/download"),
        QStringLiteral("https://edge01.example.test/f/part-two")));

    // Re-adding the very address the entry ended at is a duplicate.
    found = JobSummary::findDuplicateForUrl(
        parts, QStringLiteral("https://filehost.example.test/download"),
        QStringLiteral("https://edge01.example.test/f/part-one"));
    QVERIFY(found);
    QCOMPARE(found->id, QStringLiteral("part1"));

    // A chunked response never declared a length; once completed, the bytes on disk supply the
    // remembered size.
    JobSummary chunked;
    chunked.id = QStringLiteral("chunked");
    chunked.url = QStringLiteral("https://example.test/chunked.zip");
    chunked.originalUrl = chunked.url;
    chunked.state = QStringLiteral("Completed");
    chunked.downloaded = 400;
    chunked.lastActivated = 50;
    const QVector<JobSummary> chunkedOnly{chunked};
    found = JobSummary::findDuplicateForUrl(chunkedOnly,
                                            QStringLiteral("https://example.test/chunked.zip"));
    QVERIFY(found);
    QVERIFY(found->knownSize().has_value());
    QCOMPARE(*found->knownSize(), qint64(400));

    // Different addresses are different downloads, and a cancelled entry left no record to match.
    JobSummary different;
    different.id = QStringLiteral("different");
    different.url = QStringLiteral("https://cdn.example.test/download/file.zip");
    different.originalUrl = QStringLiteral("https://example.test/other.zip");
    different.total = 500;
    QVERIFY(!JobSummary::findDuplicateForUrl(
        {different}, QStringLiteral("https://example.test/file.zip")));

    JobSummary cancelled = newer;
    cancelled.id = QStringLiteral("cancelled");
    cancelled.state = QStringLiteral("Cancelled");
    cancelled.lastActivated = 60;
    const QVector<JobSummary> openAndCancelled{newer, cancelled};
    found = JobSummary::findDuplicateForUrl(openAndCancelled,
                                            QStringLiteral("https://example.test/file.zip"));
    QVERIFY(found);
    QCOMPARE(found->id, QStringLiteral("newer"));
}

void TestAnchorQt::modelFiltersAndCategorises()
{
    JobSummary video;
    video.id = QStringLiteral("video");
    video.fileName = QStringLiteral("movie.mp4");
    video.state = QStringLiteral("Completed");
    video.total = 100;
    video.downloaded = 100;

    JobSummary archive;
    archive.id = QStringLiteral("archive");
    archive.fileName = QStringLiteral("backup.zip");
    archive.state = QStringLiteral("Paused");

    JobTableModel model;
    model.setJobs({video, archive});
    QCOMPARE(model.rowCount(), 2);

    model.setFilter(QStringLiteral("unfinished"));
    QCOMPARE(model.rowCount(), 1);
    QCOMPARE(model.jobAt(0)->id, QStringLiteral("archive"));

    model.setFilter(QStringLiteral("cat:Video"));
    QCOMPARE(model.rowCount(), 1);
    QCOMPARE(model.jobAt(0)->id, QStringLiteral("video"));

    model.setFilter(QStringLiteral("all"));
    QCOMPARE(model.rowCount(), 2);
}

void TestAnchorQt::fileTypesChooseGlyphsAndPreserveCategories()
{
    const auto kind = [](const char *name) {
        return static_cast<int>(FileTypes::kindForFileName(QString::fromLatin1(name)));
    };
    QCOMPARE(kind("movie.MP4"), static_cast<int>(FileTypes::Kind::Video));
    QCOMPARE(kind("release.tar.gz"), static_cast<int>(FileTypes::Kind::Archive));
    QCOMPARE(kind("setup.exe"), static_cast<int>(FileTypes::Kind::Program));
    QCOMPARE(kind("photo.JPG"), static_cast<int>(FileTypes::Kind::Image));
    QCOMPARE(kind("report.pdf"), static_cast<int>(FileTypes::Kind::Pdf));
    QCOMPARE(kind("notes.md"), static_cast<int>(FileTypes::Kind::Document));
    QCOMPARE(kind("data.csv"), static_cast<int>(FileTypes::Kind::Spreadsheet));
    QCOMPARE(kind("slides.pptx"), static_cast<int>(FileTypes::Kind::Slides));
    QCOMPARE(kind("main.rs"), static_cast<int>(FileTypes::Kind::Code));
    QCOMPARE(kind("noextension"), static_cast<int>(FileTypes::Kind::Generic));

    // The sidebar categories stay exactly as they were; images remain Other.
    QCOMPARE(FileTypes::categoryForFileName(QStringLiteral("movie.mp4")),
             QStringLiteral("Video"));
    QCOMPARE(FileTypes::categoryForFileName(QStringLiteral("song.flac")),
             QStringLiteral("Music"));
    QCOMPARE(FileTypes::categoryForFileName(QStringLiteral("report.pdf")),
             QStringLiteral("Documents"));
    QCOMPARE(FileTypes::categoryForFileName(QStringLiteral("setup.exe")),
             QStringLiteral("Programs"));
    QCOMPARE(FileTypes::categoryForFileName(QStringLiteral("backup.rar")),
             QStringLiteral("Compressed"));
    QCOMPARE(FileTypes::categoryForFileName(QStringLiteral("photo.jpg")),
             QStringLiteral("Other"));
}

void TestAnchorQt::modelSortsByLastTryNewestFirst()
{
    JobSummary first;
    first.id = QStringLiteral("first");
    first.fileName = QStringLiteral("bravo.zip");
    first.total = 300;
    first.lastActivated = 100;

    JobSummary second;
    second.id = QStringLiteral("second");
    second.fileName = QStringLiteral("alpha.zip");
    second.total = 100;
    second.lastActivated = 300;

    JobSummary third;
    third.id = QStringLiteral("third");
    third.fileName = QStringLiteral("charlie.zip");
    third.total = 200;
    third.lastActivated = 200;

    JobTableModel model;
    model.setJobs({first, second, third});

    // Default sort order: most recently activated first.
    QCOMPARE(model.rowCount(), 3);
    QCOMPARE(model.jobAt(0)->id, QStringLiteral("second"));
    QCOMPARE(model.jobAt(1)->id, QStringLiteral("third"));
    QCOMPARE(model.jobAt(2)->id, QStringLiteral("first"));

    model.sort(JobTableModel::FileName, Qt::AscendingOrder);
    QCOMPARE(model.jobAt(0)->id, QStringLiteral("second"));
    QCOMPARE(model.jobAt(1)->id, QStringLiteral("first"));
    QCOMPARE(model.jobAt(2)->id, QStringLiteral("third"));

    model.sort(JobTableModel::Size, Qt::DescendingOrder);
    QCOMPARE(model.jobAt(0)->id, QStringLiteral("first"));
    QCOMPARE(model.jobAt(1)->id, QStringLiteral("third"));
    QCOMPARE(model.jobAt(2)->id, QStringLiteral("second"));

    model.setFilter(QStringLiteral("unfinished"));
    QCOMPARE(model.rowCount(), 3);
    QCOMPARE(model.jobAt(0)->id, QStringLiteral("first"));
}

void TestAnchorQt::filePropertiesShowsParentPageAsLink()
{
    JobSummary job;
    job.id = QStringLiteral("job-origin");
    job.url = QStringLiteral("https://drive.usercontent.google.com/download?id=abc");
    job.fileName = QStringLiteral("backup.rar");
    job.destDir = QDir::tempPath();
    job.state = QStringLiteral("Complete");
    job.originPage = QStringLiteral("https://drive.google.com/drive/folders/abc");
    job.referer = QString();

    FilePropertiesDialog dialog(job);
    auto *label = dialog.findChild<QLabel *>(QStringLiteral("originPageLabel"));
    QVERIFY(label);
    // Clickable hyperlink rather than plain text.
    QVERIFY(label->text().contains(QStringLiteral("https://drive.google.com/drive/folders/abc")));
    QVERIFY(label->text().contains(QStringLiteral("href=")));
    QVERIFY(label->openExternalLinks());
    QVERIFY(label->textInteractionFlags().testFlag(Qt::LinksAccessibleByMouse));
    // The Referer keeps its own blank field; the parent page is not copied into it.
    QCOMPARE(dialog.referer(), QString());
}

void TestAnchorQt::filePropertiesKeepsTheRecordedLocation()
{
    QTemporaryDir dir;
    QVERIFY(dir.isValid());

    JobSummary job;
    job.id = QStringLiteral("job-moved");
    job.fileName = QStringLiteral("moved.zip");
    job.destDir = dir.path();
    // Even if the file is missing on disk, the dialog keeps showing the recorded destination path
    // rather than replacing it with a missing-file placeholder (ADR-0103).
    job.state = QStringLiteral("Complete");
    job.total = 1024;

    FilePropertiesDialog dialog(job);
    auto *saveTo = dialog.findChild<QLineEdit *>(QStringLiteral("saveToValue"));
    QVERIFY(saveTo);
    QCOMPARE(saveTo->text(),
             QDir(dir.path()).filePath(QStringLiteral("moved.zip")));
    QVERIFY(saveTo->isReadOnly());
    QVERIFY(!saveTo->text().contains(QStringLiteral("has been moved")));
}

void TestAnchorQt::pathsUseEnvironmentOverrides()
{
    QTemporaryDir directory;
    QVERIFY(directory.isValid());

    EnvGuard dataGuard("ANCHOR_DATA_DIR");
    EnvGuard ipcGuard("ANCHOR_IPC");

    qputenv("ANCHOR_DATA_DIR", directory.path().toUtf8());
    QCOMPARE(QDir::cleanPath(HostPaths::dataDir()), QDir::cleanPath(directory.path()));
    QCOMPARE(QFileInfo(HostPaths::tokenPath()).absolutePath(),
             QDir::cleanPath(directory.path()));

#if defined(Q_OS_WIN)
    qputenv("ANCHOR_IPC", QByteArrayLiteral("\\\\.\\pipe\\anchor-qt-test"));
    QCOMPARE(HostPaths::serverName(), QStringLiteral("anchor-qt-test"));

    // The host binds the address exactly as it is given, so the child always gets the full
    // pipe form, whether the override is spelled with the prefix or as the bare pipe name.
    const QStringList args = HostPaths::hostArguments();
    QVERIFY(args.contains(QStringLiteral("--ipc")));
    QCOMPARE(args.at(args.indexOf(QStringLiteral("--ipc")) + 1),
             QStringLiteral("\\\\.\\pipe\\anchor-qt-test"));

    qputenv("ANCHOR_IPC", QByteArrayLiteral("anchor-qt-test"));
    const QStringList bareArgs = HostPaths::hostArguments();
    QCOMPARE(bareArgs.at(bareArgs.indexOf(QStringLiteral("--ipc")) + 1),
             QStringLiteral("\\\\.\\pipe\\anchor-qt-test"));
#else
    const QString socketPath = directory.filePath(QStringLiteral("anchor.sock"));
    qputenv("ANCHOR_IPC", socketPath.toUtf8());
    QCOMPARE(HostPaths::serverName(), socketPath);

    const QStringList args = HostPaths::hostArguments();
    QCOMPARE(args.at(args.indexOf(QStringLiteral("--ipc")) + 1), socketPath);
#endif

    // ADR-0024: the app owns the daemon, and the word that says so travels with every spawn — the
    // host refuses to start in daemon mode without it (or an explicit --standalone).
    QVERIFY(HostPaths::hostArguments().contains(QStringLiteral("--lifeline-stdin")));
}

/// A Mac bundle keeps the host beside the app executable and nowhere else. This pins the rule the
/// release package depends on: a bundle never borrows a host from a build tree above it, because
/// the installed app would then run a host it did not ship.
void TestAnchorQt::hostExecutableInABundleIsTheSibling()
{
    // Recognised on every platform: the rule is about the folder layout, not the running OS, so
    // building and testing it here catches a bad edit long before a Mac runs it.
    QVERIFY(HostPaths::isBundleLayout(
        QStringLiteral("/Applications/Anchor.app/Contents/MacOS")));
    QVERIFY(HostPaths::isBundleLayout(
        QStringLiteral("/Applications/Anchor.app/Contents/MacOS/")));
    QVERIFY(HostPaths::isBundleLayout(
        QStringLiteral("/Users/someone/Anchor.app/Contents/MacOS")));
    QVERIFY(!HostPaths::isBundleLayout(
        QStringLiteral("/Applications/Anchor.app/Contents")));
    QVERIFY(!HostPaths::isBundleLayout(
        QStringLiteral("/Users/someone/anchor/qt-app/build/macos-release")));
    QVERIFY(!HostPaths::isBundleLayout(QStringLiteral("/usr/local/bin")));
    QVERIFY(!HostPaths::isBundleLayout(QString()));
}

void TestAnchorQt::handoffStartHintIsRead()
{
    // P-28: the bridge starts the app with `--from-handoff` when a browser hands a download over
    // with Anchor closed, and the flag means "come up in the tray; the add dialog is the only
    // window". The string is the contract with the host half, so it is pinned on both sides; an
    // ordinary launch must never be mistaken for a handoff.
    QVERIFY(MainWindow::startedFromHandoff({QStringLiteral("--from-handoff")}));
    QVERIFY(MainWindow::startedFromHandoff(
        {QStringLiteral("anchor.exe"), QStringLiteral("--from-handoff")}));
    QVERIFY(!MainWindow::startedFromHandoff({QStringLiteral("anchor.exe")}));
    QVERIFY(!MainWindow::startedFromHandoff({QStringLiteral("--from-handoffs")}));
}

void TestAnchorQt::rateTrackerMeasuresJobAndSegments()
{
    JobSummary previous;
    previous.id = QStringLiteral("job-1");
    previous.state = QStringLiteral("Downloading");
    previous.downloaded = 1000;

    // First sample: 2000 bytes over 1000 ms = 2000 B/s, initialized to the raw rate.
    JobSummary job = previous;
    job.downloaded = 3000;
    QVERIFY(RateTracker::applySample(&job, &previous, 1000, 1000));
    QCOMPARE(job.speed, qint64(2000));

    // Second sample: 1000 B/s raw, EMA alpha 0.25 -> 0.25*1000 + 0.75*2000 = 1750. A fresh
    // frame from the host carries speed 0 (it never sends a rate).
    JobSummary previous2 = job;
    JobSummary job2 = previous2;
    job2.speed = 0;
    job2.downloaded = 4000;
    QVERIFY(RateTracker::applySample(&job2, &previous2, 1000, 2000));
    QCOMPARE(job2.speed, qint64(1750));

    // Updates closer together than 100 ms carry the previous figure over unchanged.
    JobSummary previous3 = job2;
    JobSummary job3 = previous3;
    job3.speed = 0;
    job3.downloaded = 4100;
    QVERIFY(!RateTracker::applySample(&job3, &previous3, 50, 2050));
    QCOMPARE(job3.speed, qint64(1750));

    // A stopped or paused job reads zero.
    JobSummary paused = job2;
    paused.state = QStringLiteral("Paused");
    QVERIFY(RateTracker::applySample(&paused, &job2, 1000, 3000));
    QCOMPARE(paused.speed, qint64(0));

    // The comment above is the old world: a host now sends the engine's own figure (ADR-0039), and
    // when it does the window keeps it instead of deriving a second opinion that would disagree
    // with the table, the graph and the ETA.
    JobSummary fromHost = previous2;
    fromHost.speed = 1234567;
    fromHost.downloaded = 5000;
    QVERIFY(RateTracker::applySample(&fromHost, &previous2, 1000, 2100));
    QCOMPARE(fromHost.speed, qint64(1234567));

    // Per-range speeds come from `done` deltas; a stopped range reads zero, an active one that
    // is moving carries its own figure.
    SegmentSummary active;
    active.start = 0;
    active.end = 999;
    active.done = 100;
    active.state = QStringLiteral("active");
    SegmentSummary idle;
    idle.start = 1000;
    idle.end = 1999;
    idle.done = 0;
    idle.state = QStringLiteral("idle");

    JobSummary segPrevious;
    segPrevious.state = QStringLiteral("Downloading");
    segPrevious.downloaded = 100;
    segPrevious.segments = {active, idle};

    JobSummary segJob = segPrevious;
    segJob.downloaded = 300;
    segJob.segments[0].done = 300;
    QVERIFY(RateTracker::applySample(&segJob, &segPrevious, 1000, 1000));
    QCOMPARE(segJob.segments[0].speed, qint64(200));
    QCOMPARE(segJob.segments[1].speed, qint64(0));
}

void TestAnchorQt::rateTrackerZeroesAfterAReportedRateStalls()
{
    // The host reports the engine's own figure now (ADR-0039), so the window usually has nothing
    // to derive. The stall rule still has to work on that path: when the host's figure drops to
    // zero because the bytes stopped, the number on screen must reach zero too, not freeze on the
    // last thing the host said.
    JobSummary previous;
    bool havePrevious = false;
    qint64 movingShown = 0;
    qint64 stalledShown = 0;

    // 300 ms frames: two seconds of bytes moving with the host reporting a rate, then four
    // seconds of the host reporting zero for a total that never moves again.
    for (int frame = 0; frame < 20; ++frame) {
        const qint64 nowMs = qint64(frame) * 300;
        const bool moving = frame < 7;

        JobSummary job;
        job.id = QStringLiteral("job-1");
        job.state = QStringLiteral("Downloading");
        job.total = 64 * 1024 * 1024;
        job.downloaded = moving ? qint64(frame + 1) * 256 * 1024 : 7 * 256 * 1024;
        job.speed = moving ? 512 * 1024 : 0;

        RateTracker::applySample(&job, havePrevious ? &previous : nullptr,
                                 havePrevious ? 300 : 0, nowMs);
        previous = job;
        havePrevious = true;

        if (moving) {
            movingShown = job.speed;
        }
        stalledShown = job.speed;
    }

    QVERIFY2(movingShown > 0, "the host's figure must be shown while bytes move");
    QCOMPARE(stalledShown, qint64(0));
}

void TestAnchorQt::rateTrackerTrustsTheHostZeroAfterABurst()
{
    // The bug: after the host's window decayed to zero, a fresh 256 KiB write landed in one
    // frame. The old fallback divided it by the ~100 ms frame and drew 2.6 MB/s. Once a job has
    // a host rate, its zero is the answer; the window must not derive a second opinion.
    JobSummary previous;
    previous.id = QStringLiteral("job-1");
    previous.state = QStringLiteral("Downloading");
    previous.downloaded = 10 * 1024 * 1024;
    previous.speed = 300 * 1024;
    QVERIFY(RateTracker::applySample(&previous, nullptr, 0, 1000));
    QVERIFY(previous.hostSpeedSeen);

    JobSummary next = previous;
    next.speed = 0;
    next.downloaded += 256 * 1024;
    QVERIFY(RateTracker::applySample(&next, &previous, 100, 1100));
    QCOMPARE(next.speed, qint64(0));
    QVERIFY(next.hostSpeedSeen);

    // The limit is a target, not a clamp: the measured figure stays what it is (ADR-0118).
    JobSummary over = next;
    over.speed = 500 * 1024;
    over.speedLimit = 300 * 1024;
    QVERIFY(RateTracker::applySample(&over, &next, 100, 1200));
    QCOMPARE(over.speed, qint64(500 * 1024));
}

void TestAnchorQt::speedAverageIsTimeWeighted()
{
    RateTracker::IntervalAverage average;

    // 1 KB/s for half a second, then zero for half a second: the plotted point is 512 B/s.
    average.reset(1024, 0);
    average.observe(0, 500);
    QCOMPARE(average.take(1000), qint64(512));

    // A value that changes at 1/4 of the interval is weighted by how long it was shown.
    average.reset(0, 1000);
    average.observe(2048, 1250);
    QCOMPARE(average.take(2000), qint64(1536));

    // No updates: the held value is the whole interval.
    average.reset(300, 3000);
    QCOMPARE(average.take(4000), qint64(300));

    // A fresh accumulator has nothing to average.
    RateTracker::IntervalAverage empty;
    QCOMPARE(empty.take(5000), qint64(0));
}

void TestAnchorQt::rateTrackerHoldsThroughABriefGapThenZeroesOnAStall()
{
    // Rate freezes briefly across idle ticks, then drops to zeroes on stall.
    // Everything since the change feed (docs/protocol.md 2.15): the host keeps a frame coming
    // while a job can move, so the UI gets these samples even while nothing lands, and the stall
    // clock in the summaries is what turns silence into zero.
    JobSummary previous;
    previous.id = QStringLiteral("job-1");
    previous.state = QStringLiteral("Downloading");
    previous.downloaded = 4 * 1024 * 1024;

    JobSummary moving = previous;
    moving.downloaded = previous.downloaded + 1024 * 1024; // 1 MiB over 1 s
    QVERIFY(RateTracker::applySample(&moving, &previous, 1000, 1000));
    QCOMPARE(moving.speed, qint64(1024 * 1024));
    QCOMPARE(moving.lastProgressMs, qint64(1000));

    // 900 ms of silence: hold, no flicker.
    JobSummary held = moving;
    held.speed = 0;
    QVERIFY(RateTracker::applySample(&held, &moving, 900, 1900));
    QCOMPARE(held.speed, qint64(1024 * 1024));

    // Past two seconds without a byte: zero, because a rate of zero is the truth.
    JobSummary stalled = held;
    stalled.speed = 0;
    QVERIFY(RateTracker::applySample(&stalled, &held, 300, 3300));
    QCOMPARE(stalled.speed, qint64(0));

    // Bytes resume: the next sample is a rate again, from the fresh stamp.
    JobSummary resumed = stalled;
    resumed.speed = 0;
    resumed.downloaded = stalled.downloaded + 512 * 1024;
    QVERIFY(RateTracker::applySample(&resumed, &stalled, 300, 3600));
    QVERIFY(resumed.speed > 0);
    QCOMPARE(resumed.lastProgressMs, qint64(3600));

    // The same rule per range: an active range holds across a brief gap, then reads zero, and
    // a stopped range reads zero at once.
    SegmentSummary active;
    active.start = 0;
    active.end = 1023;
    active.done = 0;
    active.state = QStringLiteral("active");
    SegmentSummary stopped;
    stopped.start = 1024;
    stopped.end = 2047;
    stopped.done = 500;
    stopped.state = QStringLiteral("idle");

    JobSummary segPrevious;
    segPrevious.state = QStringLiteral("Downloading");
    segPrevious.downloaded = 1024;
    segPrevious.segments = {active, stopped};

    JobSummary segMoving = segPrevious;
    segMoving.downloaded = 1024 + 100;
    segMoving.segments[0].done = 100;
    QVERIFY(RateTracker::applySample(&segMoving, &segPrevious, 1000, 5000));
    QCOMPARE(segMoving.segments[0].speed, qint64(100));
    QCOMPARE(segMoving.segments[1].speed, qint64(0));

    JobSummary segHeld = segMoving;
    segHeld.speed = 0;
    QVERIFY(RateTracker::applySample(&segHeld, &segMoving, 500, 5500));
    QCOMPARE(segHeld.segments[0].speed, qint64(100));

    JobSummary segStalled = segHeld;
    segStalled.speed = 0;
    QVERIFY(RateTracker::applySample(&segStalled, &segHeld, 4000, 9500));
    QCOMPARE(segStalled.segments[0].speed, qint64(0));
}

void TestAnchorQt::formatMatchesDisplayRules()
{
    QCOMPARE(Format::size(104857600), QStringLiteral("100.00 MB"));
    QCOMPARE(Format::sizeWithBytes(104857600),
             QStringLiteral("100.00 MB (104,857,600 bytes)"));
    QCOMPARE(Format::size(512), QStringLiteral("512 Bytes"));
    QCOMPARE(Format::sizeOrUnknown(std::nullopt), QStringLiteral("(unknown)"));
    QCOMPARE(Format::speed(7172259), QStringLiteral("6.84 MB/sec"));
    QCOMPARE(Format::speed(0), QString());
    QCOMPARE(Format::eta(8), QStringLiteral("8 sec"));
    QCOMPARE(Format::eta(130), QStringLiteral("2 min 10 sec"));
    QCOMPARE(Format::etaFor(0, 104857600, 0), QStringLiteral("(unknown)"));
    // Completion summary: a readable size with an extra space before the unit, then the exact
    // byte count with no grouping and no duration.
    QCOMPARE(Format::completionSummary(157286400),
             QStringLiteral("Downloaded 150.00  MB (157286400 Bytes)"));
}

void TestAnchorQt::hlsDurationFormatAndTableColumns()
{
    QCOMPARE(Format::durationVerbose(273.0), QStringLiteral("4 min 33 sec"));
    QCOMPARE(Format::durationVerbose(3725.0), QStringLiteral("1 hr 2 min 5 sec"));
    QCOMPARE(Format::durationWithEstimatedSize(273.0, std::nullopt),
             QStringLiteral("4 min 33 sec"));
    QCOMPARE(Format::durationWithEstimatedSize(273.0, qint64(35934699)),
             QStringLiteral("4 min 33 sec (~34.27 MB)"));

    QJsonObject object;
    object.insert(QStringLiteral("id"), QStringLiteral("hls-1"));
    object.insert(QStringLiteral("url"), QStringLiteral("https://example.test/video.m3u8"));
    object.insert(QStringLiteral("file_name"), QStringLiteral("Lecture.mp4"));
    object.insert(QStringLiteral("state"), QStringLiteral("Downloading"));
    object.insert(QStringLiteral("downloaded"), qint64(10 * 1024 * 1024));
    object.insert(QStringLiteral("total"), QJsonValue::Null);
    object.insert(QStringLiteral("estimated_total"), qint64(35934699));
    object.insert(QStringLiteral("duration_secs"), 273.0);
    object.insert(QStringLiteral("downloaded_duration_secs"), 136.5);
    object.insert(QStringLiteral("speed"), qint64(2 * 1024 * 1024));

    JobSummary running = JobSummary::fromJson(object);
    QVERIFY(!running.total.has_value());
    QCOMPARE(running.estimatedTotal, std::optional<qint64>(35934699));
    QCOMPARE(running.durationSecs, std::optional<double>(273.0));
    QCOMPARE(running.downloadedDurationSecs, std::optional<double>(136.5));
    QVERIFY(qAbs(running.progressFraction() - 0.5) < 1e-6);
    QCOMPARE(running.statusLabel(), QStringLiteral("50.00%"));

    JobTableModel model;
    model.setJobs({running});
    QCOMPARE(model.data(model.index(0, JobTableModel::Size)).toString(),
             QStringLiteral("4 min 33 sec (~34.27 MB)"));
    QCOMPARE(model.data(model.index(0, JobTableModel::Status)).toString(),
             QStringLiteral("50.00%"));
    QCOMPARE(model.data(model.index(0, JobTableModel::TimeLeft)).toString(),
             QStringLiteral("12 sec"));

    JobSummary completed = running;
    completed.state = QStringLiteral("Completed");
    completed.total = qint64(36000000);
    completed.downloaded = qint64(36000000);
    completed.downloadedDurationSecs = 273.0;
    completed.speed = 0;
    model.setJobs({completed});
    QCOMPARE(model.data(model.index(0, JobTableModel::Size)).toString(),
             QStringLiteral("34.3 MB"));
    QCOMPARE(model.data(model.index(0, JobTableModel::Status)).toString(),
             QStringLiteral("Complete"));
}

void TestAnchorQt::jobStateMappingMatchesDisplayRules()
{
    // Every engine state's presentation is pinned in one table
    // (qt-app/src/JobStateTable.cpp): the main window's Status column, the download window's
    // Status line, and the three runtime gates.
    const auto inState = [](const QString &state) {
        JobSummary job;
        job.state = state;
        job.total = 104857600;
        job.downloaded = 26214400;
        return job;
    };

    // Download window status line.
    QCOMPARE(inState(QStringLiteral("Queued")).dialogStatusText(),
             QStringLiteral("Waiting in queue"));
    QCOMPARE(inState(QStringLiteral("Probing")).dialogStatusText(),
             QStringLiteral("Connecting..."));
    QCOMPARE(inState(QStringLiteral("Downloading")).dialogStatusText(),
             QStringLiteral("Downloading"));
    QCOMPARE(inState(QStringLiteral("Pausing")).dialogStatusText(), QStringLiteral("Paused"));
    QCOMPARE(inState(QStringLiteral("Paused")).dialogStatusText(), QStringLiteral("Pause"));
    QCOMPARE(inState(QStringLiteral("Verifying")).dialogStatusText(),
             QStringLiteral("Download complete, appending all downloaded parts into one file..."));
    QCOMPARE(inState(QStringLiteral("Completed")).dialogStatusText(),
             QStringLiteral("Download complete"));
    QCOMPARE(inState(QStringLiteral("Failed")).dialogStatusText(),
             QStringLiteral("Cannot connect"));
    QCOMPARE(inState(QStringLiteral("NeedsRestart")).dialogStatusText(),
             QStringLiteral("Cannot resume downloading the file"));
    QCOMPARE(inState(QStringLiteral("Cancelled")).dialogStatusText(),
             QStringLiteral("Cancelled"));

    // Failed prefers the host's transport detail over the generic line.
    JobSummary failed = inState(QStringLiteral("Failed"));
    failed.stateDetail = QStringLiteral("HTTP 404 Not Found");
    QCOMPARE(failed.dialogStatusText(), QStringLiteral("HTTP 404 Not Found"));

    // A source result is a `Failed` job the host marked `source_changed` (ADR-0071): expired-link
    // wording without a separate state of its own.
    JobSummary expired = inState(QStringLiteral("Failed"));
    expired.failKind = QStringLiteral("source_changed");
    QVERIFY(expired.sourceResult());
    QCOMPARE(expired.dialogStatusText(), QStringLiteral("Cannot resume downloading the file"));
    expired.stateDetail = QStringLiteral("server returned HTTP 403; the address needs refreshing");
    QCOMPARE(expired.dialogStatusText(), expired.stateDetail);
    QCOMPARE(expired.statusLabel(), QStringLiteral("Link expired"));

    // An older host still names the retired state; the wording and the prompt keep working.
    JobSummary legacyExpired = inState(QStringLiteral("NeedsRefresh"));
    QVERIFY(legacyExpired.sourceResult());
    QCOMPARE(legacyExpired.statusLabel(), QStringLiteral("Link expired"));
    QCOMPARE(legacyExpired.dialogStatusText(),
             QStringLiteral("Cannot resume downloading the file"));
    QVERIFY(legacyExpired.isUnfinished());

    // The main window's Status column: a percentage while downloading or paused, wording
    // otherwise.
    QCOMPARE(inState(QStringLiteral("Downloading")).statusLabel(), QStringLiteral("25.00%"));
    JobSummary noTotal = inState(QStringLiteral("Downloading"));
    noTotal.total = std::nullopt;
    QCOMPARE(noTotal.statusLabel(), QStringLiteral("Downloading"));
    QCOMPARE(inState(QStringLiteral("Completed")).statusLabel(), QStringLiteral("Complete"));
    QCOMPARE(inState(QStringLiteral("Failed")).statusLabel(), QStringLiteral("Error"));
    QCOMPARE(inState(QStringLiteral("NeedsRestart")).statusLabel(),
             QStringLiteral("Cannot resume"));
    QCOMPARE(inState(QStringLiteral("Probing")).statusLabel(), QStringLiteral("Connecting..."));
    QCOMPARE(inState(QStringLiteral("Queued")).statusLabel(), QStringLiteral("Queued"));
    QCOMPARE(inState(QStringLiteral("Pausing")).statusLabel(), QStringLiteral("Pausing"));
    QCOMPARE(inState(QStringLiteral("Paused")).statusLabel(), QStringLiteral("25.00%"));
    QCOMPARE(inState(QStringLiteral("Verifying")).statusLabel(), QStringLiteral("Verifying"));
    QCOMPARE(inState(QStringLiteral("Cancelled")).statusLabel(), QStringLiteral("Cancelled"));

    // A state this build does not know (a newer host) falls back to the raw string.
    QCOMPARE(inState(QStringLiteral("Mystery")).statusLabel(), QStringLiteral("Mystery"));
    QCOMPARE(inState(QStringLiteral("Mystery")).dialogStatusText(), QStringLiteral("Mystery"));
    QCOMPARE(inState(QString()).statusLabel(), QStringLiteral("Unknown"));
    QCOMPARE(inState(QString()).dialogStatusText(), QStringLiteral("Connecting..."));

    // Rate, `Time left:` and the download window graph all run only while bytes may move.
    QVERIFY(inState(QStringLiteral("Probing")).isRunning());
    QVERIFY(inState(QStringLiteral("Downloading")).isRunning());
    QVERIFY(inState(QStringLiteral("Verifying")).isRunning());
    QVERIFY(!inState(QStringLiteral("Queued")).isRunning());
    QVERIFY(!inState(QStringLiteral("Pausing")).isRunning());
    QVERIFY(!inState(QStringLiteral("Paused")).isRunning());
    QVERIFY(!inState(QStringLiteral("NeedsRestart")).isRunning());
    QVERIFY(!inState(QStringLiteral("Completed")).isRunning());

    // A slot is held from enqueue until the workers stop.
    QVERIFY(inState(QStringLiteral("Queued")).isActive());
    QVERIFY(inState(QStringLiteral("Probing")).isActive());
    QVERIFY(inState(QStringLiteral("Downloading")).isActive());
    QVERIFY(inState(QStringLiteral("Pausing")).isActive());
    QVERIFY(inState(QStringLiteral("Verifying")).isActive());
    QVERIFY(!inState(QStringLiteral("Paused")).isActive());
    QVERIFY(!inState(QStringLiteral("NeedsRestart")).isActive());
    QVERIFY(!inState(QStringLiteral("Completed")).isActive());

    QVERIFY(inState(QStringLiteral("Completed")).isFinished());
    QVERIFY(inState(QStringLiteral("Cancelled")).isFinished());
    QVERIFY(inState(QStringLiteral("Failed")).isUnfinished());
    QVERIFY(inState(QStringLiteral("NeedsRestart")).isUnfinished());
    QVERIFY(inState(QStringLiteral("Mystery")).isUnfinished());

    // Every state the engine defines (crates/anchor-core JobState) has a row.
    for (const char *state :
         {"Queued", "Probing", "Downloading", "Pausing", "Paused", "Verifying",
          "NeedsRestart", "Completed", "Failed", "Cancelled"}) {
        QVERIFY2(JobStateTable::find(QString::fromLatin1(state)) != nullptr, state);
    }
}

void TestAnchorQt::logFileIsAlwaysKeptAndRotates()
{
    QTemporaryDir directory;
    QVERIFY(directory.isValid());
    EnvGuard dataGuard("ANCHOR_DATA_DIR");
    qputenv("ANCHOR_DATA_DIR", directory.path().toUtf8());

    // The three logs of one data directory, named as the host's debug_log.rs names them.
    QCOMPARE(Log::logsDir(directory.path()),
             QDir(directory.path()).filePath(QStringLiteral("logs")));
    QVERIFY(Log::guiLogPath(directory.path()).endsWith(QStringLiteral("logs/anchor.log")));
    QVERIFY(Log::hostLogPath(directory.path()).endsWith(QStringLiteral("logs/anchor-host.log")));
    QVERIFY(Log::bridgeLogPath(directory.path()).endsWith(QStringLiteral("logs/anchor-nm.log")));

    // Every run keeps a log, before any debug decision: the file is opened with the handler, not
    // with the host's answer. The console is the only thing the setting decides.
    Log::install();
    qInfo().noquote() << "first line of the run";

    const QString path = Log::guiLogPath(directory.path());
    QFile log(path);
    QVERIFY2(log.exists(), qPrintable(path));
    QVERIFY(log.open(QIODevice::ReadOnly | QIODevice::Text));
    QVERIFY(QString::fromUtf8(log.readAll()).contains(QStringLiteral("first line of the run")));
    log.close();

    Log::setDebugEnabled(true);
    QVERIFY(Log::debugEnabled());
    qInfo().noquote() << "console on";
    Log::setDebugEnabled(false);
    QVERIFY(!Log::debugEnabled());
    qInfo().noquote() << "console off";

    QVERIFY(log.open(QIODevice::ReadOnly | QIODevice::Text));
    const QString text = QString::fromUtf8(log.readAll());
    log.close();
    QVERIFY(text.contains(QStringLiteral("[I]")));
    QVERIFY2(text.contains(QStringLiteral("console on")),
             "turning the console on does not change what the file gets");
    QVERIFY2(text.contains(QStringLiteral("console off")),
             "and turning it off stops the console, not the file");

    // Rotation: the file stops at the limit, and two previous copies are kept. The limit is
    // shrunk so this does not have to write 4 MB.
    Log::setMaxLogBytesForTest(400);
    const QString filler = QStringLiteral("x").repeated(300);
    const QString firstCopy = path + QStringLiteral(".1");
    const QString secondCopy = path + QStringLiteral(".2");

    qInfo().noquote() << "rotation one" << filler;
    QVERIFY2(QFileInfo::exists(firstCopy), qPrintable(firstCopy));
    QFile firstCopyFile(firstCopy);
    QVERIFY(firstCopyFile.open(QIODevice::ReadOnly | QIODevice::Text));
    QVERIFY(QString::fromUtf8(firstCopyFile.readAll())
                .contains(QStringLiteral("first line of the run")));
    // Closed before the next rotation: Windows will not move a file something still has open.
    firstCopyFile.close();

    qInfo().noquote() << "rotation two" << filler;
    QVERIFY(QFileInfo::exists(secondCopy));

    qInfo().noquote() << "rotation three" << filler;
    QFile secondCopyFile(secondCopy);
    QVERIFY(secondCopyFile.open(QIODevice::ReadOnly | QIODevice::Text));
    const QString secondCopyText = QString::fromUtf8(secondCopyFile.readAll());
    secondCopyFile.close();
    QVERIFY2(!secondCopyText.contains(QStringLiteral("first line of the run")),
             "the oldest copy goes when a fourth file would appear");
    QVERIFY2(QFileInfo::exists(firstCopy), "the two newest copies stay");
    QVERIFY2(!QFileInfo::exists(path + QStringLiteral(".3")), "never more than two previous files");

    // The app keeps its log open for the life of the process; the test has to let go so the
    // temporary data directory can be removed.
    Log::closeForTest();

    // No query string and no credentials reach a log (AGENTS.md), as a bare URL or inside a
    // sentence an engine error might carry.
    QCOMPARE(Log::redactUrl(QStringLiteral("https://example.com/a.zip?token=secret&x=1#part")),
             QStringLiteral("https://example.com/a.zip"));
    QCOMPARE(Log::redactUrl(QStringLiteral("https://user:pw@example.com/a.zip")),
             QStringLiteral("https://example.com/a.zip"));
    QCOMPARE(Log::redactText(QStringLiteral("GET https://example.com/a.zip?token=secret failed")),
             QStringLiteral("GET https://example.com/a.zip failed"));
    QCOMPARE(Log::redactText(QStringLiteral("no URL here")), QStringLiteral("no URL here"));
}

void TestAnchorQt::speedLogRecordsTheGraphsSamples()
{
    QTemporaryDir directory;
    QVERIFY(directory.isValid());
    EnvGuard dataGuard("ANCHOR_DATA_DIR");
    qputenv("ANCHOR_DATA_DIR", directory.path().toUtf8());

    const QString path = Log::speedLogPath(directory.path());
    QVERIFY(path.endsWith(QStringLiteral("logs/anchor-speed.log")));
    QVERIFY2(!QFileInfo::exists(path),
             "the speed log is opened by the first sample, so a run that downloads nothing "
             "leaves none behind");

    // What the graph plots, plus the byte counts it was derived from. These lines never pass
    // through the message handler, so `anchor.log` keeps events only.
    Log::sampleSpeed(QStringLiteral("job-1"), 3613556, 8388608, 524288000, 8);
    Log::sampleSpeed(QStringLiteral("job-1"), 0, 16777216, 524288000, 0);

    QFile speed(path);
    QVERIFY(speed.open(QIODevice::ReadOnly | QIODevice::Text));
    const QString text = QString::fromUtf8(speed.readAll());
    speed.close();
    QVERIFY2(text.startsWith(QStringLiteral("# speed graph samples:")),
             "a new file says what its columns are");
    QVERIFY2(text.contains(
                 QStringLiteral("job=job-1 rate=3613556 downloaded=8388608 total=524288000 "
                                "conns=8")),
             qPrintable(text));
    QVERIFY2(text.contains(QStringLiteral("job=job-1 rate=0 downloaded=16777216")),
             "a stalled sample is recorded as the graph shows it: zero");

    // The samples rotate under the same limit and the same two previous copies as the event log,
    // so a long download cannot fill the disk.
    Log::setMaxLogBytesForTest(4096);
    for (int i = 0; i < 80; ++i) {
        Log::sampleSpeed(QStringLiteral("job-1"), 3613556 + i, 8388608, 524288000, 8);
    }
    QVERIFY2(QFileInfo::exists(path + QStringLiteral(".1")), "the speed log rotates too");
    QVERIFY2(QFileInfo(path).size() <= 4096, "the live file stays under the cap");
    Log::setMaxLogBytesForTest(Log::kMaxLogBytes);

    Log::closeForTest();
}

void TestAnchorQt::themeAccentPairKeepsItsContrast()
{
    // Both ends carry the white check and button text the Windows 11 style draws on an accent
    // fill, so neither may be a light tint; the light palette's is the deeper one.
    const QColor darkAccent = Theme::accentColor(true);
    const QColor lightAccent = Theme::accentColor(false);
    QVERIFY(darkAccent.lightness() < 128);
    QVERIFY(lightAccent.lightness() < 128);
    QVERIFY(lightAccent.lightness() <= darkAccent.lightness());
    QVERIFY(darkAccent != lightAccent);
}

void TestAnchorQt::themeAccentOnlyForStylesThatReadIt()
{
    QVERIFY(Theme::styleHonoursAccent(QStringLiteral("windows11")));
    QVERIFY(Theme::styleHonoursAccent(QStringLiteral("Fusion")));
    QVERIFY(!Theme::styleHonoursAccent(QStringLiteral("windowsvista")));
    QVERIFY(!Theme::styleHonoursAccent(QStringLiteral("macos")));
    QVERIFY(!Theme::styleHonoursAccent(QStringLiteral("breeze")));
}

// A QApplication, not QCoreApplication: the completion-dialog case builds a real widget, and a
// widget cannot exist without one. ctest runs this offscreen (QT_QPA_PLATFORM), so no window opens.
QTEST_MAIN(TestAnchorQt)
