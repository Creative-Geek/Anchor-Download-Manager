#pragma once

#include <QVector>
#include <QWidget>

/// The rolling transfer-rate chart beside the download dialog's connection table.
///
/// Windows' copy dialog is the visual model: a plain bordered chart, a faint grid, a thin
/// current-speed line and the rate printed inside the plot, all in the accent colour. The
/// history is the last 30 one-second interval means, drawn as a single emerald line that scrolls
/// left; there is deliberately no filled "completed" area behind it. The widget owns its own
/// labels and colours, so it follows the dark or light palette without a separate caption row.
/// Freezing is the caller's job: it stops feeding samples while the download is paused.
class SpeedGraphWidget : public QWidget {
    Q_OBJECT
public:
    explicit SpeedGraphWidget(QWidget *parent = nullptr);

    void setSamples(const QVector<qint64> &samples);
    void setCurrent(qint64 bytesPerSecond);

    QSize sizeHint() const override;
    QSize minimumSizeHint() const override;

protected:
    void paintEvent(QPaintEvent *event) override;

private:
    qint64 peak() const;
    qint64 axisMaximum() const;

    QVector<qint64> m_samples;
    qint64 m_current = 0;
};
