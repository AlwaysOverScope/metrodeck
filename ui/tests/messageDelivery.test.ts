import test from 'node:test';
import assert from 'node:assert/strict';
import {
  buildChatFeedQueueNorms,
  findOrphanedOutboxPrompts,
  loadPersistedLocalPending,
  normalizePendingBubbleId,
  resolveBubbleDeliveryStage,
  savePersistedLocalPending,
} from '../src/utils/messageDelivery.ts';
import { pendingPromptDisposition } from '../src/utils/pendingPromptLifecycle.ts';
import { isLocalPendingRepresentedInQueue } from '../src/utils/chatQueueDedup.ts';
import { transcriptHasCommand } from '../src/utils/promptIdentity.ts';

test('sending a message while online NEVER vanishes into the void while in app.outbox', () => {
  // Reproduces the exact bug: user sends "hello" on an idle session; it enters app.outbox
  // (`queued` / `in_flight`), server queue is empty, and offline Queue Tray has 0 items.
  const queueNorms = buildChatFeedQueueNorms({
    serverQueue: [],
    visibleTrayOfflinePrompts: [],
  });
  const queuedInTray = isLocalPendingRepresentedInQueue('hello', queueNorms);
  assert.equal(queuedInTray, false, 'online in-flight outbox send must NOT be treated as in queue tray');

  const disposition = pendingPromptDisposition({
    reflected: false,
    queued: queuedInTray,
    ageMs: 50,
    accepted: false,
    inOutbox: true,
    turnActive: false,
  });
  assert.equal(disposition, 'pending');

  const stage = resolveBubbleDeliveryStage({
    disposition,
    accepted: false,
    outboxStatus: 'in_flight',
    isOffline: false,
  });
  assert.equal(stage, 'sending', 'user immediately sees sending… on their bubble instead of a void');
});

test('full happy-path lifecycle transitions sending -> delivered -> settled with zero duplication', () => {
  const cmdId = 'cmd-abc-123';

  // 1. In-flight to daemon
  assert.equal(
    resolveBubbleDeliveryStage({
      disposition: 'pending',
      accepted: false,
      outboxStatus: 'in_flight',
      isOffline: false,
    }),
    'sending'
  );

  // 2. Daemon acked; waiting for tmux/ACP to echo into transcript
  assert.equal(
    resolveBubbleDeliveryStage({
      disposition: 'pending',
      accepted: true,
      outboxStatus: null,
      isOffline: false,
    }),
    'sent'
  );

  // 3. Backend stamps `command_id` on transcript message -> settles by identity (0 duplicates!)
  const transcript = [{ role: 'user', text: 'hello', command_id: cmdId }];
  assert.equal(transcriptHasCommand(transcript, cmdId), true);
  const settledDisp = pendingPromptDisposition({
    reflected: transcriptHasCommand(transcript, cmdId),
    queued: false,
    ageMs: 600,
    accepted: true,
    inOutbox: false,
  });
  assert.equal(settledDisp, 'settled');
  assert.equal(
    resolveBubbleDeliveryStage({
      disposition: settledDisp,
      accepted: true,
      outboxStatus: null,
    }),
    null
  );
});

test('subway blackout & mid-flight drop show honest queued_offline and verifying stages', () => {
  assert.equal(
    resolveBubbleDeliveryStage({
      disposition: 'pending',
      accepted: false,
      outboxStatus: 'queued',
      isOffline: true,
    }),
    'queued_offline'
  );

  assert.equal(
    resolveBubbleDeliveryStage({
      disposition: 'pending',
      accepted: false,
      outboxStatus: 'ambiguous_retry',
      isOffline: false,
    }),
    'verifying'
  );
});

test('daemon rejection or outbox failure surfaces failed stage immediately and never drops message', () => {
  assert.equal(
    resolveBubbleDeliveryStage({
      disposition: 'pending',
      accepted: false,
      outboxStatus: null,
      failedError: 'Session is stopped',
    }),
    'failed'
  );

  assert.equal(
    resolveBubbleDeliveryStage({
      disposition: 'settled', // even if something else tried to settle it, explicit failure wins
      accepted: false,
      outboxStatus: 'failed',
      failedError: 'HTTP 500',
    }),
    'failed'
  );
});

test('server-queued follow-ups suppress optimistic bubble so message lives ONLY in Queue Tray', () => {
  const queueNorms = buildChatFeedQueueNorms({
    serverQueue: [{ prompt: 'follow up task' }],
    visibleTrayOfflinePrompts: [],
  });
  const queued = isLocalPendingRepresentedInQueue('follow up task', queueNorms);
  assert.equal(queued, true);

  const disp = pendingPromptDisposition({
    reflected: false,
    queued,
    ageMs: 100,
    accepted: true,
  });
  assert.equal(disp, 'settled');
  assert.equal(resolveBubbleDeliveryStage({ disposition: disp, accepted: true }), null);
});

test('orphaned outbox prompts after reload or failure are recovered without duplicating local or transcript copies', () => {
  const recovered = findOrphanedOutboxPrompts({
    entityId: 'ag-1',
    outboxPrompts: [
      // Already in localPending by commandId -> must NOT duplicate
      {
        commandId: 'cmd-local',
        agentId: 'ag-1',
        prompt: 'already local',
        queuedAt: '2026-12-16T00:00:00Z',
        status: 'in_flight',
      },
      // Already echoed in transcript by commandId -> must NOT duplicate
      {
        commandId: 'cmd-echoed',
        agentId: 'ag-1',
        prompt: 'already echoed',
        queuedAt: '2026-12-16T00:00:01Z',
        status: 'ambiguous_retry',
      },
      // Rendered in offline Queue Tray -> must NOT duplicate
      {
        commandId: 'cmd-tray',
        agentId: 'ag-1',
        prompt: 'in queue tray',
        queuedAt: '2026-12-16T00:00:02Z',
        status: 'queued',
      },
      // Orphaned after page reload while in_flight -> MUST recover!
      {
        commandId: 'cmd-reloaded',
        agentId: 'ag-1',
        prompt: 'sent right before reload',
        queuedAt: '2026-12-16T00:00:03Z',
        status: 'ambiguous_retry',
      },
      // Failed outbox entry -> MUST recover with failed status!
      {
        commandId: 'cmd-failed',
        agentId: 'ag-1',
        prompt: 'never lose this prompt',
        queuedAt: '2026-12-16T00:00:04Z',
        status: 'failed',
        lastError: 'Daemon offline',
      },
      // Different agent -> ignore
      {
        commandId: 'cmd-other',
        agentId: 'ag-2',
        prompt: 'other session',
        queuedAt: '2026-12-16T00:00:05Z',
        status: 'in_flight',
      },
    ],
    localPending: [{ id: 'lp-1', text: 'already local', commandId: 'cmd-local' }],
    queueTrayNorms: new Set(['in queue tray']),
    transcriptMessages: [{ role: 'user', command_id: 'cmd-echoed' }],
  });

  assert.deepEqual(
    recovered.map((r) => r.commandId),
    ['cmd-reloaded', 'cmd-failed']
  );
});

test('findOrphanedOutboxPrompts recognizes unstamped text echoes and filters out stranded entries', () => {
  const recovered = findOrphanedOutboxPrompts({
    entityId: 'ag-1',
    activeServerUrl: 'http://192.168.1.10:8420',
    outboxPrompts: [
      // Echoed in transcript WITHOUT command_id -> text-echo fallback suppresses orphan!
      {
        commandId: 'cmd-echoed-by-text',
        agentId: 'ag-1',
        prompt: 'Check auth.ts\nFix token expiry',
        queuedAt: '2026-12-16T00:00:10Z',
        status: 'ambiguous_retry',
        serverOrigin: 'http://192.168.1.10:8420',
      },
      // Stranded against a different server origin -> filtered out of feed!
      {
        commandId: 'cmd-stranded-origin',
        agentId: 'ag-1',
        prompt: 'sent to another machine',
        queuedAt: '2026-12-16T00:00:11Z',
        status: 'queued',
        serverOrigin: 'http://10.0.0.99:8420',
      },
      // Precomputed stranded flag -> filtered out!
      {
        commandId: 'cmd-stranded-flag',
        agentId: 'ag-1',
        prompt: 'precomputed stranded',
        queuedAt: '2026-12-16T00:00:12Z',
        status: 'failed',
        stranded: true,
      },
      // Genuine un-echoed entry for active server -> recovered!
      {
        commandId: 'cmd-real-orphan',
        agentId: 'ag-1',
        prompt: 'still waiting for delivery',
        queuedAt: '2026-12-16T00:00:13Z',
        status: 'ambiguous_retry',
        serverOrigin: 'http://192.168.1.10:8420',
      },
    ],
    localPending: [],
    queueTrayNorms: new Set(),
    transcriptMessages: [
      {
        id: 'u-1',
        role: 'user',
        text: 'Check auth.ts Fix token expiry',
        created_at: '2026-12-16T00:00:05Z', // within 30s clock-skew slack
      },
    ],
  });

  assert.deepEqual(
    recovered.map((r) => r.commandId),
    ['cmd-real-orphan']
  );
});

test('PersistedPendingPrompt roundtrips accepted flag and isolates per serverUrl', () => {
  const store = new Map<string, string>();
  const origSessionStorage = (globalThis as { sessionStorage?: unknown }).sessionStorage;
  (globalThis as { sessionStorage?: unknown }).sessionStorage = {
    getItem: (k: string) => store.get(k) ?? null,
    setItem: (k: string, v: string) => store.set(k, v),
    removeItem: (k: string) => store.delete(k),
  };
  try {
    savePersistedLocalPending('http://server-a:8420', {
      'ag-1': [
        {
          id: 'local-1',
          text: 'hello',
          createdAt: '2026-12-20T00:00:00Z',
          sentAt: Date.now(),
          afterServerTs: null,
          commandId: 'cmd-1',
          accepted: true,
        },
      ],
    });
    const loadedA = loadPersistedLocalPending('http://server-a:8420');
    const loadedB = loadPersistedLocalPending('http://server-b:8420');
    assert.equal(loadedA['ag-1']?.[0]?.accepted, true);
    assert.equal(loadedA['ag-1']?.[0]?.commandId, 'cmd-1');
    assert.deepEqual(loadedB, {});
  } finally {
    (globalThis as { sessionStorage?: unknown }).sessionStorage = origSessionStorage;
  }
});

test('normalizePendingBubbleId strips #seg-N suffix and extracts outbox commandId', () => {
  assert.deepEqual(normalizePendingBubbleId('local-q-123#seg-2'), {
    baseId: 'local-q-123',
    outboxCommandId: null,
  });
  assert.deepEqual(normalizePendingBubbleId('outbox-bubble:cmd-99#seg-1'), {
    baseId: 'outbox-bubble:cmd-99',
    outboxCommandId: 'cmd-99',
  });
  assert.deepEqual(normalizePendingBubbleId('outbox-bubble:cmd-42'), {
    baseId: 'outbox-bubble:cmd-42',
    outboxCommandId: 'cmd-42',
  });
});
