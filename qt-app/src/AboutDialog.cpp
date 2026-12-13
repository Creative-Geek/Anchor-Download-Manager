#include "AboutDialog.h"

#include "Icons.h"

#include <QCoreApplication>
#include <QDialogButtonBox>
#include <QFile>
#include <QFont>
#include <QHBoxLayout>
#include <QLabel>
#include <QPalette>
#include <QPlainTextEdit>
#include <QPushButton>
#include <QSizePolicy>
#include <QTabWidget>
#include <QTextBrowser>
#include <QVBoxLayout>
#include <QWidget>

namespace {

QColor blended(const QColor &foreground, const QColor &background, qreal amount)
{
    return QColor(qRound(foreground.red() * amount + background.red() * (1.0 - amount)),
                  qRound(foreground.green() * amount + background.green() * (1.0 - amount)),
                  qRound(foreground.blue() * amount + background.blue() * (1.0 - amount)));
}

QString cssColor(const QColor &color)
{
    return color.name(QColor::HexRgb);
}

/// A legal text embedded at build time (CMake `anchor_legal`, ADR-0147). Empty when the resource
/// is missing; the dialog then shows its tab title and nothing else rather than failing.
QString legalText(const char *resource)
{
    QFile file(QString::fromLatin1(resource));
    if (!file.open(QIODevice::ReadOnly | QIODevice::Text)) {
        return {};
    }
    return QString::fromUtf8(file.readAll());
}

} // namespace

AboutDialog::AboutDialog(QWidget *parent)
    : QDialog(parent)
{
    setWindowTitle(tr("About Anchor"));
    setWindowIcon(Icons::brandIcon());
    setModal(true);
    setWindowFlag(Qt::WindowContextHelpButtonHint, false);
    setWindowFlag(Qt::MSWindowsFixedSizeDialogHint, true);
    setSizeGripEnabled(false);

    const QPalette pal = palette();
    const QColor background = pal.color(QPalette::Window);
    const QColor text = pal.color(QPalette::WindowText);
    const bool dark = background.lightness() < 128;
    const QColor muted = blended(text, background, 0.64);
    const QColor faint = blended(text, background, 0.54);
    const QColor badge = blended(text, background, 0.07);
    const QColor divider = blended(text, background, 0.18);
    const QColor link = dark ? QColor(QStringLiteral("#6ee29a"))
                             : QColor(QStringLiteral("#15803d"));

    auto *layout = new QVBoxLayout(this);
    layout->setContentsMargins(22, 22, 22, 18);
    layout->setSpacing(0);

    auto *hero = new QHBoxLayout;
    hero->setSpacing(16);

    auto *mark = new QLabel(this);
    mark->setPixmap(Icons::brandMark(64));
    mark->setFixedSize(64, 64);
    mark->setAlignment(Qt::AlignCenter);
    hero->addWidget(mark, 0, Qt::AlignTop);

    auto *heading = new QVBoxLayout;
    heading->setSpacing(0);

    auto *name = new QLabel(tr("Anchor Download Manager"), this);
    QFont nameFont = name->font();
    nameFont.setPixelSize(16);
    nameFont.setWeight(QFont::DemiBold);
    name->setFont(nameFont);
    name->setStyleSheet(QStringLiteral("color: %1;").arg(cssColor(text)));
    heading->addWidget(name);
    heading->addSpacing(4);

    auto *version = new QLabel(tr("Version %1").arg(QCoreApplication::applicationVersion()), this);
    QFont versionFont = version->font();
    versionFont.setPixelSize(10);
    version->setFont(versionFont);
    version->setAlignment(Qt::AlignCenter);
    version->setSizePolicy(QSizePolicy::Fixed, QSizePolicy::Fixed);
    version->setStyleSheet(
        QStringLiteral("color: %1; background: %2; border-radius: 9px; padding: 2px 7px;")
            .arg(cssColor(muted), cssColor(badge)));
    heading->addWidget(version, 0, Qt::AlignLeft);
    heading->addSpacing(7);

    auto *tagline = new QLabel(tr("Downloads that keep going."), this);
    QFont taglineFont = tagline->font();
    taglineFont.setPixelSize(12);
    tagline->setFont(taglineFont);
    tagline->setStyleSheet(QStringLiteral("color: %1;").arg(cssColor(muted)));
    heading->addWidget(tagline);
    heading->addStretch(1);

    hero->addLayout(heading, 1);
    layout->addLayout(hero);

    auto *copy = new QLabel(
        tr("Anchor is a reliability-first file downloader with the familiar desktop experience. "
           "It is designed for large files and unreliable connections."),
        this);
    copy->setWordWrap(true);
    copy->setFixedWidth(416);
    copy->setTextInteractionFlags(Qt::TextSelectableByMouse);
    QFont copyFont = copy->font();
    copyFont.setPixelSize(12);
    copy->setFont(copyFont);
    copy->setStyleSheet(QStringLiteral("color: %1;").arg(cssColor(text)));
    layout->addSpacing(18);
    layout->addWidget(copy);

    auto *rule = new QWidget(this);
    rule->setFixedHeight(1);
    rule->setStyleSheet(QStringLiteral("background: %1;").arg(cssColor(divider)));
    layout->addSpacing(20);
    layout->addWidget(rule);
    layout->addSpacing(14);

    auto *footer = new QHBoxLayout;
    footer->setSpacing(14);

    auto *copyright = new QLabel(QStringLiteral("\u00A9 2026 Anchor"), this);
    QFont copyrightFont = copyright->font();
    copyrightFont.setPixelSize(11);
    copyright->setFont(copyrightFont);
    copyright->setStyleSheet(QStringLiteral("color: %1;").arg(cssColor(faint)));
    footer->addWidget(copyright);
    footer->addStretch(1);

    auto *licenses = new QLabel(this);
    licenses->setTextFormat(Qt::RichText);
    licenses->setText(QStringLiteral("<a href=\"licenses\" style=\"color:%1; "
                                     "text-decoration:none;\">%2</a>")
                          .arg(cssColor(link), tr("Open-source licenses")));
    licenses->setTextInteractionFlags(Qt::LinksAccessibleByMouse);
    licenses->setCursor(Qt::PointingHandCursor);
    QFont linkFont = licenses->font();
    linkFont.setPixelSize(11);
    licenses->setFont(linkFont);
    connect(licenses, &QLabel::linkActivated, this, [this](const QString &) { showLicenses(); });
    footer->addWidget(licenses);

    auto *close = new QPushButton(tr("Close"), this);
    close->setDefault(true);
    close->setCursor(Qt::PointingHandCursor);
    close->setMinimumWidth(76);
    close->setFixedHeight(30);
    close->setStyleSheet(QStringLiteral(
        "QPushButton { background: #33c368; color: #08150d; border: 0; border-radius: 6px; "
        "padding: 0 16px; font-size: 11px; font-weight: 600; }"
        "QPushButton:hover { background: #4ade80; }"
        "QPushButton:pressed { background: #2fb45f; }"));
    connect(close, &QPushButton::clicked, this, &QDialog::accept);
    footer->addWidget(close);

    layout->addLayout(footer);

    layout->setSizeConstraint(QLayout::SetFixedSize);
    setFixedWidth(460);
}

void AboutDialog::showLicenses()
{
    // The application licence, the full notices and the LGPLv3 text ship with the installer and
    // are embedded here, so the About window answers the same question on any machine
    // (ADR-0147, ADR-0148).
    QDialog box(this);
    box.setWindowTitle(tr("Licenses"));
    box.setModal(true);
    box.resize(660, 540);

    auto *tabs = new QTabWidget(&box);
    auto *program = new QPlainTextEdit(tabs);
    program->setReadOnly(true);
    program->setPlainText(legalText(":/legal/LICENSE"));
    tabs->addTab(program, tr("License"));

    auto *notices = new QTextBrowser(tabs);
    notices->setOpenExternalLinks(true);
    notices->setMarkdown(legalText(":/legal/THIRD-PARTY-NOTICES.md"));
    tabs->addTab(notices, tr("Notices"));

    auto *license = new QPlainTextEdit(tabs);
    license->setReadOnly(true);
    license->setPlainText(legalText(":/legal/LGPL-3.0.txt"));
    tabs->addTab(license, tr("LGPLv3"));

    auto *buttons = new QDialogButtonBox(QDialogButtonBox::Close, &box);
    connect(buttons, &QDialogButtonBox::rejected, &box, &QDialog::reject);

    auto *layout = new QVBoxLayout(&box);
    layout->addWidget(tabs);
    layout->addWidget(buttons);
    box.exec();
}
