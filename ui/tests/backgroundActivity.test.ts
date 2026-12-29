import assert from 'node:assert/strict';
import test from 'node:test';

import {
  backgroundPillCompactLabel,
  backgroundPillLabel,
  splitBackgroundActivity,
  type BackgroundShellLike,
  type BackgroundSubagentLike,
} from '../src/utils/backgroundActivity.ts';

/**
 * The background pill counted finished subagents.
 *
 * It printed `subagents.length`, so a session with one agent still working and four already done
 * advertised five — a number that counted nothing the session was waiting on.
 */

/** A finished subagent whose `status` still reads `running`, which is the whole difficulty. */
const DONE: BackgroundSubagentLike = { id: 'done-1', status: 'running', outstanding: false };
const LIVE: BackgroundSubagentLike = { id: 'live-1', status: 'running', outstanding: true };

test('finished subagents are not counted, however their status reads', () => {
  // THE regression. Both rows say `running`; only the daemon's verdict separates them.
  const split = splitBackgroundActivity([DONE, LIVE, { ...DONE, id: 'done-2' }], []);
  assert.equal(split.activeCount, 1);
  assert.deepEqual(split.activeSubagents.map((s) => s.id), ['live-1']);
});

test('finished subagents are kept, not discarded', () => {
  // They move into a sub-section of the panel. Dropping them would trade one wrong answer for
  // another — knowing which agents ran is the point of the panel.
  const split = splitBackgroundActivity([DONE, LIVE, { ...DONE, id: 'done-2' }], []);
  assert.deepEqual(split.completedSubagents.map((s) => s.id), ['done-1', 'done-2']);
  assert.equal(
    split.activeSubagents.length + split.completedSubagents.length,
    3,
    'every subagent must land in exactly one group'
  );
});

test('shells are counted on their own status', () => {
  // These come from /proc, so liveness is observed rather than inferred.
  const shells: BackgroundShellLike[] = [
    { id: 'sh-1', status: 'running' },
    { id: 'sh-2', status: 'exited' },
  ];
  const split = splitBackgroundActivity([LIVE], shells);
  assert.deepEqual(split.activeShells.map((s) => s.id), ['sh-1']);
  assert.equal(split.activeCount, 2, 'one live subagent plus one running shell');
});

test('an unstamped payload falls back to status instead of emptying the panel', () => {
  // An older daemon omits `outstanding`, and its serde default is `false` — indistinguishable from
  // "finished". Reading that as a verdict would show zero active work on a busy session.
  const legacy: BackgroundSubagentLike[] = [
    { id: 'a', status: 'running' },
    { id: 'b', status: 'completed' },
  ];
  const split = splitBackgroundActivity(legacy, []);
  assert.deepEqual(split.activeSubagents.map((s) => s.id), ['a']);
  assert.deepEqual(split.completedSubagents.map((s) => s.id), ['b']);
});

test('a stamped payload ignores status entirely', () => {
  // Once the daemon has spoken, `status` must not get a second vote — it is the string that was
  // wrong in the first place.
  const split = splitBackgroundActivity([{ id: 'x', status: 'completed', outstanding: true }], []);
  assert.deepEqual(split.activeSubagents.map((s) => s.id), ['x']);
});

test('one stamped row is enough to treat the payload as stamped', () => {
  // Mixed rows come from a daemon that stamps; an unstamped row there means "not outstanding",
  // not "no opinion".
  const split = splitBackgroundActivity(
    [{ id: 'a', status: 'running', outstanding: true }, { id: 'b', status: 'running' }],
    []
  );
  assert.deepEqual(split.activeSubagents.map((s) => s.id), ['a']);
});

test('working and active count as running for legacy payloads', () => {
  // Different sources spell it differently; none of them mean finished.
  for (const status of ['running', 'working', 'active', 'RUNNING']) {
    const split = splitBackgroundActivity([{ id: 's', status }], []);
    assert.equal(split.activeSubagents.length, 1, status);
  }
  for (const status of ['completed', 'done', 'exited', '', undefined]) {
    const split = splitBackgroundActivity([{ id: 's', status }], []);
    assert.equal(split.activeSubagents.length, 0, String(status));
  }
});

test('nothing running is an empty split, not a crash', () => {
  const split = splitBackgroundActivity([], []);
  assert.equal(split.activeCount, 0);
  assert.deepEqual(split.completedSubagents, []);
});

/** The pill label. */

test('the label counts only work still in flight', () => {
  assert.equal(backgroundPillLabel({ activeSubagents: [1], activeShells: [] }), '1 subagent');
  assert.equal(backgroundPillLabel({ activeSubagents: [1, 2], activeShells: [] }), '2 subagents');
  assert.equal(backgroundPillLabel({ activeSubagents: [], activeShells: [1] }), '1 bg task');
  assert.equal(backgroundPillLabel({ activeSubagents: [], activeShells: [1, 2] }), '2 bg tasks');
  assert.equal(backgroundPillLabel({ activeSubagents: [1], activeShells: [1, 2] }), '1 sub · 2 bg');
});

test('an empty label rather than a zero', () => {
  // The pill is hidden when nothing is active; if that ever slips, blank beats "0 bg tasks".
  assert.equal(backgroundPillLabel({ activeSubagents: [], activeShells: [] }), '');
});

test('the label never mentions finished work', () => {
  // The label is built from the active lists alone, so completed rows cannot leak into it.
  const split = splitBackgroundActivity([DONE, { ...DONE, id: 'done-2' }, LIVE], []);
  assert.equal(backgroundPillLabel(split), '1 subagent');
});

test('compact mobile badge shows only the active count so narrow headers stay clickable', () => {
  assert.equal(backgroundPillCompactLabel({ activeSubagents: [], activeShells: [] }), '');
  assert.equal(backgroundPillCompactLabel({ activeSubagents: [1, 2], activeShells: [] }), '2');
  assert.equal(backgroundPillCompactLabel({ activeSubagents: [1], activeShells: [1, 2] }), '3');
  const split = splitBackgroundActivity([DONE, LIVE], [{ id: 'sh-1', status: 'running' }]);
  assert.equal(backgroundPillCompactLabel(split), '2');
});
