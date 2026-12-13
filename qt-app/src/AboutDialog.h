#pragma once

#include <QDialog>

/// The Help → About Anchor dialog: the product mark, name and version, one paragraph about
/// what Anchor is, and the bundled icon licence.
class AboutDialog : public QDialog {
    Q_OBJECT
public:
    explicit AboutDialog(QWidget *parent = nullptr);

private:
    void showLicenses();
};
