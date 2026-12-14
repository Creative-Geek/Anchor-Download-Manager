/**
 * Native Messaging envelopes and response handling for Anchor Downloader.
 *
 * Invariant I6: The browser download must never be cancelled or erased
 * unless the native host has explicitly returned an 'accepted' response.
 */

import {
  dispositionOf,
  headerValue,
  headersToObject,
  REQUEST_HEADER_DROP,
  REQUEST_HEADER_DROP_PREFIXES,
  RESPONSE_HEADER_DROP,
} from './headers.js';

/**
 * The handoff contract version, not the product version. It moves only when the host must reject
 * an older extension (a breaking handoff change). App-only releases leave it alone, so updating
 * the app does not ask for an extension reload. Keep in step with `MIN_EXTENSION_API` in the host.
 */
export const EXTENSION_API = 1;

/**
 * The loaded extension's product version, for logs and display. Compatibility is `EXTENSION_API`;
 * the host does not gate on this number.
 *
 * @returns {string}
 */
function extensionVersion() {
  try {
    const runtime =
      (globalThis.chrome && globalThis.chrome.runtime) ||
      (globalThis.browser && globalThis.browser.runtime);
    return runtime && typeof runtime.getManifest === 'function'
      ? String(runtime.getManifest().version || '')
      : '';
  } catch {
    return '';
  }
}

/**
 * Creates an `add_download` Native Messaging request envelope.
 *
 * The last parameter carries the read-only `webRequest` capture for the URL, so the host gets the
 * captured HTTP session (request/response headers, status, disposition and MIME). The envelope's
 * `size` comes from the download item (`totalBytes`, the decoded total), not from the captured
 * `Content-Length`.
 * Without a capture the envelope keeps its previous shape and the new fields are empty/zero.
 *
 * @param {string} id - Correlation ID
 * @param {object} item - Download item
 * @param {string} [cookies] - Cookie header string
 * @param {object} [headers] - HTTP headers object
 * @param {string} [origin='downloads_api'] - Trigger origin ('downloads_api', 'context_menu', 'ui')
 * @param {{ status?: number, requestHeaders?: Array, responseHeaders?: Array } | null} [capture]
 * @param {string} [priorCookies] - Cookies of the initial URL when Chrome redirected to `finalUrl`
 * @returns {object} Request message
 */
export function createAddDownloadMessage(
  id,
  item,
  cookies = '',
  headers = {},
  origin = 'downloads_api',
  capture = null,
  priorCookies = '',
  post = null
) {
  const captured = capture && typeof capture === 'object' ? capture : null;
  const responseHeaders = captured ? captured.responseHeaders : null;
  const headerStatus = Number(captured ? captured.status : 0);
  const responseMime = String(headerValue(responseHeaders, 'content-type') || '')
    .split(';')[0]
    .trim()
    .toLowerCase();
  const totalBytes = Number(item.totalBytes);

  const segmentUrls = Array.isArray(item.segmentUrls)
    ? item.segmentUrls.filter((u) => typeof u === 'string' && u.length > 0)
    : [];
  const rawDurations = Array.isArray(item.segmentDurations) ? item.segmentDurations : [];
  const segmentDurations =
    segmentUrls.length > 0 && rawDurations.length === segmentUrls.length
      ? rawDurations.map((d) => {
          const n = Number(d);
          return Number.isFinite(n) && n >= 0 ? n : 0;
        })
      : [];

  const msg = {
    v: 1,
    id,
    type: 'add_download',
    ext_version: extensionVersion(),
    ext_api: EXTENSION_API,
    url: item.url,
    final_url: item.finalUrl || item.url,
    referrer: item.referrer || '',
    // The page the user was on when the download started; reopened by "Refresh download address"
    // ahead of the Referer header.
    origin_page: item.originPage || '',
    filename: item.filename || '',
    mime: item.mime || responseMime || 'application/octet-stream',
    // Handoff size uses Chrome's decoded download total (`downloadItem.totalBytes`), not the
    // response Content-Length: for a gzip response that header is the compressed length, which
    // would make the job stop early. `0` means unknown; the host probes or the transfer's first
    // response supplies it.
    size: Number.isFinite(totalBytes) && totalBytes > 0 ? totalBytes : 0,
    // Chrome downloads API handoff carries the browser User-Agent explicitly because no raw
    // browser request-header dump is included on that path.
    user_agent: item.userAgent || '',
    cookies: cookies || '',
    // Initial-hop cookies for a browser redirect chain; the host merges them before the target
    // host's cookies, first occurrence wins.
    prior_cookies: priorCookies || '',
    headers: headers || {},
    origin: origin || 'downloads_api',
    // Captured HTTP session headers from webRequest.
    request_headers: captured
      ? headersToObject(captured.requestHeaders, {
          drop: REQUEST_HEADER_DROP,
          dropPrefixes: REQUEST_HEADER_DROP_PREFIXES,
        })
      : {},
    response_headers: captured ? headersToObject(responseHeaders, { drop: RESPONSE_HEADER_DROP }) : {},
    status: Number.isFinite(headerStatus) ? headerStatus : 0,
    disposition: dispositionOf(headerValue(responseHeaders, 'content-disposition')),
  };

  const postSource = post && typeof post === 'object' ? post : captured;
  if (postSource && typeof postSource === 'object') {
    if (typeof postSource.postData === 'string') {
      msg.post_data = postSource.postData;
      if (postSource.postContentType) {
        msg.post_content_type = postSource.postContentType;
      }
    }
    if (typeof postSource.priorPostData === 'string' && postSource.priorPostData.length > 0) {
      msg.prior_post_data = postSource.priorPostData;
      if (postSource.priorPostContentType) {
        msg.prior_post_content_type = postSource.priorPostContentType;
      }
    }
  }

  if (segmentUrls.length > 0) {
    msg.segment_urls = segmentUrls;
    if (segmentDurations.length === segmentUrls.length && segmentDurations.some((d) => d > 0)) {
      msg.segment_durations = segmentDurations;
    }
  }

  return msg;
}

/**
 * HTTP(S) only: the tabs API returns `chrome://` pages and about:blank too, and neither can be
 * opened as a download's origin page.
 *
 * @param {string} value
 * @returns {boolean}
 */
export function isWebPageUrl(value) {
  if (!value || typeof value !== 'string') return false;
  try {
    const { protocol } = new URL(value);
    return protocol === 'http:' || protocol === 'https:';
  } catch (_) {
    return false;
  }
}

/**
 * The page to reopen when this download's address expires (top-level origin page), not
 * the Referer header. It comes from the tab that made the request, in this order:
 *
 * 1. the live `tabId -> page URL` map fed by the top-frame content script;
 * 2. the page Chromium recorded on the request itself (`documentUrl`);
 * 3. an explicit lookup of that tab;
 * 4. the active tab, only for handoffs where no tab context was captured at all.
 *
 * `downloadItem.referrer` is deliberately never used here. A page with a `no-referrer` policy
 * (Google Drive) has an empty Referer and still has a perfectly good parent page; the host keeps
 * the two fields separate.
 *
 * @param {object} downloadItem - Chrome downloads item (kept for the context-menu/fallback path)
 * @param {{
 *   capture?: { tabId?: number, pageUrl?: string } | null,
 *   tabs?: { get?: Function, query: Function } | null,
 *   pageForTab?: ((tabId: number) => string) | null
 * }} [options]
 * @returns {Promise<string>}
 */
export async function captureOriginPage(downloadItem, options = {}) {
  const { capture = null, tabs = null, pageForTab = null } = options || {};
  const tabId =
    capture && Number.isInteger(capture.tabId) && capture.tabId >= 0 ? capture.tabId : null;

  // The content script knows the top-level page; the request's documentUrl may be a subframe.
  if (tabId !== null && typeof pageForTab === 'function') {
    try {
      const mapped = pageForTab(tabId);
      if (isWebPageUrl(mapped)) return mapped;
    } catch (_) {
      // A broken map must not lose the request-level fallback below.
    }
  }

  if (capture && isWebPageUrl(capture.pageUrl)) {
    return capture.pageUrl;
  }

  const api = tabs || (typeof chrome !== 'undefined' && chrome.tabs ? chrome.tabs : null);
  if (tabId !== null && api && typeof api.get === 'function') {
    try {
      const tab = await api.get(tabId);
      if (tab && isWebPageUrl(tab.url)) return tab.url;
    } catch (_) {
      // The tab may have closed between the request and the handoff.
    }
  }

  // Legacy path: an item with no webRequest capture at all. The active tab is a guess, so it is
  // used only when neither the request nor its tab gave us a page.
  if (!api) return '';
  try {
    const found = await api.query({ active: true, lastFocusedWindow: true });
    const url = Array.isArray(found) && found.length > 0 ? found[0].url : '';
    return isWebPageUrl(url) ? url : '';
  } catch (_) {
    return '';
  }
}

/**
 * Evaluates the host response under Invariant I6 rules.
 *
 * @param {object} resp - Host JSON response
 * @returns {{ canCancelBrowser: boolean, jobId?: string, action?: string, reason?: string, needsConfirm?: boolean }}
 */
export function handleHostResponse(resp) {
  if (!resp || typeof resp !== 'object') {
    return {
      canCancelBrowser: false,
      reason: 'empty_response',
    };
  }

  // Invariant I6 Enforcement: canCancelBrowser is ONLY true when response type is "accepted"
  if (resp.type === 'accepted') {
    return {
      canCancelBrowser: true,
      jobId: resp.job_id,
      action: resp.action || 'new',
    };
  }

  if (resp.type === 'rejected') {
    return {
      canCancelBrowser: false,
      reason: resp.reason || 'rejected',
    };
  }

  if (resp.type === 'refresh_candidate') {
    return {
      canCancelBrowser: false,
      needsConfirm: Boolean(resp.needs_user_confirm),
      jobId: resp.job_id,
    };
  }

  return {
    canCancelBrowser: false,
    reason: `unknown_response_type: ${resp.type}`,
  };
}

/**
 * Creates a `hello` Native Messaging request envelope.
 *
 * @param {string} id - Correlation ID
 * @param {string} [extVersion='0.1.0'] - Extension version
 * @returns {object} Request message
 */
export function createHelloMessage(id, extVersion = '0.1.0') {
  return {
    v: 1,
    id,
    type: 'hello',
    ext_version: extVersion,
  };
}

/**
 * Evaluates the host hello response for one-shot popup connectivity check.
 *
 * @param {object|null} resp - Host JSON response
 * @param {object|null} [lastError] - chrome.runtime.lastError object if any
 * @returns {{ online: boolean, hostVersion?: string, error?: string }}
 */
export function handleHelloResponse(resp, lastError = null) {
  if (lastError) {
    return {
      online: false,
      error: lastError.message || 'connection_error',
    };
  }

  if (!resp || typeof resp !== 'object') {
    return {
      online: false,
      error: 'empty_response',
    };
  }

  if (resp.type === 'hello') {
    return {
      online: true,
      hostVersion: resp.host_version || '0.1.0',
    };
  }

  return {
    online: false,
    error: resp.reason || `unexpected_response_type: ${resp.type}`,
  };
}

