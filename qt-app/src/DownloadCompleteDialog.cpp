#include "DownloadCompleteDialog.h"

#include "AddDialogFrame.h"
#include "Format.h"
#include "Reveal.h"
#include "UiMetrics.h"

#include <QCheckBox>
#include <QDesktopServices>
#include <QDir>
#include <QFileIconProvider>
#include <QFileInfo>
#include <QHBoxLayout>
#include <QLabel>
#include <QLineEdit>
#include <QMessageBox>
#include <QProcess>
#include <QPushButton>
#include <QStyle>
#include <QUrl>
#include <QVBoxLayout>

namespace {

// Native button sizing: command buttons are 92 x 23 px and the two read-only edits are 23 px, with
// 11 px outer margins.
constexpr int kButtonWidth = 92;
constexpr int kButtonHeight = 23;
constexpr int kEditHeight = 23;

QLineEdit *readOnlyValue(const QString &text, QWidget *parent)
{
    auto *edit = new QLineEdit(text, parent);
    edit->setReadOnly(true);
    UiMetrics::pinHeight(edit, kEditHeight);
    edit->setCursorPosition(0);
    return edit;
}

} // namespace

DownloadCompleteDialog::DownloadCompleteDialog(const JobSummary &job, QWidget *parent)
    : QDialog(parent)
    , m_job(job)
{
    setWindowTitle(tr("Download complete"));
    // Unowned desktop dialog: its own taskbar button, a minimize box, no maximize box, and the
    // always-on-top band — it floats above every other program's window, the browser included,
    // until it is minimized or closed. Being unowned also means the main window minimizing no
    // longer hides it, which is the other way it used to vanish.
    setWindowFlags(AddDialogFrame::windowFlags(true));
    // A window of its own can be the only window on screen while the main one sits in the tray, so
    // closing it alone must never quit the app (the same rule File Info dialogs follow).
    setAttribute(Qt::WA_QuitOnClose, false);
    setModal(false);
    if (!UiMetrics::useNativeMetrics) {
        setFixedSize(460, 215);
    }

    const QString path = filePath();

    // Compact layout: 11 px margins, a 52 px two-line summary beside the
    // 32 px shell icon, labels sitting above full-width read-only edits, a 92 x 23 px button
    // row, then the suppression checkbox. The old inline labels and single summary sentence
    // were the two visible departures.
    auto *layout = new QVBoxLayout(this);
    layout->setContentsMargins(11, 11, 11, 6);
    layout->setSpacing(0);

    auto *header = new QHBoxLayout;
    header->setSpacing(8);
    auto *icon = new QLabel(this);
    QIcon fileIcon = QFileIconProvider().icon(QFileInfo(path));
    if (fileIcon.isNull()) {
        fileIcon = style()->standardIcon(QStyle::SP_FileIcon);
    }
    icon->setFixedSize(32, 32);
    icon->setPixmap(fileIcon.pixmap(32, 32));
    header->addWidget(icon, 0, Qt::AlignTop);

    auto *summary = new QLabel(
        tr("Download complete") + QLatin1Char('\n')
            + Format::completionSummary(job.total.value_or(job.downloaded)),
        this);
    summary->setObjectName(QStringLiteral("completionSummary"));
    summary->setFixedHeight(52);
    summary->setAlignment(Qt::AlignLeft | Qt::AlignTop);
    summary->setWordWrap(false);
    header->addWidget(summary, 1);
    layout->addLayout(header);

    auto *fields = new QVBoxLayout;
    fields->setSpacing(5);
    const auto addField = [this, fields](const QString &caption, QLineEdit *edit,
                                         const QString &name) {
        auto *label = new QLabel(caption, this);
        label->setObjectName(name + QStringLiteral("Label"));
        UiMetrics::pinHeight(label, 17);
        label->setAlignment(Qt::AlignLeft | Qt::AlignVCenter);
        auto *group = new QVBoxLayout;
        group->setSpacing(1);
        group->addWidget(label);
        edit->setObjectName(name);
        group->addWidget(edit);
        fields->addLayout(group);
    };
    addField(tr("Address"), readOnlyValue(job.url, this), QStringLiteral("addressValue"));
    addField(tr("The file saved as"),
             readOnlyValue(QDir::toNativeSeparators(path), this),
             QStringLiteral("pathValue"));
    layout->addLayout(fields);

    layout->addSpacing(9);

    auto *buttons = new QHBoxLayout;
    buttons->setSpacing(12);
    const auto makeButton = [this](const QString &text, const QString &name) {
        auto *button = new QPushButton(text, this);
        button->setObjectName(name);
        UiMetrics::pinSize(button, QSize(kButtonWidth, kButtonHeight));
        if (UiMetrics::useNativeMetrics) {
            // Natural macOS buttons size to their text; keep the row even at the 92 px floor.
            button->setMinimumWidth(kButtonWidth);
        }
        button->setAutoDefault(false);
        return button;
    };
    auto *open = makeButton(tr("Open"), QStringLiteral("openButton"));
    open->setDefault(true);
    open->setEnabled(m_job.fileMatchesOnDisk());
    connect(open, &QPushButton::clicked, this, &DownloadCompleteDialog::openFile);
    auto *openWith = makeButton(tr("Open with..."), QStringLiteral("openWithButton"));
    openWith->setEnabled(m_job.fileMatchesOnDisk());
    connect(openWith, &QPushButton::clicked, this, &DownloadCompleteDialog::openWith);
    auto *openFolder = makeButton(tr("Open folder"), QStringLiteral("openFolderButton"));
    connect(openFolder, &QPushButton::clicked, this, &DownloadCompleteDialog::openFolder);
    auto *close = makeButton(tr("Close"), QStringLiteral("closeButton"));
    connect(close, &QPushButton::clicked, this, &QDialog::reject);
    buttons->addWidget(open);
    buttons->addWidget(openWith);
    buttons->addWidget(openFolder);
#if !defined(Q_OS_WIN)
    // ADR-0114: the shell's Open With chooser is a Windows feature. The button stays in the
    // dialog's object tree, but Linux does not show a command that cannot work.
    openWith->hide();
#endif
    buttons->addStretch(1);
    buttons->addWidget(close);
    layout->addLayout(buttons);

    layout->addSpacing(9);

    // The suppression row is indented 13 px from the content edge in the live template, while
    // the button row starts at the 11 px margin.
    auto *suppressRow = new QHBoxLayout;
    suppressRow->setContentsMargins(13, 0, 0, 0);
    m_suppress = new QCheckBox(tr("Don't show this dialog again"), this);
    m_suppress->setObjectName(QStringLiteral("suppressCheck"));
    UiMetrics::pinHeight(m_suppress, 18);
    suppressRow->addWidget(m_suppress);
    suppressRow->addStretch(1);
    layout->addLayout(suppressRow);

    // macOS keeps the platform's control metrics, so the window takes the height its layout asks
    // for while keeping the template's width.
    if (UiMetrics::useNativeMetrics) {
        UiMetrics::sizeToContent(this, layout, 460);
    }
}

QString DownloadCompleteDialog::filePath() const
{
    return QDir(m_job.destDir).filePath(m_job.fileName);
}

bool DownloadCompleteDialog::suppressFutureDialogs() const
{
    return m_suppress->isChecked();
}

void DownloadCompleteDialog::openFile()
{
    const QString path = filePath();
    if (!m_job.fileMatchesOnDisk()) {
        QMessageBox::warning(this, tr("Download complete"),
                             tr("The file has moved or been replaced:\n%1")
                                 .arg(QDir::toNativeSeparators(path)));
        accept();
        return;
    }
    if (!QDesktopServices::openUrl(QUrl::fromLocalFile(path))) {
        QMessageBox::warning(this, tr("Download complete"),
                             tr("Could not open %1").arg(QDir::toNativeSeparators(path)));
    }
    accept();
}

void DownloadCompleteDialog::openWith()
{
    if (!m_job.fileMatchesOnDisk()) {
        QMessageBox::warning(this, tr("Download complete"),
                             tr("The file has moved or been replaced:\n%1")
                                 .arg(QDir::toNativeSeparators(filePath())));
        return;
    }
#ifdef Q_OS_WIN
    QProcess::startDetached(QStringLiteral("rundll32.exe"),
                            {QStringLiteral("shell32.dll,OpenAs_RunDLL"),
                             QDir::toNativeSeparators(filePath())});
#else
    // ADR-0114: Linux hides the button; the shell has no standard "Open With" chooser to call.
#endif
}

void DownloadCompleteDialog::openFolder()
{
    if (!m_job.fileMatchesOnDisk()) {
        QMessageBox::warning(this, tr("Download complete"),
                             tr("The file has moved or been replaced:\n%1")
                                 .arg(QDir::toNativeSeparators(filePath())));
        accept();
        return;
    }
    // The same call the context menu uses, so both go to the same place the same way.
    Reveal::inFileManager(filePath());
    // Dismiss on the actions that take the user to the file: Explorer comes up with the file
    // selected and the completed window gets out of the way (as `Open` does).
    accept();
}
