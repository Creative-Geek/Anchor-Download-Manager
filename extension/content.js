/**
 * Anchor Downloader - page reporter & closed-Shadow-DOM video download pill.
 *
 * Runs in all http(s) frames (`all_frames: true`):
 * - Only the top frame (`window === window.top`) reports `page_url` so iframes never clobber
 *   the tab's `origin_page`.
 * - Every frame with a visible `<video>` or `<audio controls>` element renders a stay-visible
 *   "Download this video" pill inside a `closed` Shadow DOM when downloadable media has been
 *   captured for the tab (or when the element holds a direct non-manifest `http(s)` src),
 *   with a stream dropdown when multiple files exist and an `×` close button.
 */
(() => {
  const PORT_NAME = 'anchor-tab-page';
  const FRAGMENT_EXT_RE = /\.(m3u8?|mpd|f4m|f4f|m4s|m4f|ts|cmfv|cmfa)(?:$|[?#])/i;
  const GENERIC_TITLE_RE = /^(?:video|video player|player|media player|audio|audio player|play video)$/i;

  const runtimeApi =
    typeof browser !== 'undefined' && browser && browser.runtime
      ? browser
      : typeof chrome !== 'undefined' && chrome && chrome.runtime
        ? chrome
        : null;

  const IS_TOP_FRAME = (() => {
    try {
      return window === window.top;
    } catch (_) {
      return false;
    }
  })();

  let port = null;
  let retryTimer = null;
  let pageHidden = false;
  let lastUrl = '';
  let sentInitialPageUrl = false;

  const MIN_FETCH_DISPLAY_MS = 1400;
  const FETCH_SAFETY_TIMEOUT_MS = 4500;
  const UNANCHORED_MARGIN = 18;
  const EDGE_CLAMP = 2;
  const DRAG_THRESHOLD_PX = 4;
  const IDLE_FADE_DELAY_MS = 10_000;

  let capturedItems = [];
  let anchoredFrames = new Set();
  let lastReportedAnchored = null;
  let dismissed = false;
  let dropdownOpen = false;
  let feedbackText = '';
  let feedbackTimer = null;
  let isFetching = false;
  let fetchStartedAt = 0;
  let fetchClearTimer = null;
  let fetchSafetyTimer = null;

  let dragOrigin = '';
  let unanchoredDragOffset = { dx: 0, dy: 0 };
  let pendingDrag = null;
  let suppressNextClick = false;
  let isUiHovered = false;
  let fadeTimer = null;
  let wasUiVisible = false;

  let ui = null;
  let observedTarget = null;
  let resizeObserver = null;
  let domObserver = null;
  let rafId = 0;

  function extensionAlive() {
    try {
      return Boolean(runtimeApi && runtimeApi.runtime && runtimeApi.runtime.id);
    } catch (_) {
      return false;
    }
  }

  function pageNavKey(url) {
    try {
      const parsed = new URL(url);
      return `${parsed.origin}${parsed.pathname}${parsed.search}`;
    } catch (_) {
      return String(url || '').split('#')[0];
    }
  }

  function sendPageUrl(force = false) {
    if (!IS_TOP_FRAME || !port) return;
    const url = location.href;
    if (!force && url === lastUrl) return;
    if (lastUrl && pageNavKey(lastUrl) !== pageNavKey(url)) {
      clearFetchingTimers();
      clearFadeTimer();
      isFetching = false;
      dismissed = false;
      dropdownOpen = false;
      capturedItems = [];
      anchoredFrames.clear();
      const nextOrigin = pageOrigin(url);
      if (dragOrigin && nextOrigin && dragOrigin !== nextOrigin) {
        unanchoredDragOffset = { dx: 0, dy: 0 };
      }
      if (nextOrigin) dragOrigin = nextOrigin;
      scheduleUpdate();
    }
    if (!dragOrigin) {
      dragOrigin = pageOrigin(url);
    }
    lastUrl = url;
    const initial = !sentInitialPageUrl;
    sentInitialPageUrl = true;
    try {
      port.postMessage({
        type: 'page_url',
        url,
        initial,
        pageTitle: getBestMediaTitle(findTargetMediaElement()),
      });
    } catch (_) {}
  }

  function postPortMessage(payload) {
    if (!port) connect();
    if (!port) return false;
    try {
      port.postMessage(payload);
      return true;
    } catch (_) {
      return false;
    }
  }

  function clearRetryTimer() {
    if (retryTimer !== null) {
      clearTimeout(retryTimer);
      retryTimer = null;
    }
  }

  function scheduleRetry() {
    if (pageHidden || retryTimer !== null || !extensionAlive()) return;
    retryTimer = setTimeout(() => {
      retryTimer = null;
      connect();
    }, 1000);
  }

  function disconnectPort() {
    clearRetryTimer();
    const activePort = port;
    port = null;
    if (!activePort) return;
    try {
      activePort.disconnect();
    } catch (_) {}
  }

  const reportedManifestUrls = new Set();

  function isManifestCandidateUrl(url) {
    return typeof url === 'string' && /^https?:\/\//i.test(url) && /\.(?:m3u8|m3u)(?:[?#]|$)/i.test(url);
  }

  function scanPerformanceForManifests() {
    if (!port) return;
    const found = [];
    const consider = (url) => {
      if (!isManifestCandidateUrl(url) || reportedManifestUrls.has(url)) return;
      reportedManifestUrls.add(url);
      found.push(url);
    };
    try {
      if (typeof performance !== 'undefined' && typeof performance.getEntriesByType === 'function') {
        for (const entry of performance.getEntriesByType('resource')) {
          consider(entry && entry.name);
        }
      }
    } catch (_) {}
    try {
      for (const node of document.querySelectorAll('video, video source')) {
        consider(node.currentSrc);
        consider(node.getAttribute && node.getAttribute('src'));
      }
    } catch (_) {}
    if (found.length > 0) {
      postPortMessage({ type: 'discovered_manifests', urls: found });
    }
  }

  function pageOrigin(url) {
    try {
      return new URL(url).origin;
    } catch (_) {
      return '';
    }
  }

  function clearFadeTimer() {
    if (fadeTimer !== null) {
      clearTimeout(fadeTimer);
      fadeTimer = null;
    }
  }

  function canFadeUiNow() {
    return Boolean(
      ui &&
        !isUiHovered &&
        !dropdownOpen &&
        !isFetching &&
        !(pendingDrag && pendingDrag.active)
    );
  }

  function scheduleFadeTimer() {
    clearFadeTimer();
    if (!canFadeUiNow()) return;
    fadeTimer = setTimeout(() => {
      fadeTimer = null;
      if (canFadeUiNow() && ui && ui.wrap) {
        ui.wrap.classList.add('faded');
      }
    }, IDLE_FADE_DELAY_MS);
  }

  function wakeUiOpacity() {
    if (ui && ui.wrap) {
      ui.wrap.classList.remove('faded');
    }
    scheduleFadeTimer();
  }

  function reportFrameAnchoredState(anchored) {
    if (IS_TOP_FRAME || !port) return;
    const next = Boolean(anchored);
    if (lastReportedAnchored === next) return;
    lastReportedAnchored = next;
    postPortMessage({ type: 'pill_state', anchored: next });
  }

  async function handleFetchManifestRequest(msg) {
    const requestId = msg.requestId;
    const url = msg.url;
    if (!requestId || typeof url !== 'string') return;
    let ok = false;
    let text = '';
    // Try default same-origin credentials first so ACAO: * CDNs succeed without CORS errors.
    const fetchAttempts = [
      { cache: 'force-cache' },
      { cache: 'default' },
      { credentials: 'include', cache: 'default' },
    ];
    for (const fetchInit of fetchAttempts) {
      try {
        const resp = await fetch(url, fetchInit);
        if (resp && resp.ok) {
          text = await resp.text();
          ok = typeof text === 'string' && text.length > 0;
          if (ok) break;
        }
      } catch (_) {}
    }
    postPortMessage({
      type: 'fetch_manifest_result',
      requestId,
      url,
      ok,
      text,
    });
  }

  function connect() {
    clearRetryTimer();
    if (pageHidden || port || !extensionAlive()) return;
    lastReportedAnchored = null;
    try {
      port = runtimeApi.runtime.connect({ name: PORT_NAME });
    } catch (_) {
      port = null;
      scheduleRetry();
      return;
    }
    port.onDisconnect.addListener(() => {
      try {
        void runtimeApi.runtime.lastError;
      } catch (_) {}
      port = null;
      lastReportedAnchored = null;
      scheduleRetry();
    });
    port.onMessage.addListener((msg) => {
      if (!msg || typeof msg !== 'object') return;
      if (msg.type === 'media_captured') {
        const nextItems = Array.isArray(msg.items) ? msg.items : [];
        anchoredFrames = new Set(Array.isArray(msg.anchoredFrames) ? msg.anchoredFrames : []);
        if (nextItems.length === 0 && capturedItems.length > 0) {
          dismissed = false;
          dropdownOpen = false;
        }
        capturedItems = nextItems;
        scheduleUpdate();
      } else if (msg.type === 'download_media_result') {
        finishFetching(msg);
      } else if (msg.type === 'fetch_manifest') {
        void handleFetchManifestRequest(msg);
      }
    });
    if (IS_TOP_FRAME) {
      sendPageUrl(true);
    } else {
      postPortMessage({ type: 'query_media' });
    }
    scanPerformanceForManifests();
  }

  function clearFetchingTimers() {
    if (fetchClearTimer !== null) {
      clearTimeout(fetchClearTimer);
      fetchClearTimer = null;
    }
    if (fetchSafetyTimer !== null) {
      clearTimeout(fetchSafetyTimer);
      fetchSafetyTimer = null;
    }
  }

  function finishFetching(msg) {
    if (fetchSafetyTimer !== null) {
      clearTimeout(fetchSafetyTimer);
      fetchSafetyTimer = null;
    }
    if (fetchClearTimer !== null) {
      clearTimeout(fetchClearTimer);
      fetchClearTimer = null;
    }
    const elapsed = Date.now() - fetchStartedAt;
    const remaining = Math.max(0, MIN_FETCH_DISPLAY_MS - elapsed);
    const complete = () => {
      fetchClearTimer = null;
      isFetching = false;
      if (msg && !msg.ok) {
        showFeedback('Host unavailable');
      } else {
        renderAndPosition();
      }
    };
    if (remaining === 0) {
      complete();
    } else {
      fetchClearTimer = setTimeout(complete, remaining);
    }
  }

  function showFeedback(text) {
    feedbackText = text;
    if (feedbackTimer !== null) clearTimeout(feedbackTimer);
    renderAndPosition();
    feedbackTimer = setTimeout(() => {
      feedbackTimer = null;
      feedbackText = '';
      renderAndPosition();
    }, 2000);
  }

  function inferDirectMediaExtension(url) {
    try {
      const parsed = new URL(url);
      const last = parsed.pathname.split('/').filter(Boolean).pop() || '';
      const dot = last.lastIndexOf('.');
      const ext = dot > 0 ? last.slice(dot + 1).toLowerCase() : '';
      if (/^(mp4|m4v|webm|mkv|mov|avi|wmv|flv|3gp|ogv|mp3|m4a|aac|ogg|oga|opus|flac|wav|wma)$/.test(ext)) {
        return ext;
      }
    } catch (_) {}
    return '';
  }

  function isElementVisible(el) {
    if (!el || !el.isConnected) return false;
    let style;
    try {
      style = window.getComputedStyle(el);
    } catch (_) {
      return false;
    }
    if (!style || style.display === 'none' || style.visibility === 'hidden') return false;
    if (Number(style.opacity) === 0) return false;

    const rect = el.getBoundingClientRect();
    const isAudio = el.tagName === 'AUDIO';
    if (isAudio) {
      if (!el.hasAttribute('controls')) return false;
      if (rect.width < 180 || rect.height < 24) return false;
    } else {
      if (rect.width < 160 || rect.height < 90) return false;
    }

    if (
      rect.bottom < 24 ||
      rect.top > window.innerHeight - 24 ||
      rect.right < 24 ||
      rect.left > window.innerWidth - 24
    ) {
      return false;
    }
    return true;
  }

  function findTargetMediaElement() {
    if (!document.documentElement) return null;
    const candidates = document.querySelectorAll('video, audio[controls]');
    let best = null;
    let bestScore = -1;

    for (const el of candidates) {
      if (!isElementVisible(el)) continue;
      const rect = el.getBoundingClientRect();
      const area = rect.width * rect.height;
      const playingBonus = !el.paused && !el.ended ? 10_000_000 : 0;
      const videoBonus = el.tagName === 'VIDEO' ? 1_000_000 : 0;
      const score = playingBonus + videoBonus + area;
      if (score > bestScore) {
        best = el;
        bestScore = score;
      }
    }
    return best;
  }

  function getEffectiveItems(target) {
    if (capturedItems.length > 0) {
      // Anchored panels suppress raw .ts segments when a full stream exists, while unanchored panels preserve them alongside HLS.
      if (target && capturedItems.some((item) => item.streamType !== 'ts')) {
        return capturedItems.filter((item) => item.streamType !== 'ts');
      }
      return capturedItems;
    }
    if (!target) return [];
    const directSrc = (target.currentSrc || target.src || '').trim();
    if (!/^https?:\/\//i.test(directSrc)) return [];
    if (FRAGMENT_EXT_RE.test(directSrc)) return [];
    const ext = inferDirectMediaExtension(directSrc);
    if (!ext) return [];
    const kind = target.tagName === 'AUDIO' ? 'audio' : 'video';
    return [
      {
        id: '',
        url: directSrc,
        ext,
        mime: '',
        size: 0,
        kind,
        quality: '',
        badge: ext.toUpperCase(),
        frameId: 0,
      },
    ];
  }

  function getBestMediaTitle(target) {
    const pick = (raw) => {
      const value = String(raw || '').replace(/\s+/g, ' ').trim();
      if (!value || GENERIC_TITLE_RE.test(value)) return '';
      return value;
    };

    if (target) {
      const fromAttr =
        pick(target.getAttribute('data-title')) ||
        pick(target.getAttribute('title')) ||
        pick(target.getAttribute('aria-label'));
      if (fromAttr) return fromAttr;
    }

    const og = document.querySelector('meta[property="og:title"]');
    if (og) {
      const v = pick(og.getAttribute('content'));
      if (v) return v;
    }
    const tw = document.querySelector('meta[name="twitter:title"]');
    if (tw) {
      const v = pick(tw.getAttribute('content'));
      if (v) return v;
    }

    const docTitle = pick(document.title);
    if (docTitle) return docTitle;

    if (!IS_TOP_FRAME) {
      try {
        const topTitle = pick(window.top.document.title);
        if (topTitle) return topTitle;
      } catch (_) {}
    }
    return '';
  }

  function triggerDownload(item, target) {
    if (!item || !item.url || isFetching) return;
    clearFetchingTimers();
    if (feedbackTimer !== null) {
      clearTimeout(feedbackTimer);
      feedbackTimer = null;
    }
    feedbackText = '';
    dropdownOpen = false;
    isFetching = true;
    fetchStartedAt = Date.now();
    renderAndPosition();
    fetchSafetyTimer = setTimeout(() => {
      fetchSafetyTimer = null;
      isFetching = false;
      renderAndPosition();
    }, FETCH_SAFETY_TIMEOUT_MS);
    postPortMessage({
      type: 'download_media',
      itemId: item.id || '',
      url: item.url,
      pageTitle: getBestMediaTitle(target),
      pageUrl: location.href,
    });
  }

  function ensureUi() {
    if (ui) return ui;
    const rootEl = document.documentElement;
    if (!rootEl) return null;

    const host = document.createElement('div');
    host.setAttribute('data-anchor-pill-host', '');
    host.style.cssText =
      'all: initial !important; position: fixed !important; top: 0 !important; left: 0 !important; ' +
      'width: 0 !important; height: 0 !important; z-index: 2147483647 !important; ' +
      'pointer-events: none !important; overflow: visible !important;';

    const shadow = host.attachShadow({ mode: 'closed' });
    const style = document.createElement('style');
    style.textContent = `
      :host {
        all: initial;
      }
      .anchor-wrap {
        --surface: #18181b;
        --panel: #222226;
        --line: rgba(244, 244, 245, 0.11);
        --text: #f4f4f5;
        --muted: #a1a1aa;
        --faint: #7c7c86;
        --badge-bg: rgba(244, 244, 245, 0.08);
        --hover: rgba(244, 244, 245, 0.06);
        --accent: #33c368;
        --accent-bright: #4ade80;
        --basin-stroke: #f4f4f5;
        --shadow: 0 6px 20px rgba(0, 0, 0, 0.45), 0 1px 3px rgba(0, 0, 0, 0.3);
        position: fixed;
        top: 0;
        left: 0;
        z-index: 2147483647;
        pointer-events: auto;
        font-family: "Segoe UI Variable Text", "Segoe UI", system-ui, -apple-system, sans-serif;
        font-size: 12px;
        line-height: 1.25;
        color: var(--text);
        user-select: none;
        -webkit-font-smoothing: antialiased;
        opacity: 0.9;
        transition: opacity 360ms ease;
        display: none;
      }
      .anchor-wrap.faded {
        opacity: 0.4;
      }
      .anchor-wrap:hover,
      .anchor-wrap.dragging {
        opacity: 0.96;
      }
      @media (prefers-color-scheme: light) {
        .anchor-wrap {
          --surface: #ffffff;
          --panel: #f4f4f5;
          --line: rgba(24, 24, 27, 0.12);
          --text: #18181b;
          --muted: #52525b;
          --faint: #71717a;
          --badge-bg: rgba(24, 24, 27, 0.07);
          --hover: rgba(24, 24, 27, 0.05);
          --accent: #33c368;
          --accent-bright: #16a34a;
          --basin-stroke: #18181b;
          --shadow: 0 6px 20px rgba(24, 24, 27, 0.14), 0 1px 3px rgba(24, 24, 27, 0.08);
        }
      }
      @keyframes anchor-glow-swipe {
        0% {
          transform: translateX(-115%);
        }
        100% {
          transform: translateX(115%);
        }
      }
      @keyframes anchor-fetching-fade {
        0%, 100% {
          opacity: 1;
        }
        50% {
          opacity: 0.32;
        }
      }
      .anchor-pill {
        position: relative;
        display: inline-flex;
        align-items: stretch;
        background: var(--surface);
        border: 1px solid var(--line);
        border-radius: 8px;
        box-shadow: var(--shadow);
        overflow: hidden;
        transition: border-color 160ms ease, box-shadow 160ms ease;
      }
      .anchor-pill.fetching {
        border-color: rgba(51, 195, 104, 0.55);
        box-shadow: var(--shadow), 0 0 14px rgba(51, 195, 104, 0.22);
      }
      .anchor-pill.fetching::after {
        content: "";
        position: absolute;
        inset: 0;
        pointer-events: none;
        background: linear-gradient(
          105deg,
          transparent 15%,
          rgba(51, 195, 104, 0.10) 35%,
          rgba(74, 222, 128, 0.34) 50%,
          rgba(51, 195, 104, 0.10) 65%,
          transparent 85%
        );
        animation: anchor-glow-swipe 1.15s cubic-bezier(0.4, 0, 0.2, 1) infinite;
      }
      .anchor-main-btn {
        appearance: none;
        background: transparent;
        border: none;
        color: var(--text);
        display: inline-flex;
        align-items: center;
        gap: 7px;
        padding: 6px 10px;
        font: inherit;
        font-weight: 600;
        letter-spacing: -0.005em;
        cursor: pointer;
        white-space: nowrap;
        position: relative;
        z-index: 1;
        transition: background-color 120ms ease;
      }
      .anchor-main-btn:hover {
        background: var(--hover);
      }
      .anchor-pill.fetching .anchor-main-btn {
        cursor: progress;
      }
      .anchor-wrap.dragging .anchor-main-btn {
        cursor: grabbing;
      }
      .anchor-pill.fetching .anchor-main-btn:hover {
        background: transparent;
      }
      .anchor-icon {
        width: 16px;
        height: 16px;
        flex: 0 0 auto;
        display: block;
      }
      .anchor-label {
        display: inline-block;
      }
      .anchor-pill.fetching .anchor-label {
        color: var(--accent-bright);
        animation: anchor-fetching-fade 1.05s ease-in-out infinite;
      }
      .anchor-badge {
        font-size: 10.5px;
        font-weight: 500;
        font-variant-numeric: tabular-nums;
        color: var(--muted);
        background: var(--badge-bg);
        padding: 2px 7px;
        border-radius: 999px;
      }
      .anchor-close-btn {
        appearance: none;
        background: transparent;
        border: none;
        border-left: 1px solid var(--line);
        color: var(--faint);
        width: 26px;
        display: inline-flex;
        align-items: center;
        justify-content: center;
        font-size: 14px;
        line-height: 1;
        cursor: pointer;
        padding: 0;
        position: relative;
        z-index: 1;
        transition: background-color 120ms ease, color 120ms ease;
      }
      .anchor-close-btn:hover {
        background: rgba(239, 68, 68, 0.16);
        color: #ef4444;
      }
      .anchor-dropdown {
        position: absolute;
        top: calc(100% + 5px);
        right: 0;
        min-width: 220px;
        max-width: 380px;
        max-height: 240px;
        overflow-y: auto;
        background: var(--panel);
        border: 1px solid var(--line);
        border-radius: 10px;
        box-shadow: var(--shadow);
        padding: 4px;
        display: none;
      }
      .anchor-dropdown.drop-up {
        top: auto;
        bottom: calc(100% + 5px);
      }
      .anchor-dropdown.align-left {
        left: 0;
        right: auto;
      }
      .anchor-dropdown.open {
        display: block;
      }
      .anchor-item {
        appearance: none;
        width: 100%;
        background: transparent;
        border: none;
        border-radius: 6px;
        color: var(--text);
        font: inherit;
        text-align: left;
        padding: 7px 9px;
        cursor: pointer;
        display: flex;
        align-items: center;
        justify-content: space-between;
        gap: 10px;
        transition: background-color 120ms ease;
      }
      .anchor-item:hover {
        background: var(--hover);
      }
      .anchor-item-name {
        font-weight: 600;
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
      }
      .anchor-item-meta {
        font-size: 10.5px;
        font-variant-numeric: tabular-nums;
        color: var(--muted);
        background: var(--badge-bg);
        padding: 2px 6px;
        border-radius: 999px;
        white-space: nowrap;
        flex: 0 0 auto;
      }
      @media (prefers-reduced-motion: reduce) {
        .anchor-pill.fetching::after,
        .anchor-pill.fetching .anchor-label {
          animation: none;
        }
      }
    `;

    const wrap = document.createElement('div');
    wrap.className = 'anchor-wrap';

    const pill = document.createElement('div');
    pill.className = 'anchor-pill';

    const mainBtn = document.createElement('button');
    mainBtn.type = 'button';
    mainBtn.className = 'anchor-main-btn';
    mainBtn.setAttribute('data-role', 'download-btn');

    const svgNS = 'http://www.w3.org/2000/svg';
    const svg = document.createElementNS(svgNS, 'svg');
    svg.setAttribute('viewBox', '150 160 724 704');
    svg.setAttribute('class', 'anchor-icon');
    svg.setAttribute('aria-hidden', 'true');

    const defs = document.createElementNS(svgNS, 'defs');
    const grad = document.createElementNS(svgNS, 'linearGradient');
    grad.setAttribute('id', 'anchor-mark-grad');
    grad.setAttribute('x1', '340.715');
    grad.setAttribute('y1', '188.748');
    grad.setAttribute('x2', '340.715');
    grad.setAttribute('y2', '634.902');
    grad.setAttribute('gradientUnits', 'userSpaceOnUse');
    const stop0 = document.createElementNS(svgNS, 'stop');
    stop0.setAttribute('offset', '0');
    stop0.setAttribute('stop-color', '#4ade80');
    const stop1 = document.createElementNS(svgNS, 'stop');
    stop1.setAttribute('offset', '1');
    stop1.setAttribute('stop-color', '#16a34a');
    grad.append(stop0, stop1);
    defs.appendChild(grad);

    const arrowPath = document.createElementNS(svgNS, 'path');
    arrowPath.setAttribute(
      'd',
      'M448.25 423.802 L448.25 208.886 C448.25 197.764 460.224 188.748 474.996 188.748 L549.004 188.748 C563.776 188.748 575.75 197.764 575.75 208.886 L575.75 423.802 C575.75 432.638 585.264 439.802 597 439.802 L656 439.802 C680 439.802 692 467.802 676 485.802 L538 623.802 C531.21 630.892 521.818 634.902 512 634.902 C502.182 634.902 492.79 630.892 486 623.802 L348 485.802 C332 467.802 344 439.802 368 439.802 L427 439.802 C438.736 439.802 448.25 432.638 448.25 423.802 Z'
    );
    arrowPath.setAttribute('fill', 'url(#anchor-mark-grad)');

    const basinPath = document.createElementNS(svgNS, 'path');
    basinPath.setAttribute(
      'd',
      'M232 503.552 C232 658.192 357.36 783.552 512 783.552 C666.64 783.552 792 658.192 792 503.552'
    );
    basinPath.setAttribute('fill', 'none');
    basinPath.setAttribute('stroke', 'var(--basin-stroke)');
    basinPath.setAttribute('stroke-width', '127.5');
    basinPath.setAttribute('stroke-linecap', 'round');

    svg.append(defs, arrowPath, basinPath);

    const labelSpan = document.createElement('span');
    labelSpan.className = 'anchor-label';
    const badgeSpan = document.createElement('span');
    badgeSpan.className = 'anchor-badge';

    mainBtn.append(svg, labelSpan, badgeSpan);

    const closeBtn = document.createElement('button');
    closeBtn.type = 'button';
    closeBtn.className = 'anchor-close-btn';
    closeBtn.setAttribute('data-role', 'close-btn');
    closeBtn.setAttribute('title', 'Close');
    closeBtn.setAttribute('aria-label', 'Close download bar');
    closeBtn.textContent = '\u00D7';

    const dropdown = document.createElement('div');
    dropdown.className = 'anchor-dropdown';
    dropdown.setAttribute('data-role', 'dropdown');

    pill.append(mainBtn, closeBtn);
    wrap.append(pill, dropdown);
    shadow.append(style, wrap);
    rootEl.appendChild(host);

    mainBtn.addEventListener('click', (event) => {
      event.preventDefault();
      event.stopPropagation();
      if (suppressNextClick) {
        suppressNextClick = false;
        return;
      }
      if (isFetching) return;
      wakeUiOpacity();
      const target = findTargetMediaElement();
      const items = getEffectiveItems(target);
      if (items.length === 0) return;
      if (items.length === 1) {
        triggerDownload(items[0], target);
      } else {
        dropdownOpen = !dropdownOpen;
        renderAndPosition();
      }
    });

    pill.addEventListener('mousedown', (event) => {
      if (event.button !== undefined && event.button !== 0) return;
      if (event.target === closeBtn) return;
      if (findTargetMediaElement()) return;
      pendingDrag = {
        startX: Number.isFinite(event.clientX) ? event.clientX : 0,
        startY: Number.isFinite(event.clientY) ? event.clientY : 0,
        startDx: unanchoredDragOffset.dx,
        startDy: unanchoredDragOffset.dy,
        active: false,
      };
    });

    pill.addEventListener('dblclick', (event) => {
      if (event.target === closeBtn) return;
      if (findTargetMediaElement()) return;
      event.preventDefault();
      event.stopPropagation();
      pendingDrag = null;
      suppressNextClick = false;
      dropdownOpen = false;
      unanchoredDragOffset = { dx: 0, dy: 0 };
      wakeUiOpacity();
      renderAndPosition();
    });

    wrap.addEventListener('mouseenter', () => {
      isUiHovered = true;
      clearFadeTimer();
      wrap.classList.remove('faded');
    });

    wrap.addEventListener('mouseleave', () => {
      isUiHovered = false;
      scheduleFadeTimer();
    });

    closeBtn.addEventListener('click', (event) => {
      event.preventDefault();
      event.stopPropagation();
      clearFetchingTimers();
      clearFadeTimer();
      pendingDrag = null;
      isFetching = false;
      dismissed = true;
      dropdownOpen = false;
      renderAndPosition();
    });

    ui = {
      host,
      shadow,
      wrap,
      pill,
      mainBtn,
      labelSpan,
      badgeSpan,
      closeBtn,
      dropdown,
      dropdownRows: [],
      activeTarget: null,
    };
    return ui;
  }

  function hideUi() {
    wasUiVisible = false;
    clearFadeTimer();
    if (!ui) return;
    ui.activeTarget = null;
    ui.wrap.style.display = 'none';
    ui.wrap.classList.remove('faded', 'dragging');
    ui.dropdown.classList.remove('open');
  }

  function setTextIfChanged(node, value) {
    if (node.textContent !== value) {
      node.textContent = value;
    }
  }

  function setAttrIfChanged(node, name, value) {
    if (node.getAttribute(name) !== value) {
      node.setAttribute(name, value);
    }
  }

  function clampUnanchoredPosition(offset, pillWidth, pillHeight) {
    const defaultLeft = UNANCHORED_MARGIN;
    const defaultTop = Math.max(EDGE_CLAMP, window.innerHeight - pillHeight - UNANCHORED_MARGIN);
    const maxLeft = Math.max(EDGE_CLAMP, window.innerWidth - pillWidth - EDGE_CLAMP);
    const maxTop = Math.max(EDGE_CLAMP, window.innerHeight - pillHeight - EDGE_CLAMP);
    const left = Math.max(EDGE_CLAMP, Math.min(maxLeft, defaultLeft + offset.dx));
    const top = Math.max(EDGE_CLAMP, Math.min(maxTop, defaultTop + offset.dy));
    return {
      left,
      top,
      dx: left - defaultLeft,
      dy: top - defaultTop,
    };
  }

  function createDropdownSlot(elements) {
    const row = document.createElement('button');
    row.type = 'button';
    row.className = 'anchor-item';

    const name = document.createElement('span');
    name.className = 'anchor-item-name';
    const meta = document.createElement('span');
    meta.className = 'anchor-item-meta';
    row.append(name, meta);

    const slot = { row, name, meta, item: null };
    row.addEventListener('click', (event) => {
      event.preventDefault();
      event.stopPropagation();
      if (slot.item) {
        triggerDownload(slot.item, elements.activeTarget || findTargetMediaElement());
      }
    });
    return slot;
  }

  function syncDropdownRows(elements, items) {
    while (elements.dropdownRows.length > items.length) {
      const removed = elements.dropdownRows.pop();
      removed.row.remove();
    }
    for (let i = 0; i < items.length; i += 1) {
      const item = items[i];
      let slot = elements.dropdownRows[i];
      if (!slot) {
        slot = createDropdownSlot(elements);
        elements.dropdownRows.push(slot);
        elements.dropdown.appendChild(slot.row);
      }
      slot.item = item;
      const kindLabel = item.kind === 'audio' ? 'Audio' : 'Video';
      const nextName = `${item.ext ? item.ext.toUpperCase() : kindLabel} ${item.quality || `#${i + 1}`}`.trim();
      setTextIfChanged(slot.name, nextName);
      setTextIfChanged(slot.meta, item.badge || '');
    }
  }

  function attachTargetObserver(target) {
    if (observedTarget === target) return;
    if (resizeObserver) {
      resizeObserver.disconnect();
    }
    observedTarget = target;
    if (target && typeof ResizeObserver === 'function') {
      if (!resizeObserver) {
        resizeObserver = new ResizeObserver(() => scheduleUpdate());
      }
      resizeObserver.observe(target);
    }
  }

  function renderAndPosition() {
    const target = findTargetMediaElement();
    attachTargetObserver(target);
    reportFrameAnchoredState(Boolean(target));

    const isUnanchored = !target;
    const items = getEffectiveItems(target);

    if (dismissed || items.length === 0) {
      hideUi();
      return;
    }
    if (isUnanchored) {
      if (!IS_TOP_FRAME) {
        hideUi();
        return;
      }
      // If every captured stream lives inside an anchored iframe, let that iframe own the pill.
      if (items.every((item) => item.frameId > 0 && anchoredFrames.has(item.frameId))) {
        hideUi();
        return;
      }
    }

    const elements = ensureUi();
    if (!elements) return;
    elements.activeTarget = target;

    if (!elements.host.isConnected && document.documentElement) {
      document.documentElement.appendChild(elements.host);
    }

    const allAudio = items.every((item) => item.kind === 'audio');
    const actionLabel = isUnanchored
      ? allAudio
        ? 'Download audio from this page'
        : 'Download video from this page'
      : allAudio
        ? 'Download audio'
        : 'Download this video';

    elements.pill.classList.toggle('fetching', isFetching);
    elements.pill.classList.toggle('unanchored', isUnanchored);
    elements.wrap.classList.toggle('dragging', Boolean(pendingDrag && pendingDrag.active));

    const nextLabel = isFetching
      ? 'Fetching...'
      : feedbackText
        ? feedbackText
        : actionLabel;
    setTextIfChanged(elements.labelSpan, nextLabel);
    setAttrIfChanged(elements.mainBtn, 'title', `${actionLabel} with Anchor`);

    if (items.length === 1) {
      setTextIfChanged(
        elements.badgeSpan,
        items[0].badge || (items[0].ext || 'VIDEO').toUpperCase()
      );
      elements.dropdown.classList.remove('open');
      if (elements.dropdownRows.length > 0) {
        elements.dropdownRows.length = 0;
        elements.dropdown.textContent = '';
      }
    } else {
      const firstExt = (items[0].ext || 'MEDIA').toUpperCase();
      setTextIfChanged(elements.badgeSpan, `${firstExt} · ${items.length} \u25BE`);
      syncDropdownRows(elements, items);
      elements.dropdown.classList.toggle('open', dropdownOpen);
    }

    if (elements.wrap.style.display !== 'block') {
      elements.wrap.style.display = 'block';
    }

    const wrapRect = elements.wrap.getBoundingClientRect();
    const pillWidth = wrapRect.width || 190;
    const pillHeight = wrapRect.height || 28;

    let clampedTop;
    let clampedLeft;
    if (isUnanchored) {
      const pos = clampUnanchoredPosition(unanchoredDragOffset, pillWidth, pillHeight);
      clampedLeft = pos.left;
      clampedTop = pos.top;
      if (pendingDrag && pendingDrag.active) {
        unanchoredDragOffset = { dx: pos.dx, dy: pos.dy };
      }
    } else {
      const rect = target.getBoundingClientRect();
      const topCandidate =
        rect.top >= pillHeight + 10 ? rect.top - pillHeight - 2 : rect.top + 8;
      clampedTop = Math.max(6, Math.min(window.innerHeight - pillHeight - 6, topCandidate));
      const leftCandidate = rect.right - pillWidth - 8;
      clampedLeft = Math.max(6, Math.min(window.innerWidth - pillWidth - 6, leftCandidate));
    }

    const spaceAbove = clampedTop;
    const spaceBelow = window.innerHeight - (clampedTop + pillHeight);
    elements.dropdown.classList.toggle('drop-up', spaceBelow < 260 && spaceAbove > spaceBelow);
    elements.dropdown.classList.toggle(
      'align-left',
      clampedLeft + pillWidth / 2 < window.innerWidth / 2
    );

    const nextTop = `${Math.round(clampedTop)}px`;
    const nextLeft = `${Math.round(clampedLeft)}px`;
    if (elements.wrap.style.top !== nextTop) {
      elements.wrap.style.top = nextTop;
    }
    if (elements.wrap.style.left !== nextLeft) {
      elements.wrap.style.left = nextLeft;
    }

    if (!wasUiVisible || dropdownOpen || isFetching) {
      wasUiVisible = true;
      wakeUiOpacity();
    } else if (fadeTimer === null && !elements.wrap.classList.contains('faded')) {
      scheduleFadeTimer();
    }
  }

  function scheduleUpdate() {
    if (rafId) return;
    rafId = window.requestAnimationFrame(() => {
      rafId = 0;
      renderAndPosition();
    });
  }

  function startDomObserver() {
    if (domObserver || typeof MutationObserver !== 'function') return;
    const root = document.documentElement;
    if (!root) return;
    domObserver = new MutationObserver(() => {
      scheduleUpdate();
      scanPerformanceForManifests();
    });
    domObserver.observe(root, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: ['src', 'style', 'class', 'hidden'],
    });
    if (typeof PerformanceObserver === 'function') {
      try {
        const perfObserver = new PerformanceObserver(() => scanPerformanceForManifests());
        perfObserver.observe({ type: 'resource', buffered: true });
      } catch (_) {}
    }
  }

  connect();

  window.addEventListener('pagehide', () => {
    pageHidden = true;
    pendingDrag = null;
    clearFadeTimer();
    disconnectPort();
  });
  window.addEventListener('mousemove', (event) => {
    if (!pendingDrag) return;
    const curX = Number.isFinite(event.clientX) ? event.clientX : pendingDrag.startX;
    const curY = Number.isFinite(event.clientY) ? event.clientY : pendingDrag.startY;
    const dx = curX - pendingDrag.startX;
    const dy = curY - pendingDrag.startY;
    if (!pendingDrag.active && Math.hypot(dx, dy) < DRAG_THRESHOLD_PX) return;
    pendingDrag.active = true;
    dropdownOpen = false;
    clearFadeTimer();
    if (ui && ui.wrap) {
      ui.wrap.classList.remove('faded');
    }
    unanchoredDragOffset = {
      dx: pendingDrag.startDx + dx,
      dy: pendingDrag.startDy + dy,
    };
    renderAndPosition();
  });
  window.addEventListener('mouseup', () => {
    if (!pendingDrag) return;
    const wasActive = pendingDrag.active;
    pendingDrag = null;
    if (ui && ui.wrap) {
      ui.wrap.classList.remove('dragging');
    }
    if (wasActive) {
      suppressNextClick = true;
      setTimeout(() => {
        suppressNextClick = false;
      }, 0);
      scheduleFadeTimer();
    }
  });
  window.addEventListener('pageshow', () => {
    pageHidden = false;
    if (!port) {
      connect();
    } else if (IS_TOP_FRAME) {
      sendPageUrl(true);
    }
  });

  if (IS_TOP_FRAME) {
    window.addEventListener('popstate', () => sendPageUrl(true));
    window.addEventListener('hashchange', () => sendPageUrl(true));
    document.addEventListener('visibilitychange', () => sendPageUrl());
    if (window.navigation && typeof window.navigation.addEventListener === 'function') {
      window.navigation.addEventListener('navigatesuccess', () => sendPageUrl(true));
    }
    document.addEventListener(
      'click',
      () => setTimeout(() => sendPageUrl(), 100),
      true
    );
  }

  window.addEventListener('scroll', () => scheduleUpdate(), { passive: true, capture: true });
  window.addEventListener('resize', () => scheduleUpdate(), { passive: true });
  document.addEventListener('fullscreenchange', () => scheduleUpdate());
  document.addEventListener(
    'play',
    () => {
      scheduleUpdate();
      scanPerformanceForManifests();
    },
    true
  );
  document.addEventListener(
    'loadedmetadata',
    () => {
      scheduleUpdate();
      scanPerformanceForManifests();
    },
    true
  );
  document.addEventListener(
    'click',
    (event) => {
      if (dropdownOpen && (!ui || event.target !== ui.host)) {
        dropdownOpen = false;
        renderAndPosition();
      }
    },
    true
  );

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', () => {
      sendPageUrl(true);
      startDomObserver();
      scheduleUpdate();
    });
  } else {
    startDomObserver();
    scheduleUpdate();
  }
})();
