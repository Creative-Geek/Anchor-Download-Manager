import test from 'node:test';
import assert from 'node:assert/strict';
import { createHandoffTracker, HANDOFF_STORE_KEY } from '../src/handoffTracker.js';

// In-memory stand-in for chrome.storage.session (async get/set, values copied like a real store).
function memoryStore() {
  const data = new Map();
  return {
    data,
    async get(key) {
      return data.has(key) ? structuredClone(data.get(key)) : undefined;
    },
    async set(key, value) {
      data.set(key, structuredClone(value));
    },
  };
}

function fakeClock(start = 1_000_000) {
  let t = start;
  return { now: () => t, advance: (ms) => { t += ms; } };
}

function setup(overrides = {}) {
  const store = memoryStore();
  const clock = fakeClock();
  const tracker = createHandoffTracker({ store, now: clock.now, ...overrides });
  return { store, clock, tracker };
}

test('first attempt for a URL is allowed', async () => {
  const { tracker } = setup();
  assert.deepEqual(await tracker.tryBegin('https://example.com/a.exe'), { handoff: true });
});

test('same URL while still unresolved is a duplicate and is not sent again', async () => {
  const { tracker } = setup();
  await tracker.tryBegin('https://example.com/a.exe');
  const second = await tracker.tryBegin('https://example.com/a.exe');
  assert.equal(second.handoff, false);
  assert.equal(second.reason, 'duplicate_recent');
});

test('same URL is allowed again once the first attempt has resolved', async () => {
  const { tracker } = setup();
  await tracker.tryBegin('https://example.com/a.exe');
  await tracker.end('https://example.com/a.exe');
  assert.equal((await tracker.tryBegin('https://example.com/a.exe')).handoff, true);
});

test('dedupe window is 30 s: duplicate inside it, allowed after it even if unresolved', async () => {
  const { tracker, clock } = setup();
  await tracker.tryBegin('https://example.com/a.exe');
  clock.advance(29_999);
  assert.equal((await tracker.tryBegin('https://example.com/a.exe')).handoff, false);
  clock.advance(2);
  assert.equal((await tracker.tryBegin('https://example.com/a.exe')).handoff, true);
});

test('in-flight cap: 4 concurrent handoffs allowed, the 5th falls back to the browser', async () => {
  const { tracker } = setup();
  for (const n of ['a', 'b', 'c', 'd']) {
    assert.equal((await tracker.tryBegin(`https://example.com/${n}.exe`)).handoff, true, n);
  }
  const fifth = await tracker.tryBegin('https://example.com/e.exe');
  assert.equal(fifth.handoff, false);
  assert.equal(fifth.reason, 'handoff_cap');
});

test('cap slot is released when a handoff ends', async () => {
  const { tracker } = setup();
  for (const n of ['a', 'b', 'c', 'd']) await tracker.tryBegin(`https://example.com/${n}.exe`);
  await tracker.end('https://example.com/b.exe');
  assert.equal((await tracker.tryBegin('https://example.com/e.exe')).handoff, true);
});

test('concurrent attempts cannot exceed the cap', async () => {
  const { tracker } = setup();
  const results = await Promise.all(
    Array.from({ length: 10 }, (_, i) => tracker.tryBegin(`https://example.com/${i}.exe`))
  );
  assert.equal(results.filter((r) => r.handoff).length, 4);
});

test('concurrent attempts for one URL: exactly one wins', async () => {
  const { tracker } = setup();
  const results = await Promise.all(
    Array.from({ length: 3 }, () => tracker.tryBegin('https://example.com/same.exe'))
  );
  assert.equal(results.filter((r) => r.handoff).length, 1);
});

test('pending entries survive a service-worker restart (new tracker, same session store)', async () => {
  const { store, clock } = setup();
  await createHandoffTracker({ store, now: clock.now }).tryBegin('https://example.com/a.exe');
  const afterRestart = createHandoffTracker({ store, now: clock.now });
  assert.equal((await afterRestart.tryBegin('https://example.com/a.exe')).reason, 'duplicate_recent');
});

test('duplicate rejections do not consume a cap slot', async () => {
  const { tracker } = setup();
  await tracker.tryBegin('https://example.com/a.exe');
  await tracker.tryBegin('https://example.com/a.exe');
  for (const n of ['b', 'c', 'd']) {
    assert.equal((await tracker.tryBegin(`https://example.com/${n}.exe`)).handoff, true, n);
  }
  assert.equal((await tracker.tryBegin('https://example.com/e.exe')).reason, 'handoff_cap');
});

test('cap rejections are not recorded in the store', async () => {
  const { tracker, store } = setup();
  for (const n of ['a', 'b', 'c', 'd']) await tracker.tryBegin(`https://example.com/${n}.exe`);
  await tracker.tryBegin('https://example.com/e.exe');
  const recent = await store.get(HANDOFF_STORE_KEY);
  assert.equal('https://example.com/e.exe' in recent, false);
  assert.equal(Object.keys(recent).length, 4);
});

test('end() for an unknown URL does not free a slot or go negative', async () => {
  const { tracker } = setup();
  await tracker.end('https://example.com/never.exe');
  await tracker.end('https://example.com/never.exe');
  for (const n of ['a', 'b', 'c', 'd']) {
    assert.equal((await tracker.tryBegin(`https://example.com/${n}.exe`)).handoff, true, n);
  }
  assert.equal((await tracker.tryBegin('https://example.com/e.exe')).reason, 'handoff_cap');
});

test('expired entries are pruned from the store on the next attempt', async () => {
  const { tracker, store, clock } = setup();
  await tracker.tryBegin('https://example.com/old.exe');
  clock.advance(31_000);
  await tracker.tryBegin('https://example.com/new.exe');
  const recent = await store.get(HANDOFF_STORE_KEY);
  assert.equal('https://example.com/old.exe' in recent, false);
  assert.equal('https://example.com/new.exe' in recent, true);
});
