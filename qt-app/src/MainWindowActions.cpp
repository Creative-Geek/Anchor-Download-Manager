#include "MainWindow.h"

#include "FilePropertiesDialog.h"
#include "HostClient.h"
#include "HostPaths.h"
#include "Icons.h"
#include "JobTableModel.h"
#include "Log.h"
#include "LogExport.h"
#include "Reveal.h"

#include <QAction>
#include <QApplication>
#include <QCheckBox>
#include <QDateTime>
#include <QDesktopServices>
#include <QDir>
#include <QFileDialog>
#include <QFileInfo>
#include <QHeaderView>
#include <QItemSelectionModel>
#include <QMenu>
#include <QMessageBox>
#include <QStandardPaths>
#include <QStatusBar>
#include <QTableView>
#include <QTreeWidget>
#include <QUrl>

void MainWindow::onSidebarSelectionChanged()
{
    QTreeWidgetItem *item = m_sidebar->currentItem();
    if (!item) {
        return;
    }
    const QString filter = item->data(0, Qt::UserRole).toString();
    if (filter.isEmpty()) {
        return;
    }

    const QStringList selection = selectedJobIds();
    m_model->setFilter(filter);
    restoreSelection(selection);
    updateActions();
    statusBar()->showMessage(tr("Showing %1").arg(item->text(0)), 2500);
}

void MainWindow::onRowActivated(const QModelIndex &index)
{
    const JobSummary *job = m_model->jobAt(index.row());
    if (!job) {
        return;
    }
    // Open File Properties for any row, whatever its state: a completed download and a stopped or
    // failed one alike. The context menu's `Open` item is the command that launches the file.
    //
    // This is the only activation path: the table's double-click, Enter and Space all land here,
    // so all three follow the same rule. A progress window opens when a download starts or resumes,
    // never directly from row activation.
    openProperties(*job);
}

void MainWindow::onHeaderClicked(int column)
{
    const QStringList selection = selectedJobIds();
    const bool textColumn = column == JobTableModel::FileName
        || column == JobTableModel::Description;

    Qt::SortOrder order = Qt::AscendingOrder;
    if (m_model->sortColumn() == column) {
        // A second click on the active column reverses the sort direction.
        order = m_model->sortOrder() == Qt::AscendingOrder ? Qt::DescendingOrder
                                                            : Qt::AscendingOrder;
    } else {
        // Text sorts ascending first; sizes, dates and rates sort descending first.
        order = textColumn ? Qt::AscendingOrder : Qt::DescendingOrder;
    }

    m_model->sort(column, order);
    m_table->horizontalHeader()->setSortIndicator(column, order);
    restoreSelection(selection);
    updateActions();
}

void MainWindow::onSelectionChanged()
{
    updateActions();
}

void MainWindow::showTableContextMenu(const QPoint &pos)
{
    const QModelIndex index = m_table->indexAt(pos);
    if (!index.isValid()) {
        return;
    }
    if (!m_table->selectionModel()->isRowSelected(index.row(), QModelIndex())) {
        m_table->selectRow(index.row());
    }

    const JobSummary *clicked = m_model->jobAt(index.row());
    if (!clicked) {
        return;
    }
    const JobSummary clickedJob = *clicked;

    bool hasActive = false;
    bool hasResumable = false;
    for (const JobSummary &job : selectedJobs()) {
        hasActive = hasActive || job.isActive();
        hasResumable = hasResumable || (job.isUnfinished() && !job.isActive());
    }

    QMenu menu(this);
    if (clickedJob.isFinished()) {
        QAction *open = menu.addAction(Icons::fileType(clickedJob.fileName), tr("Open"));
        connect(open, &QAction::triggered, this,
                [this, clickedJob] { openJob(clickedJob); });

        QAction *openFolder = menu.addAction(Icons::menu(QStringLiteral("folder-open")),
                                             tr("Open Folder"));
        connect(openFolder, &QAction::triggered, this,
                [this, clickedJob] { openJobFolder(clickedJob); });
    } else {
        QAction *resume =
            menu.addAction(Icons::action(QStringLiteral("resume")), tr("Resume Download"));
        resume->setEnabled(hasResumable);
        connect(resume, &QAction::triggered, this, &MainWindow::resumeSelected);

        QAction *stop =
            menu.addAction(Icons::action(QStringLiteral("pause")), tr("Stop Download"));
        stop->setEnabled(hasActive);
        connect(stop, &QAction::triggered, this, &MainWindow::pauseSelected);
    }
    menu.addSeparator();
    // Address refresh command sits in both menus; disabled on a finished row.
    QAction *refreshAddress = menu.addAction(tr("Refresh download address"));
    refreshAddress->setEnabled(clickedJob.isUnfinished() && selectedJobs().size() <= 1);
    connect(refreshAddress, &QAction::triggered, this,
            [this, clickedJob] { startAddressRefresh(clickedJob); });
    menu.addSeparator();
    menu.addAction(m_removeAction);
    menu.addSeparator();

    QAction *properties =
        menu.addAction(Icons::menu(QStringLiteral("properties")), tr("Properties"));
    connect(properties, &QAction::triggered, this,
            [this, clickedJob] { openProperties(clickedJob); });
    menu.exec(m_table->viewport()->mapToGlobal(pos));
}

void MainWindow::pauseSelected()
{
    int count = 0;
    for (const JobSummary &job : selectedJobs()) {
        if (job.isActive()) {
            m_client->pauseJob(job.id);
            ++count;
        }
    }
    if (count > 0) {
        statusBar()->showMessage(count == 1 ? tr("Pausing download...")
                                           : tr("Pausing %1 downloads...").arg(count),
                                 2500);
    }
}

void MainWindow::stopAll()
{
    m_client->pauseAll();
    statusBar()->showMessage(tr("Stopping all downloads..."), 2500);
}

void MainWindow::resumeSelected()
{
    int count = 0;
    for (const JobSummary &job : selectedJobs()) {
        if (!job.isUnfinished() || job.isActive()) {
            continue;
        }
        m_client->resumeJob(job.id);
        // Open a download progress window for each resumed download and start it, so a selection of
        // three rows brings up three windows. The row is still Paused until the host's next frame;
        // the window shows that state and follows the job from there, exactly as a freshly started
        // one does.
        openDownloadWindow(job);
        ++count;
    }
    if (count > 0) {
        statusBar()->showMessage(count == 1 ? tr("Resuming download...")
                                           : tr("Resuming %1 downloads...").arg(count),
                                 2500);
    }
}

void MainWindow::removeSelected()
{
    const QVector<JobSummary> jobs = selectedJobs();
    if (jobs.isEmpty()) {
        return;
    }

    bool deleteFiles = false;
    if (!confirmRemove(jobs, &deleteFiles)) {
        return;
    }

    for (const JobSummary &job : jobs) {
        // Removing an unfinished download always deletes its temporary part file; removing a
        // completed download only deletes the output when its confirmation checkbox was checked.
        const bool deleteFile = job.isUnfinished() ? true : deleteFiles;
        m_client->removeJob(job.id, deleteFile);
    }
    statusBar()->showMessage(jobs.size() == 1 ? tr("Removing download...")
                                              : tr("Removing %1 downloads...").arg(jobs.size()),
                             2500);
}

void MainWindow::openJob(const JobSummary &job)
{
    const QString path = QDir(job.destDir).filePath(job.fileName);
    if (!job.fileMatchesOnDisk()) {
        // The path may still hold a file, just not this entry's file: a moved file leaves the
        // name free for a later download to take it (ADR-0100). A dialog, not the status bar:
        // the bar is easy to miss and can be hidden, so the click read as doing nothing
        // (ADR-0103).
        QMessageBox::warning(this, tr("Anchor"),
                             tr("The file has moved or been replaced:\n%1")
                                 .arg(QDir::toNativeSeparators(path)));
        return;
    }
    if (!QDesktopServices::openUrl(QUrl::fromLocalFile(path))) {
        QMessageBox::warning(this, tr("Anchor"),
                             tr("Could not open %1")
                                 .arg(QDir::toNativeSeparators(path)));
    }
}

void MainWindow::openJobFolder(const JobSummary &job)
{
    const QString path = QDir(job.destDir).filePath(job.fileName);
    QString folder = job.destDir;
    if (folder.isEmpty()) {
        folder = QFileInfo(path).absolutePath();
    }
    if (folder.isEmpty() || !QFileInfo::exists(folder)) {
        QMessageBox::warning(this, tr("Anchor"),
                             tr("Folder not found: %1")
                                 .arg(QDir::toNativeSeparators(folder)));
        return;
    }
    if (!job.fileMatchesOnDisk()) {
        // The folder survives, but a same-named file there is not this entry's file. Revealing
        // it would take the user to the wrong download (ADR-0100). The dialog keeps the useful
        // part — the recorded location — without opening the wrong thing (ADR-0103).
        QMessageBox::warning(this, tr("Anchor"),
                             tr("The file has moved or been replaced:\n%1")
                                 .arg(QDir::toNativeSeparators(path)));
        return;
    }

    if (!Reveal::inFileManager(path)) {
        QMessageBox::warning(this, tr("Anchor"),
                             tr("Could not open the folder for %1")
                                 .arg(QDir::toNativeSeparators(path)));
    }
}

void MainWindow::openProperties(const JobSummary &job)
{
    FilePropertiesDialog dialog(job, this);
    if (dialog.exec() == QDialog::Accepted && dialog.hasRefreshChanges()) {
        // The editable Address is the manual way to hand a download a new link; it goes through
        // the same validated refresh as the browser path.
        applyRefresh(job.id, dialog.address(), dialog.updatedHeaders(), QString());
    }
}

const JobSummary *MainWindow::findJob(const QString &jobId) const
{
    for (const JobSummary &job : m_model->allJobs()) {
        if (job.id == jobId) {
            return &job;
        }
    }
    return nullptr;
}

void MainWindow::exitApp()
{
    // Confirm before interrupting running transfers on exit; when nothing is active, exit
    // directly without prompting.
    if (hasActiveDownloads() && !confirmExitWhileDownloading()) {
        return;
    }

    m_quitting = true;
    // Close open File Info dialogs silently on Exit: they hold no committed state.
    closeAllAddDialogs();
    closeAllDownloadWindows();
    // The daemon is part of the application, not a service that outlives it: Exit takes it with
    // it, so no download keeps running with no window on screen to stop or watch it (ADR-0023).
    // Closing the window to the tray is the other half of that rule and sends nothing.
    m_client->shutdownHost();
    qApp->quit();
}

bool MainWindow::hasActiveDownloads() const
{
    // Every row, not the sidebar's filtered view: a filter must not change what exiting does.
    for (const JobSummary &job : m_model->allJobs()) {
        if (job.isActive()) {
            return true;
        }
    }
    return false;
}

bool MainWindow::confirmExitWhileDownloading()
{
    // Yes/No prompt anchored on Anchor's name, defaulting to No so pressing Enter does not
    // interrupt active transfers unintentionally.
    QMessageBox box(this);
    box.setIcon(QMessageBox::Question);
    box.setWindowTitle(tr("Anchor"));
    box.setText(tr("Anchor is currently downloading files. Do you want to stop all downloads and "
                   "exit?"));
    box.setStandardButtons(QMessageBox::Yes | QMessageBox::No);
    box.setDefaultButton(QMessageBox::No);
    return box.exec() == QMessageBox::Yes;
}

bool MainWindow::confirmRemove(const QVector<JobSummary> &jobs, bool *deleteFiles)
{
    if (jobs.isEmpty()) {
        return false;
    }

    bool anyComplete = false;
    for (const JobSummary &job : jobs) {
        if (job.isComplete()) {
            anyComplete = true;
            break;
        }
    }

    QMessageBox box(this);
    box.setWindowTitle(tr("Confirm deletion of downloads"));
    box.setIcon(QMessageBox::Question);
    box.setStandardButtons(QMessageBox::Yes | QMessageBox::No);
    box.setDefaultButton(QMessageBox::No);

    QCheckBox *checkbox = nullptr;
    if (!anyComplete) {
        box.setText(tr("The selected downloads are not complete. Are you sure you want to "
                       "delete them from ADM's download list?"));
    } else {
        box.setText(tr("Are you sure you want to delete selected downloads from Anchor's "
                       "download list?"));
        checkbox = new QCheckBox(
            tr("Delete completely downloaded files from your hard disk as well. Be careful !"),
            &box);
        box.setCheckBox(checkbox);
    }

    if (box.exec() != QMessageBox::Yes) {
        return false;
    }
    if (deleteFiles) {
        *deleteFiles = checkbox && checkbox->isChecked();
    }
    return true;
}

void MainWindow::exportLogs()
{
    const QString logs = Log::logsDir(HostPaths::dataDir());
    if (!QDir(logs).exists()) {
        QMessageBox::information(this, tr("Export logs"),
                                 tr("Anchor has not written any logs yet."));
        return;
    }

    const QString stamp = QDateTime::currentDateTime().toString(QStringLiteral("yyyyMMdd-HHmm"));
    const QString suggested =
        QDir(QStandardPaths::writableLocation(QStandardPaths::DocumentsLocation))
            .filePath(QStringLiteral("Anchor-logs-%1.zip").arg(stamp));
    QString path = QFileDialog::getSaveFileName(this, tr("Export logs"), suggested,
                                                tr("Zip archive (*.zip)"));
    if (path.isEmpty()) {
        return;
    }
    if (!path.endsWith(QStringLiteral(".zip"), Qt::CaseInsensitive)) {
        path += QStringLiteral(".zip");
    }

    const QString error = LogExport::pack(logs, path);
    if (!error.isEmpty()) {
        QMessageBox::warning(this, tr("Export logs"),
                             tr("Could not write the archive:\n%1").arg(error));
        return;
    }
    QMessageBox::information(
        this, tr("Export logs"),
        tr("Saved %1\n\nThe archive contains the redacted logs only. Cookies and request "
           "headers are never written to them.")
            .arg(QDir::toNativeSeparators(path)));
}
