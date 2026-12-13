#include "DuplicateDialog.h"

#include <QDialogButtonBox>
#include <QLabel>
#include <QLineEdit>
#include <QPushButton>
#include <QRadioButton>
#include <QVBoxLayout>

namespace {

constexpr int kDialogWidth = 430;
constexpr int kContentWidth = kDialogWidth - 22;

} // namespace

DuplicateDialog::DuplicateDialog(const TargetCheck &check, ThirdChoice third, bool ownedByUs,
                                 QWidget *parent, Mode mode, const QString &url)
    : QDialog(parent)
    , m_thirdKind(third)
    , m_mode(mode)
{
    setWindowTitle(tr("Duplicate download link"));
    setModal(true);
    // Live duplicate dialog is 429 px wide; the measured content needs no more than that. Height
    // follows the visible content, so hiding the rename-only preview also removes
    // its row instead of leaving the old 220 px panel's blank gap above the buttons.
    setFixedWidth(kDialogWidth);

    auto *layout = new QVBoxLayout(this);

    // The URL duplicate dialog shows the address already in the list above the explanation: the
    // transfer URL (`Host` + `Path`), which is the redirect
    // target when the original link followed one; the lookup itself uses the original URL.
    if (m_mode == Mode::UrlDuplicate && !url.isEmpty()) {
        auto *address = new QLineEdit(url, this);
        address->setObjectName(QStringLiteral("duplicateUrl"));
        address->setReadOnly(true);
        address->setFocusPolicy(Qt::NoFocus);
        address->selectAll();
        layout->addWidget(address);
    }

    // ADR-0020 decision 1: choose prompt wording based on whether a download entry of ours owns
    // the target or only a file on disk does. `ownedByUs` covers a completed entry too, which the
    // target check cannot name (it reports only the unfinished, resumable owner).
    const QString header =
        m_mode == Mode::UrlDuplicate || ownedByUs
        ? tr("This file is already in your download list. You may choose one of the following "
             "options, or press Cancel to skip the download of this file.")
        : tr("A file called %1 already exists in this folder. Choose one of the options below, "
             "or press Cancel to skip this download.")
              .arg(check.fileName);
    auto *description = new QLabel(header, this);
    description->setWordWrap(true);
    // Pin the wrapped height to the width the dialog actually uses. Letting the layout stretch
    // a wrapped label vertically is what produced the blank band in the old fixed panel.
    if (const int height = description->heightForWidth(kContentWidth); height > 0) {
        description->setFixedHeight(height);
    }
    layout->addWidget(description);

    m_rename = new QRadioButton(tr("Add the duplicate with a numbered file name"), this);
    m_rename->setObjectName(QStringLiteral("renameChoice"));
    m_overwrite =
        new QRadioButton(tr("Add the duplicate and overwrite the existing file"), this);
    m_overwrite->setObjectName(QStringLiteral("overwriteChoice"));

    QString thirdText;
    if (m_mode == Mode::UrlDuplicate) {
        // Keep the standard duplicate sentence; the action behind OK follows the existing entry's
        // state.
        thirdText = tr("If existing file is complete, show download complete dialog; "
                       "otherwise resume it.");
    } else {
        switch (third) {
        case ThirdChoice::Resume:
            thirdText = tr("Resume the download");
            break;
        case ThirdChoice::ShowCompleted:
            thirdText = tr("Show the completed download");
            break;
        case ThirdChoice::None:
            thirdText = tr("If existing file is complete, show download complete dialog; "
                           "otherwise resume it.");
            break;
        }
    }
    m_third = new QRadioButton(thirdText, this);
    m_third->setObjectName(QStringLiteral("thirdChoice"));

    layout->addWidget(m_rename);
    layout->addWidget(m_overwrite);
    layout->addWidget(m_third);

    if (m_mode == Mode::UrlDuplicate) {
        // Default to saving a numbered copy alongside the existing file.
        m_rename->setChecked(true);
        m_third->setEnabled(third != ThirdChoice::None);
    } else if (third != ThirdChoice::None) {
        m_third->setChecked(true);
    } else {
        m_third->setEnabled(false);
        m_rename->setChecked(true);
    }

    if (m_mode == Mode::TargetTaken && !check.suggestedName.isEmpty()) {
        m_suggestion =
            new QLabel(tr("The numbered copy will be saved as: %1").arg(check.suggestedName),
                       this);
        m_suggestion->setObjectName(QStringLiteral("renamePreview"));
        m_suggestion->setWordWrap(true);
        if (const int height = m_suggestion->heightForWidth(kContentWidth); height > 0) {
            m_suggestion->setFixedHeight(height);
        }
        layout->addWidget(m_suggestion);
    }
    // The preview is about the numbered copy, so it exists only while that radio is chosen.
    // The third radio keeps its computed wording: show the completed download when complete,
    // resume when not.
    connect(m_rename, &QRadioButton::toggled, this,
            &DuplicateDialog::updateSuggestionVisibility);

    auto *buttons = new QDialogButtonBox(QDialogButtonBox::Ok | QDialogButtonBox::Cancel,
                                         this);
    connect(buttons, &QDialogButtonBox::accepted, this, &QDialog::accept);
    connect(buttons, &QDialogButtonBox::rejected, this, &QDialog::reject);
    layout->addWidget(buttons);
    buttons->button(QDialogButtonBox::Ok)->setDefault(true);

    // Apply the initial state now that every row, including the button box, exists; the height
    // is the layout's size hint, not the old fixed 220 px panel.
    updateSuggestionVisibility();
    adjustSize();
}

QString DuplicateDialog::policy() const
{
    if (m_third->isChecked()) {
        return m_thirdKind == ThirdChoice::ShowCompleted ? QStringLiteral("show")
                                                         : QStringLiteral("resume");
    }
    if (m_overwrite->isChecked()) {
        return QStringLiteral("overwrite");
    }
    return QStringLiteral("rename");
}

void DuplicateDialog::updateSuggestionVisibility()
{
    if (m_suggestion) {
        m_suggestion->setVisible(m_rename->isChecked());
    }
    // The preview is the only variable-height row; let the dialog close the gap when it is
    // hidden and grow just enough when it returns.
    adjustSize();
}
