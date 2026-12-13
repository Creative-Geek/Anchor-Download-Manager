import test from 'node:test';
import assert from 'node:assert/strict';
import { ensureDownloadUiVisible } from '../src/uiOptions.js';

test('keeps Chrome downloads visible instead of hiding the profile UI', () => {
  const calls = [];
  const downloads = {
    setUiOptions(options) {
      calls.push(options);
      return Promise.resolve();
    },
  };

  ensureDownloadUiVisible(downloads);

  assert.deepEqual(calls, [{ enabled: true }]);
});

test('older Chrome uses the shelf fallback to show the UI', () => {
  let enabled = null;
  const downloads = {
    setShelfEnabled(value) {
      enabled = value;
    },
  };

  ensureDownloadUiVisible(downloads);

  assert.equal(enabled, true);
});

test('a missing downloads API is a no-op', () => {
  assert.doesNotThrow(() => ensureDownloadUiVisible(null));
  assert.doesNotThrow(() => ensureDownloadUiVisible(undefined));
});

test('a rejected UI option is swallowed rather than breaking the service worker', async () => {
  const downloads = {
    setUiOptions() {
      return Promise.reject(new Error('another extension hid the UI'));
    },
  };

  assert.doesNotThrow(() => ensureDownloadUiVisible(downloads));
  await Promise.resolve();
});
