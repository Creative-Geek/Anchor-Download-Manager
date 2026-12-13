#include "DownloadWindow.h"

#include "AddFlow.h"
#include "Format.h"
#include "HostClient.h"
#include "Icons.h"
#include "Log.h"
#include "SpeedGraphWidget.h"
#include "TaskbarProgress.h"
#include "UiMetrics.h"

#include <QCheckBox>
#include <QCloseEvent>
#include <QDir>
#include <QFileInfo>
#include <QFont>
#include <QGridLayout>
#include <QHBoxLayout>
#include <QHeaderView>
#include <QLabel>
#include <QLinearGradient>
#include <QMessageBox>
#include <QPainter>
#include <QPaintEvent>
#include <QPointer>
#include <QPushButton>
#include <QSettings>
#include <QShowEvent>
#include <QSpinBox>
#include <QTabWidget>
#include <QTimer>
#include <QTreeWidget>
#include <QTreeWidgetItem>
#include <QVBoxLayout>

#include <algorithm>
#include <cmath>

/// Primary overall progress bar: a solid 15 px band on a light track (instead of the thin line
/// used by the default native Windows 11 progress bar style).
class PrimaryProgressBar : public QWidget {
public:
    explicit PrimaryProgressBar(QWidget *parent = nullptr)
        : QWidget(parent)
    {
        setFixedHeight(15);
        setSizePolicy(QSizePolicy::Expanding, QSizePolicy::Fixed);
    }

    void setProgress(double fraction)
    {
        m_fraction = std::clamp(fraction, 0.0, 1.0);
        update();
    }

protected:
    void paintEvent(QPaintEvent *event) override
    {
        Q_UNUSED(event);
        QPainter painter(this);
        const QRect outer = rect();
        const QRect inner = outer.adjusted(1, 1, -1, -1);
        if (inner.width() <= 0 || inner.height() <= 0) {
            return;
        }

        // Keep a light track under the green fill in both themes rather than following the dark
        // dialog background.
        const bool dark = palette().color(QPalette::Window).lightness() < 128;
        painter.fillRect(inner, dark ? QColor(0xf0, 0xf1, 0xf3) : palette().color(QPalette::Base));

        const int fillWidth = static_cast<int>(std::lround(inner.width() * m_fraction));
        if (fillWidth > 0) {
            QLinearGradient fill(0, inner.top(), 0, inner.bottom());
            const QColor accent = palette().highlight().color();
            fill.setColorAt(0.0, accent.lighter(112));
            fill.setColorAt(1.0, accent);
            painter.fillRect(QRect(inner.left(), inner.top(), fillWidth, inner.height()), fill);
        }

        QColor border = palette().color(QPalette::WindowText);
        border.setAlpha(70);
        painter.setPen(QPen(border, 1.0));
        painter.setBrush(Qt::NoBrush);
        painter.drawRect(outer.adjusted(0, 0, -1, -1));
    }

private:
    double m_fraction = 0.0;
};

/// Single full-file multi-segment progress bar in the details pane.
class SegmentProgressBar : public QWidget {
public:
    explicit SegmentProgressBar(QWidget *parent = nullptr)
        : QWidget(parent)
    {
        setFixedHeight(15);
        setSizePolicy(QSizePolicy::Expanding, QSizePolicy::Fixed);
    }

    void setProgress(std::optional<qint64> total, qint64 downloaded,
                     const QVector<SegmentSummary> &segments)
    {
        m_total = total;
        m_downloaded = downloaded;
        m_segments = segments;
        update();
    }

protected:
    void paintEvent(QPaintEvent *event) override
    {
        Q_UNUSED(event);
        QPainter painter(this);
        const QRect outer = rect();
        if (outer.width() <= 2 || outer.height() <= 2) {
            return;
        }

        // Empty background vertical gradient (#ffffff -> #eee2df).
        const QRect inner = outer.adjusted(1, 1, -1, -1);
        QLinearGradient bgGrad(0, inner.top(), 0, inner.bottom());
        bgGrad.setColorAt(0.0, QColor(0xff, 0xff, 0xff));
        bgGrad.setColorAt(1.0, QColor(0xee, 0xe2, 0xdf));
        painter.fillRect(inner, bgGrad);

        // Downloaded range fill vertical gradient (#304ff6 -> #0502be).
        QLinearGradient fillGrad(0, inner.top(), 0, inner.bottom());
        fillGrad.setColorAt(0.0, QColor(0x30, 0x4f, 0xf6));
        fillGrad.setColorAt(1.0, QColor(0x05, 0x02, 0xbe));

        const qint64 total = m_total.value_or(0);
        const int w = inner.width();
        if (total > 0 && w > 0) {
            if (!m_segments.isEmpty()) {
                for (const SegmentSummary &seg : m_segments) {
                    if (seg.done <= 0) {
                        continue;
                    }
                    const double startFrac =
                        std::clamp(static_cast<double>(seg.start) / static_cast<double>(total),
                                   0.0, 1.0);
                    const double endFrac = std::clamp(
                        static_cast<double>(seg.start + seg.done) / static_cast<double>(total),
                        0.0, 1.0);
                    const int x0 = inner.left() + static_cast<int>(std::floor(startFrac * w));
                    const int x1 = inner.left() + static_cast<int>(std::ceil(endFrac * w));
                    if (x1 > x0) {
                        painter.fillRect(
                            QRect(x0, inner.top(), std::min(x1, inner.right() + 1) - x0,
                                  inner.height()),
                            fillGrad);
                    }
                }
                // 1px vertical segment boundary dividers (#7b6b65 with #afa5a2 ends).
                for (const SegmentSummary &seg : m_segments) {
                    if (seg.start <= 0) {
                        continue;
                    }
                    const double startFrac =
                        std::clamp(static_cast<double>(seg.start) / static_cast<double>(total),
                                   0.0, 1.0);
                    const int x =
                        std::clamp(inner.left() + static_cast<int>(std::llround(startFrac * w)),
                                   inner.left(), inner.right());
                    painter.setPen(QColor(0x7b, 0x6b, 0x65));
                    painter.drawLine(x, inner.top(), x, inner.bottom());
                    painter.setPen(QColor(0xaf, 0xa5, 0xa2));
                    painter.drawPoint(x, inner.top());
                    painter.drawPoint(x, inner.bottom());
                }
            } else if (m_downloaded > 0) {
                const double endFrac =
                    std::clamp(static_cast<double>(m_downloaded) / static_cast<double>(total),
                               0.0, 1.0);
                const int fillW = static_cast<int>(std::ceil(endFrac * w));
                if (fillW > 0) {
                    painter.fillRect(QRect(inner.left(), inner.top(), fillW, inner.height()),
                                     fillGrad);
                }
            }
        }

        // Outer 1px border (#7b6b65).
        painter.setPen(QColor(0x7b, 0x6b, 0x65));
        painter.drawRect(outer.adjusted(0, 0, -1, -1));
    }

private:
    std::optional<qint64> m_total;
    qint64 m_downloaded = 0;
    QVector<SegmentSummary> m_segments;
};

namespace {

// Subtract any OS window frame when targeting outer dimensions; Qt's frameGeometry() omits the
// invisible Windows resize border reported by GetWindowRect, so measure natively where needed.
// The baseline default is 548x412 client area, with 14 px width and 8 px height added so the
// resizable window opens with breathing room. These are client sizes, which is what QWidget::resize
// uses.
constexpr int kWindowWidth = 562;
constexpr int kExpandedHeight = 420;
constexpr int kCollapsedHeight = 230;

QLabel *metricLabel(const QString &text, QWidget *parent)
{
    auto *label = new QLabel(text, parent);
    label->setSizePolicy(QSizePolicy::Fixed, QSizePolicy::Fixed);
    UiMetrics::pinHeight(label, 17);
    UiMetrics::pinPointSize(label, 8.0);
    return label;
}

QLabel *metricValue(QWidget *parent)
{
    auto *label = new QLabel(parent);
    label->setSizePolicy(QSizePolicy::Expanding, QSizePolicy::Fixed);
    UiMetrics::pinHeight(label, 17);
    UiMetrics::pinPointSize(label, 8.0);
    label->setTextInteractionFlags(Qt::TextSelectableByMouse);
    return label;
}

} // namespace

DownloadWindow::DownloadWindow(HostClient *client, const JobSummary &job,
                               const QString &baseDownloadDir, QWidget *parent)
    : QWidget(parent)
    , m_client(client)
    , m_job(job)
    , m_baseDownloadDir(baseDownloadDir)
{
    // Top-level window (no parent) so Windows gives each download window its own taskbar button.
    // The progress window is resizable and can be maximized.
    setWindowFlags(Qt::Window | Qt::WindowTitleHint | Qt::WindowSystemMenuHint
                   | Qt::WindowMinimizeButtonHint | Qt::WindowMaximizeButtonHint
                   | Qt::WindowCloseButtonHint);
    setAttribute(Qt::WA_DeleteOnClose);
    setWindowIcon(Icons::brandIcon());
    resize(kWindowWidth, kExpandedHeight);

    buildUi();
    setMinimumSize(480, 260);
    // On macOS the platform's larger control metrics decide the window, so the template size
    // is a floor rather than the answer.
    m_expandedWidth = UiMetrics::useNativeMetrics ? std::max(kWindowWidth, sizeHint().width())
                                                  : kWindowWidth;
    m_expandedHeight = UiMetrics::useNativeMetrics
        ? std::max(kExpandedHeight, sizeHint().height())
        : kExpandedHeight;
    if (UiMetrics::useNativeMetrics) {
        resize(m_expandedWidth, m_expandedHeight);
    }

    m_graphTimer = new QTimer(this);
    m_graphTimer->setInterval(1000);
    connect(m_graphTimer, &QTimer::timeout, this, &DownloadWindow::onGraphTick);
    m_speedClock.start();

    // This window carries its own taskbar button; this is the progress bar Windows paints across it.
    m_taskbar = new TaskbarProgress(this);

    refresh();
}

void DownloadWindow::buildUi()
{
    auto *root = new QVBoxLayout(this);
    root->setContentsMargins(12, 8, 12, 14);
    root->setSpacing(2);

    // --- Tab control at the top. The Download status page owns the seven metric rows; the other
    // tabs replace them.
    m_tabs = new QTabWidget(this);
    m_tabs->setObjectName(QStringLiteral("tabs"));

    auto *statusTab = new QWidget(m_tabs);
    auto *statusLayout = new QVBoxLayout(statusTab);
    statusLayout->setContentsMargins(8, 6, 8, 6);
    statusLayout->setSpacing(2);

    m_urlValue = metricValue(statusTab);
    m_urlValue->setObjectName(QStringLiteral("urlValue"));
    m_statusValue = metricValue(statusTab);
    m_statusValue->setObjectName(QStringLiteral("statusValue"));
    m_sizeValue = metricValue(statusTab);
    m_sizeValue->setObjectName(QStringLiteral("sizeValue"));
    m_downloadedValue = metricValue(statusTab);
    m_downloadedValue->setObjectName(QStringLiteral("downloadedValue"));
    m_rateValue = metricValue(statusTab);
    m_rateValue->setObjectName(QStringLiteral("rateValue"));
    m_timeLeftValue = metricValue(statusTab);
    m_timeLeftValue->setObjectName(QStringLiteral("timeLeftValue"));
    m_resumeValue = metricValue(statusTab);
    m_resumeValue->setObjectName(QStringLiteral("resumeValue"));

    // The URL spans its full row unlabelled; the remaining values start immediately after their
    // individual label instead of aligning in one column.
    statusLayout->addWidget(m_urlValue);

    const struct {
        const char *caption;
        QLabel *value;
        int labelWidth;
        QLabel **captionOut;
    } rows[] = {
        {"Status", m_statusValue, 70, nullptr},
        {"File size", m_sizeValue, 104, &m_sizeCaption},
        {"Downloaded", m_downloadedValue, 104, nullptr},
        {"Transfer rate", m_rateValue, 104, nullptr},
        {"Time left", m_timeLeftValue, 104, nullptr},
        {"Resume capability", m_resumeValue, 182, nullptr},
    };
    QColor muted = palette().color(QPalette::WindowText);
    muted.setAlpha(160);
    for (const auto &entry : rows) {
        auto *row = new QHBoxLayout;
        row->setContentsMargins(0, 0, 0, 0);
        row->setSpacing(0);
        auto *caption = metricLabel(tr(entry.caption), statusTab);
        if (entry.captionOut) {
            *entry.captionOut = caption;
            caption->setObjectName(QStringLiteral("sizeCaption"));
        }
        caption->setFixedWidth(entry.labelWidth);
        QPalette captionPalette = caption->palette();
        captionPalette.setColor(QPalette::WindowText, muted);
        caption->setPalette(captionPalette);
        row->addWidget(caption);
        row->addWidget(entry.value, 1);
        statusLayout->addLayout(row);
    }
    statusLayout->addStretch(1);

    m_tabs->addTab(statusTab, tr("Download status"));

    // Tab 2: Speed Limiter. Stay compact so the shared tab band leaves room for the
    // connection details instead of pushing them off the fixed window.
    auto *limitTab = new QWidget(m_tabs);
    auto *limitLayout = new QVBoxLayout(limitTab);
    limitLayout->setContentsMargins(6, 6, 6, 6);
    limitLayout->setSpacing(4);

    m_limitEnabled = new QCheckBox(tr("Use Speed Limiter"), limitTab);
    m_limitEnabled->setObjectName(QStringLiteral("limitEnabled"));
    limitLayout->addWidget(m_limitEnabled);

    auto *limitRow = new QHBoxLayout;
    limitRow->setSpacing(6);
    limitRow->addWidget(new QLabel(tr("Maximum download speed:"), limitTab));
    m_limitValue = new QSpinBox(limitTab);
    m_limitValue->setObjectName(QStringLiteral("limitValue"));
    m_limitValue->setRange(1, 1024 * 1024);
    m_limitValue->setValue(10);
    m_limitValue->setMaximumWidth(90);
    m_limitValue->setEnabled(false);
    limitRow->addWidget(m_limitValue);
    limitRow->addWidget(new QLabel(tr("KBytes/sec"), limitTab));
    m_applyLimit = new QPushButton(tr("Apply"), limitTab);
    m_applyLimit->setObjectName(QStringLiteral("limitApply"));
    m_applyLimit->setMaximumWidth(64);
    m_applyLimit->hide();
    limitRow->addWidget(m_applyLimit);
    limitRow->addStretch(1);
    limitLayout->addLayout(limitRow);

    auto *rateRow = new QHBoxLayout;
    rateRow->setSpacing(6);
    rateRow->addWidget(new QLabel(tr("Transfer rate:"), limitTab));
    m_limitRate = new QLabel(limitTab);
    rateRow->addWidget(m_limitRate, 1);
    limitLayout->addLayout(rateRow);

    m_limitRemember = new QCheckBox(
        tr("Remember Speed Limiter settings for this file\non download stop/resume"), limitTab);
    m_limitRemember->setChecked(true);
    limitLayout->addWidget(m_limitRemember);
    limitLayout->addStretch(1);

    m_tabs->addTab(limitTab, tr("Speed Limiter"));

    // Tab 3: Options on completion.
    auto *optionsTab = new QWidget(m_tabs);
    auto *optionsLayout = new QVBoxLayout(optionsTab);
    optionsLayout->setContentsMargins(6, 6, 6, 6);
    optionsLayout->setSpacing(4);

    m_showComplete = new QCheckBox(tr("Show download complete dialog"), optionsTab);
    m_showComplete->setChecked(true);
    optionsLayout->addWidget(m_showComplete);

    const char *powerOptions[] = {
        "Hang up modem when done",
        "Exit ADM when done",
        "Turn off computer when done",
        "Force processes to terminate",
    };
    for (const char *option : powerOptions) {
        auto *box = new QCheckBox(tr(option), optionsTab);
        box->setEnabled(false);
        box->setToolTip(tr("Not implemented yet."));
        optionsLayout->addWidget(box);
    }
    optionsLayout->addStretch(1);

    m_tabs->addTab(optionsTab, tr("Options on completion"));

    // Keep the tab band a fixed height: switching pages must not move the progress bar,
    // buttons or connection block up and down. Use the tallest page plus the tab strip.
    int pageHeight = 0;
    for (int i = 0; i < m_tabs->count(); ++i) {
        pageHeight = std::max(pageHeight, m_tabs->widget(i)->sizeHint().height());
    }
    const int tabBarHeight = std::max(24, m_tabs->tabBar()->sizeHint().height());
    m_tabs->setFixedHeight(std::max(80, pageHeight) + tabBarHeight + 2);
    root->addWidget(m_tabs);

    // --- Primary progress bar ---
    m_progress = new PrimaryProgressBar(this);
    root->addWidget(m_progress);

    // --- Action buttons ---
    auto *buttons = new QHBoxLayout;
    buttons->setSpacing(6);
    m_detailsButton = new QPushButton(tr("<< Hide details"), this);
    m_detailsButton->setMinimumWidth(140);
    UiMetrics::pinHeight(m_detailsButton, 23);
    buttons->addWidget(m_detailsButton);
    buttons->addStretch(1);
    m_pauseButton = new QPushButton(tr("Pause"), this);
    m_pauseButton->setMinimumWidth(84);
    UiMetrics::pinHeight(m_pauseButton, 23);
    buttons->addWidget(m_pauseButton);
    m_cancelButton = new QPushButton(tr("Cancel"), this);
    m_cancelButton->setMinimumWidth(75);
    UiMetrics::pinHeight(m_cancelButton, 23);
    buttons->addWidget(m_cancelButton);
    root->addLayout(buttons);

    // --- Details block, frame-level below the buttons ---
    m_details = new QWidget(this);
    m_details->setObjectName(QStringLiteral("detailsBlock"));
    auto *detailsLayout = new QVBoxLayout(m_details);
    detailsLayout->setContentsMargins(0, 0, 0, 0);
    detailsLayout->setSpacing(3);

    auto *connectionsCaption =
        new QLabel(tr("Start positions and download progress by connections"), m_details);
    UiMetrics::pinPointSize(connectionsCaption, 8.0);
    connectionsCaption->setAlignment(Qt::AlignCenter);
    detailsLayout->addWidget(connectionsCaption);

    // Single full-file multi-segment progress bar.
    m_segmentBar = new SegmentProgressBar(m_details);
    detailsLayout->addWidget(m_segmentBar);

    // 3-column per-connection status table (N., Downloaded, Info).
    m_connectionsTable = new QTreeWidget(m_details);
    m_connectionsTable->setObjectName(QStringLiteral("connectionsTable"));
    m_connectionsTable->setColumnCount(3);
    m_connectionsTable->setHeaderLabels({tr("N."), tr("Downloaded"), tr("Info")});
    m_connectionsTable->setRootIsDecorated(false);
    m_connectionsTable->setItemsExpandable(false);
    m_connectionsTable->setUniformRowHeights(true);
    m_connectionsTable->setSelectionMode(QAbstractItemView::NoSelection);
    m_connectionsTable->setFocusPolicy(Qt::NoFocus);
    // The table keeps the template's small type on Windows; macOS uses its own system size.
    QFont tableFont = m_connectionsTable->font();
    if (!UiMetrics::useNativeMetrics) {
        tableFont.setPointSizeF(8.0);
    }
    m_connectionsTable->setFont(tableFont);
    m_connectionsTable->header()->setFont(tableFont);
    m_connectionsTable->header()->setStretchLastSection(true);
    m_connectionsTable->header()->setSectionResizeMode(0, QHeaderView::Interactive);
    m_connectionsTable->header()->setSectionResizeMode(1, QHeaderView::Interactive);
    m_connectionsTable->header()->setSectionResizeMode(2, QHeaderView::Stretch);
    m_connectionsTable->setColumnWidth(0, 36);
    m_connectionsTable->setColumnWidth(1, 110);

    // Rolling chart beside the connection table. The widget owns its border, grid, speed line
    // and the rate text, so there is no separate caption block to fall out of step with the
    // palette (owner request, 2026-10-22).
    m_graph = new SpeedGraphWidget(m_details);
    m_graph->setFixedWidth(158);

    auto *detailsRow = new QHBoxLayout;
    detailsRow->setContentsMargins(0, 0, 0, 0);
    detailsRow->setSpacing(6);
    detailsRow->addWidget(m_connectionsTable, 1);
    detailsRow->addWidget(m_graph, 0);
    detailsLayout->addLayout(detailsRow, 1);
    root->addWidget(m_details, 1);

    connect(m_detailsButton, &QPushButton::clicked, this, &DownloadWindow::toggleDetails);
    connect(m_pauseButton, &QPushButton::clicked, this, &DownloadWindow::togglePause);
    connect(m_cancelButton, &QPushButton::clicked, this, &DownloadWindow::cancelDownload);
    connect(m_limitEnabled, &QCheckBox::toggled, this, &DownloadWindow::onLimitToggled);
    connect(m_limitValue, &QSpinBox::valueChanged, this,
            &DownloadWindow::onLimitValueChanged);
    connect(m_applyLimit, &QPushButton::clicked, this, &DownloadWindow::applySpeedLimit);
}
void DownloadWindow::setJob(const JobSummary &job)
{
    if (job.id != m_job.id) {
        return;
    }
    m_job = job;
    refresh();
}

void DownloadWindow::setNameQuestionHandled(bool handled)
{
    m_nameQuestionHandled = handled;
}

bool DownloadWindow::showCompleteDialog() const
{
    return m_showComplete && m_showComplete->isChecked();
}

void DownloadWindow::refresh()
{
    refreshTitle();
    refreshMetrics();
    refreshConnections();
    refreshButtons();
    refreshSpeedLimiter();
    m_taskbar->apply(TaskbarProgress::valueFor(m_job));
    maybeAskLateName();

    if (m_job.isRunning()) {
        if (!m_graphTimer->isActive()) {
            m_graphTimer->start();
            m_speedAverage.reset(m_job.speed, m_speedClock.elapsed());
        } else {
            // The text can change several times inside one graph interval. Feed every value so
            // the tick can plot the interval's mean rather than the value at the tick (ADR-0117).
            m_speedAverage.observe(m_job.speed, m_speedClock.elapsed());
        }
    } else {
        // Pausing freezes the graph: the timer stops and the waveform stays put.
        m_graphTimer->stop();
        m_speedAverage.reset(0, m_speedClock.elapsed());
    }
}

void DownloadWindow::refreshTitle()
{
    if (m_job.fileName.isEmpty()) {
        setWindowTitle(m_job.state == QStringLiteral("Probing") ? tr("Connecting...")
                                                                : tr("Downloading"));
        return;
    }
    const double percent = m_job.progressFraction() * 100.0;
    setWindowTitle(QStringLiteral("%1% of %2")
                       .arg(QString::number(percent, 'f', 2), m_job.fileName));
}

QString DownloadWindow::displayedRate() const
{
    QString rate = Format::speed(m_job.speed);
    // Append "(Limited)" to the rate field while the limiter is active. The figure stays the
    // measured rate; Anchor does not lower it to the cap (ADR-0118).
    if (!rate.isEmpty() && m_job.speedLimit && *m_job.speedLimit > 0) {
        rate += tr(" (Limited)");
    }
    return rate;
}

void DownloadWindow::refreshMetrics()
{
    m_urlValue->setText(m_job.url);
    m_statusValue->setText(m_job.dialogStatusText());
    // Show the readable size only, or Duration (+ estimated size) for HLS streams before the
    // final byte size is known, then the percentage beside Downloaded.
    if (!m_job.total && m_job.durationSecs && *m_job.durationSecs > 0.0) {
        if (m_sizeCaption) {
            m_sizeCaption->setText(tr("Duration"));
        }
        m_sizeValue->setText(
            Format::durationWithEstimatedSize(*m_job.durationSecs, m_job.estimatedTotal));
    } else {
        if (m_sizeCaption) {
            m_sizeCaption->setText(tr("File size"));
        }
        m_sizeValue->setText(Format::sizeOrUnknown(m_job.total));
    }
    m_downloadedValue->setText(
        QStringLiteral("%1 (%2 %)")
            .arg(Format::size(m_job.downloaded),
                 QString::number(m_job.progressFraction() * 100.0, 'f', 2)));

    if (m_job.isRunning()) {
        const QString rate = displayedRate();
        const QString timeLeft =
            Format::etaFor(m_job.downloaded, m_job.etaTargetBytes(), m_job.speed);
        if (!rate.isEmpty()) {
            m_lastRate = rate;
        }
        if (timeLeft != QStringLiteral("(unknown)")) {
            m_lastTimeLeft = timeLeft;
        }
        m_rateValue->setText(rate);
        m_timeLeftValue->setText(timeLeft);
    } else {
        // Pausing freezes the last live rate and ETA values rather than blanking them.
        m_rateValue->setText(m_lastRate);
        m_timeLeftValue->setText(m_lastTimeLeft.isEmpty() ? QStringLiteral("(unknown)")
                                                          : m_lastTimeLeft);
    }
    m_resumeValue->setText(m_job.resumeCapabilityText());

    m_progress->setProgress(m_job.progressFraction());
}

void DownloadWindow::refreshConnections()
{
    m_segmentBar->setProgress(m_job.etaTargetBytes(), m_job.downloaded, m_job.segments);

    QVector<ConnectionSummary> rows = m_job.connections;
    if (rows.isEmpty() && !m_job.segments.isEmpty()) {
        // Fallback for an older host that only sends `segments`.
        rows.reserve(m_job.segments.size());
        for (int i = 0; i < m_job.segments.size(); ++i) {
            const SegmentSummary &seg = m_job.segments.at(i);
            ConnectionSummary conn;
            conn.id = i + 1;
            conn.downloaded = seg.done;
            if (seg.isComplete()) {
                conn.status = QStringLiteral("Completed.");
            } else if (seg.isActive()) {
                conn.status = QStringLiteral("Receiving data...");
            } else {
                conn.status = QStringLiteral("Disconnect.");
            }
            rows.append(conn);
        }
    }

    while (m_connectionsTable->topLevelItemCount() > rows.size()) {
        delete m_connectionsTable->takeTopLevelItem(m_connectionsTable->topLevelItemCount() - 1);
    }
    while (m_connectionsTable->topLevelItemCount() < rows.size()) {
        auto *item = new QTreeWidgetItem(m_connectionsTable);
        item->setTextAlignment(0, Qt::AlignLeft | Qt::AlignVCenter);
        item->setTextAlignment(1, Qt::AlignRight | Qt::AlignVCenter);
        item->setTextAlignment(2, Qt::AlignLeft | Qt::AlignVCenter);
    }

    for (int i = 0; i < rows.size(); ++i) {
        const ConnectionSummary &conn = rows.at(i);
        QTreeWidgetItem *item = m_connectionsTable->topLevelItem(i);
        // Format single-digit indices 1..8 with a leading space and 9+ unpadded.
        const QString numText = conn.id < 9
            ? QStringLiteral(" %1").arg(conn.id)
            : QString::number(conn.id);
        item->setText(0, numText);
        item->setText(1, Format::size(conn.downloaded));
        item->setText(2, conn.status);
    }

    m_graph->setCurrent(m_job.speed);
}

void DownloadWindow::refreshButtons()
{
    if (canPause()) {
        m_pauseButton->setText(tr("Pause"));
        m_pauseButton->setEnabled(true);
    } else if (canResume()) {
        m_pauseButton->setText(tr("Resume"));
        m_pauseButton->setEnabled(true);
    } else {
        m_pauseButton->setText(tr("Resume"));
        m_pauseButton->setEnabled(false);
    }
}

void DownloadWindow::refreshSpeedLimiter()
{
    const bool editing =
        m_limitEnabled->hasFocus() || m_limitValue->hasFocus();
    if (!editing && !m_limitEnabled->isChecked() && m_job.speedLimit
        && *m_job.speedLimit > 0) {
        m_limitApplying = true;
        m_limitEnabled->setChecked(true);
        m_limitValue->setValue(
            static_cast<int>(std::max<qint64>(1, *m_job.speedLimit / 1024)));
        // Restoring the tick programmatically suppresses the normal toggle handler, so the
        // number field must be enabled here as well; otherwise a reopened download shows a
        // checked limiter with a greyed-out value until the user toggles it twice.
        m_limitValue->setEnabled(true);
        m_appliedLimit = *m_job.speedLimit;
        m_limitApplying = false;
        updateLimitApplyButton();
    }
    m_limitRate->setText(m_job.isRunning() ? displayedRate() : QString());
}

void DownloadWindow::maybeAskLateName()
{
    if (!isVisible() || m_nameQuestionHandled || m_nameQuestionOpen || !m_client) {
        return;
    }
    if (!AddFlow::serverNameDiffers(m_job.fileName, m_job.serverFileName)) {
        return;
    }
    // The transfer is over (or has already failed): the name it will publish is settled.
    if (m_job.isFinished() || m_job.state == QStringLiteral("Failed")
        || m_job.sourceResult() || m_job.state == QStringLiteral("NeedsRestart")) {
        return;
    }

    const QString chosen = m_job.fileName;
    const QString server = m_job.serverFileName;
    m_nameQuestionOpen = true;

    QMessageBox box(QMessageBox::Question, tr("Download"),
                    tr("The name to save the file was \"%1\", but the server sent the following "
                       "name \"%2\". Would you like to save the file with the file name that was "
                       "received from the server?")
                        .arg(chosen, server),
                    QMessageBox::Yes | QMessageBox::No, this);
    box.setDefaultButton(QMessageBox::Yes);
    const int answer = box.exec();
    m_nameQuestionOpen = false;
    m_nameQuestionHandled = true;
    emit lateNameAnswered(m_job.id, server);

    if (answer != QMessageBox::Yes) {
        return;
    }

    // Yes takes the category the server's extension implies under the add dialog's root. A
    // folder the user picked by hand is kept: only the name is in question there.
    QString dest = m_job.destDir;
    const QString base = QDir::cleanPath(m_baseDownloadDir);
    const QString current = QDir::cleanPath(m_job.destDir);
    if (!base.isEmpty()
        && (current.compare(base, Qt::CaseInsensitive) == 0
            || QFileInfo(current).path().compare(base, Qt::CaseInsensitive) == 0)) {
        dest = AddFlow::categoryDir(base, AddFlow::categoryForFileName(server));
    }

    qInfo().noquote() << "late server name adopted:" << server << "in"
                      << QDir::toNativeSeparators(dest) << "for job" << m_job.id;
    // The bytes stay in the part file; adopt changes the final name and folder. It runs
    // alongside the transfer, so it must not resume a job the user had paused.
    const bool paused = !m_job.isRunning();
    QPointer<DownloadWindow> self(this);
    m_client->adoptJob(m_job.id, dest, server, paused,
                       [self, server](const QString &, const QString &error) {
                           if (!self || error.isEmpty()) {
                               return;
                           }
                           QMessageBox::warning(
                               self, tr("Download"),
                               tr("The server's name \"%1\" could not be applied: %2")
                                   .arg(server, error));
                       });
}

void DownloadWindow::onLimitToggled(bool enabled)
{
    if (m_limitApplying) {
        return;
    }
    m_limitValue->setEnabled(enabled);
    if (!enabled) {
        // Unticking removes the limit; there is nothing left to apply.
        m_appliedLimit = 0;
        if (m_client && !m_job.id.isEmpty()) {
            m_client->setJobSpeedLimit(m_job.id, 0);
        }
    }
    updateLimitApplyButton();
}

void DownloadWindow::onLimitValueChanged(int kilobytes)
{
    Q_UNUSED(kilobytes);
    if (m_limitApplying) {
        return;
    }
    // Editing alone applies nothing: the field can be typed in freely, and the button says when
    // the number on screen is not the number the job is using.
    updateLimitApplyButton();
}

void DownloadWindow::updateLimitApplyButton()
{
    if (!m_applyLimit) {
        return;
    }
    const qint64 chosen = m_limitEnabled->isChecked()
        ? static_cast<qint64>(m_limitValue->value()) * 1024
        : 0;
    m_applyLimit->setVisible(m_limitEnabled->isChecked() && chosen != m_appliedLimit);
}

void DownloadWindow::applySpeedLimit()
{
    if (!m_client || m_job.id.isEmpty() || !m_limitEnabled->isChecked()) {
        return;
    }
    const qint64 bytes = static_cast<qint64>(m_limitValue->value()) * 1024;
    m_appliedLimit = bytes;
    m_client->setJobSpeedLimit(m_job.id, bytes);
    updateLimitApplyButton();
}

void DownloadWindow::toggleDetails()
{
    setExpanded(!m_expanded);
}

void DownloadWindow::setExpanded(bool expanded)
{
    if (m_expanded == expanded) {
        return;
    }
    m_expanded = expanded;
    m_details->setVisible(expanded);
    m_detailsButton->setText(expanded ? tr("<< Hide details") : tr("Show details >>"));
    layout()->invalidate();
    layout()->activate();
    applyOuterSize();
}

void DownloadWindow::applyOuterSize()
{
    if (m_expanded) {
        // Restore the client size the user had before collapsing; keep a wider collapsed
        // resize. These are client sizes, so no title-bar subtraction is involved.
        resize(std::max(width(), m_expandedWidth), m_expandedHeight);
    } else {
        // Remember the expanded size, then collapse to the tab/metric/button band. Because the
        // tabs stay visible, keep at least 260 px height.
        m_expandedWidth = width();
        m_expandedHeight = height();
        layout()->activate();
        const int minimumHeight = layout()->minimumSize().height();
        resize(width(), std::max({260, kCollapsedHeight, minimumHeight}));
    }
}

bool DownloadWindow::canPause() const
{
    return m_job.state == QStringLiteral("Downloading")
        || m_job.state == QStringLiteral("Probing")
        || m_job.state == QStringLiteral("Queued")
        || m_job.state == QStringLiteral("Pausing");
}

bool DownloadWindow::canResume() const
{
    return m_job.state == QStringLiteral("Paused")
        || m_job.state == QStringLiteral("Failed") || m_job.sourceResult();
}

void DownloadWindow::togglePause()
{
    if (!m_client) {
        return;
    }
    if (canPause()) {
        if (!m_limitRemember->isChecked()) {
            // Not remembering the limiter means it does not survive a stop.
            m_client->setJobSpeedLimit(m_job.id, 0);
        }
        m_client->pauseJob(m_job.id);
    } else if (canResume()) {
        m_client->resumeJob(m_job.id);
    }
}

void DownloadWindow::cancelDownload()
{
    close();
}

void DownloadWindow::showEvent(QShowEvent *event)
{
    QWidget::showEvent(event);
    // The constructor's first refresh runs before the taskbar button exists; paint the current
    // value now that Windows has one to paint on.
    m_taskbar->apply(TaskbarProgress::valueFor(m_job));
    // A window reopened for a job whose late name is still unanswered asks once it is on screen,
    // not in the constructor before the user can see what the question is about. Deferred so the
    // window is fully painted before the modal box opens.
    QTimer::singleShot(0, this, &DownloadWindow::maybeAskLateName);
}

void DownloadWindow::closeEvent(QCloseEvent *event)
{
    // Cancel and X are the same: pause a running job (non-destructively) and close. A
    // completed or already-stopped job is just closed.
    if (m_client && canPause()) {
        if (!m_limitRemember->isChecked()) {
            m_client->setJobSpeedLimit(m_job.id, 0);
        }
        m_client->pauseJob(m_job.id);
    }
    // The button goes away with the window; clearing first avoids a stale strip if the close is
    // deferred or the window is reopened for the same job.
    m_taskbar->clear();
    emit closing(m_job.id);
    QWidget::closeEvent(event);
}

void DownloadWindow::onGraphTick()
{
    if (!m_job.isRunning()) {
        return;
    }
    // The plotted point is the mean of the rate text over this tick's interval, not the value
    // that happened to be on screen at the tick. The log records the same figure, with the byte
    // counts and connection count behind it (ADR-0034, ADR-0117).
    const qint64 plotted = m_speedAverage.take(m_speedClock.elapsed());
    int connections = 0;
    for (const SegmentSummary &segment : m_job.segments) {
        if (segment.isActive()) {
            ++connections;
        }
    }
    Log::sampleSpeed(m_job.id, plotted, m_job.downloaded, m_job.total.value_or(0), connections);

    m_history.append(plotted);
    while (m_history.size() > 30) {
        m_history.removeFirst();
    }
    m_graph->setSamples(m_history);
}
