import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import {
  demoteInFlightToAmbiguous,
  filterDeliverableOutboxEntries,
  formatOutboxOriginHost,
  hasActiveServerAmbiguousOutbox,
  isOutboxEntryStranded,
  reconcileUnacknowledgedInFlight,
  shouldShowOutboxEntryInQueueTray,
  type OutboxEntryLike,
} from '../src/utils/syncReconcile.ts';

function mkEntry(
  id: string,
  status: OutboxEntryLike['status'],
  serverOrigin?: string
): OutboxEntryLike {
  return {
    command: { command_id: id },
    status,
    serverOrigin,
  };
}

test('isOutboxEntryStranded detects origin mismatch without ever re-homing', () => {
  const lanEntry = mkEntry('cmd-1', 'ambiguous_retry', 'http://192.168.50.95:8420/');
  assert.equal(isOutboxEntryStranded(lanEntry, 'http://192.168.50.95:8420'), false);
  assert.equal(isOutboxEntryStranded(lanEntry, 'HTTP://192.168.50.95:8420///'), false);
  assert.equal(isOutboxEntryStranded(lanEntry, 'http://100.70.189.55:8420'), true);
  assert.equal(isOutboxEntryStranded(lanEntry, 'http://127.0.0.1:8420'), true);

  // Legacy entries without serverOrigin are not treated as stranded
  const legacyEntry = mkEntry('cmd-2', 'ambiguous_retry');
  assert.equal(isOutboxEntryStranded(legacyEntry, 'http://100.70.189.55:8420'), false);
  assert.equal(formatOutboxOriginHost('http://192.168.50.95:8420/'), '192.168.50.95:8420');
});

test('filterDeliverableOutboxEntries excludes stranded entries instead of auto-re-homing them', () => {
  const active = 'http://100.70.189.55:8420';
  const outbox = [
    mkEntry('cmd-stranded-ambig', 'ambiguous_retry', 'http://192.168.50.95:8420'),
    mkEntry('cmd-stranded-queued', 'queued', 'http://127.0.0.1:8420'),
    mkEntry('cmd-active-ambig', 'ambiguous_retry', 'http://100.70.189.55:8420/'),
    mkEntry('cmd-active-queued', 'queued', 'http://100.70.189.55:8420'),
    mkEntry('cmd-failed', 'failed', 'http://100.70.189.55:8420'),
    mkEntry('cmd-inflight', 'in_flight', 'http://100.70.189.55:8420'),
  ];

  const deliverable = filterDeliverableOutboxEntries(outbox, active);
  assert.deepEqual(
    deliverable.map((e) => e.command.command_id),
    ['cmd-active-ambig', 'cmd-active-queued']
  );
});

test('hasActiveServerAmbiguousOutbox ignores stranded entries from another server', () => {
  const outbox = [
    mkEntry('cmd-stranded', 'ambiguous_retry', 'http://192.168.50.95:8420'),
  ];
  assert.equal(hasActiveServerAmbiguousOutbox(outbox, 'http://100.70.189.55:8420'), false);
  assert.equal(hasActiveServerAmbiguousOutbox(outbox, 'http://192.168.50.95:8420'), true);
});

test('demoteInFlightToAmbiguous recovers entries aborted by forceReconnectNow', () => {
  const outbox = [
    mkEntry('cmd-1', 'in_flight', 'http://192.168.50.95:8420'),
    mkEntry('cmd-2', 'queued', 'http://192.168.50.95:8420'),
    mkEntry('cmd-3', 'failed', 'http://192.168.50.95:8420'),
  ];
  const demoted = demoteInFlightToAmbiguous(outbox);
  assert.deepEqual(
    demoted.map((e) => e.command.command_id),
    ['cmd-1']
  );
  assert.equal(outbox[0].status, 'ambiguous_retry');
  assert.equal(outbox[1].status, 'queued');
  assert.equal(outbox[2].status, 'failed');

  // After demotion, the entry is immediately eligible for the next flush on the same server
  const nextFlush = filterDeliverableOutboxEntries(outbox, 'http://192.168.50.95:8420');
  assert.deepEqual(
    nextFlush.map((e) => e.command.command_id),
    ['cmd-1', 'cmd-2']
  );
});

test('reconcileUnacknowledgedInFlight demotes sent commands omitted from server acks', () => {
  const outbox = [
    mkEntry('cmd-unacked', 'in_flight', 'http://192.168.50.95:8420'),
    mkEntry('cmd-other-inflight', 'in_flight', 'http://192.168.50.95:8420'),
  ];
  const unacked = reconcileUnacknowledgedInFlight(outbox, new Set(['cmd-unacked']));
  assert.deepEqual(
    unacked.map((e) => e.command.command_id),
    ['cmd-unacked']
  );
  assert.equal(outbox[0].status, 'ambiguous_retry');
  assert.match(outbox[0].lastError ?? '', /did not acknowledge/i);
  assert.equal(outbox[1].status, 'in_flight');
});

test('shouldShowOutboxEntryInQueueTray always surfaces stranded entries for explicit discard', () => {
  assert.equal(
    shouldShowOutboxEntryInQueueTray({
      status: 'queued',
      attempts: 0,
      queuedAtMs: Date.now(),
      isDisconnected: false,
      isSyncing: false,
      nowMs: Date.now(),
      isStranded: true,
    }),
    true
  );
});

test('syncEngine, AeOutboxDrawer, and WorkView expose explicit discard for ambiguous_retry and stranded entries', () => {
  const uiRoot = path.resolve(import.meta.dirname, '..');
  const syncEngineSrc = fs.readFileSync(path.join(uiRoot, 'src/services/syncEngine.ts'), 'utf8');
  const drawerSrc = fs.readFileSync(path.join(uiRoot, 'src/components/AeOutboxDrawer.vue'), 'utf8');
  const workViewSrc = fs.readFileSync(path.join(uiRoot, 'src/views/WorkView.vue'), 'utf8');

  assert.match(syncEngineSrc, /async discardOutboxCommand\(commandId: string\): Promise<boolean>/);
  assert.match(syncEngineSrc, /demoteInFlightToAmbiguous\(this\.outbox\)/);
  assert.match(syncEngineSrc, /reconcileUnacknowledgedInFlight\(this\.outbox, sentCommandIds\)/);

  assert.match(drawerSrc, /isOutboxEntryStranded/);
  assert.match(drawerSrc, /app\.discardOutboxCommand\(entry\.command\.command_id\)/);
  assert.match(drawerSrc, /will not auto-send to this server/i);

  assert.match(workViewSrc, /app\.discardOutboxCommand\(item\.outboxCommandId\)/);
  assert.match(workViewSrc, /qItem\.outboxStranded/);
});
