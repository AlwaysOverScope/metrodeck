import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import * as esbuild from 'esbuild';
import {
  buildBoardPdfBytes,
  buildBoardSvgMarkup,
  type ExportBoardState,
} from '../src/utils/canvasPdfExport.ts';
import {
  dedupeManagedInfrasWithAliases,
  mergeSyncedManagedInfrasList,
} from '../src/utils/cloudPeerMerge.ts';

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

let collabClientMod: any;
let endpointRaceMod: any;
let driveSyncMod: any;

test.before(async () => {
  installMemoryLocalStorage();
  [collabClientMod, endpointRaceMod, driveSyncMod] = await Promise.all([
    bundleModule('src/services/collabClient.ts'),
    bundleModule('src/services/endpointRace.ts'),
    bundleModule('src/services/driveSync.ts'),
  ]);
});

test('UI-R7-M2 & UI-R7-M3: collabClient validators reject negative/float/oversized OT ops and prototype keys', () => {
  const { isValidTextOp, isValidPresenceEntry, isValidDraftState, isValidDraftAck } = collabClientMod;

  const validActor = {
    user_id: 'google:alex',
    client_id: 'cli-1',
    display_name: 'Alex',
    device_name: 'MacBook',
    platform: 'desktop',
  };

  // isValidTextOp
  assert.equal(
    isValidTextOp({ base_version: 1, index: 0, delete_count: 2, insert: 'hi' }),
    true
  );
  assert.equal(
    isValidTextOp({ base_version: 1, index: -1, delete_count: 0, insert: 'x' }),
    false
  );
  assert.equal(
    isValidTextOp({ base_version: 1, index: 0, delete_count: -3, insert: 'x' }),
    false
  );
  assert.equal(
    isValidTextOp({ base_version: 1, index: 1.5, delete_count: 0, insert: 'x' }),
    false
  );
  assert.equal(
    isValidTextOp({ base_version: 1, index: 0, delete_count: 0, insert: 'a'.repeat(65_537) }),
    false
  );

  // isValidDraftState / isValidDraftAck cap ops.length <= 256 and require safe session_key
  const manyOps = Array.from({ length: 257 }, () => ({
    base_version: 1,
    index: 0,
    delete_count: 0,
    insert: 'a',
  }));
  const baseDraft = {
    room_id: 'draft:p1:s1',
    project_id: 'p1',
    session_key: 's1',
    text: 'hello',
    version: 1,
    updated_by: validActor,
    updated_at: '2026-12-29T00:00:00Z',
  };
  assert.equal(isValidDraftState(baseDraft), true);
  assert.equal(isValidDraftState({ ...baseDraft, ops: manyOps }), false);
  assert.equal(isValidDraftState({ ...baseDraft, session_key: '__proto__' }), false);
  assert.equal(isValidDraftState({ ...baseDraft, session_key: 'constructor' }), false);
  assert.equal(isValidDraftState({ ...baseDraft, session_key: 'prototype' }), false);

  const baseAck = {
    room_id: 'draft:p1:s1',
    project_id: 'p1',
    session_key: 's1',
    version: 1,
    text: 'hello',
  };
  assert.equal(isValidDraftAck(baseAck), true);
  assert.equal(isValidDraftAck({ ...baseAck, ops: manyOps }), false);
  assert.equal(isValidDraftAck({ ...baseAck, session_key: 'constructor' }), false);

  // isValidPresenceEntry requires safe room_id when present
  assert.equal(isValidPresenceEntry({ actor: validActor, activity: 'typing' }), true);
  assert.equal(
    isValidPresenceEntry({ actor: validActor, activity: 'typing', room_id: 'draft:p1:s1' }),
    true
  );
  assert.equal(
    isValidPresenceEntry({ actor: validActor, activity: 'typing', room_id: '__proto__' }),
    false
  );
  assert.equal(
    isValidPresenceEntry({ actor: validActor, activity: 'typing', room_id: 'constructor' }),
    false
  );
});

test('UI-R7-H1: RealtimeCollabClient strips auth and skips ticket minting for auto-mode daemon_relay', () => {
  const { RealtimeCollabClient } = collabClientMod;

  const openedUrls: string[] = [];
  let mintCalled = false;
  let tokenLookupCalled = false;

  const prevWs = (globalThis as any).WebSocket;
  class MockWebSocket {
    static CONNECTING = 0;
    static OPEN = 1;
    readyState = 0;
    onopen: any = null;
    onmessage: any = null;
    onerror: any = null;
    onclose: any = null;
    constructor(url: string) {
      openedUrls.push(url);
    }
    close() {}
    send() {}
  }
  (globalThis as any).WebSocket = MockWebSocket;

  try {
    const client = new RealtimeCollabClient({
      isEnabled: () => true,
      isOffline: () => false,
      getMode: () => 'auto',
      getServerUrl: () => 'http://127.0.0.1:8420',
      getCustomRelayUrl: () => '',
      getResolvedAutoUrl: () => 'https://relay.example.com',
      isResolvedAutoRelay: () => true,
      getAuthToken: () => 'super-secret-token',
      getResolvedAutoAuthToken: () => {
        tokenLookupCalled = true;
        return 'super-secret-auto-token';
      },
      mintWsTicket: async () => {
        mintCalled = true;
        return { status: 'ok', ticket: 'tkt_should_not_mint' };
      },
      getIdentity: () => ({
        clientId: 'c1',
        displayName: 'Alex',
        deviceName: 'Mac',
        platform: 'desktop',
      }),
      onStateChange: () => {},
      onRoomSnapshot: () => {},
      onPresenceUpdate: () => {},
      onPeerLeft: () => {},
      onDraftBroadcast: () => {},
      onDraftCleared: () => {},
      onNoteLiveBroadcast: () => {},
      onNotePersistedBroadcast: () => {},
    });

    client.start();
    assert.equal(mintCalled, false, 'daemon_relay must never mint a bearer WS ticket');
    assert.equal(tokenLookupCalled, false, 'daemon_relay must never read auto auth tokens');
    assert.deepEqual(openedUrls, ['wss://relay.example.com/api/v1/collab/ws']);
    client.stop();
  } finally {
    (globalThis as any).WebSocket = prevWs;
  }
});

test('WEB-R8-M2: endpointRace.ts never sends Authorization Bearer on plaintext RFC1918 LAN /infra/v1/info fallback probe', async () => {
  const { raceInfraEndpoints, isEncryptedOrMeshEndpoint } = endpointRaceMod;

  assert.equal(isEncryptedOrMeshEndpoint('https://homelab.example.com'), true);
  assert.equal(isEncryptedOrMeshEndpoint('http://127.0.0.1:8420'), true);
  assert.equal(isEncryptedOrMeshEndpoint('http://100.86.10.5:8420'), true);
  assert.equal(isEncryptedOrMeshEndpoint('http://lab.tail123.ts.net:8420'), true);
  assert.equal(isEncryptedOrMeshEndpoint('http://192.168.77.95:8430'), false);
  assert.equal(isEncryptedOrMeshEndpoint('http://10.0.0.15:8430'), false);
  assert.equal(isEncryptedOrMeshEndpoint('http://172.16.0.10:8430'), false);

  const seenAuthByUrl = new Map<string, string | null>();
  const prevFetch = globalThis.fetch;
  globalThis.fetch = (async (input: any, init?: RequestInit) => {
    const url = typeof input === 'string' ? input : String(input?.url ?? input);
    const hdrs = new Headers(init?.headers);
    seenAuthByUrl.set(url, hdrs.get('authorization'));
    if (url.endsWith('/health')) {
      return new Response('not found', { status: 404 });
    }
    if (url.endsWith('/infra/v1/info')) {
      return new Response(JSON.stringify({ ok: true, infra_id: 'inf-1' }), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      });
    }
    return new Response('', { status: 404 });
  }) as typeof fetch;

  try {
    await raceInfraEndpoints(
      [{ kind: 'lan', url: 'http://192.168.77.95:8430', priority: 10 }],
      'eyJ.secret.oidc.token',
      1000
    );
    assert.equal(
      seenAuthByUrl.get('http://192.168.77.95:8430/infra/v1/info'),
      null,
      'plaintext LAN /infra/v1/info fallback probe must NOT transmit Authorization Bearer'
    );

    await raceInfraEndpoints(
      [{ kind: 'tailscale', url: 'http://100.86.10.5:8430', priority: 10 }],
      'eyJ.secret.oidc.token',
      1000
    );
    assert.equal(
      seenAuthByUrl.get('http://100.86.10.5:8430/infra/v1/info'),
      'Bearer eyJ.secret.oidc.token',
      'WireGuard mesh Tailscale /infra/v1/info probe still attaches Bearer'
    );
  } finally {
    globalThis.fetch = prevFetch;
  }
});

test('WEB-R8-M3: loadDeviceSession rejects cross-origin re-association on instanceId mismatch or loopback boundary', () => {
  localStorage.clear();
  const { saveDeviceSession, loadDeviceSession } = driveSyncMod;

  saveDeviceSession('http://192.168.77.95:8420', {
    serverOrigin: 'http://192.168.77.95:8420',
    sessionId: 'sess-1',
    accessToken: 'mdk_ds_homelab',
    refreshToken: 'mdk_dr_homelab',
    accessExpiresAt: Date.now() + 86_400_000,
    refreshExpiresAt: Date.now() + 30 * 86_400_000,
    clientId: 'cli-1',
    instanceId: 'inst-homelab-abc',
  });

  // Mismatched instance_id -> MUST NOT re-associate onto another origin
  assert.equal(
    loadDeviceSession('http://100.86.10.99:8420', ['http://192.168.77.95:8420'], {
      expectedInstanceId: 'inst-other-xyz',
    }),
    null
  );
  // Missing expectedInstanceId (explicitly null) when stored session has an instanceId -> rejected
  assert.equal(
    loadDeviceSession('http://100.86.10.99:8420', ['http://192.168.77.95:8420'], {
      expectedInstanceId: null,
    }),
    null
  );
  // Loopback <-> non-loopback boundary -> rejected
  assert.equal(
    loadDeviceSession('http://127.0.0.1:8420', ['http://192.168.77.95:8420'], {
      expectedInstanceId: 'inst-homelab-abc',
    }),
    null
  );
  // Verified matching instance_id on sibling mesh origin -> allowed!
  const matched = loadDeviceSession('http://100.86.10.5:8420', ['http://192.168.77.95:8420'], {
    expectedInstanceId: 'inst-homelab-abc',
  });
  assert.ok(matched);
  assert.equal(matched.accessToken, 'mdk_ds_homelab');
  assert.equal(matched.instanceId, 'inst-homelab-abc');
});

test('UI-R7-L1 & WEB-R8-L1: canvasPdfExport and cloudPeerMerge guard prototype property lookups', () => {
  const board: ExportBoardState = {
    version: 1,
    nodes: [
      {
        id: 'toString',
        type: 'mermaid',
        x: 10,
        y: 10,
        w: 220,
        h: 140,
        text: 'graph TD; A-->B;',
        color: 'constructor' as any,
      },
      {
        id: 'valueOf',
        type: 'sticky',
        x: 260,
        y: 10,
        w: 180,
        h: 100,
        text: 'Sticky note',
        color: 'toString' as any,
      },
    ],
    connectors: [],
    strokes: [],
  };

  // Must not crash or treat Object.prototype.toString as a data URL or palette entry
  const pdf = buildBoardPdfBytes(board, { mermaidImages: {} });
  assert.ok(pdf.length > 100);
  const { svg } = buildBoardSvgMarkup(board, { mermaidDataUrls: {} });
  assert.ok(svg.startsWith('<svg'));
  assert.equal(svg.includes('function toString'), false);

  // cloudPeerMerge: inf.id === 'toString' or 'constructor' must NOT be treated as tombstoned or live
  const protoInfra: any = {
    id: 'toString',
    name: 'Host Alpha',
    endpoint: 'http://100.86.10.12:8420',
    updated_at: '2026-01-01T00:00:00Z',
  };
  const merged = mergeSyncedManagedInfrasList({
    localInfras: [protoInfra],
    remoteInfras: [],
    tombstones: {},
  });
  assert.equal(merged.length, 1);
  assert.equal(merged[0].id, 'toString');

  const deduped = dedupeManagedInfrasWithAliases([protoInfra], {});
  assert.equal(deduped.items.length, 1);
});

test('UI source security contracts: welcome.config no-overwrite, WorkView Map, App.vue clearAuthToken before setServerUrl', () => {
  const collabStore = fs.readFileSync(path.join(UI_ROOT, 'src/stores/collab.ts'), 'utf8');
  assert.equal(
    /if\s*\(\s*info\?\.config\s*!==\s*undefined\s*\)\s*daemonConfig\.value\s*=/.test(collabStore),
    false,
    'stores/collab.ts must NEVER overwrite daemonConfig.value from WS welcome.config frames'
  );
  assert.equal(
    collabStore.includes("url.includes('.ts.net')"),
    false,
    'stores/collab.ts must not use url.includes(.ts.net) substring matching'
  );
  assert.equal(
    collabStore.includes("url.includes('.netbird.')"),
    false,
    'stores/collab.ts must not use url.includes(.netbird.) substring matching'
  );

  const workView = fs.readFileSync(path.join(UI_ROOT, 'src/views/WorkView.vue'), 'utf8');
  assert.match(
    workView,
    /const collabDraftVersions = new Map<string, number>\(\);/,
    'WorkView.vue must use a Map for collabDraftVersions'
  );

  const appVue = fs.readFileSync(path.join(UI_ROOT, 'src/App.vue'), 'utf8');
  const pairingIdx = appVue.indexOf('const isCrossOriginPairing =');
  assert.ok(pairingIdx > 0, 'App.vue pairing deep link handler must check cross-origin switch');
  const pairingSlice = appVue.slice(pairingIdx, pairingIdx + 900);
  const clearIdx = pairingSlice.indexOf('settings.clearAuthToken()');
  const setIdx = pairingSlice.indexOf('settings.setServerUrl(parsed.url)');
  assert.ok(clearIdx > 0 && setIdx > clearIdx, 'App.vue must call clearAuthToken() BEFORE setServerUrl(parsed.url)');
});
