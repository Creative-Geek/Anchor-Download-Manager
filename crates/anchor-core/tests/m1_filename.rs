//! M1 scenario B2 (filenames) and the sanitizer property tests (plan 4.3 step 3, 9.6).
//!
//! WRITTEN BEFORE THE IMPLEMENTATION. Expected to FAIL until M1 is implemented.
//! Design decisions pinned here are marked "DECISION" so the reviewer can veto them.

use anchor_core::filename::{resolve_filename, sanitize};
use proptest::prelude::*;
use url::Url;

fn name(cd: Option<&str>, url: &str, ct: Option<&str>) -> String {
    resolve_filename(cd, &Url::parse(url).unwrap(), ct)
}

const RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// The rules every produced name must satisfy, on both Windows and macOS.
fn assert_safe(n: &str) {
    assert!(!n.is_empty(), "empty name");
    assert!(n.len() <= 255, "too long: {} bytes", n.len());
    for bad in ['<', '>', ':', '"', '/', '\\', '|', '?', '*'] {
        assert!(!n.contains(bad), "illegal char {bad:?} in {n:?}");
    }
    assert!(!n.chars().any(|c| c.is_control()), "control char in {n:?}");
    assert!(
        !n.ends_with('.') && !n.ends_with(' '),
        "trailing dot/space: {n:?}"
    );
    assert!(n != "." && n != "..", "dot name");
    let stem = n.split('.').next().unwrap_or("").to_ascii_uppercase();
    assert!(
        !RESERVED.contains(&stem.as_str()),
        "reserved device name: {n:?}"
    );
}

// ------------------------------------------------ resolution order (B2)

#[test]
fn rfc5987_utf8_arabic_filename() {
    // "ملف.bin"
    let n = name(
        Some("attachment; filename*=UTF-8''%D9%85%D9%84%D9%81.bin"),
        "http://h/x",
        None,
    );
    assert_eq!(n, "ملف.bin");
}

#[test]
fn rfc5987_utf8_emoji_filename() {
    let n = name(
        Some("attachment; filename*=UTF-8''%F0%9F%93%A6.zip"),
        "http://h/x",
        None,
    );
    assert_eq!(n, "📦.zip");
}

#[test]
fn filename_star_wins_over_plain_filename() {
    let n = name(
        Some("attachment; filename=\"fallback.bin\"; filename*=UTF-8''real%20name.bin"),
        "http://h/x",
        None,
    );
    assert_eq!(n, "real name.bin");
}

#[test]
fn plain_quoted_and_unquoted_filename() {
    assert_eq!(
        name(
            Some("attachment; filename=\"report.pdf\""),
            "http://h/x",
            None
        ),
        "report.pdf"
    );
    assert_eq!(
        name(Some("attachment; filename=report2.pdf"), "http://h/x", None),
        "report2.pdf"
    );
}

#[test]
fn url_path_is_percent_decoded_when_no_header() {
    assert_eq!(
        name(
            None,
            "http://h/dir/archive%20v2.tar.gz?token=abc#frag",
            None
        ),
        "archive v2.tar.gz",
        "query and fragment must not leak into the name"
    );
}

#[test]
fn url_with_arabic_percent_encoding() {
    assert_eq!(
        name(None, "http://h/%D9%85%D9%84%D9%81.txt", None),
        "ملف.txt"
    );
}

/// DECISION: with no usable name, the base is `download` and the extension comes from the MIME type.
#[test]
fn mime_derived_extension_when_url_has_no_name() {
    assert_eq!(
        name(None, "http://h/", Some("application/pdf")),
        "download.pdf"
    );
    assert_eq!(
        name(None, "http://h/dl/", Some("application/zip")),
        "download.zip"
    );
}

#[test]
fn fallback_is_plain_download() {
    assert_eq!(name(None, "http://h/", None), "download");
    assert_eq!(
        name(None, "http://h/", Some("application/octet-stream")),
        "download"
    );
}

#[test]
fn mime_parameters_are_ignored() {
    assert_eq!(
        name(None, "http://h/", Some("application/pdf; charset=binary")),
        "download.pdf"
    );
}

// ------------------------------------------------ hostile input (B2)

/// DECISION: a path traversal attempt keeps only the last component.
#[test]
fn traversal_in_content_disposition_is_reduced_to_basename() {
    for cd in [
        "attachment; filename=\"../../evil.txt\"",
        "attachment; filename=\"..\\\\..\\\\evil.txt\"",
        "attachment; filename*=UTF-8''..%2F..%2Fevil.txt",
        "attachment; filename=\"/etc/evil.txt\"",
        "attachment; filename=\"C:\\\\Windows\\\\evil.txt\"",
    ] {
        let n = name(Some(cd), "http://h/x", None);
        assert_eq!(n, "evil.txt", "for {cd}");
    }
}

#[test]
fn traversal_in_url_is_reduced_to_basename() {
    assert_eq!(
        name(None, "http://h/a/..%2F..%2Fevil.txt", None),
        "evil.txt"
    );
}

/// DECISION: illegal characters become `_`.
#[test]
fn illegal_characters_are_replaced_with_underscore() {
    assert_eq!(sanitize("a<b>c:d\"e|f?g*h.txt"), "a_b_c_d_e_f_g_h.txt");
}

/// DECISION: reserved Windows device names get a leading underscore (extension is irrelevant to Windows).
#[test]
fn reserved_device_names_get_a_leading_underscore() {
    assert_eq!(sanitize("CON.txt"), "_CON.txt");
    assert_eq!(sanitize("nul"), "_nul");
    assert_eq!(sanitize("com1.log"), "_com1.log");
    assert_eq!(sanitize("LPT9"), "_LPT9");
    // not reserved: only the exact device stems are
    assert_eq!(sanitize("console.txt"), "console.txt");
    assert_eq!(sanitize("COM10.txt"), "COM10.txt");
}

#[test]
fn trailing_dots_and_spaces_are_stripped() {
    assert_eq!(sanitize("file.txt. . "), "file.txt");
    assert_eq!(sanitize("name   "), "name");
}

#[test]
fn empty_or_dot_only_names_fall_back_to_download() {
    assert_eq!(sanitize(""), "download");
    assert_eq!(sanitize("..."), "download");
    assert_eq!(sanitize(".."), "download");
    assert_eq!(sanitize("   "), "download");
}

/// DECISION: over-long names are truncated on a UTF-8 boundary, keeping the extension.
#[test]
fn long_names_are_truncated_keeping_extension_and_utf8_validity() {
    let long = format!("{}.tar.gz", "ا".repeat(300)); // Arabic letter = 2 bytes each
    let n = sanitize(&long);
    assert!(n.len() <= 255, "len {}", n.len());
    assert!(n.ends_with(".gz"), "extension lost: {n:?}");
    assert!(std::str::from_utf8(n.as_bytes()).is_ok());
    assert_safe(&n);
}

#[test]
fn normal_unicode_names_are_untouched() {
    for ok in [
        "ملف.bin",
        "📦.zip",
        "日本語のファイル.pdf",
        "plain.txt",
        "name with spaces.doc",
    ] {
        assert_eq!(sanitize(ok), ok);
    }
}

/// DECISION: names are normalized to NFC so APFS/HFS+ and NTFS agree on the bytes (plan 4.3).
#[test]
fn unicode_is_normalized_to_nfc() {
    let nfd = "e\u{0301}.txt"; // e + combining acute
    assert_eq!(sanitize(nfd), "\u{00e9}.txt");
}

// ------------------------------------------------ properties (plan 9.6)

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    /// Whatever goes in, what comes out is always safe.
    #[test]
    fn sanitize_output_is_always_safe(input in any::<String>()) {
        assert_safe(&sanitize(&input));
    }

    /// Nastier inputs on purpose: separators, dots, reserved words, controls, emoji.
    #[test]
    fn sanitize_is_safe_for_hostile_alphabets(
        input in proptest::collection::vec(
            prop_oneof![
                Just("..".to_string()), Just("/".to_string()), Just("\\".to_string()),
                Just("CON".to_string()), Just("nul".to_string()), Just(".".to_string()),
                Just(" ".to_string()), Just("\u{0}".to_string()), Just("📦".to_string()),
                Just("a".to_string()), Just(":".to_string()), Just("é".to_string()),
            ], 0..40).prop_map(|v| v.concat())
    ) {
        assert_safe(&sanitize(&input));
    }

    #[test]
    fn sanitize_is_idempotent(input in any::<String>()) {
        let once = sanitize(&input);
        prop_assert_eq!(sanitize(&once), once);
    }

    /// The full resolver never produces an unsafe name either, for arbitrary header values and URL paths.
    #[test]
    fn resolve_filename_output_is_always_safe(
        cd in proptest::option::of(any::<String>()),
        path in "[ -~]{0,60}",
        ct in proptest::option::of("[ -~]{0,30}"),
    ) {
        let url = Url::parse("http://h/").unwrap().join(&path).unwrap_or_else(|_| Url::parse("http://h/").unwrap());
        assert_safe(&resolve_filename(cd.as_deref(), &url, ct.as_deref()));
    }
}
