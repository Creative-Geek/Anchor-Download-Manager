import test from 'node:test';
import assert from 'node:assert/strict';
import {
  CAPTURE_TTL_MS,
  MAX_CAPTURED_URLS,
  createNetworkCapture,
  installNetworkCapture,
  serializeRequestBody,
  takeForDownload,
  takeForUrls,
} from '../src/networkCapture.js';

const reqHeaders = [{ name: 'User-Agent', value: 'TestBrowser/1.0' }];
const respHeaders = [{ name: 'Content-Type', value: 'application/zip' }];

// A clock the tests drive, so TTL behavior is exact and does not sleep.
function fakeClock(start = 1_000_000) {
  let t = start;
  return {
    now: () => t,
    advance: (ms) => {
      t += ms;
    },
  };
}

test('defaults are the documented bound and TTL', () => {
  assert.equal(MAX_CAPTURED_URLS, 200);
  assert.equal(CAPTURE_TTL_MS, 60_000);
});

test('captures request and response metadata for the same URL', () => {
  const capture = createNetworkCapture();
  capture.rememberRequest('https://example.com/a.zip', reqHeaders);
  capture.rememberResponse('https://example.com/a.zip', 206, respHeaders);

  assert.deepEqual(capture.take('https://example.com/a.zip'), {
    status: 206,
    requestHeaders: reqHeaders,
    responseHeaders: respHeaders,
  });
});

test('take() clears the entry', () => {
  const capture = createNetworkCapture();
  capture.rememberResponse('https://example.com/a.zip', 200, respHeaders);

  assert.ok(capture.take('https://example.com/a.zip'));
  assert.equal(capture.take('https://example.com/a.zip'), null);
  assert.equal(capture.size, 0);
});

test('take() returns null for an unknown or empty URL', () => {
  const capture = createNetworkCapture();
  assert.equal(capture.take('https://example.com/missing'), null);
  assert.equal(capture.take(''), null);
  assert.equal(capture.take(null), null);
});

test('the map is bounded and evicts the oldest URL first', () => {
  const capture = createNetworkCapture({ maxEntries: 2 });
  capture.rememberRequest('https://example.com/one', reqHeaders);
  capture.rememberRequest('https://example.com/two', reqHeaders);
  capture.rememberRequest('https://example.com/three', reqHeaders);

  assert.equal(capture.size, 2);
  assert.equal(capture.take('https://example.com/one'), null);
  assert.ok(capture.take('https://example.com/two'));
  assert.ok(capture.take('https://example.com/three'));
});

test('a refreshed URL moves to the newest slot instead of being evicted', () => {
  const capture = createNetworkCapture({ maxEntries: 2 });
  capture.rememberRequest('https://example.com/one', reqHeaders);
  capture.rememberRequest('https://example.com/two', reqHeaders);
  // Touch the oldest entry; the next insert must evict `two`, not `one`.
  capture.rememberResponse('https://example.com/one', 200, respHeaders);
  capture.rememberRequest('https://example.com/three', reqHeaders);

  assert.ok(capture.take('https://example.com/one'));
  assert.equal(capture.take('https://example.com/two'), null);
});

test('entries expire after the TTL, and a later write prunes them', () => {
  const clock = fakeClock();
  const capture = createNetworkCapture({ now: clock.now });
  capture.rememberRequest('https://example.com/old', reqHeaders);

  clock.advance(CAPTURE_TTL_MS + 1);
  assert.equal(capture.take('https://example.com/old'), null, 'take never returns an expired entry');

  capture.rememberRequest('https://example.com/stale', reqHeaders);
  clock.advance(CAPTURE_TTL_MS + 1);
  capture.rememberRequest('https://example.com/fresh', reqHeaders);
  assert.equal(capture.size, 1);
  assert.ok(capture.take('https://example.com/fresh'));
});

test('a response keeps a matching request alive and refreshes the TTL', () => {
  const clock = fakeClock();
  const capture = createNetworkCapture({ now: clock.now });
  capture.rememberRequest('https://example.com/slow', reqHeaders);

  clock.advance(50_000);
  capture.rememberResponse('https://example.com/slow', 200, respHeaders);
  clock.advance(50_000);
  assert.ok(capture.take('https://example.com/slow'), 'the pair is 50s old, not 100s');

  capture.rememberRequest('https://example.com/again', reqHeaders);
  clock.advance(CAPTURE_TTL_MS);
  assert.equal(capture.take('https://example.com/again'), null);
});

test('non-array header input is stored as empty lists', () => {
  const capture = createNetworkCapture();
  capture.rememberRequest('https://example.com/a', undefined);
  capture.rememberResponse('https://example.com/a', 200, null);

  assert.deepEqual(capture.take('https://example.com/a'), {
    status: 200,
    requestHeaders: [],
    responseHeaders: [],
  });
});

test('correlates by url and by finalUrl, merging the first non-empty parts', () => {
  const capture = createNetworkCapture();
  capture.rememberRequest('https://example.com/start', [
    { name: 'Referer', value: 'https://example.com/page' },
  ], { tabId: 7, pageUrl: 'https://example.com/page' });
  capture.rememberResponse('https://cdn.example.com/a.zip', 200, respHeaders, {
    tabId: 7,
    pageUrl: 'https://example.com/page',
  });

  const merged = takeForDownload(
    { url: 'https://example.com/start', finalUrl: 'https://cdn.example.com/a.zip' },
    capture
  );
  assert.equal(merged.status, 200);
  assert.deepEqual(merged.requestHeaders, [{ name: 'Referer', value: 'https://example.com/page' }]);
  assert.deepEqual(merged.responseHeaders, respHeaders);
  assert.equal(merged.tabId, 7);
  assert.equal(merged.pageUrl, 'https://example.com/page');

  // Both consumed: a second item for the same URLs gets nothing.
  assert.equal(
    takeForUrls(['https://example.com/start', 'https://cdn.example.com/a.zip'], capture),
    null
  );
});

test('the parent-page context survives a response that only carries a tab id', () => {
  const capture = createNetworkCapture();
  // A request/response pair can be assembled out of order by a worker restart. The first
  // non-empty page wins; a response's tab id alone still travels with the capture.
  capture.rememberResponse('https://example.com/file.zip', 200, respHeaders, { tabId: 9 });
  capture.rememberRequest('https://example.com/file.zip', reqHeaders, {
    tabId: 9,
    pageUrl: 'https://drive.google.com/drive/folders/abc',
  });

  assert.deepEqual(capture.take('https://example.com/file.zip'), {
    status: 200,
    requestHeaders: reqHeaders,
    responseHeaders: respHeaders,
    tabId: 9,
    pageUrl: 'https://drive.google.com/drive/folders/abc',
  });
});

test('finalUrl is tried when the original url was never captured', () => {
  const capture = createNetworkCapture();
  capture.rememberResponse('https://cdn.example.com/final.zip', 206, respHeaders);

  const found = takeForUrls(['https://example.com/redirect', 'https://cdn.example.com/final.zip'], capture);
  assert.equal(found.status, 206);
  assert.deepEqual(found.responseHeaders, respHeaders);
});

test('a redirect hop never stands in for the download response', () => {
  // The yt1s shape: the browser's address answers 302, the redirect target answers 200.
  const capture = createNetworkCapture();
  capture.rememberRequest('https://tunnel.example.com/tunnel?id=abc', [
    { name: 'Referer', value: 'https://yt1s.example.com/' },
  ]);
  capture.rememberResponse('https://tunnel.example.com/tunnel?id=abc', 302, [
    { name: 'Location', value: 'https://worker.example.com/file.mp3' },
  ]);
  capture.rememberResponse('https://worker.example.com/file.mp3', 200, respHeaders);

  const merged = takeForDownload(
    {
      url: 'https://tunnel.example.com/tunnel?id=abc',
      finalUrl: 'https://worker.example.com/file.mp3',
    },
    capture
  );
  assert.equal(merged.status, 200, 'the end of the chain is the response');
  assert.deepEqual(merged.responseHeaders, respHeaders);
  assert.deepEqual(merged.requestHeaders, [{ name: 'Referer', value: 'https://yt1s.example.com/' }]);
});

test('a chain with only a redirect captured reads as no response at all', () => {
  const capture = createNetworkCapture();
  capture.rememberResponse('https://tunnel.example.com/tunnel?id=abc', 302, [
    { name: 'Location', value: 'https://worker.example.com/file.mp3' },
  ]);

  const merged = takeForUrls(['https://tunnel.example.com/tunnel?id=abc'], capture);
  assert.equal(merged.status, 0, 'a hop is not an answer; the decision falls back to the item');
  assert.deepEqual(merged.responseHeaders, []);
});

test('correlation returns null when neither url was captured or the item is invalid', () => {
  const capture = createNetworkCapture();
  assert.equal(takeForUrls(['https://example.com/a', 'https://example.com/b'], capture), null);
  assert.equal(takeForDownload(null, capture), null);
  // url === finalUrl is not looked up twice (the first take already consumed it).
  capture.rememberResponse('https://example.com/same', 200, respHeaders);
  assert.equal(
    takeForDownload({ url: 'https://example.com/same', finalUrl: 'https://example.com/same' }, capture).status,
    200
  );
});

test('installNetworkCapture only observes: no blocking flags are ever passed', () => {
  const capture = createNetworkCapture();
  const listeners = { before: [], headers: [] };
  const fakeChrome = {
    webRequest: {
      onBeforeSendHeaders: { addListener: (fn, filter, extra) => listeners.before.push({ fn, filter, extra }) },
      onHeadersReceived: { addListener: (fn, filter, extra) => listeners.headers.push({ fn, filter, extra }) },
    },
  };

  assert.equal(installNetworkCapture(fakeChrome, capture), true);
  assert.equal(listeners.before.length, 1);
  assert.equal(listeners.headers.length, 1);

  for (const registration of [...listeners.before, ...listeners.headers]) {
    assert.deepEqual(registration.filter, { urls: ['http://*/*', 'https://*/*'] });
    assert.equal(registration.extra.includes('blocking'), false);
    assert.equal(registration.extra.includes('webRequestBlocking'), false);
  }
  assert.deepEqual(listeners.before[0].extra, ['requestHeaders', 'extraHeaders']);
  assert.deepEqual(listeners.headers[0].extra, ['responseHeaders']);

  // The listeners feed the store the same way the real events do.
  listeners.before[0].fn({
    url: 'https://example.com/observed.zip',
    requestHeaders: reqHeaders,
    tabId: 12,
    documentUrl: 'https://example.com/page',
  });
  listeners.headers[0].fn({
    url: 'https://example.com/observed.zip',
    statusCode: 200,
    responseHeaders: respHeaders,
    tabId: 12,
  });
  assert.deepEqual(capture.take('https://example.com/observed.zip'), {
    status: 200,
    requestHeaders: reqHeaders,
    responseHeaders: respHeaders,
    tabId: 12,
    pageUrl: 'https://example.com/page',
  });
});

test('installNetworkCapture is a no-op when webRequest is unavailable', () => {
  assert.equal(installNetworkCapture({}, createNetworkCapture()), false);
  assert.equal(installNetworkCapture(null, createNetworkCapture()), false);
});

test('peek preserves entries and onResponseObserved correlates request and response headers', () => {
  const capture = createNetworkCapture();
  const observed = [];
  const listeners = { before: [], headers: [] };
  const fakeChrome = {
    webRequest: {
      onBeforeSendHeaders: { addListener: (fn) => listeners.before.push(fn) },
      onHeadersReceived: { addListener: (fn) => listeners.headers.push(fn) },
    },
  };

  assert.equal(
    installNetworkCapture(fakeChrome, capture, {
      onResponseObserved: (event) => observed.push(event),
    }),
    true
  );

  listeners.before[0]({
    requestId: 'req-42',
    url: 'https://cdn.example.com/stream.mp4',
    requestHeaders: [{ name: 'Referer', value: 'https://example.com/watch' }],
    tabId: 8,
    frameId: 1,
    documentUrl: 'https://example.com/watch',
  });
  listeners.headers[0]({
    requestId: 'req-42',
    url: 'https://cdn.example.com/stream.mp4',
    statusCode: 206,
    type: 'media',
    tabId: 8,
    frameId: 1,
    responseHeaders: [{ name: 'Content-Type', value: 'video/mp4' }],
  });

  assert.equal(observed.length, 1);
  assert.equal(observed[0].tabId, 8);
  assert.equal(observed[0].frameId, 1);
  assert.equal(observed[0].statusCode, 206);
  assert.deepEqual(observed[0].requestHeaders, [
    { name: 'Referer', value: 'https://example.com/watch' },
  ]);
  assert.equal(capture.peek('https://cdn.example.com/stream.mp4').status, 206);
  assert.equal(capture.size, 1);
});

test('installNetworkCapture falls back to details.initiator when documentUrl and originUrl are missing', () => {
  const capture = createNetworkCapture();
  const observed = [];
  const listeners = { before: [], headers: [] };
  const fakeChrome = {
    webRequest: {
      onBeforeSendHeaders: { addListener: (fn) => listeners.before.push(fn) },
      onHeadersReceived: { addListener: (fn) => listeners.headers.push(fn) },
    },
  };

  installNetworkCapture(fakeChrome, capture, {
    onResponseObserved: (event) => observed.push(event),
  });

  // Service Worker / worker fetch: tabId is -1, documentUrl & originUrl absent, initiator present.
  listeners.before[0]({
    requestId: 'sw-1',
    url: 'https://www.makingsoftware.com/sounds/touch-1.m4a',
    initiator: 'https://www.makingsoftware.com',
    requestHeaders: [],
    tabId: -1,
    frameId: -1,
  });
  listeners.headers[0]({
    requestId: 'sw-1',
    url: 'https://www.makingsoftware.com/sounds/touch-1.m4a',
    initiator: 'https://www.makingsoftware.com',
    statusCode: 200,
    type: 'xmlhttprequest',
    tabId: -1,
    frameId: -1,
    responseHeaders: [
      { name: 'Content-Type', value: 'audio/mp4' },
      { name: 'Content-Length', value: '3092' },
    ],
  });

  // Opaque initiator `'null'` must not be stored as pageUrl.
  listeners.headers[0]({
    requestId: 'sw-2',
    url: 'https://www.makingsoftware.com/sounds/touch-2.m4a',
    initiator: 'null',
    statusCode: 200,
    type: 'media',
    tabId: -1,
    frameId: -1,
    responseHeaders: [{ name: 'Content-Type', value: 'audio/mp4' }],
  });

  assert.equal(observed.length, 2);
  assert.equal(observed[0].tabId, -1);
  assert.equal(observed[0].pageUrl, 'https://www.makingsoftware.com');
  assert.equal(observed[1].pageUrl, '');
});

test('serializeRequestBody encodes urlencoded, multipart formData, and raw bytes', () => {
  const urlencoded = serializeRequestBody(
    { formData: { file: ['report 1.zip'], token: ['a+b'] } },
    [{ name: 'Content-Type', value: 'application/x-www-form-urlencoded' }]
  );
  assert.deepEqual(urlencoded, {
    postData: 'file=report+1.zip&token=a%2Bb',
    postContentType: 'application/x-www-form-urlencoded',
  });

  const multipart = serializeRequestBody(
    { formData: { id: ['42'] } },
    [{ name: 'Content-Type', value: 'multipart/form-data; boundary=----TestBoundary' }]
  );
  assert.deepEqual(multipart, {
    postData: '------TestBoundary\r\nContent-Disposition: form-data; name="id"\r\n\r\n42\r\n------TestBoundary--\r\n',
    postContentType: 'multipart/form-data; boundary=----TestBoundary',
  });

  const rawBytes = new TextEncoder().encode('{"id":99}');
  const raw = serializeRequestBody(
    { raw: [{ bytes: rawBytes.buffer }] },
    [{ name: 'Content-Type', value: 'application/json' }]
  );
  assert.deepEqual(raw, {
    postData: '{"id":99}',
    postContentType: 'application/json',
  });
});

test('POST -> 302 -> GET promotes postData to priorPostData while POST -> 307 keeps active postData', () => {
  const capture302 = createNetworkCapture();
  const listeners302 = { beforeReq: [], beforeSend: [], headers: [] };
  const fakeChrome302 = {
    webRequest: {
      onBeforeRequest: { addListener: (fn) => listeners302.beforeReq.push(fn) },
      onBeforeSendHeaders: { addListener: (fn) => listeners302.beforeSend.push(fn) },
      onHeadersReceived: { addListener: (fn) => listeners302.headers.push(fn) },
    },
  };
  installNetworkCapture(fakeChrome302, capture302);

  listeners302.beforeReq[0]({
    requestId: 'p1',
    url: 'https://example.com/export',
    method: 'POST',
    requestBody: { formData: { dl: ['1'], fmt: ['zip'] } },
  });
  listeners302.beforeSend[0]({
    requestId: 'p1',
    url: 'https://example.com/export',
    method: 'POST',
    requestHeaders: [{ name: 'Content-Type', value: 'application/x-www-form-urlencoded' }],
  });
  listeners302.headers[0]({
    requestId: 'p1',
    url: 'https://example.com/export',
    statusCode: 302,
    responseHeaders: [{ name: 'Location', value: 'https://cdn.example.com/out.zip' }],
  });
  listeners302.beforeReq[0]({
    requestId: 'p1',
    url: 'https://cdn.example.com/out.zip',
    method: 'GET',
  });
  listeners302.beforeSend[0]({
    requestId: 'p1',
    url: 'https://cdn.example.com/out.zip',
    method: 'GET',
    requestHeaders: [],
  });
  listeners302.headers[0]({
    requestId: 'p1',
    url: 'https://cdn.example.com/out.zip',
    statusCode: 200,
    responseHeaders: respHeaders,
  });

  const taken302 = takeForDownload(
    { url: 'https://example.com/export', finalUrl: 'https://cdn.example.com/out.zip' },
    capture302
  );
  assert.equal(taken302.postData, undefined);
  assert.equal(taken302.priorPostData, 'dl=1&fmt=zip');
  assert.equal(taken302.priorPostContentType, 'application/x-www-form-urlencoded');

  const capture307 = createNetworkCapture();
  const listeners307 = { beforeReq: [], beforeSend: [], headers: [] };
  const fakeChrome307 = {
    webRequest: {
      onBeforeRequest: { addListener: (fn) => listeners307.beforeReq.push(fn) },
      onBeforeSendHeaders: { addListener: (fn) => listeners307.beforeSend.push(fn) },
      onHeadersReceived: { addListener: (fn) => listeners307.headers.push(fn) },
    },
  };
  installNetworkCapture(fakeChrome307, capture307);

  listeners307.beforeReq[0]({
    requestId: 'p2',
    url: 'https://example.com/direct-post',
    method: 'POST',
    requestBody: { formData: { step: ['final'] } },
  });
  listeners307.beforeSend[0]({
    requestId: 'p2',
    url: 'https://example.com/direct-post',
    method: 'POST',
    requestHeaders: [{ name: 'Content-Type', value: 'application/x-www-form-urlencoded' }],
  });
  listeners307.headers[0]({
    requestId: 'p2',
    url: 'https://example.com/direct-post',
    statusCode: 307,
    responseHeaders: [{ name: 'Location', value: 'https://cdn.example.com/direct-post.zip' }],
  });
  listeners307.beforeReq[0]({
    requestId: 'p2',
    url: 'https://cdn.example.com/direct-post.zip',
    method: 'POST',
    requestBody: { formData: { step: ['final'] } },
  });
  listeners307.beforeSend[0]({
    requestId: 'p2',
    url: 'https://cdn.example.com/direct-post.zip',
    method: 'POST',
    requestHeaders: [{ name: 'Content-Type', value: 'application/x-www-form-urlencoded' }],
  });
  listeners307.headers[0]({
    requestId: 'p2',
    url: 'https://cdn.example.com/direct-post.zip',
    statusCode: 200,
    responseHeaders: respHeaders,
  });

  const taken307 = takeForDownload(
    { url: 'https://example.com/direct-post', finalUrl: 'https://cdn.example.com/direct-post.zip' },
    capture307
  );
  assert.equal(taken307.postData, 'step=final');
  assert.equal(taken307.postContentType, 'application/x-www-form-urlencoded');
});
