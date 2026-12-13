import test from 'node:test';
import assert from 'node:assert/strict';
import {
  contentTypeFilename,
  headersToObject,
  mergeCookieStrings,
  REQUEST_HEADER_DROP,
  REQUEST_HEADER_DROP_PREFIXES,
} from '../src/headers.js';

/**
 * The browser's conditional headers describe a cache revalidation, not a download. Drops
 * `If-Range`, `If-Match`, `If-Unmodified-Since` and `If-Modified-Since`. A forwarded `If-None-Match`
 * can turn the first request into a `304`, which the engine reads as an error, so it is dropped
 * with them (ADR-0067).
 */
test('a handoff carries no conditional headers from the browser', () => {
  const captured = [
    { name: 'User-Agent', value: 'TestBrowser/1.0' },
    { name: 'Referer', value: 'https://example.com/page' },
    { name: 'If-Range', value: '"etag-1"' },
    { name: 'If-None-Match', value: '"etag-1"' },
    { name: 'If-Modified-Since', value: 'Wed, 21 Oct 2015 07:28:00 GMT' },
    { name: 'If-Match', value: '"etag-1"' },
    { name: 'If-Unmodified-Since', value: 'Wed, 21 Oct 2015 07:28:00 GMT' },
    { name: 'Range', value: 'bytes=0-' },
    { name: 'Cookie', value: 'session=abc' },
  ];

  const headers = headersToObject(captured, {
    drop: REQUEST_HEADER_DROP,
    dropPrefixes: REQUEST_HEADER_DROP_PREFIXES,
  });

  assert.deepEqual(headers, {
    'User-Agent': 'TestBrowser/1.0',
    Referer: 'https://example.com/page',
  });
});

/**
 * The list is matched case-insensitively, the way Chrome spells headers from a fresh request.
 */
test('conditional headers are dropped whatever their case', () => {
  const headers = headersToObject(
    {
      'if-range': '"etag-1"',
      'IF-NONE-MATCH': 'W/"etag-1"',
      'If-Modified-Since': 'Wed, 21 Oct 2015 07:28:00 GMT',
      Accept: 'application/octet-stream',
    },
    { drop: REQUEST_HEADER_DROP, dropPrefixes: REQUEST_HEADER_DROP_PREFIXES }
  );

  assert.deepEqual(headers, { Accept: 'application/octet-stream' });
});

test('contentTypeFilename extracts quoted and unquoted name parameters', () => {
  assert.equal(contentTypeFilename('video/mp4; name="lesson-01.mp4"'), 'lesson-01.mp4');
  assert.equal(contentTypeFilename('application/octet-stream; name=archive.bin; charset=utf-8'), 'archive.bin');
  assert.equal(contentTypeFilename('text/html; charset=utf-8'), '');
  assert.equal(contentTypeFilename(''), '');
});

test('mergeCookieStrings lets fresh cookies win while preserving fallback keys in order', () => {
  assert.equal(
    mergeCookieStrings('sid=new; token=fresh', 'sid=old; hop1=a', 'hop2=b; token=stale'),
    'hop2=b; token=fresh; sid=new; hop1=a'
  );
  assert.equal(mergeCookieStrings('', 'legacy=1'), 'legacy=1');
  assert.equal(mergeCookieStrings('only=1', ''), 'only=1');
});
