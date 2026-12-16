#include "UpdateDialog.h"

#include <QCoreApplication>
#include <QDesktopServices>
#include <QDialog>
#include <QDialogButtonBox>
#include <QFont>
#include <QLabel>
#include <QPushButton>
#include <QTextBrowser>
#include <QUrl>
#include <QVBoxLayout>

namespace {
QString tr(const char *text)
{
    return QCoreApplication::translate("UpdateDialog", text);
}
} // namespace

bool UpdateDialog::ask(QWidget *parent, const UpdateManifest &manifest, int unfinishedDownloads,
                       bool required)
{
    QDialog box(parent);
    box.setWindowTitle(tr("Anchor update"));
    box.setModal(true);
    box.resize(520, 380);

    auto *title = new QLabel(tr("A new version of Anchor is available."), &box);
    QFont titleFont = title->font();
    titleFont.setBold(true);
    title->setFont(titleFont);

    auto *details = new QLabel(
        tr("Version %1  ·  %2").arg(
            manifest.version,
            UpdateManifest::sizeText(
                manifest.installerFor(UpdateManifest::currentPlatform()).size)),
        &box);
    details->setObjectName(QStringLiteral("updateDetails"));

    auto *notes = new QTextBrowser(&box);
    notes->setOpenExternalLinks(true);
    notes->setMarkdown(manifest.notes.isEmpty()
                           ? tr("See the release notes on the Anchor website.")
                           : manifest.notes);

    auto *requiredLabel = new QLabel(
        tr("This update is required. This build has been withdrawn or is below the supported "
           "version."),
        &box);
    requiredLabel->setWordWrap(true);
    requiredLabel->setVisible(required);

    auto *downloadsLabel = new QLabel(
        tr("%1 unfinished download(s) will pause and continue after Anchor restarts.")
            .arg(unfinishedDownloads),
        &box);
    downloadsLabel->setWordWrap(true);
    downloadsLabel->setVisible(unfinishedDownloads > 0);

    auto *links = new QLabel(&box);
    links->setTextFormat(Qt::RichText);
    if (manifest.notesUrl.isValid()) {
        links->setText(QStringLiteral("<a href=\"%1\">What's new</a>")
                           .arg(manifest.notesUrl.toString().toHtmlEscaped()));
        links->setTextInteractionFlags(Qt::LinksAccessibleByMouse);
        QObject::connect(links, &QLabel::linkActivated, &box, [](const QString &url) {
            QDesktopServices::openUrl(QUrl(url));
        });
    }

    auto *buttons = new QDialogButtonBox(&box);
    auto *update = buttons->addButton(tr("Update now"), QDialogButtonBox::AcceptRole);
    auto *later = buttons->addButton(tr("Later"), QDialogButtonBox::RejectRole);
    QObject::connect(update, &QPushButton::clicked, &box, &QDialog::accept);
    QObject::connect(later, &QPushButton::clicked, &box, &QDialog::reject);
    update->setDefault(true);

    auto *layout = new QVBoxLayout(&box);
    layout->addWidget(title);
    layout->addWidget(details);
    layout->addWidget(notes, 1);
    if (required) {
        layout->addWidget(requiredLabel);
    }
    if (unfinishedDownloads > 0) {
        layout->addWidget(downloadsLabel);
    }
    if (!links->text().isEmpty()) {
        layout->addWidget(links);
    }
    layout->addWidget(buttons);

    return box.exec() == QDialog::Accepted;
}
