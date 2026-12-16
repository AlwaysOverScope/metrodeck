import assert from 'node:assert/strict';
import test from 'node:test';

import {
  compareSessionSeed,
  compareSessionStatus,
  resolveSortSessionsByStatus,
  sessionStatusRank,
} from '../src/utils/sessionOrder.ts';
import {
  compareManualOrder,
  pruneManualOrder,
  reorderSessionKeys,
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

/**
 * The order sessions claim their permanent rail slot in.
 *
 * The rail holds each session in the slot it was first seen in, but "first seen" was the order the
 * API returned — `ORDER BY updated_at DESC`, rewritten on every status change. So the rail held
 * still within a session and shuffled between launches.
 */

const T1 = '2026-01-01T10:00:00Z';
const T2 = '2026-01-02T10:00:00Z';
const T3 = '2026-01-03T10:00:00Z';

test('the seed order is oldest-created first', () => {
  const sorted = [
    { key: 'agent:c', label: 'zeta', createdAt: T3 },
    { key: 'agent:a', label: 'alpha', createdAt: T1 },
    { key: 'agent:b', label: 'mid', createdAt: T2 },
  ].sort(compareSessionSeed);
  assert.deepEqual(sorted.map((s) => s.key), ['agent:a', 'agent:b', 'agent:c']);
});

test('creation order wins over the name', () => {
  // The whole point of adding the field: a rail in creation order, not alphabetical.
  const sorted = [
    { key: 'agent:a', label: 'zzz oldest', createdAt: T1 },
    { key: 'agent:b', label: 'aaa newest', createdAt: T2 },
  ].sort(compareSessionSeed);
  assert.deepEqual(sorted.map((s) => s.key), ['agent:a', 'agent:b']);
});

test('the same set seeds identically whatever order it arrives in', () => {
  // The actual bug: the API order varies between launches, so the seed must not depend on it.
  const rows = [
    { key: 'agent:a', label: 'build', createdAt: T2 },
    { key: 'agent:b', label: 'review', createdAt: T1 },
    { key: 'ct:c', label: 'docs', createdAt: T3 },
  ];
  const forward = [...rows].sort(compareSessionSeed).map((s) => s.key);
  const backward = [...rows].reverse().sort(compareSessionSeed).map((s) => s.key);
  assert.deepEqual(forward, backward);
  assert.deepEqual(forward, ['agent:b', 'agent:a', 'ct:c']);
});

test('a session with no timestamp predates one that has it', () => {
  // Sessions stored before the daemon recorded `created_at` really are the older ones, so they
  // sort first. One coherent order during the changeover rather than two groups.
  const sorted = [
    { key: 'agent:new', label: 'new', createdAt: T1 },
    { key: 'agent:legacy', label: 'legacy' },
  ].sort(compareSessionSeed);
  assert.deepEqual(sorted.map((s) => s.key), ['agent:legacy', 'agent:new']);
});

test('a malformed timestamp is unknown, not 1970', () => {
  // Both would sort first, but only one of them keeps the rest of the list sane: Date.parse of
  // junk is NaN, and NaN comparisons would make the comparator intransitive.
  const sorted = [
    { key: 'agent:a', label: 'a', createdAt: T1 },
    { key: 'agent:b', label: 'b', createdAt: 'not a date' },
  ].sort(compareSessionSeed);
  assert.deepEqual(sorted.map((s) => s.key), ['agent:b', 'agent:a']);
});

test('legacy sessions fall back to names among themselves', () => {
  const sorted = [
    { key: 'agent:z', label: 'zeta' },
    { key: 'agent:a', label: 'alpha', createdAt: null },
  ].sort(compareSessionSeed);
  assert.deepEqual(sorted.map((s) => s.key), ['agent:a', 'agent:z']);
});

test('names that differ only by case or digits still order sensibly', () => {
  const sorted = [
    { key: 'agent:10', label: 'Task 10' },
    { key: 'agent:2', label: 'task 2' },
  ].sort(compareSessionSeed);
  // Numeric collation, so 2 precedes 10 rather than sorting as strings.
  assert.deepEqual(sorted.map((s) => s.key), ['agent:2', 'agent:10']);
});

test('identical names and times fall back to the key, so the order is total', () => {
  // Two sessions can share a label — the fallback label is the runtime name — and two spawned in
  // the same script can share a millisecond. Without a tiebreak the engine's sort choice shows up
  // as a wobble between runs.
  const rows = [
    { key: 'agent:zzz', label: 'claude', createdAt: T1 },
    { key: 'agent:aaa', label: 'claude', createdAt: T1 },
  ];
  assert.deepEqual([...rows].sort(compareSessionSeed).map((s) => s.key), ['agent:aaa', 'agent:zzz']);
  assert.deepEqual(
    [...rows].reverse().sort(compareSessionSeed).map((s) => s.key),
    ['agent:aaa', 'agent:zzz']
  );
});

test('a session is never equal to a different session', () => {
  // A comparator returning 0 for distinct rows is how a "stable" list still drifts.
  const a = { key: 'agent:a', label: 'same', createdAt: T1 };
  const b = { key: 'agent:b', label: 'same', createdAt: T1 };
  assert.notEqual(compareSessionSeed(a, b), 0);
  assert.equal(compareSessionSeed(a, a), 0);
});

/**
 * Dragging a session to a new slot in the rail.
 *
 * The rail held each session where it first appeared, which keeps rows still but gives no say in
 * where they sit. These cover the arithmetic that is easy to get wrong — dragging downward, where
 * the target's index shifts the moment the dragged row is removed.
 */

test('dragging a row downward lands it after the target, not before', () => {
  // The off-by-one: removing the dragged row shifts every later index down by one, so reusing the
  // target's original index drops it one slot short.
  const order = reorderSessionKeys(['a', 'b', 'c', 'd'], 'a', 'c');
  assert.deepEqual(order, ['b', 'c', 'a', 'd']);
});

test('dragging a row upward lands it before the target', () => {
  assert.deepEqual(reorderSessionKeys(['a', 'b', 'c', 'd'], 'd', 'b'), ['a', 'd', 'b', 'c']);
});

test('dragging to the first slot works', () => {
  assert.deepEqual(reorderSessionKeys(['a', 'b', 'c'], 'c', 'a'), ['c', 'a', 'b']);
});

test('dragging to the last slot works', () => {
  assert.deepEqual(reorderSessionKeys(['a', 'b', 'c'], 'a', 'c'), ['b', 'c', 'a']);
});

test('dropping a row on itself changes nothing, wherever it sits', () => {
  // The first slot is the case that matters: without the guard, removing the row makes its own
  // key unfindable and the insert lands at the wrong end of the list.
  assert.deepEqual(reorderSessionKeys(['a', 'b', 'c'], 'a', 'a'), ['a', 'b', 'c']);
  assert.deepEqual(reorderSessionKeys(['a', 'b', 'c'], 'b', 'b'), ['a', 'b', 'c']);
  assert.deepEqual(reorderSessionKeys(['a', 'b', 'c'], 'c', 'c'), ['a', 'b', 'c']);
});

test('a drop involving a row that is gone changes nothing', () => {
  // The list can change under a drag — a session ending mid-gesture must not corrupt the order.
  assert.deepEqual(reorderSessionKeys(['a', 'b'], 'zzz', 'a'), ['a', 'b']);
  assert.deepEqual(reorderSessionKeys(['a', 'b'], 'a', 'zzz'), ['a', 'b']);
});

test('reordering never loses or duplicates a row', () => {
  const keys = ['a', 'b', 'c', 'd', 'e'];
  for (const moved of keys) {
    for (const target of keys) {
      const next = reorderSessionKeys(keys, moved, target);
      assert.equal(next.length, keys.length, `${moved}->${target}`);
      assert.deepEqual([...next].sort(), [...keys].sort(), `${moved}->${target}`);
    }
  }
});

test('recorded order decides between two placed rows', () => {
  assert.ok(compareManualOrder(['b', 'a'], 'b', 'a')! < 0);
  assert.ok(compareManualOrder(['b', 'a'], 'a', 'b')! > 0);
});

test('a placed row sits above an unplaced one', () => {
  // Otherwise a newly spawned session could land in the middle of an arrangement made on purpose.
  assert.ok(compareManualOrder(['a'], 'a', 'new')! < 0);
  assert.ok(compareManualOrder(['a'], 'new', 'a')! > 0);
});

test('two unplaced rows fall through to the seed', () => {
  // `null` means "no opinion", so the creation-order comparator still decides.
  assert.equal(compareManualOrder(['a'], 'x', 'y'), null);
  assert.equal(compareManualOrder([], 'a', 'b'), null);
});

test('closed sessions are pruned from the recorded order', () => {
  // Otherwise the list fills with keys that mean nothing, and a recycled key inherits a
  // stranger's slot.
  assert.deepEqual(pruneManualOrder(['a', 'gone', 'b'], ['a', 'b', 'c']), ['a', 'b']);
});

test('pruning keeps the arrangement of what remains', () => {
  assert.deepEqual(pruneManualOrder(['c', 'a', 'b'], ['a', 'b', 'c']), ['c', 'a', 'b']);
});
