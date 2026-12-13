#pragma once

#include <QString>

/// Taking the user to a file on disk ("open file location").
namespace Reveal {

/// Opens the system file manager with `path` selected where the platform supports it, or at
/// its folder elsewhere. `path` is a file path, Qt-style or native.
bool inFileManager(const QString &path);

} // namespace Reveal
