#include "FilePropertiesDialog.h"

#include <QDesktopServices>
#include <QDialogButtonBox>
#include <QDir>
#include <QFileInfo>
#include <QFont>
#include <QGridLayout>
#include <QHBoxLayout>
#include <QLabel>
#include <QLineEdit>
#include <QMessageBox>
#include <QPushButton>
#include <QStyle>
#include <QUrl>
#include <QVBoxLayout>

namespace {

QString formatBytes(qint64 bytes)
{
    if (bytes < 0) {
        return {};
    }
    static const char *const units[] = {"B", "KB", "MB", "GB", "TB"};
    double value = static_cast<double>(bytes);
    int unit = 0;
    while (value >= 1024.0 && unit < 4) {
        value /= 1024.0;
        ++unit;
    }
    if (unit == 0) {
        return QStringLiteral("%1 Bytes").arg(bytes);
    }
    const int precision = value >= 100.0 ? 1 : 2;
    return QStringLiteral("%1 %2 (%3 Bytes)")
        .arg(QString::number(value, 'f', precision),
             QString::fromLatin1(units[unit]), QString::number(bytes));
}

QString fileType(const QString &fileName)
{
    const QString suffix = QFileInfo(fileName).suffix().toLower();
    if (suffix == QStringLiteral("exe") || suffix == QStringLiteral("msi")
        || suffix == QStringLiteral("msix") || suffix == QStringLiteral("appx")) {
        return QObject::tr("Application");
    }
    if (suffix == QStringLiteral("zip") || suffix == QStringLiteral("rar")
        || suffix == QStringLiteral("7z") || suffix == QStringLiteral("tar")
        || suffix == QStringLiteral("gz") || suffix == QStringLiteral("bz2")
        || suffix == QStringLiteral("xz") || suffix == QStringLiteral("iso")) {
        return QObject::tr("Compressed file");
    }
    if (suffix == QStringLiteral("mp4") || suffix == QStringLiteral("mkv")
        || suffix == QStringLiteral("avi") || suffix == QStringLiteral("mov")
        || suffix == QStringLiteral("wmv") || suffix == QStringLiteral("webm")) {
        return QObject::tr("Video file");
    }
    if (suffix == QStringLiteral("mp3") || suffix == QStringLiteral("flac")
        || suffix == QStringLiteral("wav") || suffix == QStringLiteral("aac")
        || suffix == QStringLiteral("ogg") || suffix == QStringLiteral("m4a")) {
        return QObject::tr("Audio file");
    }
    if (suffix == QStringLiteral("pdf") || suffix == QStringLiteral("doc")
        || suffix == QStringLiteral("docx") || suffix == QStringLiteral("xls")
        || suffix == QStringLiteral("xlsx") || suffix == QStringLiteral("ppt")
        || suffix == QStringLiteral("pptx") || suffix == QStringLiteral("txt")) {
        return QObject::tr("Document");
    }
    return QObject::tr("File");
}

QLineEdit *readOnlyValue(const QString &text, QWidget *parent)
{
    auto *edit = new QLineEdit(text, parent);
    edit->setReadOnly(true);
    edit->setCursorPosition(0);
    return edit;
}

} // namespace

FilePropertiesDialog::FilePropertiesDialog(const JobSummary &job, QWidget *parent)
    : QDialog(parent)
    , m_job(job)
{
    setWindowTitle(tr("File Properties"));
    setModal(true);
    resize(560, 390);

    auto *layout = new QVBoxLayout(this);

    auto *header = new QHBoxLayout;
    auto *icon = new QLabel(this);
    icon->setPixmap(style()->standardIcon(QStyle::SP_FileIcon).pixmap(32, 32));
    header->addWidget(icon);

    auto *name = new QLabel(job.fileName, this);
    QFont nameFont = name->font();
    nameFont.setBold(true);
    name->setFont(nameFont);
    name->setTextInteractionFlags(Qt::TextSelectableByMouse);
    name->setWordWrap(true);
    header->addWidget(name, 1);
    layout->addLayout(header);

    auto *fields = new QGridLayout;
    fields->setColumnMinimumWidth(0, 80);
    fields->setColumnStretch(1, 1);

    int row = 0;
    auto addValue = [&](const QString &label, const QString &value) {
        fields->addWidget(new QLabel(label, this), row, 0, Qt::AlignTop);
        auto *text = new QLabel(value, this);
        text->setTextInteractionFlags(Qt::TextSelectableByMouse);
        fields->addWidget(text, row, 1);
        ++row;
    };
    auto addField = [&](const QString &label, const QString &value, bool editable = false) {
        fields->addWidget(new QLabel(label, this), row, 0, Qt::AlignTop);
        auto *edit = new QLineEdit(value, this);
        edit->setReadOnly(!editable);
        edit->setCursorPosition(0);
        fields->addWidget(edit, row, 1);
        ++row;
        return edit;
    };

    addValue(tr("Type:"), fileType(job.fileName));
    addValue(tr("Status:"), job.statusLabel());

    const QString path = filePath();
    qint64 size = job.total.value_or(0);
    if (job.fileMatchesOnDisk()) {
        // Only the entry's own file may speak for its size; a same-named stranger is ignored.
        size = QFileInfo(path).size();
    }
    addValue(tr("Size:"), size > 0 ? formatBytes(size) : QString());

    fields->addWidget(new QLabel(tr("Save To:"), this), row, 0, Qt::AlignTop);
    auto *saveToRow = new QHBoxLayout;
    // The field always names the recorded location, even when the file is no longer there, rather
    // than hiding the path behind a moved-file message.
    // is the one thing that still helps find the file (2026-11-09, ADR-0103).
    auto *saveToValue = readOnlyValue(path, this);
    saveToValue->setObjectName(QStringLiteral("saveToValue"));
    saveToRow->addWidget(saveToValue, 1);
    // Label Browse... while the download is unfinished and Move once it is complete. Neither
    // changes anything here yet, so both are disabled with the reason on the tooltip.
    auto *move = new QPushButton(job.isFinished() ? tr("Move...") : tr("Browse..."), this);
    move->setEnabled(false);
    move->setToolTip(job.isFinished() ? tr("Moving a completed file is not implemented yet.")
                                      : tr("Changing the save folder of a download in progress "
                                           "is not implemented yet."));
    saveToRow->addWidget(move);
    fields->addLayout(saveToRow, row++, 1);

    const bool editable = job.isUnfinished();
    m_addressEdit = addField(tr("Address:"), job.url, editable);
    addField(tr("Description:"), QString());

    auto *source = new QLabel(tr("The web page from which this file was obtained:"),
                              this);
    fields->addWidget(source, row++, 0, 1, 2);

    // Show the captured parent page here as a link, and keep the HTTP Referer in the field below.
    // A `no-referrer` site leaves the Referer blank while this link still points at the page the
    // user came from.
    m_originPageLabel = new QLabel(this);
    m_originPageLabel->setObjectName(QStringLiteral("originPageLabel"));
    m_originPageLabel->setTextFormat(Qt::RichText);
    m_originPageLabel->setTextInteractionFlags(Qt::TextBrowserInteraction);
    m_originPageLabel->setOpenExternalLinks(true);
    m_originPageLabel->setWordWrap(true);
    if (!job.originPage.isEmpty()) {
        const QString escaped = job.originPage.toHtmlEscaped();
        m_originPageLabel->setText(QStringLiteral("<a href=\"%1\">%1</a>").arg(escaped));
        m_originPageLabel->setToolTip(job.originPage);
    }
    fields->addWidget(m_originPageLabel, row++, 1);

    m_refererEdit = addField(tr("Referer:"), job.referer, editable);
    m_loginEdit = addField(tr("Login:"), QString(), editable);

    fields->addWidget(new QLabel(tr("Password:"), this), row, 0, Qt::AlignTop);
    m_passwordEdit = new QLineEdit(QString(), this);
    m_passwordEdit->setReadOnly(!editable);
    m_passwordEdit->setEchoMode(QLineEdit::Password);
    fields->addWidget(m_passwordEdit, row++, 1);

    layout->addLayout(fields);
    layout->addStretch(1);

    const QDialogButtonBox::StandardButtons stdButtons =
        editable ? (QDialogButtonBox::Ok | QDialogButtonBox::Cancel) : QDialogButtonBox::Ok;
    auto *buttons = new QDialogButtonBox(stdButtons, this);
    m_openButton = buttons->addButton(tr("Open"), QDialogButtonBox::ActionRole);
    m_openButton->setEnabled(job.fileMatchesOnDisk());
    connect(m_openButton, &QPushButton::clicked, this, &FilePropertiesDialog::openFile);
    connect(buttons, &QDialogButtonBox::accepted, this, &FilePropertiesDialog::accept);
    connect(buttons, &QDialogButtonBox::rejected, this, &QDialog::reject);
    layout->addWidget(buttons);

    buttons->button(QDialogButtonBox::Ok)->setDefault(true);
}

QString FilePropertiesDialog::address() const
{
    return m_addressEdit ? m_addressEdit->text().trimmed() : m_job.url;
}

QString FilePropertiesDialog::referer() const
{
    return m_refererEdit ? m_refererEdit->text().trimmed() : m_job.referer;
}

bool FilePropertiesDialog::hasRefreshChanges() const
{
    if (!m_job.isUnfinished()) {
        return false;
    }
    const bool urlChanged = address() != m_job.url.trimmed();
    const bool refererChanged = referer() != m_job.referer.trimmed();
    const bool hasAuth = (m_loginEdit && !m_loginEdit->text().isEmpty())
        || (m_passwordEdit && !m_passwordEdit->text().isEmpty());
    return urlChanged || refererChanged || hasAuth;
}

QJsonObject FilePropertiesDialog::updatedHeaders() const
{
    QJsonObject headers;
    if (referer() != m_job.referer.trimmed() && !referer().isEmpty()) {
        headers.insert(QStringLiteral("Referer"), referer());
    }
    const QString login = m_loginEdit ? m_loginEdit->text() : QString();
    const QString password = m_passwordEdit ? m_passwordEdit->text() : QString();
    if (!login.isEmpty() || !password.isEmpty()) {
        const QByteArray credentials =
            (login + QLatin1Char(':') + password).toUtf8().toBase64();
        headers.insert(QStringLiteral("Authorization"),
                       QStringLiteral("Basic ") + QString::fromLatin1(credentials));
    }
    return headers;
}

void FilePropertiesDialog::accept()
{
    if (hasRefreshChanges()) {
        const QUrl parsed(address());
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
            if (m_addressEdit) {
                m_addressEdit->setFocus();
                m_addressEdit->selectAll();
            }
            return;
        }
    }
    QDialog::accept();
}

QString FilePropertiesDialog::filePath() const
{
    return QDir(m_job.destDir).filePath(m_job.fileName);
}

void FilePropertiesDialog::openFile()
{
    const QString path = filePath();
    if (!m_job.fileMatchesOnDisk()) {
        QMessageBox::warning(this, tr("File Properties"),
                             tr("The file has moved or been replaced:\n%1")
                                 .arg(QDir::toNativeSeparators(path)));
        return;
    }
    if (!QDesktopServices::openUrl(QUrl::fromLocalFile(path))) {
        QMessageBox::warning(this, tr("File Properties"),
                             tr("Could not open %1").arg(QDir::toNativeSeparators(path)));
    }
}
