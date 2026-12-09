import test from 'node:test';
import assert from 'node:assert/strict';
import {
  applyPendingSpawnRename,
  reconcilePendingSpawnList,
  type PendingSpawnEntry,
} from '../src/utils/pendingSpawn.ts';

function makePending(overrides: Partial<PendingSpawnEntry> = {}): PendingSpawnEntry {
  return {
    key: 'pending:abc',
    label: 'metrodeck-2',
    requestedLabel: 'metrodeck-2',
    runtime: 'claude',
    projectId: 'proj-1',
    infraId: null,
    createdAt: 1_000,
    knownAgentIds: new Set(['agent-1']),
    ...overrides,
  };
}

test('renaming a pending spawn updates visible label while keeping requestedLabel for daemon matching', () => {
  const initial = [makePending()];
  const { updated, list: renamed } = applyPendingSpawnRename(initial, 'pending:abc', 'Auth Refactor');
  assert.equal(updated, true);
  assert.equal(renamed[0].label, 'Auth Refactor');
  assert.equal(renamed[0].requestedLabel, 'metrodeck-2');
  assert.equal(renamed[0].pendingRename, 'Auth Refactor');

  // Daemon finishes spinning up the session under its original requested name
  const agents = [
    { entity_id: 'agent-1', name: 'metrodeck-1', project_id: 'proj-1' },
    { entity_id: 'agent-2', name: 'metrodeck-2', project_id: 'proj-1' },
  ];
  const res = reconcilePendingSpawnList(renamed, agents, 5_000, 90_000);
  assert.equal(res.changed, true);
  assert.equal(res.remaining.length, 0);
  assert.equal(res.resolved.length, 1);
  assert.equal(res.resolved[0].agent.entity_id, 'agent-2');
  assert.equal(res.resolved[0].deferredRename, 'Auth Refactor');
});

test('multiple renames while spinning up apply only the latest name, and reverting skips redundant rename', () => {
  let list = [makePending()];
  list = applyPendingSpawnRename(list, 'pending:abc', 'First Try').list;
  list = applyPendingSpawnRename(list, 'pending:abc', 'Final Name').list;
  assert.equal(list[0].label, 'Final Name');
  assert.equal(list[0].pendingRename, 'Final Name');

  const agents = [{ entity_id: 'agent-2', name: 'metrodeck-2', project_id: 'proj-1' }];
  const res = reconcilePendingSpawnList(list, agents, 5_000, 90_000);
  assert.equal(res.resolved[0].deferredRename, 'Final Name');

  // Reverting back to the original requested name yields deferredRename = null
  const reverted = applyPendingSpawnRename(list, 'pending:abc', 'metrodeck-2').list;
  const resReverted = reconcilePendingSpawnList(reverted, agents, 5_000, 90_000);
  assert.equal(resReverted.resolved[0].deferredRename, null);
});

test('reconcilePendingSpawnList expires timed-out placeholders and ignores unknown rename keys', () => {
  const initial = [makePending({ createdAt: 1_000 })];
  const miss = applyPendingSpawnRename(initial, 'pending:missing', 'Nope');
  assert.equal(miss.updated, false);

  const res = reconcilePendingSpawnList(initial, [], 100_000, 90_000);
  assert.equal(res.changed, true);
  assert.equal(res.expired.length, 1);
  assert.equal(res.remaining.length, 0);
});
