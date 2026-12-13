#pragma once

#include "JobSummary.h"

#include <QDialog>

class QCheckBox;

/// Completion dialog ("Download complete").
///
/// The main window shows it when a job reaches `Completed`, unless the download window's
/// "Show download complete dialog" option is off or the "Don't show this dialog again"
/// suppression is set. Icon, summary, URL, path, and Open / Open with... (Windows only) /
/// Open folder / Close; the file is left intact whatever the buttons do.
class DownloadCompleteDialog : public QDialog {
    Q_OBJECT
public:
    DownloadCompleteDialog(const JobSummary &job, QWidget *parent = nullptr);

    /// True once "Don't show this dialog again" is checked; the caller persists it.
    bool suppressFutureDialogs() const;

private slots:
    void openFile();
    void openWith();
    void openFolder();

private:
    QString filePath() const;

    JobSummary m_job;
    QCheckBox *m_suppress = nullptr;
};
