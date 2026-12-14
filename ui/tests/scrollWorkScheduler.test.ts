import assert from 'node:assert/strict';
import test from 'node:test';

import {
  SCROLL_SETTLE_MS,
  createScrollWorkScheduler,
  type ScrollWorkTiming,
} from '../src/utils/scrollWorkScheduler.ts';

/**
 * Scrolling a freshly opened session was very laggy, easing off after a while.
 *
 * The handler ran in full per scroll event, and it reads `scrollHeight` (a forced layout) and
 * calls `measureTurnAnchor`, which is a `getBoundingClientRect()` on every one of ~75 turns.
 * Scroll events outpace frames by a wide margin, so that was dozens of forced layouts and
 * thousands of rect reads a second.
 *
 * These pin the two properties that make it cheap: frame work happens at most once per frame, and
 * the expensive measurement happens once after scrolling stops — never during it.
 */

/** A controllable clock and frame loop. */
function harness() {
  let nextHandle = 1;
  const frames = new Map<number, () => void>();
  const timers = new Map<number, { cb: () => void; due: number }>();
  let now = 0;

  const timing: ScrollWorkTiming = {
    requestFrame(cb) {
      const h = nextHandle++;
      frames.set(h, cb);
      return h;
    },
    cancelFrame(h) {
      frames.delete(h);
    },
    setTimer(cb, ms) {
      const h = nextHandle++;
      timers.set(h, { cb, due: now + ms });
      return h;
    },
    clearTimer(h) {
      timers.delete(h);
    },
  };

  return {
    timing,
    /** Run every queued frame callback, as the browser would on the next paint. */
    paint() {
      const due = [...frames.values()];
      frames.clear();
      for (const cb of due) cb();
    },
    advance(ms: number) {
      now += ms;
      for (const [h, t] of [...timers]) {
        if (t.due <= now) {
          timers.delete(h);
          t.cb();
        }
      }
    },
    pendingFrames: () => frames.size,
    pendingTimers: () => timers.size,
  };
}

function scheduler(h: ReturnType<typeof harness>) {
  const calls = { frame: 0, settled: 0 };
  const s = createScrollWorkScheduler({
    onFrame: () => calls.frame++,
    onSettled: () => calls.settled++,
    settleMs: SCROLL_SETTLE_MS,
    timing: h.timing,
  });
  return { s, calls };
}

test('a burst of scroll events does one frame of work, not one per event', () => {
  // THE regression. A continuous scroll fires far more events than frames; each used to force a
  // layout and re-measure every turn.
  const h = harness();
  const { s, calls } = scheduler(h);
  for (let i = 0; i < 50; i++) s.notify();
  assert.equal(calls.frame, 0, 'frame work must not run synchronously on the event');
  h.paint();
  assert.equal(calls.frame, 1);
});

test('the frame work re-arms for the next frame', () => {
  // A coalescer that forgets to re-arm would freeze the viewport state after one frame — the
  // "near bottom" flag would stop updating and the jump-to-latest pill would stick.
  const h = harness();
  const { s, calls } = scheduler(h);
  s.notify();
  h.paint();
  s.notify();
  h.paint();
  assert.equal(calls.frame, 2);
});

test('the expensive measurement does not run while scrolling continues', () => {
  // Each event pushes it back, so a long scroll measures once at the end rather than per tick.
  const h = harness();
  const { s, calls } = scheduler(h);
  for (let i = 0; i < 10; i++) {
    s.notify();
    h.advance(SCROLL_SETTLE_MS - 1);
  }
  assert.equal(calls.settled, 0, 'measured mid-scroll');
  h.advance(SCROLL_SETTLE_MS);
  assert.equal(calls.settled, 1);
});

test('the measurement runs exactly once after scrolling stops', () => {
  const h = harness();
  const { s, calls } = scheduler(h);
  s.notify();
  h.advance(SCROLL_SETTLE_MS * 4);
  assert.equal(calls.settled, 1);
  // And does not fire again on its own.
  h.advance(SCROLL_SETTLE_MS * 4);
  assert.equal(calls.settled, 1);
});

test('flush runs pending work immediately', () => {
  // A session switch changes the DOM under us: deferred work would measure the wrong session, or
  // never run, and the reader would come back to the wrong place in the conversation.
  const h = harness();
  const { s, calls } = scheduler(h);
  s.notify();
  s.flush();
  assert.deepEqual(calls, { frame: 1, settled: 1 });
});

test('flush runs frame work before the measurement', () => {
  // The measurement reads state the frame work maintains; the other order persists a position
  // computed from the previous frame.
  const h = harness();
  const order: string[] = [];
  const s = createScrollWorkScheduler({
    onFrame: () => order.push('frame'),
    onSettled: () => order.push('settled'),
    settleMs: SCROLL_SETTLE_MS,
    timing: h.timing,
  });
  s.notify();
  s.flush();
  assert.deepEqual(order, ['frame', 'settled']);
});

test('flush leaves nothing queued to fire again', () => {
  const h = harness();
  const { s, calls } = scheduler(h);
  s.notify();
  s.flush();
  h.paint();
  h.advance(SCROLL_SETTLE_MS * 4);
  assert.deepEqual(calls, { frame: 1, settled: 1 }, 'flushed work ran twice');
  assert.equal(h.pendingFrames(), 0);
  assert.equal(h.pendingTimers(), 0);
});

test('flush with nothing pending does nothing', () => {
  // Session switches happen without scrolling; flushing then must not persist a stale position.
  const h = harness();
  const { s, calls } = scheduler(h);
  s.flush();
  assert.deepEqual(calls, { frame: 0, settled: 0 });
});

test('cancel drops pending work without running it', () => {
  // Leaving chat entirely: measuring a stream that is going away is wasted work at best.
  const h = harness();
  const { s, calls } = scheduler(h);
  s.notify();
  s.cancel();
  h.paint();
  h.advance(SCROLL_SETTLE_MS * 4);
  assert.deepEqual(calls, { frame: 0, settled: 0 });
});

test('the scheduler is reusable after a cancel', () => {
  const h = harness();
  const { s, calls } = scheduler(h);
  s.notify();
  s.cancel();
  s.notify();
  h.paint();
  h.advance(SCROLL_SETTLE_MS * 2);
  assert.deepEqual(calls, { frame: 1, settled: 1 });
});

test('the settle window is short enough to feel immediate', () => {
  // It delays persisting where you were; past about a quarter second that becomes noticeable if
  // the app closes or the session switches by another route.
  assert.ok(SCROLL_SETTLE_MS <= 250, `${SCROLL_SETTLE_MS}ms is too long to defer saving`);
  assert.ok(SCROLL_SETTLE_MS >= 50, `${SCROLL_SETTLE_MS}ms would still fire mid-scroll`);
});
