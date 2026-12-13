import test from 'node:test';
import assert from 'node:assert/strict';

test('Firefox background intercepts main_frame downloads and captures subresource video via partitioned container cookies', async () => {
  const eventNoop = () => ({ addListener() {}, removeListener() {} });
  delete globalThis.chrome;

  let onConnectHandler = null;
  const wr = {};
  const webNav = {};
  const nativeMessages = [];
  const cookieQueries = [];
  const tabRecords = new Map([
    [
      7,
      {
        id: 7,
        url: 'https://www.video.example/files',
        title: 'Firefox Demo Video',
        cookieStoreId: 'firefox-container-3',
        active: true,
      },
    ],
  ]);

  globalThis.browser = {
    runtime: {
      lastError: null,
      onConnect: {
        addListener(fn) {
          onConnectHandler = fn;
        },
      },
      onInstalled: eventNoop(),
      onStartup: eventNoop(),
      getURL: (p) => `moz-extension://anchor-ff-test/${p || ''}`,
      async sendNativeMessage(_host, message) {
        nativeMessages.push(message);
        return { type: 'accepted', job_id: `job-${nativeMessages.length}` };
      },
    },
    storage: {
      local: {
        get(defaults, callback) {
          const settings = { ...(defaults || {}), enabled: true };
          if (typeof callback === 'function') {
            callback(settings);
            return undefined;
          }
          return Promise.resolve(settings);
        },
      },
      onChanged: eventNoop(),
    },
    privacy: {
      websites: {
        firstPartyIsolate: {
          get: async () => ({ value: true }),
          onChange: eventNoop(),
        },
      },
    },
    cookies: {
      async getAll(query) {
        cookieQueries.push(query);
        const target = String(query && query.url ? query.url : '');
        if (target.startsWith('https://dl.example/') || target.startsWith('https://cdn.example/')) {
          return [
            {
              name: 'SESSION',
              value: 'evil_other',
              partitionKey: { topLevelSite: 'https://unrelated.example' },
            },
            {
              name: 'SESSION',
              value: 'part_tok',
              partitionKey: { topLevelSite: 'https://video.example' },
            },
            { name: 'CDN', value: 'container_cdn' },
          ];
        }
        return [];
      },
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
    tabs: {
      onRemoved: eventNoop(),
      onReplaced: eventNoop(),
      onUpdated: eventNoop(),
      async get(tabId) {
        return tabRecords.get(tabId) || null;
      },
      async query(filter) {
        if (filter && filter.active) return [tabRecords.get(7)];
        return Array.from(tabRecords.values());
      },
    },
    webNavigation: {
      onCommitted: {
        addListener(fn) {
          if (!webNav.onCommitted) webNav.onCommitted = fn;
        },
      },
      onHistoryStateUpdated: {
        addListener(fn) {
          if (!webNav.onHistoryStateUpdated) webNav.onHistoryStateUpdated = fn;
        },
      },
      onCreatedNavigationTarget: {
        addListener(fn) {
          if (!webNav.onCreatedNavigationTarget) webNav.onCreatedNavigationTarget = fn;
        },
      },
    },
    webRequest: {
      ResourceType: { OBJECT_SUBREQUEST: 'object_subrequest' },
      onBeforeRequest: { addListener: (fn) => (wr.onBeforeRequest = fn) },
      onBeforeSendHeaders: { addListener: (fn) => (wr.onBeforeSendHeaders = fn) },
      onHeadersReceived: { addListener: (fn) => (wr.onHeadersReceived = fn) },
      onBeforeRedirect: { addListener: (fn) => (wr.onBeforeRedirect = fn) },
      onResponseStarted: { addListener: (fn) => (wr.onResponseStarted = fn) },
      onCompleted: { addListener: (fn) => (wr.onCompleted = fn) },
      onErrorOccurred: { addListener: (fn) => (wr.onErrorOccurred = fn) },
    },
  };

  await import('../background.js');
  assert.ok(onConnectHandler, 'background must register runtime.onConnect on Firefox');
  assert.equal(typeof wr.onBeforeRequest, 'function');
  assert.equal(typeof wr.onBeforeSendHeaders, 'function');
  assert.equal(typeof wr.onHeadersReceived, 'function');
  assert.equal(typeof webNav.onCommitted, 'function');

  // Seed active tab 7 URL via webNavigation before firing requests.
  webNav.onCommitted({ tabId: 7, frameId: 0, url: 'https://www.video.example/files' });

  // 1) Main-frame file download blocks cleanly and merges container + matching partitioned cookies.
  wr.onBeforeRequest({
    requestId: 'ff-zip',
    url: 'https://dl.example/archive.zip',
    method: 'GET',
    type: 'main_frame',
    tabId: 7,
    frameId: 0,
    cookieStoreId: 'firefox-container-3',
  });
  wr.onBeforeSendHeaders({
    requestId: 'ff-zip',
    url: 'https://dl.example/archive.zip',
    method: 'GET',
    type: 'main_frame',
    tabId: 7,
    frameId: 0,
    requestHeaders: [
      { name: 'Cookie', value: 'SESSION=stale; REQ=keep' },
      { name: 'User-Agent', value: 'Firefox/132.0' },
    ],
  });
  const dlResult = await wr.onHeadersReceived({
    requestId: 'ff-zip',
    url: 'https://dl.example/archive.zip',
    statusCode: 200,
    type: 'main_frame',
    tabId: 7,
    frameId: 0,
    responseHeaders: [
      { name: 'Content-Type', value: 'application/zip' },
      { name: 'Content-Length', value: '4096' },
    ],
  });

  assert.deepEqual(dlResult, { cancel: true });
  assert.equal(nativeMessages.length, 1);
  assert.equal(nativeMessages[0].type, 'add_download');
  assert.equal(nativeMessages[0].origin_page, 'https://www.video.example/files');
  assert.equal(nativeMessages[0].cookies, 'SESSION=part_tok; REQ=keep; CDN=container_cdn');
  assert.ok(
    cookieQueries.some(
      (q) =>
        q.url === 'https://dl.example/archive.zip' &&
        q.storeId === 'firefox-container-3' &&
        q.firstPartyDomain === null &&
        q.partitionKey &&
        typeof q.partitionKey === 'object'
    )
  );

  // 2) Connect content port on tab 7, then observe a subresource XHR MP4 video without blocking.
  const contentMessages = [];
  let contentMsgHandler = null;
  onConnectHandler({
    name: 'anchor-tab-page',
    sender: { tab: { id: 7, url: 'https://www.video.example/files' }, frameId: 0 },
    onDisconnect: eventNoop(),
    onMessage: {
      addListener(fn) {
        contentMsgHandler = fn;
      },
    },
    postMessage(msg) {
      contentMessages.push(msg);
    },
  });
  contentMsgHandler({
    type: 'page_url',
    url: 'https://www.video.example/files',
    pageTitle: 'Firefox Demo Video',
  });

  wr.onBeforeRequest({
    requestId: 'ff-mp4',
    url: 'https://cdn.example/video.mp4',
    method: 'GET',
    type: 'xmlhttprequest',
    tabId: 7,
    frameId: 0,
    cookieStoreId: 'firefox-container-3',
  });
  wr.onBeforeSendHeaders({
    requestId: 'ff-mp4',
    url: 'https://cdn.example/video.mp4',
    method: 'GET',
    type: 'xmlhttprequest',
    tabId: 7,
    frameId: 0,
    requestHeaders: [{ name: 'Referer', value: 'https://www.video.example/files' }],
  });
  const xhrDecision = wr.onHeadersReceived({
    requestId: 'ff-mp4',
    url: 'https://cdn.example/video.mp4',
    statusCode: 200,
    type: 'xmlhttprequest',
    tabId: 7,
    frameId: 0,
    responseHeaders: [
      { name: 'Content-Type', value: 'video/mp4' },
      { name: 'Content-Length', value: '1048576' },
    ],
  });
  assert.equal(typeof xhrDecision?.then, 'undefined');
  assert.deepEqual(xhrDecision, {});

  await new Promise((resolve) => setTimeout(resolve, 25));

  const capturedMsg = [...contentMessages]
    .reverse()
    .find((m) => m && m.type === 'media_captured' && m.items.length > 0);
  assert.ok(capturedMsg, 'expected content port to receive captured Firefox MP4 video');
  const videoItem = capturedMsg.items[0];
  assert.equal(videoItem.ext, 'mp4');
  assert.equal(videoItem.kind, 'video');

  // 3) User clicks the video pill -> background resolves container/partition cookies -> host.
  contentMsgHandler({
    type: 'download_media',
    itemId: videoItem.id,
    url: videoItem.url,
    pageTitle: 'Firefox Demo Video',
    pageUrl: 'https://www.video.example/files',
  });

  await new Promise((resolve) => setTimeout(resolve, 25));

  assert.equal(nativeMessages.length, 2);
  const mediaHandoff = nativeMessages[1];
  assert.equal(mediaHandoff.type, 'add_download');
  assert.equal(mediaHandoff.url, 'https://cdn.example/video.mp4');
  assert.equal(mediaHandoff.filename, 'Firefox Demo Video.mp4');
  assert.equal(mediaHandoff.origin_page, 'https://www.video.example/files');
  assert.equal(mediaHandoff.cookies, 'SESSION=part_tok; CDN=container_cdn');

  const downloadResult = contentMessages.find(
    (m) => m && m.type === 'download_media_result' && m.itemId === videoItem.id
  );
  assert.equal(downloadResult && downloadResult.ok, true);
});
