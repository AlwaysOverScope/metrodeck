import test from 'node:test';
import assert from 'node:assert/strict';
import {
  isTerminalApprovalStatus,
  mergeApprovalUpsert,
  preserveLivePromptOnAgents,
  preserveLivePromptOnClawtree,
  reconcileApprovalsWithTerminalCache,
  shouldApplyTranscriptQueueSnapshot,
} from '../src/utils/syncReconcile.ts';

test('reconcileApprovalsWithTerminalCache prevents stale refreshAll from resurrecting answered questions', () => {
  const cache = new Map<string, { item: { id: string; status: string; note?: string }; at: number }>();

  // PC A answered apr_1 via SSE -> recorded as terminal
  let list = mergeApprovalUpsert(
    [{ id: 'apr_1', status: 'pending' }],
    { id: 'apr_1', status: 'fulfilled', note: 'Yes' },
    cache,
    10_000
  );
  assert.equal(list[0].status, 'fulfilled');

  // Stale in-flight refreshAll arrives 200ms later still showing apr_1 as pending -> must stay fulfilled
  list = reconcileApprovalsWithTerminalCache(
    [
      { id: 'apr_1', status: 'pending' },
      { id: 'apr_2', status: 'pending' },
    ],
    cache,
    10_200
  );
  assert.equal(list.find((a) => a.id === 'apr_1')?.status, 'fulfilled');
  assert.equal(list.find((a) => a.id === 'apr_1')?.note, 'Yes');
  assert.equal(list.find((a) => a.id === 'apr_2')?.status, 'pending');

  // Stale pending SSE upsert also cannot regress an already terminal approval
  list = mergeApprovalUpsert(list, { id: 'apr_1', status: 'pending' }, cache, 10_300);
  assert.equal(list.find((a) => a.id === 'apr_1')?.status, 'fulfilled');

  // After TTL expires (>30s), cache entry is evicted cleanly
  const afterExpiry = reconcileApprovalsWithTerminalCache(
    [{ id: 'apr_1', status: 'pending' }],
    cache,
    50_000
  );
  assert.equal(afterExpiry[0].status, 'pending');
  assert.equal(cache.has('apr_1'), false);
});

test('isTerminalApprovalStatus recognizes all terminal states and keeps pending non-terminal', () => {
  assert.equal(isTerminalApprovalStatus('pending'), false);
  assert.equal(isTerminalApprovalStatus(null), false);
  assert.equal(isTerminalApprovalStatus('approved'), true);
  assert.equal(isTerminalApprovalStatus('denied'), true);
  assert.equal(isTerminalApprovalStatus('fulfilled'), true);
  assert.equal(isTerminalApprovalStatus('expired'), true);
  assert.equal(isTerminalApprovalStatus('cancelled'), true);
});

test('preserveLivePromptOnAgents and Clawtree prevent permission card blink during refreshAll', () => {
  const sighted = new Map<string, number>([['agt_1', 20_000]]);

  // Within 6s sighting window, stale `working` from GET /agents stays `needs_input`
  const mergedAgents = preserveLivePromptOnAgents(
    [
      { entity_id: 'agt_1', status: 'working' },
      { entity_id: 'agt_2', status: 'working' },
    ],
    sighted,
    22_000
  );
  assert.equal(mergedAgents[0].status, 'needs_input');
  assert.equal(mergedAgents[1].status, 'working');

  const mergedCt = preserveLivePromptOnClawtree(
    [
      { entity_id: 'agt_1', status: 'working' },
      { entity_id: null, status: 'idle' },
    ],
    sighted,
    22_000
  );
  assert.equal(mergedCt[0].status, 'needs_input');
  assert.equal(mergedCt[1].status, 'idle');

  // Once explicitly cleared (e.g. agent.approval_responded from another PC), immediately adopts `working`
  sighted.delete('agt_1');
  const afterClear = preserveLivePromptOnAgents(
    [{ entity_id: 'agt_1', status: 'working' }],
    sighted,
    22_100
  );
  assert.equal(afterClear[0].status, 'working');

  // Once 6s grace window expires without fresh sighting, adopts server status
  sighted.set('agt_1', 20_000);
  const afterGrace = preserveLivePromptOnAgents(
    [{ entity_id: 'agt_1', status: 'idle' }],
    sighted,
    27_000
  );
  assert.equal(afterGrace[0].status, 'idle');
});

test('shouldApplyTranscriptQueueSnapshot rejects stale GETs superseded by SSE or ack mutations', () => {
  assert.equal(shouldApplyTranscriptQueueSnapshot(4, 4), true);
  assert.equal(shouldApplyTranscriptQueueSnapshot(4, 5), false);
});
