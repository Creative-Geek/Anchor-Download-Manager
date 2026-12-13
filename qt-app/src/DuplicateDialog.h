#pragma once

#include "AddTypes.h"

#include <QDialog>

class QLabel;
class QRadioButton;

/// Duplicate URL / destination-file confirmation prompt (ADR-0020). ADR-0018 decision 1 defers
/// the "remember my choice" checkbox, so it is deliberately absent.
class DuplicateDialog : public QDialog {
    Q_OBJECT
public:
    /// Duplicate-URL prompt for a URL already in the download list; a target collision is the
    /// separate file-exists prompt. The URL form shows the address, uses the completed/resume
    /// radio text, and starts on the numbered-copy choice by default.
    /// install); the target form keeps the app's existing action-descriptive labels.
    enum class Mode {
        TargetTaken,
        UrlDuplicate,
    };

    DuplicateDialog(const TargetCheck &check, ThirdChoice third, bool ownedByUs,
                    QWidget *parent = nullptr, Mode mode = Mode::TargetTaken,
                    const QString &url = {});

    /// One of `rename`, `overwrite`, `resume` or `show`. `show` is the app-side "select the
    /// completed row and open Download Complete (or open the file when no row matches)" outcome;
    /// the other three are `exists_policy` spellings.
    QString policy() const;

private:
    /// The numbered-copy preview belongs to the rename choice alone, naming the exact filename
    /// the add will publish.
    void updateSuggestionVisibility();

    QRadioButton *m_rename = nullptr;
    QRadioButton *m_overwrite = nullptr;
    QRadioButton *m_third = nullptr;
    QLabel *m_suggestion = nullptr;
    ThirdChoice m_thirdKind = ThirdChoice::None;
    Mode m_mode = Mode::TargetTaken;
};
