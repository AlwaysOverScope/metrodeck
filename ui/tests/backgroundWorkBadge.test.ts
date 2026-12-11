import assert from 'node:assert/strict';
import test from 'node:test';

import { backgroundWorkBadge } from '../src/utils/backgroundWorkBadge.ts';

/**
 * The shallow "something is still running" note shown while a turn works.
 *
 * It exists for the middle state: the agent launches a long shell or a subagent, carries on, and
 * the live activity line goes quiet while that work runs. The interesting cases are the ones
 * where it must say NOTHING, since a status that appears for no reason is worse than silence.
 */

test('outstanding background work is named with its count', () => {
  assert.equal(backgroundWorkBadge({ activeCount: 2 }), '2 background jobs');
  assert.equal(backgroundWorkBadge({ activeCount: 7 }), '7 background jobs');
});

test('one job reads as singular', () => {
  // "1 background jobs" is the kind of thing that makes a UI feel unfinished.
  assert.equal(backgroundWorkBadge({ activeCount: 1 }), '1 background job');
});

test('nothing running says nothing', () => {
  for (const activeCount of [0, -1, null, undefined, Number.NaN]) {
    assert.equal(backgroundWorkBadge({ activeCount }), null, String(activeCount));
  }
});

test('the deep waiting state is not restated in a second shape', () => {
  // There the main label already reads "Waiting on N background jobs…" in full. Two differently
  // shaped mentions of the same thing read as two separate things happening.
  assert.equal(backgroundWorkBadge({ activeCount: 3, awaitingBackground: true }), null);
});

test('it is the deep state that silences it, not the count', () => {
  // Guards against collapsing the two conditions: with work running and NOT awaiting, it shows.
  assert.equal(backgroundWorkBadge({ activeCount: 3, awaitingBackground: false }), '3 background jobs');
});

test('an unusable count is treated as nothing to report', () => {
  // `active_count` is a `usize` from the daemon, so it is always a whole number — this covers the
  // non-finite values a missing or malformed payload can produce, not fractions, which cannot
  // occur and are deliberately not special-cased.
  for (const activeCount of [Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY]) {
    assert.equal(backgroundWorkBadge({ activeCount }), null, String(activeCount));
  }
});
