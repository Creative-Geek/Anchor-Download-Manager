/**
 * Anchor Downloader - Background Service Worker (Manifest V3)
 *
 * Implements browser download interception and native messaging communication.
 * Invariant I6: The browser download is cancelled and erased ONLY after the
 * native host explicitly returns an 'accepted' response.
 */

import {
  shouldInterceptDownload,
  isExcludedDomain,
  RESTORED_ITEM_AGE_MS,
  urlPathExtension,
} from './src/interceptor.js';
import {
  createAddDownloadMessage,
  handleHostResponse,
  captureOriginPage,
  isWebPageUrl,
} from './src/messaging.js';
import { headerValue, mergeCookieStrings } from './src/headers.js';
import {
  classifyMediaResponse,
  createMediaCaptureStore,
  isHlsManifestUrlOrMime,
  parseM3u8,
  sanitizeMediaTitle,
  toPublicMediaItem,
  urlBasenameWithoutExt,
} from './src/mediaCapture.js';
import { createHandoffTracker } from './src/handoffTracker.js';
import { installNetworkCapture, takeForDownload } from './src/networkCapture.js';
import { ensureDownloadUiVisible } from './src/uiOptions.js';
import { DEFAULT_SETTINGS } from './src/defaults.js';
import { api, sendNativeMessage } from './src/browserApi.js';
import { installFirefoxHandoff, isFirefox } from './src/firefoxHandoff.js';
import { createDownloadTotals } from './src/downloadTotals.js';
import { resolveMediaTabId } from './src/mediaTabResolver.js';

const HOST_NAME = 'com.anchor.host';
const CONTEXT_MENU_ID = 'anchor-download-link';
const TAB_PAGE_PORT = 'anchor-tab-page';
const POPUP_PORT = 'anchor-popup';

// The top-level page of each tab, fed by content.js (`sender.url` -> tab id). It is deliberately not the Referer:
// Google Drive sends no Referer and still has a parent folder page.
const tabPages = new Map();
const tabTitles = new Map();
const tabPorts = new Map(); // tabId -> Set<{ port, frameId }>
const popupPorts = new Map(); // tabId -> Set<Port>
const anchoredFramesByTab = new Map(); // tabId -> Set<frameId>
const mediaStore = createMediaCaptureStore();

function setFrameAnchored(tabId, frameId, anchored) {
  if (!Number.isInteger(tabId) || tabId < 0 || !Number.isInteger(frameId) || frameId < 0) {
    return false;
  }
  let frames = anchoredFramesByTab.get(tabId);
  if (anchored) {
    if (!frames) {
      frames = new Set();
      anchoredFramesByTab.set(tabId, frames);
    }
    if (frames.has(frameId)) return false;
    frames.add(frameId);
    return true;
  }
  if (!frames || !frames.has(frameId)) return false;
  frames.delete(frameId);
  if (frames.size === 0) anchoredFramesByTab.delete(tabId);
  return true;
}

function pageNavigationKey(rawUrl) {
  try {
    const parsed = new URL(rawUrl);
    return `${parsed.origin}${parsed.pathname}${parsed.search}`;
  } catch (_) {
    return String(rawUrl || '').split('#')[0];
  }
}

function rememberTabPage(tabId, url, isInitialDocument = false) {
  if (!Number.isInteger(tabId) || tabId < 0 || !isWebPageUrl(url)) return;
  const previous = tabPages.get(tabId);
  if (isInitialDocument || (previous && pageNavigationKey(previous) !== pageNavigationKey(url))) {
    mediaStore.clearTab(tabId);
    anchoredFramesByTab.delete(tabId);
    tabTitles.delete(tabId);
  }
  tabPages.set(tabId, url);
}

const pendingManifestFetches = new Map();
const resolvingManifests = new Set();

function resolveManifestFetchResult(message) {
  const pending = pendingManifestFetches.get(message.requestId);
  if (!pending) return;
  pendingManifestFetches.delete(message.requestId);
  clearTimeout(pending.timer);
  pending.resolve(message.ok && typeof message.text === 'string' ? message.text : null);
}

async function fetchManifestViaTabPort(tabId, url) {
  const entries = Number.isInteger(tabId) && tabId >= 0 ? tabPorts.get(tabId) : null;
  if (!entries || entries.size === 0) return null;
  const sorted = Array.from(entries).sort((a, b) => a.frameId - b.frameId);
  const target = sorted[0];
  if (!target || !target.port) return null;

  const requestId = `mf-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
  return await new Promise((resolve) => {
    const timer = setTimeout(() => {
      pendingManifestFetches.delete(requestId);
      resolve(null);
    }, 2500);
    pendingManifestFetches.set(requestId, { resolve, timer });
    try {
      target.port.postMessage({ type: 'fetch_manifest', requestId, url });
    } catch (_) {
      pendingManifestFetches.delete(requestId);
      clearTimeout(timer);
      resolve(null);
    }
  });
}

async function fetchManifestText(tabId, url) {
  if (!url) return null;
  const fromPage = await fetchManifestViaTabPort(tabId, url);
  if (fromPage) return fromPage;
  for (const fetchInit of [undefined, { credentials: 'include' }]) {
    try {
      const resp = await fetch(url, fetchInit);
      if (resp && resp.ok) {
        const text = await resp.text();
        if (text) return text;
      }
    } catch (_) {}
  }
  return null;
}

// Fallback opener-page URL per newly opened tab until frame 0 commits a real document URL.
const openerPages = new Map();
let firstPartyIsolateEnabled = null;

async function isFirstPartyIsolateEnabled() {
  if (!isFirefox) return false;
  if (firstPartyIsolateEnabled !== null) return firstPartyIsolateEnabled;
  try {
    const pref =
      api && api.privacy && api.privacy.websites && api.privacy.websites.firstPartyIsolate;
    if (pref && typeof pref.get === 'function') {
      const res = await pref.get({});
      firstPartyIsolateEnabled = Boolean(res && res.value);
      return firstPartyIsolateEnabled;
    }
  } catch (_) {}
  firstPartyIsolateEnabled = false;
  return false;
}

function postMediaListToPort(port, tabId, frameId) {
  if (!port || !Number.isInteger(tabId) || tabId < 0) return;
  const items = mediaStore.listForTab(tabId, frameId).map(toPublicMediaItem).filter(Boolean);
  const anchoredFrames = Array.from(anchoredFramesByTab.get(tabId) || []);
  try {
    port.postMessage({ type: 'media_captured', frameId, items, anchoredFrames });
  } catch (_) {}
}

function postPopupMediaToPort(port, tabId) {
  if (!port || !Number.isInteger(tabId) || tabId < 0) return;
  const items = mediaStore.listForTab(tabId, null).map(toPublicMediaItem).filter(Boolean);
  try {
    port.postMessage({
      type: 'popup_media',
      tabId,
      pageTitle: tabTitles.get(tabId) || '',
      items,
    });
  } catch (_) {}
}

function broadcastMediaToTab(tabId) {
  const entries = tabPorts.get(tabId);
  if (entries && entries.size > 0) {
    for (const entry of Array.from(entries)) {
      postMediaListToPort(entry.port, tabId, entry.frameId);
    }
  }
  const popups = popupPorts.get(tabId);
  if (popups && popups.size > 0) {
    for (const port of Array.from(popups)) {
      postPopupMediaToPort(port, tabId);
    }
  }
}

function handlePopupPortConnect(port) {
  let subscribedTabId = null;
  const detach = () => {
    if (!Number.isInteger(subscribedTabId) || subscribedTabId < 0) return;
    const set = popupPorts.get(subscribedTabId);
    if (set) {
      set.delete(port);
      if (set.size === 0) popupPorts.delete(subscribedTabId);
    }
    subscribedTabId = null;
  };

  port.onDisconnect.addListener(() => {
    try {
      if (api && api.runtime) void api.runtime.lastError;
    } catch (_) {}
    detach();
  });

  port.onMessage.addListener((message) => {
    if (!message || typeof message !== 'object') return;
    if (message.type === 'popup_init') {
      detach();
      if (Number.isInteger(message.tabId) && message.tabId >= 0) {
        subscribedTabId = message.tabId;
        let set = popupPorts.get(subscribedTabId);
        if (!set) {
          set = new Set();
          popupPorts.set(subscribedTabId, set);
        }
        set.add(port);
        postPopupMediaToPort(port, subscribedTabId);
      }
    } else if (message.type === 'download_media') {
      const targetTabId = Number.isInteger(message.tabId) ? message.tabId : subscribedTabId;
      sendMediaDownloadToHost(targetTabId, message, port);
    }
  });
}

if (api && api.runtime && api.runtime.onConnect) {
  api.runtime.onConnect.addListener((port) => {
    if (port && port.name === POPUP_PORT) {
      handlePopupPortConnect(port);
      return;
    }
    if (!port || port.name !== TAB_PAGE_PORT) return;
    const sender = port.sender || {};
    const tab = sender.tab || {};
    const tabId = tab.id;
    const frameId = Number.isInteger(sender.frameId) ? sender.frameId : 0;

    // Only the top-level document owns the tab's origin_page (`all_frames: true` runs in iframes
    // too for video pills, and subframes must never overwrite the parent URL).
    if (frameId === 0) {
      rememberTabPage(tabId, sender.url || tab.url || '');
    }

    let portEntry = null;
    if (Number.isInteger(tabId) && tabId >= 0) {
      let entries = tabPorts.get(tabId);
      if (!entries) {
        entries = new Set();
        tabPorts.set(tabId, entries);
      }
      portEntry = { port, frameId };
      entries.add(portEntry);
      postMediaListToPort(port, tabId, frameId);
    }

    port.onDisconnect.addListener(() => {
      // Consume Chrome's disconnect status (e.g. bfcache eviction) so Chrome never logs
      // "Unchecked runtime.lastError" when bfcache evicts a page port.
      try {
        if (api && api.runtime) void api.runtime.lastError;
      } catch (_) {}
      if (portEntry && Number.isInteger(tabId) && tabId >= 0) {
        const entries = tabPorts.get(tabId);
        if (entries) {
          entries.delete(portEntry);
          if (entries.size === 0) tabPorts.delete(tabId);
        }
        if (setFrameAnchored(tabId, frameId, false)) {
          broadcastMediaToTab(tabId);
        }
      }
    });

    port.onMessage.addListener((message) => {
      if (!message || typeof message !== 'object') return;
      if (message.type === 'page_url') {
        if (frameId === 0) {
          rememberTabPage(tabId, message.url, Boolean(message.initial));
          if (typeof message.pageTitle === 'string' && message.pageTitle.trim()) {
            tabTitles.set(tabId, message.pageTitle.trim());
          }
        }
        postMediaListToPort(port, tabId, frameId);
      } else if (message.type === 'query_media') {
        postMediaListToPort(port, tabId, frameId);
      } else if (message.type === 'pill_state') {
        if (setFrameAnchored(tabId, frameId, Boolean(message.anchored))) {
          broadcastMediaToTab(tabId);
        }
      } else if (message.type === 'download_media') {
        sendMediaDownloadToHost(tabId, message, port);
      } else if (message.type === 'fetch_manifest_result') {
        resolveManifestFetchResult(message);
      } else if (message.type === 'discovered_manifests' && Array.isArray(message.urls)) {
        for (const manifestUrl of message.urls) {
          handleObservedMediaResponse({
            tabId,
            frameId,
            url: manifestUrl,
            statusCode: 200,
            type: 'xmlhttprequest',
            requestHeaders: [],
            responseHeaders: [],
            pageUrl: tabPages.get(tabId) || '',
          }).catch(() => {});
        }
      }
    });
  });
}

if (api && api.tabs && api.tabs.onRemoved) {
  api.tabs.onRemoved.addListener((tabId) => {
    tabPages.delete(tabId);
    tabTitles.delete(tabId);
    openerPages.delete(tabId);
    tabPorts.delete(tabId);
    popupPorts.delete(tabId);
    anchoredFramesByTab.delete(tabId);
    mediaStore.clearTab(tabId);
  });
}
if (api && api.tabs && api.tabs.onReplaced) {
  api.tabs.onReplaced.addListener((addedTabId, removedTabId) => {
    const page = tabPages.get(removedTabId);
    const title = tabTitles.get(removedTabId);
    const openerPage = openerPages.get(removedTabId);
    tabPages.delete(removedTabId);
    tabTitles.delete(removedTabId);
    openerPages.delete(removedTabId);
    tabPorts.delete(removedTabId);
    popupPorts.delete(removedTabId);
    anchoredFramesByTab.delete(removedTabId);
    mediaStore.clearTab(removedTabId);
    if (page) tabPages.set(addedTabId, page);
    if (title) tabTitles.set(addedTabId, title);
    if (openerPage) openerPages.set(addedTabId, openerPage);
  });
}
if (api && api.tabs && api.tabs.onUpdated) {
  api.tabs.onUpdated.addListener((tabId, changeInfo, tab) => {
    if (!Number.isInteger(tabId) || tabId < 0) return;
    const nextUrl = (changeInfo && changeInfo.url) || (tab && tab.url) || '';
    if (isWebPageUrl(nextUrl)) {
      rememberTabPage(tabId, nextUrl);
      openerPages.delete(tabId);
    }
    const nextTitle =
      (changeInfo && typeof changeInfo.title === 'string' && changeInfo.title.trim()) ||
      (tab && typeof tab.title === 'string' && tab.title.trim()) ||
      '';
    if (nextTitle) {
      tabTitles.set(tabId, nextTitle);
    }
  });
}
if (api && api.webNavigation) {
  if (api.webNavigation.onCommitted) {
    api.webNavigation.onCommitted.addListener((details) => {
      if (
        !details ||
        details.frameId !== 0 ||
        !Number.isInteger(details.tabId) ||
        details.tabId < 0
      ) {
        return;
      }
      if (isWebPageUrl(details.url)) {
        rememberTabPage(details.tabId, details.url, true);
        openerPages.delete(details.tabId);
      }
    });
  }
  if (api.webNavigation.onHistoryStateUpdated) {
    api.webNavigation.onHistoryStateUpdated.addListener((details) => {
      if (
        !details ||
        details.frameId !== 0 ||
        !Number.isInteger(details.tabId) ||
        details.tabId < 0
      ) {
        return;
      }
      if (isWebPageUrl(details.url)) {
        rememberTabPage(details.tabId, details.url);
      }
    });
  }
  if (api.webNavigation.onCreatedNavigationTarget) {
    api.webNavigation.onCreatedNavigationTarget.addListener((details) => {
      if (!details || !Number.isInteger(details.tabId) || details.tabId < 0) return;
      const openerUrl =
        (Number.isInteger(details.sourceTabId) &&
          (tabPages.get(details.sourceTabId) || openerPages.get(details.sourceTabId))) ||
        '';
      if (isWebPageUrl(openerUrl)) {
        openerPages.set(details.tabId, openerUrl);
      }
    });
  }
}
if (
  isFirefox &&
  api &&
  api.privacy &&
  api.privacy.websites &&
  api.privacy.websites.firstPartyIsolate &&
  api.privacy.websites.firstPartyIsolate.onChange
) {
  api.privacy.websites.firstPartyIsolate.onChange.addListener((details) => {
    firstPartyIsolateEnabled = Boolean(details && details.value);
  });
}

// Observe-only `webRequest` capture: request/response headers for the decision and the handoff.
// Nothing here cancels or rewrites a request (MV3 has no blocking webRequest). Firefox uses its
// own blocking listener in `firefoxHandoff.js` instead.
if (!isFirefox) {
  installNetworkCapture(undefined, undefined, {
    onResponseObserved: (event) => {
      handleObservedMediaResponse(event).catch(() => {});
    },
  });
}

// excludedExtensions is no longer a default, but is still read so a user-set list keeps applying.
const SETTINGS_SCHEMA = { ...DEFAULT_SETTINGS, excludedExtensions: [] };

const memorySessionFallback = new Map();
const sessionStore = {
  async get(key) {
    const store = api && api.storage && api.storage.session;
    if (store && typeof store.get === 'function') {
      const data = await store.get(key);
      return data[key];
    }
    return memorySessionFallback.get(key);
  },
  async set(key, value) {
    const store = api && api.storage && api.storage.session;
    if (store && typeof store.set === 'function') {
      await store.set({ [key]: value });
      return;
    }
    memorySessionFallback.set(key, value);
  },
};
const handoffs = createHandoffTracker({ store: sessionStore });

/** Reads the stored settings with the defaults filled in; both runtimes return a Promise here. */
function getSettings() {
  return Promise.resolve(api.storage.local.get(SETTINGS_SCHEMA)).then((stored) => ({
    ...SETTINGS_SCHEMA,
    ...(stored || {}),
  }));
}

function createContextMenu() {
  if (!api || !api.contextMenus) return;
  // Removing first keeps this idempotent: re-creating an existing id raises a runtime.lastError.
  api.contextMenus.removeAll(() => {
    api.contextMenus.create(
      {
        id: CONTEXT_MENU_ID,
        title: 'Download with Anchor',
        contexts: ['link', 'image', 'video', 'audio'],
      },
      () => {
        if (api.runtime && api.runtime.lastError) {
          console.warn('Anchor context menu not created:', api.runtime.lastError.message);
        }
      }
    );
  });
}

// Leaves Chrome's own downloads visible when not intercepted; repair the profile-wide hidden
// state older versions set, then never hide it again. Firefox uses its blocking handoff and
// has no browser download item to show.
if (!isFirefox) {
  ensureDownloadUiVisible(api.downloads);
}

// Initialize default settings and context menus on installation
api.runtime.onInstalled.addListener(() => {
  Promise.resolve(api.storage.local.get(DEFAULT_SETTINGS)).then((stored) => {
    api.storage.local.set(stored);
    if (!isFirefox) {
      ensureDownloadUiVisible(api.downloads);
    }
  });

  createContextMenu();
});

/**
 * Reads browser cookies for a URL using the Chrome cookies API (DLMan pattern).
 * Handles ports in URLs (RFC 6265) and queries both domain and normalized URL.
 * Formats them as a standard HTTP 'Cookie: name=val; ...' string for the host engine.
 */
function parseOriginParts(originPage) {
  if (!originPage || !isWebPageUrl(originPage)) return { scheme: '', host: '' };
  try {
    const u = new URL(originPage);
    return { scheme: u.protocol, host: u.hostname.toLowerCase() };
  } catch (_) {
    return { scheme: '', host: '' };
  }
}

function cookieMatchesOrigin(cookie, originScheme, originHost) {
  const topLevel = cookie && cookie.partitionKey && cookie.partitionKey.topLevelSite;
  if (!topLevel) return true;
  if (!originHost) return true;
  try {
    const partUrl = new URL(topLevel);
    if (originScheme && partUrl.protocol !== originScheme) return false;
    const partHost = partUrl.hostname.toLowerCase();
    return originHost === partHost || originHost.endsWith(`.${partHost}`);
  } catch (_) {
    return false;
  }
}

async function queryCookiesSafe(query) {
  try {
    const result = await api.cookies.getAll(query);
    return Array.isArray(result) ? result : [];
  } catch (_) {
    return null;
  }
}

async function queryFirstSupportedCookies(queries) {
  for (const q of queries) {
    const res = await queryCookiesSafe(q);
    if (res !== null) return res;
  }
  return [];
}

async function getCookiesForUrl(rawUrl, options = {}) {
  try {
    if (!api || !api.cookies) return '';
    let parsed;
    try {
      parsed = new URL(rawUrl);
    } catch (_) {
      return '';
    }

    const { storeId = '', originPage = '' } = options || {};
    const validStoreId = typeof storeId === 'string' && storeId ? storeId : '';
    const { scheme: originScheme, host: originHost } = parseOriginParts(originPage);
    const isolate = isFirefox ? await isFirstPartyIsolateEnabled() : false;

    // Query by URL first: the API then applies domain/path matching, including parent-domain
    // cookies such as `.google.com` for `drive.google.com`. On Firefox, also scope by
    // cookieStoreId and include partitioned/first-party-isolated cookies.
    const urlWithoutPort = `${parsed.protocol}//${parsed.hostname}${parsed.pathname}`;
    const buildQueries = (base) => {
      if (!isFirefox) return [base];
      const withStore = validStoreId ? { ...base, storeId: validStoreId } : base;
      const list = [];
      if (isolate) {
        list.push({ ...withStore, firstPartyDomain: null, partitionKey: {} });
        list.push({ ...withStore, firstPartyDomain: null });
      }
      list.push({ ...withStore, partitionKey: {} });
      list.push(withStore);
      if (validStoreId) list.push(base);
      return list;
    };

    let cookies = await queryFirstSupportedCookies(buildQueries({ url: urlWithoutPort }));

    // A URL the API rejects (rare) still gets the host-scoped fallback.
    if (!cookies || cookies.length === 0) {
      cookies = await queryFirstSupportedCookies(buildQueries({ domain: parsed.hostname }));
    }

    if (!cookies || cookies.length === 0) return '';

    const filtered = isFirefox
      ? cookies.filter((c) => cookieMatchesOrigin(c, originScheme, originHost))
      : cookies.slice();
    if (isFirefox) {
      filtered.sort((a, b) => {
        const ap = a && a.partitionKey && a.partitionKey.topLevelSite ? 0 : 1;
        const bp = b && b.partitionKey && b.partitionKey.topLevelSite ? 0 : 1;
        return ap - bp;
      });
    }

    // Deduplicate by name if multiple cookies matched across paths or partitions.
    const map = new Map();
    for (const c of filtered) {
      if (c && c.name && !map.has(c.name)) {
        map.set(c.name, c.value);
      }
    }
    return Array.from(map.entries())
      .map(([name, val]) => `${name}=${val}`)
      .join('; ');
  } catch (err) {
    console.warn('Anchor getCookiesForUrl failed:', err);
    return '';
  }
}

// Context menu click handler. Explicit user action: bypasses the allowlist, but not excluded domains.
api && api.contextMenus && api.contextMenus.onClicked && api.contextMenus.onClicked.addListener((info, tab) => {
  const targetUrl = info.linkUrl || info.srcUrl;
  if (!targetUrl) return;

  getSettings().then(async (settings) => {
    if (isExcludedDomain(targetUrl, settings)) {
      console.log('Anchor skipped excluded domain (context menu):', targetUrl);
      return;
    }

    const id = `ctx-${Date.now()}`;
    const dummyItem = {
      url: targetUrl,
      finalUrl: targetUrl,
      referrer: info.pageUrl || '',
      originPage: info.pageUrl || '',
      filename: '',
      mime: '',
      fileSize: 0,
      userAgent: navigator.userAgent,
    };

    const cookies = await getCookiesForUrl(targetUrl, {
      storeId: tab && tab.cookieStoreId,
      originPage: info.pageUrl || (tab && tab.url) || '',
    });
    const msg = createAddDownloadMessage(id, dummyItem, cookies, {}, 'context_menu');
    sendNativeMessage(HOST_NAME, msg, (response, error) => {
      if (error) {
        console.warn('Anchor native host unreachable:', error.message);
        return;
      }
      const res = handleHostResponse(response);
      console.log('Context menu download response:', res);
    });
  }).catch((err) => console.warn('Anchor context menu failed:', err));
});

// Track download items currently in-flight to prevent duplicate interception
const pendingDownloads = new Map();

// Chrome fills DownloadItem.totalBytes after onCreated; downloads.onChanged carries the value.
// The live sprints trace showed 0 at onCreated and 6594 (the real 6.43 KB ZIP) on onChanged.
const downloadTotals = createDownloadTotals();

/**
 * Preliminary filter for downloads that should never be paused or intercepted.
 */
function shouldIgnoreEarly(downloadItem) {
  if (!downloadItem || !downloadItem.url) return true;

  const url = downloadItem.url.trim();
  let protocol = '';
  try {
    protocol = new URL(url).protocol;
  } catch (_) {
    return true;
  }

  // Only http(s) can be fetched by the engine
  if (protocol !== 'http:' && protocol !== 'https:') {
    return true;
  }

  // Chrome re-creates unfinished downloads at browser start
  if (downloadItem.startTime) {
    const startedAt = Date.parse(downloadItem.startTime);
    if (Number.isFinite(startedAt) && Date.now() - startedAt > RESTORED_ITEM_AGE_MS) {
      return true;
    }
  }

  return false;
}

// Chrome's downloads API path. Firefox has no onDeterminingFilename and uses the blocking
// webRequest handoff in `firefoxHandoff.js` instead (ADR-0116).
if (!isFirefox && api && api.downloads) {
// Intercept browser downloads: Phase 1 (onCreated)
// Immediately pause the download at millisecond 1 to prevent socket streaming before decision
api.downloads.onCreated.addListener((downloadItem) => {
  if (pendingDownloads.has(downloadItem.id)) {
    return;
  }

  if (shouldIgnoreEarly(downloadItem)) {
    return;
  }

  api.storage.local.get(SETTINGS_SCHEMA, (settings) => {
    if (!settings || settings.enabled === false || settings.bypassKeyHeld) {
      return;
    }

    if ([downloadItem.url, downloadItem.finalUrl].some((u) => u && isExcludedDomain(u, settings))) {
      return;
    }

    // Freeze browser download immediately so it doesn't race or consume bandwidth
    api.downloads.pause(downloadItem.id, () => {
      if (api.runtime && api.runtime.lastError) {}
    });

    pendingDownloads.set(downloadItem.id, {
      id: downloadItem.id,
      url: downloadItem.url,
      paused: true,
      handled: false,
    });

    // Fallback if onDeterminingFilename is not supported in this runtime
    if (!api || !api.downloads || !api.downloads.onDeterminingFilename) {
      evaluateAndHandoff(downloadItem, null, settings, Number(downloadItem.totalBytes));
    }
  });
});

// Intercept browser downloads: Phase 2 (onDeterminingFilename)
// Evaluates download when Content-Disposition and filename have been resolved by Chromium
if (
  !isFirefox &&
  api &&
  api.downloads &&
  typeof api.downloads.onDeterminingFilename === 'object' &&
  api.downloads.onDeterminingFilename.addListener
) {
  api.downloads.onDeterminingFilename.addListener((downloadItem, suggest) => {
    // Read the DownloadItem's totalBytes synchronously during onDeterminingFilename before the
    // settings storage round-trip and cookie awaits; a later read can see a stale 0.
    const sizeAtEvent = Number(downloadItem.totalBytes);
    const pending = pendingDownloads.get(downloadItem.id);
    if (pending && pending.handled) {
      suggest();
      return;
    }

    if (shouldIgnoreEarly(downloadItem)) {
      suggest();
      return;
    }

    api.storage.local.get(SETTINGS_SCHEMA, (settings) => {
      evaluateAndHandoff(downloadItem, suggest, settings, sizeAtEvent);
    });

    // Keep the async suggest callback open
    return true;
  });
}

// Clean up tracker on terminal download states
if (!isFirefox && api && api.downloads && api.downloads.onChanged) {
  api.downloads.onChanged.addListener((delta) => {
    if (!delta) return;
    if (delta.totalBytes) {
      downloadTotals.note(delta.id, Number(delta.totalBytes.current));
    }
    if (
      delta.state &&
      (delta.state.current === 'complete' || delta.state.current === 'interrupted')
    ) {
      pendingDownloads.delete(delta.id);
      downloadTotals.forget(delta.id);
    }
  });
}
}

function evaluateAndHandoff(downloadItem, suggest, settings, sizeAtEvent = Number(downloadItem.totalBytes)) {
  const pending = pendingDownloads.get(downloadItem.id);
  if (pending && pending.handled) {
    if (typeof suggest === 'function') suggest();
    return;
  }

  // Consumed once per item: evaluated again, the item reuses the same capture.
  let capture = pending ? pending.capture : undefined;
  if (capture === undefined) {
    capture = takeForDownload(downloadItem);
    if (pending) pending.capture = capture;
  }

  const decision = shouldInterceptDownload(downloadItem, settings, capture);
  console.log(
    `Anchor decision: ${decision.intercept ? 'intercept' : 'skip'} (${decision.reason || 'no-reason'}) ` +
      `id=${downloadItem.id} file=${JSON.stringify(downloadItem.filename || '')} ` +
      `mime=${JSON.stringify(downloadItem.mime || '')} status=${(capture && capture.status) || 0} ` +
      `startTime=${downloadItem.startTime || ''} ` +
      `state=${downloadItem.state || ''} paused=${downloadItem.paused} exists=${downloadItem.exists} ` +
      `url=${downloadItem.url}`
  );

  if (!decision.intercept) {
    if (typeof suggest === 'function') {
      suggest();
    }
    if (pending && pending.paused) {
      api.downloads.resume(downloadItem.id, () => {
        if (api.runtime && api.runtime.lastError) {}
      });
    }
    pendingDownloads.delete(downloadItem.id);
    return;
  }

  if (pending) {
    pending.handled = true;
  } else {
    pendingDownloads.set(downloadItem.id, {
      id: downloadItem.id,
      url: downloadItem.url,
      paused: true,
      handled: true,
    });
  }

  handoffs
    .tryBegin(downloadItem.url)
    .then((gate) => {
      if (!gate.handoff) {
        if (typeof suggest === 'function') suggest();
        pendingDownloads.delete(downloadItem.id);
        api.downloads.resume(downloadItem.id, () => {
          if (api.runtime && api.runtime.lastError) {}
        });
        console.log('Anchor handoff skipped, letting browser handle it. Reason:', gate.reason);
        return;
      }
      sendDownloadToHost(downloadItem, suggest, capture, sizeAtEvent);
    })
    .catch((err) => {
      if (typeof suggest === 'function') suggest();
      pendingDownloads.delete(downloadItem.id);
      api.downloads.resume(downloadItem.id, () => {
        if (api.runtime && api.runtime.lastError) {}
      });
      handoffs.end(downloadItem.url).catch(() => {});
      console.warn('Anchor handoff gate failed, letting browser handle it:', err);
    });
}

async function sendDownloadToHost(downloadItem, suggest, capture = null, sizeAtEvent = 0) {
  const correlationId = `dl-${Date.now()}-${downloadItem.id}`;
  const targetUrl = downloadItem.finalUrl || downloadItem.url;
  const cookies = await getCookiesForUrl(targetUrl);
  // Keep the initial hop's cookies only when Chrome moved to a different final URL; the host
  // merges them first.
  const priorCookies =
    downloadItem.finalUrl && downloadItem.finalUrl !== downloadItem.url
      ? await getCookiesForUrl(downloadItem.url)
      : '';
  // The page the download came from, for "Refresh download address" to reopen later.
  // The request's tab id selects the live content-script page; the Referer is a separate field
  // and is never substituted here.
  const originPage = await captureOriginPage(downloadItem, {
    capture,
    tabs: api && api.tabs,
    pageForTab: (tabId) => tabPages.get(tabId) || '',
  });
  // Read `totalBytes` from the fresh onDeterminingFilename item (and Chrome's follow-up
  // downloads.onChanged update when `totalBytes` starts at 0) without forwarding browser header
  // dumps. Pass a null capture: the decision above already used it; the host gets only handoff
  // metadata (URLs, filename, MIME, size, referrer, cookies, UA).
  const sizeAtMessage =
    Number.isFinite(sizeAtEvent) && sizeAtEvent > 0
      ? sizeAtEvent
      : await downloadTotals.wait(downloadItem.id, 0);
  const size = Number.isFinite(sizeAtMessage) && sizeAtMessage > 0 ? sizeAtMessage : 0;
  const itemForMessage = {
    ...downloadItem,
    totalBytes: size,
    originPage,
    userAgent: navigator.userAgent,
  };
  const postMetadata =
    capture &&
    (typeof capture.postData === 'string' || typeof capture.priorPostData === 'string')
      ? {
          postData: capture.postData,
          postContentType: capture.postContentType,
          priorPostData: capture.priorPostData,
          priorPostContentType: capture.priorPostContentType,
        }
      : null;
  const msg = createAddDownloadMessage(
    correlationId,
    itemForMessage,
    cookies,
    {},
    'downloads_api',
    null,
    priorCookies,
    postMetadata
  );

  sendNativeMessage(HOST_NAME, msg, (response, error) => {
    pendingDownloads.delete(downloadItem.id);
    handoffs.end(downloadItem.url).catch(() => {});

    if (error) {
      console.warn(
        'Anchor native host unavailable, letting browser download proceed:',
        error.message
      );
      if (typeof suggest === 'function') {
        suggest();
      }
      api.downloads.resume(downloadItem.id, () => {
        if (api.runtime && api.runtime.lastError) {}
      });
      return;
    }

    const res = handleHostResponse(response);

    // Invariant I6: Cancel and erase browser download ONLY when explicitly accepted
    if (res.canCancelBrowser) {
      if (typeof suggest === 'function') {
        suggest();
      }
      api.downloads.cancel(downloadItem.id, () => {
        api.downloads.erase({ id: downloadItem.id });
      });
    } else {
      if (typeof suggest === 'function') {
        suggest();
      }
      api.downloads.resume(downloadItem.id, () => {
        if (api.runtime && api.runtime.lastError) {}
      });
      console.log(
        'Anchor host did not accept download; letting browser handle it. Reason:',
        res.reason
      );
    }
  });
}

async function resolveHlsEntry(tabId, entry, { resolveVariants = true } = {}) {
  if (!entry || !entry.url) return entry;
  const isManifest =
    entry.streamType === 'hls_manifest' ||
    entry.streamType === 'hls' ||
    isHlsManifestUrlOrMime(entry.url, entry.mime);
  if (!isManifest) return entry;
  if (Array.isArray(entry.segmentUrls) && entry.segmentUrls.length > 0) return entry;

  const inflightKey = `${tabId}:${entry.url}`;
  if (resolvingManifests.has(inflightKey)) return entry;
  resolvingManifests.add(inflightKey);
  try {
    const text = await fetchManifestText(tabId, entry.url);
    if (!text) return entry;
    const parsed = parseM3u8(text, entry.url);
    if (!parsed) return entry;

    if (parsed.type === 'master' && parsed.variants.length > 0) {
      if (resolveVariants && Number.isInteger(tabId) && tabId >= 0) {
        if (mediaStore.replaceWithVariants(tabId, entry.url, parsed.variants)) {
          broadcastMediaToTab(tabId);
        }
      }
      const best = parsed.variants[0];
      if (best && best.url) {
        const subText = await fetchManifestText(tabId, best.url);
        const subParsed = subText ? parseM3u8(subText, best.url) : null;
        if (subParsed && subParsed.type === 'media' && subParsed.segments.length > 0) {
          const variantEntry =
            Number.isInteger(tabId) && tabId >= 0 ? mediaStore.getItem(tabId, best.url) : null;
          if (variantEntry) {
            variantEntry.segmentUrls = subParsed.segments;
            variantEntry.segmentDurations = Array.isArray(subParsed.segmentDurations)
              ? subParsed.segmentDurations
              : [];
            variantEntry.streamType = 'hls';
            if (subParsed.durationSecs > 0) {
              variantEntry.durationSecs = subParsed.durationSecs;
              broadcastMediaToTab(tabId);
            }
            return variantEntry;
          }
          entry.segmentUrls = subParsed.segments;
          entry.segmentDurations = Array.isArray(subParsed.segmentDurations)
            ? subParsed.segmentDurations
            : [];
          entry.url = best.url;
          entry.streamType = 'hls';
          if (subParsed.durationSecs > 0) {
            entry.durationSecs = subParsed.durationSecs;
          }
        }
      }
      return entry;
    }

    if (parsed.type === 'media' && parsed.segments.length > 0) {
      entry.segmentUrls = parsed.segments;
      entry.segmentDurations = Array.isArray(parsed.segmentDurations)
        ? parsed.segmentDurations
        : [];
      entry.streamType = 'hls';
      if (parsed.durationSecs > 0) {
        entry.durationSecs = parsed.durationSecs;
      }
      broadcastMediaToTab(tabId);
    }
    return entry;
  } finally {
    resolvingManifests.delete(inflightKey);
  }
}

async function handleObservedMediaResponse(event) {
  if (!event || !event.url) return;
  let settings;
  try {
    settings = await getSettings();
  } catch (_) {
    settings = SETTINGS_SCHEMA;
  }
  if (!settings || settings.enabled === false) return;

  const classified = classifyMediaResponse({
    url: event.url,
    statusCode: event.statusCode,
    type: event.type,
    requestHeaders: event.requestHeaders,
    responseHeaders: event.responseHeaders,
    settings,
  });
  if (!classified) return;

  const tabId = await resolveMediaTabId({ event, tabPages, tabs: api && api.tabs });
  if (tabId === null) return;

  const pageUrl = tabPages.get(tabId) || openerPages.get(tabId) || event.pageUrl || '';
  const frameId = Number.isInteger(event.frameId) && event.frameId >= 0 ? event.frameId : 0;
  const result = mediaStore.record(tabId, classified, {
    frameId,
    pageUrl,
    cookieStoreId: event.cookieStoreId || '',
  });
  if (result.added || result.updated) {
    broadcastMediaToTab(tabId);
  }
  if (
    result.item &&
    (result.item.streamType === 'hls_manifest' || result.item.streamType === 'hls') &&
    (!Array.isArray(result.item.segmentUrls) || result.item.segmentUrls.length === 0)
  ) {
    resolveHlsEntry(tabId, result.item, { resolveVariants: true }).catch(() => {});
  }
}

async function sendMediaDownloadToHost(tabId, msg, replyPort = null) {
  const sendReply = (ok, reason = '', itemId = '') => {
    if (!replyPort) return;
    try {
      replyPort.postMessage({ type: 'download_media_result', ok, reason, itemId });
    } catch (_) {}
  };

  let entry = Number.isInteger(tabId) && tabId >= 0
    ? mediaStore.getItem(tabId, msg.itemId || msg.url)
    : null;

  if (!entry) {
    const rawUrl = typeof msg.url === 'string' ? msg.url.trim() : '';
    let protocol = '';
    try {
      protocol = new URL(rawUrl).protocol;
    } catch (_) {}
    if (protocol !== 'http:' && protocol !== 'https:') {
      sendReply(false, 'unsupported_scheme', msg.itemId || '');
      return;
    }
    entry = {
      id: msg.itemId || '',
      url: rawUrl,
      ext: urlPathExtension(rawUrl) || 'mp4',
      mime: '',
      size: 0,
      status: 200,
      requestHeaders: [],
      responseHeaders: [],
      referrer: '',
      pageUrl: '',
    };
  }

  let settings;
  try {
    settings = await getSettings();
  } catch (_) {
    settings = SETTINGS_SCHEMA;
  }
  if (!settings || settings.enabled === false || isExcludedDomain(entry.url, settings)) {
    sendReply(false, 'blocked_by_settings', entry.id || '');
    return;
  }

  entry = await resolveHlsEntry(tabId, entry, { resolveVariants: false });

  const originPage =
    (Number.isInteger(tabId) && tabPages.get(tabId)) ||
    (isWebPageUrl(msg.pageUrl) ? msg.pageUrl : '') ||
    entry.pageUrl ||
    '';
  const referrer = headerValue(entry.requestHeaders, 'referer') || originPage;
  const filename = sanitizeMediaTitle(msg.pageTitle, urlBasenameWithoutExt(entry.url), entry.ext);
  let storeId = entry.cookieStoreId || '';
  if (
    !storeId &&
    isFirefox &&
    Number.isInteger(tabId) &&
    tabId >= 0 &&
    api &&
    api.tabs &&
    typeof api.tabs.get === 'function'
  ) {
    try {
      const tabInfo = await api.tabs.get(tabId);
      if (tabInfo && tabInfo.cookieStoreId) storeId = tabInfo.cookieStoreId;
    } catch (_) {}
  }
  const cookieOriginPage =
    (Number.isInteger(tabId) && (tabPages.get(tabId) || openerPages.get(tabId))) ||
    (isWebPageUrl(msg.pageUrl) ? msg.pageUrl : '') ||
    entry.pageUrl ||
    '';
  const cookies = mergeCookieStrings(
    await getCookiesForUrl(entry.url, { storeId, originPage: cookieOriginPage }),
    headerValue(entry.requestHeaders, 'cookie')
  );

  const message = createAddDownloadMessage(
    `vid-${Date.now()}-${Number.isInteger(tabId) && tabId >= 0 ? tabId : 'tab'}`,
    {
      url: entry.url,
      finalUrl: entry.url,
      referrer,
      originPage,
      filename,
      mime: entry.mime || '',
      totalBytes: entry.size || 0,
      fileSize: entry.size || 0,
      userAgent: navigator.userAgent,
      segmentUrls: Array.isArray(entry.segmentUrls) ? entry.segmentUrls : [],
      segmentDurations: Array.isArray(entry.segmentDurations) ? entry.segmentDurations : [],
    },
    cookies,
    {},
    'video_pill',
    {
      status: entry.status || 200,
      requestHeaders: entry.requestHeaders || [],
      responseHeaders: entry.responseHeaders || [],
    }
  );

  sendNativeMessage(HOST_NAME, message, (response, error) => {
    if (error) {
      console.warn('Anchor video handoff failed:', error.message);
      sendReply(false, error.message || 'native_error', entry.id || '');
      return;
    }
    const res = handleHostResponse(response);
    sendReply(res.canCancelBrowser, res.reason || '', entry.id || '');
  });
}

// Firefox blocks at the response headers and waits for the host's acceptance; Chrome uses the
// downloads pause path above. The shared handoff tracker and tab-page map are the same.
if (isFirefox) {
  installFirefoxHandoff({
    getSettings,
    getCookies: getCookiesForUrl,
    handoffs,
    pageForTab: (tabId) => tabPages.get(tabId) || openerPages.get(tabId) || '',
    onMediaResponse: (event) => {
      handleObservedMediaResponse(event).catch(() => {});
    },
  });
}
