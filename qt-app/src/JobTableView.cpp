#include "JobTableView.h"

#include <QHeaderView>
#include <QItemSelection>
#include <QItemSelectionModel>
#include <QMouseEvent>
#include <QPainter>
#include <QPaintEvent>
#include <QPalette>
#include <QPen>
#include <QRect>
#include <QRubberBand>

#include <algorithm>

JobTableView::JobTableView(QWidget *parent)
    : QTableView(parent)
{
}

void JobTableView::paintEvent(QPaintEvent *event)
{
    QTableView::paintEvent(event);

    // Draw a spreadsheet-style grid over the whole list, including blank rows below the last
    // download. QTableView only paints cells that exist, so the
    // empty area is filled here using the same row and column boundaries.
    QPainter painter(viewport());
    QColor gridColor = palette().color(QPalette::Text);
    gridColor.setAlpha(palette().color(QPalette::Window).lightness() < 128 ? 42 : 30);
    painter.setPen(QPen(gridColor, 1));

    const int rowStep = verticalHeader()->defaultSectionSize();
    if (rowStep > 0) {
        for (int y = 0; y < viewport()->height(); y += rowStep) {
            painter.drawLine(0, y, viewport()->width(), y);
        }
    }

    QHeaderView *header = horizontalHeader();
    for (int column = 0; column < header->count(); ++column) {
        if (header->isSectionHidden(column)) {
            continue;
        }
        const int x = header->sectionViewportPosition(column) + header->sectionSize(column);
        if (x > 0 && x <= viewport()->width()) {
            painter.drawLine(x - 1, 0, x - 1, viewport()->height());
        }
    }

}

void JobTableView::mousePressEvent(QMouseEvent *event)
{
    if (event->button() == Qt::LeftButton && !indexAt(event->pos()).isValid()) {
        m_selecting = true;
        m_origin = event->pos();

        if (!m_rubberBand) {
            m_rubberBand = new QRubberBand(QRubberBand::Rectangle, viewport());
        }
        m_rubberBand->setGeometry(QRect(m_origin, QSize()));
        m_rubberBand->show();
        viewport()->grabMouse();

        // A press in empty space starts a fresh selection.
        if (selectionModel()) {
            selectionModel()->clearSelection();
        }
        setCurrentIndex(QModelIndex());
        event->accept();
        return;
    }

    QTableView::mousePressEvent(event);
}

void JobTableView::mouseMoveEvent(QMouseEvent *event)
{
    if (!m_selecting) {
        QTableView::mouseMoveEvent(event);
        return;
    }

    const QRect rect = QRect(m_origin, event->pos()).normalized();
    if (m_rubberBand) {
        m_rubberBand->setGeometry(rect);
    }
    selectRowsIn(rect);
    event->accept();
}

void JobTableView::mouseReleaseEvent(QMouseEvent *event)
{
    if (m_selecting && event->button() == Qt::LeftButton) {
        m_selecting = false;
        if (m_rubberBand) {
            m_rubberBand->hide();
        }
        viewport()->releaseMouse();
        selectRowsIn(QRect(m_origin, event->pos()).normalized());
        event->accept();
        return;
    }

    QTableView::mouseReleaseEvent(event);
}

void JobTableView::selectRowsIn(const QRect &rect)
{
    if (!model() || !selectionModel() || model()->rowCount() == 0) {
        return;
    }

    const int lastRow = model()->rowCount() - 1;
    const int rowAreaTop = rowViewportPosition(0);
    const int rowAreaBottom = rowViewportPosition(lastRow) + rowHeight(lastRow);
    const QRect rowArea(0, rowAreaTop, viewport()->width(), rowAreaBottom - rowAreaTop);
    const QRect hit = rect.intersected(rowArea);
    if (hit.isEmpty()) {
        return;
    }

    int top = rowAt(hit.top());
    int bottom = rowAt(hit.bottom());
    if (top < 0) {
        top = 0;
    }
    if (bottom < 0) {
        bottom = lastRow;
    }
    if (top > bottom) {
        std::swap(top, bottom);
    }

    const QItemSelection selection(
        model()->index(top, 0),
        model()->index(bottom, model()->columnCount() - 1));
    selectionModel()->select(
        selection, QItemSelectionModel::ClearAndSelect | QItemSelectionModel::Rows);
}
