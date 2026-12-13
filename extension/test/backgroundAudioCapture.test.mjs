import test from 'node:test';
import assert from 'node:assert/strict';

test('background records HTTP 304 and tabId < 0 small M4A audio for resolved tab and popup', async () => {
  const eventNoop = () => ({ addListener() {}, removeListener() {} });
  let onConnectHandler = null;
  let onBeforeSendHeadersHandler = null;
  let onHeadersReceivedHandler = null;

  globalThis.chrome = {
    runtime: {
      lastError: null,
      onConnect: {
        addListener(fn) {
          onConnectHandler = fn;
        },
      },
      onInstalled: eventNoop(),
      onStartup: eventNoop(),
      getURL: (p) => `chrome-extension://test/${p || ''}`,
    },
    tabs: {
      onRemoved: eventNoop(),
      onReplaced: eventNoop(),
      async query(filter) {
        if (filter && filter.active && filter.lastFocusedWindow) {
          return [
            {
              id: 42,
              url: 'https://www.makingsoftware.com/chapters/touch-screens',
              title: 'Making Software: Touch screens.',
              active: true,
            },
          ];
        }
        return [
          {
            id: 41,
            url: 'https://www.makingsoftware.com/',
            active: false,
          },
          {
            id: 42,
            url: 'https://www.makingsoftware.com/chapters/touch-screens',
            title: 'Making Software: Touch screens.',
            active: true,
          },
        ];
      },
    },
    webRequest: {
      onBeforeSendHeaders: {
        addListener(fn) {
          onBeforeSendHeadersHandler = fn;
        },
      },
      onHeadersReceived: {
        addListener(fn) {
          onHeadersReceivedHandler = fn;
        },
      },
    },
    storage: {
      local: {
        get: async (defaults) => ({ ...defaults, enabled: true }),
        set: async () => {},
      },
      session: {
        get: async () => ({}),
        set: async () => {},
      },
      onChanged: eventNoop(),
    },
    contextMenus: {
      create() {},
      removeAll(cb) {
        if (typeof cb === 'function') cb();
      },
      onClicked: eventNoop(),
    },
    downloads: {
      onCreated: eventNoop(),
      onDeterminingFilename: eventNoop(),
      onChanged: eventNoop(),
      onErased: eventNoop(),
      setUiOptions() {},
    },
  };

  await import('../background.js');
  assert.ok(onConnectHandler, 'background should register runtime.onConnect');
  assert.ok(onBeforeSendHeadersHandler, 'background should register webRequest.onBeforeSendHeaders');
  assert.ok(onHeadersReceivedHandler, 'background should register webRequest.onHeadersReceived');

  const topMessages = [];
  let topMsgHandler = null;
  const topPort = {
    name: 'anchor-tab-page',
    sender: {
      tab: { id: 42, url: 'https://www.makingsoftware.com/chapters/touch-screens' },
      frameId: 0,
      url: 'https://www.makingsoftware.com/chapters/touch-screens',
    },
    onDisconnect: eventNoop(),
    onMessage: {
      addListener(fn) {
        topMsgHandler = fn;
      },
    },
    postMessage(msg) {
      topMessages.push(msg);
    },
  };
  onConnectHandler(topPort);
  topMsgHandler({
    type: 'page_url',
    url: 'https://www.makingsoftware.com/chapters/touch-screens',
    initial: true,
    pageTitle: 'Making Software: Touch screens.',
  });

  // Service-worker / background-fetched 2.76 KB cached 304 M4A + 6.83 KB 200 M4A.
  onBeforeSendHeadersHandler({
    requestId: 'sw-m4a-1',
    url: 'https://www.makingsoftware.com/audio/touch-1.m4a',
    initiator: 'https://www.makingsoftware.com',
    tabId: -1,
    frameId: -1,
    requestHeaders: [{ name: 'Referer', value: 'https://www.makingsoftware.com/' }],
  });
  onHeadersReceivedHandler({
    requestId: 'sw-m4a-1',
    url: 'https://www.makingsoftware.com/audio/touch-1.m4a',
    initiator: 'https://www.makingsoftware.com',
    statusCode: 304,
    type: 'xmlhttprequest',
    tabId: -1,
    frameId: -1,
    responseHeaders: [
      { name: 'Content-Type', value: 'audio/mp4' },
      { name: 'Content-Length', value: '2826' },
    ],
  });

  onBeforeSendHeadersHandler({
    requestId: 'tab-m4a-2',
    url: 'https://www.makingsoftware.com/audio/touch-2.m4a',
    documentUrl: 'https://www.makingsoftware.com/chapters/touch-screens',
    tabId: 42,
    frameId: 0,
    requestHeaders: [],
  });
  onHeadersReceivedHandler({
    requestId: 'tab-m4a-2',
    url: 'https://www.makingsoftware.com/audio/touch-2.m4a',
    documentUrl: 'https://www.makingsoftware.com/chapters/touch-screens',
    statusCode: 200,
    type: 'media',
    tabId: 42,
    frameId: 0,
    responseHeaders: [
      { name: 'Content-Type', value: 'audio/mp4' },
      { name: 'Content-Length', value: '6994' },
    ],
  });

  // Wait for async handleObservedMediaResponse microtasks.
  await new Promise((resolve) => setTimeout(resolve, 25));

  const mediaBroadcast = [...topMessages]
    .reverse()
    .find((m) => m && m.type === 'media_captured' && m.items.length === 2);
  assert.ok(mediaBroadcast, 'expected content port to receive captured M4A items');
  assert.equal(mediaBroadcast.items.length, 2);
  assert.deepEqual(
    mediaBroadcast.items
      .map((i) => [i.ext, i.kind, i.size])
      .sort((a, b) => a[2] - b[2]),
    [
      ['m4a', 'audio', 2826],
      ['m4a', 'audio', 6994],
    ]
  );

  // Popup initialization sees the same two M4A clips for tab 42.
  const popupMessages = [];
  let popupMsgHandler = null;
  onConnectHandler({
    name: 'anchor-popup',
    sender: {},
    onDisconnect: eventNoop(),
    onMessage: {
      addListener(fn) {
        popupMsgHandler = fn;
      },
    },
    postMessage(msg) {
      popupMessages.push(msg);
    },
  });
  popupMsgHandler({ type: 'popup_init', tabId: 42 });
  const popupState = popupMessages.at(-1);
  assert.equal(popupState.type, 'popup_media');
  assert.equal(popupState.tabId, 42);
  assert.equal(popupState.pageTitle, 'Making Software: Touch screens.');
  assert.equal(popupState.items.length, 2);
});
