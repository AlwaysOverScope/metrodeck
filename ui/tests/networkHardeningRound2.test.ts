import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import * as esbuild from 'esbuild';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const UI_ROOT = path.resolve(__dirname, '..');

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

async function bundleModule<T = any>(relPath: string): Promise<T> {
  const built = await esbuild.build({
    entryPoints: [path.join(UI_ROOT, relPath)],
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
  const dataUrl = `data:text/javascript;base64,${Buffer.from(code, 'utf8').toString('base64')}`;
  return (await import(dataUrl)) as T;
}

async function waitUntil(pred: () => boolean, timeoutMs = 4000, label = 'condition') {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (pred()) return;
    await new Promise((r) => setTimeout(r, 20));
  }
  assert.fail(`Timed out after ${timeoutMs}ms waiting for: ${label}`);
}

let endpointRaceMod: any;
let apiMod: any;
let driveSyncMod: any;
let syncEngineMod: any;

test.before(async () => {
  installMemoryLocalStorage();
  [endpointRaceMod, apiMod, driveSyncMod, syncEngineMod] = await Promise.all([
    bundleModule('src/services/endpointRace.ts'),
    bundleModule('src/services/api.ts'),
    bundleModule('src/services/driveSync.ts'),
    bundleModule('src/services/syncEngine.ts'),
  ]);
});

test('P2-1: isSafeBearerEndpoint and isRawPrivateIpHttpUrl reject Alibaba 100.100.100.200 and AWS IPv6 fd00:ec2::254 metadata IPs', () => {
  const { isSafeBearerEndpoint, isRawPrivateIpHttpUrl } = endpointRaceMod;

  const blocked = [
    'http://100.100.100.200:8420',
    'http://100.100.100.200/latest/meta-data/',
    'https://100.100.100.200:8420',
    'http://[::ffff:100.100.100.200]:8420',
    'http://[fd00:ec2::254]/latest/meta-data/',
    'https://[fd00:ec2::254]/latest/meta-data/',
    'http://[FD00:0EC2:0000:0000:0000:0000:0000:0254]:8420',
    'http://[fd00:ec2:0:0:0:0:0:254]/',
    'http://169.254.169.254/latest/meta-data/',
    'https://169.254.169.254/latest/meta-data/',
  ];
  for (const url of blocked) {
    assert.equal(isSafeBearerEndpoint(url), false, `isSafeBearerEndpoint must reject ${url}`);
    assert.equal(isRawPrivateIpHttpUrl(url), false, `isRawPrivateIpHttpUrl must reject ${url}`);
  }

  // Genuine Tailscale CGNAT, RFC1918 LAN, and IPv6 ULA remain allowed
  const allowedPrivateHttp = [
    'http://100.101.132.27:8420',
    'http://192.168.50.95:8420',
    'http://10.0.0.15:8420',
    'http://[fd7a:115c:a1e0::1]:8420',
  ];
  for (const url of allowedPrivateHttp) {
    assert.equal(isSafeBearerEndpoint(url), true, `isSafeBearerEndpoint must allow ${url}`);
    assert.equal(isRawPrivateIpHttpUrl(url), true, `isRawPrivateIpHttpUrl must allow ${url}`);
  }
});

test('P0-1: AeApiClient and DurableSyncEngine attach X-MetroDeck-Loopback-Token on loopback only', async () => {
  const seenHeaders: Array<{ path: string; loopback: string | undefined; auth: string | undefined }> = [];
  const sseResponses = new Set<http.ServerResponse>();

  const server = http.createServer((req, res) => {
    const url = new URL(req.url ?? '/', 'http://127.0.0.1');
    seenHeaders.push({
      path: url.pathname,
      loopback: req.headers['x-metrodeck-loopback-token'] as string | undefined,
      auth: req.headers.authorization,
    });
    if (url.pathname === '/health') {
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ ok: true, service: 'metrodeck' }));
      return;
    }
    if (url.pathname === '/api/v1/sync') {
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(
        JSON.stringify({
          server_time: new Date().toISOString(),
          acks: [],
          events: [],
          latest_seq: 1,
          has_more: false,
        })
      );
      return;
    }
    if (url.pathname === '/api/v1/events/stream') {
      res.writeHead(200, {
        'content-type': 'text/event-stream',
        'cache-control': 'no-cache',
      });
      res.write(': ok\n\n');
      sseResponses.add(res);
      req.on('close', () => sseResponses.delete(res));
      return;
    }
    res.writeHead(404);
    res.end();
  });

  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', () => resolve()));
  const addr = server.address() as { port: number };
  const baseUrl = `http://127.0.0.1:${addr.port}`;

  try {
    const client = new apiMod.AeApiClient(() => ({
      baseUrl,
      authToken: 'tok-abc',
      loopbackToken: 'lb-secret-123',
    }));
    await client.health();
    const healthCall = seenHeaders.find((h) => h.path === '/health');
    assert.equal(healthCall?.loopback, 'lb-secret-123');
    assert.equal(healthCall?.auth, 'Bearer tok-abc');

    // Verify loopback token is NEVER sent to non-localhost URLs
    const origFetch = globalThis.fetch;
    let leakedHeader: string | null = null;
    globalThis.fetch = (async (_input: any, init?: RequestInit) => {
      const hdrs = new Headers(init?.headers);
      leakedHeader = hdrs.get('x-metrodeck-loopback-token');
      return new Response(JSON.stringify({ ok: true }), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      });
    }) as typeof fetch;
    try {
      const remoteClient = new apiMod.AeApiClient(() => ({
        baseUrl: 'http://192.168.50.95:8420',
        authToken: 'tok-abc',
        loopbackToken: 'lb-secret-123',
      }));
      await remoteClient.health();
      assert.equal(leakedHeader, null);
    } finally {
      globalThis.fetch = origFetch;
    }

    // DurableSyncEngine attaches X-MetroDeck-Loopback-Token on both /api/v1/sync and /api/v1/events/stream
    let live = false;
    const engine = new syncEngineMod.DurableSyncEngine({
      getServerUrl: () => baseUrl,
      getAuthToken: () => 'tok-abc',
      getLoopbackToken: () => 'lb-secret-123',
      getClientId: () => 'client-test',
      isSimulatedOffline: () => false,
      onStateChange: (st: string) => {
        if (st === 'live_sse') live = true;
      },
      onSyncSnapshot: () => {},
      onEvents: () => {},
      onAcks: () => {},
    });
    try {
      engine.start();
      await waitUntil(() => live, 3000, 'engine live_sse');
      const syncCall = seenHeaders.find((h) => h.path === '/api/v1/sync');
      const sseCall = seenHeaders.find((h) => h.path === '/api/v1/events/stream');
      assert.equal(syncCall?.loopback, 'lb-secret-123');
      assert.equal(sseCall?.loopback, 'lb-secret-123');
    } finally {
      engine.stop(true);
    }
  } finally {
    for (const r of sseResponses) r.destroy();
    server.closeAllConnections?.();
    await new Promise<void>((resolve) => server.close(() => resolve()));
  }
});

test('P1-7: enrollDeviceSession & revokeDeviceSession use transportAwareFetch on Android raw private IPs, and sibling lookup survives LAN<->Tailscale failover', async () => {
  localStorage.clear();
  const {
    enrollDeviceSession,
    revokeDeviceSession,
    loadDeviceSession,
    saveDeviceSession,
    clearDeviceSession,
  } = driveSyncMod;

  const invokedCalls: Array<{ cmd: string; req: any }> = [];
  const prevWindow = (globalThis as any).window;
  const prevNavigator = (globalThis as any).navigator;
  const prevFetch = globalThis.fetch;

  Object.defineProperty(globalThis, 'navigator', {
    value: { userAgent: 'Mozilla/5.0 (Linux; Android 14; Pixel 8)' },
    configurable: true,
    writable: true,
  });
  Object.defineProperty(globalThis, 'window', {
    value: {
      __TAURI_INTERNALS__: {
        invoke: async (cmd: string, args: any) => {
          invokedCalls.push({ cmd, req: args?.req });
          if (args?.req?.url?.endsWith('/api/v1/auth/device-session')) {
            return {
              status: 200,
              ok: true,
              content_type: 'application/json',
              body: JSON.stringify({
                ok: true,
                session_id: 'sess-homelab-1',
                access_token: 'mdk_ds_initial_1',
                refresh_token: 'mdk_dr_initial_1',
                expires_in: 86400,
                refresh_expires_in: 30 * 86400,
              }),
            };
          }
          return { status: 200, ok: true, content_type: 'application/json', body: '{"ok":true}' };
        },
      },
    },
    configurable: true,
    writable: true,
  });
  globalThis.fetch = (async () => {
    throw new Error('Raw fetch() must NOT be called for Android private IP device session');
  }) as typeof fetch;

  try {
    const lanUrl = 'http://192.168.50.95:8420';
    const tsUrl = 'http://100.101.132.27:8420';

    const enrolled = await enrollDeviceSession(lanUrl, 'eyJ.oidc.tok', 'cli-1', 'Pixel 8');
    assert.ok(enrolled);
    assert.equal(enrolled.accessToken, 'mdk_ds_initial_1');
    assert.equal(invokedCalls.length, 1);
    assert.equal(invokedCalls[0].cmd, 'mobile_private_http_fetch');
    assert.equal(invokedCalls[0].req.url, `${lanUrl}/api/v1/auth/device-session`);

    // Failover LAN -> Tailscale finds & re-associates the stored 30-day session
    const foundOnTs = loadDeviceSession(tsUrl, [lanUrl]);
    assert.ok(foundOnTs);
    assert.equal(foundOnTs.sessionId, 'sess-homelab-1');
    assert.equal(foundOnTs.accessToken, 'mdk_ds_initial_1');
    assert.equal(foundOnTs.serverOrigin, tsUrl);

    // Subsequent direct lookup on Tailscale hits immediately without fallbacks
    assert.equal(loadDeviceSession(tsUrl)?.accessToken, 'mdk_ds_initial_1');

    // Rotating the session on Tailscale keeps LAN sibling entry synchronized (prevents stale refresh replay)
    saveDeviceSession(tsUrl, {
      ...foundOnTs,
      accessToken: 'mdk_ds_rotated_2',
      refreshToken: 'mdk_dr_rotated_2',
    });
    assert.equal(loadDeviceSession(lanUrl)?.refreshToken, 'mdk_dr_rotated_2');
    assert.equal(loadDeviceSession(tsUrl)?.refreshToken, 'mdk_dr_rotated_2');

    // Revoking on Tailscale routes through transportAwareFetch and clears both sibling origins
    await revokeDeviceSession(tsUrl, [lanUrl]);
    assert.equal(invokedCalls.length, 2);
    assert.equal(invokedCalls[1].cmd, 'mobile_private_http_fetch');
    assert.equal(invokedCalls[1].req.url, `${tsUrl}/api/v1/auth/device-session/revoke`);
    assert.equal(loadDeviceSession(tsUrl), null);
    assert.equal(loadDeviceSession(lanUrl), null);

    // Extra sanity: clearDeviceSession clears sibling sessionId entries
    saveDeviceSession(lanUrl, { ...foundOnTs, serverOrigin: lanUrl });
    loadDeviceSession(tsUrl, [lanUrl]);
    clearDeviceSession(lanUrl);
    assert.equal(loadDeviceSession(tsUrl), null);
  } finally {
    globalThis.fetch = prevFetch;
    Object.defineProperty(globalThis, 'window', {
      value: prevWindow,
      configurable: true,
      writable: true,
    });
    Object.defineProperty(globalThis, 'navigator', {
      value: prevNavigator,
      configurable: true,
      writable: true,
    });
  }
});

test('P1-5: healthy in-flight /api/v1/sync is NOT aborted on window focus / handleResume(false)', async () => {
  localStorage.clear();
  let syncCallCount = 0;
  let releaseFirstSync: (() => void) | null = null;
  const sseResponses = new Set<http.ServerResponse>();

  const server = http.createServer((req, res) => {
    const url = new URL(req.url ?? '/', 'http://127.0.0.1');
    if (url.pathname === '/api/v1/sync') {
      syncCallCount += 1;
      const sendOk = () => {
        if (res.writableEnded || req.destroyed) return;
        res.writeHead(200, { 'content-type': 'application/json' });
        res.end(
          JSON.stringify({
            server_time: new Date().toISOString(),
            acks: [],
            events: [],
            latest_seq: 1,
            has_more: false,
          })
        );
      };
      if (syncCallCount === 1) {
        releaseFirstSync = sendOk;
      } else {
        sendOk();
      }
      return;
    }
    if (url.pathname === '/api/v1/events/stream') {
      res.writeHead(200, { 'content-type': 'text/event-stream' });
      res.write(': ok\n\n');
      sseResponses.add(res);
      req.on('close', () => sseResponses.delete(res));
      return;
    }
    res.writeHead(404);
    res.end();
  });

  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', () => resolve()));
  const addr = server.address() as { port: number };
  const baseUrl = `http://127.0.0.1:${addr.port}`;

  const states: string[] = [];
  const engine = new syncEngineMod.DurableSyncEngine({
    getServerUrl: () => baseUrl,
    getAuthToken: () => '',
    getClientId: () => 'client-focus',
    isSimulatedOffline: () => false,
    onStateChange: (st: string) => states.push(st),
    onSyncSnapshot: () => {},
    onEvents: () => {},
    onAcks: () => {},
  });

  try {
    engine.start();
    await waitUntil(() => releaseFirstSync !== null, 2000, 'first sync in flight');
    assert.equal(syncCallCount, 1);

    // Simulate user alt-tabbing back (handleResume(false)) while sync is active & healthy (< 30s)
    engine.handleResume(false);
    await new Promise((r) => setTimeout(r, 80));

    // Must NOT have aborted the first sync or triggered a second /api/v1/sync or flashed ambiguous_retry
    assert.equal(syncCallCount, 1);
    assert.equal(states.includes('ambiguous_retry'), false);
    assert.equal(states.includes('reconnecting'), false);

    // Let the first sync complete cleanly
    releaseFirstSync!();
    await waitUntil(() => engine.getState() === 'live_sse', 3000, 'reaches live_sse');
    assert.equal(syncCallCount, 1);
  } finally {
    engine.stop(true);
    for (const r of sseResponses) r.destroy();
    server.closeAllConnections?.();
    await new Promise<void>((resolve) => server.close(() => resolve()));
  }
});

test('P1-5: dispatchCommandFast during live_sse is aborted and demoted on forceReconnectNow() failover so command retries on new endpoint', async () => {
  localStorage.clear();
  const sseResponses = new Set<http.ServerResponse>();
  let stalledFastDispatchStarted = false;
  let stalledFastDispatchReqAborted = false;
  let fastDispatchBlockedOnce = false;
  const ackedOnServer: string[] = [];

  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url ?? '/', 'http://127.0.0.1');
    if (url.pathname === '/api/v1/sync') {
      const chunks: Buffer[] = [];
      for await (const c of req) chunks.push(Buffer.from(c));
      const body = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      if (Array.isArray(body.commands) && body.commands.length > 0 && !fastDispatchBlockedOnce) {
        fastDispatchBlockedOnce = true;
        stalledFastDispatchStarted = true;
        res.on('close', () => {
          if (!res.writableEnded) {
            stalledFastDispatchReqAborted = true;
          }
        });
        // First fast-dispatch hangs (simulating blackholed socket while live_sse)
        return;
      }
      const acks = (body.commands ?? []).map((cmd: any) => {
        ackedOnServer.push(cmd.command_id);
        return { command_id: cmd.command_id, ok: true, seq: 2 };
      });
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(
        JSON.stringify({
          server_time: new Date().toISOString(),
          acks,
          events: [],
          latest_seq: 2,
          has_more: false,
        })
      );
      return;
    }
    if (url.pathname === '/api/v1/events/stream') {
      res.writeHead(200, { 'content-type': 'text/event-stream' });
      res.write(': ok\n\n');
      sseResponses.add(res);
      req.on('close', () => sseResponses.delete(res));
      return;
    }
    res.writeHead(404);
    res.end();
  });

  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', () => resolve()));
  const realUrl = `http://127.0.0.1:${(server.address() as { port: number }).port}`;

  // Map LAN and Tailscale sibling origins to the local test HTTP server so non-loopback
  // same-machine failover (192.168.50.95 -> 100.101.132.27) exercises real fetch + AbortSignal!
  const lanUrl = 'http://192.168.50.95:8420';
  const tsUrl = 'http://100.101.132.27:8420';
  const origFetch = globalThis.fetch;
  const fetchedOrigins: string[] = [];
  globalThis.fetch = ((input: any, init?: RequestInit) => {
    const raw = typeof input === 'string' ? input : String(input?.url ?? input);
    if (raw.startsWith(lanUrl)) {
      fetchedOrigins.push(lanUrl);
      return origFetch(raw.replace(lanUrl, realUrl), init);
    }
    if (raw.startsWith(tsUrl)) {
      fetchedOrigins.push(tsUrl);
      return origFetch(raw.replace(tsUrl, realUrl), init);
    }
    return origFetch(input, init);
  }) as typeof fetch;

  let activeUrl = lanUrl;
  let lastOutbox: any[] = [];
  const ackedIds: string[] = [];

  const engine = new syncEngineMod.DurableSyncEngine({
    getServerUrl: () => activeUrl,
    getAuthToken: () => '',
    getClientId: () => 'client-fast-failover',
    isSimulatedOffline: () => false,
    getManagedInfras: () => [
      {
        id: 'homelab',
        mode: 'control_plane',
        endpoint: lanUrl,
        endpoints: [
          { kind: 'lan', url: lanUrl, priority: 10 },
          { kind: 'tailscale', url: tsUrl, priority: 20 },
        ],
      },
    ],
    onStateChange: () => {},
    onSyncSnapshot: (snap: any) => {
      lastOutbox = snap.outbox;
    },
    onEvents: () => {},
    onAcks: (acks: any[]) => {
      for (const a of acks) if (a.ok) ackedIds.push(a.command_id);
    },
  });

  try {
    engine.start();
    await waitUntil(() => engine.getState() === 'live_sse', 3000, 'live_sse on LAN');

    // Enqueue command while live_sse -> triggers dispatchCommandFast (this.syncing === false!)
    const entry = await engine.enqueueCommand({
      type: 'prompt_agent',
      agent_id: 'agent-1',
      request: { prompt: 'hello across LAN->Tailscale failover' },
    });
    await waitUntil(() => stalledFastDispatchStarted, 2000, 'fast dispatch in flight on LAN');

    // Switch to Tailscale sibling endpoint and invoke forceReconnectNow() while this.syncing === false
    activeUrl = tsUrl;
    const ok = await engine.forceReconnectNow();
    assert.equal(ok, true);

    await waitUntil(() => stalledFastDispatchReqAborted, 2000, 'fast dispatch aborted on LAN');
    await waitUntil(
      () => ackedOnServer.includes(entry.command.command_id),
      2000,
      'command replayed and acked on Tailscale'
    );
    assert.ok(fetchedOrigins.includes(lanUrl));
    assert.ok(fetchedOrigins.includes(tsUrl));
    assert.ok(ackedIds.includes(entry.command.command_id));
    assert.equal(lastOutbox.length, 0);
  } finally {
    engine.stop(true);
    globalThis.fetch = origFetch;
    for (const r of sseResponses) r.destroy();
    server.closeAllConnections?.();
    await new Promise<void>((resolve) => server.close(() => resolve()));
  }
});

test('P1-5: stop() aborts in-flight dispatchCommandFast and bails out without mutating outbox or state', async () => {
  localStorage.clear();
  const sseResponses = new Set<http.ServerResponse>();
  let fastReqStarted = false;
  let fastReqAborted = false;

  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url ?? '/', 'http://127.0.0.1');
    if (url.pathname === '/api/v1/sync') {
      const chunks: Buffer[] = [];
      for await (const c of req) chunks.push(Buffer.from(c));
      const body = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      if (Array.isArray(body.commands) && body.commands.length > 0) {
        fastReqStarted = true;
        res.on('close', () => {
          if (!res.writableEnded) fastReqAborted = true;
        });
        return;
      }
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(
        JSON.stringify({
          server_time: new Date().toISOString(),
          acks: [],
          events: [],
          latest_seq: 1,
          has_more: false,
        })
      );
      return;
    }
    if (url.pathname === '/api/v1/events/stream') {
      res.writeHead(200, { 'content-type': 'text/event-stream' });
      res.write(': ok\n\n');
      sseResponses.add(res);
      req.on('close', () => sseResponses.delete(res));
      return;
    }
    res.writeHead(404);
    res.end();
  });

  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', () => resolve()));
  const baseUrl = `http://127.0.0.1:${(server.address() as { port: number }).port}`;

  let stopped = false;
  let snapshotsAfterStop = 0;
  let stateChangesAfterStop = 0;

  const engine = new syncEngineMod.DurableSyncEngine({
    getServerUrl: () => baseUrl,
    getAuthToken: () => '',
    getClientId: () => 'client-fast-stop',
    isSimulatedOffline: () => false,
    onStateChange: () => {
      if (stopped) stateChangesAfterStop += 1;
    },
    onSyncSnapshot: () => {
      if (stopped) snapshotsAfterStop += 1;
    },
    onEvents: () => {},
    onAcks: () => {},
  });

  try {
    engine.start();
    await waitUntil(() => engine.getState() === 'live_sse', 3000, 'live_sse');
    await engine.enqueueCommand({
      type: 'prompt_agent',
      agent_id: 'agent-1',
      request: { prompt: 'abort on stop' },
    });
    await waitUntil(() => fastReqStarted, 2000, 'fast dispatch started');

    stopped = true;
    engine.stop(true);
    await waitUntil(() => fastReqAborted, 2000, 'fast dispatch aborted on stop()');
    await new Promise((r) => setTimeout(r, 80));

    assert.equal(snapshotsAfterStop, 0);
    assert.equal(stateChangesAfterStop, 0);
  } finally {
    engine.stop(true);
    for (const r of sseResponses) r.destroy();
    server.closeAllConnections?.();
    await new Promise<void>((resolve) => server.close(() => resolve()));
  }
});

test('P2-2: SSE 401 retry (retried401 === true) failing with 401 again increments consecutiveFailures and invokes onReconnectFailed', async () => {
  localStorage.clear();
  let sseCalls = 0;

  const server = http.createServer((req, res) => {
    const url = new URL(req.url ?? '/', 'http://127.0.0.1');
    if (url.pathname === '/api/v1/sync') {
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(
        JSON.stringify({
          server_time: new Date().toISOString(),
          acks: [],
          events: [],
          latest_seq: 1,
          has_more: false,
        })
      );
      return;
    }
    if (url.pathname === '/api/v1/events/stream') {
      sseCalls += 1;
      res.writeHead(401, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ error: 'unauthorized' }));
      return;
    }
    res.writeHead(404);
    res.end();
  });

  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', () => resolve()));
  const baseUrl = `http://127.0.0.1:${(server.address() as { port: number }).port}`;

  let token = 'stale-token';
  let refreshCalls = 0;
  const reconnectFailures: Array<{ consecutiveFailures: number; isAuthError: boolean; error: string | null }> = [];

  const engine = new syncEngineMod.DurableSyncEngine({
    getServerUrl: () => baseUrl,
    getAuthToken: () => token,
    onRefreshAuthToken: async () => {
      refreshCalls += 1;
      token = 'still-rejected-token';
      return token;
    },
    getClientId: () => 'client-sse-401',
    isSimulatedOffline: () => false,
    onStateChange: () => {},
    onReconnectFailed: (info: any) => reconnectFailures.push(info),
    onSyncSnapshot: () => {},
    onEvents: () => {},
    onAcks: () => {},
  });

  try {
    engine.start();
    await waitUntil(() => reconnectFailures.length >= 1, 3000, 'onReconnectFailed called after retried 401');
    assert.equal(refreshCalls, 1);
    assert.equal(sseCalls, 2);
    assert.equal(reconnectFailures[0].isAuthError, true);
    assert.equal(reconnectFailures[0].consecutiveFailures, 1);
    assert.equal(engine.isAuthExpired(), true);
  } finally {
    engine.stop(true);
    server.closeAllConnections?.();
    await new Promise<void>((resolve) => server.close(() => resolve()));
  }
});

test('P2-2 / P1-3 / P1-5 UI source contracts: WorkView transportMode check, UpdatesView relaunch guard, and app.ts single reconnect guard', () => {
  const workView = fs.readFileSync(path.join(UI_ROOT, 'src/views/WorkView.vue'), 'utf8');
  assert.match(
    workView,
    /const liveSse = app\.syncState === 'live_sse' && app\.syncTransportMode === 'sse';/,
    'WorkView desiredPollIntervalMs must require syncTransportMode === sse'
  );
  assert.match(
    workView,
    /app\.syncState,\s*\n\s*(?:\(\)\s*=>\s*)?app\.syncTransportMode,/,
    'WorkView poll watcher must react to app.syncTransportMode changes'
  );

  const updatesView = fs.readFileSync(path.join(UI_ROOT, 'src/views/UpdatesView.vue'), 'utf8');
  const prepIdx = updatesView.indexOf("invoke('prepare_relaunch_skip_daemon_shutdown')");
  const restartIdx = updatesView.indexOf('await restartDesktopApp()');
  assert.ok(prepIdx > 0, 'UpdatesView must invoke prepare_relaunch_skip_daemon_shutdown');
  assert.ok(restartIdx > prepIdx, 'prepare_relaunch_skip_daemon_shutdown must run before restartDesktopApp()');

  const appStore = fs.readFileSync(path.join(UI_ROOT, 'src/stores/app.ts'), 'utf8');
  assert.match(
    appStore,
    /if \(switched && \(!watchersArmed \|\| settings\.serverUrl === prevUrl\)\)/,
    'app.ts must avoid double forceReconnectNow() after failover when serverUrl watcher already fires'
  );
  assert.match(
    appStore,
    /if \(!watchersArmed \|\| settings\.serverUrl === prevUrl\) \{\s*\n\s*void syncEngine\.forceReconnectNow\(\);/,
    'app.ts connectThisDesktopToSandbox must avoid double forceReconnectNow() when serverUrl changed'
  );
});
