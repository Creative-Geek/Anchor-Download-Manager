#pragma once

#include <QDialog>
#include <QJsonObject>

class QCheckBox;
class QLineEdit;

/// Dialog: "Enter new address to download".
class AddUrlDialog : public QDialog {
    Q_OBJECT
public:
    explicit AddUrlDialog(QWidget *parent = nullptr);

    QString url() const;
    void setUrl(const QString &url);
    QString login() const;
    QString password() const;
    QJsonObject headers() const;

public slots:
    void accept() override;

private:
    QLineEdit *m_url = nullptr;
    QCheckBox *m_authorization = nullptr;
    QLineEdit *m_login = nullptr;
    QLineEdit *m_password = nullptr;
};
