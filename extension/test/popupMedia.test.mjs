import test from 'node:test';
import assert from 'node:assert/strict';
import { formatPopupStreamLabels, initPopupMediaController } from '../src/popupMedia.js';

function createFakePopupDom() {
  const makeEl = (tag, id = '') => {
    const attrs = new Map();
    const classes = new Set();
    const listeners = new Map();
    const children = [];
    let text = '';
    const el = {
      tagName: tag.toUpperCase(),
      id,
      children,
      classList: {
        add(...names) {
          for (const n of names) if (n) classes.add(n);
        },
        remove(...names) {
          for (const n of names) classes.delete(n);
        },
        toggle(name, force) {
          if (force === undefined) {
            if (classes.has(name)) {
              classes.delete(name);
              return false;
            }
            classes.add(name);
            return true;
          }
          if (force) {
            classes.add(name);
            return true;
          }
          classes.delete(name);
          return false;
        },
        contains(name) {
          return classes.has(name);
        },
      },
      get textContent() {
        return children.length === 0 ? text : children.map((c) => c.textContent).join('');
      },
      set textContent(v) {
        children.length = 0;
        text = String(v ?? '');
      },
      setAttribute(name, value) {
        attrs.set(name, String(value));
      },
      getAttribute(name) {
        return attrs.has(name) ? attrs.get(name) : null;
      },
      appendChild(child) {
        children.push(child);
        return child;
      },
      append(...nodes) {
        children.push(...nodes);
      },
      addEventListener(type, fn) {
        if (!listeners.has(type)) listeners.set(type, []);
        listeners.get(type).push(fn);
      },
      dispatch(type) {
        for (const fn of listeners.get(type) || []) fn({});
      },
    };
    return el;
  };

  const detectedTrigger = makeEl('button', 'detectedTrigger');
  const detectedCount = makeEl('span', 'detectedCount');
  const detectedPanel = makeEl('div', 'detectedPanel');
  const detectedList = makeEl('div', 'detectedList');
  const map = new Map([
    ['detectedTrigger', detectedTrigger],
    ['detectedCount', detectedCount],
    ['detectedPanel', detectedPanel],
    ['detectedList', detectedList],
  ]);

  const winListeners = new Map();
  return {
    detectedTrigger,
    detectedCount,
    detectedPanel,
    detectedList,
    doc: {
      getElementById: (id) => map.get(id) || null,
      createElement: (tag) => makeEl(tag),
    },
    win: {
      addEventListener(type, fn) {
        if (!winListeners.has(type)) winListeners.set(type, []);
        winListeners.get(type).push(fn);
      },
      dispatch(type) {
        for (const fn of winListeners.get(type) || []) fn({});
      },
    },
  };
}

test('formatPopupStreamLabels keeps left labels concise and strips duplicate metadata from right', () => {
  assert.deepEqual(
    formatPopupStreamLabels(
      {
        ext: 'mp4',
        kind: 'video',
        quality: '1080p',
        kbps: 4601,
        durationSecs: 175,
        streamType: 'hls',
        badge: 'MP4 · 1080p · 4601 kbps · 2m 55s · HLS',
      },
      0
    ),
    { name: 'MP4 1080p', meta: '4601 kbps · 2m 55s · HLS' }
  );

  assert.deepEqual(
    formatPopupStreamLabels(
      {
        ext: 'ts',
        kind: 'video',
        quality: '',
        size: 361329,
        streamType: 'ts',
        badge: 'TS · 353 KB',
      },
      5
    ),
    { name: 'TS #6', meta: 'TS · 353 KB' }
  );
});

test('initPopupMediaController renders count, collapses by default, expands on click, and sends download_media', async () => {
  const dom = createFakePopupDom();
  const posted = [];
  let portMessageFn = null;
  let portDisconnected = false;
  let nextTimerId = 1;
  const timers = new Map();

  const api = {
    tabs: {
      async query() {
        return [{ id: 12, url: 'https://fireship.dev/c/react/getting-started', title: 'Raw Tab Title' }];
      },
    },
    runtime: {
      lastError: null,
      connect({ name }) {
        assert.equal(name, 'anchor-popup');
        return {
          onDisconnect: { addListener() {} },
          onMessage: {
            addListener(fn) {
              portMessageFn = fn;
            },
          },
          postMessage(msg) {
            posted.push(msg);
          },
          disconnect() {
            portDisconnected = true;
          },
        };
      },
    },
  };

  const ctrl = initPopupMediaController({
    api,
    doc: dom.doc,
    win: dom.win,
    timers: {
      setTimeout(fn) {
        const id = nextTimerId++;
        timers.set(id, fn);
        return id;
      },
      clearTimeout(id) {
        timers.delete(id);
      },
    },
  });

  await new Promise((r) => setTimeout(r, 0));
  assert.deepEqual(posted[0], { type: 'popup_init', tabId: 12 });
  assert.equal(dom.detectedTrigger.getAttribute('aria-expanded'), 'false');
  assert.equal(dom.detectedPanel.classList.contains('open'), false);
  assert.equal(dom.detectedCount.textContent, '0');
  assert.equal(dom.detectedCount.classList.contains('is-empty'), true);

  portMessageFn({
    type: 'popup_media',
    tabId: 12,
    pageTitle: 'Getting Started',
    items: [
      {
        id: 'm1',
        url: 'https://stream.mux.com/1080.m3u8',
        ext: 'mp4',
        kind: 'video',
        quality: '1080p',
        kbps: 4601,
        durationSecs: 175,
        streamType: 'hls',
      },
      {
        id: 'ts1',
        url: 'https://chunk-oci.fastly.mux.com/6.ts?signature=sig',
        ext: 'ts',
        kind: 'video',
        size: 361329,
        streamType: 'ts',
      },
    ],
  });

  assert.equal(dom.detectedCount.textContent, '2');
  assert.equal(dom.detectedCount.classList.contains('has-items'), true);
  assert.equal(dom.detectedList.children.length, 2);
  assert.equal(dom.detectedPanel.classList.contains('open'), false);

  dom.detectedTrigger.dispatch('click');
  assert.equal(dom.detectedTrigger.getAttribute('aria-expanded'), 'true');
  assert.equal(dom.detectedPanel.classList.contains('open'), true);
  assert.equal(ctrl.getState().expanded, true);

  // Clicking first stream triggers download_media using background pageTitle.
  dom.detectedList.children[0].dispatch('click');
  assert.equal(dom.detectedList.children[0].children[0].textContent, 'Sending...');
  assert.deepEqual(posted[1], {
    type: 'download_media',
    tabId: 12,
    itemId: 'm1',
    url: 'https://stream.mux.com/1080.m3u8',
    pageTitle: 'Getting Started',
    pageUrl: 'https://fireship.dev/c/react/getting-started',
  });

  portMessageFn({ type: 'download_media_result', ok: true, itemId: 'm1' });
  assert.equal(dom.detectedList.children[0].children[0].textContent, 'Sent to Anchor');
  assert.equal(dom.detectedList.children[0].classList.contains('sent'), true);

  dom.win.dispatch('pagehide');
  assert.equal(portDisconnected, true);
});
