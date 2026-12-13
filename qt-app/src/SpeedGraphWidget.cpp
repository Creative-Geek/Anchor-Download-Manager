#include "SpeedGraphWidget.h"

#include "Format.h"

#include <QFontMetrics>
#include <QLinearGradient>
#include <QPainter>
#include <QPainterPath>
#include <QPaintEvent>

#include <algorithm>
#include <cmath>

namespace {

constexpr int kSamples = 30;

} // namespace

SpeedGraphWidget::SpeedGraphWidget(QWidget *parent)
    : QWidget(parent)
{
    setMinimumHeight(72);
    setSizePolicy(QSizePolicy::Expanding, QSizePolicy::Expanding);
}

void SpeedGraphWidget::setSamples(const QVector<qint64> &samples)
{
    m_samples = samples;
    if (m_samples.size() > kSamples) {
        m_samples = m_samples.mid(m_samples.size() - kSamples);
    }
    update();
}

void SpeedGraphWidget::setCurrent(qint64 bytesPerSecond)
{
    m_current = bytesPerSecond;
    update();
}

qint64 SpeedGraphWidget::peak() const
{
    // Once the rolling window has a sample, the plot's scale and the current line follow that
    // sample rather than the live rate, so a jump in the live rate cannot make the grey line
    // move while the chart is still a tick behind.
    if (m_samples.isEmpty()) {
        return std::max<qint64>(0, m_current);
    }
    qint64 value = 0;
    for (const qint64 sample : m_samples) {
        value = std::max(value, sample);
    }
    return value;
}

QSize SpeedGraphWidget::sizeHint() const
{
    return QSize(158, 112);
}

QSize SpeedGraphWidget::minimumSizeHint() const
{
    return QSize(120, 72);
}

qint64 SpeedGraphWidget::axisMaximum() const
{
    const qint64 value = peak();
    if (value <= 0) {
        return 1;
    }
    // Enough headroom above the highest sample for the speed label to sit above the line even
    // when the newest sample is the peak. The printed speed carries the real value.
    return std::max<qint64>(1, static_cast<qint64>(std::ceil(value * 1.3)));
}

void SpeedGraphWidget::paintEvent(QPaintEvent *event)
{
    Q_UNUSED(event);
    QPainter painter(this);
    painter.setRenderHint(QPainter::Antialiasing, true);

    const QColor text = palette().color(QPalette::WindowText);
    const QColor base = palette().color(QPalette::Base);
    const QColor accent = palette().highlight().color();
    const bool dark = base.lightness() < 128;

    painter.fillRect(rect(), base);

    const QRectF area = QRectF(rect()).adjusted(1.0, 1.0, -1.0, -1.0);
    if (area.width() <= 2.0 || area.height() <= 2.0) {
        return;
    }

    // A plain graph-paper grid, like the Windows copy dialog: six columns, four rows. The colour
    // is derived from the theme's text, so it is faint in both dark and light palettes instead
    // of staying white on a white background.
    QColor grid = text;
    grid.setAlpha(30);
    painter.setPen(QPen(grid, 1.0));
    for (int column = 1; column < 6; ++column) {
        const double x = area.left() + area.width() * static_cast<double>(column) / 6.0;
        painter.drawLine(QPointF(x, area.top()), QPointF(x, area.bottom()));
    }
    for (int row = 1; row < 4; ++row) {
        const double y = area.top() + area.height() * static_cast<double>(row) / 4.0;
        painter.drawLine(QPointF(area.left(), y), QPointF(area.right(), y));
    }

    const qint64 maximum = axisMaximum();
    const qint64 shownSpeed = m_samples.isEmpty() ? m_current : m_samples.last();
    const double usable = std::max(1.0, area.height() - 1.0);
    const double shownRatio = maximum > 0
        ? std::clamp(static_cast<double>(shownSpeed) / static_cast<double>(maximum), 0.0, 1.0)
        : 0.0;
    const double currentY = area.bottom() - shownRatio * usable;

    // The rolling history, with the same filled green area as the Windows speed graph. This is
    // the area under the speed line, not the pale “completed” slab that fills the copy dialog.
    if (!m_samples.isEmpty()) {
        const double stepX = m_samples.size() > 1
            ? area.width() / static_cast<double>(kSamples - 1)
            : 0.0;
        const int offset = kSamples - m_samples.size();
        const double firstX = area.left() + offset * stepX;

        QPainterPath line;
        QPointF newest(area.right(), currentY);
        for (int i = 0; i < m_samples.size(); ++i) {
            const double x = area.left() + (offset + i) * stepX;
            const double ratio = std::clamp(
                static_cast<double>(m_samples.at(i)) / static_cast<double>(maximum), 0.0, 1.0);
            const double y = area.bottom() - ratio * usable;
            if (i == 0) {
                line.moveTo(x, y);
            } else {
                line.lineTo(x, y);
            }
            newest = QPointF(x, y);
        }

        if (m_samples.size() > 1) {
            QPainterPath fill = line;
            fill.lineTo(newest.x(), area.bottom());
            fill.lineTo(firstX, area.bottom());
            fill.closeSubpath();

            QLinearGradient gradient(0.0, area.top(), 0.0, area.bottom());
            QColor top = accent;
            QColor bottom = accent;
            top.setAlpha(dark ? 115 : 95);
            bottom.setAlpha(dark ? 70 : 55);
            gradient.setColorAt(0.0, top);
            gradient.setColorAt(1.0, bottom);
            painter.fillPath(fill, gradient);
        }

        QColor lineColor = dark ? accent.lighter(125) : accent.darker(110);
        painter.setPen(QPen(lineColor, 2.0, Qt::SolidLine, Qt::RoundCap, Qt::RoundJoin));
        painter.drawPath(line);
        painter.setPen(Qt::NoPen);
        painter.setBrush(lineColor);
        painter.drawEllipse(newest, 2.4, 2.4);
    }

    // The current-speed line, the horizontal line in Windows' chart. It uses the same newest
    // sample as the chart, so the two cannot disagree for a tick.
    QColor currentPen = text;
    currentPen.setAlpha(120);
    painter.setPen(QPen(currentPen, 1.0));
    painter.drawLine(QPointF(area.left(), currentY), QPointF(area.right(), currentY));

    // The rate rides just above that line, right-aligned, as in the Windows dialog. It moves
    // with the line because both read the same sample.
    QFont font = painter.font();
    font.setPointSizeF(8.0);
    painter.setFont(font);
    const QFontMetrics metrics(font);
    const QString speedText = tr("Speed: %1").arg(
        shownSpeed > 0 ? Format::speed(shownSpeed) : QStringLiteral("0 B/sec"));
    const int textWidth = metrics.horizontalAdvance(speedText);
    const int textHeight = metrics.height();
    double textTop = currentY - textHeight - 2.0;
    if (textTop < area.top() + 1.0) {
        textTop = area.top() + 1.0;
    }
    const QRectF textRect(area.right() - textWidth - 4.0, textTop,
                          textWidth + 2.0, textHeight);
    painter.setPen(text);
    painter.drawText(textRect, Qt::AlignRight | Qt::AlignVCenter, speedText);

    QColor border = text;
    border.setAlpha(65);
    painter.setPen(QPen(border, 1.0));
    painter.setBrush(Qt::NoBrush);
    painter.drawRect(area);
}
