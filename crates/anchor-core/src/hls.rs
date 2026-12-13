//! HLS (`.m3u8` master/media playlists and numbered `.ts` streams) helpers.
//!
//! Covers manifest parsing, sequential `.ts` segment pattern normalization, and
//! rotating `Set-Cookie` forwarding across consecutive segment requests.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use reqwest::header::{HeaderMap, SET_COOKIE};
use tokio::io::AsyncReadExt;
use url::Url;

use crate::DownloadError;

const HLS_MIMES: &[&str] = &[
    "application/vnd.apple.mpegurl",
    "application/x-mpegurl",
    "audio/mpegurl",
    "audio/x-mpegurl",
];

const BLOCKED_M3U8_MIMES: &[&str] = &[
    "text/html",
    "application/xhtml+xml",
    "application/json",
    "text/javascript",
    "application/javascript",
    "text/css",
];

const TS_HINT_WORDS: &[&str] = &[
    "seg", "segment", "chunk", "part", "frag", "media", "video", "stream", "clip", "ts",
];

const TS_DIR_HINTS: &[&str] = &[
    "/stream", "/hls", "/seg", "/video", "/videos", "/media", "/chunk", "/live",
];

fn mime_essence(content_type: Option<&str>) -> String {
    content_type
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

fn url_extension(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url).ok()?;
    let last = parsed.path_segments()?.next_back()?;
    let (_, ext) = last.rsplit_once('.')?;
    let lower = ext.trim().to_ascii_lowercase();
    (!lower.is_empty()).then_some(lower)
}

/// True when `url` or `content_type` identifies an HLS `.m3u8`/`.m3u` playlist.
///
/// Mirrors extension rules: accepts `.m3u8`/`.m3u` even when a CDN serves it as
/// `text/plain` or `application/octet-stream`, while still rejecting HTML/JSON/JS pages.
pub fn is_m3u8_url_or_mime(url: &str, content_type: Option<&str>) -> bool {
    let mime = mime_essence(content_type);
    if HLS_MIMES.contains(&mime.as_str()) {
        return true;
    }
    if !mime.is_empty()
        && (BLOCKED_M3U8_MIMES.contains(&mime.as_str()) || mime.starts_with("image/"))
    {
        return false;
    }
    matches!(url_extension(url).as_deref(), Some("m3u8") | Some("m3u"))
}

/// True when a download source is an HLS playlist or a numbered `.ts` segment stream.
pub fn is_hls_source(url: &str, content_type: Option<&str>) -> bool {
    if is_m3u8_url_or_mime(url, content_type) {
        return true;
    }
    let mime = mime_essence(content_type);
    if BLOCKED_M3U8_MIMES.contains(&mime.as_str())
        || mime == "text/typescript"
        || mime == "application/typescript"
        || mime == "text/plain"
    {
        return false;
    }
    TsSegmentPattern::parse(url).is_some()
}

/// Parsed sequential MPEG-TS segment naming pattern (for example
/// `https://sprints.ai/gcs-media/videos/1791030133/stream_0/segment-02.ts`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TsSegmentPattern {
    pub prefix_url: String,
    pub suffix_url: String,
    pub start_index: u64,
    pub pad_width: usize,
}

impl TsSegmentPattern {
    /// Parses a numbered `.ts` segment URL and normalizes `start_index` to `0` (if index was `0`)
    /// or `1` (if index was `>= 1`), preserving zero-padding width and query string.
    pub fn parse(raw_url: &str) -> Option<Self> {
        let parsed = Url::parse(raw_url).ok()?;
        if parsed.scheme() != "http" && parsed.scheme() != "https" {
            return None;
        }
        let path = parsed.path();
        let (dir_path, file_name) = path.rsplit_once('/')?;
        let dot_pos = file_name.rfind('.')?;
        let (stem, ext) = file_name.split_at(dot_pos);
        if !ext.eq_ignore_ascii_case(".ts") {
            return None;
        }
        let digit_start = stem
            .rfind(|c: char| !c.is_ascii_digit())
            .map_or(0, |idx| idx + 1);
        if digit_start >= stem.len() {
            return None;
        }
        let (prefix, digits) = stem.split_at(digit_start);
        let parsed_index: u64 = digits.parse().ok()?;

        let trimmed_prefix = prefix
            .trim_end_matches(['-', '_', '.'])
            .to_ascii_lowercase();
        let lower_dir = format!("{dir_path}/").to_ascii_lowercase();
        let has_leading_zero = digits.len() > 1 && digits.starts_with('0');
        let looks_like_segment = trimmed_prefix.is_empty()
            || TS_HINT_WORDS.iter().any(|w| trimmed_prefix.ends_with(w))
            || TS_DIR_HINTS.iter().any(|h| lower_dir.contains(h))
            || has_leading_zero;
        if !looks_like_segment {
            return None;
        }

        let start_index = if parsed_index == 0 { 0 } else { 1 };
        let origin_end = parsed[..url::Position::BeforePath].len();
        let origin = &parsed.as_str()[..origin_end];
        let prefix_url = format!("{origin}{dir_path}/{prefix}");
        let mut suffix_url = ext.to_string();
        if let Some(q) = parsed.query() {
            suffix_url.push('?');
            suffix_url.push_str(q);
        }

        Some(Self {
            prefix_url,
            suffix_url,
            start_index,
            pad_width: digits.len(),
        })
    }

    pub fn url_for_index(&self, index: u64) -> String {
        let digits = format!("{index:0width$}", width = self.pad_width);
        format!("{}{digits}{}", self.prefix_url, self.suffix_url)
    }

    pub fn first_segment_url(&self) -> String {
        self.url_for_index(self.start_index)
    }
}

/// Variant entry in a master `#EXTM3U` playlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct M3u8Variant {
    pub url: String,
    pub bandwidth: u64,
    pub width: u32,
    pub height: u32,
}

/// Single media fragment parsed from an HLS playlist (or synthesized for numbered `.ts`).
#[derive(Debug, Clone, PartialEq)]
pub struct HlsFragment {
    pub url: String,
    pub duration_secs: Option<f64>,
    pub byte_range: Option<(u64, u64)>,
}

/// Parsed `#EXTM3U` playlist.
#[derive(Debug, Clone, PartialEq)]
pub enum M3u8Playlist {
    Master(Vec<M3u8Variant>),
    Media {
        fragments: Vec<HlsFragment>,
        total_duration_secs: Option<f64>,
        encrypted: bool,
    },
}

fn parse_m3u8_attributes(raw: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i] == b',' || bytes[i] == b' ') {
            i += 1;
        }
        let key_start = i;
        while i < bytes.len() && bytes[i] != b'=' {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let key = raw[key_start..i].trim().to_ascii_uppercase();
        i += 1; // skip '='
        let val = if i < bytes.len() && bytes[i] == b'"' {
            i += 1;
            let val_start = i;
            while i < bytes.len() && bytes[i] != b'"' {
                i += 1;
            }
            let s = raw[val_start..i].to_string();
            if i < bytes.len() {
                i += 1;
            }
            s
        } else {
            let val_start = i;
            while i < bytes.len() && bytes[i] != b',' {
                i += 1;
            }
            raw[val_start..i].trim().to_string()
        };
        if !key.is_empty() {
            map.insert(key, val);
        }
    }
    map
}

fn parse_resolution(raw: Option<&String>) -> (u32, u32) {
    let Some(s) = raw else {
        return (0, 0);
    };
    let Some((w, h)) = s.trim().split_once(['x', 'X']) else {
        return (0, 0);
    };
    (w.parse().unwrap_or(0), h.parse().unwrap_or(0))
}

/// Parses an HLS master or media playlist against `base_url`.
pub fn parse_m3u8(text: &str, base_url: &Url) -> Result<M3u8Playlist, DownloadError> {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let is_playlist = lines.iter().any(|l| {
        l.starts_with("#EXTM3U") || l.starts_with("#EXT-X-STREAM-INF:") || l.starts_with("#EXTINF:")
    });
    if !is_playlist {
        return Err(DownloadError::NotTheFile(
            "Expected an HLS #EXTM3U playlist, but the server sent something else.".into(),
        ));
    }

    let has_stream_inf = lines.iter().any(|l| l.starts_with("#EXT-X-STREAM-INF:"));
    if has_stream_inf {
        let mut variants = Vec::new();
        let mut pending: Option<HashMap<String, String>> = None;
        for line in lines {
            if let Some(rest) = line.strip_prefix("#EXT-X-STREAM-INF:") {
                pending = Some(parse_m3u8_attributes(rest));
                continue;
            }
            if line.starts_with('#') {
                continue;
            }
            if let Some(attrs) = pending.take()
                && let Ok(resolved) = base_url.join(line)
            {
                let bandwidth = attrs
                    .get("BANDWIDTH")
                    .or_else(|| attrs.get("AVERAGE-BANDWIDTH"))
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
                let (width, height) = parse_resolution(attrs.get("RESOLUTION"));
                variants.push(M3u8Variant {
                    url: resolved.to_string(),
                    bandwidth,
                    width,
                    height,
                });
            }
        }
        variants.sort_by(|a, b| {
            let tier = |v: &M3u8Variant| {
                if v.width > 0 && v.height > 0 {
                    v.width.min(v.height)
                } else {
                    v.height.max(v.width)
                }
            };
            tier(b)
                .cmp(&tier(a))
                .then_with(|| b.bandwidth.cmp(&a.bandwidth))
        });
        if variants.is_empty() {
            return Err(DownloadError::NotTheFile(
                "HLS master playlist contained no playable stream variants.".into(),
            ));
        }
        return Ok(M3u8Playlist::Master(variants));
    }

    let mut fragments = Vec::new();
    let mut encrypted = false;
    let mut pending_duration: Option<f64> = None;
    let mut pending_byte_range: Option<(u64, u64)> = None;
    let mut last_byte_range_end: u64 = 0;
    let mut duration_sum: f64 = 0.0;
    let mut has_duration = false;

    for line in lines {
        if let Some(rest) = line.strip_prefix("#EXT-X-KEY:") {
            let attrs = parse_m3u8_attributes(rest);
            if let Some(method) = attrs.get("METHOD")
                && !method.trim().eq_ignore_ascii_case("NONE")
                && !method.trim().is_empty()
            {
                encrypted = true;
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXTINF:") {
            let secs_str = rest.split(',').next().unwrap_or("").trim();
            if let Ok(secs) = secs_str.parse::<f64>()
                && secs.is_finite()
                && secs >= 0.0
            {
                pending_duration = Some(secs);
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-BYTERANGE:") {
            if let Some(br) = parse_byterange(rest.trim(), last_byte_range_end) {
                last_byte_range_end = br.0.saturating_add(br.1);
                pending_byte_range = Some(br);
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-MAP:") {
            let attrs = parse_m3u8_attributes(rest);
            if let Some(uri) = attrs.get("URI")
                && let Ok(resolved) = base_url.join(uri)
            {
                let byte_range = attrs
                    .get("BYTERANGE")
                    .and_then(|s| parse_byterange(s.trim(), 0));
                fragments.push(HlsFragment {
                    url: resolved.to_string(),
                    duration_secs: None,
                    byte_range,
                });
            }
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        if let Ok(resolved) = base_url.join(line) {
            let duration_secs = pending_duration.take();
            if let Some(d) = duration_secs {
                duration_sum += d;
                has_duration = true;
            }
            let byte_range = pending_byte_range.take();
            fragments.push(HlsFragment {
                url: resolved.to_string(),
                duration_secs,
                byte_range,
            });
        } else {
            pending_duration = None;
            pending_byte_range = None;
        }
    }

    if fragments.is_empty() {
        return Err(DownloadError::NotTheFile(
            "HLS playlist contained no downloadable media segments.".into(),
        ));
    }

    Ok(M3u8Playlist::Media {
        fragments,
        total_duration_secs: has_duration.then_some(duration_sum),
        encrypted,
    })
}

fn parse_byterange(raw: &str, prev_end: u64) -> Option<(u64, u64)> {
    let (len_str, off_opt) = match raw.split_once('@') {
        Some((len_s, off_s)) => (len_s.trim(), Some(off_s.trim())),
        None => (raw.trim(), None),
    };
    let len = len_str.parse::<u64>().ok().filter(|&n| n > 0)?;
    let offset = match off_opt {
        Some(off_s) => off_s.parse::<u64>().ok()?,
        None => prev_end,
    };
    Some((offset, len))
}

/// Remuxes an MPEG-TS stream in `part_path` into a faststart MP4 container when `file_name` ends
/// in `.mp4` and `part_path` starts with an MPEG-TS sync byte (`0x47`). Returns the new length if
/// remuxing succeeded; falls back quietly to `None` if `ffmpeg` is missing or declines the stream.
pub(crate) async fn maybe_remux_ts_to_mp4(part_path: &Path, file_name: &str) -> Option<u64> {
    if !file_name.to_ascii_lowercase().ends_with(".mp4") {
        return None;
    }
    let mut header = [0u8; 1];
    let mut f = tokio::fs::File::open(part_path).await.ok()?;
    if f.read_exact(&mut header).await.is_err() || header[0] != 0x47 {
        return None;
    }
    drop(f);

    let remux_path: PathBuf = {
        let mut os = part_path.as_os_str().to_os_string();
        os.push(".remux.mp4");
        PathBuf::from(os)
    };

    let mut cmd = tokio::process::Command::new("ffmpeg");
    cmd.arg("-y")
        .arg("-loglevel")
        .arg("error")
        .arg("-i")
        .arg(part_path)
        .arg("-c")
        .arg("copy")
        .arg("-bsf:a")
        .arg("aac_adtstoasc")
        .arg("-movflags")
        .arg("+faststart")
        .arg(&remux_path);

    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let output = match cmd.output().await {
        Ok(out) => out,
        Err(e) => {
            tracing::warn!("ffmpeg remux unavailable ({e}); publishing MPEG-TS stream as-is");
            let _ = tokio::fs::remove_file(&remux_path).await;
            return None;
        }
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        tracing::warn!(
            "ffmpeg remux failed ({}); publishing MPEG-TS stream as-is",
            stderr.trim()
        );
        let _ = tokio::fs::remove_file(&remux_path).await;
        return None;
    }

    let Ok(meta) = tokio::fs::metadata(&remux_path).await else {
        return None;
    };
    let new_len = meta.len();
    if new_len == 0 {
        let _ = tokio::fs::remove_file(&remux_path).await;
        return None;
    }

    if let Err(e) = tokio::fs::rename(&remux_path, part_path).await {
        tracing::warn!("failed to swap remuxed mp4 into part file ({e}); keeping TS stream");
        let _ = tokio::fs::remove_file(&remux_path).await;
        return None;
    }

    Some(new_len)
}

/// Replaces the extension of an HLS manifest or TS filename (`.m3u8`, `.m3u`, `.ts`) with `.mp4`.
pub fn normalize_hls_filename(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return "video.mp4".to_string();
    }
    if let Some((stem, ext)) = trimmed.rsplit_once('.')
        && !stem.is_empty()
        && (ext.eq_ignore_ascii_case("m3u8")
            || ext.eq_ignore_ascii_case("m3u")
            || ext.eq_ignore_ascii_case("ts"))
    {
        return format!("{stem}.mp4");
    }
    trimmed.to_string()
}

/// Updates the `Cookie` header inside `headers` with any `Set-Cookie` pairs from `response_headers`.
///
/// Preserves untouched cookies such as `cf_clearance` while updating rotating tokens like
/// `XSRF-TOKEN` and session cookies across consecutive segment fetches. Returns `true` if any
/// cookie value changed or was added.
pub fn merge_set_cookie_headers(
    headers: &mut Vec<(String, String)>,
    response_headers: &HeaderMap,
) -> bool {
    let raw_values: Vec<&str> = response_headers
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|val| val.to_str().ok())
        .collect();
    merge_set_cookie_values(headers, &raw_values)
}

/// Merges raw `Set-Cookie` header strings into the stored `Cookie` header without clobbering
/// unrelated cookies.
pub fn merge_set_cookie_values<S: AsRef<str>>(
    headers: &mut Vec<(String, String)>,
    raw_values: &[S],
) -> bool {
    let mut updates: Vec<(String, String)> = Vec::new();
    for val in raw_values {
        let pair = val.as_ref().split(';').next().unwrap_or("").trim();
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        if !key.is_empty() {
            updates.push((key.to_string(), val.to_string()));
        }
    }
    if updates.is_empty() {
        return false;
    }

    let mut ordered_keys: Vec<String> = Vec::new();
    let mut cookie_map: HashMap<String, String> = HashMap::new();

    if let Some((_, existing)) = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("cookie"))
    {
        for part in existing.split(';') {
            let trimmed = part.trim();
            if let Some((k, v)) = trimmed.split_once('=') {
                let key = k.trim().to_string();
                let val = v.trim().to_string();
                if !key.is_empty() && cookie_map.insert(key.clone(), val).is_none() {
                    ordered_keys.push(key);
                }
            }
        }
    }

    let mut changed = false;
    for (k, v) in updates {
        let prev = cookie_map.get(&k).cloned();
        if prev.as_deref() != Some(v.as_str()) {
            changed = true;
        }
        if prev.is_none() {
            ordered_keys.push(k.clone());
        }
        cookie_map.insert(k, v);
    }

    if !changed {
        return false;
    }

    let merged: Vec<String> = ordered_keys
        .into_iter()
        .filter_map(|k| cookie_map.get(&k).map(|v| format!("{k}={v}")))
        .collect();
    let merged_str = merged.join("; ");

    if let Some((_, existing)) = headers
        .iter_mut()
        .find(|(k, _)| k.eq_ignore_ascii_case("cookie"))
    {
        *existing = merged_str;
    } else {
        headers.push(("Cookie".to_string(), merged_str));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::HeaderValue;

    #[test]
    fn ts_segment_pattern_normalizes_sprints_url() {
        let pat = TsSegmentPattern::parse(
            "https://sprints.ai/gcs-media/videos/1791030133/stream_0/segment-02.ts?sig=1",
        )
        .expect("sprints TS segment must parse");
        assert_eq!(pat.start_index, 1);
        assert_eq!(pat.pad_width, 2);
        assert_eq!(
            pat.first_segment_url(),
            "https://sprints.ai/gcs-media/videos/1791030133/stream_0/segment-01.ts?sig=1"
        );
        assert_eq!(
            pat.url_for_index(12),
            "https://sprints.ai/gcs-media/videos/1791030133/stream_0/segment-12.ts?sig=1"
        );
    }

    #[test]
    fn ts_segment_pattern_rejects_plain_typescript_sources() {
        assert!(!is_hls_source(
            "https://example.com/src/app.ts",
            Some("application/typescript")
        ));
        assert!(TsSegmentPattern::parse("https://example.com/src/app.ts").is_none());
    }

    #[test]
    fn m3u8_url_accepts_text_plain_and_rejects_html() {
        assert!(is_m3u8_url_or_mime(
            "https://cdn.example.com/video/master.m3u8",
            Some("text/plain")
        ));
        assert!(!is_m3u8_url_or_mime(
            "https://cdn.example.com/video/master.m3u8",
            Some("text/html; charset=utf-8")
        ));
    }

    #[test]
    fn parse_m3u8_handles_master_and_media_playlists() {
        let base = Url::parse("https://cdn.example.com/videos/123/master.m3u8").unwrap();
        let master = parse_m3u8(
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=640x360\nlow/index.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1920x1080\nhigh/index.m3u8?a=1\n",
            &base,
        )
        .unwrap();
        let M3u8Playlist::Master(variants) = master else {
            panic!("expected master playlist");
        };
        assert_eq!(variants.len(), 2);
        assert_eq!(variants[0].height, 1080);
        assert_eq!(
            variants[0].url,
            "https://cdn.example.com/videos/123/high/index.m3u8?a=1"
        );

        let media_base = Url::parse(&variants[0].url).unwrap();
        let media = parse_m3u8(
            "#EXTM3U\n#EXTINF:5.0,\nsegment-01.ts\n#EXT-X-BYTERANGE:1024@512\n#EXTINF:4.5,\nsegment-02.ts\n#EXT-X-ENDLIST\n",
            &media_base,
        )
        .unwrap();
        assert_eq!(
            media,
            M3u8Playlist::Media {
                fragments: vec![
                    HlsFragment {
                        url: "https://cdn.example.com/videos/123/high/segment-01.ts".to_string(),
                        duration_secs: Some(5.0),
                        byte_range: None,
                    },
                    HlsFragment {
                        url: "https://cdn.example.com/videos/123/high/segment-02.ts".to_string(),
                        duration_secs: Some(4.5),
                        byte_range: Some((512, 1024)),
                    },
                ],
                total_duration_secs: Some(9.5),
                encrypted: false,
            }
        );
    }

    #[test]
    fn merge_set_cookie_updates_rotated_tokens_and_keeps_others() {
        let mut headers = vec![(
            "Cookie".to_string(),
            "cf_clearance=cf1; XSRF-TOKEN=old_xsrf; sprints_session=old_sess".to_string(),
        )];
        let mut resp = HeaderMap::new();
        resp.append(
            SET_COOKIE,
            HeaderValue::from_static("XSRF-TOKEN=new_xsrf; Path=/; HttpOnly"),
        );
        resp.append(
            SET_COOKIE,
            HeaderValue::from_static("sprints_session=new_sess; Path=/"),
        );
        assert!(merge_set_cookie_headers(&mut headers, &resp));
        assert_eq!(
            headers[0].1,
            "cf_clearance=cf1; XSRF-TOKEN=new_xsrf; sprints_session=new_sess"
        );
    }
}
