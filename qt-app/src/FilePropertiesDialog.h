#pragma once

#include "JobSummary.h"

#include <QDialog>
#include <QJsonObject>

class QLabel;
class QLineEdit;
class QPushButton;

/// File Properties dialog template.
///
/// Opens from a row's double-click, Enter/Space, or the `Properties` context-menu item, whatever
/// the row's state: a completed download and a stopped or failed one alike. The `Open` action
/// remains a separate command, and is offered only when the output file exists. For unfinished
/// downloads, the `Address`, `Referer`, `Login`, and `Password` fields are editable
/// so the user can update an expired download address directly.
class FilePropertiesDialog : public QDialog {
    Q_OBJECT
public:
    explicit FilePropertiesDialog(const JobSummary &job, QWidget *parent = nullptr);

    QString address() const;
    QString referer() const;
    bool hasRefreshChanges() const;
    QJsonObject updatedHeaders() const;

public slots:
    void accept() override;

private:
    void openFile();
    QString filePath() const;

    JobSummary m_job;
    QLabel *m_originPageLabel = nullptr;
    QLineEdit *m_addressEdit = nullptr;
    QLineEdit *m_refererEdit = nullptr;
    QLineEdit *m_loginEdit = nullptr;
    QLineEdit *m_passwordEdit = nullptr;
    QPushButton *m_openButton = nullptr;
};
