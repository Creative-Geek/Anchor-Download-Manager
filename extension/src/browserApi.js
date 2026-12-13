/**
 * The small bridge between Chromium's callback-first `chrome` namespace and Firefox's
 * promise-first `browser` namespace.
 *
 * Firefox is identified by a Firefox-only marker, never by the presence of `browser`: modern
 * Chromium also exposes a `browser` alias in extension contexts (Chrome 151+), and treating that
 * as Firefox sends Chrome down the blocking-webRequest path, which Chrome refuses. `getBrowserInfo`
 * exists only in Firefox; the extension origin is the fallback.
 */

function detectFirefox() {
  const browser = globalThis.browser;
  if (!browser || !browser.runtime) return false;
  try {
    if (typeof browser.runtime.getBrowserInfo === 'function') return true;
    const origin = browser.runtime.getURL('');
    return typeof origin === 'string' && origin.startsWith('moz-extension://');
  } catch (_) {
    return false;
  }
}

export const isFirefox = detectFirefox();

/** The API namespace for this runtime: Firefox keeps `browser`; Chromium uses `chrome`. */
export const api = isFirefox ? globalThis.browser : globalThis.chrome;

/**
 * Native messaging differs between the two runtimes: Chrome's callback carries the response and
 * `runtime.lastError`; Firefox's `browser.runtime.sendNativeMessage` returns a promise. The
 * callback shape is kept so the callers do not branch.
 */
export function sendNativeMessage(host, message, callback) {
  if (isFirefox) {
    globalThis.browser.runtime
      .sendNativeMessage(host, message)
      .then((response) => callback(response, null))
      .catch((error) => callback(undefined, error));
    return;
  }

  globalThis.chrome.runtime.sendNativeMessage(host, message, (response) => {
    const error = globalThis.chrome.runtime.lastError;
    callback(response, error ? new Error(error.message) : null);
  });
}
