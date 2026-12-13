import { dispositionFilename, dispositionOf, headerValue } from './headers.js';
import {
  filenameExtension,
  isExcludedDomain,
  urlPathExtension,
  urlQueryExtensions,
} from './interceptor.js';

// Media panel size defaults: only MP3 (51,200 B) and OGG (102,400 B) enforce minimum
// thresholds; unlisted extensions pass at any size, and unknown sizes (0) always pass.
// ASF also drops ads <= 102,400 B or served by DCLK-AdSvr.
export const DEFAULT_MEDIA_MIN_SIZE_BY_EXT = Object.freeze({
  mp3: 51_200,
  ogg: 102_400,
});
export const ASF_MAX_AD_SIZE_BYTES = 102_400;
export const MIN_PARTIAL_CHUNK_LENGTH_BYTES = 65_536;
export const MAX_MEDIA_PER_TAB = 256;

export const VIDEO_EXTENSIONS = [
  'mp4',
  'm4v',
  'webm',
  'mkv',
  'mov',
  'avi',
  'wmv',
  'flv',
  '3gp',
  'ogv',
  'asf',
];

export const AUDIO_EXTENSIONS = [
  'mp3',
  'm4a',
  'aac',
  'ogg',
  'oga',
  'opus',
  'flac',
  'wav',
  'wma',
];

export const MEDIA_EXTENSIONS = [...VIDEO_EXTENSIONS, ...AUDIO_EXTENSIONS];

export const MEDIA_MIME_EXTENSION = {
  'video/mp4': 'mp4',
  'video/mpg4': 'mp4',
  'video/x-mp4': 'mp4',
  'video/x-mpg4': 'mp4',
  'video/x-m4v': 'm4v',
  'video/webm': 'webm',
  'video/x-matroska': 'mkv',
  'video/quicktime': 'mov',
  'video/x-msvideo': 'avi',
  'video/avi': 'avi',
  'video/msvideo': 'avi',
  'video/x-ms-wmv': 'wmv',
  'video/x-flv': 'flv',
  'video/flv': 'flv',
  'video/x-flash-video': 'flv',
  'video/3gpp': '3gp',
  'video/3gpp2': '3gp',
  'video/ogg': 'ogv',
  'audio/mpeg': 'mp3',
  'audio/x-mpeg': 'mp3',
  'audio/mp3': 'mp3',
  'audio/mp4': 'm4a',
  'audio/x-m4a': 'm4a',
  'audio/mp4a-latm': 'm4a',
  'audio/mpeg4-generic': 'm4a',
  'audio/aac': 'aac',
  'audio/aacp': 'aac',
  'audio/ogg': 'ogg',
  'audio/opus': 'opus',
  'audio/webm': 'webm',
  'audio/flac': 'flac',
  'audio/x-flac': 'flac',
  'audio/wav': 'wav',
  'audio/x-wav': 'wav',
  'audio/x-ms-wma': 'wma',
};

export const FRAGMENT_EXTENSIONS = [
  'mpd',
  'f4m',
  'f4f',
  'm4s',
  'm4f',
  'cmfv',
  'cmfa',
  'ism',
  'ismv',
  'isma',
];

export const FRAGMENT_MIMES = [
  'application/dash+xml',
  'video/vnd.mpeg.dash.mpd',
  'application/f4m+xml',
  'video/f4m',
  'video/f4f',
  'video/iso.segment',
  'audio/iso.segment',
];

export const HLS_EXTENSIONS = ['m3u8', 'm3u'];

export const HLS_MIMES = [
  'application/vnd.apple.mpegurl',
  'application/x-mpegurl',
  'application/octet-stream-m3u8',
  'video/x-mpegurl',
  'video/mpegurl',
  'audio/mpegurl',
  'audio/x-mpegurl',
];

export const TS_MIMES = ['video/mp2t', 'audio/mp2t'];

const RANGE_QUERY_PARAMS = new Set(['range', 'bytestart', 'byteend', 'rn', 'rbuf']);
const FRAGMENT_QUERY_PARAMS = new Set(['seg', 'frag', 'chunk']);
const SIGNED_TS_QUERY_PARAMS = new Set([
  'signature',
  'sig',
  'token',
  'hdnts',
  'policy',
  'expires',
  'key-pair-id',
  'x-amz-signature',
  'x-goog-signature',
  'skid',
  'hmac',
  'md5',
  'auth',
]);
const QUALITY_REGEX = /\b(2160p|1440p|1080p|720p|480p|360p|240p|4k|hd|sd)\b/i;
const TS_SEGMENT_FILENAME_RE = /^(.*?)(\d{1,7})(\.ts)$/i;
const TS_SEGMENT_HINT_RE =
  /(segment|seg|chunk|frag|part|seq|media|hls|piece|[-_])$/i;
const TS_DIR_HINT_RE = /(stream|hls|segment|video|playlist|media)/i;
const TS_BLOCKED_MIMES = new Set([
  'text/html',
  'application/xhtml+xml',
  'text/plain',
  'application/json',
  'text/javascript',
  'application/javascript',
  'application/x-javascript',
  'text/typescript',
  'application/typescript',
  'text/css',
]);

function mimeEssence(value) {
  return String(value || '').split(';')[0].trim().toLowerCase();
}

function isBinaryOrEmptyMime(mime) {
  return !mime || mime === 'application/octet-stream' || mime === 'binary/octet-stream';
}

function isNonMediaTextOrImageMime(mime) {
  return (
    mime === 'text/html' ||
    mime === 'application/xhtml+xml' ||
    mime === 'text/plain' ||
    mime === 'application/json' ||
    mime === 'text/javascript' ||
    mime === 'application/javascript' ||
    mime === 'text/css' ||
    mime.startsWith('image/')
  );
}

/**
 * True when an observed HTTP response is an HLS playlist (`.m3u8`/`.m3u` URL or `mpegurl` MIME),
 * even if a CDN serves the manifest with `text/plain` or `application/octet-stream`.
 */
export function isHlsManifestUrlOrMime(url, mime = '', dispositionName = '') {
  if (HLS_MIMES.includes(mime)) return true;
  if (
    mime &&
    mime !== 'text/plain' &&
    !isBinaryOrEmptyMime(mime) &&
    !mime.startsWith('video/') &&
    !mime.startsWith('audio/')
  ) {
    return false;
  }
  const exts = [
    filenameExtension(dispositionName),
    urlPathExtension(url),
    ...urlQueryExtensions(url),
  ].filter(Boolean);
  return exts.some((e) => HLS_EXTENSIONS.includes(e));
}

/**
 * Parses numbered MPEG-TS segment URLs such as
 * `https://sprints.ai/gcs-media/videos/1791030133/stream_0/segment-01.ts`
 * so all chunks in the same folder collapse into one stream entry starting from index 0/1.
 */
export function parseTsSegmentUrl(rawUrl) {
  if (!rawUrl || typeof rawUrl !== 'string') return null;
  let parsed;
  try {
    parsed = new URL(rawUrl);
  } catch (_) {
    return null;
  }
  if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return null;

  const segments = parsed.pathname.split('/');
  const filename = segments.pop() || '';
  const match = TS_SEGMENT_FILENAME_RE.exec(filename);
  if (!match) return null;

  for (const key of parsed.searchParams.keys()) {
    if (SIGNED_TS_QUERY_PARAMS.has(key.toLowerCase())) return null;
  }

  const prefix = match[1] || '';
  const digits = match[2];
  const suffix = match[3];
  const index = Number(digits);
  if (!Number.isInteger(index) || index < 0) return null;

  const dirPath = `${segments.join('/')}/`;
  const hasLeadingZero = digits.length > 1 && digits.startsWith('0');
  const looksLikeSegment =
    prefix === '' ||
    TS_SEGMENT_HINT_RE.test(prefix) ||
    TS_DIR_HINT_RE.test(dirPath) ||
    hasLeadingZero;
  if (!looksLikeSegment) return null;

  const startIndex = index === 0 ? 0 : 1;
  const startDigits = String(startIndex).padStart(digits.length, '0');
  const firstUrl = new URL(parsed.toString());
  firstUrl.pathname = `${dirPath}${prefix}${startDigits}${suffix}`;
  firstUrl.hash = '';

  const streamDirUrl = `${parsed.origin}${dirPath}`;
  const keyUrl = `${streamDirUrl}${prefix}*${suffix.toLowerCase()}`;

  return {
    index,
    padWidth: digits.length,
    prefix,
    suffix,
    streamDirUrl,
    firstSegmentUrl: firstUrl.toString(),
    keyUrl,
  };
}

function parseM3u8Attributes(attrString) {
  const attrs = {};
  const re = /([A-Z0-9-]+)=("([^"]*)"|[^,]*)/gi;
  let m;
  while ((m = re.exec(attrString)) !== null) {
    const key = m[1].toUpperCase();
    const val = m[3] !== undefined ? m[3] : (m[2] || '').trim();
    attrs[key] = val;
  }
  return attrs;
}

const STANDARD_HEIGHT_TIERS = [2160, 1440, 1080, 720, 480, 360, 240, 144];
const SUB_HEIGHT_TIERS = [540, 270];

function labelFromDimensions(width, height) {
  if (!Number.isFinite(width) || !Number.isFinite(height) || width <= 0 || height <= 0) {
    return { width: 0, height: 0, quality: '', sortHeight: 0 };
  }
  if (width === height) {
    return { width, height, quality: `${width}x${height}`, sortHeight: width };
  }
  const shortSide = Math.min(width, height);
  let bestTier = 0;
  let bestDiff = 21;
  for (const tier of STANDARD_HEIGHT_TIERS) {
    const diff = Math.abs(shortSide - tier);
    if (diff <= 20 && diff < bestDiff) {
      bestDiff = diff;
      bestTier = tier;
    }
  }
  if (!bestTier) {
    for (const tier of SUB_HEIGHT_TIERS) {
      if (Math.abs(shortSide - tier) <= 4) {
        bestTier = tier;
        break;
      }
    }
  }
  if (bestTier > 0) {
    return { width, height, quality: `${bestTier}p`, sortHeight: bestTier };
  }
  return { width, height, quality: `${width}x${height}`, sortHeight: shortSide };
}

function qualityFromVariantAttrs(attrs, fallbackUrl = '') {
  const bw = Number(attrs.BANDWIDTH || attrs['AVERAGE-BANDWIDTH'] || 0);
  const kbps = Number.isFinite(bw) && bw >= 1000 ? Math.round(bw / 1000) : 0;

  const res = String(attrs.RESOLUTION || '').trim();
  const resMatch = /^(\d+)x(\d+)$/i.exec(res);
  if (resMatch) {
    const width = Number(resMatch[1]);
    const height = Number(resMatch[2]);
    const labeled = labelFromDimensions(width, height);
    if (labeled.quality) {
      return { ...labeled, kbps };
    }
  }
  if (attrs.NAME && String(attrs.NAME).trim()) {
    return { width: 0, height: 0, quality: String(attrs.NAME).trim(), sortHeight: 0, kbps };
  }
  const urlQuality = extractQualityHint(fallbackUrl, '');
  if (urlQuality) {
    const numeric = /^(\d+)p$/i.exec(urlQuality);
    return {
      width: 0,
      height: numeric ? Number(numeric[1]) : 0,
      quality: urlQuality,
      sortHeight: numeric ? Number(numeric[1]) : 0,
      kbps,
    };
  }
  if (kbps > 0) {
    return { width: 0, height: 0, quality: `${kbps} kbps`, sortHeight: 0, kbps };
  }
  return { width: 0, height: 0, quality: '', sortHeight: 0, kbps: 0 };
}

/**
 * Parses an HLS `#EXTM3U` master or media playlist into quality variants or ordered segment URLs.
 */
export function parseM3u8(text, baseUrl) {
  if (!text || typeof text !== 'string') return null;
  const lines = text.split(/\r?\n/).map((line) => line.trim());
  const isPlaylist = lines.some(
    (line) =>
      line.startsWith('#EXTM3U') ||
      line.startsWith('#EXT-X-STREAM-INF:') ||
      line.startsWith('#EXTINF:')
  );
  if (!isPlaylist) return null;

  const hasStreamInf = lines.some((line) => line.startsWith('#EXT-X-STREAM-INF:'));
  const resolveUri = (uri) => {
    try {
      return new URL(uri, baseUrl).toString();
    } catch (_) {
      return '';
    }
  };

  if (hasStreamInf) {
    const rawVariants = [];
    const seenUrls = new Set();
    let pendingAttrs = null;
    for (const line of lines) {
      if (!line) continue;
      if (line.startsWith('#EXT-X-STREAM-INF:')) {
        pendingAttrs = parseM3u8Attributes(line.slice('#EXT-X-STREAM-INF:'.length));
        continue;
      }
      if (line.startsWith('#')) continue;
      if (pendingAttrs) {
        const resolved = resolveUri(line);
        if (resolved && !seenUrls.has(resolved)) {
          seenUrls.add(resolved);
          const bandwidth = Number(pendingAttrs.BANDWIDTH || pendingAttrs['AVERAGE-BANDWIDTH'] || 0);
          const { width, height, quality, sortHeight, kbps } = qualityFromVariantAttrs(
            pendingAttrs,
            resolved
          );
          rawVariants.push({
            url: resolved,
            bandwidth: Number.isFinite(bandwidth) ? bandwidth : 0,
            kbps,
            width,
            height,
            sortHeight,
            quality,
            codecs: pendingAttrs.CODECS || '',
          });
        }
        pendingAttrs = null;
      }
    }
    rawVariants.sort((a, b) => {
      if (b.sortHeight !== a.sortHeight) return b.sortHeight - a.sortHeight;
      return b.bandwidth - a.bandwidth;
    });

    // Deduplicate only when both quality label and rounded bitrate match.
    const seenQualityBitrate = new Set();
    const variants = [];
    for (const v of rawVariants) {
      if (v.quality) {
        const key = `${v.quality}|${v.kbps}`;
        if (seenQualityBitrate.has(key)) continue;
        seenQualityBitrate.add(key);
      }
      variants.push(v);
    }

    // Disambiguate shared quality labels (e.g. two 1080p bitrates) with kbps.
    const counts = new Map();
    for (const v of variants) {
      if (v.quality) counts.set(v.quality, (counts.get(v.quality) || 0) + 1);
    }
    for (const v of variants) {
      if (v.quality && (counts.get(v.quality) || 0) > 1 && v.kbps > 0) {
        v.quality = `${v.quality} · ${v.kbps} kbps`;
      }
      delete v.sortHeight;
    }

    return { type: 'master', variants };
  }

  const segments = [];
  const segmentDurations = [];
  let encrypted = false;
  let hasEndList = false;
  let totalDuration = 0;
  let pendingDuration = 0;

  for (const line of lines) {
    if (!line) continue;
    if (line.startsWith('#EXT-X-KEY:')) {
      const attrs = parseM3u8Attributes(line.slice('#EXT-X-KEY:'.length));
      const method = String(attrs.METHOD || '').trim().toUpperCase();
      if (method && method !== 'NONE') {
        encrypted = true;
      }
      continue;
    }
    if (line.startsWith('#EXT-X-MAP:')) {
      const attrs = parseM3u8Attributes(line.slice('#EXT-X-MAP:'.length));
      if (attrs.URI) {
        const mapUrl = resolveUri(attrs.URI);
        if (mapUrl) {
          segments.push(mapUrl);
          segmentDurations.push(0);
        }
      }
      continue;
    }
    if (line === '#EXT-X-ENDLIST') {
      hasEndList = true;
      continue;
    }
    if (line.startsWith('#EXTINF:')) {
      const dur = Number.parseFloat(line.slice('#EXTINF:'.length).split(',')[0]);
      if (Number.isFinite(dur) && dur > 0) {
        pendingDuration = dur;
        totalDuration += dur;
      } else {
        pendingDuration = 0;
      }
      continue;
    }
    if (line.startsWith('#')) continue;
    const segUrl = resolveUri(line);
    if (segUrl) {
      segments.push(segUrl);
      segmentDurations.push(pendingDuration);
      pendingDuration = 0;
    }
  }

  const durationSecs = totalDuration > 0 ? Math.round(totalDuration) : 0;
  return {
    type: 'media',
    segments,
    segmentDurations,
    encrypted,
    isLive: !hasEndList,
    totalDuration,
    durationSecs,
  };
}

/**
 * Extracts total byte length from HTTP 200/206 headers.
 * Prefers the `/TOTAL` suffix of `Content-Range` so chunked `206` responses keep the full size.
 */
export function parseTotalSizeFromHeaders(statusCode, responseHeaders) {
  const status = Number(statusCode) || 0;
  const contentRange = headerValue(responseHeaders, 'content-range').trim();
  if (contentRange) {
    const match = /\/\s*(\d+)\s*$/.exec(contentRange);
    if (match) {
      const total = Number(match[1]);
      if (Number.isFinite(total) && total > 0) return total;
    }
  }

  const contentLengthRaw = headerValue(responseHeaders, 'content-length').trim();
  const contentLength = /^\d+$/.test(contentLengthRaw) ? Number(contentLengthRaw) : 0;
  if (!Number.isFinite(contentLength) || contentLength <= 0) return 0;

  if ((status === 200 || status === 304) && !contentRange) {
    return contentLength;
  }
  if (status === 206 && !contentRange && contentLength >= MIN_PARTIAL_CHUNK_LENGTH_BYTES) {
    return contentLength;
  }
  return 0;
}

/**
 * Strips transient byte-range query params and URL hash so progressive `206` fetches of the same
 * video collapse into a single captured entry per tab.
 */
export function normalizeMediaKeyUrl(rawUrl) {
  if (!rawUrl || typeof rawUrl !== 'string') return '';
  try {
    const parsed = new URL(rawUrl);
    parsed.hash = '';
    for (const key of Array.from(parsed.searchParams.keys())) {
      if (RANGE_QUERY_PARAMS.has(key.toLowerCase())) {
        parsed.searchParams.delete(key);
      }
    }
    return parsed.toString();
  } catch (_) {
    return String(rawUrl).split('#')[0];
  }
}

function extractQualityHint(url, dispositionName) {
  const candidates = [dispositionName || '', url || ''];
  for (const text of candidates) {
    const match = QUALITY_REGEX.exec(text);
    if (match) {
      const token = match[1].toLowerCase();
      if (token === '4k' || token === 'hd' || token === 'sd') {
        return token.toUpperCase();
      }
      return token;
    }
  }
  return '';
}

function extractUrlDir(rawUrl) {
  try {
    const parsed = new URL(rawUrl);
    const parts = parsed.pathname.split('/');
    parts.pop();
    return `${parsed.origin}${parts.join('/')}/`;
  } catch (_) {
    return '';
  }
}

function hasMatchingQueryParam(urlOrParsed, predicate) {
  try {
    const parsed = urlOrParsed instanceof URL ? urlOrParsed : new URL(urlOrParsed);
    for (const key of parsed.searchParams.keys()) {
      if (predicate(key.toLowerCase())) return true;
    }
  } catch (_) {}
  return false;
}

function hasFragmentQueryParam(url) {
  return hasMatchingQueryParam(url, (key) => FRAGMENT_QUERY_PARAMS.has(key));
}

function isFacebookHostOrSubdomain(hostname, domain) {
  return hostname === domain || hostname.endsWith(`.${domain}`);
}

/**
 * Suppresses raw `.fbcdn.net` DASH byte-range segments (`/v/t` and `/o1/v/t` with
 * `bytestart`), `/hvideo-*` `M4*` chunks, and Facebook `attachment` `image`-typed `MP4` responses.
 */
function isSuppressedFacebookMedia(
  parsedUrl,
  { ext = '', type = '', disposition = '' } = {}
) {
  if (!parsedUrl) return false;
  const hostname = (parsedUrl.hostname || '').toLowerCase();
  const pathname = parsedUrl.pathname || '';
  const isFbcdn = hostname.endsWith('.fbcdn.net');

  if (isFbcdn) {
    if (
      (pathname.startsWith('/v/t') || pathname.startsWith('/o1/v/t')) &&
      hasMatchingQueryParam(parsedUrl, (key) => key === 'bytestart')
    ) {
      return true;
    }
    if (pathname.startsWith('/hvideo-') && String(ext || '').toLowerCase().startsWith('m4')) {
      return true;
    }
  }

  const isFacebookFamily =
    isFbcdn ||
    isFacebookHostOrSubdomain(hostname, 'facebook.com') ||
    isFacebookHostOrSubdomain(hostname, 'workplace.com');
  return Boolean(
    isFacebookFamily &&
      String(disposition || '').toLowerCase() === 'attachment' &&
      String(type || '').toLowerCase() === 'image' &&
      String(ext || '').toLowerCase() === 'mp4'
  );
}

function meetsMediaPanelSizeThreshold(ext, mime, size, responseHeaders) {
  const normalizedExt = String(ext || '').toLowerCase();
  if (normalizedExt === 'asf' || mime === 'video/x-ms-asf') {
    const server = headerValue(responseHeaders, 'server').trim().toLowerCase();
    if (server === 'dclk-adsvr') return false;
    const contentLengthRaw = headerValue(responseHeaders, 'content-length').trim();
    if (/^\d+$/.test(contentLengthRaw) && Number(contentLengthRaw) <= ASF_MAX_AD_SIZE_BYTES) {
      return false;
    }
  }
  const minBytes = DEFAULT_MEDIA_MIN_SIZE_BY_EXT[normalizedExt] || 0;
  if (size > 0 && minBytes > 0 && size < minBytes) {
    return false;
  }
  return true;
}

/**
 * Classifies an observed `webRequest` response as a downloadable progressive video/audio file.
 * Returns null for non-media traffic, tiny MP3/OGG/ASF ads, fragments/manifests, or excluded sites.
 */
export function classifyMediaResponse({
  url,
  statusCode,
  type = '',
  requestHeaders = [],
  responseHeaders = [],
  settings = {},
} = {}) {
  const status = Number(statusCode) || 0;
  if (!url || typeof url !== 'string') return null;
  if (status !== 200 && status !== 206 && status !== 304) return null;

  let parsedUrl;
  try {
    parsedUrl = new URL(url);
  } catch (_) {
    return null;
  }
  if (parsedUrl.protocol !== 'http:' && parsedUrl.protocol !== 'https:') return null;
  if (settings && settings.enabled === false) return null;
  if (isExcludedDomain(url, settings)) return null;

  const dispositionHeader = headerValue(responseHeaders, 'content-disposition');
  const disposition = dispositionOf(dispositionHeader);
  const mime = mimeEssence(headerValue(responseHeaders, 'content-type'));
  const dispositionName = dispositionFilename(dispositionHeader);
  const pathExt = urlPathExtension(url);
  const queryExts = urlQueryExtensions(url);
  const dispExt = filenameExtension(dispositionName);
  const allExtensions = [dispExt, pathExt, ...queryExts].filter(Boolean);
  const referrer = headerValue(requestHeaders, 'referer');

  if (isSuppressedFacebookMedia(parsedUrl, { ext: pathExt, type, disposition })) {
    return null;
  }

  if (isHlsManifestUrlOrMime(url, mime, dispositionName)) {
    const quality = extractQualityHint(url, dispositionName);
    const streamDirUrl = extractUrlDir(url);
    return {
      url,
      keyUrl: normalizeMediaKeyUrl(url) || url,
      ext: 'mp4',
      mime: mime || 'application/vnd.apple.mpegurl',
      size: 0,
      kind: 'video',
      quality,
      streamType: 'hls_manifest',
      streamDirUrl,
      segmentUrls: [],
      type: type || '',
      status,
      requestHeaders: Array.isArray(requestHeaders) ? requestHeaders.slice() : [],
      responseHeaders: Array.isArray(responseHeaders) ? responseHeaders.slice() : [],
      referrer: referrer || '',
    };
  }

  const tsMimeOk =
    TS_MIMES.includes(mime) || mime.startsWith('video/') || isBinaryOrEmptyMime(mime);
  if (pathExt === 'ts' && tsMimeOk && !TS_BLOCKED_MIMES.has(mime)) {
    const quality = extractQualityHint(url, dispositionName);
    const copiedReqHeaders = Array.isArray(requestHeaders) ? requestHeaders.slice() : [];
    const copiedRespHeaders = Array.isArray(responseHeaders) ? responseHeaders.slice() : [];
    const tsInfo = parseTsSegmentUrl(url);
    if (tsInfo) {
      return {
        url: tsInfo.firstSegmentUrl,
        latestSegmentUrl: url,
        keyUrl: tsInfo.keyUrl,
        ext: 'mp4',
        mime: mime || 'video/mp2t',
        size: 0,
        kind: 'video',
        quality,
        streamType: 'hls_ts',
        streamDirUrl: tsInfo.streamDirUrl,
        segmentIndex: tsInfo.index,
        padWidth: tsInfo.padWidth,
        segmentUrls: [],
        type: type || '',
        status,
        requestHeaders: copiedReqHeaders,
        responseHeaders: copiedRespHeaders,
        referrer: referrer || '',
      };
    }
    return {
      url,
      keyUrl: normalizeMediaKeyUrl(url) || url,
      ext: 'ts',
      mime: mime || 'video/mp2t',
      size: parseTotalSizeFromHeaders(status, responseHeaders),
      kind: 'video',
      quality,
      streamType: 'ts',
      streamDirUrl: extractUrlDir(url),
      segmentUrls: [],
      type: type || '',
      status,
      requestHeaders: copiedReqHeaders,
      responseHeaders: copiedRespHeaders,
      referrer: referrer || '',
    };
  }

  if (isNonMediaTextOrImageMime(mime) || FRAGMENT_MIMES.includes(mime)) {
    return null;
  }

  if (
    allExtensions.some((e) => FRAGMENT_EXTENSIONS.includes(e) || e === 'ts') ||
    hasFragmentQueryParam(url)
  ) {
    return null;
  }

  const isVideoMime = mime.startsWith('video/');
  const isAudioMime = mime.startsWith('audio/');
  if (!isVideoMime && !isAudioMime && !isBinaryOrEmptyMime(mime)) {
    return null;
  }

  let ext = '';
  if (dispExt && MEDIA_EXTENSIONS.includes(dispExt)) {
    ext = dispExt;
  } else if (MEDIA_MIME_EXTENSION[mime]) {
    ext = MEDIA_MIME_EXTENSION[mime];
  } else {
    const matchedUrlExt = [pathExt, ...queryExts].find((e) => MEDIA_EXTENSIONS.includes(e));
    if (matchedUrlExt) ext = matchedUrlExt;
  }

  if (!ext && (isVideoMime || isAudioMime)) {
    ext = isAudioMime ? 'mp3' : 'mp4';
  }
  if (!ext || !MEDIA_EXTENSIONS.includes(ext)) {
    return null;
  }
  if (isSuppressedFacebookMedia(parsedUrl, { ext, type, disposition })) {
    return null;
  }

  const size = parseTotalSizeFromHeaders(status, responseHeaders);
  if (!meetsMediaPanelSizeThreshold(ext, mime, size, responseHeaders)) {
    return null;
  }

  const kind = isAudioMime || AUDIO_EXTENSIONS.includes(ext) ? 'audio' : 'video';
  const quality = extractQualityHint(url, dispositionName);

  return {
    url,
    keyUrl: normalizeMediaKeyUrl(url) || url,
    ext,
    mime: mime || (kind === 'audio' ? `audio/${ext}` : `video/${ext}`),
    size,
    kind,
    quality,
    streamType: 'progressive',
    streamDirUrl: '',
    segmentUrls: [],
    type: type || '',
    status,
    requestHeaders: Array.isArray(requestHeaders) ? requestHeaders.slice() : [],
    responseHeaders: Array.isArray(responseHeaders) ? responseHeaders.slice() : [],
    referrer: referrer || '',
  };
}

/**
 * True when Firefox's blocking `webRequest.onHeadersReceived` should let an inline `<video>` or
 * `<audio>` subresource stream smoothly instead of cancelling it as a browser file download.
 */
export function isInlineMediaSubresource(details, responseHeaders = []) {
  if (!details) return false;
  const reqType = String(details.type || '').toLowerCase();
  if (reqType === 'main_frame' || reqType === 'sub_frame') return false;

  const disposition = dispositionOf(headerValue(responseHeaders, 'content-disposition'));
  if (disposition === 'attachment') return false;

  if (reqType === 'media') return true;

  const mime = mimeEssence(headerValue(responseHeaders, 'content-type'));
  if (mime.startsWith('video/') || mime.startsWith('audio/')) return true;

  return Number(details.statusCode) === 206;
}

/**
 * Extracts a safe basename (without extension) from a URL path as a fallback filename stem.
 */
export function urlBasenameWithoutExt(rawUrl) {
  try {
    const parsed = new URL(rawUrl);
    const last = parsed.pathname.split('/').filter(Boolean).pop() || '';
    const decoded = decodeURIComponent(last);
    const dot = decoded.lastIndexOf('.');
    const stem = dot > 0 ? decoded.slice(0, dot) : decoded;
    return stem.trim();
  } catch (_) {
    return '';
  }
}

/**
 * Sanitizes a page/player title into a Windows-safe filename ending with `.${ext}`.
 * Strips leading notification badges like `(3) ` and invalid path characters.
 */
export function sanitizeMediaTitle(rawTitle, fallbackName = 'video', ext = 'mp4') {
  const cleanExt = String(ext || 'mp4')
    .toLowerCase()
    .replace(/^\./, '') || 'mp4';

  const clean = (value) =>
    String(value || '')
      .replace(/^(?:\(\d+\)\s*)+/, '')
      .replace(/[<>:"/\\|?*\x00-\x1F]+/g, ' ')
      .replace(/\s+/g, ' ')
      .replace(/^[.\s]+|[.\s]+$/g, '');

  let stem = clean(rawTitle) || clean(fallbackName) || 'video';
  const suffix = `.${cleanExt}`;
  if (stem.toLowerCase().endsWith(suffix)) {
    stem = stem.slice(0, -suffix.length).replace(/[.\s]+$/g, '');
  }
  if (!stem) stem = 'video';
  if (stem.length > 160) {
    stem = stem.slice(0, 160).replace(/[.\s]+$/g, '') || 'video';
  }
  return `${stem}${suffix}`;
}

export function formatByteSize(bytes) {
  const n = Number(bytes);
  if (!Number.isFinite(n) || n <= 0) return '';
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(n < 10 * 1024 ? 1 : 0)} KB`;
  if (n < 1024 * 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MB`;
  return `${(n / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

export function formatDurationShort(seconds) {
  const n = Math.round(Number(seconds));
  if (!Number.isFinite(n) || n <= 0) return '';
  if (n < 60) return `${n}s`;
  if (n < 3600) {
    const mins = Math.floor(n / 60);
    const secs = n % 60;
    return secs === 0 ? `${mins}m` : `${mins}m ${secs}s`;
  }
  const hrs = Math.floor(n / 3600);
  const mins = Math.floor((n % 3600) / 60);
  return mins === 0 ? `${hrs}h` : `${hrs}h ${mins}m`;
}

/**
 * Formats a compact UI label such as `MP4 · 1080p · 42.5 MB` or `WEBM`.
 */
export function formatMediaBadge(item) {
  if (!item) return '';
  const parts = [];
  if (item.ext) parts.push(String(item.ext).toUpperCase());
  if (item.quality) parts.push(item.quality);
  if (item.kbps > 0 && !String(item.quality || '').includes('kbps')) {
    parts.push(`${item.kbps} kbps`);
  }
  const sizeLabel = formatByteSize(item.size);
  if (sizeLabel) {
    parts.push(sizeLabel);
  } else {
    const durLabel = formatDurationShort(item.durationSecs);
    if (durLabel) parts.push(durLabel);
    if (
      item.streamType === 'hls_manifest' ||
      item.streamType === 'hls_ts' ||
      item.streamType === 'hls'
    ) {
      parts.push('HLS');
    }
  }
  return parts.join(' · ');
}

/**
 * Projects a stored media entry to the public shape safe to send to content scripts
 * (never exposes request headers or Cookie values to page scripts).
 */
export function toPublicMediaItem(entry) {
  if (!entry) return null;
  return {
    id: entry.id,
    url: entry.url,
    ext: entry.ext,
    mime: entry.mime,
    size: entry.size || 0,
    durationSecs: entry.durationSecs || 0,
    kbps: entry.kbps || 0,
    kind: entry.kind,
    quality: entry.quality || '',
    streamType: entry.streamType || 'progressive',
    badge: formatMediaBadge(entry),
    frameId: Number.isInteger(entry.frameId) ? entry.frameId : 0,
  };
}

function isHlsEntry(entry) {
  return (
    entry &&
    (entry.streamType === 'hls_manifest' ||
      entry.streamType === 'hls_ts' ||
      entry.streamType === 'hls')
  );
}

function entryMatchesStreamDir(entry, dirUrl) {
  if (!entry || !dirUrl) return false;
  if (entry.streamDirUrl === dirUrl) return true;
  if (typeof entry.url === 'string' && entry.url.startsWith(dirUrl)) return true;
  if (
    Array.isArray(entry.segmentUrls) &&
    entry.segmentUrls.some((u) => typeof u === 'string' && u.startsWith(dirUrl))
  ) {
    return true;
  }
  return false;
}

/**
 * Creates a bounded per-tab store of captured progressive media streams and HLS streams.
 */
export function createMediaCaptureStore({ maxPerTab = MAX_MEDIA_PER_TAB, now = () => Date.now() } = {}) {
  const tabs = new Map(); // tabId -> Map<keyUrl, MediaEntry>
  let seq = 0;

  function sortEntries(tabMap, frameId) {
    const items = Array.from(tabMap.values()).filter((entry) => !entry.hidden);
    const hasFrame = frameId !== null && frameId !== undefined;
    const targetFrame = hasFrame ? Number(frameId) : null;
    return items.sort((a, b) => {
      if (hasFrame) {
        const aMatch = a.frameId === targetFrame ? 0 : 1;
        const bMatch = b.frameId === targetFrame ? 0 : 1;
        if (aMatch !== bMatch) return aMatch - bMatch;
      }
      // Keep full streams (HLS variants and progressive files) ahead of raw TS chunks.
      const aChunk = a.streamType === 'ts' ? 1 : 0;
      const bChunk = b.streamType === 'ts' ? 1 : 0;
      if (aChunk !== bChunk) return aChunk - bChunk;
      return a.order - b.order;
    });
  }

  function evictOldestEntry(tabMap) {
    for (const [k, entry] of tabMap.entries()) {
      if (entry && entry.streamType === 'ts') {
        tabMap.delete(k);
        return;
      }
    }
    const oldestKey = tabMap.keys().next().value;
    if (oldestKey !== undefined) {
      tabMap.delete(oldestKey);
    }
  }

  return {
    record(tabId, mediaInfo, { frameId = 0, pageUrl = '', cookieStoreId = '' } = {}) {
      if (!Number.isInteger(tabId) || tabId < 0 || !mediaInfo || !mediaInfo.url) {
        return { added: false, updated: false, item: null, list: [] };
      }

      let tabMap = tabs.get(tabId);
      if (!tabMap) {
        tabMap = new Map();
        tabs.set(tabId, tabMap);
      }

      const keyUrl = mediaInfo.keyUrl || normalizeMediaKeyUrl(mediaInfo.url) || mediaInfo.url;
      const resolvedFrame = Number.isInteger(frameId) && frameId >= 0 ? frameId : 0;

      // If a `.ts` segment arrives for a stream already backed by an `.m3u8` manifest or variant,
      // refresh that manifest's headers/cookies instead of creating a duplicate chunk entry.
      if (mediaInfo.streamType === 'hls_ts' && mediaInfo.streamDirUrl) {
        const owner = Array.from(tabMap.values()).find(
          (entry) =>
            !entry.hidden &&
            (entry.streamType === 'hls_manifest' || entry.streamType === 'hls') &&
            entryMatchesStreamDir(entry, mediaInfo.streamDirUrl)
        );
        if (owner) {
          if (Array.isArray(mediaInfo.requestHeaders) && mediaInfo.requestHeaders.length > 0) {
            owner.requestHeaders = mediaInfo.requestHeaders.slice();
          }
          if (mediaInfo.referrer) {
            owner.referrer = mediaInfo.referrer;
          }
          if (pageUrl && !owner.pageUrl) {
            owner.pageUrl = pageUrl;
          }
          if (cookieStoreId && !owner.cookieStoreId) {
            owner.cookieStoreId = cookieStoreId;
          }
          owner.at = now();
          return {
            added: false,
            updated: true,
            item: owner,
            list: sortEntries(tabMap, resolvedFrame),
          };
        }
      }

      const existing = tabMap.get(keyUrl);

      if (existing) {
        if (
          existing.hidden &&
          existing.streamType === 'hls_master' &&
          mediaInfo.streamType === 'hls_manifest'
        ) {
          existing.at = now();
          return {
            added: false,
            updated: false,
            item: existing,
            list: sortEntries(tabMap, resolvedFrame),
          };
        }
        // For grouped TS segments, keep the lowest starting URL (e.g. segment-01.ts) while
        // updating headers/cookies from the newest observed segment.
        if (mediaInfo.streamType === 'hls_ts' && existing.streamType === 'hls_ts') {
          if (
            Number.isInteger(mediaInfo.segmentIndex) &&
            (!Number.isInteger(existing.segmentIndex) ||
              mediaInfo.segmentIndex < existing.segmentIndex)
          ) {
            existing.url = mediaInfo.url;
            existing.segmentIndex = mediaInfo.segmentIndex;
          }
          existing.latestSegmentUrl = mediaInfo.latestSegmentUrl || mediaInfo.url;
        } else {
          existing.url = mediaInfo.url;
        }
        existing.ext = mediaInfo.ext || existing.ext;
        existing.mime = mediaInfo.mime || existing.mime;
        existing.kind = mediaInfo.kind || existing.kind;
        existing.status = mediaInfo.status || existing.status;
        if (mediaInfo.streamType && mediaInfo.streamType !== 'hls_ts') {
          existing.streamType = mediaInfo.streamType;
        }
        if (mediaInfo.streamDirUrl && !existing.streamDirUrl) {
          existing.streamDirUrl = mediaInfo.streamDirUrl;
        }
        if (Array.isArray(mediaInfo.segmentUrls) && mediaInfo.segmentUrls.length > 0) {
          existing.segmentUrls = mediaInfo.segmentUrls.slice();
          if (
            Array.isArray(mediaInfo.segmentDurations) &&
            mediaInfo.segmentDurations.length === mediaInfo.segmentUrls.length
          ) {
            existing.segmentDurations = mediaInfo.segmentDurations.slice();
          }
        }
        if (mediaInfo.size > 0 && (!existing.size || mediaInfo.size > existing.size)) {
          existing.size = mediaInfo.size;
        }
        if (mediaInfo.durationSecs > 0 && !existing.durationSecs) {
          existing.durationSecs = mediaInfo.durationSecs;
        }
        if (mediaInfo.kbps > 0 && !existing.kbps) {
          existing.kbps = mediaInfo.kbps;
        }
        if (mediaInfo.quality && (!existing.quality || existing.streamType === 'hls_manifest')) {
          existing.quality = mediaInfo.quality;
        }
        if (Array.isArray(mediaInfo.requestHeaders) && mediaInfo.requestHeaders.length > 0) {
          existing.requestHeaders = mediaInfo.requestHeaders.slice();
        }
        if (Array.isArray(mediaInfo.responseHeaders) && mediaInfo.responseHeaders.length > 0) {
          existing.responseHeaders = mediaInfo.responseHeaders.slice();
        }
        if (mediaInfo.referrer) {
          existing.referrer = mediaInfo.referrer;
        }
        if (pageUrl && !existing.pageUrl) {
          existing.pageUrl = pageUrl;
        }
        if (cookieStoreId && !existing.cookieStoreId) {
          existing.cookieStoreId = cookieStoreId;
        }
        if (Number.isInteger(frameId) && frameId >= 0) {
          existing.frameId = frameId;
        }
        existing.at = now();
        return {
          added: false,
          updated: true,
          item: existing,
          list: sortEntries(tabMap, resolvedFrame),
        };
      }

      // If an `.m3u8` variant arrives after a `.ts` segment from the same folder was recorded,
      // absorb the `.ts` entry's latest headers and replace the `.ts` placeholder.
      let inheritedHeaders = Array.isArray(mediaInfo.requestHeaders)
        ? mediaInfo.requestHeaders.slice()
        : [];
      let inheritedReferrer = mediaInfo.referrer || '';
      if (mediaInfo.streamType === 'hls_manifest' || mediaInfo.streamType === 'hls') {
        for (const [k, prev] of Array.from(tabMap.entries())) {
          if (
            prev.streamType === 'hls_ts' &&
            prev.streamDirUrl &&
            (mediaInfo.streamDirUrl === prev.streamDirUrl ||
              (Array.isArray(mediaInfo.segmentUrls) &&
                mediaInfo.segmentUrls.some((u) => u.startsWith(prev.streamDirUrl))))
          ) {
            if (inheritedHeaders.length === 0 && prev.requestHeaders.length > 0) {
              inheritedHeaders = prev.requestHeaders.slice();
            }
            if (!inheritedReferrer && prev.referrer) {
              inheritedReferrer = prev.referrer;
            }
            tabMap.delete(k);
          }
        }
      }

      while (tabMap.size >= maxPerTab) {
        evictOldestEntry(tabMap);
      }

      seq += 1;
      const entry = {
        id: `media-${tabId}-${seq}`,
        order: seq,
        keyUrl,
        url: mediaInfo.url,
        latestSegmentUrl: mediaInfo.latestSegmentUrl || '',
        segmentIndex: mediaInfo.segmentIndex,
        ext: mediaInfo.ext,
        mime: mediaInfo.mime,
        size: mediaInfo.size || 0,
        durationSecs: mediaInfo.durationSecs || 0,
        kbps: mediaInfo.kbps || 0,
        kind: mediaInfo.kind || 'video',
        quality: mediaInfo.quality || '',
        streamType: mediaInfo.streamType || 'progressive',
        streamDirUrl: mediaInfo.streamDirUrl || '',
        segmentUrls: Array.isArray(mediaInfo.segmentUrls) ? mediaInfo.segmentUrls.slice() : [],
        segmentDurations: Array.isArray(mediaInfo.segmentDurations)
          ? mediaInfo.segmentDurations.slice()
          : [],
        status: mediaInfo.status || 200,
        requestHeaders: inheritedHeaders,
        responseHeaders: Array.isArray(mediaInfo.responseHeaders)
          ? mediaInfo.responseHeaders.slice()
          : [],
        referrer: inheritedReferrer,
        pageUrl: pageUrl || '',
        cookieStoreId: cookieStoreId || '',
        frameId: resolvedFrame,
        hidden: false,
        at: now(),
      };
      tabMap.set(keyUrl, entry);

      return {
        added: true,
        updated: false,
        item: entry,
        list: sortEntries(tabMap, resolvedFrame),
      };
    },

    replaceWithVariants(tabId, masterUrl, variants = []) {
      if (!Number.isInteger(tabId) || tabId < 0 || !Array.isArray(variants) || variants.length === 0) {
        return false;
      }
      const tabMap = tabs.get(tabId);
      if (!tabMap) return false;
      const masterKey = normalizeMediaKeyUrl(masterUrl) || masterUrl;
      const master = tabMap.get(masterKey);
      if (!master) return false;

      // Mark master hidden rather than deleting so a re-observed fetch doesn't re-add it.
      master.hidden = true;
      master.streamType = 'hls_master';

      for (const variant of variants) {
        if (!variant || !variant.url) continue;
        const variantDirUrl = extractUrlDir(variant.url);

        const recorded = this.record(
          tabId,
          {
            url: variant.url,
            keyUrl: normalizeMediaKeyUrl(variant.url) || variant.url,
            ext: 'mp4',
            mime: 'application/vnd.apple.mpegurl',
            size: 0,
            kind: 'video',
            quality: variant.quality || '',
            kbps: variant.kbps || 0,
            streamType: 'hls',
            streamDirUrl: variantDirUrl,
            segmentUrls: [],
            segmentDurations: [],
            status: 200,
            requestHeaders: master.requestHeaders,
            responseHeaders: [],
            referrer: master.referrer,
          },
          {
            frameId: master.frameId,
            pageUrl: master.pageUrl,
            cookieStoreId: master.cookieStoreId || '',
          }
        );
        // Reassert descending variant quality order even if a lower tier arrived before master.m3u8.
        if (recorded && recorded.item) {
          seq += 1;
          recorded.item.order = seq;
        }
      }

      // Drop any temporary TS-only entry that belongs to the same stream directory hierarchy.
      for (const [k, entry] of Array.from(tabMap.entries())) {
        if (entry.streamType === 'hls_ts' && isHlsEntry(master)) {
          const masterDir = master.streamDirUrl || '';
          if (masterDir && entry.streamDirUrl && entry.streamDirUrl.startsWith(masterDir)) {
            tabMap.delete(k);
          }
        }
      }
      return true;
    },

    listForTab(tabId, frameId = null) {
      if (!Number.isInteger(tabId) || tabId < 0) return [];
      const tabMap = tabs.get(tabId);
      if (!tabMap) return [];
      return sortEntries(tabMap, frameId);
    },

    getItem(tabId, itemIdOrUrl) {
      if (!Number.isInteger(tabId) || tabId < 0 || !itemIdOrUrl) return null;
      const tabMap = tabs.get(tabId);
      if (!tabMap) return null;
      const needle = String(itemIdOrUrl);
      const normalizedNeedle = normalizeMediaKeyUrl(needle);
      for (const entry of tabMap.values()) {
        if (
          entry.id === needle ||
          entry.url === needle ||
          entry.keyUrl === needle ||
          (normalizedNeedle && entry.keyUrl === normalizedNeedle)
        ) {
          return entry;
        }
      }
      return null;
    },

    clearTab(tabId) {
      if (!Number.isInteger(tabId) || tabId < 0) return false;
      return tabs.delete(tabId);
    },

    get tabCount() {
      return tabs.size;
    },
  };
}
