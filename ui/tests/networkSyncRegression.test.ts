import test from 'node:test';
import assert from 'node:assert/strict';
import {
  reconcileCursorWithServerLatest,
  resolveInitialCursor,
  switchServerCursor,
} from '../src/utils/syncCursor.ts';
import {
  demoteInFlightToAmbiguous,
  filterDeliverableOutboxEntries,
  filterFreshSyncEvents,
  hasActiveServerAmbiguousOutbox,
  isOutboxEntryStranded,
  reconcileUnacknowledgedInFlight,
  shouldAcceptQueueServerSeq,
  type OutboxEntryLike,
} from '../src/utils/syncReconcile.ts';
import {
  pickBestReachableAttachCandidate,
  selectAttachableInfras,
  type FailoverInfraLike,
} from '../src/utils/endpointFailover.ts';

test('choppy SSE + /api/v1/sync reconnect loop never double-applies overlapping events or drops gaps', () => {
  let cursor = resolveInitialCursor({ lastSeenSeq: 100 }, 'http://192.168.50.95:8420');
  assert.equal(cursor.lastSeenSeq, 100);

  // First catch-up page arrives after brief drop (seq 100 is stale overlap, 101..103 are new)
  const page1 = [
    { seq: 100, event_type: 'agent.status_changed' },
    { seq: 101, event_type: 'agent.transcript_updated' },
    { seq: 102, event_type: 'agent.transcript_updated' },
    { seq: 103, event_type: 'project.created' },
  ];
  const fresh1 = filterFreshSyncEvents(page1, cursor.lastSeenSeq, false);
  assert.deepEqual(
    fresh1.map((e) => e.seq),
    [101, 102, 103]
  );

  const rec1 = reconcileCursorWithServerLatest(cursor.lastSeenSeq, 105, 103, true, false);
  assert.equal(rec1.resetDetected, false);
  assert.equal(rec1.nextSeq, 103);
  cursor = { ...cursor, lastSeenSeq: rec1.nextSeq };

  // Second catch-up page finishes the gap to latest_seq=105
  const page2 = [
    { seq: 103, event_type: 'project.created' },
    { seq: 104, event_type: 'agent.output' },
    { seq: 105, event_type: 'agent.status_changed' },
  ];
  const fresh2 = filterFreshSyncEvents(page2, cursor.lastSeenSeq, false);
  assert.deepEqual(
    fresh2.map((e) => e.seq),
    [104, 105]
  );
  const rec2 = reconcileCursorWithServerLatest(cursor.lastSeenSeq, 105, 105, false, false);
  assert.equal(rec2.nextSeq, 105);

  // Stale daemon restart / DB reset lowers latest_seq -> triggers clean rewind to 0 on pass 1
  const recReset = reconcileCursorWithServerLatest(rec2.nextSeq, 12, null, false, false);
  assert.equal(recReset.resetDetected, true);
  assert.equal(recReset.nextSeq, 0);
  // After cursor reset, events <= old cursor are accepted cleanly
  const replay = filterFreshSyncEvents([{ seq: 1 }, { seq: 12 }], recReset.nextSeq, true);
  assert.deepEqual(
    replay.map((e) => e.seq),
    [1, 12]
  );
});

test('mid-flight daemon stall transitions in_flight entries cleanly to ambiguous_retry and isolates stranded origins', () => {
  const homelabLan = 'http://192.168.50.95:8420';
  const homelabTailscale = 'http://100.101.132.27:8420';

  const outbox: OutboxEntryLike[] = [
    {
      command: { command_id: 'cmd-1' },
      status: 'in_flight',
      serverOrigin: homelabLan,
    },
    {
      command: { command_id: 'cmd-2' },
      status: 'in_flight',
      serverOrigin: homelabTailscale,
    },
  ];

  // Network abort during /api/v1/sync demotes in_flight entries to ambiguous_retry for idempotent replay
  const demoted = demoteInFlightToAmbiguous(outbox);
  assert.equal(demoted.length, 2);
  assert.equal(outbox[0].status, 'ambiguous_retry');
  assert.equal(outbox[1].status, 'ambiguous_retry');

  // While attached to LAN origin, only cmd-1 is deliverable; cmd-2 is stranded (never silently re-homed!)
  assert.equal(isOutboxEntryStranded(outbox[0], homelabLan), false);
  assert.equal(isOutboxEntryStranded(outbox[1], homelabLan), true);
  assert.deepEqual(
    filterDeliverableOutboxEntries(outbox, homelabLan).map((e) => e.command.command_id),
    ['cmd-1']
  );
  assert.equal(hasActiveServerAmbiguousOutbox(outbox, homelabLan), true);

  // Simulate cmd-1 re-sent and omitted from partial server ack -> reconciled back to ambiguous_retry
  outbox[0].status = 'in_flight';
  const unacked = reconcileUnacknowledgedInFlight(outbox, new Set(['cmd-1']));
  assert.equal(unacked.length, 1);
  assert.equal(outbox[0].status, 'ambiguous_retry');
  assert.ok(outbox[0].lastError && outbox[0].lastError.length > 0);
});

test('per-server sync cursors and monotonic queue seqs survive endpoint switches without cross-host hijack', () => {
  const homelab: FailoverInfraLike = {
    id: 'homelab',
    mode: 'control_plane',
    endpoint: 'http://192.168.50.95:8420',
    endpoints: [
      { kind: 'lan', url: 'http://192.168.50.95:8420', priority: 10 },
      { kind: 'tailscale', url: 'http://100.101.132.27:8420', priority: 20 },
    ],
    metadata: {
      daemon_endpoints: 'http://192.168.50.95:8420,http://100.101.132.27:8420',
    },
  };
  const laptop: FailoverInfraLike = {
    id: 'laptop-peer',
    mode: 'host_node',
    endpoint: 'http://100.101.132.99:8420',
  };

  // During a transient homelab stall, only homelab endpoints are eligible; laptop peer is never hijacked.
  const attachable = selectAttachableInfras([laptop, homelab], 'http://192.168.50.95:8420');
  assert.deepEqual(
    attachable.map((i) => i.id),
    ['homelab']
  );
  const probes = new Map([
    ['laptop-peer', { reachable: true, isDaemon: true, url: 'http://100.101.132.99:8420' }],
    ['homelab', { reachable: true, isDaemon: true, url: 'http://100.101.132.27:8420' }],
  ]);
  const winner = pickBestReachableAttachCandidate(attachable, probes);
  assert.equal(winner?.infra.id, 'homelab');
  assert.equal(winner?.race.url, 'http://100.101.132.27:8420');

  // Switching server URL preserves each host's independent cursor
  const initial = resolveInitialCursor({ lastSeenSeq: 172_577 }, 'http://192.168.50.95:8420');
  const switched = switchServerCursor(initial, 'http://127.0.0.1:8420');
  assert.equal(switched.changed, true);
  assert.equal(switched.lastSeenSeq, 0);
  const back = switchServerCursor(switched, 'http://192.168.50.95:8420');
  assert.equal(back.lastSeenSeq, 172_577);

  // Stale queue snapshot from a lagging reconnect cannot regress newer queue seq
  assert.equal(shouldAcceptQueueServerSeq(172_577, 172_570), true);
  assert.equal(shouldAcceptQueueServerSeq(172_565, 172_570), false);
});
