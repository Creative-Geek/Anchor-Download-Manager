import { headerValue } from './headers.js';
import { isWebPageUrl } from './messaging.js';

function stripUrlHash(rawUrl) {
  if (!rawUrl || typeof rawUrl !== 'string') return '';
  try {
    const parsed = new URL(rawUrl);
    parsed.hash = '';
    return parsed.toString();
  } catch (_) {
    return rawUrl.split('#')[0];
  }
}

function originOfUrl(rawUrl) {
  if (!rawUrl || typeof rawUrl !== 'string') return '';
  try {
    return new URL(rawUrl).origin;
  } catch (_) {
    return '';
  }
}

function hasSpecificPathOrQuery(rawUrl) {
  try {
    const parsed = new URL(rawUrl);
    return parsed.pathname !== '/' || parsed.search !== '';
  } catch (_) {
    return false;
  }
}

async function safeTabsQuery(tabs, queryInfo) {
  if (!tabs || typeof tabs.query !== 'function') return [];
  try {
    if (tabs.query.length >= 2) {
      return await new Promise((resolve) => {
        let settled = false;
        const finish = (value) => {
          if (!settled) {
            settled = true;
            resolve(Array.isArray(value) ? value : []);
          }
        };
        const ret = tabs.query(queryInfo, finish);
        if (ret && typeof ret.then === 'function') {
          ret.then(finish, () => finish([]));
        }
      });
    }
    const result = await tabs.query(queryInfo);
    return Array.isArray(result) ? result : [];
  } catch (_) {
    return [];
  }
}

function tabRank(entry) {
  if (entry.focused && entry.active) return 4;
  if (entry.active) return 3;
  if (entry.inTabPages) return 2;
  return 1;
}

function pickBestTab(matches) {
  if (!matches || matches.length === 0) return null;
  let best = matches[0];
  let bestRank = tabRank(best);
  for (let i = 1; i < matches.length; i += 1) {
    const candidate = matches[i];
    const rank = tabRank(candidate);
    if (rank > bestRank || (rank === bestRank && candidate.order > best.order)) {
      best = candidate;
      bestRank = rank;
    }
  }
  return best.id;
}

/**
 * Resolves the owning browser tab for an observed media response when Chromium reports `tabId < 0`
 * (Service Worker or background worker fetches):
 * 1. Exact non-root page URL match (`Referer`, then `pageUrl` / `documentUrl` / `originUrl`)
 * 2. Same-origin tab match (`strict-origin-when-cross-origin` Referer or `details.initiator`),
 *    preferring the active tab in the last-focused window
 * 3. Active HTTP(S) tab in the last-focused window (then any window)
 *
 * @param {{
 *   event: { tabId?: number, pageUrl?: string, requestHeaders?: Array } | null,
 *   tabPages?: Map<number, string>,
 *   tabs?: { query: Function } | null,
 * }} [options]
 * @returns {Promise<number | null>}
 */
export async function resolveMediaTabId({ event, tabPages = new Map(), tabs = null } = {}) {
  if (!event || typeof event !== 'object') return null;
  if (Number.isInteger(event.tabId) && event.tabId >= 0) return event.tabId;

  const referer = headerValue(event.requestHeaders, 'referer');
  const candidates = [];
  for (const raw of [referer, event.pageUrl]) {
    if (isWebPageUrl(raw) && !candidates.includes(raw)) {
      candidates.push(raw);
    }
  }

  const [focusedTabs, allTabs] = await Promise.all([
    safeTabsQuery(tabs, { active: true, lastFocusedWindow: true }),
    safeTabsQuery(tabs, {}),
  ]);

  const focusedIds = new Set(
    focusedTabs
      .filter((t) => t && Number.isInteger(t.id) && t.id >= 0)
      .map((t) => t.id)
  );

  const byId = new Map();
  let seq = 0;

  for (const tab of [...focusedTabs, ...allTabs]) {
    if (!tab || !Number.isInteger(tab.id) || tab.id < 0) continue;
    const mappedUrl = tabPages instanceof Map ? tabPages.get(tab.id) || '' : '';
    const url = isWebPageUrl(tab.url) ? tab.url : mappedUrl;
    if (!isWebPageUrl(url)) continue;
    const existing = byId.get(tab.id);
    if (existing) {
      if (tab.active) existing.active = true;
      if (focusedIds.has(tab.id)) existing.focused = true;
    } else {
      seq += 1;
      byId.set(tab.id, {
        id: tab.id,
        url,
        active: Boolean(tab.active),
        focused: focusedIds.has(tab.id),
        inTabPages: Boolean(mappedUrl),
        order: seq,
      });
    }
  }

  if (tabPages instanceof Map) {
    for (const [id, url] of tabPages.entries()) {
      if (!Number.isInteger(id) || id < 0 || !isWebPageUrl(url)) continue;
      if (byId.has(id)) {
        byId.get(id).inTabPages = true;
      } else {
        seq += 1;
        byId.set(id, {
          id,
          url,
          active: false,
          focused: focusedIds.has(id),
          inTabPages: true,
          order: seq,
        });
      }
    }
  }

  const entries = Array.from(byId.values());
  if (entries.length === 0) return null;

  for (const candidate of candidates) {
    if (!hasSpecificPathOrQuery(candidate)) continue;
    const cleanCandidate = stripUrlHash(candidate);
    const exactMatches = entries.filter((entry) => stripUrlHash(entry.url) === cleanCandidate);
    const matched = pickBestTab(exactMatches);
    if (matched !== null) return matched;
  }

  for (const candidate of candidates) {
    const candidateOrigin = originOfUrl(candidate);
    if (!candidateOrigin) continue;
    const originMatches = entries.filter((entry) => originOfUrl(entry.url) === candidateOrigin);
    const matched = pickBestTab(originMatches);
    if (matched !== null) return matched;
  }

  const activeEntries = entries.filter((entry) => entry.active);
  return pickBestTab(activeEntries);
}
