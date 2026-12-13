#pragma once

#include <QString>

/// File-type decisions shared by the table's icon column and the sidebar filters. The category
/// names match the sidebar keys; the kind is only there to choose a file-type glyph.
namespace FileTypes {

enum class Kind {
    Archive,
    Video,
    Audio,
    Image,
    Pdf,
    Document,
    Spreadsheet,
    Slides,
    Code,
    Program,
    Generic,
};

Kind kindForFileName(const QString &fileName);

/// The sidebar category: Video, Music, Documents, Programs, Compressed or Other. This is the
/// mapping the table has always used, kept here so filtering and the category glyphs agree.
QString categoryForFileName(const QString &fileName);

} // namespace FileTypes
