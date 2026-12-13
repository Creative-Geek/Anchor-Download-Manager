#pragma once

#include "UpdateManifest.h"

class QWidget;

/// The update offer: a short notes box, the version and size, and Update now/Later.
class UpdateDialog {
public:
    /// Returns true when the user chose Update now.
    static bool ask(QWidget *parent, const UpdateManifest &manifest, int unfinishedDownloads,
                    bool required);
};
