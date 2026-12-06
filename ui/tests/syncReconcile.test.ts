import test from 'node:test';
import assert from 'node:assert/strict';
import {
  filterDismissedQueueItems,
  filterFreshSyncEvents,
  isTerminalApprovalStatus,
  mergeApprovalUpsert,
  preserveLivePromptOnAgents,
  preserveLivePromptOnClawtree,
  reconcileApprovalsWithTerminalCache,
  shouldAcceptQueueServerSeq,
  shouldApplyTranscriptQueueSnapshot,
  shouldShowOutboxEntryInQueueTray,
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

test('filterFreshSyncEvents drops stale /sync events already delivered via live SSE', () => {
  const events = [
    { seq: 500, event_type: 'agent.queue_updated' },
    { seq: 501, event_type: 'agent.status_changed' },
    { seq: 502, event_type: 'agent.queue_updated' },
    { seq: 503, event_type: 'agent.output' },
  ];
  // Live SSE already advanced lastSeenSeq to 502 while /api/v1/sync was in flight
  const fresh = filterFreshSyncEvents(events, 502, false);
  assert.deepEqual(
    fresh.map((e) => e.seq),
    [503]
  );
  // After an explicit cursor reset (DB reset), accept all events from seq 0
  assert.equal(filterFreshSyncEvents(events, 502, true).length, 4);
});

test('shouldAcceptQueueServerSeq prevents stale acks or /transcript snapshots from resurrecting sent queue items', () => {
  assert.equal(shouldAcceptQueueServerSeq(500, undefined), true);
  assert.equal(shouldAcceptQueueServerSeq(502, 500), true);
  assert.equal(shouldAcceptQueueServerSeq(502, 502), true);
  // Stale ack (seq 500) arriving after SSE/send-now cleared queue at seq 502 MUST be rejected
  assert.equal(shouldAcceptQueueServerSeq(500, 502), false);
  // Missing seq (legacy daemon / federated peer) falls back to mutationSeq + tombstones
  assert.equal(shouldAcceptQueueServerSeq(undefined, 502), true);
});

test('filterDismissedQueueItems strips recently sent/deleted queue IDs until TTL expires', () => {
  const dismissed = new Map<string, number>([['q_sent_1', 10_000]]);
  const incoming = [
    { id: 'q_sent_1', prompt: 'already sent' },
    { id: 'q_still_waiting', prompt: 'still queued' },
  ];
  const filtered = filterDismissedQueueItems(incoming, dismissed, 12_000);
  assert.deepEqual(
    filtered.map((q) => q.id),
    ['q_still_waiting']
  );
  // After TTL (>12s), tombstone is pruned cleanly
  const afterTtl = filterDismissedQueueItems(incoming, dismissed, 25_000);
  assert.equal(afterTtl.length, 2);
  assert.equal(dismissed.has('q_sent_1'), false);
});

test('shouldShowOutboxEntryInQueueTray avoids strobe flicker during mobile syncing/in_flight without flashing fast online sends', () => {
  const now = 50_000;
  // Healthy fast online send (queued 100ms ago, first attempt, syncing) does NOT flash in queue tray
  assert.equal(
    shouldShowOutboxEntryInQueueTray({
      status: 'in_flight',
      attempts: 1,
      queuedAtMs: now - 100,
      isDisconnected: false,
      isSyncing: true,
      nowMs: now,
    }),
    false
  );
  // Offline/reconnecting entry that starts retrying (attempts > 1) STAYS visible during syncing
  assert.equal(
    shouldShowOutboxEntryInQueueTray({
      status: 'in_flight',
      attempts: 2,
      queuedAtMs: now - 500,
      isDisconnected: false,
      isSyncing: true,
      nowMs: now,
    }),
    true
  );
  // Entry queued offline >1.2s ago STAYS visible while syncNow() transitions to syncing/in_flight
  assert.equal(
    shouldShowOutboxEntryInQueueTray({
      status: 'in_flight',
      attempts: 1,
      queuedAtMs: now - 3_000,
      isDisconnected: false,
      isSyncing: true,
      nowMs: now,
    }),
    true
  );
  // Failed or ambiguous_retry always visible
  assert.equal(
    shouldShowOutboxEntryInQueueTray({
      status: 'ambiguous_retry',
      attempts: 1,
      queuedAtMs: now - 200,
      isDisconnected: false,
      isSyncing: false,
      nowMs: now,
    }),
    true
  );
});
