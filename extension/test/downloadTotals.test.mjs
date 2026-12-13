import test from 'node:test';
import assert from 'node:assert/strict';

import { createDownloadTotals, TOTAL_WAIT_MS } from '../src/downloadTotals.js';
import { createAddDownloadMessage } from '../src/messaging.js';

function fakeClock() {
  const timers = [];
  return {
    setTimeoutFn(fn, ms) {
      const timer = { fn, ms, cleared: false };
      timers.push(timer);
      return timer;
    },
    clearTimeoutFn(timer) {
      if (timer) timer.cleared = true;
    },
    tick(ms) {
      for (const timer of [...timers]) {
        if (!timer.cleared && timer.ms <= ms) {
          timer.cleared = true;
          timer.fn();
        }
      }
    },
    pending() {
      return timers.filter((timer) => !timer.cleared).length;
    },
  };
}

test('the wait is the documented 250 ms', () => {
  assert.equal(TOTAL_WAIT_MS, 250);
});

test('a total reported before the wait is used immediately', async () => {
  const clock = fakeClock();
  const totals = createDownloadTotals(clock);
  totals.note(646, 6594);

  assert.equal(await totals.wait(646, 0), 6594);
  assert.equal(clock.pending(), 0, 'a known total needs no timeout');
});

test('a total reported after the wait resolves the wait', async () => {
  const clock = fakeClock();
  const totals = createDownloadTotals(clock);
  const pending = totals.wait(646, 0);

  totals.note(646, 6594);

  assert.equal(await pending, 6594);
  assert.equal(clock.pending(), 0, 'the update clears the timeout');
});

test('a missing total resolves 0 at the bound', async () => {
  const clock = fakeClock();
  const totals = createDownloadTotals(clock);
  const pending = totals.wait(646, 0);

  clock.tick(TOTAL_WAIT_MS);

  assert.equal(await pending, 0);
});

test('an event-time total wins without starting a timer', async () => {
  const clock = fakeClock();
  const totals = createDownloadTotals(clock);

  assert.equal(await totals.wait(646, 6594), 6594);
  assert.equal(clock.pending(), 0);
});

test('forget releases a waiter and drops a known total', async () => {
  const clock = fakeClock();
  const totals = createDownloadTotals(clock);
  totals.note(646, 6594);
  const pending = totals.wait(647, 0);

  totals.forget(646);
  totals.forget(647);

  assert.equal(await pending, 0);
  const afterForget = totals.wait(646, 0);
  clock.tick(TOTAL_WAIT_MS);
  assert.equal(await afterForget, 0, 'the known value is gone');
});

test('zero and invalid updates are ignored', async () => {
  const clock = fakeClock();
  const totals = createDownloadTotals(clock);
  const pending = totals.wait(646, 0);

  totals.note(646, 0);
  totals.note(646, Number.NaN);
  clock.tick(TOTAL_WAIT_MS);

  assert.equal(await pending, 0);
});

test('the waited total reaches the Chrome handoff message as size', async () => {
  const clock = fakeClock();
  const totals = createDownloadTotals(clock);
  const pending = totals.wait(646, 0);
  totals.note(646, 6594);
  const size = await pending;

  const msg = createAddDownloadMessage(
    'dl-646',
    {
      url: 'https://sprints.ai/journeys/assignments/17327/download/3674/assignment-attach',
      finalUrl: 'https://sprints.ai/en-eg/journeys/assignments/17327/download/3674/assignment-attach',
      filename: 'Session-1-Lab-Task-notebook.zip',
      mime: 'text/html',
      totalBytes: size,
      referrer: 'https://sprints.ai/journeys/assignments/17327',
      userAgent: 'Mozilla/5.0 Chrome/157',
    },
    'SID=target',
    {},
    'downloads_api',
    null
  );

  assert.equal(msg.size, 6594, 'the browser update becomes the message size');
  assert.equal(msg.filename, 'Session-1-Lab-Task-notebook.zip');
  assert.equal(msg.user_agent, 'Mozilla/5.0 Chrome/157');
  assert.deepEqual(msg.request_headers, {});
  assert.deepEqual(msg.response_headers, {});
});
