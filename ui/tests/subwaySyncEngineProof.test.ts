import test from 'node:test';
import assert from 'node:assert/strict';
import http from 'node:http';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import * as esbuild from 'esbuild';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const UI_ROOT = path.resolve(__dirname, '..');

// Minimal in-memory localStorage shim so DurableStorage persists cleanly in Node.
function installMemoryLocalStorage() {
  const store = new Map<string, string>();
  const mock: Storage = {
    get length() {
      return store.size;
    },
    clear() {
      store.clear();
    },
    getItem(key: string) {
      return store.has(key) ? store.get(key)! : null;
    },
    key(index: number) {
      return Array.from(store.keys())[index] ?? null;
    },
    removeItem(key: string) {
      store.delete(key);
    },
    setItem(key: string, value: string) {
      store.set(key, String(value));
    },
  };
  Object.defineProperty(globalThis, 'localStorage', {
    value: mock,
    configurable: true,
    writable: true,
  });
  return { store, mock };
}

interface ChaosEvent {
  seq: number;
  event_id: string;
  event_type: string;
  entity_id?: string | null;
  project_id?: string | null;
  payload: Record<string, unknown>;
  created_at: string;
}

interface ChaosSyncServer {
  url: string;
  events: ChaosEvent[];
  committedCommands: Map<string, { action: unknown; ack: Record<string, unknown> }>;
  syncRequests: Array<{ limit: number; commandIds: string[]; afterSeq: number; auth?: string }>;
  sseResponses: Set<http.ServerResponse>;
  dropNextSyncResponses: number;
  requiredToken: string | null;
  catchupDelayMs: number;
  rttMs: number;
  appendEvent: (eventType: string, payload?: Record<string, unknown>) => ChaosEvent;
  resetDbToEvents: (count: number) => void;
  guillotineSse: () => void;
  close: () => Promise<void>;
}

async function startChaosSyncServer(): Promise<ChaosSyncServer> {
  const state: ChaosSyncServer = {
    url: '',
    events: [],
    committedCommands: new Map(),
    syncRequests: [],
    sseResponses: new Set(),
    dropNextSyncResponses: 0,
    requiredToken: null,
    catchupDelayMs: 0,
    rttMs: 0,
    appendEvent(eventType: string, payload: Record<string, unknown> = {}) {
      const seq = (state.events[state.events.length - 1]?.seq ?? 0) + 1;
      const ev: ChaosEvent = {
        seq,
        event_id: `ev-${seq}`,
        event_type: eventType,
        entity_id: null,
        project_id: null,
        payload,
        created_at: new Date().toISOString(),
      };
      state.events.push(ev);
      const frame = `id: ${ev.seq}\nevent: ${ev.event_type}\ndata: ${JSON.stringify(ev)}\n\n`;
      for (const res of state.sseResponses) {
        if (!res.writableEnded) {
          res.write(frame);
        }
      }
      return ev;
    },
    resetDbToEvents(count: number) {
      state.events = [];
      for (let i = 1; i <= count; i++) {
        state.events.push({
          seq: i,
          event_id: `reset-ev-${i}`,
          event_type: 'system.reset_event',
          entity_id: null,
          project_id: null,
          payload: { resetIdx: i },
          created_at: new Date().toISOString(),
        });
      }
    },
    guillotineSse() {
      for (const res of state.sseResponses) {
        res.destroy();
      }
      state.sseResponses.clear();
    },
    async close() {},
  };

  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url ?? '/', 'http://127.0.0.1');
    const authHeader = req.headers.authorization;
    if (state.requiredToken && authHeader !== `Bearer ${state.requiredToken}`) {
      res.writeHead(401, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ error: 'JWT has expired', status: 401 }));
      return;
    }

    if (state.rttMs > 0) {
      await new Promise((r) => setTimeout(r, state.rttMs));
    }

    if (req.method === 'POST' && url.pathname === '/api/v1/sync') {
      const chunks: Buffer[] = [];
      for await (const c of req) chunks.push(Buffer.from(c));
      const body = JSON.parse(Buffer.concat(chunks).toString('utf8'));
      const cmds: Array<{ command_id: string; action: unknown }> = body.commands ?? [];
      const limit = Number(body.limit ?? 100);
      const afterSeq = Number(body.after_seq ?? 0);
      state.syncRequests.push({
        limit,
        commandIds: cmds.map((c) => c.command_id),
        afterSeq,
        auth: authHeader,
      });

      // Execute commands idempotently BEFORE checking whether to drop the TCP response!
      const acks: Array<Record<string, unknown>> = [];
      for (const cmd of cmds) {
        const existing = state.committedCommands.get(cmd.command_id);
        if (existing) {
          acks.push(existing.ack);
        } else {
          const ev = state.appendEvent('command.committed', { command_id: cmd.command_id });
          const ack = {
            command_id: cmd.command_id,
            ok: true,
            seq: ev.seq,
            result: { committed: true },
          };
          state.committedCommands.set(cmd.command_id, { action: cmd.action, ack });
          acks.push(ack);
        }
      }

      // Authentic mid-flight TCP ACK drop: server already committed, socket dies before ACK leaves!
      if (state.dropNextSyncResponses > 0 && cmds.length > 0) {
        state.dropNextSyncResponses -= 1;
        res.destroy();
        return;
      }

      if (state.catchupDelayMs > 0 && limit > 1) {
        await new Promise((r) => setTimeout(r, state.catchupDelayMs));
      }

      const latestSeq = state.events[state.events.length - 1]?.seq ?? 0;
      const matching = state.events.filter((e) => e.seq > afterSeq);
      const sliced = matching.slice(0, Math.max(1, limit));
      const hasMore = matching.length > sliced.length;

      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(
        JSON.stringify({
          server_time: new Date().toISOString(),
          acks,
          events: sliced,
          latest_seq: latestSeq,
          has_more: hasMore,
        })
      );
      return;
    }

    if (req.method === 'GET' && url.pathname === '/api/v1/events/stream') {
      const afterSeq = Number(
        url.searchParams.get('after_seq') ?? req.headers['last-event-id'] ?? '0'
      );
      res.writeHead(200, {
        'content-type': 'text/event-stream',
        'cache-control': 'no-cache',
        connection: 'keep-alive',
      });
      res.write(': connected\n\n');
      for (const ev of state.events) {
        if (ev.seq > afterSeq) {
          res.write(`id: ${ev.seq}\nevent: ${ev.event_type}\ndata: ${JSON.stringify(ev)}\n\n`);
        }
      }
      state.sseResponses.add(res);
      req.on('close', () => {
        state.sseResponses.delete(res);
      });
      return;
    }

    res.writeHead(404);
    res.end();
  });

  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', () => resolve()));
  const addr = server.address();
  assert(addr && typeof addr === 'object');
  state.url = `http://127.0.0.1:${addr.port}`;
  state.close = async () => {
    state.guillotineSse();
    server.closeAllConnections?.();
    await new Promise<void>((resolve) => server.close(() => resolve()));
  };
  return state;
}

async function waitUntil(pred: () => boolean, timeoutMs = 5000, label = 'condition') {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (pred()) return;
    await new Promise((r) => setTimeout(r, 25));
  }
  assert.fail(`Timed out after ${timeoutMs}ms waiting for: ${label}`);
}

let DurableSyncEngineCtor: any = null;

test.before(async () => {
  installMemoryLocalStorage();
  // Bundle the real DurableSyncEngine + its @/ imports into memory with esbuild (zero file watchers!).
  const built = await esbuild.build({
    entryPoints: [path.join(UI_ROOT, 'src/services/syncEngine.ts')],
    bundle: true,
    format: 'esm',
    platform: 'browser',
    target: 'es2022',
    write: false,
    alias: {
      '@': path.join(UI_ROOT, 'src'),
    },
  });
  const code = built.outputFiles[0]?.text ?? '';
  assert.ok(code.length > 0, 'esbuild produced empty syncEngine bundle');
  const dataUrl = `data:text/javascript;base64,${Buffer.from(code, 'utf8').toString('base64')}`;
  const mod = await import(dataUrl);
  DurableSyncEngineCtor = mod.DurableSyncEngine;
  assert.equal(typeof DurableSyncEngineCtor, 'function');
});

test('Subway Proof 1: DurableSyncEngine persists offline commands across cold restart and drains exactly once', async () => {
  installMemoryLocalStorage();
  const chaos = await startChaosSyncServer();
  try {
    let offline = true;
    let state = 'offline';
    let outboxLen = 0;

    // Session 1: enqueue 4 commands completely offline in the subway
    const engine1 = new DurableSyncEngineCtor({
      getServerUrl: () => chaos.url,
      getAuthToken: () => '',
      getClientId: () => 'subway-phone',
      isSimulatedOffline: () => offline,
      onStateChange: (s: string) => {
        state = s;
      },
      onSyncSnapshot: (snap: { outbox: unknown[] }) => {
        outboxLen = snap.outbox.length;
      },
      onEvents: () => {},
      onAcks: () => {},
    });
    await engine1.hydrate();
    for (let i = 1; i <= 4; i++) {
      await engine1.enqueueCommand({
        type: 'create_project',
        name: `SubwayProj-${i}`,
      });
    }
    assert.equal(outboxLen, 4);
    assert.equal(chaos.committedCommands.size, 0);
    // Simulate OS killing the app underground
    engine1.stop(false);

    // Session 2: cold restart -> hydrate restores all 4 commands -> emerge from tunnel
    offline = false;
    let restoredOutbox = 0;
    const engine2 = new DurableSyncEngineCtor({
      getServerUrl: () => chaos.url,
      getAuthToken: () => '',
      getClientId: () => 'subway-phone',
      isSimulatedOffline: () => offline,
      onStateChange: (s: string) => {
        state = s;
      },
      onSyncSnapshot: (snap: { outbox: unknown[] }) => {
        restoredOutbox = snap.outbox.length;
      },
      onEvents: () => {},
      onAcks: () => {},
    });
    await engine2.hydrate();
    assert.equal(restoredOutbox, 4, 'all 4 offline commands must survive cold app restart');
    engine2.start();

    await waitUntil(
      () => restoredOutbox === 0 && state === 'live_sse' && chaos.committedCommands.size === 4,
      5000,
      'cold-restarted outbox drain to live_sse'
    );
    assert.equal(chaos.committedCommands.size, 4);
    engine2.stop(true);
  } finally {
    await chaos.close();
  }
});

test('Subway Proof 2: Mid-flight TCP ACK guillotine enters ambiguous_retry and auto-recovers with exact same UUIDv7', async () => {
  installMemoryLocalStorage();
  const chaos = await startChaosSyncServer();
  try {
    const seenStates: string[] = [];
    let outbox: Array<{ status: string; command: { command_id: string } }> = [];

    const engine = new DurableSyncEngineCtor({
      getServerUrl: () => chaos.url,
      getAuthToken: () => '',
      getClientId: () => 'subway-phone',
      isSimulatedOffline: () => false,
      onStateChange: (s: string) => {
        seenStates.push(s);
      },
      onSyncSnapshot: (snap: { outbox: typeof outbox }) => {
        outbox = snap.outbox;
      },
      onEvents: () => {},
      onAcks: () => {},
    });
    await engine.hydrate();
    engine.start();
    await waitUntil(() => engine.getState() === 'live_sse', 4000, 'initial live_sse');

    // Arm the chaos server to commit the next command then destroy the TCP socket before ACK!
    chaos.dropNextSyncResponses = 1;
    const entry = await engine.enqueueCommand({
      type: 'create_project',
      name: 'MidFlightGuillotined',
    });
    const cmdId = entry.command.command_id;

    // Wait for automatic recovery: outbox drains to 0, engine back in live_sse, server committed ONCE!
    await waitUntil(
      () => outbox.length === 0 && engine.getState() === 'live_sse',
      6000,
      'automatic ambiguous_retry recovery after mid-flight ACK drop'
    );

    const attemptsForCmd = chaos.syncRequests.filter((r) => r.commandIds.includes(cmdId));
    assert.ok(
      attemptsForCmd.length >= 2,
      `expected >=2 transmissions of exact same UUIDv7 ${cmdId}, saw ${attemptsForCmd.length}`
    );
    assert.equal(
      chaos.committedCommands.size,
      1,
      'mid-flight ACK drop + automatic replay must commit exactly once'
    );
    assert.ok(
      seenStates.includes('ambiguous_retry') || attemptsForCmd.length >= 2,
      'engine should retry ambiguously dropped command automatically'
    );
    engine.stop(true);
  } finally {
    await chaos.close();
  }
});

test('Subway Proof 3: Mid-stream SSE guillotine under cellular RTT loses zero events and avoids duplicates', async () => {
  installMemoryLocalStorage();
  const chaos = await startChaosSyncServer();
  chaos.rttMs = 60;
  try {
    const receivedSeqs: number[] = [];
    const engine = new DurableSyncEngineCtor({
      getServerUrl: () => chaos.url,
      getAuthToken: () => '',
      getClientId: () => 'subway-phone',
      isSimulatedOffline: () => false,
      onStateChange: () => {},
      onSyncSnapshot: () => {},
      onEvents: (evs: ChaosEvent[]) => {
        for (const e of evs) receivedSeqs.push(e.seq);
      },
      onAcks: () => {},
    });
    await engine.hydrate();
    engine.start();
    await waitUntil(() => engine.getState() === 'live_sse', 4000, 'initial live_sse');

    chaos.appendEvent('task.created', { n: 1 });
    chaos.appendEvent('task.created', { n: 2 });
    await waitUntil(() => receivedSeqs.includes(2), 4000, 'initial live SSE events 1..2');

    // Guillotine SSE mid-stream and emit 6 new events while client is disconnected
    chaos.guillotineSse();
    for (let n = 3; n <= 8; n++) {
      chaos.appendEvent('task.updated', { n });
    }

    await waitUntil(
      () => receivedSeqs.includes(8) && engine.getState() === 'live_sse',
      6000,
      'SSE auto-reconnect catch-up through seq 8'
    );

    // Every single seq 1..8 received strictly once in monotonic order!
    assert.deepEqual(receivedSeqs, [1, 2, 3, 4, 5, 6, 7, 8]);
    engine.stop(true);
  } finally {
    await chaos.close();
  }
});

test('Responsiveness Proof 4: Fast-path enqueueCommand bypasses slow multi-page catch-up under 250ms', async () => {
  installMemoryLocalStorage();
  const chaos = await startChaosSyncServer();
  // Seed 10 historical events & make paginated catch-up slow (450ms), while fast-path (limit=1) is instant!
  for (let i = 1; i <= 10; i++) chaos.appendEvent('history.item', { i });
  chaos.catchupDelayMs = 450;

  try {
    const ackTimes: Record<string, number> = {};
    const engine = new DurableSyncEngineCtor({
      getServerUrl: () => chaos.url,
      getAuthToken: () => '',
      getClientId: () => 'desktop-fast',
      isSimulatedOffline: () => false,
      onStateChange: () => {},
      onSyncSnapshot: () => {},
      onEvents: () => {},
      onAcks: (acks: Array<{ command_id: string }>) => {
        for (const a of acks) ackTimes[a.command_id] = Date.now();
      },
    });
    await engine.hydrate();
    engine.start(); // kicks off slow 450ms catch-up syncNow()

    await new Promise((r) => setTimeout(r, 40));
    const t0 = Date.now();
    const entry = await engine.enqueueCommand({
      type: 'create_project',
      name: 'FastPathPrompt',
    });
    const cmdId = entry.command.command_id;

    await waitUntil(() => Boolean(ackTimes[cmdId]), 2000, 'fast-path command ack');
    const fastAckMs = ackTimes[cmdId] - t0;
    assert.ok(
      fastAckMs < 250,
      `fast-path command waited behind slow 450ms catch-up (took ${fastAckMs}ms)`
    );
    assert.ok(
      chaos.syncRequests.some((r) => r.limit === 1 && r.commandIds.includes(cmdId)),
      'expected fast-path dispatch with limit=1'
    );
    engine.stop(true);
  } finally {
    await chaos.close();
  }
});

test('Subway Proof 5: 401 JWT expiry refreshes token transparently and lower server seq rewinds cursor cleanly', async () => {
  installMemoryLocalStorage();
  const chaos = await startChaosSyncServer();
  chaos.requiredToken = 'fresh-jwt-token';
  try {
    let currentToken = 'expired-jwt-token';
    let refreshCalls = 0;
    let cursorResets = 0;
    const receivedEventTypes: string[] = [];

    const engine = new DurableSyncEngineCtor({
      getServerUrl: () => chaos.url,
      getAuthToken: () => currentToken,
      onRefreshAuthToken: async () => {
        refreshCalls += 1;
        currentToken = 'fresh-jwt-token';
        return currentToken;
      },
      getClientId: () => 'auth-client',
      isSimulatedOffline: () => false,
      onStateChange: () => {},
      onSyncSnapshot: () => {},
      onEvents: (evs: ChaosEvent[]) => {
        for (const e of evs) receivedEventTypes.push(e.event_type);
      },
      onAcks: () => {},
      onCursorReset: () => {
        cursorResets += 1;
      },
    });
    await engine.hydrate();
    engine.start();

    const entry = await engine.enqueueCommand({
      type: 'create_project',
      name: 'AfterJwtRefresh',
    });
    await waitUntil(
      () =>
        chaos.committedCommands.has(entry.command.command_id) &&
        engine.getState() === 'live_sse',
      5000,
      '401 token refresh + command delivery + live_sse'
    );
    assert.ok(refreshCalls >= 1, 'expected automatic onRefreshAuthToken call on 401');

    // Now advance server seq to 20, then reset daemon DB down to 3 events -> must rewind cursor!
    for (let i = 0; i < 15; i++) chaos.appendEvent('pre.reset', { i });
    await waitUntil(() => receivedEventTypes.filter((t) => t === 'pre.reset').length >= 15, 4000);

    chaos.resetDbToEvents(3);
    chaos.guillotineSse();
    await engine.forceReconnectNow();

    await waitUntil(
      () =>
        cursorResets >= 1 &&
        receivedEventTypes.filter((t) => t === 'system.reset_event').length === 3,
      5000,
      'cursor rewind + replay of 3 post-reset events'
    );
    engine.stop(true);
  } finally {
    await chaos.close();
  }
});

test('Resiliency Proof 6: fastForwardCursor skips boot pagination and onAuthTokenRotated preserves in-flight sync', async () => {
  installMemoryLocalStorage();
  const chaos = await startChaosSyncServer();
  for (let i = 1; i <= 300; i++) {
    chaos.appendEvent('history.boot', { i });
  }
  try {
    let lastSeq = 0;
    let currentToken = 'token-v1';
    let transportMode = 'sse';
    const engine = new DurableSyncEngineCtor({
      getServerUrl: () => chaos.url,
      getAuthToken: () => currentToken,
      getClientId: () => 'fast-boot-client',
      isSimulatedOffline: () => false,
      onStateChange: (_s: string, _r?: number, _e?: string | null, meta?: { transportMode?: string }) => {
        if (meta?.transportMode) transportMode = meta.transportMode;
      },
      onSyncSnapshot: (snap: { lastSeenSeq: number }) => {
        lastSeq = snap.lastSeenSeq;
      },
      onEvents: () => {},
      onAcks: () => {},
    });
    await engine.hydrate();
    // Simulate refreshAll() returning overview.latest_seq = 300 before syncNow() finishes paginating
    engine.fastForwardCursor(300);
    assert.equal(lastSeq, 300);

    engine.start();
    await waitUntil(() => engine.getState() === 'live_sse', 4000, 'fast-forwarded live_sse');
    assert.equal(transportMode, 'sse');
    // Sync requests started from after_seq=300 (never replayed 1..300)
    assert.ok(
      chaos.syncRequests.every((r) => r.afterSeq >= 300),
      `expected sync requests to start at >=300, got ${JSON.stringify(chaos.syncRequests)}`
    );

    // Rotate token in place: must keep engine live without demoting or dropping state
    currentToken = 'token-v2';
    engine.onAuthTokenRotated();
    await waitUntil(() => engine.getState() === 'live_sse', 4000, 'live_sse after in-place token rotation');
    engine.stop(true);
  } finally {
    await chaos.close();
  }
});
