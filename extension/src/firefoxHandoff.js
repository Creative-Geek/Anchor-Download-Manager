/**
 * Firefox download interception and media observation built around blocking `webRequest`.
 *
 * Mirrors the classic desktop integration model on Firefox:
 * - Restricts `webRequest` hooks to navigable frames, objects, images, XHR/fetch, media, and
 *   `other` requests (plus `object_subrequest` when exposed by Firefox).
 * - Never intercepts subresource traffic (`object`, `object_subrequest`, `image`, `xmlhttprequest`,
 *   `media`, or background `tabId < 0` fetches) as blocking file downloads; progressive media and
 *   streaming manifests flow uninterrupted while notifying the video pill and popup.
 * - Tracks multi-hop redirects (`initialUrl`, per-hop cookies, POST-to-GET conversions, and prior
 *   accepted handoffs), correlates orphan `tabId < 0` requests back to owning tabs/frames, and
 *   resolves `webNavigation` frame/opener ancestry for `origin_page`.
 */

import { api, isFirefox, sendNativeMessage } from './browserApi.js';
import { DEFAULT_SETTINGS, MIME_EXTENSION } from './defaults.js';
import {
  contentTypeFilename,
  dispositionFilename,
  dispositionOf,
  headerValue,
  mergeCookieStrings,
} from './headers.js';
import {
  filenameExtension,
  isStreamManifest,
  shouldInterceptDownload,
  urlPathExtension,
  urlQueryExtensions,
} from './interceptor.js';
import {
  captureOriginPage,
  createAddDownloadMessage,
  handleHostResponse,
  isWebPageUrl,
} from './messaging.js';
import { REDIRECT_STATUSES, serializeRequestBody } from './networkCapture.js';

const HOST_NAME = 'com.anchor.host';
const MAX_TRACKED_REQUESTS = 512;
const REQUEST_TTL_MS = 120_000;
const MAX_SUBRESOURCE_CONTEXTS = 64;
const SUBRESOURCE_CONTEXT_TTL_MS = 60_000;
const MAX_FRAME_URLS = 512;
const MAX_OPENER_PAGES = 128;

const FRAME_TYPES = ['main_frame', 'sub_frame'];
const BASE_SUBRESOURCE_TYPES = ['object', 'image', 'xmlhttprequest', 'media'];
const BASE_MONITORED_TYPES = [
  'main_frame',
  'sub_frame',
  'object',
  'image',
  'xmlhttprequest',
  'media',
  'other',
];
const INTERCEPTABLE_STATUSES = new Set([200, 206, 304]);
const REDIRECT_STATUS_SET = new Set(REDIRECT_STATUSES);
const COMPRESSED_ENCODINGS = new Set(['gzip', 'x-gzip', 'deflate', 'br', 'zstd']);

function setBounded(map, key, value, maxSize) {
  if (map.has(key)) map.delete(key);
  map.set(key, value);
  while (map.size > maxSize) {
    map.delete(map.keys().next().value);
  }
}

function pruneTtlMap(map, ttlMs, now) {
  for (const [key, entry] of map) {
    if (!entry || now - entry.at >= ttlMs) {
      map.delete(key);
    }
  }
}

function getResourceTypes(webRequest) {
  const hasObjectSubrequest = Boolean(
    webRequest && webRequest.ResourceType && webRequest.ResourceType.OBJECT_SUBREQUEST
  );
  const subresourceTypes = hasObjectSubrequest
    ? [...BASE_SUBRESOURCE_TYPES, 'object_subrequest']
    : BASE_SUBRESOURCE_TYPES;
  const monitoredTypes = hasObjectSubrequest
    ? [...BASE_MONITORED_TYPES, 'object_subrequest']
    : BASE_MONITORED_TYPES;
  return {
    frameTypes: FRAME_TYPES,
    subresourceSet: new Set(subresourceTypes),
    monitoredTypes,
  };
}

function addWebRequestListener(event, handler, filter, extraInfoSpec) {
  if (!event || typeof event.addListener !== 'function') return false;
  const attempts = extraInfoSpec
    ? [
        [filter, extraInfoSpec],
        [{ urls: filter.urls }, extraInfoSpec],
      ]
    : [[filter], [{ urls: filter.urls }]];
  for (const args of attempts) {
    try {
      event.addListener(handler, ...args);
      return true;
    } catch (_) {}
  }
  return false;
}

function mimeEssence(value) {
  return String(value || '').split(';')[0].trim().toLowerCase();
}

function statusCodeOf(details) {
  const direct = Number(details && details.statusCode);
  if (Number.isInteger(direct) && direct > 0) return direct;
  const line = details && typeof details.statusLine === 'string' ? details.statusLine : '';
  const match = /^HTTP\/\S+\s+(\d{3})\b/i.exec(line.trim());
  return match ? Number(match[1]) : 0;
}

function filenameFromUrl(url) {
  try {
    const seg = new URL(url).pathname.split('/').pop() || '';
    if (!seg) return '';
    try {
      return decodeURIComponent(seg);
    } catch (_) {
      return seg;
    }
  } catch (_) {
    return '';
  }
}

function resolveCandidateFilename(url, responseHeaders) {
  const disposition = headerValue(responseHeaders, 'content-disposition');
  const fromDisposition = dispositionFilename(disposition);
  if (fromDisposition) return fromDisposition;
  const fromContentType = contentTypeFilename(headerValue(responseHeaders, 'content-type'));
  if (fromContentType) return fromContentType;
  return filenameFromUrl(url);
}

function decodedTotalBytes(responseHeaders) {
  const encoding = mimeEssence(headerValue(responseHeaders, 'content-encoding'));
  if (encoding && encoding !== 'identity' && COMPRESSED_ENCODINGS.has(encoding)) {
    return 0;
  }
  const lengthRaw = headerValue(responseHeaders, 'content-length').trim();
  if (!/^\d+$/.test(lengthRaw)) return 0;
  const n = Number(lengthRaw);
  return Number.isSafeInteger(n) && n >= 0 ? n : 0;
}

function plausibleDownload(url, responseHeaders, resolvedFilename) {
  const disposition = headerValue(responseHeaders, 'content-disposition');
  if (dispositionOf(disposition) === 'attachment') return true;
  if (dispositionFilename(disposition)) return true;
  if (contentTypeFilename(headerValue(responseHeaders, 'content-type'))) return true;
  if (resolvedFilename && filenameExtension(resolvedFilename)) return true;
  if (urlPathExtension(url)) return true;
  if (urlQueryExtensions(url).length > 0) return true;
  return Boolean(MIME_EXTENSION[mimeEssence(headerValue(responseHeaders, 'content-type'))]);
}

function validTabId(tabId) {
  return Number.isInteger(tabId) && tabId >= 0 ? tabId : null;
}

function resolveFrameId(details) {
  return Number.isInteger(details && details.frameId) && details.frameId >= 0
    ? details.frameId
    : 0;
}

function applyPostRedirectTransition(state, nextMethod, details) {
  const status = state.priorRedirectStatus;
  if (
    status === 303 ||
    ((status === 301 || status === 302) && state.priorMethod === 'POST')
  ) {
    state.method = 'GET';
    state.rawRequestBody = null;
    state.postData = null;
    state.postContentType = '';
    state.postBodyUnavailable = false;
  } else {
    state.method = nextMethod;
    if (details.requestBody) {
      state.rawRequestBody = details.requestBody;
    }
  }
  state.priorRedirectStatus = 0;
}

function computePostFields(state, requestHeaders) {
  if (state.method !== 'POST') return;
  const contentLength = Number(headerValue(requestHeaders, 'content-length') || 0);
  const serialized = state.rawRequestBody
    ? serializeRequestBody(state.rawRequestBody, requestHeaders)
    : null;
  if (serialized) {
    state.postData = serialized.postData;
    state.postContentType = serialized.postContentType;
    state.postBodyUnavailable = false;
    return;
  }
  if (
    !state.rawRequestBody ||
    state.rawRequestBody.error ||
    (Number.isFinite(contentLength) && contentLength > 0)
  ) {
    state.postBodyUnavailable = true;
  }
}

function ensurePriorPostPromoted(state) {
  if (state.method !== 'POST') return;
  if (typeof state.postData === 'string') {
    if (typeof state.priorPostData !== 'string') {
      state.priorPostData = state.postData;
      state.priorPostContentType = state.postContentType;
    }
    return;
  }
  if (state.rawRequestBody && !state.postBodyUnavailable) {
    const serialized = serializeRequestBody(state.rawRequestBody, state.requestHeaders);
    if (serialized && typeof state.priorPostData !== 'string') {
      state.priorPostData = serialized.postData;
      state.priorPostContentType = serialized.postContentType;
    }
  }
}

function postMetadataForState(state) {
  if (typeof state.postData !== 'string' && typeof state.priorPostData !== 'string') {
    return null;
  }
  return {
    postData: state.postData,
    postContentType: state.postContentType,
    priorPostData: state.priorPostData,
    priorPostContentType: state.priorPostContentType,
  };
}

function sendNativePromise(host, message) {
  return new Promise((resolve, reject) => {
    sendNativeMessage(host, message, (response, error) => {
      if (error) reject(error);
      else resolve(response);
    });
  });
}

export { isFirefox };

/**
 * Installs the blocking `webRequest` interception and non-blocking subresource observation hooks
 * on Firefox, leaving the Chromium `downloads`-based path completely untouched.
 *
 * @param {{
 *   getSettings: () => Promise<object>,
 *   getCookies: (url: string, options?: { storeId?: string, originPage?: string }) => Promise<string>,
 *   handoffs: { tryBegin: (url: string) => Promise<{handoff: boolean}>, end: (url: string) => Promise<void> },
 *   pageForTab: (tabId: number) => string,
 *   onMediaResponse?: (event: object) => void,
 * }} deps
 * @returns {boolean}
 */
export function installFirefoxHandoff({
  getSettings,
  getCookies,
  handoffs,
  pageForTab,
  onMediaResponse,
}) {
  if (!isFirefox) return false;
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

  const { frameTypes, subresourceSet, monitoredTypes } = getResourceTypes(webRequest);
  const requests = new Map();
  const subresourceContextByUrl = new Map();
  const frameUrls = new Map();
  const openerPages = new Map();
  const handoffInFlight = new Set();

  function clearTabState(tabId) {
    if (!Number.isInteger(tabId) || tabId < 0) return;
    openerPages.delete(tabId);
    const prefix = `${tabId}:`;
    for (const key of frameUrls.keys()) {
      if (key.startsWith(prefix)) frameUrls.delete(key);
    }
  }

  function recordFrameUrl(tabId, frameId, url) {
    const id = validTabId(tabId);
    if (id === null || !isWebPageUrl(url)) return;
    setBounded(frameUrls, `${id}:${Number.isInteger(frameId) ? frameId : 0}`, url, MAX_FRAME_URLS);
    if (frameId === 0) openerPages.delete(id);
  }

  function resolveTabPageUrl(tabId) {
    const id = validTabId(tabId);
    if (id === null) return '';
    if (typeof pageForTab === 'function') {
      try {
        const mapped = pageForTab(id);
        if (isWebPageUrl(mapped)) return mapped;
      } catch (_) {}
    }
    const topCommitted = frameUrls.get(`${id}:0`);
    if (isWebPageUrl(topCommitted)) return topCommitted;
    const opener = openerPages.get(id);
    return isWebPageUrl(opener) ? opener : '';
  }

  function findSubresourceContext(url, referer, fallbackPageUrl) {
    const now = Date.now();
    pruneTtlMap(subresourceContextByUrl, SUBRESOURCE_CONTEXT_TTL_MS, now);
    for (const candidate of [url, referer]) {
      if (!candidate) continue;
      const entry = subresourceContextByUrl.get(candidate);
      if (entry) return entry;
    }
    for (const candidate of [referer, fallbackPageUrl]) {
      if (!isWebPageUrl(candidate)) continue;
      for (const [key, frameUrl] of frameUrls) {
        if (frameUrl !== candidate) continue;
        const [tabStr, frameStr] = key.split(':');
        return {
          tabId: Number(tabStr),
          frameId: Number(frameStr) || 0,
          pageUrl: resolveTabPageUrl(Number(tabStr)) || frameUrl,
          cookieStoreId: '',
        };
      }
    }
    return null;
  }

  function recordSubresourceContext(state) {
    if (!state.isSubresource || state.isImage || state.tabId < 0 || !state.url) return;
    const pageUrl = resolveTabPageUrl(state.tabId) || state.pageUrl || '';
    setBounded(
      subresourceContextByUrl,
      state.url,
      {
        at: Date.now(),
        tabId: state.tabId,
        frameId: state.frameId,
        pageUrl,
        cookieStoreId: state.cookieStoreId || '',
      },
      MAX_SUBRESOURCE_CONTEXTS
    );
  }

  function createFreshState(details, now) {
    const type = details.type || '';
    const tabId = Number.isInteger(details.tabId) ? details.tabId : -1;
    const hasExplicitNegativeTab = Number.isInteger(details.tabId) && details.tabId < 0;
    const isFrame = type === 'main_frame' || type === 'sub_frame';
    const isMainFrame = type === 'main_frame';
    const isImage = type === 'image';
    const isOrphan = hasExplicitNegativeTab;
    const isSubresource = isOrphan || subresourceSet.has(type);
    const frameId = resolveFrameId(details);
    const rawPage =
      (!isMainFrame ? resolveTabPageUrl(tabId) : '') ||
      details.documentUrl ||
      details.originUrl ||
      '';

    return {
      at: now,
      requestId: details.requestId,
      method: String(details.method || 'GET').toUpperCase(),
      url: details.url || '',
      initialUrl: details.url || '',
      tabId,
      resolvedTabId: validTabId(details.tabId),
      frameId,
      parentFrameId: Number.isInteger(details.parentFrameId) ? details.parentFrameId : -1,
      type,
      cookieStoreId: typeof details.cookieStoreId === 'string' ? details.cookieStoreId : '',
      incognito: Boolean(details.incognito),
      isFrame,
      isMainFrame,
      isImage,
      isOrphan,
      isSubresource,
      documentUrl: details.documentUrl || '',
      originUrl: details.originUrl || '',
      pageUrl: rawPage,
      requestHeaders: Array.isArray(details.requestHeaders) ? details.requestHeaders.slice() : [],
      initialRequestHeaders: null,
      rawRequestBody: details.requestBody || null,
      postData: null,
      postContentType: '',
      priorPostData: null,
      priorPostContentType: '',
      postBodyUnavailable: false,
      priorRedirectStatus: 0,
      priorMethod: '',
      priorHops: [],
      acceptedHandoff: false,
    };
  }

  function upsertStateFromBeforeRequest(details) {
    if (!details || !details.requestId) return null;
    const now = Date.now();
    pruneTtlMap(requests, REQUEST_TTL_MS, now);

    const existing = requests.get(details.requestId);
    const nextMethod = String(details.method || 'GET').toUpperCase();
    let state;
    if (existing) {
      state = existing;
      state.at = now;
      if (details.url) state.url = details.url;
      if (details.type) {
        state.type = details.type;
        state.isFrame = state.type === 'main_frame' || state.type === 'sub_frame';
        state.isMainFrame = state.type === 'main_frame';
        state.isImage = state.type === 'image';
        state.isSubresource = state.isOrphan || subresourceSet.has(state.type);
      }
      if (Number.isInteger(details.tabId)) state.tabId = details.tabId;
      if (validTabId(details.tabId) !== null) state.resolvedTabId = details.tabId;
      if (Number.isInteger(details.frameId) && details.frameId >= 0) state.frameId = details.frameId;
      if (typeof details.cookieStoreId === 'string' && details.cookieStoreId) {
        state.cookieStoreId = details.cookieStoreId;
      }
      if (details.documentUrl) state.documentUrl = details.documentUrl;
      if (details.originUrl) state.originUrl = details.originUrl;
      if (state.priorRedirectStatus) {
        applyPostRedirectTransition(state, nextMethod, details);
      } else {
        state.method = nextMethod;
        if (details.requestBody) state.rawRequestBody = details.requestBody;
      }
    } else {
      state = createFreshState(details, now);
    }

    if (state.isOrphan && state.resolvedTabId === null) {
      const recovered = findSubresourceContext(
        state.url,
        '',
        state.documentUrl || state.originUrl
      );
      if (recovered) {
        state.resolvedTabId = recovered.tabId;
        state.frameId = recovered.frameId;
        if (!state.pageUrl && recovered.pageUrl) state.pageUrl = recovered.pageUrl;
        if (!state.cookieStoreId && recovered.cookieStoreId) {
          state.cookieStoreId = recovered.cookieStoreId;
        }
      }
    }

    recordSubresourceContext(state);
    setBounded(requests, details.requestId, state, MAX_TRACKED_REQUESTS);
    return state;
  }

  function onBeforeRequest(details) {
    upsertStateFromBeforeRequest(details);
    return {};
  }

  function onBeforeSendHeaders(details) {
    if (!details || !details.requestId) return {};
    const now = Date.now();
    pruneTtlMap(requests, REQUEST_TTL_MS, now);

    let state = requests.get(details.requestId);
    if (!state) {
      state = createFreshState(details, now);
      setBounded(requests, details.requestId, state, MAX_TRACKED_REQUESTS);
    } else {
      state.at = now;
      if (details.url) state.url = details.url;
      if (details.method) state.method = String(details.method).toUpperCase();
      if (details.type && !state.type) {
        state.type = details.type;
        state.isFrame = state.type === 'main_frame' || state.type === 'sub_frame';
        state.isMainFrame = state.type === 'main_frame';
        state.isImage = state.type === 'image';
        state.isSubresource = state.isOrphan || subresourceSet.has(state.type);
      }
      if (Number.isInteger(details.tabId) && details.tabId >= 0) {
        state.tabId = details.tabId;
        state.resolvedTabId = details.tabId;
      }
      if (Number.isInteger(details.frameId) && details.frameId >= 0) {
        state.frameId = details.frameId;
      }
      if (typeof details.cookieStoreId === 'string' && details.cookieStoreId) {
        state.cookieStoreId = details.cookieStoreId;
      }
      if (details.documentUrl) state.documentUrl = details.documentUrl;
      if (details.originUrl) state.originUrl = details.originUrl;
    }

    if (state.acceptedHandoff) {
      return { cancel: true };
    }

    const requestHeaders = Array.isArray(details.requestHeaders)
      ? details.requestHeaders.slice()
      : [];
    state.requestHeaders = requestHeaders;
    if (!state.initialRequestHeaders) {
      state.initialRequestHeaders = requestHeaders.slice();
    }

    if (state.isOrphan && state.resolvedTabId === null) {
      const referer = headerValue(requestHeaders, 'referer');
      const recovered = findSubresourceContext(
        state.url,
        referer,
        state.documentUrl || state.originUrl
      );
      if (recovered) {
        state.resolvedTabId = recovered.tabId;
        state.frameId = recovered.frameId;
        if (!state.pageUrl && recovered.pageUrl) state.pageUrl = recovered.pageUrl;
        if (!state.cookieStoreId && recovered.cookieStoreId) {
          state.cookieStoreId = recovered.cookieStoreId;
        }
      } else if (!state.pageUrl && referer) {
        state.pageUrl = referer;
      }
    }

    computePostFields(state, requestHeaders);
    recordSubresourceContext(state);
    setBounded(requests, details.requestId, state, MAX_TRACKED_REQUESTS);
    return {};
  }

  function recordRedirectHop(state, details, status) {
    state.priorRedirectStatus = status;
    state.priorMethod = state.method;
    ensurePriorPostPromoted(state);
    const hopUrl = details.url || state.url || state.initialUrl;
    const cookieHeader = headerValue(state.requestHeaders, 'cookie');
    const prevHop = state.priorHops[state.priorHops.length - 1];
    if (!prevHop || prevHop.url !== hopUrl || prevHop.cookieHeader !== cookieHeader) {
      state.priorHops.push({
        url: hopUrl,
        cookieHeader,
        cookieStoreId: state.cookieStoreId || '',
      });
    }
    if (details.redirectUrl) {
      state.url = details.redirectUrl;
    }
  }

  function resolveEffectiveTabId(details, state) {
    if (validTabId(details && details.tabId) !== null) return details.tabId;
    if (state && validTabId(state.resolvedTabId) !== null) return state.resolvedTabId;
    return Number.isInteger(details && details.tabId) ? details.tabId : -1;
  }

  function resolveEffectivePageUrl(details, state, tabId) {
    const referer = headerValue(state.requestHeaders, 'referer');
    if (tabId >= 0) {
      const mapped = resolveTabPageUrl(tabId);
      if (mapped) return mapped;
    }
    if (isWebPageUrl(state.pageUrl)) return state.pageUrl;
    const docUrl = (details && details.documentUrl) || state.documentUrl;
    if (isWebPageUrl(docUrl)) return docUrl;
    const origUrl = (details && details.originUrl) || state.originUrl;
    if (isWebPageUrl(origUrl)) return origUrl;
    return isWebPageUrl(referer) ? referer : '';
  }

  function emitMediaObservation(details, state, responseHeaders) {
    if (typeof onMediaResponse !== 'function') return;
    const status = statusCodeOf(details);
    const tabId = resolveEffectiveTabId(details, state);
    const frameId = Number.isInteger(details && details.frameId) && details.frameId >= 0
      ? details.frameId
      : state.frameId;
    const pageUrl = resolveEffectivePageUrl(details, state, tabId);
    try {
      onMediaResponse({
        details,
        url: (details && details.url) || state.url || '',
        statusCode: status,
        type: (details && details.type) || state.type || '',
        tabId,
        frameId,
        pageUrl,
        cookieStoreId: (details && details.cookieStoreId) || state.cookieStoreId || '',
        requestHeaders: state.requestHeaders ? state.requestHeaders.slice() : [],
        responseHeaders: Array.isArray(responseHeaders) ? responseHeaders.slice() : [],
      });
    } catch (_) {}
  }

  async function collectPriorCookies(state, finalUrl, finalCookies, originPage) {
    if (!state.priorHops || state.priorHops.length === 0) return '';
    const segments = [];
    const seen = new Set();
    for (const hop of state.priorHops) {
      if (!hop || !hop.url) continue;
      if (hop.url === finalUrl && (!hop.cookieHeader || hop.cookieHeader === finalCookies)) {
        continue;
      }
      const key = `${hop.url}\0${hop.cookieHeader}\0${hop.cookieStoreId}`;
      if (seen.has(key)) continue;
      seen.add(key);

      let freshHopCookies = '';
      if (hop.url !== finalUrl) {
        try {
          freshHopCookies =
            (await getCookies(hop.url, {
              storeId: hop.cookieStoreId || state.cookieStoreId || '',
              originPage,
            })) || '';
        } catch (_) {}
      }
      const merged = mergeCookieStrings(freshHopCookies, hop.cookieHeader);
      if (merged && merged !== finalCookies) {
        segments.push(merged);
      }
    }
    if (segments.length === 0) return '';
    return mergeCookieStrings(segments[segments.length - 1], ...segments.slice(0, -1));
  }

  async function performBlockingHandoff(details, state, responseHeaders, candidateFilename) {
    const requestId = details.requestId;
    const status = statusCodeOf(details);
    const finalUrl = details.url || state.url || '';
    const initialUrl = state.initialUrl || finalUrl;
    const contentType = mimeEssence(headerValue(responseHeaders, 'content-type')) || 'application/octet-stream';
    const effectiveTabId = resolveEffectiveTabId(details, state);
    const effectivePageUrl = resolveEffectivePageUrl(details, state, effectiveTabId);

    const captureForDecision = {
      status,
      requestHeaders: state.requestHeaders,
      responseHeaders,
      tabId: effectiveTabId,
      pageUrl: effectivePageUrl,
      method: state.method || 'GET',
      postData: state.postData,
      postContentType: state.postContentType,
      priorPostData: state.priorPostData,
      priorPostContentType: state.priorPostContentType,
      postBodyUnavailable: state.postBodyUnavailable,
    };

    const item = {
      id: requestId,
      url: initialUrl,
      finalUrl,
      referrer: headerValue(state.requestHeaders, 'referer') || '',
      filename: candidateFilename,
      mime: contentType,
      totalBytes: decodedTotalBytes(responseHeaders),
      fileSize: decodedTotalBytes(responseHeaders),
      method: state.method || 'GET',
      tabId: effectiveTabId,
      originPage: '',
      userAgent:
        headerValue(state.requestHeaders, 'user-agent') ||
        (typeof navigator !== 'undefined' && navigator.userAgent) ||
        '',
    };

    handoffInFlight.add(requestId);
    try {
      let settings;
      try {
        settings = await getSettings();
      } catch (_) {
        settings = DEFAULT_SETTINGS;
      }

      const decision = shouldInterceptDownload(item, settings, captureForDecision);
      if (!decision.intercept) {
        if (
          decision.reason !== 'disabled' &&
          decision.reason !== 'excluded_domain' &&
          decision.reason !== 'post_body_unavailable'
        ) {
          emitMediaObservation(details, state, responseHeaders);
        }
        return {};
      }

      const gate = await handoffs.tryBegin(item.url);
      if (!gate || !gate.handoff) {
        return {};
      }

      try {
        item.originPage =
          (effectiveTabId >= 0 ? resolveTabPageUrl(effectiveTabId) : '') ||
          (await captureOriginPage(item, {
            capture: captureForDecision,
            tabs: api && api.tabs,
            pageForTab: resolveTabPageUrl,
          }));

        let storeCookies = '';
        try {
          storeCookies =
            (await getCookies(finalUrl, {
              storeId: state.cookieStoreId || '',
              originPage: item.originPage,
            })) || '';
        } catch (_) {}

        const cookies = mergeCookieStrings(
          storeCookies,
          headerValue(state.requestHeaders, 'cookie')
        );
        const priorCookies = await collectPriorCookies(
          state,
          finalUrl,
          cookies,
          item.originPage
        );
        const captureForMessage = {
          status,
          requestHeaders: state.requestHeaders,
          responseHeaders,
        };
        const message = createAddDownloadMessage(
          `ff-${Date.now()}-${requestId}`,
          item,
          cookies,
          {},
          'web_request',
          captureForMessage,
          priorCookies,
          postMetadataForState(state)
        );
        const response = await sendNativePromise(HOST_NAME, message);
        if (handleHostResponse(response).canCancelBrowser) {
          state.acceptedHandoff = true;
          return { cancel: true };
        }
        return {};
      } catch (_) {
        return {};
      } finally {
        handoffs.end(item.url).catch(() => {});
      }
    } finally {
      handoffInFlight.delete(requestId);
      if (!state.acceptedHandoff) {
        requests.delete(requestId);
      }
    }
  }

  function onHeadersReceived(details) {
    if (!details || !details.requestId) return {};
    const status = statusCodeOf(details);
    const now = Date.now();
    let state = requests.get(details.requestId);
    if (!state) {
      state = createFreshState(details, now);
      setBounded(requests, details.requestId, state, MAX_TRACKED_REQUESTS);
    } else {
      state.at = now;
      if (details.url) state.url = details.url;
      if (details.type && !state.type) {
        state.type = details.type;
        state.isFrame = state.type === 'main_frame' || state.type === 'sub_frame';
        state.isMainFrame = state.type === 'main_frame';
        state.isImage = state.type === 'image';
        state.isSubresource = state.isOrphan || subresourceSet.has(state.type);
      }
      if (Number.isInteger(details.tabId) && details.tabId >= 0) {
        state.tabId = details.tabId;
        state.resolvedTabId = details.tabId;
      }
      if (Number.isInteger(details.frameId) && details.frameId >= 0) {
        state.frameId = details.frameId;
      }
      if (typeof details.cookieStoreId === 'string' && details.cookieStoreId) {
        state.cookieStoreId = details.cookieStoreId;
      }
    }

    if (state.acceptedHandoff) {
      if (!REDIRECT_STATUS_SET.has(status)) requests.delete(details.requestId);
      return { cancel: true };
    }

    if (REDIRECT_STATUS_SET.has(status)) {
      recordRedirectHop(state, details, status);
      return {};
    }

    if (!INTERCEPTABLE_STATUSES.has(status)) {
      requests.delete(details.requestId);
      return {};
    }

    const responseHeaders = Array.isArray(details.responseHeaders) ? details.responseHeaders : [];
    const contentType = mimeEssence(headerValue(responseHeaders, 'content-type'));
    const disposition = dispositionOf(headerValue(responseHeaders, 'content-disposition'));

    if (state.isImage && contentType.startsWith('image/')) {
      requests.delete(details.requestId);
      return {};
    }

    if (state.method !== 'GET' && state.method !== 'POST') {
      requests.delete(details.requestId);
      return {};
    }

    if (
      state.isFrame &&
      disposition !== 'attachment' &&
      (contentType === 'text/html' || contentType === 'application/xhtml+xml')
    ) {
      requests.delete(details.requestId);
      return {};
    }

    if (state.method === 'POST' && state.postBodyUnavailable) {
      requests.delete(details.requestId);
      return {};
    }

    if (state.isSubresource) {
      emitMediaObservation(details, state, responseHeaders);
      requests.delete(details.requestId);
      return {};
    }

    const finalUrl = details.url || state.url || '';
    const candidateFilename = resolveCandidateFilename(finalUrl, responseHeaders);

    if (
      isStreamManifest(
        {
          url: state.initialUrl || finalUrl,
          finalUrl,
          filename: candidateFilename,
          mime: contentType,
        },
        contentType
      )
    ) {
      emitMediaObservation(details, state, responseHeaders);
      requests.delete(details.requestId);
      return {};
    }

    if (!plausibleDownload(finalUrl, responseHeaders, candidateFilename)) {
      requests.delete(details.requestId);
      return {};
    }

    return performBlockingHandoff(details, state, responseHeaders, candidateFilename);
  }

  function onBeforeRedirect(details) {
    if (!details || !details.requestId) return;
    const state = requests.get(details.requestId);
    if (!state) return;
    const status = statusCodeOf(details);
    if (REDIRECT_STATUS_SET.has(status) && state.priorRedirectStatus !== status) {
      recordRedirectHop(state, details, status);
    } else if (details.redirectUrl) {
      state.url = details.redirectUrl;
    }
  }

  function onResponseStarted(details) {
    if (!details || !details.requestId) return;
    const status = statusCodeOf(details);
    const type = details.type || '';
    if ((type === 'main_frame' || type === 'sub_frame') && (status === 200 || status === 304)) {
      recordFrameUrl(details.tabId, details.frameId, details.url);
    }
    if (!handoffInFlight.has(details.requestId)) {
      requests.delete(details.requestId);
    }
  }

  function cleanupRequest(details) {
    if (!details || !details.requestId) return;
    if (!handoffInFlight.has(details.requestId)) {
      requests.delete(details.requestId);
    }
  }

  const monitoredFilter = { urls: ['http://*/*', 'https://*/*'], types: monitoredTypes };
  const frameFilter = { urls: ['http://*/*', 'https://*/*'], types: frameTypes };

  addWebRequestListener(webRequest.onBeforeRequest, onBeforeRequest, monitoredFilter, [
    'requestBody',
  ]);
  const hasBeforeSend = addWebRequestListener(
    webRequest.onBeforeSendHeaders,
    onBeforeSendHeaders,
    monitoredFilter,
    ['requestHeaders', 'blocking']
  );
  const hasHeadersReceived = addWebRequestListener(
    webRequest.onHeadersReceived,
    onHeadersReceived,
    monitoredFilter,
    ['responseHeaders', 'blocking']
  );
  if (!hasBeforeSend || !hasHeadersReceived) return false;

  addWebRequestListener(webRequest.onBeforeRedirect, onBeforeRedirect, frameFilter);
  addWebRequestListener(webRequest.onResponseStarted, onResponseStarted, monitoredFilter);
  addWebRequestListener(webRequest.onCompleted, cleanupRequest, monitoredFilter);
  addWebRequestListener(webRequest.onErrorOccurred, cleanupRequest, monitoredFilter);

  const webNavigation = api && api.webNavigation;
  if (webNavigation) {
    if (
      webNavigation.onCommitted &&
      typeof webNavigation.onCommitted.addListener === 'function'
    ) {
      try {
        webNavigation.onCommitted.addListener((details) => {
          if (details && isWebPageUrl(details.url)) {
            recordFrameUrl(details.tabId, details.frameId, details.url);
          }
        });
      } catch (_) {}
    }
    if (
      webNavigation.onHistoryStateUpdated &&
      typeof webNavigation.onHistoryStateUpdated.addListener === 'function'
    ) {
      try {
        webNavigation.onHistoryStateUpdated.addListener((details) => {
          if (details && isWebPageUrl(details.url)) {
            recordFrameUrl(details.tabId, details.frameId, details.url);
          }
        });
      } catch (_) {}
    }
    if (
      webNavigation.onCreatedNavigationTarget &&
      typeof webNavigation.onCreatedNavigationTarget.addListener === 'function'
    ) {
      try {
        webNavigation.onCreatedNavigationTarget.addListener((details) => {
          const targetId = validTabId(details && details.tabId);
          if (targetId === null) return;
          const openerUrl = resolveTabPageUrl(details.sourceTabId);
          if (openerUrl) {
            setBounded(openerPages, targetId, openerUrl, MAX_OPENER_PAGES);
          }
        });
      } catch (_) {}
    }
  }

  const tabs = api && api.tabs;
  if (tabs && tabs.onRemoved && typeof tabs.onRemoved.addListener === 'function') {
    try {
      tabs.onRemoved.addListener((tabId) => clearTabState(tabId));
    } catch (_) {}
  }

  return true;
}
