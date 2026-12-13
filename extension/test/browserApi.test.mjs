import test from 'node:test';
import assert from 'node:assert/strict';

// Chromium exposes a `browser` alias in extension contexts (Chrome 151+), but its origin is
// `chrome-extension://`, not `moz-extension://`. That must not be mistaken for Firefox.
globalThis.browser = {
  runtime: {
    getURL: () => 'chrome-extension://test-extension/',
  },
};
globalThis.chrome = {
  runtime: {
    sendNativeMessage() {},
  },
  downloads: {},
  webRequest: {},
};

const { api, isFirefox } = await import('../src/browserApi.js');

test('a Chromium browser alias is not Firefox', () => {
  assert.equal(isFirefox, false);
  assert.equal(api, globalThis.chrome);
});
