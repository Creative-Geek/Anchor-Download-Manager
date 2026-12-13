import { formatByteSize, formatDurationShort } from './mediaCapture.js';

export const POPUP_PORT_NAME = 'anchor-popup';
const SEND_SAFETY_TIMEOUT_MS = 4500;
const STATUS_DISPLAY_MS = 1400;

/**
 * Formats primary and secondary labels for a detected stream row in the 320px popup,
 * keeping extension and quality on the left without repeating them in the right metadata.
 */
export function formatPopupStreamLabels(item, index = 0) {
  if (!item || typeof item !== 'object') {
    return { name: '', meta: '' };
  }
  const extUpper = item.ext ? String(item.ext).toUpperCase() : '';
  const kindLabel = item.kind === 'audio' ? 'Audio' : 'Video';
  const quality = item.quality ? String(item.quality).trim() : '';
  const name = `${extUpper || kindLabel} ${quality || `#${index + 1}`}`.trim();

  const metaParts = [];
  if (Number(item.kbps) > 0 && !quality.includes('kbps')) {
    metaParts.push(`${Math.round(Number(item.kbps))} kbps`);
  }
  const sizeLabel = formatByteSize(item.size);
  const durLabel = formatDurationShort(item.durationSecs);
  const isHls =
    item.streamType === 'hls_manifest' ||
    item.streamType === 'hls_ts' ||
    item.streamType === 'hls';

  if (item.streamType === 'ts') {
    metaParts.push('TS');
    if (sizeLabel) metaParts.push(sizeLabel);
  } else if (sizeLabel) {
    metaParts.push(sizeLabel);
  } else {
    if (durLabel) metaParts.push(durLabel);
    if (isHls) metaParts.push('HLS');
  }

  if (metaParts.length === 0 && item.badge) {
    metaParts.push(String(item.badge));
  }
  return { name, meta: metaParts.join(' · ') };
}

function itemIdentity(item, index = 0) {
  return String((item && (item.id || item.url)) || index);
}

/**
 * Wires the popup's collapsible "Detected videos" panel to background media tracking.
 */
export function initPopupMediaController({
  api,
  doc = globalThis.document,
  win = globalThis.window,
  timers = { setTimeout: globalThis.setTimeout, clearTimeout: globalThis.clearTimeout },
} = {}) {
  if (!doc) return null;
  const trigger = doc.getElementById('detectedTrigger');
  const countEl = doc.getElementById('detectedCount');
  const panel = doc.getElementById('detectedPanel');
  const listEl = doc.getElementById('detectedList');
  if (!trigger || !countEl || !panel || !listEl) return null;

  let expanded = false;
  let activeTabId = null;
  let activeTabUrl = '';
  let activeTabTitle = '';
  let backgroundTitle = '';
  let currentItems = [];
  let port = null;
  let sendingKey = '';
  let safetyTimer = null;
  let feedback = null; // { key, text, ok }
  let feedbackTimer = null;
  let destroyed = false;

  const clearTimers = () => {
    if (safetyTimer !== null) {
      timers.clearTimeout(safetyTimer);
      safetyTimer = null;
    }
    if (feedbackTimer !== null) {
      timers.clearTimeout(feedbackTimer);
      feedbackTimer = null;
    }
  };

  const setExpanded = (next) => {
    expanded = Boolean(next);
    trigger.setAttribute('aria-expanded', String(expanded));
    panel.classList.toggle('open', expanded);
    panel.setAttribute('aria-hidden', String(!expanded));
  };

  const renderCount = () => {
    const count = currentItems.length;
    countEl.textContent = String(count);
    countEl.classList.toggle('has-items', count > 0);
    countEl.classList.toggle('is-empty', count === 0);
  };

  const renderList = () => {
    renderCount();
    listEl.textContent = '';
    if (currentItems.length === 0) {
      const empty = doc.createElement('div');
      empty.className = 'detected-empty';
      empty.textContent = 'No videos detected on this tab yet.';
      listEl.appendChild(empty);
      return;
    }

    for (let i = 0; i < currentItems.length; i += 1) {
      const item = currentItems[i];
      const key = itemIdentity(item, i);
      const { name, meta } = formatPopupStreamLabels(item, i);

      const row = doc.createElement('button');
      row.type = 'button';
      row.className = 'detected-row';

      const nameEl = doc.createElement('span');
      nameEl.className = 'detected-row-name';

      if (sendingKey === key) {
        nameEl.textContent = 'Sending...';
        row.classList.add('sending');
      } else if (feedback && feedback.key === key) {
        nameEl.textContent = feedback.text;
        row.classList.add(feedback.ok ? 'sent' : 'failed');
      } else {
        nameEl.textContent = name;
      }

      const metaEl = doc.createElement('span');
      metaEl.className = 'detected-row-meta';
      metaEl.textContent = meta;

      row.append(nameEl, metaEl);
      row.addEventListener('click', () => startDownload(item, key));
      listEl.appendChild(row);
    }
  };

  const startDownload = (item, key) => {
    if (!item || !item.url || sendingKey || !port || activeTabId === null) return;
    if (feedbackTimer !== null) {
      timers.clearTimeout(feedbackTimer);
      feedbackTimer = null;
    }
    feedback = null;
    sendingKey = key;
    renderList();

    safetyTimer = timers.setTimeout(() => {
      safetyTimer = null;
      if (sendingKey === key) {
        sendingKey = '';
        renderList();
      }
    }, SEND_SAFETY_TIMEOUT_MS);

    try {
      port.postMessage({
        type: 'download_media',
        tabId: activeTabId,
        itemId: item.id || '',
        url: item.url,
        pageTitle: backgroundTitle || activeTabTitle || '',
        pageUrl: activeTabUrl || '',
      });
    } catch (_) {
      clearTimers();
      sendingKey = '';
      feedback = { key, text: 'Host unavailable', ok: false };
      renderList();
      feedbackTimer = timers.setTimeout(() => {
        feedbackTimer = null;
        feedback = null;
        renderList();
      }, STATUS_DISPLAY_MS);
    }
  };

  trigger.addEventListener('click', () => {
    setExpanded(!expanded);
  });

  if (win && typeof win.addEventListener === 'function') {
    win.addEventListener('pagehide', () => {
      destroyed = true;
      clearTimers();
      if (port && typeof port.disconnect === 'function') {
        try {
          port.disconnect();
        } catch (_) {}
      }
      port = null;
    });
  }

  setExpanded(false);
  renderList();

  const connectForTab = (tab) => {
    if (destroyed || !tab || !Number.isInteger(tab.id) || tab.id < 0 || !api?.runtime?.connect) {
      return;
    }
    activeTabId = tab.id;
    activeTabUrl = typeof tab.url === 'string' ? tab.url : '';
    activeTabTitle = typeof tab.title === 'string' ? tab.title : '';

    try {
      port = api.runtime.connect({ name: POPUP_PORT_NAME });
    } catch (_) {
      port = null;
      return;
    }

    port.onDisconnect.addListener(() => {
      try {
        void api.runtime.lastError;
      } catch (_) {}
      port = null;
    });

    port.onMessage.addListener((msg) => {
      if (destroyed || !msg || typeof msg !== 'object') return;
      if (msg.type === 'popup_media' && msg.tabId === activeTabId) {
        if (typeof msg.pageTitle === 'string' && msg.pageTitle.trim()) {
          backgroundTitle = msg.pageTitle.trim();
        }
        currentItems = Array.isArray(msg.items) ? msg.items : [];
        renderList();
      } else if (msg.type === 'download_media_result') {
        const key = sendingKey || String(msg.itemId || '');
        if (safetyTimer !== null) {
          timers.clearTimeout(safetyTimer);
          safetyTimer = null;
        }
        sendingKey = '';
        if (key) {
          feedback = {
            key,
            text: msg.ok ? 'Sent to Anchor' : 'Host unavailable',
            ok: Boolean(msg.ok),
          };
          renderList();
          if (feedbackTimer !== null) timers.clearTimeout(feedbackTimer);
          feedbackTimer = timers.setTimeout(() => {
            feedbackTimer = null;
            feedback = null;
            renderList();
          }, STATUS_DISPLAY_MS);
        } else {
          renderList();
        }
      }
    });

    try {
      port.postMessage({ type: 'popup_init', tabId: activeTabId });
    } catch (_) {}
  };

  if (api?.tabs && typeof api.tabs.query === 'function') {
    Promise.resolve(api.tabs.query({ active: true, currentWindow: true }))
      .then((tabs) => {
        if (Array.isArray(tabs) && tabs[0]) {
          connectForTab(tabs[0]);
        }
      })
      .catch(() => {});
  }

  return {
    getState: () => ({
      expanded,
      activeTabId,
      itemCount: currentItems.length,
    }),
  };
}
