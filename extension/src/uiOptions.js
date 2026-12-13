/**
 * Browser download-UI policy.
 *
 * Lets Chrome show its normal download indicator for downloads Anchor does not intercept, rather
 * than hiding the profile-wide download UI.
 *
 * Anchor's two-phase handoff must let Chrome create a download item while the native host decides.
 * Hiding the download UI would also hide every download Anchor skips, leaving the user with no
 * feedback and inviting repeated clicks, so a skipped download must stay visible.
 *
 * This helper only re-enables the UI. It also repairs the hidden state left by older Anchor
 * versions, where interception being enabled meant `enabled: false`.
 */

export function ensureDownloadUiVisible(downloads = globalThis.chrome?.downloads) {
  if (!downloads) return;

  if (typeof downloads.setUiOptions === 'function') {
    // Chrome applies UiOptions to the whole profile. If another extension has hidden it, this
    // promise rejects; that is not ours to override.
    Promise.resolve(downloads.setUiOptions({ enabled: true })).catch(() => {});
    return;
  }

  // Chrome < 105 fallback. Requires `downloads.shelf`; ignore a missing permission.
  if (typeof downloads.setShelfEnabled === 'function') {
    try {
      downloads.setShelfEnabled(true);
    } catch (_) {}
  }
}
