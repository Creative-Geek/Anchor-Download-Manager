#pragma once

#include "JobSummary.h"

#include <QAbstractTableModel>
#include <QElapsedTimer>
#include <QHash>
#include <QVector>

/// Read-only table model for the main window's download list.
///
/// The sidebar filter is a string key: `all`, `unfinished`, `finished`, or `cat:<name>`.
class JobTableModel : public QAbstractTableModel {
    Q_OBJECT
public:
    enum Column {
        FileName = 0,
        Size,
        Status,
        TimeLeft,
        TransferRate,
        LastTry,
        Description,
        ColumnCount
    };

    explicit JobTableModel(QObject *parent = nullptr);

    int rowCount(const QModelIndex &parent = QModelIndex()) const override;
    int columnCount(const QModelIndex &parent = QModelIndex()) const override;
    QVariant data(const QModelIndex &index, int role = Qt::DisplayRole) const override;
    QVariant headerData(int section, Qt::Orientation orientation,
                        int role = Qt::DisplayRole) const override;
    void sort(int column, Qt::SortOrder order = Qt::AscendingOrder) override;

    void setJobs(const QVector<JobSummary> &jobs);
    void setFilter(const QString &filter);
    /// Re-ask for the file-type decoration after a palette change.
    void refreshIcons();

    const JobSummary *jobAt(int row) const;
    /// Every job the host listed, regardless of the sidebar filter (ADR-0020's completed-row
    /// lookup).
    const QVector<JobSummary> &allJobs() const { return m_all; }
    QString filter() const { return m_filter; }
    int totalJobCount() const { return m_all.size(); }
    int sortColumn() const { return m_sortColumn; }
    Qt::SortOrder sortOrder() const { return m_sortOrder; }

private:
    void rebuild();
    QVector<JobSummary> filtered(const QVector<JobSummary> &jobs) const;
    void sortJobs(QVector<JobSummary> &jobs) const;
    bool matches(const JobSummary &job) const;

    QVector<JobSummary> m_all;
    QVector<JobSummary> m_visible;
    QString m_filter = QStringLiteral("all");
    int m_sortColumn = LastTry;
    Qt::SortOrder m_sortOrder = Qt::DescendingOrder;
    /// Client-side rate derivation: the host sends speed 0, so the model measures bytes-per-second
    /// from `downloaded` deltas between frames.
    QHash<QString, qint64> m_lastSampleMs;
    /// Last live `Time left` per job, kept so a paused row can freeze at its final figure
    /// while the derived rate has already dropped to zero.
    QHash<QString, QString> m_lastTimeLeft;
    QElapsedTimer m_clock;
};
