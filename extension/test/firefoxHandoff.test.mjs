import test from 'node:test';
import assert from 'node:assert/strict';

// The module reads `globalThis.browser` at import time. Install a small fake before the dynamic
// import so `isFirefox` is true and the listener registration uses the fake API.
const listeners = {
  beforeRequest: [],
  beforeSendHeaders: [],
  headersReceived: [],
  completed: [],
  errorOccurred: [],
};

let nativeResponder = async () => ({ type: 'accepted', job_id: 'job-1' });
const nativeMessages = [];

globalThis.browser = {
  runtime: {
    // Firefox's origin, not Chromium's `chrome-extension://`; this is the identity marker.
    getURL: () => 'moz-extension://anchor/',
    sendNativeMessage(host, message) {
      nativeMessages.push({ host, message });
      return nativeResponder(message);
    },
  },
  tabs: {
    async get(tabId) {
      return { id: tabId, url: 'https://example.test/page' };
    },
    async query() {
      return [];
    },
  },
  webRequest: {
    onBeforeRequest: {
      addListener(fn) {
        listeners.beforeRequest.push(fn);
      },
    },
    onBeforeSendHeaders: {
      addListener(fn) {
        listeners.beforeSendHeaders.push(fn);
      },
    },
    onHeadersReceived: {
      addListener(fn) {
        listeners.headersReceived.push(fn);
      },
    },
    onCompleted: {
      addListener(fn) {
        listeners.completed.push(fn);
      },
    },
    onErrorOccurred: {
      addListener(fn) {
        listeners.errorOccurred.push(fn);
      },
    },
  },
};

const { installFirefoxHandoff, isFirefox } = await import('../src/firefoxHandoff.js');

const settings = {
  enabled: true,
  bypassKeyHeld: false,
  interceptExtensions: ['zip', 'exe'],
  excludedDomains: [],
  excludedExtensions: [],
};

const ended = [];

const mediaObserved = [];

function install() {
  nativeMessages.length = 0;
  ended.length = 0;
  mediaObserved.length = 0;
  const installed = installFirefoxHandoff({
    getSettings: async () => settings,
    getCookies: async () => '',
    handoffs: {
      async tryBegin() {
        return { handoff: true };
      },
      async end(url) {
        ended.push(url);
      },
    },
    pageForTab: () => 'https://example.test/page',
    onMediaResponse: (event) => mediaObserved.push(event),
  });
  assert.equal(installed, true);
  return ended;
}

function request(requestId = 'r1') {
  return {
    requestId,
    url: 'https://example.test/file.zip',
    method: 'GET',
    tabId: 7,
    frameId: 0,
    type: 'main_frame',
    documentUrl: 'https://example.test/page',
    originUrl: 'https://example.test/page',
    requestHeaders: [
      { name: 'Cookie', value: 'session=abc' },
      { name: 'Referer', value: 'https://example.test/page' },
    ],
  };
}

function response(requestId = 'r1') {
  return {
    requestId,
    url: 'https://example.test/file.zip',
    statusCode: 200,
    responseHeaders: [
      { name: 'Content-Type', value: 'application/zip' },
      { name: 'Content-Disposition', value: 'attachment; filename="file.zip"' },
      { name: 'Content-Length', value: '1234' },
    ],
  };
}

test('Firefox install registers the blocking listeners', () => {
  assert.equal(isFirefox, true);
  install();
  assert.equal(listeners.beforeSendHeaders.length, 1);
  assert.equal(listeners.headersReceived.length, 1);
  assert.equal(listeners.completed.length, 1);
  assert.equal(listeners.errorOccurred.length, 1);
});

test('an accepted handoff resolves the blocking listener with cancel', async () => {
  const ended = install();
  const before = listeners.beforeSendHeaders[0];
  const onHeaders = listeners.headersReceived[0];
  assert.deepEqual(before(request()), {});

  const result = await onHeaders(response());
  assert.deepEqual(result, { cancel: true });
  assert.equal(nativeMessages.length, 1);
  assert.equal(nativeMessages[0].host, 'com.anchor.host');
  const message = nativeMessages[0].message;
  assert.equal(message.type, 'add_download');
  assert.equal(message.url, 'https://example.test/file.zip');
  assert.equal(message.final_url, 'https://example.test/file.zip');
  assert.equal(message.filename, 'file.zip');
  assert.equal(message.mime, 'application/zip');
  assert.equal(message.cookies, 'session=abc');
  assert.equal(message.origin_page, 'https://example.test/page');
  assert.equal(message.status, 200);
  assert.equal(message.response_headers['Content-Type'], 'application/zip');
  assert.deepEqual(ended, ['https://example.test/file.zip']);
});

test('a rejected handoff lets the browser keep the download', async () => {
  install();
  nativeResponder = async () => ({ type: 'rejected', reason: 'app_busy' });
  const onHeaders = listeners.headersReceived[0];

  const result = await onHeaders(response('r2'));
  assert.deepEqual(result, {});
  assert.equal(nativeMessages.length, 1);
});

test('a page response is not sent to the host', async () => {
  install();
  const onHeaders = listeners.headersReceived[0];
  const details = {
    requestId: 'r3',
    url: 'https://example.test/page',
    statusCode: 200,
    responseHeaders: [{ name: 'Content-Type', value: 'text/html; charset=utf-8' }],
  };
  const result = await onHeaders(details);
  assert.deepEqual(result, {});
  assert.equal(nativeMessages.length, 0);
});

test('an unavailable host lets the browser keep the download', async () => {
  install();
  nativeResponder = async () => {
    throw new Error('no such native application');
  };
  const onHeaders = listeners.headersReceived[0];

  const result = await onHeaders(response('r4'));
  assert.deepEqual(result, {});
  assert.equal(nativeMessages.length, 1);
});

test('inline video playback lets Firefox stream cleanly while notifying media capture', async () => {
  install();
  const before = listeners.beforeSendHeaders[0];
  const onHeaders = listeners.headersReceived[0];

  before({
    requestId: 'r-vid',
    url: 'https://cdn.example.test/clip.mp4',
    method: 'GET',
    tabId: 7,
    frameId: 3,
    type: 'media',
    documentUrl: 'https://example.test/player',
    originUrl: 'https://example.test/player',
    requestHeaders: [{ name: 'Referer', value: 'https://example.test/player' }],
  });

  const result = await onHeaders({
    requestId: 'r-vid',
    url: 'https://cdn.example.test/clip.mp4',
    statusCode: 206,
    type: 'media',
    tabId: 7,
    frameId: 3,
    responseHeaders: [
      { name: 'Content-Type', value: 'video/mp4' },
      { name: 'Content-Range', value: 'bytes 0-65535/10485760' },
    ],
  });

  assert.deepEqual(result, {});
  assert.equal(nativeMessages.length, 0);
  assert.equal(mediaObserved.length, 1);
  assert.equal(mediaObserved[0].url, 'https://cdn.example.test/clip.mp4');
  assert.equal(mediaObserved[0].tabId, 7);
  assert.equal(mediaObserved[0].frameId, 3);
});

test('Firefox handoff captures direct POST bodies and preserves priorPostData across 302 redirect', async () => {
  install();
  nativeResponder = async () => ({ type: 'accepted', job_id: 'job-post' });
  const onBeforeReq = listeners.beforeRequest[0];
  const onBeforeSend = listeners.beforeSendHeaders[0];
  const onHeaders = listeners.headersReceived[0];

  onBeforeReq({
    requestId: 'post-direct',
    url: 'https://example.test/submit.zip',
    method: 'POST',
    tabId: 7,
    frameId: 0,
    documentUrl: 'https://example.test/form',
    requestBody: { formData: { agree: ['yes'] } },
  });
  onBeforeSend({
    requestId: 'post-direct',
    url: 'https://example.test/submit.zip',
    method: 'POST',
    tabId: 7,
    frameId: 0,
    requestHeaders: [{ name: 'Content-Type', value: 'application/x-www-form-urlencoded' }],
  });
  const directRes = await onHeaders({
    requestId: 'post-direct',
    url: 'https://example.test/submit.zip',
    statusCode: 200,
    responseHeaders: [
      { name: 'Content-Type', value: 'application/zip' },
      { name: 'Content-Disposition', value: 'attachment; filename="submit.zip"' },
    ],
  });
  assert.deepEqual(directRes, { cancel: true });
  assert.equal(nativeMessages[0].message.post_data, 'agree=yes');
  assert.equal(nativeMessages[0].message.post_content_type, 'application/x-www-form-urlencoded');

  nativeMessages.length = 0;
  onBeforeReq({
    requestId: 'post-302',
    url: 'https://example.test/export',
    method: 'POST',
    tabId: 7,
    frameId: 0,
    documentUrl: 'https://example.test/form',
    requestBody: { formData: { token: ['secret'] } },
  });
  onBeforeSend({
    requestId: 'post-302',
    url: 'https://example.test/export',
    method: 'POST',
    tabId: 7,
    frameId: 0,
    requestHeaders: [
      { name: 'Content-Type', value: 'application/x-www-form-urlencoded' },
      { name: 'Cookie', value: 'SID=orig' },
    ],
  });
  const redirRes = await onHeaders({
    requestId: 'post-302',
    url: 'https://example.test/export',
    statusCode: 302,
    responseHeaders: [{ name: 'Location', value: 'https://cdn.example.test/result.zip' }],
  });
  assert.deepEqual(redirRes, {});

  onBeforeReq({
    requestId: 'post-302',
    url: 'https://cdn.example.test/result.zip',
    method: 'GET',
    tabId: 7,
    frameId: 0,
  });
  onBeforeSend({
    requestId: 'post-302',
    url: 'https://cdn.example.test/result.zip',
    method: 'GET',
    tabId: 7,
    frameId: 0,
    requestHeaders: [{ name: 'Cookie', value: 'CDN=target' }],
  });
  const finalRes = await onHeaders({
    requestId: 'post-302',
    url: 'https://cdn.example.test/result.zip',
    statusCode: 200,
    responseHeaders: [
      { name: 'Content-Type', value: 'application/zip' },
      { name: 'Content-Disposition', value: 'attachment; filename="result.zip"' },
    ],
  });
  assert.deepEqual(finalRes, { cancel: true });
  assert.equal(nativeMessages[0].message.url, 'https://example.test/export');
  assert.equal(nativeMessages[0].message.final_url, 'https://cdn.example.test/result.zip');
  assert.equal(nativeMessages[0].message.post_data, undefined);
  assert.equal(nativeMessages[0].message.prior_post_data, 'token=secret');
  assert.equal(
    nativeMessages[0].message.prior_post_content_type,
    'application/x-www-form-urlencoded'
  );
  assert.equal(nativeMessages[0].message.cookies, 'CDN=target');
  assert.equal(nativeMessages[0].message.prior_cookies, 'SID=orig');
});

function createEventSlot(records) {
  return {
    addListener(fn, ...args) {
      records.push({ fn, args });
    },
  };
}

function withFullFirefoxBrowser(hasObjectSubrequest, fn) {
  const browserObj = globalThis.browser;
  const prev = {
    webRequest: browserObj.webRequest,
    webNavigation: browserObj.webNavigation,
    tabs: browserObj.tabs,
    runtime: browserObj.runtime,
    privacy: browserObj.privacy,
  };

  const hooks = {
    onBeforeRequest: [],
    onBeforeSendHeaders: [],
    onHeadersReceived: [],
    onBeforeRedirect: [],
    onResponseStarted: [],
    onCompleted: [],
    onErrorOccurred: [],
    navCommitted: [],
    navHistory: [],
    navTarget: [],
    tabRemoved: [],
  };
  const nativeMessages = [];

  browserObj.webRequest = {
    ...(hasObjectSubrequest ? { ResourceType: { OBJECT_SUBREQUEST: 'object_subrequest' } } : {}),
    onBeforeRequest: createEventSlot(hooks.onBeforeRequest),
    onBeforeSendHeaders: createEventSlot(hooks.onBeforeSendHeaders),
    onHeadersReceived: createEventSlot(hooks.onHeadersReceived),
    onBeforeRedirect: createEventSlot(hooks.onBeforeRedirect),
    onResponseStarted: createEventSlot(hooks.onResponseStarted),
    onCompleted: createEventSlot(hooks.onCompleted),
    onErrorOccurred: createEventSlot(hooks.onErrorOccurred),
  };
  browserObj.webNavigation = {
    onCommitted: { addListener: (h) => hooks.navCommitted.push(h) },
    onHistoryStateUpdated: { addListener: (h) => hooks.navHistory.push(h) },
    onCreatedNavigationTarget: { addListener: (h) => hooks.navTarget.push(h) },
  };
  browserObj.tabs = {
    onRemoved: { addListener: (h) => hooks.tabRemoved.push(h) },
    async query() {
      return [];
    },
  };
  browserObj.runtime = {
    ...browserObj.runtime,
    async sendNativeMessage(host, message) {
      nativeMessages.push({ host, message });
      return { type: 'accepted', job_id: 'job-1' };
    },
  };

  return Promise.resolve()
    .then(() => fn({ hooks, nativeMessages }))
    .finally(() => {
      browserObj.webRequest = prev.webRequest;
      browserObj.webNavigation = prev.webNavigation;
      browserObj.tabs = prev.tabs;
      browserObj.runtime = prev.runtime;
      browserObj.privacy = prev.privacy;
    });
}

function createTracker() {
  const active = new Set();
  return {
    async tryBegin(url) {
      if (active.has(url)) return { handoff: false };
      active.add(url);
      return { handoff: true };
    },
    async end(url) {
      active.delete(url);
    },
  };
}

test('Firefox install partitions webRequest resource types and registers webNavigation hooks', async () => {
  await withFullFirefoxBrowser(true, async ({ hooks }) => {
    const installed = installFirefoxHandoff({
      getSettings: async () => ({ ...DEFAULT_SETTINGS }),
      getCookies: async () => '',
      handoffs: createTracker(),
      pageForTab: () => '',
      onMediaResponse: () => {},
    });
    assert.equal(installed, true);

    assert.equal(hooks.onBeforeRequest.length, 1);
    assert.deepEqual(hooks.onBeforeRequest[0].args, [
      {
        urls: ['http://*/*', 'https://*/*'],
        types: [
          'main_frame',
          'sub_frame',
          'object',
          'image',
          'xmlhttprequest',
          'media',
          'other',
          'object_subrequest',
        ],
      },
      ['requestBody'],
    ]);
    assert.deepEqual(hooks.onBeforeSendHeaders[0].args[1], ['requestHeaders', 'blocking']);
    assert.deepEqual(hooks.onHeadersReceived[0].args[1], ['responseHeaders', 'blocking']);
    assert.deepEqual(hooks.onBeforeRedirect[0].args, [
      { urls: ['http://*/*', 'https://*/*'], types: ['main_frame', 'sub_frame'] },
    ]);
    assert.equal(hooks.onResponseStarted.length, 1);
    assert.equal(hooks.onCompleted.length, 1);
    assert.equal(hooks.onErrorOccurred.length, 1);
    assert.equal(hooks.navCommitted.length, 1);
    assert.equal(hooks.navHistory.length, 1);
    assert.equal(hooks.navTarget.length, 1);
    assert.equal(hooks.tabRemoved.length, 1);
  });

  await withFullFirefoxBrowser(false, async ({ hooks }) => {
    const installed = installFirefoxHandoff({
      getSettings: async () => ({ ...DEFAULT_SETTINGS }),
      getCookies: async () => '',
      handoffs: createTracker(),
      pageForTab: () => '',
    });
    assert.equal(installed, true);
    assert.equal(
      hooks.onBeforeSendHeaders[0].args[0].types.includes('object_subrequest'),
      false
    );
  });
});

test('subresources and tabId < 0 requests route non-blockingly to media capture without native handoff', async () => {
  await withFullFirefoxBrowser(true, async ({ hooks, nativeMessages }) => {
    const mediaEvents = [];
    installFirefoxHandoff({
      getSettings: async () => ({ ...DEFAULT_SETTINGS }),
      getCookies: async () => '',
      handoffs: createTracker(),
      pageForTab: (tabId) => (tabId === 10 ? 'https://watch.example/video' : ''),
      onMediaResponse: (evt) => mediaEvents.push(evt),
    });

    const beforeReq = hooks.onBeforeRequest[0].fn;
    const beforeSend = hooks.onBeforeSendHeaders[0].fn;
    const headersRec = hooks.onHeadersReceived[0].fn;

    for (const [id, type, tabId, url, ct, cd] of [
      [
        'sub-xhr',
        'xmlhttprequest',
        10,
        'https://cdn.example/video.mp4',
        'video/mp4',
        'attachment; filename="video.mp4"',
      ],
      ['sub-media', 'media', 10, 'https://cdn.example/clip.webm', 'video/webm', ''],
      ['sub-obj', 'object_subrequest', 10, 'https://cdn.example/part.m4s', 'video/iso.segment', ''],
      ['sub-orphan', 'other', -1, 'https://cdn.example/bg.mp4', 'video/mp4', ''],
    ]) {
      beforeReq({ requestId: id, url, method: 'GET', type, tabId, frameId: 0, cookieStoreId: 'firefox-default' });
      beforeSend({
        requestId: id,
        url,
        method: 'GET',
        type,
        tabId,
        frameId: 0,
        requestHeaders: [{ name: 'Referer', value: 'https://watch.example/video' }],
      });
      const responseHeaders = [{ name: 'Content-Type', value: ct }];
      if (cd) responseHeaders.push({ name: 'Content-Disposition', value: cd });
      const decision = headersRec({
        requestId: id,
        url,
        statusCode: 200,
        type,
        tabId,
        frameId: 0,
        responseHeaders,
      });
      assert.equal(typeof decision?.then, 'undefined', `${id} must resolve synchronously`);
      assert.deepEqual(decision, {});
    }

    assert.equal(nativeMessages.length, 0);
    assert.equal(mediaEvents.length, 4);
    assert.deepEqual(
      mediaEvents.map((e) => e.type),
      ['xmlhttprequest', 'media', 'object_subrequest', 'other']
    );
  });
});

test('image fast-drop, non-200/HEAD/HTML frame, missing POST body, and stream manifests stay synchronous', async () => {
  await withFullFirefoxBrowser(true, async ({ hooks, nativeMessages }) => {
    const mediaEvents = [];
    installFirefoxHandoff({
      getSettings: async () => ({ ...DEFAULT_SETTINGS }),
      getCookies: async () => '',
      handoffs: createTracker(),
      pageForTab: () => 'https://example.com/',
      onMediaResponse: (evt) => mediaEvents.push(evt),
    });

    const beforeReq = hooks.onBeforeRequest[0].fn;
    const beforeSend = hooks.onBeforeSendHeaders[0].fn;
    const headersRec = hooks.onHeadersReceived[0].fn;

    // Image request with image/* MIME returns synchronously without firing media capture.
    beforeReq({ requestId: 'img-1', url: 'https://example.com/a.mp4?img=1', type: 'image', tabId: 3 });
    assert.deepEqual(
      headersRec({
        requestId: 'img-1',
        url: 'https://example.com/a.mp4?img=1',
        type: 'image',
        tabId: 3,
        statusCode: 200,
        responseHeaders: [{ name: 'Content-Type', value: 'image/png' }],
      }),
      {}
    );

    // HEAD, 404, and non-attachment HTML frames stay synchronous.
    beforeReq({ requestId: 'head-1', url: 'https://example.com/file.zip', method: 'HEAD', type: 'main_frame', tabId: 3 });
    assert.deepEqual(
      headersRec({
        requestId: 'head-1',
        url: 'https://example.com/file.zip',
        method: 'HEAD',
        type: 'main_frame',
        tabId: 3,
        statusCode: 200,
        responseHeaders: [{ name: 'Content-Type', value: 'application/zip' }],
      }),
      {}
    );

    assert.deepEqual(
      headersRec({
        requestId: 'err-404',
        url: 'https://example.com/file.zip',
        method: 'GET',
        type: 'main_frame',
        tabId: 3,
        statusCode: 404,
        responseHeaders: [{ name: 'Content-Type', value: 'application/zip' }],
      }),
      {}
    );

    assert.deepEqual(
      headersRec({
        requestId: 'html-1',
        url: 'https://example.com/view.zip',
        method: 'GET',
        type: 'main_frame',
        tabId: 3,
        statusCode: 200,
        responseHeaders: [{ name: 'Content-Type', value: 'text/html; charset=utf-8' }],
      }),
      {}
    );

    // Missing POST body suppresses interception cleanly.
    beforeReq({
      requestId: 'post-err',
      url: 'https://example.com/export.zip',
      method: 'POST',
      type: 'main_frame',
      tabId: 3,
      requestBody: { error: 'Stream' },
    });
    beforeSend({
      requestId: 'post-err',
      url: 'https://example.com/export.zip',
      method: 'POST',
      type: 'main_frame',
      tabId: 3,
      requestHeaders: [{ name: 'Content-Length', value: '128' }],
    });
    assert.deepEqual(
      headersRec({
        requestId: 'post-err',
        url: 'https://example.com/export.zip',
        statusCode: 200,
        type: 'main_frame',
        tabId: 3,
        responseHeaders: [{ name: 'Content-Type', value: 'application/zip' }],
      }),
      {}
    );

    // Main-frame HLS manifest emits media observation instead of binary download handoff.
    beforeReq({
      requestId: 'm3u8-1',
      url: 'https://cdn.example/live/master.m3u8',
      method: 'GET',
      type: 'main_frame',
      tabId: 3,
    });
    const m3u8Result = headersRec({
      requestId: 'm3u8-1',
      url: 'https://cdn.example/live/master.m3u8',
      statusCode: 200,
      type: 'main_frame',
      tabId: 3,
      responseHeaders: [{ name: 'Content-Type', value: 'application/vnd.apple.mpegurl' }],
    });
    assert.deepEqual(m3u8Result, {});
    assert.equal(mediaEvents.length, 1);
    assert.equal(mediaEvents[0].url, 'https://cdn.example/live/master.m3u8');
    assert.equal(nativeMessages.length, 0);
  });
});

test('POST redirect chain forwards Content-Type name, gzip size 0, container cookies, and short-circuits follow-up retries', async () => {
  await withFullFirefoxBrowser(true, async ({ hooks, nativeMessages }) => {
    const cookieLookups = [];
    installFirefoxHandoff({
      getSettings: async () => ({ ...DEFAULT_SETTINGS }),
      getCookies: async (url, opts) => {
        cookieLookups.push({ url, opts });
        if (url.startsWith('https://auth.example/')) return 'HOP1=fresh1';
        return 'CDN=fresh2';
      },
      handoffs: createTracker(),
      pageForTab: (tabId) => (tabId === 21 ? 'https://portal.example/downloads' : ''),
    });

    const beforeReq = hooks.onBeforeRequest[0].fn;
    const beforeSend = hooks.onBeforeSendHeaders[0].fn;
    const headersRec = hooks.onHeadersReceived[0].fn;

    beforeReq({
      requestId: 'redir-post',
      url: 'https://auth.example/start',
      method: 'POST',
      type: 'main_frame',
      tabId: 21,
      cookieStoreId: 'firefox-container-2',
      requestBody: { formData: { token: ['abc'] } },
    });
    beforeSend({
      requestId: 'redir-post',
      url: 'https://auth.example/start',
      method: 'POST',
      type: 'main_frame',
      tabId: 21,
      cookieStoreId: 'firefox-container-2',
      requestHeaders: [
        { name: 'Cookie', value: 'HOP1=stale1; LEGACY=old' },
        { name: 'User-Agent', value: 'Firefox/130.0' },
      ],
    });
    assert.deepEqual(
      headersRec({
        requestId: 'redir-post',
        url: 'https://auth.example/start',
        redirectUrl: 'https://cdn.example/export',
        statusCode: 302,
        type: 'main_frame',
        tabId: 21,
      }),
      {}
    );

    beforeReq({
      requestId: 'redir-post',
      url: 'https://cdn.example/export',
      method: 'GET',
      type: 'main_frame',
      tabId: 21,
    });
    beforeSend({
      requestId: 'redir-post',
      url: 'https://cdn.example/export',
      method: 'GET',
      type: 'main_frame',
      tabId: 21,
      requestHeaders: [{ name: 'Cookie', value: 'CDN=stale2' }],
    });
    const decision = await headersRec({
      requestId: 'redir-post',
      url: 'https://cdn.example/export',
      statusCode: 200,
      type: 'main_frame',
      tabId: 21,
      responseHeaders: [
        { name: 'Content-Type', value: 'application/octet-stream; name="bundle.zip"' },
        { name: 'Content-Encoding', value: 'gzip' },
        { name: 'Content-Length', value: '999' },
      ],
    });

    assert.deepEqual(decision, { cancel: true });
    assert.equal(nativeMessages.length, 1);
    const msg = nativeMessages[0].message;
    assert.equal(msg.url, 'https://auth.example/start');
    assert.equal(msg.final_url, 'https://cdn.example/export');
    assert.equal(msg.filename, 'bundle.zip');
    assert.equal(msg.size, 0);
    assert.equal(msg.prior_post_data, 'token=abc');
    assert.equal(msg.post_data, undefined);
    assert.equal(msg.cookies, 'CDN=fresh2');
    assert.equal(msg.prior_cookies, 'HOP1=fresh1; LEGACY=old');
    assert.ok(
      cookieLookups.some(
        (c) =>
          c.url === 'https://cdn.example/export' &&
          c.opts?.storeId === 'firefox-container-2' &&
          c.opts?.originPage === 'https://portal.example/downloads'
      )
    );

    // Follow-up retry on an already-accepted handoff requestId must cancel without re-prompting.
    assert.deepEqual(
      beforeSend({
        requestId: 'redir-post',
        url: 'https://cdn.example/export',
        method: 'GET',
        type: 'main_frame',
        tabId: 21,
      }),
      { cancel: true }
    );
    assert.deepEqual(
      headersRec({
        requestId: 'redir-post',
        url: 'https://cdn.example/export',
        statusCode: 200,
        type: 'main_frame',
        tabId: 21,
      }),
      { cancel: true }
    );
    assert.equal(nativeMessages.length, 1);
  });
});

test('POST 307 preserves active post_data, opener navigation sets origin_page, and orphan context recovers owning tab', async () => {
  await withFullFirefoxBrowser(true, async ({ hooks, nativeMessages }) => {
    const mediaEvents = [];
    installFirefoxHandoff({
      getSettings: async () => ({ ...DEFAULT_SETTINGS }),
      getCookies: async () => '',
      handoffs: createTracker(),
      pageForTab: () => '',
      onMediaResponse: (evt) => mediaEvents.push(evt),
    });

    const beforeReq = hooks.onBeforeRequest[0].fn;
    const beforeSend = hooks.onBeforeSendHeaders[0].fn;
    const headersRec = hooks.onHeadersReceived[0].fn;

    // Opener tab commits URL, spawns target tab, then target downloads file with inherited origin_page.
    hooks.navCommitted[0]({ tabId: 5, frameId: 0, url: 'https://site.example/gallery' });
    hooks.navTarget[0]({ sourceTabId: 5, tabId: 8 });

    beforeReq({
      requestId: 'post-307',
      url: 'https://site.example/form',
      method: 'POST',
      type: 'main_frame',
      tabId: 8,
      requestBody: { formData: { item: ['42'] } },
    });
    beforeSend({
      requestId: 'post-307',
      url: 'https://site.example/form',
      method: 'POST',
      type: 'main_frame',
      tabId: 8,
      requestHeaders: [],
    });
    headersRec({
      requestId: 'post-307',
      url: 'https://site.example/form',
      redirectUrl: 'https://cdn.example/archive.zip',
      statusCode: 307,
      type: 'main_frame',
      tabId: 8,
    });
    beforeReq({
      requestId: 'post-307',
      url: 'https://cdn.example/archive.zip',
      method: 'POST',
      type: 'main_frame',
      tabId: 8,
    });
    beforeSend({
      requestId: 'post-307',
      url: 'https://cdn.example/archive.zip',
      method: 'POST',
      type: 'main_frame',
      tabId: 8,
      requestHeaders: [],
    });
    const decision = await headersRec({
      requestId: 'post-307',
      url: 'https://cdn.example/archive.zip',
      statusCode: 200,
      type: 'main_frame',
      tabId: 8,
      responseHeaders: [{ name: 'Content-Type', value: 'application/zip' }],
    });
    assert.deepEqual(decision, { cancel: true });
    assert.equal(nativeMessages[0].message.origin_page, 'https://site.example/gallery');
    assert.equal(nativeMessages[0].message.post_data, 'item=42');

    // Tab XHR records subresource context; subsequent tabId -1 fetch referencing it recovers tab/frame/store.
    beforeReq({
      requestId: 'xhr-tab',
      url: 'https://cdn.example/stream.mp4',
      method: 'GET',
      type: 'xmlhttprequest',
      tabId: 5,
      frameId: 3,
      cookieStoreId: 'firefox-container-7',
    });
    beforeSend({
      requestId: 'xhr-orphan',
      url: 'https://cdn.example/chunk.m4s',
      method: 'GET',
      type: 'xmlhttprequest',
      tabId: -1,
      requestHeaders: [{ name: 'Referer', value: 'https://cdn.example/stream.mp4' }],
    });
    headersRec({
      requestId: 'xhr-orphan',
      url: 'https://cdn.example/chunk.m4s',
      statusCode: 200,
      type: 'xmlhttprequest',
      tabId: -1,
      responseHeaders: [{ name: 'Content-Type', value: 'video/mp4' }],
    });
    assert.equal(mediaEvents.length, 1);
    assert.equal(mediaEvents[0].tabId, 5);
    assert.equal(mediaEvents[0].frameId, 3);
    assert.equal(mediaEvents[0].cookieStoreId, 'firefox-container-7');
    assert.equal(mediaEvents[0].pageUrl, 'https://site.example/gallery');

    hooks.tabRemoved[0](8);
  });
});
