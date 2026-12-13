import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const CONTENT_JS_PATH = path.resolve(__dirname, '../content.js');

function createClassList(node) {
  const tokens = new Set();
  const syncFromAttr = (value) => {
    tokens.clear();
    for (const part of String(value || '').split(/\s+/)) {
      if (part) tokens.add(part);
    }
  };
  return {
    add(...names) {
      for (const n of names) if (n) tokens.add(n);
    },
    remove(...names) {
      for (const n of names) tokens.delete(n);
    },
    toggle(name, force) {
      if (force === undefined) {
        if (tokens.has(name)) {
          tokens.delete(name);
          return false;
        }
        tokens.add(name);
        return true;
      }
      if (force) {
        tokens.add(name);
        return true;
      }
      tokens.delete(name);
      return false;
    },
    contains(name) {
      return tokens.has(name);
    },
    _sync: syncFromAttr,
  };
}

function createFakeDomHarness({ isTopFrame = true, fetchImpl = null, useFakeTimers = false } = {}) {
  const makeNode = (tagName) => {
    const attrs = new Map();
    const listeners = new Map();
    const children = [];
    let text = '';
    const node = {
      tagName: String(tagName || 'div').toUpperCase(),
      children,
      attributes: attrs,
      parentNode: null,
      shadowRootInternal: null,
      style: {
        cssText: '',
        display: '',
        top: '',
        left: '',
      },
      paused: false,
      ended: false,
      get isConnected() {
        let cur = this;
        while (cur) {
          if (cur === documentElement) return true;
          cur = cur.parentNode;
        }
        return false;
      },
      classList: null,
      set className(v) {
        attrs.set('class', String(v || ''));
        node.classList._sync(v);
      },
      get className() {
        return attrs.get('class') || '';
      },
      get childElementCount() {
        return children.length;
      },
      get lastElementChild() {
        return children.length > 0 ? children[children.length - 1] : null;
      },
      get textContent() {
        if (children.length === 0) return text;
        return children.map((c) => c.textContent).join('');
      },
      set textContent(value) {
        children.length = 0;
        text = String(value ?? '');
      },
      setAttribute(name, value) {
        attrs.set(name, String(value));
      },
      getAttribute(name) {
        return attrs.has(name) ? attrs.get(name) : null;
      },
      hasAttribute(name) {
        return attrs.has(name);
      },
      appendChild(child) {
        if (child.parentNode) {
          const idx = child.parentNode.children.indexOf(child);
          if (idx >= 0) child.parentNode.children.splice(idx, 1);
        }
        child.parentNode = node;
        children.push(child);
        return child;
      },
      append(...nodes) {
        for (const n of nodes) node.appendChild(n);
      },
      remove() {
        if (!node.parentNode) return;
        const idx = node.parentNode.children.indexOf(node);
        if (idx >= 0) node.parentNode.children.splice(idx, 1);
        node.parentNode = null;
      },
      attachShadow() {
        const shadow = makeNode('#shadow-root');
        node.shadowRootInternal = shadow;
        return shadow;
      },
      addEventListener(type, fn) {
        if (!listeners.has(type)) listeners.set(type, []);
        listeners.get(type).push(fn);
      },
      dispatch(type, event = {}) {
        const list = listeners.get(type) || [];
        const ev = {
          target: node,
          preventDefault() {},
          stopPropagation() {},
          ...event,
        };
        for (const fn of list) fn(ev);
      },
      getBoundingClientRect() {
        return {
          top: 120,
          left: 40,
          right: 680,
          bottom: 480,
          width: 640,
          height: 360,
        };
      },
    };
    node.classList = createClassList(node);
    return node;
  };

  const documentElement = makeNode('html');
  const videos = [];
  const docListeners = new Map();
  const winListeners = new Map();
  const rafQueue = [];
  let rafSeq = 0;
  let observerCallback = null;

  const document = {
    documentElement,
    readyState: 'complete',
    title: 'Sprint Video',
    createElement(tag) {
      return makeNode(tag);
    },
    createElementNS(_ns, tag) {
      return makeNode(tag);
    },
    querySelector(selector) {
      if (selector.includes('meta')) return null;
      return null;
    },
    querySelectorAll(selector) {
      if (selector.includes('video')) return videos.slice();
      return [];
    },
    addEventListener(type, fn) {
      if (!docListeners.has(type)) docListeners.set(type, []);
      docListeners.get(type).push(fn);
    },
  };

  let portOnMessage = null;
  let portOnDisconnect = null;
  let connectCount = 0;
  let disconnectCount = 0;
  const postedMessages = [];
  const makePort = () => ({
    onDisconnect: {
      addListener(fn) {
        portOnDisconnect = fn;
      },
    },
    onMessage: {
      addListener(fn) {
        portOnMessage = fn;
      },
    },
    postMessage(msg) {
      postedMessages.push(msg);
    },
    disconnect() {
      disconnectCount += 1;
    },
  });
  const port = makePort();

  class FakeMutationObserver {
    constructor(cb) {
      observerCallback = cb;
    }
    observe() {}
    disconnect() {}
  }

  class FakeResizeObserver {
    observe() {}
    disconnect() {}
  }

  const windowObj = {
    innerWidth: 1280,
    innerHeight: 720,
    location: { href: 'https://sprints.ai/journeys/lesson-1', origin: 'https://sprints.ai' },
    document,
    getComputedStyle() {
      return { display: 'block', visibility: 'visible', opacity: '1' };
    },
    addEventListener(type, fn) {
      if (!winListeners.has(type)) winListeners.set(type, []);
      winListeners.get(type).push(fn);
    },
    requestAnimationFrame(cb) {
      rafSeq += 1;
      rafQueue.push({ id: rafSeq, cb });
      return rafSeq;
    },
    MutationObserver: FakeMutationObserver,
    ResizeObserver: FakeResizeObserver,
  };
  windowObj.window = windowObj;
  windowObj.top = isTopFrame ? windowObj : { location: { href: 'https://parent.example/' } };

  let fakeNow = 1000;
  let nextTimerId = 1;
  const timers = new Map();
  const timerSet = useFakeTimers
    ? (fn, delay = 0) => {
        const id = nextTimerId++;
        timers.set(id, { id, at: fakeNow + Number(delay || 0), fn });
        return id;
      }
    : setTimeout;
  const timerClear = useFakeTimers ? (id) => timers.delete(id) : clearTimeout;

  const sandbox = {
    window: windowObj,
    document,
    location: windowObj.location,
    fetch: fetchImpl || (async () => ({ ok: false })),
    chrome: {
      runtime: {
        id: 'test-ext',
        lastError: null,
        connect() {
          connectCount += 1;
          return makePort();
        },
      },
    },
    MutationObserver: FakeMutationObserver,
    ResizeObserver: FakeResizeObserver,
    setTimeout: timerSet,
    clearTimeout: timerClear,
    URL,
  };

  const source = fs.readFileSync(CONTENT_JS_PATH, 'utf8');
  vm.runInNewContext(source, sandbox, { filename: 'content.js' });

  const flushRaf = () => {
    const batch = rafQueue.splice(0, rafQueue.length);
    for (const entry of batch) entry.cb();
  };

  const findHost = () =>
    documentElement.children.find((c) => c.getAttribute('data-anchor-pill-host') !== null) || null;

  return {
    videos,
    postedMessages,
    getConnectCount: () => connectCount,
    getDisconnectCount: () => disconnectCount,
    dispatchWindow(type, ev = {}) {
      for (const fn of winListeners.get(type) || []) fn(ev);
    },
    triggerDisconnect() {
      if (portOnDisconnect) portOnDisconnect();
    },
    makeVideo(title) {
      const v = makeNode('video');
      v.setAttribute('title', title);
      return v;
    },
    setVideos(list) {
      for (const prev of videos) prev.remove();
      videos.length = 0;
      for (const next of list) {
        documentElement.appendChild(next);
        videos.push(next);
      }
    },
    sendMedia(items, anchoredFrames = []) {
      assert.ok(portOnMessage);
      portOnMessage({ type: 'media_captured', frameId: 0, items, anchoredFrames });
    },
    sendFetchManifest(requestId, url) {
      assert.ok(portOnMessage);
      portOnMessage({ type: 'fetch_manifest', requestId, url });
    },
    advanceTimers(ms) {
      assert.ok(useFakeTimers, 'useFakeTimers must be true');
      fakeNow += ms;
      while (true) {
        const due = Array.from(timers.values())
          .filter((t) => t.at <= fakeNow)
          .sort((a, b) => a.at - b.at)[0];
        if (!due) break;
        timers.delete(due.id);
        due.fn();
      }
    },
    triggerDomMutation() {
      assert.ok(observerCallback);
      observerCallback([]);
    },
    flushRaf,
    getUiRefs() {
      const host = findHost();
      assert.ok(host && host.shadowRootInternal);
      const wrap = host.shadowRootInternal.children.find((c) => c.className === 'anchor-wrap');
      const pill = wrap.children[0];
      const mainBtn = pill.children[0];
      const labelSpan = mainBtn.children[1];
      const badgeSpan = mainBtn.children[2];
      const closeBtn = pill.children[1];
      const dropdown = wrap.children[1];
      return { host, wrap, pill, mainBtn, labelSpan, badgeSpan, closeBtn, dropdown };
    },
    hasUi() {
      const host = findHost();
      if (!host || !host.shadowRootInternal) return false;
      const wrap = host.shadowRootInternal.children.find((c) => c.className === 'anchor-wrap');
      return Boolean(wrap && wrap.style.display !== 'none');
    },
  };
}

test('content pill preserves dropdown button DOM nodes across repeated renders and updates live targets', () => {
  const harness = createFakeDomHarness();
  const video1 = harness.makeVideo('Lesson 1');
  harness.setVideos([video1]);

  const itemsV1 = [
    {
      id: 'm1',
      url: 'https://cdn.example.com/1080.m3u8',
      ext: 'mp4',
      kind: 'video',
      quality: '1080p',
      badge: 'MP4 · 1080p · HLS',
    },
    {
      id: 'm2',
      url: 'https://cdn.example.com/720.m3u8',
      ext: 'mp4',
      kind: 'video',
      quality: '720p',
      badge: 'MP4 · 720p · HLS',
    },
    {
      id: 'm3',
      url: 'https://cdn.example.com/360.m3u8',
      ext: 'mp4',
      kind: 'video',
      quality: '360p',
      badge: 'MP4 · 360p · HLS',
    },
  ];

  harness.sendMedia(itemsV1);
  harness.flushRaf();

  const { mainBtn, dropdown } = harness.getUiRefs();
  mainBtn.dispatch('click');
  assert.equal(dropdown.classList.contains('open'), true);
  assert.equal(dropdown.children.length, 3);

  const initialButtons = dropdown.children.slice();

  // Simulate repeated page style/DOM animations + chunk updates firing renders.
  for (let i = 0; i < 10; i += 1) {
    harness.triggerDomMutation();
    harness.flushRaf();
  }
  harness.sendMedia([
    { ...itemsV1[0], badge: 'MP4 · 1080p · 4m 33s · HLS' },
    itemsV1[1],
    itemsV1[2],
  ]);
  harness.flushRaf();

  assert.equal(dropdown.children.length, 3);
  for (let i = 0; i < 3; i += 1) {
    assert.strictEqual(
      dropdown.children[i],
      initialButtons[i],
      `dropdown row ${i} must keep its DOM button node instead of rebuilding on hover`
    );
  }
  assert.equal(dropdown.children[0].children[1].textContent, 'MP4 · 1080p · 4m 33s · HLS');

  // Swap to a new video element and updated variant URLs without changing quality count.
  const video2 = harness.makeVideo('Lesson 2');
  harness.setVideos([video2]);
  harness.sendMedia([
    {
      id: 'm10',
      url: 'https://cdn.example.com/lesson2-1080.m3u8',
      ext: 'mp4',
      kind: 'video',
      quality: '1080p',
      badge: 'MP4 · 1080p · 6m · HLS',
    },
    itemsV1[1],
    itemsV1[2],
  ]);
  harness.flushRaf();

  assert.strictEqual(dropdown.children[0], initialButtons[0]);
  dropdown.children[0].dispatch('click');

  const downloadMsg = harness.postedMessages.find((m) => m.type === 'download_media');
  assert.ok(downloadMsg);
  assert.equal(downloadMsg.itemId, 'm10');
  assert.equal(downloadMsg.url, 'https://cdn.example.com/lesson2-1080.m3u8');
  assert.equal(downloadMsg.pageTitle, 'Lesson 2');

  // Shrinking to 1 item clears dropdown buttons cleanly.
  harness.sendMedia([itemsV1[0]]);
  harness.flushRaf();
  assert.equal(dropdown.children.length, 0);
  assert.equal(dropdown.classList.contains('open'), false);
});

test('content script disconnects cleanly on pagehide and reconnects immediately on pageshow', () => {
  const harness = createFakeDomHarness();
  assert.equal(harness.getConnectCount(), 1);
  assert.equal(harness.getDisconnectCount(), 0);

  harness.dispatchWindow('pagehide', { persisted: true });
  assert.equal(harness.getDisconnectCount(), 1);
  assert.equal(harness.getConnectCount(), 1);

  // Even if the DOM mutates while entering BFCache, stay disconnected until pageshow.
  harness.triggerDomMutation();
  assert.equal(harness.getConnectCount(), 1);

  const msgCountBefore = harness.postedMessages.length;
  harness.dispatchWindow('pageshow', { persisted: true });
  assert.equal(harness.getConnectCount(), 2);
  const reconnectedMessages = harness.postedMessages.slice(msgCountBefore);
  assert.ok(reconnectedMessages.some((m) => m.type === 'page_url'));
});

test('unanchored mode renders bottom-left page bar for Shadow DOM, keeps raw ts, supports drag/reset, and fades after 10s', () => {
  const harness = createFakeDomHarness({ useFakeTimers: true });
  // Simulate Shadow DOM player where document.querySelectorAll('video') finds nothing.
  harness.setVideos([]);

  const items = [
    {
      id: 'v1',
      url: 'https://stream.mux.com/1080.m3u8',
      ext: 'mp4',
      kind: 'video',
      quality: '1080p',
      streamType: 'hls',
      badge: 'MP4 · 1080p · 4601 kbps · HLS',
      frameId: 0,
    },
    {
      id: 'ts1',
      url: 'https://chunk-oci.fastly.mux.com/v1/chunk/6.ts?skid=default&signature=sig',
      ext: 'ts',
      kind: 'video',
      quality: '',
      streamType: 'ts',
      badge: 'TS · 352.9 KB',
      frameId: 0,
    },
  ];

  harness.sendMedia(items);
  harness.flushRaf();

  assert.equal(harness.hasUi(), true);
  const { wrap, pill, mainBtn, labelSpan, dropdown } = harness.getUiRefs();
  assert.equal(labelSpan.textContent, 'Download video from this page');
  assert.equal(pill.classList.contains('unanchored'), true);
  // Positioned bottom-left (18px from left, innerHeight(720) - defaultHeight(360) - 18 = 342px).
  assert.equal(wrap.style.left, '18px');
  assert.equal(wrap.style.top, '342px');
  assert.equal(dropdown.classList.contains('drop-up'), true);
  assert.equal(dropdown.classList.contains('align-left'), true);

  // Unanchored bar preserves both HLS variant and raw TS segment.
  mainBtn.dispatch('click');
  assert.equal(dropdown.classList.contains('open'), true);
  assert.equal(dropdown.children.length, 2);

  // Dragging moves bar and cancels click when moved >= 4px; double-click resets to bottom-left.
  pill.dispatch('mousedown', { button: 0, clientX: 50, clientY: 500 });
  harness.dispatchWindow('mousemove', { clientX: 150, clientY: 300 });
  harness.dispatchWindow('mouseup');
  assert.equal(wrap.style.left, '118px');
  assert.equal(wrap.style.top, '142px');
  const prevOpen = dropdown.classList.contains('open');
  mainBtn.dispatch('click');
  assert.equal(dropdown.classList.contains('open'), prevOpen, 'click after drag must be suppressed');

  pill.dispatch('dblclick');
  assert.equal(wrap.style.left, '18px');
  assert.equal(wrap.style.top, '342px');

  // Auto-fade triggers after 10s idle and clears on hover.
  assert.equal(wrap.classList.contains('faded'), false);
  harness.advanceTimers(10_000);
  assert.equal(wrap.classList.contains('faded'), true);
  wrap.dispatch('mouseenter');
  assert.equal(wrap.classList.contains('faded'), false);
  wrap.dispatch('mouseleave');
  harness.advanceTimers(10_000);
  assert.equal(wrap.classList.contains('faded'), true);

  // Anchored <video> switches label and suppresses raw TS when full HLS stream exists.
  const v = harness.makeVideo('Visible Player');
  harness.setVideos([v]);
  harness.sendMedia(items);
  harness.flushRaf();
  assert.equal(labelSpan.textContent, 'Download this video');
  assert.equal(dropdown.children.length, 0, 'single remaining HLS stream hides multi dropdown');

  // Audio-only unanchored label check.
  harness.setVideos([]);
  harness.sendMedia([{ id: 'a1', url: 'https://cdn.example.com/song.mp3', ext: 'mp3', kind: 'audio', badge: 'MP3', frameId: 0 }]);
  harness.flushRaf();
  assert.equal(labelSpan.textContent, 'Download audio from this page');
});

test('unanchored panel stays hidden in iframes and when an anchored iframe owns all items', () => {
  const iframeHarness = createFakeDomHarness({ isTopFrame: false });
  iframeHarness.setVideos([]);
  iframeHarness.sendMedia([
    { id: 'v1', url: 'https://stream.mux.com/1080.m3u8', ext: 'mp4', kind: 'video', frameId: 3 },
  ]);
  iframeHarness.flushRaf();
  assert.equal(iframeHarness.hasUi(), false);

  const topHarness = createFakeDomHarness({ isTopFrame: true });
  topHarness.setVideos([]);
  topHarness.sendMedia(
    [{ id: 'v1', url: 'https://iframe.example/v.mp4', ext: 'mp4', kind: 'video', frameId: 3 }],
    [3]
  );
  topHarness.flushRaf();
  assert.equal(topHarness.hasUi(), false);
});

test('handleFetchManifestRequest avoids forcing credentials on CORS requests first', async () => {
  const calls = [];
  const harness = createFakeDomHarness({
    fetchImpl: async (url, init) => {
      calls.push({ url, init: init || {} });
      if (init && init.credentials === 'include') {
        throw new TypeError('CORS wildcard with credentials blocked');
      }
      return { ok: true, async text() { return '#EXTM3U\n#EXT-X-ENDLIST\n'; } };
    },
  });

  harness.sendFetchManifest('mf-1', 'https://stream.mux.com/test.m3u8');
  await new Promise((r) => setTimeout(r, 10));

  assert.ok(calls.length >= 1);
  assert.equal(calls[0].init.credentials, undefined);
  const reply = harness.postedMessages.find((m) => m.type === 'fetch_manifest_result');
  assert.ok(reply);
  assert.equal(reply.ok, true);
  assert.match(reply.text, /#EXTM3U/);
});
