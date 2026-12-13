#include "FileTypes.h"

#include <QFileInfo>
#include <QSet>

namespace FileTypes {

namespace {

QString suffixOf(const QString &fileName)
{
    return QFileInfo(fileName).suffix().toLower();
}

} // namespace

Kind kindForFileName(const QString &fileName)
{
    const QString suffix = suffixOf(fileName);
    if (suffix.isEmpty()) {
        return Kind::Generic;
    }

    static const QSet<QString> archive = {
        QStringLiteral("zip"),  QStringLiteral("rar"),  QStringLiteral("7z"),
        QStringLiteral("tar"),  QStringLiteral("gz"),   QStringLiteral("bz2"),
        QStringLiteral("xz"),   QStringLiteral("zst"),  QStringLiteral("iso"),
        QStringLiteral("cab"),  QStringLiteral("lz"),   QStringLiteral("lzma"),
        QStringLiteral("tgz"),  QStringLiteral("txz"),  QStringLiteral("tbz2"),
        QStringLiteral("z"),
    };
    static const QSet<QString> video = {
        QStringLiteral("mp4"),  QStringLiteral("mkv"),  QStringLiteral("avi"),
        QStringLiteral("mov"),  QStringLiteral("wmv"),  QStringLiteral("flv"),
        QStringLiteral("webm"), QStringLiteral("m4v"),  QStringLiteral("mpg"),
        QStringLiteral("mpeg"), QStringLiteral("ts"),   QStringLiteral("m2ts"),
        QStringLiteral("mts"),  QStringLiteral("3gp"),  QStringLiteral("ogv"),
        QStringLiteral("vob"),
    };
    static const QSet<QString> audio = {
        QStringLiteral("mp3"),  QStringLiteral("flac"), QStringLiteral("wav"),
        QStringLiteral("aac"),  QStringLiteral("ogg"),  QStringLiteral("m4a"),
        QStringLiteral("wma"),  QStringLiteral("opus"), QStringLiteral("aiff"),
        QStringLiteral("alac"), QStringLiteral("mid"),  QStringLiteral("midi"),
        QStringLiteral("m4b"),  QStringLiteral("mka"),
    };
    static const QSet<QString> image = {
        QStringLiteral("jpg"),  QStringLiteral("jpeg"), QStringLiteral("png"),
        QStringLiteral("gif"),  QStringLiteral("webp"), QStringLiteral("bmp"),
        QStringLiteral("svg"),  QStringLiteral("tif"),  QStringLiteral("tiff"),
        QStringLiteral("ico"),  QStringLiteral("heic"), QStringLiteral("heif"),
        QStringLiteral("avif"), QStringLiteral("raw"),  QStringLiteral("psd"),
    };
    static const QSet<QString> document = {
        QStringLiteral("doc"),  QStringLiteral("docx"), QStringLiteral("odt"),
        QStringLiteral("rtf"),  QStringLiteral("txt"),  QStringLiteral("md"),
        QStringLiteral("markdown"), QStringLiteral("tex"), QStringLiteral("epub"),
        QStringLiteral("mobi"), QStringLiteral("azw3"), QStringLiteral("pages"),
        QStringLiteral("wps"),
    };
    static const QSet<QString> spreadsheet = {
        QStringLiteral("xls"),  QStringLiteral("xlsx"), QStringLiteral("xlsm"),
        QStringLiteral("ods"),  QStringLiteral("csv"),  QStringLiteral("tsv"),
        QStringLiteral("numbers"),
    };
    static const QSet<QString> slides = {
        QStringLiteral("ppt"),  QStringLiteral("pptx"), QStringLiteral("pps"),
        QStringLiteral("ppsx"), QStringLiteral("odp"),  QStringLiteral("key"),
    };
    static const QSet<QString> code = {
        QStringLiteral("html"), QStringLiteral("htm"),  QStringLiteral("css"),
        QStringLiteral("js"),   QStringLiteral("mjs"),  QStringLiteral("cjs"),
        QStringLiteral("ts"),   QStringLiteral("tsx"),  QStringLiteral("jsx"),
        QStringLiteral("json"), QStringLiteral("xml"),  QStringLiteral("yaml"),
        QStringLiteral("yml"),  QStringLiteral("toml"), QStringLiteral("ini"),
        QStringLiteral("cfg"),  QStringLiteral("conf"), QStringLiteral("sh"),
        QStringLiteral("bash"), QStringLiteral("zsh"),  QStringLiteral("fish"),
        QStringLiteral("ps1"),  QStringLiteral("bat"),  QStringLiteral("cmd"),
        QStringLiteral("py"),   QStringLiteral("rb"),   QStringLiteral("rs"),
        QStringLiteral("go"),   QStringLiteral("java"), QStringLiteral("kt"),
        QStringLiteral("kts"),  QStringLiteral("c"),    QStringLiteral("h"),
        QStringLiteral("cpp"),  QStringLiteral("cc"),   QStringLiteral("cxx"),
        QStringLiteral("hpp"),  QStringLiteral("hh"),   QStringLiteral("cs"),
        QStringLiteral("php"),  QStringLiteral("sql"),  QStringLiteral("vue"),
        QStringLiteral("svelte"), QStringLiteral("swift"), QStringLiteral("lua"),
        QStringLiteral("r"),    QStringLiteral("dart"), QStringLiteral("gradle"),
        QStringLiteral("cmake"), QStringLiteral("mk"),
    };
    static const QSet<QString> program = {
        QStringLiteral("exe"),  QStringLiteral("msi"),  QStringLiteral("msix"),
        QStringLiteral("appx"), QStringLiteral("apk"),  QStringLiteral("dmg"),
        QStringLiteral("pkg"),  QStringLiteral("deb"),  QStringLiteral("rpm"),
        QStringLiteral("appimage"), QStringLiteral("jar"), QStringLiteral("run"),
    };

    if (archive.contains(suffix)) {
        return Kind::Archive;
    }
    if (video.contains(suffix)) {
        return Kind::Video;
    }
    if (audio.contains(suffix)) {
        return Kind::Audio;
    }
    if (image.contains(suffix)) {
        return Kind::Image;
    }
    if (suffix == QStringLiteral("pdf")) {
        return Kind::Pdf;
    }
    if (document.contains(suffix)) {
        return Kind::Document;
    }
    if (spreadsheet.contains(suffix)) {
        return Kind::Spreadsheet;
    }
    if (slides.contains(suffix)) {
        return Kind::Slides;
    }
    if (code.contains(suffix)) {
        return Kind::Code;
    }
    if (program.contains(suffix)) {
        return Kind::Program;
    }
    return Kind::Generic;
}

QString categoryForFileName(const QString &fileName)
{
    const QString suffix = suffixOf(fileName);
    if (suffix.isEmpty()) {
        return QStringLiteral("Other");
    }

    static const QSet<QString> video = {
        QStringLiteral("mp4"),  QStringLiteral("mkv"), QStringLiteral("avi"),
        QStringLiteral("mov"),  QStringLiteral("wmv"), QStringLiteral("flv"),
        QStringLiteral("webm"), QStringLiteral("m4v"), QStringLiteral("mpg"),
        QStringLiteral("mpeg"), QStringLiteral("ts"),
    };
    static const QSet<QString> music = {
        QStringLiteral("mp3"),  QStringLiteral("flac"), QStringLiteral("wav"),
        QStringLiteral("aac"),  QStringLiteral("ogg"),  QStringLiteral("m4a"),
        QStringLiteral("wma"),  QStringLiteral("opus"),
    };
    static const QSet<QString> documents = {
        QStringLiteral("pdf"),  QStringLiteral("doc"),  QStringLiteral("docx"),
        QStringLiteral("xls"),  QStringLiteral("xlsx"), QStringLiteral("ppt"),
        QStringLiteral("pptx"), QStringLiteral("txt"),  QStringLiteral("rtf"),
        QStringLiteral("odt"),  QStringLiteral("csv"),  QStringLiteral("epub"),
    };
    static const QSet<QString> programs = {
        QStringLiteral("exe"), QStringLiteral("msi"),  QStringLiteral("apk"),
        QStringLiteral("dmg"), QStringLiteral("pkg"),  QStringLiteral("deb"),
        QStringLiteral("rpm"), QStringLiteral("appx"), QStringLiteral("msix"),
    };
    static const QSet<QString> compressed = {
        QStringLiteral("zip"), QStringLiteral("rar"), QStringLiteral("7z"),
        QStringLiteral("tar"), QStringLiteral("gz"),  QStringLiteral("bz2"),
        QStringLiteral("xz"),  QStringLiteral("iso"),
    };

    if (video.contains(suffix)) {
        return QStringLiteral("Video");
    }
    if (music.contains(suffix)) {
        return QStringLiteral("Music");
    }
    if (documents.contains(suffix)) {
        return QStringLiteral("Documents");
    }
    if (programs.contains(suffix)) {
        return QStringLiteral("Programs");
    }
    if (compressed.contains(suffix)) {
        return QStringLiteral("Compressed");
    }
    return QStringLiteral("Other");
}

} // namespace FileTypes
