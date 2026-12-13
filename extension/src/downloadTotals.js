/**
 * The browser's `DownloadItem.totalBytes` can arrive after `onDeterminingFilename`.
 *
 * Chrome reports the value on `downloads.onChanged`; the live sprints trace showed 0 at
 * `onCreated` and 6594 (the real 6.43 KB ZIP) on `onChanged`. This keeps the browser's own
 * updates and lets the handoff wait briefly for one. It is not a Content-Length fallback and not
 * a network probe: the value is the browser download's `totalBytes`, read after Chrome posts it.
 */

export const TOTAL_WAIT_MS = 250;

/**
 * @param {{
 *   timeoutMs?: number,
 *   setTimeoutFn?: (fn: () => void, ms: number) => unknown,
 *   clearTimeoutFn?: (timer: unknown) => void
 * }} [options]
 */
export function createDownloadTotals({
  timeoutMs = TOTAL_WAIT_MS,
  setTimeoutFn = setTimeout,
  clearTimeoutFn = clearTimeout,
} = {}) {
  const known = new Map();
  const waiters = new Map();

  /**
   * Records a browser-reported total. Zero and invalid values are ignored; a waiter for this id
   * resolves immediately with the value.
   *
   * @param {number} id
   * @param {number} total
   */
  function note(id, total) {
    const value = Number(total);
    if (!Number.isFinite(value) || value <= 0) return;
    known.set(id, value);
    const resolve = waiters.get(id);
    if (resolve) {
      waiters.delete(id);
      resolve(value);
    }
  }

  /**
   * Drops the stored total and releases any waiter with 0, for a terminal download state.
   *
   * @param {number} id
   */
  function forget(id) {
    known.delete(id);
    const resolve = waiters.get(id);
    if (resolve) {
      waiters.delete(id);
      resolve(0);
    }
  }

  /**
   * Resolves with the event-time fallback when it is already positive, the browser's latest
   * reported total when one arrived before this call, or the next positive update. A missing
   * update resolves 0 after `timeoutMs`.
   *
   * @param {number} id
   * @param {number} [fallback]
   * @returns {Promise<number>}
   */
  function wait(id, fallback = 0) {
    const exact = Number(fallback);
    if (Number.isFinite(exact) && exact > 0) return Promise.resolve(exact);
    const knownTotal = known.get(id);
    if (Number.isFinite(knownTotal) && knownTotal > 0) return Promise.resolve(knownTotal);
    return new Promise((resolve) => {
      const timer = setTimeoutFn(() => {
        waiters.delete(id);
        resolve(0);
      }, timeoutMs);
      waiters.set(id, (total) => {
        clearTimeoutFn(timer);
        resolve(total);
      });
    });
  }

  return { note, forget, wait };
}
