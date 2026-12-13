#include "AddUrlDialog.h"

#include <QCheckBox>
#include <QClipboard>
#include <QDialogButtonBox>
#include <QFormLayout>
#include <QGuiApplication>
#include <QLabel>
#include <QLineEdit>
#include <QMessageBox>
#include <QPushButton>
#include <QUrl>
#include <QVBoxLayout>

AddUrlDialog::AddUrlDialog(QWidget *parent)
    : QDialog(parent)
{
    setWindowTitle(tr("Enter new address to download"));
    setModal(true);
    resize(440, 210);

    auto *layout = new QVBoxLayout(this);

    layout->addWidget(new QLabel(tr("Address:"), this));
    m_url = new QLineEdit(this);
    layout->addWidget(m_url);

    m_authorization = new QCheckBox(tr("Use &authorization"), this);
    layout->addWidget(m_authorization);

    auto *authForm = new QFormLayout;
    authForm->setContentsMargins(18, 0, 0, 0);
    m_login = new QLineEdit(this);
    m_password = new QLineEdit(this);
    m_password->setEchoMode(QLineEdit::Password);
    m_login->setEnabled(false);
    m_password->setEnabled(false);
    authForm->addRow(tr("Login:"), m_login);
    authForm->addRow(tr("Password:"), m_password);
    layout->addLayout(authForm);

    layout->addStretch(1);

    auto *buttons = new QDialogButtonBox(QDialogButtonBox::Ok | QDialogButtonBox::Cancel,
                                         this);
    connect(buttons, &QDialogButtonBox::accepted, this, &AddUrlDialog::accept);
    connect(buttons, &QDialogButtonBox::rejected, this, &AddUrlDialog::reject);
    connect(m_authorization, &QCheckBox::toggled, this, [this](bool enabled) {
        m_login->setEnabled(enabled);
        m_password->setEnabled(enabled);
    });
    layout->addWidget(buttons);
    buttons->button(QDialogButtonBox::Ok)->setDefault(true);

    const QString clipboard = QGuiApplication::clipboard()->text().trimmed();
    if (clipboard.startsWith(QStringLiteral("http://"), Qt::CaseInsensitive)
        || clipboard.startsWith(QStringLiteral("https://"), Qt::CaseInsensitive)
        || clipboard.startsWith(QStringLiteral("ftp://"), Qt::CaseInsensitive)) {
        m_url->setText(clipboard);
    }

    m_url->setFocus();
    m_url->selectAll();
}

QString AddUrlDialog::url() const
{
    return m_url->text().trimmed();
}

void AddUrlDialog::setUrl(const QString &url)
{
    m_url->setText(url);
    m_url->setFocus();
    m_url->selectAll();
}

QString AddUrlDialog::login() const
{
    return m_authorization->isChecked() ? m_login->text() : QString();
}

QString AddUrlDialog::password() const
{
    return m_authorization->isChecked() ? m_password->text() : QString();
}

QJsonObject AddUrlDialog::headers() const
{
    QJsonObject headers;
    if (!login().isEmpty() || !password().isEmpty()) {
        const QByteArray credentials =
            (login() + QLatin1Char(':') + password()).toUtf8().toBase64();
        headers.insert(QStringLiteral("Authorization"),
                       QStringLiteral("Basic ") + QString::fromLatin1(credentials));
    }
    return headers;
}

void AddUrlDialog::accept()
{
    const QUrl parsed(url());
    const QString scheme = parsed.scheme().toLower();
    const bool validScheme = scheme == QStringLiteral("http")
        || scheme == QStringLiteral("https") || scheme == QStringLiteral("ftp");
    if (!parsed.isValid() || !validScheme || parsed.host().isEmpty()) {
        QMessageBox box(this);
        box.setWindowTitle(tr("ADM"));
        box.setIcon(QMessageBox::Warning);
        box.setText(tr("Invalid URL entered. Please correct."));
        box.setStandardButtons(QMessageBox::Ok);
        box.exec();
        m_url->setFocus();
        m_url->selectAll();
        return;
    }

    QDialog::accept();
}
