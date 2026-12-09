import test from 'node:test';
import assert from 'node:assert/strict';
import {
  applyPendingSpawnRename,
  attachPendingSpawnCommandId,
  consumeDirectPendingSpawn,
  dropPendingSpawnByCommandId,
  markPendingSpawnForDelete,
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
  assert.equal(res.autoDelete.length, 0);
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

test('marking a spinning-up session for deletion routes late daemon arrival to autoDelete and suppresses timeout warnings', () => {
  const initial = [makePending()];
  const marked = markPendingSpawnForDelete(initial, 'pending:abc');
  assert.equal(marked.updated, true);
  assert.equal(marked.entry?.markedForDelete, true);

  // Subsequent renames against a marked-for-delete placeholder are ignored.
  const renameAttempt = applyPendingSpawnRename(marked.list, 'pending:abc', 'Too Late');
  assert.equal(renameAttempt.updated, false);

  // If the daemon finishes spawning the session, reconciliation routes it to autoDelete, never resolved.
  const agents = [
    { entity_id: 'agent-1', name: 'metrodeck-1', project_id: 'proj-1' },
    { entity_id: 'agent-2', name: 'metrodeck-2', project_id: 'proj-1' },
  ];
  const res = reconcilePendingSpawnList(marked.list, agents, 5_000, 90_000);
  assert.equal(res.changed, true);
  assert.equal(res.remaining.length, 0);
  assert.equal(res.resolved.length, 0);
  assert.equal(res.autoDelete.length, 1);
  assert.equal(res.autoDelete[0].agent.entity_id, 'agent-2');

  // If the cancelled spawn never reports in, it expires silently without surfacing in `expired`.
  const expiredRes = reconcilePendingSpawnList(marked.list, [], 100_000, 90_000);
  assert.equal(expiredRes.changed, true);
  assert.equal(expiredRes.remaining.length, 0);
  assert.equal(expiredRes.expired.length, 0);
});

test('consumeDirectPendingSpawn resolves immediately, honors early rename/delete, and handles SSE race cleanly', () => {
  const created = { entity_id: 'agent-9', name: 'metrodeck-2', project_id: 'proj-1' };

  // 1. Renamed early while direct HTTP spawn was in flight
  const renamed = applyPendingSpawnRename([makePending()], 'pending:abc', 'Fast Session').list;
  const directResolved = consumeDirectPendingSpawn(renamed, 'pending:abc', created);
  assert.equal(directResolved.action, 'resolved');
  if (directResolved.action === 'resolved') {
    assert.equal(directResolved.deferredRename, 'Fast Session');
    assert.equal(directResolved.agent.entity_id, 'agent-9');
    assert.equal(directResolved.list.length, 0);
  }

  // 2. Marked for deletion while direct HTTP spawn was in flight -> auto_delete
  const deleted = markPendingSpawnForDelete([makePending()], 'pending:abc').list;
  const directDeleted = consumeDirectPendingSpawn(deleted, 'pending:abc', created);
  assert.equal(directDeleted.action, 'auto_delete');
  if (directDeleted.action === 'auto_delete') {
    assert.equal(directDeleted.agent.entity_id, 'agent-9');
    assert.equal(directDeleted.list.length, 0);
  }

  // 3. Already reconciled by SSE before HTTP response returned -> already_handled
  const already = consumeDirectPendingSpawn([], 'pending:abc', created);
  assert.equal(already.action, 'already_handled');
});

test('dropPendingSpawnByCommandId removes failed offline-queued placeholders immediately', () => {
  const withCmd = attachPendingSpawnCommandId([makePending()], 'pending:abc', 'cmd-401');
  assert.equal(withCmd[0].commandId, 'cmd-401');

  const miss = dropPendingSpawnByCommandId(withCmd, 'cmd-other');
  assert.equal(miss.dropped, null);
  assert.equal(miss.list.length, 1);

  const hit = dropPendingSpawnByCommandId(withCmd, 'cmd-401');
  assert.equal(hit.dropped?.key, 'pending:abc');
  assert.equal(hit.list.length, 0);
});
