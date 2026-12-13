#pragma once

#include <QPoint>
#include <QTableView>

class QMouseEvent;
class QPaintEvent;
class QRect;
class QRubberBand;

/// QTableView with an explicit marquee for drags that start in the blank area below the rows.
/// Qt's default empty-area rubber band did not start reliably with row selection, so the range is
/// selected here instead.
class JobTableView : public QTableView {
public:
    explicit JobTableView(QWidget *parent = nullptr);

protected:
    void paintEvent(QPaintEvent *event) override;
    void mousePressEvent(QMouseEvent *event) override;
    void mouseMoveEvent(QMouseEvent *event) override;
    void mouseReleaseEvent(QMouseEvent *event) override;

private:
    void selectRowsIn(const QRect &rect);

    QRubberBand *m_rubberBand = nullptr;
    QPoint m_origin;
    bool m_selecting = false;
};
