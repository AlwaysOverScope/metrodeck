import assert from 'node:assert/strict';
import test from 'node:test';

import {
  compareSessionStatus,
  resolveSortSessionsByStatus,
  sessionStatusRank,
} from '../src/utils/sessionOrder.ts';

/**
 * Session list ordering.
 *
 * The failure this guards is a row moving as you reach for it: sorting by status means a session
 * jumps the moment it starts working and drops back when it goes idle, so you click the wrong
 * one. Holding still is the default, and these pin both that and the opt-in order.
 */

// ── the default ─────────────────────────────────────────────────────────────

test('nothing stored means the list holds still', () => {
  // An install upgrading into the toggle has no stored value, and the list should not start
  // reshuffling because of an upgrade.
  for (const stored of [undefined, null, '', 0, 'true', {}, []]) {
    assert.equal(resolveSortSessionsByStatus(stored), false, JSON.stringify(stored) ?? 'undefined');
  }
});

test('only a real boolean true turns it on', () => {
  assert.equal(resolveSortSessionsByStatus(true), true);
  assert.equal(resolveSortSessionsByStatus(false), false);
  // A stringified value from an older serialiser must not silently enable it.
  assert.equal(resolveSortSessionsByStatus('true'), false);
  assert.equal(resolveSortSessionsByStatus(1), false);
});

// ── the opt-in order ────────────────────────────────────────────────────────

test('the states wanting attention come before the ones that are busy', () => {
  const order = ['needs_input', 'error', 'working', 'waiting_on_subagents', 'idle'];
  const ranks = order.map(sessionStatusRank);
  assert.deepEqual(
    [...ranks].sort((a, b) => a - b),
    ranks,
    `ranks should already be ascending: ${ranks.join(', ')}`
  );
});

test('needs_input outranks everything, including errors', () => {
  // An error demands attention but nothing is blocked on you; a question is.
  for (const other of ['error', 'working', 'waiting_on_subagents', 'idle', 'provisioning']) {
    assert.ok(compareSessionStatus('needs_input', other) < 0, `needs_input vs ${other}`);
  }
});

test('provisioning sorts with working, and degraded with error', () => {
  // Views pass raw entity statuses as well as the four-value session status, and these pairs
  // mean the same thing to someone scanning the list.
  assert.equal(compareSessionStatus('provisioning', 'working'), 0);
  assert.equal(compareSessionStatus('degraded', 'error'), 0);
});

test('an unknown status sorts last rather than first', () => {
  // The bug if this scored `undefined`: a status added server-side would leap to the top of
  // every list until the UI learned about it.
  for (const known of ['needs_input', 'error', 'working', 'waiting_on_subagents', 'idle']) {
    assert.ok(compareSessionStatus('something-new', known) > 0, `something-new vs ${known}`);
  }
});

test('missing and malformed statuses are tolerated', () => {
  for (const bad of [null, undefined, '', '   ']) {
    assert.equal(sessionStatusRank(bad), sessionStatusRank('nonsense'));
  }
});

test('status matching ignores case and padding', () => {
  assert.equal(compareSessionStatus('  NEEDS_INPUT ', 'needs_input'), 0);
  assert.equal(compareSessionStatus('Working', 'working'), 0);
});

test('equal statuses compare equal, so the caller can apply its own tiebreak', () => {
  // Both lists rely on this: the rail falls through to the slot a session first appeared in, and
  // the Fleet list to machine-then-name. Returning anything non-zero here would override them.
  for (const st of ['needs_input', 'working', 'idle', 'whatever']) {
    assert.equal(compareSessionStatus(st, st), 0, st);
  }
});

test('the comparator is antisymmetric, so sort order cannot depend on input order', () => {
  // Normalised rather than using `Math.sign` directly: it returns `-0` for a zero input, and
  // `assert.equal` compares with `Object.is`, which treats `-0` and `0` as different.
  const sign = (n: number) => (n > 0 ? 1 : n < 0 ? -1 : 0);
  const statuses = ['needs_input', 'error', 'working', 'waiting_on_subagents', 'idle', 'unknown'];
  for (const a of statuses) {
    for (const b of statuses) {
      assert.equal(
        sign(compareSessionStatus(a, b)),
        sign(-compareSessionStatus(b, a)),
        `${a} vs ${b}`
      );
    }
  }
});
