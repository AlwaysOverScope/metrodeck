import assert from 'node:assert/strict';
import test from 'node:test';

import {
  BACKGROUND_POLL_BASE_MS,
  BACKGROUND_POLL_MAX_MS,
  BACKGROUND_POLL_SETTLE_POLLS,
  backgroundPollIntervalMs,
  nextUnchangedStreak,
  shouldFetchBackgroundNow,
  type BackgroundPollDecision,
} from '../src/utils/backgroundPoll.ts';

/**
 * Pacing for the during-a-turn background poll, whose server side walks tmux panes, `/proc` and
 * the subagent transcripts on every call. The property worth protecting is asymmetry: slow to
 * widen while anything is moving, immediate to snap back when it does.
 */

const READY: BackgroundPollDecision = {
  nowMs: 100_000,
  lastFetchAtMs: 100_000 - BACKGROUND_POLL_BASE_MS,
  inFlight: false,
  unchangedStreak: 0,
};

test('a moving picture is polled at the base cadence', () => {
  assert.equal(backgroundPollIntervalMs(0), BACKGROUND_POLL_BASE_MS);
  assert.equal(backgroundPollIntervalMs(BACKGROUND_POLL_SETTLE_POLLS - 1), BACKGROUND_POLL_BASE_MS);
});

test('one or two identical answers are not enough to widen', () => {
  // Literals rather than offsets from the constant: this is the "slow to widen" half of the
  // asymmetry, and it has to keep meaning that if the settle count is ever retuned.
  assert.equal(backgroundPollIntervalMs(1), BACKGROUND_POLL_BASE_MS);
  assert.equal(backgroundPollIntervalMs(2), BACKGROUND_POLL_BASE_MS);
});

test('it widens only once the answer has held, and never past the cap', () => {
  const settled = backgroundPollIntervalMs(BACKGROUND_POLL_SETTLE_POLLS);
  assert.ok(
    settled > BACKGROUND_POLL_BASE_MS,
    `expected widening after ${BACKGROUND_POLL_SETTLE_POLLS} identical answers, got ${settled}`
  );
  assert.equal(backgroundPollIntervalMs(10_000), BACKGROUND_POLL_MAX_MS);
  // Monotonic: a longer streak must never poll sooner than a shorter one.
  let prev = 0;
  for (let streak = 0; streak <= 30; streak += 1) {
    const ms = backgroundPollIntervalMs(streak);
    assert.ok(ms >= prev, `streak ${streak} went backwards: ${ms} < ${prev}`);
    assert.ok(ms <= BACKGROUND_POLL_MAX_MS, `streak ${streak} exceeded the cap: ${ms}`);
    prev = ms;
  }
});

test('an outstanding fetch blocks the next one', () => {
  // The whole pile-up case: the tick is 5s and a collector walk can take longer than that.
  assert.equal(shouldFetchBackgroundNow({ ...READY, inFlight: true }), false);
  assert.equal(
    shouldFetchBackgroundNow({ ...READY, inFlight: true, lastFetchAtMs: 0 }),
    false,
    'even the first fetch waits for the one in flight'
  );
});

test('the first fetch for a session does not wait out an interval', () => {
  assert.equal(shouldFetchBackgroundNow({ ...READY, lastFetchAtMs: 0 }), true);
});

test('within the interval it holds, at the interval it goes', () => {
  assert.equal(
    shouldFetchBackgroundNow({ ...READY, lastFetchAtMs: READY.nowMs - 1_000 }),
    false,
    '1s after the last fetch is far too soon'
  );
  assert.equal(
    shouldFetchBackgroundNow({ ...READY, lastFetchAtMs: READY.nowMs - BACKGROUND_POLL_BASE_MS }),
    true
  );
});

test('a settled session is actually polled less often', () => {
  // The point of the whole file: at a long streak, a gap that WOULD have fetched no longer does.
  const gap = BACKGROUND_POLL_BASE_MS + 100;
  const at = { ...READY, lastFetchAtMs: READY.nowMs - gap };
  assert.equal(shouldFetchBackgroundNow({ ...at, unchangedStreak: 0 }), true);
  assert.equal(shouldFetchBackgroundNow({ ...at, unchangedStreak: 12 }), false);
});

test('a clock that jumps backwards does not strand the poll', () => {
  // Suspend/resume and NTP steps both do this, and a negative elapsed would otherwise never
  // reach the interval again.
  assert.equal(shouldFetchBackgroundNow({ ...READY, lastFetchAtMs: READY.nowMs + 60_000 }), true);
});

test('an unchanged count lengthens the streak', () => {
  assert.equal(nextUnchangedStreak(0, 2, 2), 1);
  assert.equal(nextUnchangedStreak(7, 0, 0), 8);
});

test('any change resets it immediately', () => {
  // Asymmetric on purpose: widening is earned over several polls, snapping back costs one.
  assert.equal(nextUnchangedStreak(12, 2, 3), 0);
  assert.equal(nextUnchangedStreak(12, 3, 0), 0);
});

test('the first answer is not unchanged from anything', () => {
  assert.equal(nextUnchangedStreak(0, null, 0), 0);
  assert.equal(nextUnchangedStreak(5, null, 2), 0);
});

test('a nonsense streak is treated as no streak rather than breaking the cadence', () => {
  for (const bad of [Number.NaN, Number.POSITIVE_INFINITY, -4]) {
    assert.equal(backgroundPollIntervalMs(bad), BACKGROUND_POLL_BASE_MS, String(bad));
  }
  assert.equal(nextUnchangedStreak(Number.NaN, 1, 1), 1);
});
