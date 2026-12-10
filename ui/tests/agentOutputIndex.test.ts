import assert from 'node:assert/strict';
import test from 'node:test';

import {
  indexLatestAgentOutputs,
  latestOutputForSession,
  type EventLike,
} from '../src/utils/agentOutputIndex.ts';

/**
 * This replaced a per-row scan of the shared event log, so what matters is that it picks the same
 * event the scan did — the newest `agent.output` for the session — without depending on how the
 * log happens to be ordered.
 */

const output = (seq: number, entityId: string, over: Partial<EventLike> = {}): EventLike => ({
  seq,
  event_type: 'agent.output',
  entity_id: entityId,
  created_at: `2026-12-10T10:00:${String(seq).padStart(2, '0')}Z`,
  ...over,
});

test('the newest output per session wins', () => {
  const index = indexLatestAgentOutputs([output(3, 'a'), output(7, 'a'), output(5, 'b')]);
  assert.equal(index.get('a')?.seq, 7);
  assert.equal(index.get('b')?.seq, 5);
});

test('ordering of the log does not matter', () => {
  // The store happens to sort newest-first, but relying on that made the old scan's correctness
  // depend on a detail of a different file.
  const events = [output(1, 'a'), output(9, 'a'), output(4, 'a')];
  for (const ordered of [events, [...events].reverse(), [...events].sort((x, y) => x.seq - y.seq)]) {
    assert.equal(indexLatestAgentOutputs(ordered).get('a')?.seq, 9);
  }
});

test('only agent.output events are indexed', () => {
  const index = indexLatestAgentOutputs([
    output(5, 'a'),
    { ...output(9, 'a'), event_type: 'agent.status' },
    { ...output(8, 'a'), event_type: 'agent.queue_updated' },
  ]);
  assert.equal(index.get('a')?.seq, 5, 'a status event is not a response');
});

test('a positive duration is carried through; anything else is dropped', () => {
  const cases: Array<[unknown, number | null]> = [
    [{ duration_seconds: 12.5 }, 12.5],
    [{ duration_seconds: 0 }, null],
    [{ duration_seconds: -4 }, null],
    [{ duration_seconds: '12' }, null],
    [{}, null],
    [null, null],
    [undefined, null],
    ['not-an-object', null],
  ];
  for (const [payload, expected] of cases) {
    const index = indexLatestAgentOutputs([output(1, 'a', { payload })]);
    assert.equal(index.get('a')?.durationSeconds, expected, JSON.stringify(payload));
  }
});

test('events with no entity are skipped rather than grouped together', () => {
  const index = indexLatestAgentOutputs([
    output(1, 'a'),
    { ...output(2, 'a'), entity_id: null },
    { ...output(3, 'a'), entity_id: undefined },
    { ...output(4, 'a'), entity_id: '' },
  ]);
  assert.equal(index.size, 1);
  assert.equal(index.get('a')?.seq, 1);
});

test('an empty log produces an empty index', () => {
  assert.equal(indexLatestAgentOutputs([]).size, 0);
});

// ── resolving a session's two identities ────────────────────────────────────

test('a session is found under either its agent id or its ClawTree name', () => {
  const index = indexLatestAgentOutputs([output(4, 'agent-1'), output(6, 'my-tree')]);
  assert.equal(latestOutputForSession(index, ['agent-1', null])?.seq, 4);
  assert.equal(latestOutputForSession(index, [null, 'my-tree'])?.seq, 6);
});

test('when both identities have events, the later one is used', () => {
  const index = indexLatestAgentOutputs([output(4, 'agent-1'), output(9, 'my-tree')]);
  assert.equal(latestOutputForSession(index, ['agent-1', 'my-tree'])?.seq, 9);
  // Order of the keys must not decide it.
  assert.equal(latestOutputForSession(index, ['my-tree', 'agent-1'])?.seq, 9);
});

test('a session with no events resolves to nothing', () => {
  const index = indexLatestAgentOutputs([output(4, 'agent-1')]);
  assert.equal(latestOutputForSession(index, ['agent-2', 'other-tree']), null);
  assert.equal(latestOutputForSession(index, [null, undefined, '']), null);
});
