/**
 * Read-only network observation for the MV3 extension.
 *
 * Manifest V3 has no blocking `webRequest`: nothing here cancels or rewrites a request. It only
 * remembers the request/response headers of recent http(s) requests so the decisions and the
 * handoff can be made from what the server actually said.
 *
 * Everything lives in memory, in this service-worker instance. That is deliberate: the capture is
 * written by the `webRequest` event and read moments later by the `downloads` event for the same
 * download, so a worker restart loses nothing that mattered. The map stays bounded (a burst of
 * image loads must not grow it) with a hard cap and a short TTL.
 */

import { headerValue } from './headers.js';

export const MAX_CAPTURED_URLS = 200;
export const CAPTURE_TTL_MS = 60_000;

export const REDIRECT_STATUSES = [301, 302, 303, 307, 308];

function isRedirect(status) {
  return REDIRECT_STATUSES.includes(Number(status));
}

function encodeFormComponent(value) {
  return encodeURIComponent(String(value ?? '')).replace(/%20/g, '+');
}

function decodeUtf8(bytes) {
  return new TextDecoder('utf-8', { fatal: false }).decode(
    bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes)
  );
}

/**
 * Serializes a WebExtension `webRequest.onBeforeRequest` `requestBody` object into a replayable
 * text body + Content-Type.
 *
 * @param {object | null | undefined} requestBody
 * @param {Array<{name: string, value?: string}>} [requestHeaders]
 * @returns {{ postData: string, postContentType: string } | null}
 */
export function serializeRequestBody(requestBody, requestHeaders = []) {
  if (!requestBody || typeof requestBody !== 'object') return null;

  const contentType = String(headerValue(requestHeaders, 'content-type') || '').trim();
  const mime = contentType.split(';')[0].trim().toLowerCase();

  if (Array.isArray(requestBody.raw) && requestBody.raw.length > 0) {
    let total = 0;
    const chunks = [];
    for (const part of requestBody.raw) {
      if (!part || !part.bytes) return null;
      const view =
        part.bytes instanceof Uint8Array ? part.bytes : new Uint8Array(part.bytes);
      chunks.push(view);
      total += view.byteLength;
    }
    if (total === 0) {
      return {
        postData: '',
        postContentType: contentType || 'application/x-www-form-urlencoded',
      };
    }
    const merged = new Uint8Array(total);
    let offset = 0;
    for (const view of chunks) {
      merged.set(view, offset);
      offset += view.byteLength;
    }
    return {
      postData: decodeUtf8(merged),
      postContentType: contentType || 'application/x-www-form-urlencoded',
    };
  }

  if (requestBody.formData && typeof requestBody.formData === 'object') {
    const formData = requestBody.formData;
    if (mime === 'multipart/form-data') {
      const match = /\bboundary=(?:"([^"]+)"|([^;\s]+))/i.exec(contentType);
      const boundary =
        (match && (match[1] || match[2])) ||
        `----WebKitFormBoundary${Math.random().toString(36).slice(2)}`;
      const outType =
        match && (match[1] || match[2])
          ? contentType
          : `multipart/form-data; boundary=${boundary}`;
      const parts = [];
      for (const key of Object.keys(formData)) {
        const values = Array.isArray(formData[key]) ? formData[key] : [formData[key]];
        for (const val of values) {
          const rendered = val instanceof ArrayBuffer || ArrayBuffer.isView(val)
            ? decodeUtf8(val)
            : String(val ?? '');
          parts.push(
            `--${boundary}\r\nContent-Disposition: form-data; name="${key}"\r\n\r\n${rendered}\r\n`
          );
        }
      }
      if (parts.length === 0) return null;
      parts.push(`--${boundary}--\r\n`);
      return {
        postData: parts.join(''),
        postContentType: outType,
      };
    }

    if (!mime || mime === 'application/x-www-form-urlencoded') {
      const pairs = [];
      for (const key of Object.keys(formData)) {
        const encodedKey = encodeFormComponent(key);
        const values = Array.isArray(formData[key]) ? formData[key] : [formData[key]];
        for (const val of values) {
          const encodedVal =
            val instanceof ArrayBuffer || ArrayBuffer.isView(val)
              ? encodeFormComponent(decodeUtf8(val))
              : encodeFormComponent(val);
          pairs.push(`${encodedKey}=${encodedVal}`);
        }
      }
      return {
        postData: pairs.join('&'),
        postContentType: contentType || 'application/x-www-form-urlencoded',
      };
    }
  }

  return null;
}

function attachPostMetadata(target, entry) {
  if (entry.method && entry.method !== 'GET') target.method = entry.method;
  if (typeof entry.postData === 'string') target.postData = entry.postData;
  if (entry.postContentType) target.postContentType = entry.postContentType;
  if (typeof entry.priorPostData === 'string') target.priorPostData = entry.priorPostData;
  if (entry.priorPostContentType) target.priorPostContentType = entry.priorPostContentType;
  if (entry.postBodyUnavailable) target.postBodyUnavailable = true;
}

/**
 * Creates the bounded URL -> { request, response } store.
 *
 * @param {{ maxEntries?: number, ttlMs?: number, now?: () => number }} [options]
 */
export function createNetworkCapture({
  maxEntries = MAX_CAPTURED_URLS,
  ttlMs = CAPTURE_TTL_MS,
  now = () => Date.now(),
} = {}) {
  const entries = new Map();

  // Expire by age first, then evict the oldest inserts until the cap holds.
  function prune(t) {
    for (const [url, entry] of entries) {
      if (t - entry.at >= ttlMs) entries.delete(url);
    }
    while (entries.size > maxEntries) {
      entries.delete(entries.keys().next().value);
    }
  }

  function remember(url, t, mutate) {
    if (!url) return;
    prune(t);
    const existing = entries.get(url);
    const entry = existing || {
      at: t,
      status: 0,
      requestHeaders: [],
      responseHeaders: [],
      tabId: null,
      pageUrl: '',
      method: 'GET',
      postData: null,
      postContentType: '',
      priorPostData: null,
      priorPostContentType: '',
      postBodyUnavailable: false,
    };
    mutate(entry);
    entry.at = t;
    // Re-inserting keeps eviction order honest when an old URL is refreshed.
    if (existing) entries.delete(url);
    entries.set(url, entry);
    prune(t);
  }

  // The tab and page are properties of the request, not of the headers. They travel with the URL
  // entry so the handoff can ask which page started it after the request itself is gone.
  function applyContext(entry, tabId, pageUrl) {
    if (tabId !== null && tabId !== undefined) {
      const id = Number(tabId);
      if (Number.isInteger(id) && id >= 0) entry.tabId = id;
    }
    if (typeof pageUrl === 'string' && pageUrl) entry.pageUrl = pageUrl;
  }

  function formatEntry(entry) {
    const result = {
      status: entry.status || 0,
      requestHeaders: entry.requestHeaders.slice(),
      responseHeaders: entry.responseHeaders.slice(),
    };
    if (entry.tabId !== null && entry.tabId !== undefined) result.tabId = entry.tabId;
    if (entry.pageUrl) result.pageUrl = entry.pageUrl;
    attachPostMetadata(result, entry);
    return result;
  }

  return {
    /**
     * @param {string} url
     * @param {Array<{name: string, value?: string}>} requestHeaders
     * @param {{
     *   at?: number,
     *   tabId?: number,
     *   pageUrl?: string,
     *   method?: string,
     *   postData?: string | null,
     *   postContentType?: string,
     *   priorPostData?: string | null,
     *   priorPostContentType?: string,
     *   postBodyUnavailable?: boolean
     * }} [options]
     */
    rememberRequest(url, requestHeaders, options = {}) {
      const {
        at,
        tabId,
        pageUrl,
        method,
        postData,
        postContentType,
        priorPostData,
        priorPostContentType,
        postBodyUnavailable,
      } = options || {};
      remember(url, typeof at === 'number' ? at : now(), (entry) => {
        entry.requestHeaders = Array.isArray(requestHeaders) ? requestHeaders.slice() : [];
        if (typeof method === 'string' && method) entry.method = method.toUpperCase();
        if (typeof postData === 'string') {
          entry.postData = postData;
        } else if (method && method.toUpperCase() !== 'POST') {
          entry.postData = null;
        }
        if (typeof postContentType === 'string' && postContentType) {
          entry.postContentType = postContentType;
        } else if (method && method.toUpperCase() !== 'POST') {
          entry.postContentType = '';
        }
        if (typeof priorPostData === 'string') entry.priorPostData = priorPostData;
        if (typeof priorPostContentType === 'string' && priorPostContentType) {
          entry.priorPostContentType = priorPostContentType;
        }
        if (postBodyUnavailable === true) {
          entry.postBodyUnavailable = true;
        } else if (method && method.toUpperCase() !== 'POST') {
          entry.postBodyUnavailable = false;
        }
        applyContext(entry, tabId, pageUrl);
      });
    },

    /**
     * @param {string} url
     * @param {number} statusCode
     * @param {Array<{name: string, value?: string}>} responseHeaders
     * @param {{ at?: number, tabId?: number, pageUrl?: string, priorPostData?: string | null, priorPostContentType?: string }} [options]
     */
    rememberResponse(url, statusCode, responseHeaders, options = {}) {
      const { at, tabId, pageUrl, priorPostData, priorPostContentType } = options || {};
      remember(url, typeof at === 'number' ? at : now(), (entry) => {
        const status = Number(statusCode);
        entry.status = Number.isFinite(status) ? status : 0;
        entry.responseHeaders = Array.isArray(responseHeaders) ? responseHeaders.slice() : [];
        if (typeof priorPostData === 'string') entry.priorPostData = priorPostData;
        if (typeof priorPostContentType === 'string' && priorPostContentType) {
          entry.priorPostContentType = priorPostContentType;
        }
        applyContext(entry, tabId, pageUrl);
      });
    },

    /**
     * Reads captured metadata for `url` without removing it.
     *
     * @param {string} url
     * @returns {{ status: number, requestHeaders: Array, responseHeaders: Array, tabId?: number, pageUrl?: string } | null}
     */
    peek(url) {
      if (!url) return null;
      prune(now());
      const entry = entries.get(url);
      if (!entry) return null;
      return formatEntry(entry);
    },

    /**
     * Removes and returns the captured metadata for exactly this URL.
     *
     * @param {string} url
     * @returns {{ status: number, requestHeaders: Array, responseHeaders: Array, tabId?: number, pageUrl?: string } | null}
     */
    take(url) {
      if (!url) return null;
      prune(now());
      const entry = entries.get(url);
      if (!entry) return null;
      entries.delete(url);
      return formatEntry(entry);
    },

    get size() {
      return entries.size;
    },
  };
}

const defaultCapture = createNetworkCapture();

/**
 * The active service worker's capture store, written by the `webRequest` listeners.
 */
export function rememberRequest(url, requestHeaders, options) {
  defaultCapture.rememberRequest(url, requestHeaders, options);
}

export function rememberResponse(url, statusCode, responseHeaders, options) {
  defaultCapture.rememberResponse(url, statusCode, responseHeaders, options);
}

export function peek(url) {
  return defaultCapture.peek(url);
}

export function take(url) {
  return defaultCapture.take(url);
}

/**
 * Correlates a download item with its capture. The `downloads` item carries `url` (the original
 * request) and `finalUrl` (after redirects); the headers may have been recorded under either, so
 * both are tried. Redirect hops are skipped — a download that answers 302 and then 200 is a 200
 * download — and both entries are consumed.
 *
 * @param {string[]} urls - candidate URLs, most specific first
 * @param {ReturnType<typeof createNetworkCapture>} [capture]
 * @returns {{ status: number, requestHeaders: Array, responseHeaders: Array } | null}
 */
export function takeForUrls(urls, capture = defaultCapture) {
  const merged = { status: 0, requestHeaders: [], responseHeaders: [] };
  let found = false;
  for (const url of urls || []) {
    if (!url || typeof url !== 'string') continue;
    const entry = capture.take(url);
    if (!entry) continue;
    found = true;
    // A hop is not an answer: it may contribute the request headers (the browser sent those),
    // but never the status or the response headers the decision reads.
    const answered = !isRedirect(entry.status);
    if (!merged.status && answered && entry.status) merged.status = entry.status;
    if (merged.requestHeaders.length === 0 && entry.requestHeaders.length > 0) {
      merged.requestHeaders = entry.requestHeaders;
    }
    if (answered && merged.responseHeaders.length === 0 && entry.responseHeaders.length > 0) {
      merged.responseHeaders = entry.responseHeaders;
    }
    if (answered) {
      if (entry.method && !merged.method) merged.method = entry.method;
      if (typeof entry.postData === 'string' && typeof merged.postData !== 'string') {
        merged.postData = entry.postData;
        if (entry.postContentType) merged.postContentType = entry.postContentType;
      }
      if (entry.postBodyUnavailable) merged.postBodyUnavailable = true;
    } else if (typeof entry.postData === 'string' && typeof merged.priorPostData !== 'string') {
      // A POST redirect hop promotes its request body into `priorPostData` (`U0_PD`), never as
      // active `postData` on the final GET target.
      merged.priorPostData = entry.postData;
      if (entry.postContentType) merged.priorPostContentType = entry.postContentType;
    }
    if (typeof entry.priorPostData === 'string' && typeof merged.priorPostData !== 'string') {
      merged.priorPostData = entry.priorPostData;
      if (entry.priorPostContentType) merged.priorPostContentType = entry.priorPostContentType;
    }
    // The first hop is usually the page's own request, so keep the first page context found.
    if (merged.tabId === undefined && entry.tabId !== undefined) merged.tabId = entry.tabId;
    if (!merged.pageUrl && entry.pageUrl) merged.pageUrl = entry.pageUrl;
  }
  return found ? merged : null;
}

export function takeForDownload(item, capture = defaultCapture) {
  if (!item) return null;
  // The end of the chain first, so a redirect's entry cannot stand in for the answer.
  return takeForUrls(
    [item.finalUrl && item.finalUrl !== item.url ? item.finalUrl : '', item.url],
    capture
  );
}

/**
 * Attaches the observe-only `webRequest` listeners. Returns false when the API is unavailable
 * (tests, or a runtime that refused the permission) so the caller can carry on without capture.
 *
 * `extraHeaders` is requested on the request side so the browser hands over headers it otherwise
 * hides (Referer, Accept-Language, Accept-Encoding, Cookie). It is observe-only; the blocking
 * variant (`webRequestBlocking`) is never requested. Response headers (Content-Type, Length,
 * Disposition) are visible without it, so the response listener skips the extra cost.
 *
 * @param {object} [chromeApi]
 * @param {ReturnType<typeof createNetworkCapture>} [capture]
 * @param {{ onResponseObserved?: (event: object) => void }} [options]
 * @returns {boolean}
 */
export function installNetworkCapture(chromeApi = null, capture = defaultCapture, options = {}) {
  const api = chromeApi || (typeof chrome !== 'undefined' ? chrome : null);
  const webRequest = api && api.webRequest;
  if (
    !webRequest ||
    !webRequest.onBeforeSendHeaders ||
    typeof webRequest.onBeforeSendHeaders.addListener !== 'function' ||
    !webRequest.onHeadersReceived ||
    typeof webRequest.onHeadersReceived.addListener !== 'function'
  ) {
    return false;
  }

  const onResponseObserved =
    options && typeof options.onResponseObserved === 'function' ? options.onResponseObserved : null;
  const reqHeadersById = new Map();
  const reqStateById = new Map();

  function rememberReqState(requestId, state) {
    if (!requestId) return;
    if (reqStateById.size >= MAX_CAPTURED_URLS) {
      reqStateById.delete(reqStateById.keys().next().value);
    }
    reqStateById.set(requestId, state);
  }

  const filter = { urls: ['http://*/*', 'https://*/*'] };
  const initiatorUrl = (details) => {
    const raw = details && typeof details.initiator === 'string' ? details.initiator.trim() : '';
    return raw.startsWith('http://') || raw.startsWith('https://') ? raw : '';
  };
  // `documentUrl` is the page the request was made from (Chrome 106+); `originUrl` is the
  // fallback for runtimes that predate it; `initiator` identifies Service Worker / worker fetches
  // where both are omitted. `tabId` ties both to the tab reported by the content script.
  const contextOf = (details) => ({
    tabId: details && details.tabId,
    pageUrl:
      (details && (details.documentUrl || details.originUrl || initiatorUrl(details))) || '',
  });
  try {
    if (
      webRequest.onBeforeRequest &&
      typeof webRequest.onBeforeRequest.addListener === 'function'
    ) {
      try {
        webRequest.onBeforeRequest.addListener(
          (details) => {
            if (!details || !details.requestId) return;
            const prev = reqStateById.get(details.requestId);
            const nextMethod = String(details.method || 'GET').toUpperCase();
            if (prev && prev.priorRedirectStatus) {
              const converted =
                prev.priorRedirectStatus === 303 ||
                ((prev.priorRedirectStatus === 301 || prev.priorRedirectStatus === 302) &&
                  prev.priorMethod === 'POST');
              prev.method = converted ? 'GET' : nextMethod;
              if (converted) {
                prev.rawRequestBody = null;
                prev.postData = null;
                prev.postContentType = '';
                prev.postBodyUnavailable = false;
              } else {
                prev.rawRequestBody = details.requestBody || prev.rawRequestBody || null;
              }
              prev.priorRedirectStatus = 0;
              return;
            }
            rememberReqState(details.requestId, {
              method: nextMethod,
              rawRequestBody: details.requestBody || null,
              postData: null,
              postContentType: '',
              priorPostData: prev ? prev.priorPostData : null,
              priorPostContentType: prev ? prev.priorPostContentType : '',
              postBodyUnavailable: false,
              priorRedirectStatus: 0,
              priorMethod: nextMethod,
            });
          },
          filter,
          ['requestBody']
        );
      } catch (err) {
        console.warn('Anchor onBeforeRequest capture unavailable:', err);
      }
    }

    webRequest.onBeforeSendHeaders.addListener(
      (details) => {
        if (onResponseObserved && details && details.requestId) {
          if (reqHeadersById.size >= MAX_CAPTURED_URLS) {
            reqHeadersById.delete(reqHeadersById.keys().next().value);
          }
          reqHeadersById.set(
            details.requestId,
            Array.isArray(details.requestHeaders) ? details.requestHeaders.slice() : []
          );
        }

        const state = details && details.requestId ? reqStateById.get(details.requestId) : null;
        const method = String(details?.method || state?.method || 'GET').toUpperCase();
        const postOptions = {};
        if (method === 'POST') {
          postOptions.method = 'POST';
          const contentLength = Number(headerValue(details?.requestHeaders, 'content-length') || 0);
          const serialized = state?.rawRequestBody
            ? serializeRequestBody(state.rawRequestBody, details?.requestHeaders)
            : null;
          if (serialized) {
            postOptions.postData = serialized.postData;
            postOptions.postContentType = serialized.postContentType;
            if (state) {
              state.postData = serialized.postData;
              state.postContentType = serialized.postContentType;
              state.postBodyUnavailable = false;
            }
          } else if (
            !state?.rawRequestBody ||
            state.rawRequestBody.error ||
            (Number.isFinite(contentLength) && contentLength > 0)
          ) {
            if (!state?.rawRequestBody || state.rawRequestBody.error || contentLength > 0) {
              postOptions.postBodyUnavailable = true;
              if (state) state.postBodyUnavailable = true;
            }
          }
          if (state && typeof state.priorPostData === 'string') {
            postOptions.priorPostData = state.priorPostData;
            if (state.priorPostContentType) {
              postOptions.priorPostContentType = state.priorPostContentType;
            }
          }
        } else if (state && typeof state.priorPostData === 'string') {
          postOptions.method = method;
          postOptions.priorPostData = state.priorPostData;
          if (state.priorPostContentType) {
            postOptions.priorPostContentType = state.priorPostContentType;
          }
        }

        capture.rememberRequest(details.url, details.requestHeaders, {
          ...contextOf(details),
          ...postOptions,
        });
      },
      filter,
      ['requestHeaders', 'extraHeaders']
    );
    webRequest.onHeadersReceived.addListener(
      (details) => {
        const ctx = contextOf(details);
        const state = details && details.requestId ? reqStateById.get(details.requestId) : null;
        if (state && isRedirect(details.statusCode)) {
          state.priorRedirectStatus = Number(details.statusCode);
          state.priorMethod = state.method;
          if (state.method === 'POST' && typeof state.postData === 'string') {
            if (typeof state.priorPostData !== 'string') {
              state.priorPostData = state.postData;
              state.priorPostContentType = state.postContentType;
            }
          }
        }
        const respOptions = { ...ctx };
        if (state && typeof state.priorPostData === 'string') {
          respOptions.priorPostData = state.priorPostData;
          if (state.priorPostContentType) {
            respOptions.priorPostContentType = state.priorPostContentType;
          }
        }
        capture.rememberResponse(
          details.url,
          details.statusCode,
          details.responseHeaders,
          respOptions
        );
        if (details && details.requestId && !isRedirect(details.statusCode)) {
          reqStateById.delete(details.requestId);
        }
        if (onResponseObserved && details) {
          let requestHeaders = [];
          if (details.requestId && reqHeadersById.has(details.requestId)) {
            requestHeaders = reqHeadersById.get(details.requestId);
            reqHeadersById.delete(details.requestId);
          } else if (typeof capture.peek === 'function') {
            const peeked = capture.peek(details.url);
            if (peeked && Array.isArray(peeked.requestHeaders)) {
              requestHeaders = peeked.requestHeaders;
            }
          }
          try {
            onResponseObserved({
              details,
              url: details.url || '',
              statusCode: details.statusCode,
              type: details.type || '',
              tabId: ctx.tabId,
              frameId: Number.isInteger(details.frameId) ? details.frameId : 0,
              pageUrl: ctx.pageUrl,
              requestHeaders,
              responseHeaders: Array.isArray(details.responseHeaders) ? details.responseHeaders : [],
            });
          } catch (_) {}
        }
      },
      filter,
      ['responseHeaders']
    );
  } catch (err) {
    console.warn('Anchor network capture not installed:', err);
    return false;
  }
  return true;
}
