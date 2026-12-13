//! Filename resolution and sanitizing (plan 4.3 step 3).
//!
//! Resolution order (first source that yields a usable name wins):
//! `Content-Disposition` `filename*` (RFC 5987/8187) -> `filename` ->
//! final URL path (percent-decoded) -> `download` + extension from the MIME type ->
//! `download`. The result is always passed through [`sanitize`].
//!
//! The sanitizer is deliberately a pure function so it can be property-tested
//! (`tests/m1_filename.rs`) and reused unchanged by collision handling.

use std::path::{Path, PathBuf};

use percent_encoding::percent_decode_str;
use unicode_normalization::UnicodeNormalization;
use url::Url;

use crate::DownloadError;

/// Used when nothing usable can be derived from the request.
const FALLBACK: &str = "download";
/// Hard cap for a single path component in bytes (NTFS and APFS both allow 255).
const MAX_BYTES: usize = 255;
/// Characters that are illegal in a path component on Windows; macOS rejects `:` too.
/// They are replaced rather than dropped so the name stays recognizable.
const ILLEGAL: [char; 9] = ['<', '>', ':', '"', '/', '\\', '|', '?', '*'];
/// Windows device names. Reserved as a whole component prefix: `CON.txt` is the device.
const RESERVED_STEMS: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Resolve the file name for a download. The result is always sanitized and never empty.
pub fn resolve_filename(
    content_disposition: Option<&str>,
    final_url: &Url,
    content_type: Option<&str>,
) -> String {
    if let Some(cd) = content_disposition {
        if let Some(raw) = extended_filename(cd).or_else(|| plain_filename(cd))
            && let Some(name) = usable_basename(&raw)
        {
            return sanitize(&name);
        }
    }
    if let Some(raw) = last_path_segment(final_url)
        && let Some(name) = usable_basename(&raw)
    {
        return sanitize(&name);
    }
    if let Some(ext) = extension_for_mime(content_type) {
        return sanitize(&format!("{FALLBACK}.{ext}"));
    }
    sanitize(FALLBACK)
}

/// The filename the server sent in `Content-Disposition`, sanitized, or `None` when the header
/// carries no usable `filename`/`filename*`. Unlike [`resolve_filename`], this never falls back to
/// the URL or the MIME type: the late-name prompt is only about a name the server actually
/// chose.
pub fn server_filename(content_disposition: &str) -> Option<String> {
    extended_filename(content_disposition)
        .or_else(|| plain_filename(content_disposition))
        .and_then(|raw| usable_basename(&raw))
        .map(|name| sanitize(&name))
}

/// Make `name` safe as a single path component on Windows and macOS: no path
/// separators or traversal, no illegal characters, no reserved device names, no
/// trailing dots or spaces, at most 255 UTF-8 bytes, never empty.
/// Idempotent: `sanitize(sanitize(x)) == sanitize(x)`.
pub fn sanitize(name: &str) -> String {
    // Illegal and control characters become `_` so the name keeps its shape and its length
    // stays predictable for the byte budget below.
    let mapped: String = name
        .chars()
        .map(|c| {
            if ILLEGAL.contains(&c) || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();

    // APFS/HFS+ store what we give them; NTFS is comparison-insensitive. Normalizing to NFC
    // (plan 4.3) keeps the bytes identical across volumes and makes collisions predictable.
    let normalized: String = mapped.nfc().collect();

    let trimmed = strip_trailing_junk(&normalized);
    let mut out = if trimmed.is_empty() {
        FALLBACK.to_string()
    } else {
        trimmed.to_string()
    };

    if is_reserved_stem(&out) {
        out.insert(0, '_');
    }

    // Truncate last: the prefix must survive so the reserved-name fix stays idempotent.
    let capped = cap_to_bytes(&out, MAX_BYTES);
    let capped = strip_trailing_junk(&capped);
    if capped.is_empty() {
        FALLBACK.to_string()
    } else {
        capped.to_string()
    }
}

// ------------------------------------------------------------------ Content-Disposition

/// True when a `Content-Disposition` value's type is `attachment`; parameters are ignored.
/// The type is the server's statement that the body is a file to save, not a page to render.
pub fn is_attachment(header: Option<&str>) -> bool {
    header
        .and_then(|value| value.split(';').next())
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("attachment"))
}

/// Split a header value into `(name, value)` parameters, honouring double quotes.
fn disposition_params(header: &str) -> Vec<(String, String)> {
    let mut params = Vec::new();
    let mut rest = header;
    // The disposition type itself (`attachment`) is not a parameter; drop everything before
    // the first `;` so `filename=` is not confused with it.
    if let Some(idx) = rest.find(';') {
        rest = &rest[idx + 1..];
    } else {
        return params;
    }

    let mut chars = rest.chars().peekable();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace() || *c == ';') {
            chars.next();
        }
        let mut name = String::new();
        while let Some(&c) = chars.peek() {
            if c == '=' || c == ';' {
                break;
            }
            name.push(c);
            chars.next();
        }
        if chars.peek() != Some(&'=') {
            if name.is_empty() {
                break;
            }
            continue;
        }
        chars.next(); // consume '='

        let mut value = String::new();
        if chars.peek() == Some(&'"') {
            chars.next();
            while let Some(c) = chars.next() {
                match c {
                    '\\' => {
                        if let Some(escaped) = chars.next() {
                            value.push(escaped);
                        }
                    }
                    '"' => break,
                    _ => value.push(c),
                }
            }
        } else {
            while let Some(&c) = chars.peek() {
                if c == ';' {
                    break;
                }
                value.push(c);
                chars.next();
            }
        }
        params.push((name.trim().to_string(), value.trim().to_string()));
    }
    params
}

/// RFC 5987/8187 `filename*`: `charset'language'percent-encoded-value`.
fn extended_filename(header: &str) -> Option<String> {
    let (_, raw) = disposition_params(header)
        .into_iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("filename*"))?;

    let mut parts = raw.splitn(3, '\'');
    let charset = parts.next()?.trim();
    let _language = parts.next()?;
    let encoded = parts.next()?;
    let bytes = percent_decode_str(encoded).collect::<Vec<u8>>();

    if charset.eq_ignore_ascii_case("utf-8") || charset.is_empty() {
        // Lossy: a broken sequence must not abort the download, it just costs us the accents.
        Some(String::from_utf8_lossy(&bytes).into_owned())
    } else if charset.eq_ignore_ascii_case("iso-8859-1") || charset.eq_ignore_ascii_case("latin1") {
        Some(bytes.iter().map(|&b| b as char).collect())
    } else {
        None
    }
}

/// Plain `filename`, quoted or not.
fn plain_filename(header: &str) -> Option<String> {
    let (_, value) = disposition_params(header)
        .into_iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("filename"))?;
    Some(value)
}

// ------------------------------------------------------------------ URL and MIME

/// Last non-empty path segment, percent-decoded. The query and fragment are never included.
fn last_path_segment(url: &Url) -> Option<String> {
    url.path_segments()
        .and_then(|mut segments| segments.next_back())
        .filter(|segment| !segment.is_empty())
        // Decoded before the basename guard runs, so `%2F` is caught like a literal `/`.
        .map(|segment| {
            String::from_utf8_lossy(&percent_decode_str(segment).collect::<Vec<u8>>()).into_owned()
        })
}

/// Extension implied by a `Content-Type`, ignoring any parameters.
fn extension_for_mime(content_type: Option<&str>) -> Option<String> {
    let mime = content_type?.split(';').next()?.trim().to_ascii_lowercase();
    // Generic binary says nothing about the file; guessing would hand out `.aaf` and friends.
    if mime.is_empty() || mime == "application/octet-stream" {
        return None;
    }
    let extensions = mime_guess::get_mime_extensions_str(&mime)?;
    extensions
        .iter()
        .find(|ext| !ext.is_empty())
        .map(|ext| (*ext).to_string())
}

// ------------------------------------------------------------------ shared helpers

/// Reduce a candidate to its last path component so `../../evil.txt` cannot escape the
/// destination directory. Returns `None` when nothing usable is left.
fn usable_basename(raw: &str) -> Option<String> {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("").trim();
    if base.is_empty() || base == "." || base == ".." {
        None
    } else {
        Some(base.to_string())
    }
}

fn strip_trailing_junk(s: &str) -> &str {
    s.trim_end_matches(['.', ' '])
}

/// A component whose text before the first `.` is a device name, e.g. `CON.txt`.
fn is_reserved_stem(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    RESERVED_STEMS.contains(&stem.as_str())
}

/// Shorten `s` to at most `max` bytes on a UTF-8 boundary, keeping the extension.
fn cap_to_bytes(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    // A leading-dot name (`.gitignore`) has no extension to preserve.
    if let Some(dot) = s.rfind('.').filter(|&i| i > 0)
        && let Some(ext) = s.get(dot..)
        && ext.len() < max
    {
        let head = floor_char_boundary(&s[..dot], max - ext.len());
        if !head.is_empty() {
            return format!("{head}{ext}");
        }
    }
    floor_char_boundary(s, max).to_string()
}

/// Longest prefix of `s` that is at most `max` bytes and ends on a char boundary.
fn floor_char_boundary(s: &str, max: usize) -> &str {
    if max >= s.len() {
        return s;
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Pick a destination that does not exist yet, appending `_n` before the extension.
/// For example, `archive.zip` becomes `archive_2.zip`, then `archive_3.zip`; the plain name counts
/// as number one, so the walk starts at 2.
/// The check is case-insensitive so the result matches Windows and default macOS volumes.
///
/// Public because the file-exists dialog shows the same name the publisher would pick
/// (ADR-0018 decision 1: the check reports the first free `_n` name, and AF3b pins it).
pub async fn free_destination(
    dest_dir: &Path,
    file_name: &str,
) -> Result<(PathBuf, String), DownloadError> {
    free_destination_avoiding(dest_dir, file_name, &[]).await
}

/// [`free_destination`], but `reserved` names count as taken even though nothing is on disk yet.
///
/// The caller passes the file names unfinished downloads of ours will publish to (ADR-0020):
/// their bytes live in `<job id>.anchor`, so a directory listing cannot see them, and a numbered
/// duplicate that landed on one would race that job for the same target at publish time.
pub async fn free_destination_avoiding(
    dest_dir: &Path,
    file_name: &str,
    reserved: &[String],
) -> Result<(PathBuf, String), DownloadError> {
    let mut taken: Vec<String> = Vec::new();
    let mut entries = tokio::fs::read_dir(dest_dir)
        .await
        .map_err(|e| DownloadError::Io(e.to_string()))?;
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|e| DownloadError::Io(e.to_string()))?
    {
        taken.push(entry.file_name().to_string_lossy().to_lowercase());
    }

    let is_free = |name: &str| {
        let lower = name.to_lowercase();
        !taken.contains(&lower) && !reserved.iter().any(|r| r.eq_ignore_ascii_case(&lower))
    };

    if is_free(file_name) {
        return Ok((dest_dir.join(file_name), file_name.to_string()));
    }

    let path = Path::new(file_name);
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| file_name.to_string());
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();

    for n in 2..10_000u32 {
        let candidate = format!("{stem}_{n}{ext}");
        if is_free(&candidate) {
            return Ok((dest_dir.join(&candidate), candidate));
        }
    }
    Err(DownloadError::Io("no free file name available".into()))
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn attachment_type_ignores_case_and_parameters() {
        assert!(is_attachment(Some("attachment; filename=\"a.zip\"")));
        assert!(is_attachment(Some("ATTACHMENT")));
        assert!(!is_attachment(Some("inline; filename=\"a.zip\"")));
        assert!(!is_attachment(Some("")));
        assert!(!is_attachment(None));
    }

    #[test]
    fn params_survive_quotes_and_semicolons() {
        let params = disposition_params("attachment; filename=\"a;b.pdf\"; filename*=UTF-8''c.pdf");
        assert_eq!(params.len(), 2);
        assert_eq!(params[0], ("filename".to_string(), "a;b.pdf".to_string()));
        assert_eq!(
            params[1],
            ("filename*".to_string(), "UTF-8''c.pdf".to_string())
        );
    }

    #[test]
    fn escaping_inside_quotes_is_undone() {
        let params = disposition_params(r#"attachment; filename="a\"b.txt""#);
        assert_eq!(params[0].1, "a\"b.txt");
    }

    #[test]
    fn no_parameters_yields_nothing() {
        assert!(disposition_params("attachment").is_empty());
        assert!(disposition_params("").is_empty());
    }

    #[test]
    fn server_filename_reads_only_the_disposition() {
        assert_eq!(
            server_filename("attachment; filename=\"report.docx\""),
            Some("report.docx".to_string())
        );
        assert_eq!(
            server_filename("attachment; filename*=UTF-8''%D9%85%D9%84%D9%81.bin"),
            Some("ملف.bin".to_string())
        );
        assert_eq!(server_filename("attachment"), None);
        // A path can never escape the destination through the late-name path.
        assert_eq!(
            server_filename("attachment; filename=\"../../escaped.txt\""),
            Some("escaped.txt".to_string())
        );
    }

    #[test]
    fn octet_stream_has_no_extension() {
        assert_eq!(extension_for_mime(Some("application/octet-stream")), None);
        assert_eq!(
            extension_for_mime(Some("application/pdf; charset=binary")),
            Some("pdf".to_string())
        );
    }

    #[test]
    fn truncation_never_splits_a_character() {
        // Two-byte characters: a naive byte cut would produce invalid UTF-8.
        let name = "\u{0627}".repeat(200);
        let capped = cap_to_bytes(&name, MAX_BYTES);
        assert!(capped.len() <= MAX_BYTES);
        assert!(std::str::from_utf8(capped.as_bytes()).is_ok());
    }
}
