import test from 'node:test';
import assert from 'node:assert/strict';
import {
  filterDeliverableOutboxEntries,
  filterDismissedQueueItems,
  filterFreshSyncEvents,
  hasActiveServerAmbiguousOutbox,
  isOutboxEntryStranded,
  isTerminalApprovalStatus,
  mergeApprovalUpsert,
  mergeLwwEntitiesWithTombstones,
  preserveLivePromptOnAgents,
  preserveLivePromptOnClawtree,
  reconcileApprovalsSnapshot,
  reconcileApprovalsWithTerminalCache,
  reconcileFederatedPeerAgents,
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

test('reconcileApprovalsSnapshot retains pending questions across stale/incomplete polls and clears immediately once terminal', () => {
  const terminalCache = new Map<string, { item: { id: string; status: string }; at: number }>();
  const pendingSeenAt = new Map<string, number>();

  // 1. Question prompt arrives live over SSE (`approval.created`)
  let list = mergeApprovalUpsert(
    [],
    { id: 'apr_q_1', status: 'pending' },
    terminalCache,
    10_000,
    pendingSeenAt
  );
  assert.equal(list.length, 1);
  assert.equal(pendingSeenAt.get('apr_q_1'), 10_000);

  // 2. An in-flight refreshAll or stale peer SWR poll returns without `apr_q_1` while an action runs ->
  //    question prompt MUST remain visible (no disappear/reappear blink!)
  list = reconcileApprovalsSnapshot({
    incoming: [{ id: 'apr_other', status: 'approved' }],
    existing: list,
    terminalCache,
    pendingSeenAt,
    nowMs: 11_000,
  });
  assert.equal(
    list.find((a) => a.id === 'apr_q_1')?.status,
    'pending',
    'SSE-delivered pending question must survive stale poll omission'
  );

  // 3. Subsequent poll sees `apr_q_1` as pending (refreshes sighting timestamp)
  list = reconcileApprovalsSnapshot({
    incoming: [
      { id: 'apr_q_1', status: 'pending' },
      { id: 'apr_other', status: 'approved' },
    ],
    existing: list,
    terminalCache,
    pendingSeenAt,
    nowMs: 25_000,
  });
  assert.equal(pendingSeenAt.get('apr_q_1'), 25_000);

  // 4. Peer transiently times out for 20s -> still retained within 90s grace window
  list = reconcileApprovalsSnapshot({
    incoming: [{ id: 'apr_other', status: 'approved' }],
    existing: list,
    terminalCache,
    pendingSeenAt,
    nowMs: 45_000,
  });
  assert.equal(list.find((a) => a.id === 'apr_q_1')?.status, 'pending');

  // 5. Server reports `apr_q_1` as answered (`approved`) -> immediately transitions to terminal
  list = reconcileApprovalsSnapshot({
    incoming: [
      { id: 'apr_q_1', status: 'approved' },
      { id: 'apr_other', status: 'approved' },
    ],
    existing: list,
    terminalCache,
    pendingSeenAt,
    nowMs: 46_000,
  });
  assert.equal(list.find((a) => a.id === 'apr_q_1')?.status, 'approved');
  assert.equal(pendingSeenAt.has('apr_q_1'), false);

  // 6. A stale pending poll right after answering must NEVER resurrect it
  list = reconcileApprovalsSnapshot({
    incoming: [{ id: 'apr_q_1', status: 'pending' }],
    existing: list,
    terminalCache,
    pendingSeenAt,
    nowMs: 47_000,
  });
  assert.equal(list.find((a) => a.id === 'apr_q_1')?.status, 'approved');

  // 7. A genuinely vanished pending item expires cleanly after the 90s absence grace window
  const ghostList = mergeApprovalUpsert(
    [],
    { id: 'apr_ghost', status: 'pending' },
    terminalCache,
    100_000,
    pendingSeenAt
  );
  const afterGrace = reconcileApprovalsSnapshot({
    incoming: [],
    existing: ghostList,
    terminalCache,
    pendingSeenAt,
    nowMs: 200_000,
  });
  assert.equal(afterGrace.length, 0);
  assert.equal(pendingSeenAt.has('apr_ghost'), false);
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

test('single-home outbox flushes across LAN <-> Tailscale failover for the same logical machine', () => {
  const knownInfras = [
    {
      id: 'homelab',
      mode: 'control_plane',
      endpoint: 'http://192.168.77.95:8420',
      endpoints: [
        { kind: 'lan', url: 'http://192.168.77.95:8420', priority: 10 },
        { kind: 'tailscale', url: 'http://100.86.10.5:8420', priority: 20 },
      ],
      metadata: {
        daemon_endpoints: 'http://192.168.77.95:8420,http://100.86.10.5:8420',
      },
    },
    {
      id: 'macbook-peer',
      mode: 'host_node',
      endpoint: 'http://100.86.10.99:8420',
    },
  ];

  const lanPrompt = {
    command: { command_id: 'cmd-lan' },
    status: 'queued' as const,
    serverOrigin: 'http://192.168.77.95:8420',
  };
  const otherMachinePrompt = {
    command: { command_id: 'cmd-mac' },
    status: 'ambiguous_retry' as const,
    serverOrigin: 'http://100.86.10.99:8420',
  };

  // After LAN -> Tailscale failover on the SAME homelab, lanPrompt is deliverable (not stranded)!
  assert.equal(isOutboxEntryStranded(lanPrompt, 'http://100.86.10.5:8420', knownInfras), false);
  // Prompt from a genuinely different machine stays stranded
  assert.equal(isOutboxEntryStranded(otherMachinePrompt, 'http://100.86.10.5:8420', knownInfras), true);

  const deliverable = filterDeliverableOutboxEntries(
    [lanPrompt, otherMachinePrompt],
    'http://100.86.10.5:8420',
    knownInfras
  );
  assert.deepEqual(
    deliverable.map((e) => e.command.command_id),
    ['cmd-lan']
  );
  assert.equal(
    hasActiveServerAmbiguousOutbox([lanPrompt, otherMachinePrompt], 'http://100.86.10.5:8420', knownInfras),
    false
  );
});

test('reconcileFederatedPeerAgents retains offline/wake peer sessions without resurrecting shutdowns', () => {
  const existing = [
    { entity_id: 'local-1', infra_id: null, project_id: 'p1' },
    { entity_id: 'peer-homelab-1', infra_id: 'homelab', project_id: 'p1' },
    { entity_id: 'peer-homelab-shut', infra_id: 'homelab', project_id: 'p1' },
    { entity_id: 'peer-homelab-delproj', infra_id: 'homelab', project_id: 'p-deleted' },
    { entity_id: 'peer-healthy-old', infra_id: 'macbook', project_id: 'p1' },
  ];
  const incoming = [{ entity_id: 'local-1', infra_id: null, project_id: 'p1' }];
  const managedInfras = [
    { id: 'homelab', health: 'offline' },
    { id: 'macbook', health: 'healthy' },
  ];

  const reconciled = reconcileFederatedPeerAgents({
    incoming,
    existing,
    managedInfras,
    explicitlyRemovedAgentIds: new Set(['peer-homelab-shut']),
    explicitlyDeletedProjectIds: new Set(['p-deleted']),
    inWakeGraceWindow: false,
  });

  // Retains offline peer's non-shutdown session, drops shutdown/deleted-project & healthy-peer omissions
  assert.deepEqual(
    reconciled.map((a) => a.entity_id),
    ['local-1', 'peer-homelab-1']
  );

  // Within 15s foreground wake grace window, even a peer marked healthy retains omitted sessions
  // until it returns its fresh list
  const wakeReconciled = reconcileFederatedPeerAgents({
    incoming,
    existing,
    managedInfras,
    explicitlyRemovedAgentIds: new Set(['peer-homelab-shut']),
    explicitlyDeletedProjectIds: new Set(['p-deleted']),
    inWakeGraceWindow: true,
  });
  assert.deepEqual(
    wakeReconciled.map((a) => a.entity_id),
    ['local-1', 'peer-homelab-1', 'peer-healthy-old']
  );

  // While a remote peer is updating/restarting (any active update phase, not only 'updating'),
  // retain its sessions even if its stored health still says 'healthy'
  for (const phase of ['updating', 'downloading', 'installing', 'restarting']) {
    const updatingReconciled = reconcileFederatedPeerAgents({
      incoming,
      existing,
      managedInfras: [
        { id: 'homelab', health: 'healthy', metadata: { update_state: phase } },
        { id: 'macbook', health: 'healthy' },
      ],
      explicitlyRemovedAgentIds: new Set(['peer-homelab-shut']),
      explicitlyDeletedProjectIds: new Set(['p-deleted']),
      inWakeGraceWindow: false,
      inBootGraceWindow: false,
    });
    assert.deepEqual(
      updatingReconciled.map((a) => a.entity_id),
      ['local-1', 'peer-homelab-1'],
      `expected sessions retained during update_state=${phase}`
    );
  }

  // Within the initial boot grace window, retain cached peer sessions while cold peer discovery runs
  const bootReconciled = reconcileFederatedPeerAgents({
    incoming,
    existing,
    managedInfras: [
      { id: 'homelab', health: 'healthy' },
      { id: 'macbook', health: 'healthy' },
    ],
    explicitlyRemovedAgentIds: new Set(['peer-homelab-shut']),
    explicitlyDeletedProjectIds: new Set(['p-deleted']),
    inWakeGraceWindow: false,
    inBootGraceWindow: true,
  });
  assert.deepEqual(
    bootReconciled.map((a) => a.entity_id),
    ['local-1', 'peer-homelab-1', 'peer-healthy-old']
  );
});

test('mergeLwwEntitiesWithTombstones merges multi-device projects/tasks and honors deletions', () => {
  const local = [
    { id: 'p-local', name: 'Local Boot', updated_at: '2026-05-01T10:00:00Z' },
    { id: 'p-shared', name: 'Older Local', updated_at: '2026-05-01T09:00:00Z' },
    { id: 'p-deleted', name: 'Stale Deleted', updated_at: '2026-05-01T08:00:00Z' },
  ];
  const remote = [
    { id: 'p-other-device', name: 'From MacBook', updated_at: '2026-05-01T10:05:00Z' },
    { id: 'p-shared', name: 'Newer Remote', updated_at: '2026-05-01T11:00:00Z' },
    { id: 'p-deleted', name: 'Old Copy', updated_at: '2026-05-01T08:30:00Z' },
  ];
  const tombstones = {
    'p-deleted': '2026-05-01T09:00:00Z',
  };

  const merged = mergeLwwEntitiesWithTombstones(local, remote, tombstones);
  assert.deepEqual(
    merged.map((p) => [p.id, p.name]),
    [
      ['p-local', 'Local Boot'],
      ['p-shared', 'Newer Remote'],
      ['p-other-device', 'From MacBook'],
    ]
  );
});

test('shouldShowOutboxEntryInQueueTray keeps tray-owned prompts pinned during syncing retries', () => {
  const now = 10_000;
  // A prompt queued while offline has no localPendingPrompts bubble (`hasLocalPendingBubble: false`).
  // When reconnect flips syncState from `reconnecting` -> `syncing`, it MUST stay calmly in the
  // Queue Tray instead of disappearing and teleporting into the chat feed as an orphan.
  assert.equal(
    shouldShowOutboxEntryInQueueTray({
      status: 'in_flight',
      attempts: 1,
      queuedAtMs: now - 200,
      isDisconnected: false,
      isSyncing: true,
      nowMs: now,
      hasLocalPendingBubble: false,
    }),
    true
  );
  // Conversely, a brand-new online prompt owned by `localPendingPrompts` (`hasLocalPendingBubble: true`)
  // still stays out of the Queue Tray during a fast online send.
  assert.equal(
    shouldShowOutboxEntryInQueueTray({
      status: 'in_flight',
      attempts: 1,
      queuedAtMs: now - 200,
      isDisconnected: false,
      isSyncing: true,
      nowMs: now,
      hasLocalPendingBubble: true,
    }),
    false
  );
});

test('reconcileFederatedPeerAgents retains a newly spawned session against a stale peer SWR snapshot', () => {
  const now = 50_000;
  const recentlySpawnedAgents = new Map<string, number>([['agt-new-claude', now - 2_000]]);
  const incoming = [
    { entity_id: 'agt-existing-1', infra_id: 'host-homelab', project_id: 'proj-1' },
  ];
  const existing = [
    { entity_id: 'agt-new-claude', infra_id: 'host-homelab', project_id: 'proj-1' },
    { entity_id: 'agt-existing-1', infra_id: 'host-homelab', project_id: 'proj-1' },
  ];

  // Even though incoming already contains another session on `host-homelab` (healthy peer SWR
  // hit from before the spawn), `agt-new-claude` stays visible within the grace window.
  const kept = reconcileFederatedPeerAgents({
    incoming,
    existing,
    managedInfras: [{ id: 'host-homelab', health: 'healthy' }],
    recentlySpawnedAgents,
    nowMs: now,
  });
  assert.deepEqual(
    kept.map((a) => a.entity_id).sort(),
    ['agt-existing-1', 'agt-new-claude']
  );

  // Explicitly shutting down the new session still removes it immediately.
  const removed = reconcileFederatedPeerAgents({
    incoming,
    existing,
    managedInfras: [{ id: 'host-homelab', health: 'healthy' }],
    explicitlyRemovedAgentIds: new Set(['agt-new-claude']),
    recentlySpawnedAgents,
    nowMs: now,
  });
  assert.deepEqual(
    removed.map((a) => a.entity_id),
    ['agt-existing-1']
  );

  // Once the grace window expires, normal reconciliation resumes.
  const expired = reconcileFederatedPeerAgents({
    incoming,
    existing,
    managedInfras: [{ id: 'host-homelab', health: 'healthy' }],
    recentlySpawnedAgents,
    nowMs: now + 60_000,
  });
  assert.deepEqual(
    expired.map((a) => a.entity_id),
    ['agt-existing-1']
  );
});
