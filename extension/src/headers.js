/**
 * HTTP header helpers shared by the decision rules and the native handoff payload.
 *
 * `webRequest` hands headers over as an array of `{ name, value }` pairs; the native host takes a
 * plain object. Everything here is case-insensitive on the header name and joins repeated headers
 * with ", " (RFC 9110 field-value combining).
 */

// Request headers the engine must produce itself: the connection-level ones describe Chrome's
// socket, not the download, and Range/Cookie are handled separately (resume offsets, cookie jar).
//
// Conditional headers are the browser's cache conversation, not the download's. Drops
// `If-Range`, `If-Match`, `If-Unmodified-Since` and `If-Modified-Since`; a reply of
// `304 Not Modified` is an error for a transfer, so a forwarded validator can fail the add
// error for a transfer, so a forwarded validator can fail the add outright. `If-None-Match` is the
// same class and is dropped with them (ADR-0067).
export const REQUEST_HEADER_DROP = [
  'Host',
  'Connection',
  'Content-Length',
  'Range',
  'Cookie',
  'If-Match',
  'If-Modified-Since',
  'If-None-Match',
  'If-Range',
  'If-Unmodified-Since',
  'Keep-Alive',
  'Proxy-Authenticate',
  'Proxy-Authorization',
  'Te',
  'Trailer',
  'Transfer-Encoding',
  'Upgrade',
];

// Sec-* headers describe Chrome's own request context and mean nothing to the engine.
export const REQUEST_HEADER_DROP_PREFIXES = ['sec-'];

// Cookies are already carried in their own field (the engine keeps its own jar).
export const RESPONSE_HEADER_DROP = ['Set-Cookie'];

/**
 * Reads one header value, case-insensitively, from either shape Chrome and tests use.
 *
 * @param {Array<{name: string, value?: string}>|object|null|undefined} headers
 * @param {string} name
 * @returns {string} the value, or '' when absent
 */
export function headerValue(headers, name) {
  if (!headers) return '';
  const wanted = String(name || '').toLowerCase();
  if (Array.isArray(headers)) {
    const found = headers.find(
      (entry) => entry && String(entry.name || '').toLowerCase() === wanted
    );
    return found && found.value !== undefined && found.value !== null ? String(found.value) : '';
  }
  if (typeof headers === 'object') {
    for (const [key, value] of Object.entries(headers)) {
      if (key.toLowerCase() !== wanted) continue;
      if (Array.isArray(value)) return value.join(', ');
      return value === undefined || value === null ? '' : String(value);
    }
  }
  return '';
}

/**
 * Converts a header array/object into the plain object the native host reads, dropping the
 * headers named in `drop` and any starting with a `dropPrefixes` entry.
 *
 * @param {Array<{name: string, value?: string}>|object|null|undefined} headers
 * @param {{ drop?: string[], dropPrefixes?: string[] }} [options]
 * @returns {Record<string, string>}
 */
export function headersToObject(headers, { drop = [], dropPrefixes = [] } = {}) {
  const dropped = new Set(drop.map((name) => String(name).toLowerCase()));
  const prefixes = dropPrefixes.map((prefix) => String(prefix).toLowerCase());
  // Lower-case name -> { name: first spelling seen, values: [...] }, insertion ordered.
  const merged = new Map();

  const add = (rawName, rawValue) => {
    const name = String(rawName || '').trim();
    if (!name) return;
    const lower = name.toLowerCase();
    if (dropped.has(lower) || prefixes.some((prefix) => lower.startsWith(prefix))) return;
    if (rawValue === undefined || rawValue === null) return;
    const existing = merged.get(lower);
    if (existing) {
      existing.values.push(String(rawValue));
    } else {
      merged.set(lower, { name, values: [String(rawValue)] });
    }
  };

  if (Array.isArray(headers)) {
    for (const entry of headers) {
      if (entry) add(entry.name, entry.value);
    }
  } else if (headers && typeof headers === 'object') {
    for (const [name, value] of Object.entries(headers)) {
      if (Array.isArray(value)) {
        for (const item of value) add(name, item);
      } else {
        add(name, value);
      }
    }
  }

  const result = {};
  for (const { name, values } of merged.values()) {
    result[name] = values.join(', ');
  }
  return result;
}

/**
 * The disposition type of a `Content-Disposition` value: 'attachment', 'inline' or '' when the
 * header is absent or names another type.
 *
 * @param {string} value
 * @returns {'attachment'|'inline'|''}
 */
export function dispositionOf(value) {
  const lower = String(value || '').trim().toLowerCase();
  if (lower.startsWith('attachment')) return 'attachment';
  if (lower.startsWith('inline')) return 'inline';
  return '';
}

/**
 * The filename parameter of a `Content-Disposition` value, decoded when the RFC 6266 form is used
 * (`filename*=UTF-8''...`). Falls back to the quoted or bare `filename=` form.
 *
 * @param {string} value
 * @returns {string} the filename, or '' when absent
 */
export function dispositionFilename(value) {
  const text = String(value || '');
  if (!text) return '';
  const encodedForm = /filename\*\s*=\s*([^;]+)/i.exec(text);
  if (encodedForm) {
    const raw = encodedForm[1].trim().replace(/^"(.*)"$/, '$1');
    const parts = raw.split("'");
    const encoded = parts.length >= 3 ? parts.slice(2).join("'") : raw;
    try {
      return decodeURIComponent(encoded);
    } catch (_) {
      return encoded;
    }
  }
  const plainForm = /filename\s*=\s*(?:"([^"]*)"|([^;]+))/i.exec(text);
  if (!plainForm) return '';
  return String(plainForm[1] !== undefined ? plainForm[1] : plainForm[2]).trim();
}

/**
 * Extracts an optional `name="..."` filename parameter from a `Content-Type` header.
 *
 * @param {string} value
 * @returns {string}
 */
export function contentTypeFilename(value) {
  const text = String(value || '');
  if (!text) return '';
  const match = /(?:^|;)\s*name\s*=\s*(?:"([^"]*)"|([^;]+))/i.exec(text);
  if (!match) return '';
  return String(match[1] !== undefined ? match[1] : match[2]).trim();
}

/**
 * Merges cookie header strings while deduplicating by cookie name. Fallback sources are ingested
 * oldest-to-newest first so `freshCookies` overrides stale values on name collisions.
 *
 * @param {string} freshCookies
 * @param {...string} fallbackCookieStrings
 * @returns {string}
 */
export function mergeCookieStrings(freshCookies, ...fallbackCookieStrings) {
  const map = new Map();
  const ingest = (raw) => {
    if (typeof raw !== 'string' || !raw.trim()) return;
    for (const part of raw.split(';')) {
      const idx = part.indexOf('=');
      if (idx <= 0) continue;
      const name = part.slice(0, idx).trim();
      const val = part.slice(idx + 1).trim();
      if (name) map.set(name, `${name}=${val}`);
    }
  };
  for (let i = fallbackCookieStrings.length - 1; i >= 0; i -= 1) {
    ingest(fallbackCookieStrings[i]);
  }
  ingest(freshCookies);
  return Array.from(map.values()).join('; ');
}
