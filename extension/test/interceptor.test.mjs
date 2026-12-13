import test from 'node:test';
import assert from 'node:assert/strict';
import { shouldInterceptDownload, isExcludedDomain, isAllowlistedExtension } from '../src/interceptor.js';
import { DEFAULT_SETTINGS } from '../src/defaults.js';

// Owner-provided allowlist, verbatim (split-archive R0*/R1* patterns tested separately).
const OWNER_EXTENSIONS = [
  '3gp', '7z', 'aac', 'ace', 'aif', 'apk', 'arj', 'asf', 'avi', 'bin', 'bz2', 'doc', 'docx', 'exe',
  'flac', 'flv', 'gz', 'gzip', 'img', 'iso', 'lzh', 'm4a', 'm4v', 'mkv', 'mov', 'mp3', 'mp4', 'mpa',
  'mpe', 'mpeg', 'mpg', 'msi', 'msu', 'ogg', 'ogv', 'plj', 'pps', 'ppt', 'pth', 'qt', 'ra', 'rar',
  'rm', 'rmvb', 'safetensors', 'sea', 'sit', 'sitx', 'so', 'tar', 'tgz', 'tif', 'tiff', 'wav', 'webm',
  'wma', 'wmv', 'z', 'zip',
];

// Owner-provided never-intercept list, verbatim.
const OWNER_EXCLUDED_DOMAINS = [
  '*.update.microsoft.com', 'download.windowsupdate.com', '*.download.windowsupdate.com',
  'siteseal.thawte.com', 'ecom.cimetz.com', '*.voice2page.com', 'compiles.overleafusercontent.com',
];

const dl = (url, extra = {}) => ({ url, finalUrl: url, filename: '', method: 'GET', fileSize: 0, ...extra });

test('intercepts regular https downloads by default', () => {
  const item = {
    url: 'https://example.com/files/archive.zip',
    finalUrl: 'https://example.com/files/archive.zip',
    referrer: 'https://example.com/',
    filename: 'archive.zip',
    fileSize: 10 * 1024 * 1024,
    mime: 'application/zip',
    method: 'GET',
  };
  const settings = {
    enabled: true,
    minSizeBytes: 1024,
    excludedDomains: ['ignore.com'],
    excludedExtensions: ['pdf'],
    bypassKeyHeld: false,
  };

  const result = shouldInterceptDownload(item, settings);
  assert.equal(result.intercept, true);
});

test('skips when extension is disabled in settings', () => {
  const item = {
    url: 'https://example.com/file.iso',
    fileSize: 1000,
    method: 'GET',
  };
  const settings = { enabled: false };

  const result = shouldInterceptDownload(item, settings);
  assert.equal(result.intercept, false);
  assert.equal(result.reason, 'disabled');
});

test('skips blob and data URLs (cannot re-fetch via engine)', () => {
  const blobItem = { url: 'blob:https://example.com/uuid-123', method: 'GET' };
  const dataItem = { url: 'data:text/plain;base64,SGVsbG8=', method: 'GET' };
  const settings = { enabled: true };

  assert.equal(shouldInterceptDownload(blobItem, settings).intercept, false);
  assert.equal(shouldInterceptDownload(blobItem, settings).reason, 'unsupported_scheme');
  assert.equal(shouldInterceptDownload(dataItem, settings).intercept, false);
});

test('skips POST-based downloads only when the body is unavailable', () => {
  const item = { url: 'https://example.com/export.zip', filename: 'export.zip', method: 'POST' };
  const settings = { enabled: true };

  const withoutBody = shouldInterceptDownload(item, settings);
  assert.equal(withoutBody.intercept, false);
  assert.equal(withoutBody.reason, 'post_body_unavailable');

  const flaggedUnavailable = shouldInterceptDownload(item, settings, { postBodyUnavailable: true });
  assert.equal(flaggedUnavailable.intercept, false);
  assert.equal(flaggedUnavailable.reason, 'post_body_unavailable');

  const withBody = shouldInterceptDownload(item, settings, {
    postData: 'token=abc',
    postContentType: 'application/x-www-form-urlencoded',
  });
  assert.equal(withBody.intercept, true);

  const afterRedirect = shouldInterceptDownload(item, settings, {
    priorPostData: 'token=abc',
    priorPostContentType: 'application/x-www-form-urlencoded',
  });
  assert.equal(afterRedirect.intercept, true);
});

test('skips downloads below minimum file size', () => {
  const item = {
    url: 'https://example.com/tiny.txt',
    fileSize: 500,
    method: 'GET',
  };
  const settings = { enabled: true, minSizeBytes: 1024 };

  const result = shouldInterceptDownload(item, settings);
  assert.equal(result.intercept, false);
  assert.equal(result.reason, 'below_min_size');
});

test('skips excluded domains and file extensions', () => {
  const domainItem = {
    url: 'https://sub.bank.com/statement.pdf',
    filename: 'statement.pdf',
    method: 'GET',
  };
  const extItem = {
    url: 'https://example.com/document.pdf',
    filename: 'document.pdf',
    method: 'GET',
  };
  const settings = {
    enabled: true,
    excludedDomains: ['bank.com'],
    excludedExtensions: ['pdf'],
  };

  assert.equal(shouldInterceptDownload(domainItem, settings).intercept, false);
  assert.equal(shouldInterceptDownload(extItem, settings).intercept, false);
});

test('bypasses when modifier key is held', () => {
  const item = { url: 'https://example.com/file.zip', method: 'GET' };
  const settings = { enabled: true, bypassKeyHeld: true };

  const result = shouldInterceptDownload(item, settings);
  assert.equal(result.intercept, false);
  assert.equal(result.reason, 'bypass_key');
});

test('owner allowlist: every listed extension is intercepted, case-insensitively', () => {
  for (const ext of OWNER_EXTENSIONS) {
    for (const name of [`file.${ext}`, `FILE.${ext.toUpperCase()}`]) {
      const result = shouldInterceptDownload(dl(`https://example.com/dl/${name}`, { filename: name }), DEFAULT_SETTINGS);
      assert.equal(result.intercept, true, `expected ${name} to be intercepted`);
    }
  }
});

test('owner allowlist: representative types intercept', () => {
  for (const name of ['setup.bin', 'setup.exe', 'movie.mkv', 'model.safetensors', 'src.tgz', 'song.flac', 'pack.7z', 'plugin.pth']) {
    assert.equal(shouldInterceptDownload(dl(`https://example.com/${name}`), DEFAULT_SETTINGS).intercept, true, name);
  }
});

test('allowlist rejects browser-handled and junk types', () => {
  for (const ext of ['htm', 'html', 'png', 'svg', 'js', 'json', 'pdf', 'vsix', 'torrent', 'sh', 'txt']) {
    const name = `file.${ext}`;
    const result = shouldInterceptDownload(dl(`https://example.com/${name}`, { filename: name }), DEFAULT_SETTINGS);
    assert.equal(result.intercept, false, `expected ${name} to be rejected`);
    assert.equal(result.reason, 'not_allowlisted');
  }
});

test('allowlist rejects names without an extension', () => {
  for (const name of ['identifier', 'download', 'url']) {
    const result = shouldInterceptDownload(dl(`https://example.com/${name}`, { filename: name }), DEFAULT_SETTINGS);
    assert.equal(result.intercept, false, name);
    assert.equal(result.reason, 'not_allowlisted');
  }
});

test('split-archive parts r00-r99 and r000-r999 are intercepted', () => {
  for (let i = 0; i <= 99; i++) {
    const name = `file.r${String(i).padStart(2, '0')}`;
    assert.equal(isAllowlistedExtension(name.split('.')[1]), true, name);
  }
  for (let i = 0; i <= 999; i++) {
    const name = `file.r${String(i).padStart(3, '0')}`;
    assert.equal(isAllowlistedExtension(name.split('.')[1]), true, name);
  }
});

test('split-archive pattern rejects r, r1, r0000, rx00 and similar', () => {
  for (const ext of ['r', 'r1', 'r0000', 'rx00', 'r0a', 'rar2']) {
    assert.equal(isAllowlistedExtension(ext), false, ext);
  }
});

test('extension matching is case-insensitive for the allowlist', () => {
  assert.equal(shouldInterceptDownload(dl('https://example.com/a', { filename: 'FILE.EXE' }), DEFAULT_SETTINGS).intercept, true);
  assert.equal(shouldInterceptDownload(dl('https://example.com/a', { filename: 'file.EXE' }), DEFAULT_SETTINGS).intercept, true);
  assert.equal(shouldInterceptDownload(dl('https://example.com/a', { filename: 'FILE.HTM' }), DEFAULT_SETTINGS).intercept, false);
});

test('owner excluded domains: exact and subdomain match, case-insensitive', () => {
  const blocked = [
    'https://foo.update.microsoft.com/x.exe',
    'https://update.microsoft.com/x.exe',
    'https://download.windowsupdate.com/d/setup.exe',
    'https://DL.Download.WindowsUpdate.com/d/setup.exe',
    'https://siteseal.thawte.com/file.bin',
    'https://ecom.cimetz.com/a.zip',
    'https://a.voice2page.com/b.zip',
    'https://compiles.overleafusercontent.com/c.zip',
  ];
  for (const url of blocked) {
    const result = shouldInterceptDownload(dl(url), DEFAULT_SETTINGS);
    assert.equal(result.intercept, false, url);
    assert.equal(result.reason, 'excluded_domain', url);
  }
});

test('excluded domains are checked on finalUrl as well as url (redirects)', () => {
  const redirected = dl('https://example.com/go.exe', { finalUrl: 'https://siteseal.thawte.com/file.bin' });
  const result = shouldInterceptDownload(redirected, DEFAULT_SETTINGS);
  assert.equal(result.intercept, false);
  assert.equal(result.reason, 'excluded_domain');
});

test('excluded domain rules do not match look-alike hosts', () => {
  for (const url of ['https://evilupdate.microsoft.com/x.exe', 'https://download.windowsupdate.com.evil.example/x.exe']) {
    assert.equal(shouldInterceptDownload(dl(url), DEFAULT_SETTINGS).intercept, true, url);
  }
});

test('owner excluded domains apply even when stored excludedDomains is empty (legacy installs)', () => {
  const legacy = { enabled: true, minSizeBytes: 0, excludedDomains: [], excludedExtensions: [] };
  const result = shouldInterceptDownload(dl('https://siteseal.thawte.com/file.bin'), legacy);
  assert.equal(result.intercept, false);
  assert.equal(result.reason, 'excluded_domain');
});

test('filename source: suggested filename, URL path, and query parameters (DLMan algorithm)', () => {
  assert.equal(shouldInterceptDownload(dl('https://example.com/get?id=5', { filename: 'setup.exe' }), DEFAULT_SETTINGS).intercept, true);
  assert.equal(shouldInterceptDownload(dl('https://example.com/files/My%20Setup.EXE'), DEFAULT_SETTINGS).intercept, true);
  // DLMan matching: query parameters with allowlisted filenames are intercepted
  assert.equal(shouldInterceptDownload(dl('https://example.com/get?file=setup.exe'), DEFAULT_SETTINGS).intercept, true);
  assert.equal(shouldInterceptDownload(dl('https://anchor-test.local:8433/gen?size=50M&filename=test_50mb.bin'), DEFAULT_SETTINGS).intercept, true);
  // Plain web pages are NOT intercepted
  assert.equal(shouldInterceptDownload(dl('https://example.com/getfile.php', { filename: 'page.html' }), DEFAULT_SETTINGS).intercept, false);
});

test('filename with a Windows path keeps only the basename', () => {
  const result = shouldInterceptDownload(dl('https://example.com/a', { filename: 'C:\\Users\\x\\setup.exe' }), DEFAULT_SETTINGS);
  assert.equal(result.intercept, true);
});

test('default settings match the owner decision', () => {
  assert.equal(DEFAULT_SETTINGS.enabled, true);
  assert.equal(DEFAULT_SETTINGS.minSizeBytes, 0);
  assert.deepEqual(DEFAULT_SETTINGS.interceptExtensions, OWNER_EXTENSIONS);
  assert.deepEqual(DEFAULT_SETTINGS.excludedDomains, OWNER_EXCLUDED_DOMAINS);
  assert.equal('excludedExtensions' in DEFAULT_SETTINGS, false);
  for (const ext of ['pdf', 'vsix', 'torrent', 'sh']) {
    assert.equal(DEFAULT_SETTINGS.interceptExtensions.includes(ext), false, ext);
  }
});

test('legacy excludedExtensions set by a user still applies', () => {
  const settings = { enabled: true, excludedExtensions: ['zip'] };
  const result = shouldInterceptDownload(dl('https://example.com/a.zip', { filename: 'a.zip' }), settings);
  assert.equal(result.intercept, false);
  assert.equal(result.reason, 'excluded_extension');
});

test('custom interceptExtensions replaces the default allowlist', () => {
  const settings = { enabled: true, interceptExtensions: ['foo'] };
  assert.equal(shouldInterceptDownload(dl('https://example.com/a.exe', { filename: 'a.exe' }), settings).intercept, false);
  assert.equal(shouldInterceptDownload(dl('https://example.com/a.foo', { filename: 'a.foo' }), settings).intercept, true);
});

test('isExcludedDomain checks owner and user domains (used by context-menu path)', () => {
  assert.equal(isExcludedDomain('https://siteseal.thawte.com/x', DEFAULT_SETTINGS), true);
  assert.equal(isExcludedDomain('https://example.com/a.exe', DEFAULT_SETTINGS), false);
  assert.equal(isExcludedDomain('https://example.com/a.exe', {}), false);
  assert.equal(isExcludedDomain('https://files.bank.com/a.exe', { excludedDomains: ['bank.com'] }), true);
});

test('a MIME type only names a candidate extension; the allowlist still decides', () => {
  // These MIME types map to ZIP/RAR, both allowlisted, so an extensionless URL is still taken.
  const zipStream = dl('https://example.com/download-archive', { mime: 'application/zip' });
  assert.equal(shouldInterceptDownload(zipStream, DEFAULT_SETTINGS).intercept, true);

  // RFC 7903 and legacy RAR MIME types without filename
  const rarVndStream = dl('https://example.com/dynamic-rar', { mime: 'application/vnd.rar' });
  assert.equal(shouldInterceptDownload(rarVndStream, DEFAULT_SETTINGS).intercept, true);

  const rarXStream = dl('https://example.com/dynamic-xrar', { mime: 'application/x-rar' });
  assert.equal(shouldInterceptDownload(rarXStream, DEFAULT_SETTINGS).intercept, true);

  // A URL path that already names an extension is not overridden by the MIME map: check that
  // extension against the allowlist and leave `.php` with the browser.
  const phpServedAsZip = dl('https://example.com/file.php', { filename: 'file.php', mime: 'application/zip' });
  assert.deepEqual(shouldInterceptDownload(phpServedAsZip, DEFAULT_SETTINGS), {
    intercept: false,
    reason: 'not_allowlisted',
  });

  // `application/octet-stream` has no MIME mapping, so it names no extension and cannot
  // authorize a download by itself.
  const binaryStream = dl('https://example.com/dynamic-stream?token=abc', { mime: 'application/octet-stream' });
  assert.deepEqual(shouldInterceptDownload(binaryStream, DEFAULT_SETTINGS), {
    intercept: false,
    reason: 'not_allowlisted',
  });

  // Types whose extension is unlisted are refused on the MIME path too (CRX, SWF, XAP, TORRENT).
  for (const mime of ['application/x-chrome-extension', 'application/x-shockwave-flash', 'application/x-bittorrent']) {
    assert.equal(shouldInterceptDownload(dl('https://example.com/dynamic', { mime }), DEFAULT_SETTINGS).intercept, false, mime);
  }

  // Does NOT intercept html or plaintext
  const htmlDoc = dl('https://example.com/index', { mime: 'text/html' });
  assert.equal(shouldInterceptDownload(htmlDoc, DEFAULT_SETTINGS).intercept, false);
});

test('skips every non-http(s) scheme: file, ftp, chrome-extension', () => {
  // The real-world case: a browser-restored download of a local file (All.dbf on the Desktop).
  const cases = [
    ['file:///C:/Users/Ahmed%20Taha/Desktop/All/All.dbf', 'All.dbf'],
    // Would previously have been intercepted by the .zip URL pattern.
    ['ftp://example.com/file.zip', 'file.zip'],
    ['chrome-extension://abcdefghijklmnop/page.html', 'page.html'],
  ];
  for (const [url, filename] of cases) {
    const result = shouldInterceptDownload(dl(url, { filename }), DEFAULT_SETTINGS);
    assert.equal(result.intercept, false, url);
    assert.equal(result.reason, 'unsupported_scheme', url);
  }
});

test('skips downloads Chrome re-created when the browser started (old startTime)', () => {
  const tenMinutesAgo = new Date(Date.now() - 10 * 60_000).toISOString();

  // Real shape of the incident: a Drive file with a generic MIME, restored at browser start.
  const restored = {
    url: 'https://drive.usercontent.google.com/u/4/uc?export=download&id=abc',
    finalUrl: 'https://drive.usercontent.google.com/u/4/uc?export=download&id=abc',
    filename: 'IMG_3836 - sara ahmed.heic',
    mime: 'application/octet-stream',
    fileSize: 0,
    method: 'GET',
    startTime: tenMinutesAgo,
  };

  const result = shouldInterceptDownload(restored, DEFAULT_SETTINGS);
  assert.equal(result.intercept, false);
  assert.equal(result.reason, 'restored_item');

  // The very same item started just now is not skipped as a restored item; it then fails the
  // allowlist because HEIC is unlisted and `application/octet-stream` names no extension.
  const fresh = { ...restored, startTime: new Date(Date.now() - 1_000).toISOString() };
  const freshResult = shouldInterceptDownload(fresh, DEFAULT_SETTINGS);
  assert.notEqual(freshResult.reason, 'restored_item');
  assert.equal(freshResult.intercept, false);

  // A genuine fresh download whose extension is allowlisted is still intercepted.
  const freshZip = { ...fresh, url: 'https://example.com/a.zip', finalUrl: 'https://example.com/a.zip', filename: 'a.zip', mime: 'application/zip' };
  assert.deepEqual(shouldInterceptDownload(freshZip, DEFAULT_SETTINGS), {
    intercept: true,
    reason: 'filename_ext',
  });

  // Missing or unparseable startTime must never cause a skip.
  assert.equal(shouldInterceptDownload(dl('https://example.com/a.zip'), DEFAULT_SETTINGS).intercept, true);
  assert.equal(
    shouldInterceptDownload(dl('https://example.com/a.zip', { startTime: 'not-a-date' }), DEFAULT_SETTINGS).intercept,
    true
  );
});

test('intercept decisions name the matching rule in reason', () => {
  const byFilename = shouldInterceptDownload(dl('https://example.com/x', { filename: 'setup.exe' }), DEFAULT_SETTINGS);
  assert.deepEqual(byFilename, { intercept: true, reason: 'filename_ext' });

  const byUrl = shouldInterceptDownload(dl('https://example.com/files/a.zip'), DEFAULT_SETTINGS);
  assert.deepEqual(byUrl, { intercept: true, reason: 'url_pattern' });

  const byMime = shouldInterceptDownload(dl('https://example.com/stream?token=1', { mime: 'application/zip' }), DEFAULT_SETTINGS);
  assert.deepEqual(byMime, { intercept: true, reason: 'mime:application/zip' });
});

test('intercepts URLs with base64-encoded path segments containing allowlisted extensions', () => {
  // Exact user-reported URL: base64 decodes to ".../over.the.hill.Build.14102026-OFME.rar"
  const base64RarUrl = 'https://staysharpisbest.xyz/MTc5MjM4OTg1NDpMSFdZVGE3U2xNTnFMblJsMGNrLXV1d0dibE9WQXA1VFlKYUQybXRPREtBOjg0NTIvYmFscGhhMzEvNDJmYTJmZmM3ZjRhZTVkMGNjMzcvb3Zlci50aGUuaGlsbC5CdWlsZC4xNDEwMjAyNi1PRk1FLnJhcg';
  
  // Intercepts by URL alone even before filename or headers are known
  const itemWithoutFilename = dl(base64RarUrl, { filename: '', mime: '' });
  const result = shouldInterceptDownload(itemWithoutFilename, DEFAULT_SETTINGS);
  assert.equal(result.intercept, true);
  assert.equal(result.reason, 'url_pattern');

  // When Chrome determines the filename from Content-Disposition, it also intercepts by filename_ext
  const itemWithDeterminedFilename = dl(base64RarUrl, { filename: 'over.the.hill.Build.14102026-OFME.rar' });
  const resultDetermined = shouldInterceptDownload(itemWithDeterminedFilename, DEFAULT_SETTINGS);
  assert.equal(resultDetermined.intercept, true);
  assert.equal(resultDetermined.reason, 'filename_ext');
});

// --- Network-layer decisions (captured response from src/networkCapture.js) ---
// Decides from the server's status/Content-Type/Content-Disposition.

const header = (name, value) => ({ name, value });
const captured = (status, headers = []) => ({ status, requestHeaders: [], responseHeaders: headers });
const captureOk = (headers = []) => captured(200, headers);

test('Content-Disposition: attachment does not override the extension allowlist', () => {
  // The allowlist decides even when the server marks the response as an attachment.
  const item = dl('https://example.com/download?id=8472', { filename: 'payload.xyz', mime: '' });
  const result = shouldInterceptDownload(
    item,
    DEFAULT_SETTINGS,
    captureOk([header('Content-Disposition', 'Attachment; filename="payload.xyz"')])
  );

  assert.deepEqual(result, { intercept: false, reason: 'not_allowlisted' });

  for (const mime of ['text/html; charset=utf-8', 'image/png']) {
    const forced = shouldInterceptDownload(
      item,
      DEFAULT_SETTINGS,
      captureOk([
        header('Content-Disposition', 'attachment'),
        header('Content-Type', mime),
      ])
    );
    assert.equal(forced.intercept, false, mime);
  }

  // An allowlisted attachment is still taken.
  const allowlisted = shouldInterceptDownload(
    dl('https://example.com/download?id=8472', { filename: 'payload.zip', mime: 'application/zip' }),
    DEFAULT_SETTINGS,
    captureOk([header('Content-Disposition', 'attachment; filename="payload.zip"')])
  );
  assert.deepEqual(allowlisted, { intercept: true, reason: 'filename_ext' });
});

test('a .torrent with a valid attachment header stays with the browser', () => {
  // application/x-bittorrent maps to TORRENT, which is not in the extension allowlist,
  // so Chrome resumes the item.
  const item = dl('https://cs.rin.ru/forum/download/file.php?id=196510', {
    filename: 'BeamNG.drive-Other_s-.torrent',
    mime: 'application/x-bittorrent',
  });
  const capture = captureOk([
    header('Content-Type', 'application/x-bittorrent'),
    header('Content-Disposition', 'attachment; filename="BeamNG.drive-Other_s-.torrent"'),
  ]);

  assert.deepEqual(shouldInterceptDownload(item, DEFAULT_SETTINGS, capture), {
    intercept: false,
    reason: 'not_allowlisted',
  });
});

test('image responses stay with the browser unless the allowlist names them', () => {
  // JPEG/PNG are not on the 53-extension list; attachment does not change that.
  for (const [name, mime] of [
    ['photo.jpg', 'image/jpeg'],
    ['photo.png', 'image/png'],
    ['photo.webp', 'image/webp'],
  ]) {
    const result = shouldInterceptDownload(
      dl('https://example.com/gallery/download', { filename: name, mime }),
      DEFAULT_SETTINGS,
      captureOk([
        header('Content-Type', mime),
        header('Content-Disposition', `attachment; filename="${name}"`),
      ])
    );
    assert.equal(result.intercept, false, name);
    assert.equal(result.reason, 'inline_content', name);
  }

  // TIF/TIFF is the documented exception: it is on the allowlist, so a deliberate TIFF download
  // is taken even though its Content-Type is image/tiff.
  const tiff = shouldInterceptDownload(
    dl('https://example.com/scan.tiff', { filename: 'scan.tiff', mime: 'image/tiff' }),
    DEFAULT_SETTINGS,
    captureOk([header('Content-Type', 'image/tiff')])
  );
  assert.deepEqual(tiff, { intercept: true, reason: 'filename_ext' });
});

test('HTML and images are skipped when the server serves them inline', () => {
  // The URL alone looks like a download; the response says it is a page or a picture.
  for (const mime of ['text/html', 'text/html; charset=utf-8', 'application/xhtml+xml', 'image/png', 'image/jpeg']) {
    const result = shouldInterceptDownload(
      dl('https://example.com/files/report.zip'),
      DEFAULT_SETTINGS,
      captureOk([header('Content-Type', mime)])
    );
    assert.equal(result.intercept, false, mime);
    assert.equal(result.reason, 'inline_content', mime);
  }

  // The observed Content-Type wins over the MIME Chrome derived from the filename.
  const htmlWithBinaryItemMime = shouldInterceptDownload(
    dl('https://example.com/report.bin', { mime: 'application/octet-stream' }),
    DEFAULT_SETTINGS,
    captureOk([header('Content-Type', 'text/html')])
  );
  assert.equal(htmlWithBinaryItemMime.intercept, false);
  assert.equal(htmlWithBinaryItemMime.reason, 'inline_content');
});

test('a Google Photos Motion Photo jpg stays in the browser', () => {
  // Google Photos serves a Motion Photo from video-downloads.googleusercontent.com as a JPEG
  // with an opaque path and a .MP.jpg filename. Because JPG is omitted from the extension
  // allowlist, the completed download stays with Chrome; an attachment header does not change that.
  const url = 'https://video-downloads.googleusercontent.com/' + 'A'.repeat(96) + '?authuser=0';
  const item = dl(url, {
    filename: 'PXL_20261006_104154748.MP.jpg',
    mime: 'image/jpeg',
    fileSize: 5189967,
  });
  const captured = captureOk([
    header('Content-Type', 'image/jpeg'),
    header(
      'Content-Disposition',
      'attachment; filename="PXL_20261006_104154748.MP.jpg"'
    ),
  ]);

  const decision = shouldInterceptDownload(item, DEFAULT_SETTINGS, captured);
  assert.equal(decision.intercept, false);
  assert.equal(decision.reason, 'inline_content');

  // The old pre-allowlist extension fell through to a generic binary MIME and took the file.
  // A missed capture must not resurrect that path: the visible .jpg already names JPG.
  const generic = shouldInterceptDownload(
    { ...item, mime: 'application/octet-stream' },
    DEFAULT_SETTINGS
  );
  assert.equal(generic.intercept, false);
  assert.equal(generic.reason, 'not_allowlisted');
});

test('stream manifests and fragments are never intercepted, even with attachment', () => {
  const cases = [
    ['https://example.com/live.m3u8', 'application/vnd.apple.mpegurl'],
    ['https://example.com/manifest.mpd', 'application/dash+xml'],
    ['https://example.com/stream.f4m', 'application/x-mpegurl'],
    ['https://example.com/chunk.m4s', 'video/mp2t'],
    ['https://example.com/segment.ts', 'video/mp2t'],
    ['https://example.com/segment.ts', 'application/octet-stream'],
    ['https://example.com/no-extension', 'application/x-mpegurl'],
    ['https://example.com/no-extension', 'video/mp2t'],
    ['https://example.com/no-extension', 'audio/mp2t'],
    // A playlist MIME wins even when the URL looks like a normal video.
    ['https://example.com/movie.mp4', 'application/vnd.apple.mpegurl'],
  ];

  for (const [url, contentType] of cases) {
    for (const disposition of [null, 'attachment']) {
      const headers = [header('Content-Type', contentType)];
      if (disposition) headers.push(header('Content-Disposition', disposition));
      const result = shouldInterceptDownload(dl(url), DEFAULT_SETTINGS, captureOk(headers));
      assert.equal(result.intercept, false, `${url} ${contentType} ${disposition || 'inline'}`);
      assert.equal(result.reason, 'stream_manifest', `${url} ${contentType} ${disposition || 'inline'}`);
    }
  }
});

test('stream manifests are skipped without a captured response too', () => {
  // User settings can put these extensions/MIMEs on the allowlist; the never-intercept list wins.
  const settings = {
    enabled: true,
    interceptExtensions: ['ts', 'm3u8', 'mpd', 'f4m', 'm4s'],
  };

  for (const name of ['live.ts', 'live.m3u8', 'live.mpd', 'live.f4m', 'chunk.m4s']) {
    const result = shouldInterceptDownload(dl(`https://example.com/${name}`, { filename: name }), settings);
    assert.equal(result.intercept, false, name);
    assert.equal(result.reason, 'stream_manifest', name);
  }

  // The manifest MIMEs still map to an extension, but the never-intercept list above wins.
  for (const mime of ['video/mp2t', 'audio/mp2t', 'application/x-mpegurl']) {
    const result = shouldInterceptDownload(dl('https://example.com/play', { mime }), settings);
    assert.equal(result.intercept, false, mime);
    assert.equal(result.reason, 'stream_manifest', mime);
  }
});

test('only 200, 206 and 304 responses are intercepted', () => {
  for (const status of [404, 403, 410, 429, 500, 201, 302]) {
    const result = shouldInterceptDownload(
      dl('https://example.com/a.zip'),
      DEFAULT_SETTINGS,
      captured(status, [
        header('Content-Disposition', 'attachment'),
        header('Content-Type', 'application/zip'),
      ])
    );
    assert.equal(result.intercept, false, String(status));
    assert.equal(result.reason, 'status_not_ok', String(status));
  }

  for (const status of [200, 206, 304]) {
    const result = shouldInterceptDownload(
      dl('https://example.com/download?id=5'),
      DEFAULT_SETTINGS,
      captured(status, [header('Content-Type', 'application/zip')])
    );
    assert.deepEqual(result, { intercept: true, reason: 'mime:application/zip' }, String(status));
  }
});

test('captured request headers without a response fall back to the allowlist rules', () => {
  const result = shouldInterceptDownload(
    dl('https://example.com/files/a.zip'),
    DEFAULT_SETTINGS,
    { status: 0, requestHeaders: [header('User-Agent', 'X')], responseHeaders: [] }
  );
  assert.deepEqual(result, { intercept: true, reason: 'url_pattern' });
});

test('a captured 200 response still intercepts allowlisted and binary responses', () => {
  // No attachment, no inline type: the allowlist decides, with the response MIME available.
  const byFilename = shouldInterceptDownload(
    dl('https://example.com/get?id=1', { filename: 'setup.exe' }),
    DEFAULT_SETTINGS,
    captureOk([header('Content-Type', 'application/octet-stream')])
  );
  assert.deepEqual(byFilename, { intercept: true, reason: 'filename_ext' });

  const byMime = shouldInterceptDownload(
    dl('https://example.com/dynamic'),
    DEFAULT_SETTINGS,
    captureOk([header('Content-Type', 'application/zip')])
  );
  assert.deepEqual(byMime, { intercept: true, reason: 'mime:application/zip' });
});

test('existing skips still win over a permissive captured response', () => {
  const attachment = captureOk([header('Content-Disposition', 'attachment')]);
  const disabled = shouldInterceptDownload(dl('https://example.com/a.bin'), { enabled: false }, attachment);
  assert.equal(disabled.reason, 'disabled');

  const excluded = shouldInterceptDownload(
    dl('https://siteseal.thawte.com/file.bin'),
    DEFAULT_SETTINGS,
    attachment
  );
  assert.equal(excluded.reason, 'excluded_domain');

  const post = shouldInterceptDownload(dl('https://example.com/a.bin', { method: 'POST' }), DEFAULT_SETTINGS, attachment);
  assert.equal(post.reason, 'post_body_unavailable');

  const tiny = shouldInterceptDownload(
    dl('https://example.com/a.bin', { fileSize: 10 }),
    { ...DEFAULT_SETTINGS, minSizeBytes: 1024 },
    attachment
  );
  assert.equal(tiny.reason, 'below_min_size');
});

