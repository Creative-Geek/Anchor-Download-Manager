export const HANDOFF_STORE_KEY = 'recentHandoffs';
export const MAX_IN_FLIGHT_HANDOFFS = 4;
export const DEDUPE_WINDOW_MS = 30_000;

/**
 * Burst protection for handoffs to the native host.
 *
 * - Dedupe: a URL that is still unresolved within the window is not handed off again.
 *   Recent attempts live in an injected session store, so they survive MV3 service-worker
 *   restarts but are cleared when the browser restarts.
 * - Cap: at most `maxInFlight` handoffs are unresolved at once. Above that, the browser
 *   downloads natively. Nothing is cancelled here, so invariant I6 is untouched.
 *
 * @param {object} options
 * @param {{ get(key: string): Promise<any>, set(key: string, value: any): Promise<void> }} options.store
 */
export function createHandoffTracker({
  store,
  now = () => Date.now(),
  maxInFlight = MAX_IN_FLIGHT_HANDOFFS,
  windowMs = DEDUPE_WINDOW_MS,
} = {}) {
  // Reserved synchronously so concurrent callers cannot slip past the cap while awaiting the store.
  let inFlight = 0;
  const active = new Set();

  // Serializes read-modify-write cycles on the store.
  let queue = Promise.resolve();
  function exclusive(task) {
    const run = queue.then(task);
    queue = run.catch(() => {});
    return run;
  }

  async function readRecent(t) {
    const stored = (await store.get(HANDOFF_STORE_KEY)) || {};
    const recent = {};
    for (const [url, ts] of Object.entries(stored)) {
      if (typeof ts === 'number' && t - ts < windowMs) {
        recent[url] = ts;
      }
    }
    return recent;
  }

  return {
    async tryBegin(url) {
      if (inFlight >= maxInFlight) {
        return { handoff: false, reason: 'handoff_cap' };
      }
      inFlight += 1;

      let outcome;
      try {
        outcome = await exclusive(async () => {
          const t = now();
          const recent = await readRecent(t);
          if (url in recent) {
            return { handoff: false, reason: 'duplicate_recent' };
          }
          recent[url] = t;
          await store.set(HANDOFF_STORE_KEY, recent);
          return { handoff: true };
        });
      } catch (err) {
        inFlight -= 1;
        throw err;
      }

      if (outcome.handoff) {
        active.add(url);
      } else {
        inFlight -= 1;
      }
      return outcome;
    },

    async end(url) {
      if (active.delete(url)) {
        inFlight -= 1;
      }
      return exclusive(async () => {
        const recent = await readRecent(now());
        if (url in recent) {
          delete recent[url];
          await store.set(HANDOFF_STORE_KEY, recent);
        }
      });
    },
  };
}
