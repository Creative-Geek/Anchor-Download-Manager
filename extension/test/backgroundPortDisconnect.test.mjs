import test from 'node:test';
import assert from 'node:assert/strict';

test('background port onDisconnect consumes chrome.runtime.lastError (bfcache eviction)', async () => {
  let onConnectHandler = null;
  let lastErrorReads = 0;
  let activeLastError = null;

  const eventNoop = () => ({ addListener() {} });

  globalThis.chrome = {
    runtime: {
      onConnect: {
        addListener(fn) {
          onConnectHandler = fn;
        },
      },
      onInstalled: eventNoop(),
      get lastError() {
        lastErrorReads += 1;
        return activeLastError;
      },
    },
    tabs: {
      onRemoved: eventNoop(),
      onReplaced: eventNoop(),
    },
    downloads: {
      setUiOptions() {},
      onCreated: eventNoop(),
      onDeterminingFilename: eventNoop(),
      onChanged: eventNoop(),
    },
    contextMenus: {
      removeAll(cb) {
        if (cb) cb();
      },
      create(_opts, cb) {
        if (cb) cb();
      },
      onClicked: eventNoop(),
    },
    storage: {
      local: {
        get(_schema, cb) {
          if (cb) cb({});
          return Promise.resolve({});
        },
        set() {
          return Promise.resolve();
        },
      },
      session: {
        get() {
          return Promise.resolve({});
        },
        set() {
          return Promise.resolve();
        },
      },
    },
  };

  await import('../background.js');
  assert.equal(typeof onConnectHandler, 'function');

  let onDisconnectHandler = null;
  const fakePort = {
    name: 'anchor-tab-page',
    sender: {
      tab: { id: 42, url: 'https://sprints.ai/journeys/1' },
      frameId: 0,
      url: 'https://sprints.ai/journeys/1',
    },
    onDisconnect: {
      addListener(fn) {
        onDisconnectHandler = fn;
      },
    },
    onMessage: eventNoop(),
    postMessage() {},
  };

  onConnectHandler(fakePort);
  assert.equal(typeof onDisconnectHandler, 'function');

  activeLastError = {
    message:
      'The page keeping the extension port is moved into back/forward cache, so the message channel is closed.',
  };
  onDisconnectHandler();
  assert.ok(lastErrorReads >= 1, 'onDisconnect must read chrome.runtime.lastError');

  // Subframe pill_state broadcasts anchoredFrames and clears cleanly on disconnect.
  const topMessages = [];
  const topPort = {
    name: 'anchor-tab-page',
    sender: {
      tab: { id: 42, url: 'https://example.com/' },
      frameId: 0,
      url: 'https://example.com/',
    },
    onDisconnect: eventNoop(),
    onMessage: eventNoop(),
    postMessage(msg) {
      topMessages.push(msg);
    },
  };
  let subMsgHandler = null;
  let subDisconnectHandler = null;
  const subPort = {
    name: 'anchor-tab-page',
    sender: {
      tab: { id: 42, url: 'https://example.com/' },
      frameId: 7,
      url: 'https://player.example/embed',
    },
    onDisconnect: {
      addListener(fn) {
        subDisconnectHandler = fn;
      },
    },
    onMessage: {
      addListener(fn) {
        subMsgHandler = fn;
      },
    },
    postMessage() {},
  };

  onConnectHandler(topPort);
  onConnectHandler(subPort);
  subMsgHandler({ type: 'pill_state', anchored: true });
  assert.deepEqual(topMessages.at(-1).anchoredFrames, [7]);

  subDisconnectHandler();
  assert.deepEqual(topMessages.at(-1).anchoredFrames, []);

  // Popup port subscribes via popup_init, receives tab title + media items, and cleans up on disconnect.
  const popupMessages = [];
  let popupMsgHandler = null;
  let popupDisconnectHandler = null;
  const popupPort = {
    name: 'anchor-popup',
    sender: {},
    onDisconnect: {
      addListener(fn) {
        popupDisconnectHandler = fn;
      },
    },
    onMessage: {
      addListener(fn) {
        popupMsgHandler = fn;
      },
    },
    postMessage(msg) {
      popupMessages.push(msg);
    },
  };

  let topMsgHandler = null;
  const titledTopPort = {
    ...topPort,
    onMessage: {
      addListener(fn) {
        topMsgHandler = fn;
      },
    },
  };
  onConnectHandler(titledTopPort);
  topMsgHandler({ type: 'page_url', url: 'https://example.com/v', initial: false, pageTitle: 'Clean Title' });

  onConnectHandler(popupPort);
  popupMsgHandler({ type: 'popup_init', tabId: 42 });
  assert.equal(popupMessages.at(-1).type, 'popup_media');
  assert.equal(popupMessages.at(-1).tabId, 42);
  assert.equal(popupMessages.at(-1).pageTitle, 'Clean Title');
  assert.deepEqual(popupMessages.at(-1).items, []);

  popupDisconnectHandler();
});
