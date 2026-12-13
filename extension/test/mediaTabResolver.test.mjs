import test from 'node:test';
import assert from 'node:assert/strict';

import { resolveMediaTabId } from '../src/mediaTabResolver.js';

test('resolveMediaTabId returns valid non-negative tabId immediately without querying tabs', async () => {
  let queried = false;
  const resolved = await resolveMediaTabId({
    event: { tabId: 9, pageUrl: 'https://www.makingsoftware.com/chapters/touch-screens' },
    tabPages: new Map(),
    tabs: {
      query() {
        queried = true;
        return [];
      },
    },
  });
  assert.equal(resolved, 9);
  assert.equal(queried, false);
});

test('resolveMediaTabId recovers tabId < 0 by exact non-root Referer URL', async () => {
  const tabPages = new Map([
    [11, 'https://www.makingsoftware.com/'],
    [12, 'https://www.makingsoftware.com/chapters/touch-screens#section-1'],
  ]);
  const tabs = {
    async query(filter) {
      if (filter && filter.active && filter.lastFocusedWindow) {
        return [{ id: 11, url: 'https://www.makingsoftware.com/', active: true }];
      }
      return [
        { id: 11, url: 'https://www.makingsoftware.com/', active: true },
        { id: 12, url: 'https://www.makingsoftware.com/chapters/touch-screens', active: false },
      ];
    },
  };

  const resolved = await resolveMediaTabId({
    event: {
      tabId: -1,
      pageUrl: 'https://www.makingsoftware.com',
      requestHeaders: [
        { name: 'Referer', value: 'https://www.makingsoftware.com/chapters/touch-screens' },
      ],
    },
    tabPages,
    tabs,
  });
  assert.equal(resolved, 12);
});

test('resolveMediaTabId prefers active focused tab when matching by origin (strict-origin Referer / SW initiator)', async () => {
  const tabPages = new Map([
    [21, 'https://www.makingsoftware.com/'],
    [22, 'https://www.makingsoftware.com/chapters/touch-screens'],
  ]);
  const tabs = {
    async query(filter) {
      if (filter && filter.active && filter.lastFocusedWindow) {
        return [{ id: 22, url: 'https://www.makingsoftware.com/chapters/touch-screens', active: true }];
      }
      return [
        { id: 21, url: 'https://www.makingsoftware.com/', active: false },
        { id: 22, url: 'https://www.makingsoftware.com/chapters/touch-screens', active: true },
      ];
    },
  };

  const resolved = await resolveMediaTabId({
    event: {
      tabId: -1,
      pageUrl: 'https://www.makingsoftware.com',
      requestHeaders: [{ name: 'Referer', value: 'https://www.makingsoftware.com/' }],
    },
    tabPages,
    tabs,
  });
  assert.equal(resolved, 22);
});

test('resolveMediaTabId matches same-origin tabPages when tabs API omits URLs', async () => {
  const tabPages = new Map([
    [31, 'https://other.example/'],
    [32, 'https://www.makingsoftware.com/chapters/touch-screens'],
  ]);
  const tabs = {
    async query() {
      return [];
    },
  };

  const resolved = await resolveMediaTabId({
    event: {
      tabId: -1,
      pageUrl: 'https://www.makingsoftware.com',
      requestHeaders: [],
    },
    tabPages,
    tabs,
  });
  assert.equal(resolved, 32);
});

test('resolveMediaTabId falls back to active focused web tab and skips chrome/devtools URLs', async () => {
  const resolvedWeb = await resolveMediaTabId({
    event: {
      tabId: -1,
      pageUrl: 'https://cdn.unrelated.example',
      requestHeaders: [],
    },
    tabPages: new Map(),
    tabs: {
      async query(filter) {
        if (filter && filter.active && filter.lastFocusedWindow) {
          return [{ id: 41, url: 'https://www.makingsoftware.com/chapters/touch-screens', active: true }];
        }
        return [{ id: 41, url: 'https://www.makingsoftware.com/chapters/touch-screens', active: true }];
      },
    },
  });
  assert.equal(resolvedWeb, 41);

  // Undocked DevTools is lastFocused, while a normal web tab is active in another window.
  const resolvedOverDevTools = await resolveMediaTabId({
    event: { tabId: -1, pageUrl: '', requestHeaders: [] },
    tabPages: new Map(),
    tabs: {
      async query(filter) {
        if (filter && filter.active && filter.lastFocusedWindow) {
          return [{ id: 50, url: 'devtools://devtools/bundled/inspector.html', active: true }];
        }
        return [
          { id: 50, url: 'devtools://devtools/bundled/inspector.html', active: true },
          { id: 51, url: 'https://www.makingsoftware.com/chapters/touch-screens', active: true },
        ];
      },
    },
  });
  assert.equal(resolvedOverDevTools, 51);

  const resolvedNone = await resolveMediaTabId({
    event: { tabId: -1, pageUrl: '', requestHeaders: [] },
    tabPages: new Map(),
    tabs: {
      async query() {
        return [{ id: 60, url: 'chrome://extensions/', active: true }];
      },
    },
  });
  assert.equal(resolvedNone, null);
});
