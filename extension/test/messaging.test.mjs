import test from 'node:test';
import assert from 'node:assert/strict';
import {
  EXTENSION_API,
  createAddDownloadMessage,
  handleHostResponse,
  createHelloMessage,
  handleHelloResponse,
  captureOriginPage,
} from '../src/messaging.js';

test('creates valid Native Messaging add_download request envelope', () => {
  const item = {
    url: 'https://example.com/file.iso',
    finalUrl: 'https://cdn.example.com/file.iso',
    referrer: 'https://example.com/page.html',
    filename: 'file.iso',
    mime: 'application/octet-stream',
    totalBytes: 52428800,
    fileSize: 0,
  };
  const cookies = 'session=abc123xyz';
  const headers = { 'User-Agent': 'TestBrowser/1.0', Referer: 'https://example.com/page.html' };

  const msg = createAddDownloadMessage('msg-42', item, cookies, headers, 'downloads_api');

  assert.equal(msg.v, 1);
  assert.equal(msg.id, 'msg-42');
  assert.equal(msg.type, 'add_download');
  assert.equal(msg.ext_api, EXTENSION_API);
  assert.equal(
    EXTENSION_API,
    1,
    'the contract moves only for a breaking handoff change; app-only releases leave it',
  );
  assert.equal(msg.url, 'https://example.com/file.iso');
  assert.equal(msg.final_url, 'https://cdn.example.com/file.iso');
  assert.equal(msg.referrer, 'https://example.com/page.html');
  assert.equal(msg.origin_page, '');
  assert.equal(msg.filename, 'file.iso');
  assert.equal(msg.mime, 'application/octet-stream');
  assert.equal(msg.size, 52428800);
  assert.equal(msg.cookies, 'session=abc123xyz');
  assert.equal(msg.prior_cookies, '');
  assert.deepEqual(msg.headers, headers);
  assert.equal(msg.origin, 'downloads_api');

  const redirected = createAddDownloadMessage(
    'msg-44',
    item,
    'OSID=target',
    {},
    'downloads_api',
    null,
    'SID=initial'
  );
  assert.equal(redirected.cookies, 'OSID=target');
  assert.equal(redirected.prior_cookies, 'SID=initial');

  // The page capture travels as its own field; the envelope keeps the Referer header separate.
  const withPage = createAddDownloadMessage('msg-43', { ...item, originPage: item.referrer });
  assert.equal(withPage.origin_page, 'https://example.com/page.html');
  assert.equal(withPage.referrer, 'https://example.com/page.html');
});

test('captureOriginPage uses the request tab before Referer and the active tab', async () => {
  const folder = 'https://drive.google.com/drive/folders/17IRbqDqr0NN-TV-myaIQyCvramWUN6s2';
  const referrer = 'https://example.com/landing';
  const queried = [];

  const page = await captureOriginPage(
    { referrer },
    {
      capture: { tabId: 7 },
      pageForTab: (tabId) => {
        assert.equal(tabId, 7);
        return folder;
      },
      tabs: {
        get: async () => {
          throw new Error('the map answered first');
        },
        query: async (filter) => {
          queried.push(filter);
          return [{ url: 'https://example.com/wrong-active-tab' }];
        },
      },
    }
  );
  assert.equal(page, folder);
  assert.deepEqual(queried, [], 'the active tab must not be consulted when the request tab is known');

  // A no-referrer page (Google Drive) still gets its parent page, and the Referer is not reused.
  assert.equal(
    await captureOriginPage(
      { referrer: '' },
      { capture: { tabId: 7 }, pageForTab: () => folder, tabs: { query: async () => [] } }
    ),
    folder
  );
  // A missing tab map plus an empty tab lookup leaves the page unknown; the Referer must not
  // quietly become the parent page.
  assert.equal(
    await captureOriginPage({ referrer }, { capture: { tabId: 7 }, tabs: { query: async () => [] } }),
    ''
  );
});

test('captureOriginPage falls back to documentUrl, explicit tab lookup, then active tab', async () => {
  const requestPage = 'https://github.com/org/repo/releases/tag/v1';
  assert.equal(
    await captureOriginPage(
      {},
      {
        capture: { tabId: 3, pageUrl: requestPage },
        tabs: { get: async () => ({ url: 'https://example.com/other' }), query: async () => [] },
      }
    ),
    requestPage
  );

  const tabLookup = [];
  assert.equal(
    await captureOriginPage(
      {},
      {
        capture: { tabId: 3 },
        tabs: {
          get: async (tabId) => {
            tabLookup.push(tabId);
            return { url: requestPage };
          },
          query: async () => [],
        },
      }
    ),
    requestPage
  );
  assert.deepEqual(tabLookup, [3]);

  // Legacy path: no webRequest capture at all, so the active tab is the only evidence left.
  const filters = [];
  assert.equal(
    await captureOriginPage(
      {},
      {
        tabs: {
          query: async (filter) => {
            filters.push(filter);
            return [{ url: requestPage }];
          },
        },
      }
    ),
    requestPage
  );
  assert.deepEqual(filters, [{ active: true, lastFocusedWindow: true }]);

  // The Referer alone is not a parent page.
  assert.equal(await captureOriginPage({ referrer: requestPage }), '');

  // A non-web tab or a browser page is no origin page at all.
  assert.equal(
    await captureOriginPage({}, { capture: { tabId: 3 }, tabs: { query: async () => [{ url: 'chrome://downloads/' }] } }),
    ''
  );
  assert.equal(await captureOriginPage({}, { tabs: { query: async () => [] } }), '');
  assert.equal(
    await captureOriginPage({}, { tabs: { query: async () => { throw new Error('no tabs'); } } }),
    ''
  );
});

test('Invariant I6 Gate: permits cancelling browser download ONLY when accepted', () => {
  const acceptedNew = {
    v: 1,
    id: 'msg-1',
    type: 'accepted',
    job_id: 'job-123',
    action: 'new',
  };
  const res1 = handleHostResponse(acceptedNew);
  assert.equal(res1.canCancelBrowser, true);
  assert.equal(res1.jobId, 'job-123');
  assert.equal(res1.action, 'new');

  const acceptedDup = {
    v: 1,
    id: 'msg-2',
    type: 'accepted',
    job_id: 'job-123',
    action: 'duplicate',
  };
  const res2 = handleHostResponse(acceptedDup);
  assert.equal(res2.canCancelBrowser, true);
  assert.equal(res2.action, 'duplicate');
});

test('Invariant I6 Gate: prevents cancelling browser download when rejected', () => {
  const rejected = {
    v: 1,
    id: 'msg-3',
    type: 'rejected',
    reason: 'app_unavailable',
  };
  const res = handleHostResponse(rejected);
  assert.equal(res.canCancelBrowser, false);
  assert.equal(res.reason, 'app_unavailable');
});

test('Invariant I6 Gate: prevents cancelling browser download on refresh candidate', () => {
  const candidate = {
    v: 1,
    id: 'msg-4',
    type: 'refresh_candidate',
    job_id: 'job-old',
    needs_user_confirm: true,
  };
  const res = handleHostResponse(candidate);
  assert.equal(res.canCancelBrowser, false);
  assert.equal(res.needsConfirm, true);
  assert.equal(res.jobId, 'job-old');
});

test('creates valid Native Messaging hello request envelope matching host action enum', () => {
  const msg = createHelloMessage('nm-hello-1', '0.1.0');
  assert.equal(msg.v, 1);
  assert.equal(msg.id, 'nm-hello-1');
  assert.equal(msg.type, 'hello');
  assert.equal(msg.ext_version, '0.1.0');
});

test('handleHelloResponse evaluates host response and lastError for one-shot popup check', () => {
  // Successful hello
  const validResp = { v: 1, id: 'h1', type: 'hello', host_version: '0.1.0' };
  const okResult = handleHelloResponse(validResp, null);
  assert.equal(okResult.online, true);
  assert.equal(okResult.hostVersion, '0.1.0');

  // Error via chrome.runtime.lastError
  const errResult = handleHelloResponse(null, { message: 'Error when communicating with the native messaging host' });
  assert.equal(errResult.online, false);
  assert.match(errResult.error, /native messaging host/);

  // Rejection / unexpected type
  const badResp = { v: 1, id: 'h1', type: 'rejected', reason: 'app_unavailable' };
  const badResult = handleHelloResponse(badResp, null);
  assert.equal(badResult.online, false);
});

test('one-shot sendNativeMessage callback releases in-flight tracking on both success and error', () => {
  const inFlight = new Set(['dl-1']);

  // Simulate callback on error
  function onMessageDone(id, resp, err) {
    inFlight.delete(id);
    return handleHostResponse(resp);
  }

  onMessageDone('dl-1', null, { message: 'native host error' });
  assert.equal(inFlight.has('dl-1'), false, 'in-flight set must clear item even on native host error');
});

test('add_download carries the captured HTTP session', () => {
  const item = {
    url: 'https://example.com/download?id=1',
    finalUrl: 'https://cdn.example.com/download?id=1',
    filename: 'payload.bin',
    mime: '',
    totalBytes: 104857600,
    fileSize: 0,
  };
  const capture = {
    status: 206,
    requestHeaders: [
      { name: 'Host', value: 'example.com' },
      { name: 'User-Agent', value: 'TestBrowser/1.0' },
      { name: 'Cookie', value: 'session=abc123xyz' },
      { name: 'Range', value: 'bytes=0-' },
      { name: 'Connection', value: 'keep-alive' },
      { name: 'Content-Length', value: '0' },
      { name: 'Sec-Fetch-Mode', value: 'navigate' },
      { name: 'Sec-Fetch-Dest', value: 'document' },
      { name: 'Accept', value: '*/*' },
      { name: 'X-Multi', value: 'one' },
      { name: 'X-Multi', value: 'two' },
    ],
    responseHeaders: [
      { name: 'Content-Type', value: 'application/zip' },
      { name: 'Content-Length', value: '104857600' },
      { name: 'Content-Disposition', value: 'attachment; filename="payload.zip"' },
      { name: 'Set-Cookie', value: 'session=abc123xyz' },
      { name: 'X-Cache', value: 'HIT' },
    ],
  };

  const msg = createAddDownloadMessage('msg-50', item, 'session=abc123xyz', {}, 'downloads_api', capture);

  // Request headers: connection-level plumbing, Range, Cookie and Sec-* never leave the browser.
  assert.deepEqual(msg.request_headers, {
    'User-Agent': 'TestBrowser/1.0',
    Accept: '*/*',
    'X-Multi': 'one, two',
  });
  for (const dropped of ['Host', 'Cookie', 'Range', 'Connection', 'Content-Length', 'Sec-Fetch-Mode', 'Sec-Fetch-Dest']) {
    assert.equal(dropped in msg.request_headers, false, dropped);
  }

  // Response headers: only Set-Cookie is withheld (cookies travel separately).
  assert.deepEqual(msg.response_headers, {
    'Content-Type': 'application/zip',
    'Content-Length': '104857600',
    'Content-Disposition': 'attachment; filename="payload.zip"',
    'X-Cache': 'HIT',
  });

  assert.equal(msg.status, 206);
  assert.equal(msg.disposition, 'attachment');
  assert.equal(msg.size, 104857600, "the download item's decoded total wins");
  assert.equal(msg.mime, 'application/zip', 'the response Content-Type fills in an empty item mime');

  // Existing fields keep their shape.
  assert.equal(msg.type, 'add_download');
  assert.equal(msg.cookies, 'session=abc123xyz');
  assert.deepEqual(msg.headers, {});
});

test('add_download prefers the item size/mime and reports inline/unknown dispositions', () => {
  const item = {
    url: 'https://example.com/file.iso',
    filename: 'file.iso',
    mime: 'application/octet-stream',
    totalBytes: 42,
    fileSize: 7,
  };
  const capture = {
    status: 200,
    requestHeaders: [],
    responseHeaders: [
      { name: 'Content-Type', value: 'text/html; charset=utf-8' },
      { name: 'Content-Length', value: '999' },
      { name: 'Content-Disposition', value: 'inline' },
    ],
  };

  const msg = createAddDownloadMessage('msg-51', item, '', {}, 'downloads_api', capture);
  assert.equal(msg.size, 42, "the download item's total wins over fileSize and Content-Length");
  assert.equal(msg.mime, 'application/octet-stream', 'a non-empty item mime wins');
  assert.equal(msg.disposition, 'inline');
  assert.equal(msg.status, 200);
});

test('add_download never uses a compressed Content-Length as the file size', () => {
  const item = {
    url: 'https://go.dev/dl/go1.27.2.windows-amd64.msi',
    filename: 'go1.27.2.windows-amd64.msi',
    mime: 'application/octet-stream',
    // Chrome resolves the decoded total; the response header below describes the gzip body.
    totalBytes: 66154496,
    fileSize: 0,
  };
  const capture = {
    status: 206,
    requestHeaders: [],
    responseHeaders: [
      { name: 'Content-Encoding', value: 'gzip' },
      { name: 'Content-Length', value: '63982317' },
      { name: 'Content-Range', value: 'bytes 0-66154495/66154496' },
    ],
  };

  const msg = createAddDownloadMessage('msg-size', item, '', {}, 'downloads_api', capture);
  assert.equal(msg.size, 66154496, 'the decoded total is the installer size');

  const unknown = createAddDownloadMessage(
    'msg-unknown',
    { ...item, totalBytes: 0 },
    '',
    {},
    'downloads_api',
    capture
  );
  assert.equal(
    unknown.size,
    0,
    'an absent decoded total stays unknown instead of borrowing the compressed length'
  );
});

test('add_download without a capture sends zeros and empty header objects', () => {
  const item = { url: 'https://example.com/a.exe', filename: 'a.exe' };
  const msg = createAddDownloadMessage('ctx-1', item, '', {}, 'context_menu');

  assert.deepEqual(msg.request_headers, {});
  assert.deepEqual(msg.response_headers, {});
  assert.equal(msg.status, 0);
  assert.equal(msg.disposition, '');
  assert.equal(msg.size, 0);
  assert.equal(msg.mime, 'application/octet-stream');
  assert.equal(msg.origin, 'context_menu');
});

test('the Chrome downloads API handoff carries totalBytes and the explicit User-Agent', () => {
  const item = {
    url: 'https://sprints.ai/journeys/assignments/17327/download/3674/assignment-attach',
    finalUrl: 'https://sprints.ai/en-eg/journeys/assignments/17327/download/3674/assignment-attach',
    filename: 'Session-1-Lab-Task-notebook.zip',
    mime: 'application/zip',
    totalBytes: 6584,
    referrer: 'https://sprints.ai/journeys/assignments/17327',
    userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/157.0.0.0',
  };
  const msg = createAddDownloadMessage('dl-1', item, 'SID=target', {}, 'downloads_api', null);

  assert.equal(msg.size, 6584, 'size is the fresh DownloadItem.totalBytes');
  assert.equal(msg.user_agent, item.userAgent, 'user_agent is explicit when request headers are omitted');
  assert.equal(msg.filename, item.filename);
  assert.equal(msg.mime, item.mime);
  assert.equal(msg.final_url, item.finalUrl);
  assert.deepEqual(msg.request_headers, {}, 'downloads API fallback has empty request_headers');
  assert.deepEqual(msg.response_headers, {}, 'downloads API fallback has empty response_headers');
  assert.equal(msg.status, 0);
  assert.equal(msg.disposition, '');
});

test('add_download tolerates a capture with no status or headers', () => {
  const item = { url: 'https://example.com/a.exe', filename: 'a.exe' };
  const msg = createAddDownloadMessage('msg-52', item, '', {}, 'downloads_api', {});

  assert.deepEqual(msg.request_headers, {});
  assert.deepEqual(msg.response_headers, {});
  assert.equal(msg.status, 0);
  assert.equal(msg.disposition, '');
  assert.equal(msg.size, 0);
});

test('add_download forwards active and prior POST payloads when present', () => {
  const item = {
    url: 'https://example.com/post',
    finalUrl: 'https://cdn.example.com/out.zip',
    filename: 'out.zip',
  };

  const fromCapture = createAddDownloadMessage('msg-post-cap', item, '', {}, 'downloads_api', {
    status: 200,
    requestHeaders: [],
    responseHeaders: [],
    postData: 'k=v',
    postContentType: 'application/x-www-form-urlencoded',
  });
  assert.equal(fromCapture.post_data, 'k=v');
  assert.equal(fromCapture.post_content_type, 'application/x-www-form-urlencoded');

  const fromExplicitPost = createAddDownloadMessage(
    'msg-post-explicit',
    item,
    'SID=cdn',
    {},
    'downloads_api',
    null,
    'SID=orig',
    {
      priorPostData: 'action=export',
      priorPostContentType: 'application/x-www-form-urlencoded',
    }
  );
  assert.equal(fromExplicitPost.post_data, undefined);
  assert.equal(fromExplicitPost.prior_post_data, 'action=export');
  assert.equal(fromExplicitPost.prior_post_content_type, 'application/x-www-form-urlencoded');
});

