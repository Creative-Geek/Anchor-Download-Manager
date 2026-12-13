import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { dirname, join } from 'node:path';

const __filename = fileURLToPath(import.meta.url);
const __dirname = dirname(__filename);

test('manifest conforms to MV3 and least-privilege requirements', () => {
  const manifestPath = join(__dirname, '..', 'manifest.json');
  const manifest = JSON.parse(readFileSync(manifestPath, 'utf8'));

  assert.equal(manifest.manifest_version, 3);
  assert.equal(manifest.name, 'Anchor Integration');
  assert.ok(typeof manifest.version === 'string');

  // Verify pinned key for deterministic extension ID
  assert.ok(typeof manifest.key === 'string' && manifest.key.length > 50, 'key must be pinned');

  // Verify required permissions
  assert.ok(manifest.permissions.includes('downloads'));
  assert.ok(manifest.permissions.includes('nativeMessaging'));
  assert.ok(manifest.permissions.includes('storage'));
  assert.ok(manifest.permissions.includes('contextMenus'));
  assert.ok(manifest.permissions.includes('activeTab'));
  assert.ok(manifest.permissions.includes('cookies'));

  // Read-only network observation (request/response headers). MV3 forbids the blocking variant.
  assert.ok(manifest.permissions.includes('webRequest'));
  assert.equal(manifest.permissions.includes('webRequestBlocking'), false);
  const optionalPermissions = manifest.optional_permissions || [];
  assert.equal(optionalPermissions.includes('webRequestBlocking'), false);

  // Constraint: NO overbroad <all_urls> host_permissions!
  if (manifest.host_permissions) {
    assert.equal(
      manifest.host_permissions.includes('<all_urls>'),
      false,
      'must not request <all_urls>'
    );
  }

  // content.js runs in all frames so embedded video players get the download pill; background.js
  // gates tabPages on `sender.frameId === 0` so subframes never overwrite the parent page URL.
  assert.ok(Array.isArray(manifest.content_scripts) && manifest.content_scripts.length > 0);
  const pageReporter = manifest.content_scripts.find((entry) =>
    Array.isArray(entry.js) && entry.js.includes('content.js')
  );
  assert.ok(pageReporter, 'content.js must be registered as a content script');
  assert.deepEqual(pageReporter.matches, ['http://*/*', 'https://*/*']);
  assert.equal(pageReporter.all_frames, true, 'video pill needs access to iframe players');
  assert.equal(pageReporter.run_at, 'document_start');
});

test('the Firefox manifest uses the Gecko id and a blocking webRequest', () => {
  const manifest = JSON.parse(
    readFileSync(join(__dirname, '..', 'manifest.firefox.json'), 'utf8')
  );

  assert.equal(manifest.manifest_version, 3);
  assert.equal(
    manifest.browser_specific_settings.gecko.id,
    'anchor@anchor-download-manager'
  );
  assert.ok(manifest.browser_specific_settings.gecko.strict_min_version);
  assert.equal(manifest.browser_specific_settings.gecko.data_collection_permissions.required[0], 'none');
  assert.deepEqual(manifest.background.scripts, ['background.js']);
  assert.equal(manifest.background.type, 'module');
  assert.equal(manifest.background.service_worker, undefined);
  assert.ok(manifest.permissions.includes('nativeMessaging'));
  assert.ok(manifest.permissions.includes('webRequest'));
  assert.ok(manifest.permissions.includes('webRequestBlocking'));
  assert.ok(manifest.permissions.includes('tabs'));
  assert.ok(manifest.permissions.includes('storage'));
  assert.ok(manifest.permissions.includes('cookies'));
  assert.ok(manifest.permissions.includes('webNavigation'));
  assert.ok(manifest.permissions.includes('privacy'));
  assert.equal(manifest.permissions.includes('downloads'), false);
  assert.equal(manifest.permissions.includes('downloads.ui'), false);
  assert.ok(Array.isArray(manifest.content_scripts) && manifest.content_scripts.length > 0);
  assert.equal(manifest.content_scripts[0].all_frames, true);
});

test('toolbar and extension-page icons are the Anchor brand mark', () => {
  const manifest = JSON.parse(
    readFileSync(join(__dirname, '..', 'manifest.json'), 'utf8')
  );

  // Chromium only rasterizes raster icons, so every declared icon must be a PNG
  // that actually ships with the unpacked extension.
  for (const key of ['icons', 'action']) {
    const icons = key === 'action' ? manifest.action.default_icon : manifest.icons;
    assert.ok(icons, `${key} icons must be declared`);
    for (const size of ['16', '32', '48', '128']) {
      const relative = icons[size];
      assert.equal(relative, `icons/icon${size}.png`);
      const bytes = readFileSync(join(__dirname, '..', relative));
      assert.deepEqual(
        bytes.subarray(0, 8),
        Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
        `${relative} must be a PNG`
      );
      assert.equal(bytes.readUInt32BE(16), Number(size), `${relative} must be ${size}px wide`);
      assert.equal(bytes.readUInt32BE(20), Number(size), `${relative} must be ${size}px tall`);
    }
  }
});
