import { DEFAULT_EXCLUDED_DOMAINS, DEFAULT_INTERCEPT_EXTENSIONS, MIME_EXTENSION } from './defaults.js';
import { headerValue, dispositionFilename } from './headers.js';

// Split-archive parts such as file.r00 ... file.r999. Always matched, never user-editable.
const SPLIT_ARCHIVE_PART = /^r\d{2,3}$/;

// Stream manifests and media fragments never reach the engine, with or without an `attachment`
// disposition: they belong to the browser's media pipeline (routed to the floating video panel, not
// to a file download).
export const STREAM_MANIFEST_EXTENSIONS = ['m3u8', 'mpd', 'f4m', 'm4s', 'ts'];
export const STREAM_MANIFEST_MIME_TYPES = [
  'application/vnd.apple.mpegurl',
  'application/x-mpegurl',
  'video/x-mpegurl',
  'application/dash+xml',
  'video/mp2t',
  'audio/mp2t',
];

// Only intercept these HTTP response status codes.
const INTERCEPTABLE_STATUSES = [200, 206, 304];

function mimeEssence(value) {
  return String(value || '').split(';')[0].trim().toLowerCase();
}

/**
 * True when the item is a stream manifest or fragment (`.m3u8`, `.mpd`, `.f4m`, `.m4s`, `.ts`, or
 * a playlist/transport-stream MIME), read from any of its URL/name/MIME sources.
 *
 * @param {object} item
 * @param {string} [mime] - response Content-Type, when a response was captured
 * @returns {boolean}
 */
export function isStreamManifest(item, mime = '') {
  const mimes = [mimeEssence(mime), mimeEssence(item && item.mime)].filter(Boolean);
  if (mimes.some((m) => STREAM_MANIFEST_MIME_TYPES.includes(m))) return true;

  const extensions = [
    filenameExtension(item && item.filename),
    urlPathExtension((item && item.url) || ''),
    ...(item && item.finalUrl ? [urlPathExtension(item.finalUrl)] : []),
    ...urlQueryExtensions((item && item.url) || ''),
    ...(item && item.finalUrl ? urlQueryExtensions(item.finalUrl) : []),
  ];
  return extensions.some((ext) => ext && STREAM_MANIFEST_EXTENSIONS.includes(ext));
}

// Chrome re-creates unfinished downloads when the browser starts, and those items keep
// their original startTime. An item that began this much earlier than "now" is Chrome
// restoring its own queue, not a click the user just made, so it is left to the browser.
export const RESTORED_ITEM_AGE_MS = 15_000;

/**
 * Returns true when the host matches an excluded-domain rule (exact or subdomain).
 * Owner rules are always applied; `extraDomains` are user-configured additions.
 *
 * @param {string} url
 * @param {object} [settings]
 * @returns {boolean}
 */
export function isExcludedDomain(url, settings = {}) {
  let hostname;
  try {
    hostname = new URL(url).hostname.toLowerCase();
  } catch (_) {
    return false;
  }

  const extra = settings && Array.isArray(settings.excludedDomains) ? settings.excludedDomains : [];
  for (const rule of [...DEFAULT_EXCLUDED_DOMAINS, ...extra]) {
    const base = String(rule || '').toLowerCase().trim().replace(/^\*\./, '');
    if (base && (hostname === base || hostname.endsWith('.' + base))) {
      return true;
    }
  }
  return false;
}

/**
 * Returns true when the extension (no leading dot, any case) is on the allowlist.
 *
 * @param {string} ext
 * @param {string[]} [allowlist]
 * @returns {boolean}
 */
export function isAllowlistedExtension(ext, allowlist = DEFAULT_INTERCEPT_EXTENSIONS) {
  const normalized = String(ext || '').toLowerCase().replace(/^\./, '');
  if (!normalized) return false;
  return allowlist.includes(normalized) || SPLIT_ARCHIVE_PART.test(normalized);
}

export function extensionOf(name) {
  const dotIdx = name.lastIndexOf('.');
  return dotIdx === -1 ? '' : name.slice(dotIdx + 1).toLowerCase();
}

export function filenameExtension(filename) {
  const basename = String(filename || '').trim().split(/[\\/]/).pop();
  return extensionOf(basename);
}

/**
 * Safely decodes a base64 or URL-safe base64 string if it contains printable text.
 */
export function tryDecodeBase64(str) {
  if (!str || typeof str !== 'string' || str.length < 16) return '';
  if (!/^[A-Za-z0-9+/_-]+={0,2}$/.test(str)) return '';
  try {
    const std = str.replace(/-/g, '+').replace(/_/g, '/');
    const pad = std.padEnd(std.length + ((4 - (std.length % 4)) % 4), '=');
    const decoded = typeof atob === 'function' ? atob(pad) : Buffer.from(pad, 'base64').toString('utf-8');
    if (/[\x20-\x7E]{4,}/.test(decoded)) {
      return decoded;
    }
  } catch (_) {}
  return '';
}

export function urlPathExtension(url) {
  try {
    const parsed = new URL(url);
    const segments = parsed.pathname.split('/').filter(Boolean);
    const last = segments.pop() || '';
    const directExt = extensionOf(last);
    if (directExt) return directExt;

    for (const seg of [last, ...segments]) {
      const decoded = tryDecodeBase64(seg);
      if (decoded) {
        const decodedExt = filenameExtension(decoded);
        if (decodedExt) return decodedExt;
      }
    }
    return '';
  } catch (_) {
    return '';
  }
}

/**
 * Extract filename extensions from URL query parameters (DLMan pattern, e.g. ?filename=foo.bin or ?file=bar.zip).
 */
export function urlQueryExtensions(url) {
  try {
    const parsed = new URL(url);
    const exts = [];
    for (const val of parsed.searchParams.values()) {
      const ext = filenameExtension(val);
      if (ext) {
        exts.push(ext);
      }
    }
    return exts;
  } catch (_) {
    return [];
  }
}

/**
 * Checks if a URL matches download patterns across both pathname and full query string (DLMan algorithm).
 * Handles URLs where the filename is in the query string, route parameters, or base64-encoded segments.
 *
 * @param {string} url
 * @param {string[]} [patterns]
 * @returns {boolean}
 */
export function isDownloadableUrl(url, patterns = DEFAULT_INTERCEPT_EXTENSIONS) {
  if (!url) return false;
  try {
    const urlObj = new URL(url);
    const pathname = urlObj.pathname.toLowerCase();

    for (const pattern of patterns) {
      const ext = pattern.toLowerCase().replace(/^\*\./, '').replace(/^\./, '');
      const regex = new RegExp(`\\.${ext}$`, 'i');
      if (regex.test(pathname) || SPLIT_ARCHIVE_PART.test(pathname.slice(pathname.lastIndexOf('.') + 1))) {
        return true;
      }
    }

    // Inspect decoded base64 path segments
    const segments = urlObj.pathname.split('/').filter(Boolean);
    for (const seg of segments) {
      const decoded = tryDecodeBase64(seg);
      if (decoded) {
        const decodedLower = decoded.toLowerCase();
        for (const pattern of patterns) {
          const ext = pattern.toLowerCase().replace(/^\*\./, '').replace(/^\./, '');
          const regex = new RegExp(`\\.${ext}([?&#]|$)`, 'i');
          if (regex.test(decodedLower) || SPLIT_ARCHIVE_PART.test(decodedLower.slice(decodedLower.lastIndexOf('.') + 1))) {
            return true;
          }
        }
      }
    }
  } catch (_) {}

  // Match pattern inside query parameters or full URL (DLMan regex with [?&#]|$)
  const lowercaseUrl = url.toLowerCase();
  for (const pattern of patterns) {
    const ext = pattern.toLowerCase().replace(/^\*\./, '').replace(/^\./, '');
    const regex = new RegExp(`\\.${ext}([?&#]|$)`, 'i');
    if (regex.test(lowercaseUrl)) {
      return true;
    }
  }

  // Check split-archive parts in query/full URL
  if (/\.r\d{2,3}([?&#]|$)/i.test(lowercaseUrl)) {
    return true;
  }

  return false;
}

/**
 * Evaluates whether an incoming browser download item should be intercepted by Anchor Downloader.
 * The user's extension allowlist is the only authority: a URL, a filename, a query parameter or
 * a Content-Type can only *name* a candidate extension, never authorize one.
 *
 * Invariants & constraints:
 * - Never intercepts non-http(s) URLs (blob:, data:, file:, ...); the engine can only re-fetch
 *   http(s).
 * - Never intercepts downloads Chrome re-created from an earlier browser session
 *   (`startTime` visibly older than `RESTORED_ITEM_AGE_MS`).
 * - Never intercepts POST requests.
 * - Skips downloads smaller than the configured minimum size.
 * - Skips excluded domains (checked on both url and finalUrl) and legacy excluded extensions.
 * - Bypasses when modifier key is held or when extension is disabled.
 *
 * When a response was captured for the URL (`capture`, read-only `webRequest` metadata):
 * - Only 200, 206 and 304 are intercepted; any other status stays with the browser.
 * - Playlist manifests and media fragments are never intercepted.
 * - HTML and `image/*` responses are browsing, not downloads, unless the response itself names an
 *   allowlisted extension (a `Content-Disposition` filename or an allowlisted MIME mapping such as
 *   `image/tiff` → TIF).
 * - `Content-Disposition: attachment` does not override the allowlist unless explicitly allowed.
 *
 * Both outcomes carry a `reason`: on skip it names the deciding filter, on intercept it names
 * the matching rule (used by the decision log in `background.js`).
 *
 * @param {object} item - Chrome DownloadItem object
 * @param {object} settings - User settings configuration
 * @param {{ status?: number, requestHeaders?: Array, responseHeaders?: Array } | null} [capture]
 *   metadata captured for this URL by `networkCapture.js`
 * @returns {{ intercept: boolean, reason?: string }}
 */
export function shouldInterceptDownload(item, settings = {}, capture = null) {
  if (!settings || settings.enabled === false) {
    return { intercept: false, reason: 'disabled' };
  }

  if (settings.bypassKeyHeld) {
    return { intercept: false, reason: 'bypass_key' };
  }

  if (!item || !item.url) {
    return { intercept: false, reason: 'invalid_item' };
  }

  const url = item.url.trim();

  // Only http(s) URLs can be re-fetched by the engine. blob:, data:, file: and every other
  // scheme stay with the browser: a file:// URL cannot even be probed, and treating it as
  // retryable burns the whole probe budget and stalls the prompt queue.
  let protocol = '';
  try {
    protocol = new URL(url).protocol;
  } catch (_) {
    protocol = '';
  }
  if (protocol !== 'http:' && protocol !== 'https:') {
    return { intercept: false, reason: 'unsupported_scheme' };
  }

  // Chrome re-creates unfinished downloads at browser start (see RESTORED_ITEM_AGE_MS).
  if (item.startTime) {
    const startedAt = Date.parse(item.startTime);
    if (Number.isFinite(startedAt) && Date.now() - startedAt > RESTORED_ITEM_AGE_MS) {
      return { intercept: false, reason: 'restored_item' };
    }
  }

  // What the server answered, when the response was observed at the network layer.
  const captured = capture && typeof capture === 'object' ? capture : null;
  if (captured && captured.postBodyUnavailable) {
    return { intercept: false, reason: 'post_body_unavailable' };
  }
  if (
    item.method &&
    item.method.toUpperCase() === 'POST' &&
    (!captured || (typeof captured.postData !== 'string' && typeof captured.priorPostData !== 'string'))
  ) {
    return { intercept: false, reason: 'post_body_unavailable' };
  }

  if (
    typeof settings.minSizeBytes === 'number' &&
    typeof item.fileSize === 'number' &&
    item.fileSize > 0 &&
    item.fileSize < settings.minSizeBytes
  ) {
    return { intercept: false, reason: 'below_min_size' };
  }

  if ([item.url, item.finalUrl].some((u) => u && isExcludedDomain(u, settings))) {
    return { intercept: false, reason: 'excluded_domain' };
  }

  if (Array.isArray(settings.excludedExtensions) && settings.excludedExtensions.length > 0) {
    const ext = filenameExtension(item.filename);
    const normalizedExcluded = settings.excludedExtensions.map((e) =>
      e.toLowerCase().trim().replace(/^\./, '')
    );
    if (ext && normalizedExcluded.includes(ext)) {
      return { intercept: false, reason: 'excluded_extension' };
    }
  }

  const allowlist = Array.isArray(settings.interceptExtensions)
    ? settings.interceptExtensions
    : DEFAULT_INTERCEPT_EXTENSIONS;

  const capturedStatus = captured ? Number(captured.status) : 0;
  const hasResponse = Number.isFinite(capturedStatus) && capturedStatus > 0;
  const responseMime = hasResponse ? mimeEssence(headerValue(captured.responseHeaders, 'content-type')) : '';
  const effectiveMime = responseMime || mimeEssence(item.mime);

  if (hasResponse) {
    if (!INTERCEPTABLE_STATUSES.includes(capturedStatus)) {
      return { intercept: false, reason: 'status_not_ok' };
    }

    // The never-intercept list outranks everything else: a playlist or fragment is not a file,
    // even when the server marks it as an attachment.
    if (isStreamManifest(item, responseMime)) {
      return { intercept: false, reason: 'stream_manifest' };
    }

    // A page or an image is browsing, not downloading, unless the response itself names an
    // allowlisted extension: an attachment filename (report.docx) or the MIME's own table entry
    // (image/tiff names TIF). A URL that merely looks like a ZIP does not qualify; only trust
    // a URL suffix when it agrees with the server's Content-Type.
    const dispositionName = dispositionFilename(
      headerValue(captured.responseHeaders, 'content-disposition')
    );
    const inlineMime =
      effectiveMime === 'text/html' ||
      effectiveMime === 'application/xhtml+xml' ||
      effectiveMime.startsWith('image/');
    const responseExtensions = [
      filenameExtension(dispositionName),
      MIME_EXTENSION[effectiveMime] || '',
    ];
    if (
      inlineMime &&
      !responseExtensions.some((ext) => ext && isAllowlistedExtension(ext, allowlist))
    ) {
      return { intercept: false, reason: 'inline_content' };
    }
  } else if (isStreamManifest(item)) {
    // No response was observed (missed event): the same never-intercept list still applies.
    return { intercept: false, reason: 'stream_manifest' };
  }

  // 1. Direct suggested filename extension (e.g. from Content-Disposition or browser header parsing)
  if (item.filename) {
    const ext = filenameExtension(item.filename);
    if (ext && isAllowlistedExtension(ext, allowlist)) {
      return { intercept: true, reason: 'filename_ext' };
    }
  }

  // 2. DLMan URL pattern matching across pathname and query strings (?filename=test.bin, ?file=setup.exe)
  if (isDownloadableUrl(url, allowlist) || (item.finalUrl && isDownloadableUrl(item.finalUrl, allowlist))) {
    return { intercept: true, reason: 'url_pattern' };
  }

  // 3. Query string parameter parsed extensions
  const queryExts = [
    ...urlQueryExtensions(url),
    ...(item.finalUrl ? urlQueryExtensions(item.finalUrl) : []),
  ];
  if (queryExts.some((ext) => isAllowlistedExtension(ext, allowlist))) {
    return { intercept: true, reason: 'query_extension' };
  }

  // 4. The server's Content-Type only names a candidate extension; the extension allowlist still
  //    decides. It is a last resort: when the filename or URL path already names an extension,
  //    check that extension instead, so a `.php` URL served as `application/zip` stays with the
  //    browser. A type with no table entry (`application/octet-stream`) names nothing and cannot
  //    authorize a download by itself.
  const knownPathExtension =
    urlPathExtension(url) || (item.finalUrl ? urlPathExtension(item.finalUrl) : '');
  const mimeExtension = MIME_EXTENSION[effectiveMime] || '';
  if (
    !filenameExtension(item.filename) &&
    !knownPathExtension &&
    mimeExtension &&
    isAllowlistedExtension(mimeExtension, allowlist)
  ) {
    return { intercept: true, reason: `mime:${effectiveMime}` };
  }

  return { intercept: false, reason: 'not_allowlisted' };
}
