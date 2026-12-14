#include "MainWindow.h"

#include "HostClient.h"
#include "Icons.h"
#include "JobTableModel.h"
#include "JobTableView.h"
#include "UiMetrics.h"

#include <QAbstractItemView>
#include <QAction>
#include <QApplication>
#include <QColor>
#include <QHBoxLayout>
#include <QHeaderView>
#include <QIcon>
#include <QItemSelection>
#include <QItemSelectionModel>
#include <QKeySequence>
#include <QLabel>
#include <QMenu>
#include <QMenuBar>
#include <QPalette>
#include <QSettings>
#include <QSplitter>
#include <QStatusBar>
#include <QSystemTrayIcon>
#include <QTableView>
#include <QToolBar>
#include <QTreeWidget>

void MainWindow::createActions()
{
    m_addAction = new QAction(Icons::action(QStringLiteral("add")), tr("Add URL..."), this);
    m_addAction->setShortcut(QKeySequence::New);
    connect(m_addAction, &QAction::triggered, this, &MainWindow::addUrl);

    m_pauseAction = new QAction(Icons::action(QStringLiteral("pause")), tr("Pause"), this);
    m_pauseAction->setEnabled(false);
    m_pauseAction->setToolTip(tr("Pause the selected download(s)."));
    connect(m_pauseAction, &QAction::triggered, this, &MainWindow::pauseSelected);

    // All-downloads action: acts on the whole list rather than the selection, so `updateActions`
    // reads every row. `Pause All` in the Downloads menu shares this operation and keeps parts,
    // so one button carries both rather than two that do the same thing (P-32).
    m_stopAllAction = new QAction(Icons::action(QStringLiteral("stop")), tr("Stop All"), this);
    m_stopAllAction->setEnabled(false);
    m_stopAllAction->setToolTip(tr("Stop all downloads"));
    connect(m_stopAllAction, &QAction::triggered, this, &MainWindow::stopAll);

    m_resumeAction = new QAction(Icons::action(QStringLiteral("resume")), tr("Resume"), this);
    m_resumeAction->setEnabled(false);
    m_resumeAction->setToolTip(tr("Resume the selected download(s)."));
    connect(m_resumeAction, &QAction::triggered, this, &MainWindow::resumeSelected);

    m_removeAction = new QAction(Icons::action(QStringLiteral("remove")), tr("Remove"), this);
    m_removeAction->setEnabled(false);
    m_removeAction->setToolTip(tr("Remove the selected download(s) from the list."));
    m_removeAction->setShortcut(QKeySequence::Delete);
    connect(m_removeAction, &QAction::triggered, this, &MainWindow::removeSelected);

    m_refreshAction = new QAction(Icons::action(QStringLiteral("refresh")), tr("Refresh link"), this);
    m_refreshAction->setEnabled(false);
    m_refreshAction->setToolTip(
        tr("Refresh the address of the selected expired download (Refresh download address)."));
    connect(m_refreshAction, &QAction::triggered, this, &MainWindow::refreshSelectedAddress);

    m_settingsAction =
        new QAction(Icons::action(QStringLiteral("settings")), tr("Settings..."), this);
    m_settingsAction->setToolTip(tr("Default folder, connections, speed limit, integration."));
    connect(m_settingsAction, &QAction::triggered, this, &MainWindow::openSettings);
}

void MainWindow::createMenus()
{
    QMenu *fileMenu = menuBar()->addMenu(tr("&File"));
    fileMenu->addAction(m_addAction);
    fileMenu->addSeparator();
    fileMenu->addAction(m_settingsAction);
    fileMenu->addSeparator();
    fileMenu->addAction(tr("E&xit"), this, &MainWindow::exitApp);

    QMenu *downloadsMenu = menuBar()->addMenu(tr("&Downloads"));
    downloadsMenu->addAction(m_pauseAction);
    downloadsMenu->addAction(m_resumeAction);
    downloadsMenu->addAction(m_removeAction);
    downloadsMenu->addSeparator();
    downloadsMenu->addAction(m_stopAllAction);

    QMenu *viewMenu = menuBar()->addMenu(tr("&View"));
    QAction *statusBarAction = new QAction(tr("Status bar"), this);
    statusBarAction->setCheckable(true);
    statusBarAction->setChecked(true);
    connect(statusBarAction, &QAction::toggled, this,
            [this](bool visible) { statusBar()->setVisible(visible); });
    viewMenu->addAction(statusBarAction);

    QMenu *helpMenu = menuBar()->addMenu(tr("&Help"));
    helpMenu->addAction(tr("Check for &updates..."), this, &MainWindow::checkForUpdates);
    helpMenu->addAction(tr("Export &logs..."), this, &MainWindow::exportLogs);
    helpMenu->addSeparator();
    helpMenu->addAction(tr("&About Anchor"), this, &MainWindow::onAbout);

    applyMenuStyle();
}

void MainWindow::applyMenuStyle()
{
    const QPalette pal = palette();
    const QColor window = pal.color(QPalette::Window);
    const bool dark = window.lightness() < 128;
    const QColor text = pal.color(QPalette::WindowText);
    const QColor border = dark ? window.lighter(135) : window.darker(118);
    const QColor hover = dark ? window.lighter(135) : window.darker(106);
    const QColor menuBackground = dark ? window.lighter(110) : QColor(QStringLiteral("#ffffff"));
    const QColor disabled = pal.color(QPalette::Disabled, QPalette::WindowText);

    QString style = QStringLiteral(
        "QMenuBar { background: %1; color: %2; padding: 0px; margin: 0px; border: none; }"
        "QMenuBar::item { background: transparent; color: %2; padding: 1px 8px; "
        "margin: 0px; border-radius: 4px; }"
        "QMenuBar::item:selected { background: %4; }"
        "QMenuBar::item:pressed { background: %4; }"
        "QMenu { background: %5; color: %2; border: 1px solid %3; "
        "border-radius: 8px; padding: 2px; }"
        "QMenu::item { background: transparent; height: 18px; "
        "padding: 2px 20px 2px 24px; border-radius: 4px; margin: 0px 2px; }"
        "QMenu::item:selected { background: %4; }"
        "QMenu::item:disabled { color: %6; }"
        "QMenu::icon { left: 6px; }"
        "QMenu::separator { height: 1px; background: %3; margin: 2px 6px; }");
    style = style.arg(window.name())
                .arg(text.name())
                .arg(border.name())
                .arg(hover.name())
                .arg(menuBackground.name())
                .arg(disabled.name());
    menuBar()->setStyleSheet(style);
    menuBar()->setFixedHeight(19);
}

void MainWindow::createToolBar()
{
    QToolBar *toolBar = addToolBar(tr("Downloads"));
    toolBar->setObjectName(QStringLiteral("downloadsToolBar"));
    toolBar->setMovable(false);
    toolBar->setIconSize(QSize(30, 30));
    toolBar->setToolButtonStyle(Qt::ToolButtonTextUnderIcon);
    toolBar->addAction(m_addAction);
    toolBar->addSeparator();
    toolBar->addAction(m_pauseAction);
    toolBar->addAction(m_stopAllAction);
    toolBar->addAction(m_resumeAction);
    toolBar->addAction(m_removeAction);
    toolBar->addSeparator();
    toolBar->addAction(m_refreshAction);
    toolBar->addSeparator();
    toolBar->addAction(m_settingsAction);

    if (UiMetrics::useNativeMetrics) {
        // Qt's macOS style paints no hover on a toolbar button, so the toolbar reads as dead under
        // the pointer. A palette-independent wash restores the feedback a native macOS toolbar
        // gives, in both appearances (ADR-0143).
        toolBar->setStyleSheet(QStringLiteral(
            "QToolBar QToolButton { border: 0; border-radius: 6px; padding: 2px 6px; }"
            "QToolBar QToolButton:hover { background: rgba(127, 127, 127, 46); }"
            "QToolBar QToolButton:pressed { background: rgba(127, 127, 127, 82); }"));
    }
}

void MainWindow::createCentralWidget()
{
    auto *splitter = new QSplitter(Qt::Horizontal, this);

    m_sidebar = new QTreeWidget(splitter);
    m_sidebar->setHeaderHidden(true);
    m_sidebar->setMinimumWidth(180);
    m_sidebar->setMaximumWidth(280);
    m_sidebar->setRootIsDecorated(true);
    m_sidebar->setIndentation(14);
    m_sidebar->setIconSize(QSize(20, 20));

    auto addItem = [this](const QString &text, const QString &key, QTreeWidgetItem *parent,
                          const QIcon &icon) {
        auto *item = parent ? new QTreeWidgetItem(parent) : new QTreeWidgetItem(m_sidebar);
        item->setText(0, text);
        item->setData(0, Qt::UserRole, key);
        if (!icon.isNull()) {
            item->setIcon(0, icon);
        }
        return item;
    };

    QTreeWidgetItem *all =
        addItem(tr("All Downloads"), QStringLiteral("all"), nullptr,
                Icons::sidebar(QStringLiteral("all")));
    addItem(tr("Unfinished"), QStringLiteral("unfinished"), nullptr,
            Icons::sidebar(QStringLiteral("unfinished")));
    addItem(tr("Finished"), QStringLiteral("finished"), nullptr,
            Icons::sidebar(QStringLiteral("finished")));

    auto *categories = new QTreeWidgetItem(m_sidebar);
    categories->setText(0, tr("Categories"));
    categories->setFlags(categories->flags() & ~Qt::ItemIsSelectable);
    categories->setExpanded(true);

    addItem(tr("Video"), QStringLiteral("cat:Video"), categories,
            Icons::sidebar(QStringLiteral("cat:Video")));
    addItem(tr("Music"), QStringLiteral("cat:Music"), categories,
            Icons::sidebar(QStringLiteral("cat:Music")));
    addItem(tr("Documents"), QStringLiteral("cat:Documents"), categories,
            Icons::sidebar(QStringLiteral("cat:Documents")));
    addItem(tr("Programs"), QStringLiteral("cat:Programs"), categories,
            Icons::sidebar(QStringLiteral("cat:Programs")));
    addItem(tr("Compressed"), QStringLiteral("cat:Compressed"), categories,
            Icons::sidebar(QStringLiteral("cat:Compressed")));
    addItem(tr("Other"), QStringLiteral("cat:Other"), categories,
            Icons::sidebar(QStringLiteral("cat:Other")));

    m_sidebar->expandAll();
    m_sidebar->setCurrentItem(all);
    updateSidebarIcons();
    connect(m_sidebar, &QTreeWidget::currentItemChanged, this,
            [this](QTreeWidgetItem *, QTreeWidgetItem *) { onSidebarSelectionChanged(); });

    m_table = new JobTableView(splitter);
    m_table->setModel(m_model);
    m_table->setIconSize(QSize(16, 16));
    m_table->setSelectionBehavior(QAbstractItemView::SelectRows);
    m_table->setSelectionMode(QAbstractItemView::ExtendedSelection);
    m_table->setEditTriggers(QAbstractItemView::NoEditTriggers);
    m_table->setShowGrid(false);
    m_table->setWordWrap(false);
    m_table->setSortingEnabled(false);
    m_table->verticalHeader()->setVisible(false);
    m_table->verticalHeader()->setDefaultSectionSize(24);

    QHeaderView *header = m_table->horizontalHeader();
    header->setStretchLastSection(false);
    header->setMinimumSectionSize(60);
    header->setSectionResizeMode(JobTableModel::FileName, QHeaderView::Interactive);
    header->setSectionResizeMode(JobTableModel::Description, QHeaderView::Interactive);
    header->setSortIndicatorShown(true);
    header->setSortIndicator(JobTableModel::LastTry, Qt::DescendingOrder);
    m_table->setColumnWidth(JobTableModel::FileName, 281);
    m_table->setColumnWidth(JobTableModel::Size, 75);
    m_table->setColumnWidth(JobTableModel::Status, 90);
    m_table->setColumnWidth(JobTableModel::TimeLeft, 75);
    m_table->setColumnWidth(JobTableModel::TransferRate, 95);
    m_table->setColumnWidth(JobTableModel::LastTry, 130);
    m_table->setColumnWidth(JobTableModel::Description, 200);
    m_table->setColumnHidden(JobTableModel::Description, true);
    restoreTableState();

    connect(header, &QHeaderView::sectionClicked, this, &MainWindow::onHeaderClicked);
    connect(m_table, &QTableView::doubleClicked, this, &MainWindow::onRowActivated);
    connect(m_table->selectionModel(), &QItemSelectionModel::selectionChanged, this,
            &MainWindow::onSelectionChanged);
    m_table->installEventFilter(this);
    m_table->viewport()->installEventFilter(this);

    splitter->addWidget(m_sidebar);
    splitter->addWidget(m_table);
    splitter->setStretchFactor(0, 0);
    splitter->setStretchFactor(1, 1);
    splitter->setSizes({200, 820});
    setCentralWidget(splitter);
}

void MainWindow::createStatusBar()
{
    m_countLabel = new QLabel(tr("0 downloads"), this);
    m_speedLimitLabel = new QLabel(tr("Speed limit: none"), this);
    m_speedLimitLabel->setObjectName(QStringLiteral("speedLimitChip"));
    m_speedLimitLabel->setToolTip(
        tr("Global speed limit. Left-click to turn it on or off; right-click to set it."));
    m_speedLimitLabel->installEventFilter(this);
    m_speedLimitLabel->setCursor(Qt::PointingHandCursor);
    m_connectionLabel = new QLabel(tr("Host: connecting..."), this);

    auto *statusWidget = new QWidget(this);
    statusWidget->setObjectName(QStringLiteral("statusWidget"));
    auto *layout = new QHBoxLayout(statusWidget);
    layout->setContentsMargins(0, 0, 10, 0);
    layout->setSpacing(16);
    layout->addStretch(1);
    layout->addWidget(m_countLabel, 0, Qt::AlignVCenter);

    const auto addSeparator = [&] {
        auto *line = new QWidget(statusWidget);
        line->setObjectName(QStringLiteral("statusSeparator"));
        line->setFixedSize(1, 12);
        layout->addWidget(line, 0, Qt::AlignVCenter);
    };

    addSeparator();
    layout->addWidget(m_speedLimitLabel, 0, Qt::AlignVCenter);
    addSeparator();
    layout->addWidget(m_connectionLabel, 0, Qt::AlignVCenter);

    statusBar()->addPermanentWidget(statusWidget, 1);
    statusBar()->setSizeGripEnabled(false);
    UiMetrics::pinHeight(statusBar(), 22);
    applyStatusBarStyle();
    statusBar()->showMessage(tr("Ready"), 2000);
}

void MainWindow::applyStatusBarStyle()
{
    if (!m_countLabel) {
        return;
    }
    const QPalette pal = palette();
    const bool dark = pal.color(QPalette::Window).lightness() < 128;
    const QColor text = dark ? QColor(QStringLiteral("#c9c9c9"))
                             : QColor(QStringLiteral("#4a4a4a"));
    const QColor separator = dark ? QColor(QStringLiteral("#464646"))
                                  : QColor(QStringLiteral("#c8c8c8"));
    const QColor background = pal.color(QPalette::Window);
    // The chip is the one item in the bar that carries a state colour: red while the global cap
    // is on (owner, 2026-12-13). The two tones match the table's error colours per theme.
    const QString chip = m_speedLimitOn
        ? (dark ? QStringLiteral("#ff6b6b") : QStringLiteral("#b00020"))
        : text.name();

    statusBar()->setStyleSheet(QStringLiteral(
        "QStatusBar { background: %1; border-top: 1px solid %2; }"
        "QStatusBar QLabel { color: %3; %4 }"
        "QStatusBar #speedLimitChip { color: %5; }"
        "QStatusBar #statusSeparator { background: %2; }")
                                   .arg(background.name(), separator.name(), text.name(),
                                        UiMetrics::useNativeMetrics
                                            ? QString()
                                            : QStringLiteral("font-size: 11px;"),
                                        chip));
}

void MainWindow::updateSidebarIcons()
{
    if (!m_sidebar) {
        return;
    }
    const auto apply = [&](QTreeWidgetItem *item) {
        const QString key = item->data(0, Qt::UserRole).toString();
        if (key.isEmpty()) {
            return;
        }
        item->setIcon(0, Icons::sidebar(key));
    };

    for (int i = 0; i < m_sidebar->topLevelItemCount(); ++i) {
        QTreeWidgetItem *item = m_sidebar->topLevelItem(i);
        apply(item);
        for (int j = 0; j < item->childCount(); ++j) {
            apply(item->child(j));
        }
    }
}

void MainWindow::refreshIcons()
{
    Icons::clearCache();
    applyMenuStyle();
    applyStatusBarStyle();
    setWindowIcon(Icons::brandIcon());
    if (m_tray) {
        m_tray->setIcon(windowIcon());
    }
    if (m_addAction) {
        m_addAction->setIcon(Icons::action(QStringLiteral("add")));
    }
    if (m_pauseAction) {
        m_pauseAction->setIcon(Icons::action(QStringLiteral("pause")));
    }
    if (m_stopAllAction) {
        m_stopAllAction->setIcon(Icons::action(QStringLiteral("stop")));
    }
    if (m_resumeAction) {
        m_resumeAction->setIcon(Icons::action(QStringLiteral("resume")));
    }
    if (m_removeAction) {
        m_removeAction->setIcon(Icons::action(QStringLiteral("remove")));
    }
    if (m_refreshAction) {
        m_refreshAction->setIcon(Icons::action(QStringLiteral("refresh")));
    }
    if (m_settingsAction) {
        m_settingsAction->setIcon(Icons::action(QStringLiteral("settings")));
    }
    updateSidebarIcons();
    if (m_model) {
        m_model->refreshIcons();
    }
}

void MainWindow::createTray()
{
    if (!QSystemTrayIcon::isSystemTrayAvailable()) {
        // With no tray there is nothing to restore the window from, so closing it should
        // end the process even though the tray path disables that default.
        QApplication::setQuitOnLastWindowClosed(true);
        return;
    }

    m_tray = new QSystemTrayIcon(windowIcon(), this);
    m_tray->setToolTip(tr("Anchor Download Manager"));

    auto *menu = new QMenu(this);
    menu->addAction(tr("Show Anchor"), this, &MainWindow::showFromTray);
    menu->addSeparator();
    // The same command as the toolbar's and the Downloads menu's: tray carries `Stop All`, and
    // there is no `Resume all` counterpart.
    menu->addAction(m_stopAllAction);
    menu->addSeparator();
    menu->addAction(tr("Exit"), this, &MainWindow::exitApp);
    m_tray->setContextMenu(menu);

    connect(m_tray, &QSystemTrayIcon::activated, this,
            [this](QSystemTrayIcon::ActivationReason reason) {
                if (reason == QSystemTrayIcon::Trigger
                    || reason == QSystemTrayIcon::DoubleClick) {
                    showFromTray();
                }
            });
    m_tray->show();
}

void MainWindow::restoreTableState()
{
    QSettings settings(QStringLiteral("Anchor"), QStringLiteral("Anchor"));
    settings.beginGroup(QStringLiteral("mainTable"));

    // One blob covers widths, column order and visibility. The sort needs its own keys
    // because the model, not the header, does the sorting (JobTableModel::sortJobs).
    const QByteArray header = settings.value(QStringLiteral("header")).toByteArray();
    if (!header.isEmpty()) {
        m_table->horizontalHeader()->restoreState(header);
    }

    const int column =
        settings.value(QStringLiteral("sortColumn"), JobTableModel::LastTry).toInt();
    const int order =
        settings.value(QStringLiteral("sortOrder"), static_cast<int>(Qt::DescendingOrder))
            .toInt();
    if (column >= 0 && column < JobTableModel::ColumnCount) {
        const Qt::SortOrder sortOrder = order == static_cast<int>(Qt::AscendingOrder)
            ? Qt::AscendingOrder
            : Qt::DescendingOrder;
        m_model->sort(column, sortOrder);
        m_table->horizontalHeader()->setSortIndicator(column, sortOrder);
    }
}

void MainWindow::saveTableState() const
{
    QSettings settings(QStringLiteral("Anchor"), QStringLiteral("Anchor"));
    settings.beginGroup(QStringLiteral("mainTable"));
    settings.setValue(QStringLiteral("header"), m_table->horizontalHeader()->saveState());
    settings.setValue(QStringLiteral("sortColumn"), m_model->sortColumn());
    settings.setValue(QStringLiteral("sortOrder"), static_cast<int>(m_model->sortOrder()));
}

void MainWindow::restoreSelection(const QStringList &jobIds)
{
    if (jobIds.isEmpty() || !m_table->selectionModel()) {
        return;
    }

    QItemSelection selection;
    bool found = false;
    for (int row = 0; row < m_model->rowCount(); ++row) {
        const JobSummary *job = m_model->jobAt(row);
        if (!job || !jobIds.contains(job->id)) {
            continue;
        }
        selection.select(m_model->index(row, 0),
                         m_model->index(row, JobTableModel::ColumnCount - 1));
        found = true;
    }
    if (found) {
        m_table->selectionModel()->select(
            selection, QItemSelectionModel::ClearAndSelect | QItemSelectionModel::Rows);
    }
}

QStringList MainWindow::selectedJobIds() const
{
    QStringList ids;
    if (!m_table->selectionModel()) {
        return ids;
    }
    for (const QModelIndex &index : m_table->selectionModel()->selectedRows()) {
        if (const JobSummary *job = m_model->jobAt(index.row())) {
            ids.append(job->id);
        }
    }
    return ids;
}

QVector<JobSummary> MainWindow::selectedJobs() const
{
    QVector<JobSummary> jobs;
    if (!m_table->selectionModel()) {
        return jobs;
    }
    for (const QModelIndex &index : m_table->selectionModel()->selectedRows()) {
        if (const JobSummary *job = m_model->jobAt(index.row())) {
            jobs.append(*job);
        }
    }
    return jobs;
}

void MainWindow::updateActions()
{
    const QVector<JobSummary> jobs = selectedJobs();
    bool anyActive = false;
    bool anyResumable = false;
    for (const JobSummary &job : jobs) {
        anyActive = anyActive || job.isActive();
        anyResumable = anyResumable || (job.isUnfinished() && !job.isActive());
    }

    m_pauseAction->setEnabled(anyActive);
    m_resumeAction->setEnabled(anyResumable);
    m_removeAction->setEnabled(!jobs.isEmpty());
    m_refreshAction->setEnabled(m_client->isConnected() && jobs.size() == 1
                                && jobs.first().isUnfinished());

    // Stop All reads every row, not the selection: enabled whenever anything is running and
    // disabled when there is nothing to stop.
    if (m_stopAllAction) {
        bool anythingActive = false;
        for (const JobSummary &job : m_model->allJobs()) {
            if (job.isActive()) {
                anythingActive = true;
                break;
            }
        }
        m_stopAllAction->setEnabled(anythingActive);
    }
}
