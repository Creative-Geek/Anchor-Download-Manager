import test from 'node:test';
import assert from 'node:assert/strict';
import {
  ASF_MAX_AD_SIZE_BYTES,
  DEFAULT_MEDIA_MIN_SIZE_BY_EXT,
  MIN_PARTIAL_CHUNK_LENGTH_BYTES,
  classifyMediaResponse,
  createMediaCaptureStore,
  formatDurationShort,
  formatMediaBadge,
  isHlsManifestUrlOrMime,
  normalizeMediaKeyUrl,
  parseM3u8,
  parseTotalSizeFromHeaders,
  parseTsSegmentUrl,
  sanitizeMediaTitle,
  toPublicMediaItem,
} from '../src/mediaCapture.js';
import { createAddDownloadMessage } from '../src/messaging.js';

test('parseTotalSizeFromHeaders prefers Content-Range total on 206 partial responses', () => {
  const total = parseTotalSizeFromHeaders(206, [
    { name: 'Content-Type', value: 'video/mp4' },
    { name: 'Content-Length', value: '1048576' },
    { name: 'Content-Range', value: 'bytes 0-1048575/45088768' },
  ]);
  assert.equal(total, 45088768);
});

test('parseTotalSizeFromHeaders uses Content-Length on 200 OK', () => {
  const total = parseTotalSizeFromHeaders(200, [
    { name: 'Content-Type', value: 'audio/mpeg' },
    { name: 'Content-Length', value: '12582912' },
  ]);
  assert.equal(total, 12582912);
});

test('parseTotalSizeFromHeaders ignores small 206 chunk length without Content-Range', () => {
  const total = parseTotalSizeFromHeaders(206, [
    { name: 'Content-Type', value: 'video/mp4' },
    { name: 'Content-Length', value: '32768' },
  ]);
  assert.equal(total, 0);
});

test('classifyMediaResponse accepts 200/206 progressive video and audio with quality hint', () => {
  const mp4 = classifyMediaResponse({
    url: 'https://cdn.example.com/watch/lecture-1080p.mp4?range=0-1048575',
    statusCode: 206,
    type: 'media',
    requestHeaders: [
      { name: 'Referer', value: 'https://example.com/watch/1' },
      { name: 'Cookie', value: 'token=secret' },
    ],
    responseHeaders: [
      { name: 'Content-Type', value: 'video/mp4' },
      { name: 'Content-Range', value: 'bytes 0-1048575/52428800' },
      { name: 'Content-Length', value: '1048576' },
    ],
  });
  assert.ok(mp4);
  assert.equal(mp4.ext, 'mp4');
  assert.equal(mp4.kind, 'video');
  assert.equal(mp4.size, 52428800);
  assert.equal(mp4.quality, '1080p');
  assert.equal(mp4.keyUrl, 'https://cdn.example.com/watch/lecture-1080p.mp4');
  assert.equal(formatMediaBadge(mp4), 'MP4 · 1080p · 50.0 MB');

  const m4a = classifyMediaResponse({
    url: 'https://audio.example.com/episode-720p-track',
    statusCode: 200,
    type: 'media',
    responseHeaders: [
      { name: 'Content-Type', value: 'audio/mp4' },
      { name: 'Content-Length', value: '8388608' },
    ],
  });
  assert.ok(m4a);
  assert.equal(m4a.ext, 'm4a');
  assert.equal(m4a.kind, 'audio');
  assert.equal(m4a.size, 8388608);
});

test('classifyMediaResponse rejects small MP3s, fragments/manifests, and excluded domains', () => {
  const chime = classifyMediaResponse({
    url: 'https://example.com/sfx/click.mp3',
    statusCode: 200,
    responseHeaders: [
      { name: 'Content-Type', value: 'audio/mpeg' },
      { name: 'Content-Length', value: String(DEFAULT_MEDIA_MIN_SIZE_BY_EXT.mp3 - 1) },
    ],
  });
  assert.equal(chime, null);

  for (const manifestCase of [
    {
      url: 'https://cdn.example.com/live/stream.mpd',
      headers: [{ name: 'Content-Type', value: 'application/dash+xml' }],
    },
    {
      url: 'https://cdn.example.com/live/chunk-004.m4s',
      headers: [{ name: 'Content-Type', value: 'video/iso.segment' }],
    },
    {
      url: 'https://cdn.example.com/api/video.mp4',
      headers: [{ name: 'Content-Type', value: 'application/json' }],
    },
    {
      url: 'https://cdn.example.com/src/app.ts',
      headers: [{ name: 'Content-Type', value: 'application/typescript' }],
    },
  ]) {
    assert.equal(
      classifyMediaResponse({
        url: manifestCase.url,
        statusCode: 200,
        responseHeaders: manifestCase.headers,
      }),
      null,
      `expected null for ${manifestCase.url}`
    );
  }

  const excluded = classifyMediaResponse({
    url: 'https://video.example.com/movie.mp4',
    statusCode: 200,
    responseHeaders: [
      { name: 'Content-Type', value: 'video/mp4' },
      { name: 'Content-Length', value: '2000000' },
    ],
    settings: { enabled: true, excludedDomains: ['example.com'] },
  });
  assert.equal(excluded, null);
});

test('createMediaCaptureStore deduplicates range requests, enforces bound, and scrubs private headers', () => {
  const store = createMediaCaptureStore({ maxPerTab: 2 });

  const first = classifyMediaResponse({
    url: 'https://cdn.example.com/video.mp4?range=0-65535',
    statusCode: 206,
    requestHeaders: [{ name: 'Cookie', value: 'sid=123' }],
    responseHeaders: [
      { name: 'Content-Type', value: 'video/mp4' },
      { name: 'Content-Range', value: 'bytes 0-65535/10485760' },
    ],
  });
  const secondChunk = classifyMediaResponse({
    url: 'https://cdn.example.com/video.mp4?range=65536-131071',
    statusCode: 206,
    requestHeaders: [{ name: 'Cookie', value: 'sid=123' }],
    responseHeaders: [
      { name: 'Content-Type', value: 'video/mp4' },
      { name: 'Content-Range', value: 'bytes 65536-131071/10485760' },
    ],
  });

  const r1 = store.record(5, first, { frameId: 2, pageUrl: 'https://site.example/watch' });
  const r2 = store.record(5, secondChunk, { frameId: 2, pageUrl: 'https://site.example/watch' });

  assert.equal(r1.added, true);
  assert.equal(r2.added, false);
  assert.equal(r2.updated, true);
  assert.equal(store.listForTab(5, 2).length, 1);

  const publicItem = toPublicMediaItem(store.listForTab(5, 2)[0]);
  assert.equal('requestHeaders' in publicItem, false);
  assert.equal('responseHeaders' in publicItem, false);
  assert.equal(publicItem.size, 10485760);

  // Add two more distinct videos -> oldest is evicted under maxPerTab: 2.
  const alt1 = classifyMediaResponse({
    url: 'https://cdn.example.com/alt1.webm',
    statusCode: 200,
    responseHeaders: [
      { name: 'Content-Type', value: 'video/webm' },
      { name: 'Content-Length', value: '2097152' },
    ],
  });
  const alt2 = classifyMediaResponse({
    url: 'https://cdn.example.com/alt2.mp4',
    statusCode: 200,
    responseHeaders: [
      { name: 'Content-Type', value: 'video/mp4' },
      { name: 'Content-Length', value: '3145728' },
    ],
  });
  store.record(5, alt1, { frameId: 0 });
  store.record(5, alt2, { frameId: 2 });

  const list = store.listForTab(5, 2);
  assert.equal(list.length, 2);
  // Prioritizes matching frameId (2) first.
  assert.equal(list[0].url, 'https://cdn.example.com/alt2.mp4');
  assert.equal(list[1].url, 'https://cdn.example.com/alt1.webm');

  assert.equal(normalizeMediaKeyUrl('https://cdn.example.com/v.mp4?bytestart=0&byteend=99#t=10'), 'https://cdn.example.com/v.mp4');

  store.clearTab(5);
  assert.equal(store.listForTab(5).length, 0);
});

test('sanitizeMediaTitle cleans notification counts, illegal Windows characters, and extensions', () => {
  assert.equal(
    sanitizeMediaTitle('(3) Lecture 1: "Intro" / Overview?', 'fallback', 'mp4'),
    'Lecture 1 Intro Overview.mp4'
  );
  assert.equal(
    sanitizeMediaTitle('Already Named.MP4', 'fallback', 'mp4'),
    'Already Named.mp4'
  );
  assert.equal(
    sanitizeMediaTitle('   <>:"/\\|?*   ', 'my-video', 'webm'),
    'my-video.webm'
  );
});

test('classifyMediaResponse captures .m3u8 manifests (even as text/plain) and numbered .ts segments', () => {
  assert.equal(
    isHlsManifestUrlOrMime('https://cdn.example.com/v/master.m3u8?token=1', 'text/plain'),
    true
  );

  const m3u8 = classifyMediaResponse({
    url: 'https://cdn.example.com/v/master.m3u8',
    statusCode: 200,
    responseHeaders: [{ name: 'Content-Type', value: 'text/plain' }],
  });
  assert.ok(m3u8);
  assert.equal(m3u8.streamType, 'hls_manifest');
  assert.equal(m3u8.ext, 'mp4');

  const tsSeg = classifyMediaResponse({
    url: 'https://sprints.ai/gcs-media/videos/1791030133/stream_0/segment-02.ts',
    statusCode: 200,
    responseHeaders: [{ name: 'Content-Type', value: 'video/mp2t' }],
  });
  assert.ok(tsSeg);
  assert.equal(tsSeg.streamType, 'hls_ts');
  assert.equal(tsSeg.url, 'https://sprints.ai/gcs-media/videos/1791030133/stream_0/segment-01.ts');
  assert.equal(formatMediaBadge(tsSeg), 'MP4 · HLS');
});

test('parseM3u8 parses master variants and media segment URLs', () => {
  const master = parseM3u8(
    [
      '#EXTM3U',
      '#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360',
      'stream_1/index.m3u8',
      '#EXT-X-STREAM-INF:BANDWIDTH=2400000,RESOLUTION=1920x1080',
      'stream_0/index.m3u8?sig=abc',
    ].join('\n'),
    'https://sprints.ai/gcs-media/videos/1791030133/master.m3u8'
  );
  assert.equal(master.type, 'master');
  assert.equal(master.variants.length, 2);
  assert.equal(master.variants[0].quality, '1080p');
  assert.equal(
    master.variants[0].url,
    'https://sprints.ai/gcs-media/videos/1791030133/stream_0/index.m3u8?sig=abc'
  );

  const media = parseM3u8(
    [
      '#EXTM3U',
      '#EXT-X-TARGETDURATION:6',
      '#EXTINF:6.0,',
      'segment-01.ts',
      '#EXTINF:6.0,',
      'segment-02.ts',
    ].join('\n'),
    'https://sprints.ai/gcs-media/videos/1791030133/stream_0/index.m3u8'
  );
  assert.equal(media.type, 'media');
  assert.deepEqual(media.segments, [
    'https://sprints.ai/gcs-media/videos/1791030133/stream_0/segment-01.ts',
    'https://sprints.ai/gcs-media/videos/1791030133/stream_0/segment-02.ts',
  ]);
});

test('parseTsSegmentUrl and store group consecutive Sprints segments and keep latest headers', () => {
  const info = parseTsSegmentUrl('https://sprints.ai/gcs-media/videos/1791030133/stream_0/segment-02.ts');
  assert.equal(info.firstSegmentUrl, 'https://sprints.ai/gcs-media/videos/1791030133/stream_0/segment-01.ts');
  assert.equal(info.index, 2);
  assert.equal(info.padWidth, 2);

  const store = createMediaCaptureStore();
  const seg1 = classifyMediaResponse({
    url: 'https://sprints.ai/gcs-media/videos/1791030133/stream_0/segment-01.ts',
    statusCode: 200,
    requestHeaders: [{ name: 'cookie', value: 'sprints_session=old' }],
    responseHeaders: [{ name: 'content-type', value: 'video/mp2t' }],
  });
  const seg2 = classifyMediaResponse({
    url: 'https://sprints.ai/gcs-media/videos/1791030133/stream_0/segment-02.ts',
    statusCode: 200,
    requestHeaders: [{ name: 'cookie', value: 'sprints_session=rotated' }],
    responseHeaders: [{ name: 'content-type', value: 'video/mp2t' }],
  });

  const r1 = store.record(7, seg1, { frameId: 0, pageUrl: 'https://sprints.ai/journeys/x' });
  const r2 = store.record(7, seg2, { frameId: 0, pageUrl: 'https://sprints.ai/journeys/x' });
  assert.equal(r1.added, true);
  assert.equal(r2.added, false);
  assert.equal(store.listForTab(7).length, 1);
  assert.equal(
    store.listForTab(7)[0].requestHeaders[0].value,
    'sprints_session=rotated'
  );
});

test('createAddDownloadMessage preserves segment_urls when present', () => {
  const msg = createAddDownloadMessage(
    'vid-1',
    {
      url: 'https://cdn.example.com/master.m3u8',
      filename: 'Lesson.mp4',
      segmentUrls: [
        'https://cdn.example.com/segment-01.ts',
        'https://cdn.example.com/segment-02.ts',
      ],
    },
    'a=1',
    {},
    'video_pill'
  );
  assert.deepEqual(msg.segment_urls, [
    'https://cdn.example.com/segment-01.ts',
    'https://cdn.example.com/segment-02.ts',
  ]);
});

test('parseM3u8 handles portrait, square, non-standard, bandwidth-only, and multi-bitrate tiers plus duration badge', () => {
  const portraitAndWeird = parseM3u8(
    [
      '#EXTM3U',
      '#EXT-X-STREAM-INF:BANDWIDTH=3000000,RESOLUTION=1080x1920',
      'portrait.m3u8',
      '#EXT-X-STREAM-INF:BANDWIDTH=1500000,RESOLUTION=1080x1080',
      'square.m3u8',
      '#EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=1000x560',
      'weird.m3u8',
      '#EXT-X-STREAM-INF:BANDWIDTH=640000',
      'bw_only.m3u8',
    ].join('\n'),
    'https://cdn.example.com/master.m3u8'
  );
  assert.equal(portraitAndWeird.type, 'master');
  assert.deepEqual(
    portraitAndWeird.variants.map((v) => v.quality),
    ['1080p', '1080x1080', '1000x560', '640 kbps']
  );

  const dupBitrates = parseM3u8(
    [
      '#EXTM3U',
      '#EXT-X-STREAM-INF:BANDWIDTH=5474000,RESOLUTION=1920x1080',
      'hd_high.m3u8',
      '#EXT-X-STREAM-INF:BANDWIDTH=5474000,RESOLUTION=1920x1080',
      'hd_high_cdn2.m3u8',
      '#EXT-X-STREAM-INF:BANDWIDTH=2800000,RESOLUTION=1920x1080',
      'hd_low.m3u8',
    ].join('\n'),
    'https://cdn.example.com/master2.m3u8'
  );
  assert.equal(dupBitrates.variants.length, 2);
  assert.deepEqual(
    dupBitrates.variants.map((v) => v.quality),
    ['1080p · 5474 kbps', '1080p · 2800 kbps']
  );

  const media = parseM3u8(
    [
      '#EXTM3U',
      '#EXT-X-MAP:URI="init.mp4"',
      '#EXTINF:6.006,',
      'seg-01.ts',
      '#EXTINF:267.0,',
      'seg-02.ts',
      '#EXT-X-ENDLIST',
    ].join('\n'),
    'https://cdn.example.com/index.m3u8'
  );
  assert.equal(media.durationSecs, 273);
  assert.deepEqual(media.segmentDurations, [0, 6.006, 267.0]);
  assert.equal(formatDurationShort(273), '4m 33s');
  assert.equal(
    formatMediaBadge({
      ext: 'mp4',
      quality: '1080p',
      size: 0,
      durationSecs: 273,
      streamType: 'hls',
    }),
    'MP4 · 1080p · 4m 33s · HLS'
  );

  const msg = createAddDownloadMessage(
    'vid-dur-1',
    {
      url: 'https://cdn.example.com/index.m3u8',
      filename: 'Lesson.mp4',
      segmentUrls: media.segments,
      segmentDurations: media.segmentDurations,
    },
    '',
    {},
    'video_pill'
  );
  assert.deepEqual(msg.segment_durations, [0, 6.006, 267.0]);
});

test('replaceWithVariants orders highest quality first even if a lower tier arrived before master.m3u8', () => {
  const store = createMediaCaptureStore();
  // ABR observes 720p before master.m3u8.
  store.record(
    11,
    {
      url: 'https://cdn.example.com/stream_1/stream_1.m3u8',
      keyUrl: 'https://cdn.example.com/stream_1/stream_1.m3u8',
      ext: 'mp4',
      mime: 'application/vnd.apple.mpegurl',
      size: 0,
      kind: 'video',
      streamType: 'hls',
      durationSecs: 273,
      segmentUrls: ['https://cdn.example.com/stream_1/seg-01.ts'],
      segmentDurations: [273],
      status: 200,
    },
    { frameId: 0, pageUrl: 'https://cdn.example.com/watch' }
  );
  store.record(
    11,
    {
      url: 'https://cdn.example.com/master.m3u8',
      keyUrl: 'https://cdn.example.com/master.m3u8',
      ext: 'mp4',
      mime: 'application/vnd.apple.mpegurl',
      size: 0,
      kind: 'video',
      streamType: 'hls_manifest',
      status: 200,
    },
    { frameId: 0, pageUrl: 'https://cdn.example.com/watch' }
  );

  const ok = store.replaceWithVariants(11, 'https://cdn.example.com/master.m3u8', [
    { url: 'https://cdn.example.com/stream_0/stream_0.m3u8', quality: '1080p', bandwidth: 5474000 },
    { url: 'https://cdn.example.com/stream_1/stream_1.m3u8', quality: '720p', bandwidth: 2800000 },
    { url: 'https://cdn.example.com/stream_2/stream_2.m3u8', quality: '360p', bandwidth: 1125000 },
  ]);
  assert.equal(ok, true);

  const items = store.listForTab(11, 0);
  assert.deepEqual(
    items.map((item) => item.quality),
    ['1080p', '720p', '360p']
  );
  assert.equal(items[1].durationSecs, 273);
  assert.deepEqual(items[1].segmentDurations, [273]);
});

test('signed raw .ts segments preserve exact URLs, sizes, and sort below HLS variants', () => {
  const muxSegUrl =
    'https://chunk-oci-us-ashburn-1-vop1.fastly.mux.com/v1/chunk/abc123/6.ts?skid=default&signature=NmIw==&zone=2';
  assert.equal(parseTsSegmentUrl(muxSegUrl), null);

  const rawTs = classifyMediaResponse({
    url: muxSegUrl,
    statusCode: 200,
    type: 'xmlhttprequest',
    responseHeaders: [
      { name: 'Content-Type', value: 'video/mp2t' },
      { name: 'Content-Length', value: '361329' },
    ],
  });
  assert.ok(rawTs);
  assert.equal(rawTs.url, muxSegUrl);
  assert.equal(rawTs.ext, 'ts');
  assert.equal(rawTs.streamType, 'ts');
  assert.equal(rawTs.size, 361329);
  assert.equal(formatMediaBadge(rawTs), 'TS · 353 KB');

  const store = createMediaCaptureStore({ maxPerTab: 4 });
  // Raw TS segment observed BEFORE master.m3u8 still yields to HLS variants in sort order
  // and survives replaceWithVariants and bounded eviction.
  store.record(3, rawTs, { frameId: 0, pageUrl: 'https://fireship.dev/c/react/getting-started' });
  const master = classifyMediaResponse({
    url: 'https://stream.mux.com/abc123.m3u8',
    statusCode: 200,
    responseHeaders: [{ name: 'Content-Type', value: 'application/vnd.apple.mpegurl' }],
  });
  store.record(3, master, { frameId: 0, pageUrl: 'https://fireship.dev/c/react/getting-started' });

  const parsedMaster = parseM3u8(
    [
      '#EXTM3U',
      '#EXT-X-STREAM-INF:BANDWIDTH=4601000,RESOLUTION=1920x1080',
      '1080.m3u8',
      '#EXT-X-STREAM-INF:BANDWIDTH=1587000,RESOLUTION=960x540',
      '540.m3u8',
      '#EXT-X-STREAM-INF:BANDWIDTH=581000,RESOLUTION=480x270',
      '270.m3u8',
    ].join('\n'),
    'https://stream.mux.com/abc123.m3u8'
  );
  assert.deepEqual(
    parsedMaster.variants.map((v) => v.quality),
    ['1080p', '540p', '270p']
  );

  store.replaceWithVariants(3, 'https://stream.mux.com/abc123.m3u8', parsedMaster.variants);

  // Add another signed TS chunk; bound=4 should keep all 3 variants + newer TS (evicting older TS first).
  const rawTs2 = classifyMediaResponse({
    url: muxSegUrl.replace('/6.ts', '/7.ts'),
    statusCode: 200,
    responseHeaders: [
      { name: 'Content-Type', value: 'video/mp2t' },
      { name: 'Content-Length', value: '2736783' },
    ],
  });
  store.record(3, rawTs2, { frameId: 0, pageUrl: 'https://fireship.dev/c/react/getting-started' });

  const list = store.listForTab(3, 0).map(toPublicMediaItem);
  assert.deepEqual(
    list.map((i) => `${i.ext}:${i.quality || i.size}`),
    ['mp4:1080p', 'mp4:540p', 'mp4:270p', 'ts:2736783']
  );
  assert.equal(list[0].badge, 'MP4 · 1080p · 4601 kbps · HLS');
});

test('classifyMediaResponse suppresses Facebook DASH byte-range chunks while keeping full fbcdn videos', () => {
  // Real Facebook Reels /o1/v/t DASH video-only slice with bytestart/byteend -> suppressed.
  assert.equal(
    classifyMediaResponse({
      url: 'https://video-hbe1-1.xx.fbcdn.net/o1/v/t2/f2/m367/AQMk.mp4?_nc_cat=107&ccb=17-1&bytestart=970&byteend=1277396',
      statusCode: 200,
      type: 'xmlhttprequest',
      responseHeaders: [
        { name: 'Content-Type', value: 'video/mp4' },
        { name: 'Content-Length', value: '1276427' },
      ],
    }),
    null
  );

  // Legacy /v/t byte-range chunk (case-insensitive query key and host) -> suppressed.
  assert.equal(
    classifyMediaResponse({
      url: 'https://Video.XX.FbCdN.Net/v/t42.1790-2/123456.mp4?BYTESTART=0&byteend=65536',
      statusCode: 206,
      type: 'xmlhttprequest',
      responseHeaders: [
        { name: 'Content-Type', value: 'video/mp4' },
        { name: 'Content-Range', value: 'bytes 0-65536/5242880' },
      ],
    }),
    null
  );

  // /hvideo-* M4* segment on .fbcdn.net (via path extension or MIME-resolved ext) -> suppressed.
  assert.equal(
    classifyMediaResponse({
      url: 'https://video.xx.fbcdn.net/hvideo-frc1/v/r/chunk.m4v?oe=1234',
      statusCode: 200,
      responseHeaders: [
        { name: 'Content-Type', value: 'video/mp4' },
        { name: 'Content-Length', value: '512000' },
      ],
    }),
    null
  );
  assert.equal(
    classifyMediaResponse({
      url: 'https://video.xx.fbcdn.net/hvideo-frc1/v/r/audio-track?oe=1234',
      statusCode: 200,
      responseHeaders: [
        { name: 'Content-Type', value: 'audio/mp4' },
        { name: 'Content-Length', value: '512000' },
      ],
    }),
    null
  );

  // Image-typed attachment MP4 on Facebook hosts -> suppressed.
  assert.equal(
    classifyMediaResponse({
      url: 'https://www.facebook.com/media/preview?id=42',
      statusCode: 200,
      type: 'image',
      responseHeaders: [
        { name: 'Content-Type', value: 'video/mp4' },
        { name: 'Content-Disposition', value: 'attachment; filename="preview.mp4"' },
        { name: 'Content-Length', value: '300000' },
      ],
    }),
    null
  );

  // Complete un-ranged .fbcdn.net MP4 (no bytestart) -> allowed.
  const fullFbMp4 = classifyMediaResponse({
    url: 'https://video.fcai19-1.fna.fbcdn.net/o1/v/t2/f2/m483/AQPo.mp4?_nc_cat=109&ccb=17-1&dl=1',
    statusCode: 200,
    type: 'media',
    responseHeaders: [
      { name: 'Content-Type', value: 'video/mp4' },
      { name: 'Content-Length', value: '1079936' },
    ],
  });
  assert.ok(fullFbMp4);
  assert.equal(fullFbMp4.ext, 'mp4');
  assert.equal(fullFbMp4.streamType, 'progressive');
  assert.equal(fullFbMp4.size, 1079936);

  // Non-Facebook progressive MP4 with bytestart is not dropped by the Facebook-specific filter.
  const otherSiteMp4 = classifyMediaResponse({
    url: 'https://cdn.example.com/movie.mp4?bytestart=0&byteend=1048575',
    statusCode: 206,
    responseHeaders: [
      { name: 'Content-Type', value: 'video/mp4' },
      { name: 'Content-Range', value: 'bytes 0-1048575/10485760' },
    ],
  });
  assert.ok(otherSiteMp4);
  assert.equal(otherSiteMp4.keyUrl, 'https://cdn.example.com/movie.mp4');
});

test('classifyMediaResponse enforces MP3/OGG minsize thresholds and ASF ad rules', () => {
  // Small M4A files (like makingsoftware.com audio clips) have no minimum size floor
  // and must be captured at any size.
  for (const size of [2826, 3092, 6994]) {
    const m4a = classifyMediaResponse({
      url: `https://www.makingsoftware.com/audio/clip-${size}.m4a`,
      statusCode: 200,
      type: 'media',
      responseHeaders: [
        { name: 'Content-Type', value: 'audio/mp4' },
        { name: 'Content-Length', value: String(size) },
      ],
    });
    assert.ok(m4a, `expected ${size}-byte M4A to be captured`);
    assert.equal(m4a.ext, 'm4a');
    assert.equal(m4a.kind, 'audio');
    assert.equal(m4a.size, size);
  }

  // Other unlisted audio/video extensions pass below 64 KB.
  for (const [url, mime, bytes, kind] of [
    ['https://example.com/clip.aac', 'audio/aac', 1500, 'audio'],
    ['https://example.com/clip.wav', 'audio/wav', 2048, 'audio'],
    ['https://example.com/clip.mp4', 'video/mp4', 16384, 'video'],
  ]) {
    const item = classifyMediaResponse({
      url,
      statusCode: 200,
      responseHeaders: [
        { name: 'Content-Type', value: mime },
        { name: 'Content-Length', value: String(bytes) },
      ],
    });
    assert.ok(item, `expected small ${url} to pass`);
    assert.equal(item.kind, kind);
    assert.equal(item.size, bytes);
  }

  // MP3 uses 51,200 bytes (50 KB) minimum when size is known; exact boundary and 0 size pass.
  assert.equal(DEFAULT_MEDIA_MIN_SIZE_BY_EXT.mp3, 51_200);
  const mp3AtThreshold = classifyMediaResponse({
    url: 'https://example.com/track.mp3',
    statusCode: 200,
    responseHeaders: [
      { name: 'Content-Type', value: 'audio/mpeg' },
      { name: 'Content-Length', value: String(DEFAULT_MEDIA_MIN_SIZE_BY_EXT.mp3) },
    ],
  });
  assert.equal(mp3AtThreshold?.ext, 'mp3');
  assert.equal(mp3AtThreshold?.size, 51_200);

  const mp3UnknownSize = classifyMediaResponse({
    url: 'https://example.com/stream.mp3',
    statusCode: 200,
    responseHeaders: [{ name: 'Content-Type', value: 'audio/mpeg' }],
  });
  assert.equal(mp3UnknownSize?.ext, 'mp3');
  assert.equal(mp3UnknownSize?.size, 0);

  // OGG uses 102,400 bytes (100 KB) minimum when size is known.
  assert.equal(DEFAULT_MEDIA_MIN_SIZE_BY_EXT.ogg, 102_400);
  assert.equal(
    classifyMediaResponse({
      url: 'https://example.com/sfx.ogg',
      statusCode: 200,
      responseHeaders: [
        { name: 'Content-Type', value: 'audio/ogg' },
        { name: 'Content-Length', value: String(DEFAULT_MEDIA_MIN_SIZE_BY_EXT.ogg - 1) },
      ],
    }),
    null
  );
  const oggAtThreshold = classifyMediaResponse({
    url: 'https://example.com/song.ogg',
    statusCode: 200,
    responseHeaders: [
      { name: 'Content-Type', value: 'audio/ogg' },
      { name: 'Content-Length', value: String(DEFAULT_MEDIA_MIN_SIZE_BY_EXT.ogg) },
    ],
  });
  assert.equal(oggAtThreshold?.ext, 'ogg');

  // ASF suppresses ads when Content-Length <= 102,400 or Server === DCLK-AdSvr.
  assert.equal(ASF_MAX_AD_SIZE_BYTES, 102_400);
  assert.equal(MIN_PARTIAL_CHUNK_LENGTH_BYTES, 65_536);
  assert.equal(
    classifyMediaResponse({
      url: 'https://example.com/ad.asf',
      statusCode: 200,
      responseHeaders: [
        { name: 'Content-Type', value: 'video/x-ms-asf' },
        { name: 'Content-Length', value: String(ASF_MAX_AD_SIZE_BYTES) },
      ],
    }),
    null
  );
  assert.equal(
    classifyMediaResponse({
      url: 'https://example.com/ad-large.asf',
      statusCode: 200,
      responseHeaders: [
        { name: 'Content-Type', value: 'video/x-ms-asf' },
        { name: 'Content-Length', value: '500000' },
        { name: 'Server', value: 'DCLK-AdSvr' },
      ],
    }),
    null
  );
  const validAsf = classifyMediaResponse({
    url: 'https://example.com/video.asf',
    statusCode: 200,
    responseHeaders: [
      { name: 'Content-Type', value: 'video/x-ms-asf' },
      { name: 'Content-Length', value: String(ASF_MAX_AD_SIZE_BYTES + 1) },
    ],
  });
  assert.equal(validAsf?.ext, 'asf');
});

test('classifyMediaResponse and parseTotalSizeFromHeaders accept HTTP 304 Not Modified responses', () => {
  // RFC 304 responses often omit Content-Length and Content-Type on cached audio fetches.
  assert.equal(parseTotalSizeFromHeaders(304, []), 0);
  const cachedBare = classifyMediaResponse({
    url: 'https://www.makingsoftware.com/audio/touch.m4a',
    statusCode: 304,
    type: 'media',
    responseHeaders: [],
  });
  assert.ok(cachedBare, 'expected cached 304 M4A to remain capturable');
  assert.equal(cachedBare.ext, 'm4a');
  assert.equal(cachedBare.kind, 'audio');
  assert.equal(cachedBare.size, 0);
  assert.equal(cachedBare.status, 304);

  // 304 with Content-Length header extracts the known size cleanly.
  const headersWithLength = [
    { name: 'Content-Type', value: 'audio/mp4' },
    { name: 'Content-Length', value: '3092' },
  ];
  assert.equal(parseTotalSizeFromHeaders(304, headersWithLength), 3092);
  const cachedWithLength = classifyMediaResponse({
    url: 'https://www.makingsoftware.com/audio/touch-2.m4a',
    statusCode: 304,
    type: 'xmlhttprequest',
    responseHeaders: headersWithLength,
  });
  assert.equal(cachedWithLength?.size, 3092);
  assert.equal(cachedWithLength?.status, 304);
});
