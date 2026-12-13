import { initPopupMediaController } from './src/popupMedia.js';

const enabledToggle = document.getElementById('enabledToggle');
const versionEl = document.getElementById('version');
const api = globalThis.browser ?? globalThis.chrome;

if (versionEl) {
  versionEl.textContent = `v${api.runtime.getManifest().version}`;
}

// Load stored settings
Promise.resolve(api.storage.local.get({ enabled: true })).then((items) => {
  if (enabledToggle) {
    enabledToggle.checked = items.enabled;
  }
});

// Update settings on toggle change
if (enabledToggle) {
  enabledToggle.addEventListener('change', () => {
    api.storage.local.set({ enabled: enabledToggle.checked });
  });
}

initPopupMediaController({ api, doc: document, win: window });
