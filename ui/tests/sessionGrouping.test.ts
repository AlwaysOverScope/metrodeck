import test from 'node:test';
import assert from 'node:assert/strict';
import {
  isNativeDaemonTerminal,
  reconcileVmTerminalsSnapshot,
  resolveActiveProjectTerminal,
  resolveConnectedRemoteInfra,
  resolveFallbackVmFolderId,
} from '../src/utils/sessionGrouping.ts';
import type { ManagedInfraSpec } from '../src/types/protocol.ts';

function isLocalhost(url: string): boolean {
  return /127\.0\.0\.1|localhost/i.test(url);
}

function makeInfra(overrides: Partial<ManagedInfraSpec> = {}): ManagedInfraSpec {
  return {
    id: 'homelab-5ee2ef81',
    name: 'homelab',
    mode: 'host_node',
    endpoint: 'https://labhost.tailabc123.ts.net:8420',
    endpoints: [
      { kind: 'tailscale', url: 'https://labhost.tailabc123.ts.net:8420', priority: 10 },
      { kind: 'lan', url: 'http://192.168.1.50:8420', priority: 20 },
    ],
    connectivity: 'direct',
    auth_mode: 'oidc',
    health: 'offline',
    drivers: [],
    has_credentials: false,
    ...overrides,
  } as ManagedInfraSpec;
}

test('resolveConnectedRemoteInfra matches offline using lastConnectedInfraId and lastConnectedServerUrl', () => {
  const homelab = makeInfra();

  // Even when live endpoints map is empty and serverUrl fell back to localhost, lastConnectedServerUrl matches!
  const matchedByLastUrl = resolveConnectedRemoteInfra({
    serverUrl: 'http://127.0.0.1:8420',
    lastConnectedServerUrl: 'https://labhost.tailabc123.ts.net:8420',
    lastConnectedInfraId: null,
    localInfraNodeName: null,
    managedInfras: [homelab],
    infraLiveEndpoints: {},
    isLocalhost,
  });
  assert.equal(matchedByLastUrl?.id, 'homelab-5ee2ef81');

  // Also matches via persisted lastConnectedInfraId
  const matchedById = resolveConnectedRemoteInfra({
    serverUrl: 'http://127.0.0.1:8420',
    lastConnectedServerUrl: '',
    lastConnectedInfraId: 'homelab-5ee2ef81',
    localInfraNodeName: null,
    managedInfras: [homelab],
    infraLiveEndpoints: {},
    isLocalhost,
  });
  assert.equal(matchedById?.id, 'homelab-5ee2ef81');

  // Also matches via localInfra.node_name even when mode is local_hosted on that machine
  const localHostedHomelab = makeInfra({ mode: 'local_hosted' });
  const matchedByNodeName = resolveConnectedRemoteInfra({
    serverUrl: 'http://127.0.0.1:8420',
    lastConnectedServerUrl: '',
    lastConnectedInfraId: null,
    localInfraNodeName: 'homelab',
    managedInfras: [localHostedHomelab],
    infraLiveEndpoints: {},
    isLocalhost,
  });
  assert.equal(matchedByNodeName?.id, 'homelab-5ee2ef81');
});

test('resolveConnectedRemoteInfra does not hijack a live localhost daemon with stale remote homelab state', () => {
  const homelab = makeInfra();

  // When online (`isOffline: false`) on a local PC daemon (127.0.0.1:8420), stale
  // lastConnectedServerUrl / lastConnectedInfraId from an earlier homelab session must NOT
  // collapse local PC sessions into the homelab folder!
  const matchedOnlineLocalhost = resolveConnectedRemoteInfra({
    serverUrl: 'http://127.0.0.1:8420',
    lastConnectedServerUrl: 'https://labhost.tailabc123.ts.net:8420',
    lastConnectedInfraId: 'homelab-5ee2ef81',
    localInfraNodeName: 'home-pc',
    managedInfras: [homelab],
    infraLiveEndpoints: {},
    isLocalhost,
    isOffline: false,
  });
  assert.equal(matchedOnlineLocalhost, null);

  // When online on a remote server URL (homelab), it still matches homelab cleanly
  const matchedOnlineRemote = resolveConnectedRemoteInfra({
    serverUrl: 'https://labhost.tailabc123.ts.net:8420',
    lastConnectedServerUrl: 'http://127.0.0.1:8420',
    lastConnectedInfraId: null,
    localInfraNodeName: null,
    managedInfras: [homelab],
    infraLiveEndpoints: {},
    isLocalhost,
    isOffline: false,
  });
  assert.equal(matchedOnlineRemote?.id, 'homelab-5ee2ef81');
});

test('resolveFallbackVmFolderId keeps offline and mobile agents inside their VM instead of Local', () => {
  // Desktop offline with project default VM
  assert.equal(
    resolveFallbackVmFolderId({
      connectedRemoteInfraId: null,
      seededVmFolderIds: ['homelab-5ee2ef81'],
      projectDefaultInfraId: 'homelab-5ee2ef81',
      isOfflineOrRemote: true,
      isAndroidMobile: false,
    }),
    'homelab-5ee2ef81'
  );

  // Android mobile offline with single seeded VM and no explicit default_infra_id
  assert.equal(
    resolveFallbackVmFolderId({
      connectedRemoteInfraId: null,
      seededVmFolderIds: ['homelab-5ee2ef81'],
      projectDefaultInfraId: null,
      isOfflineOrRemote: true,
      isAndroidMobile: true,
    }),
    'homelab-5ee2ef81'
  );

  // Desktop online on localhost with no remote connected infra stays Local (null)
  assert.equal(
    resolveFallbackVmFolderId({
      connectedRemoteInfraId: null,
      seededVmFolderIds: ['homelab-5ee2ef81'],
      projectDefaultInfraId: 'local-pc',
      isOfflineOrRemote: false,
      isAndroidMobile: false,
    }),
    null
  );
});

test('resolveConnectedRemoteInfra prefers explicit Homelab over duplicate auto_hosted_peer labhost', () => {
  const duplicateAutoPeer = makeInfra({
    id: 'host-labhost-deadbeef',
    name: 'labhost',
    mode: 'host_node',
    endpoint: 'http://labhost.tailabc123.ts.net:8420',
    endpoints: [
      { kind: 'tailscale', url: 'http://labhost.tailabc123.ts.net:8420', priority: 10 },
      { kind: 'lan', url: 'http://192.168.1.50:8420', priority: 20 },
    ],
    tags: ['desktop', 'auto_peer', 'linux'],
    metadata: { auto_hosted_peer: 'true' },
  });
  const homelab = makeInfra({
    id: 'homelab-5ee2ef81',
    name: 'Homelab',
    mode: 'control_plane',
    endpoint: 'http://192.168.1.50:8430',
    endpoints: [{ kind: 'lan', url: 'http://192.168.1.50:8430', priority: 20 }],
  });

  // Even when `host-labhost-*` appears first AND matches the exact Tailscale URL while
  // `Homelab` only stores the LAN IP on :8430, `Homelab` wins via host overlap / localInfraUrls!
  const matched = resolveConnectedRemoteInfra({
    serverUrl: 'http://labhost.tailabc123.ts.net:8420',
    lastConnectedServerUrl: '',
    lastConnectedInfraId: 'host-labhost-deadbeef',
    localInfraNodeName: 'labhost',
    localInfraUrls: [
      'http://labhost.tailabc123.ts.net:8420',
      'http://192.168.1.50:8420',
    ],
    managedInfras: [duplicateAutoPeer, homelab],
    infraLiveEndpoints: {},
    isLocalhost,
    isOffline: false,
  });
  assert.equal(matched?.id, 'homelab-5ee2ef81');
  assert.equal(matched?.name, 'Homelab');

  // Even offline with stale `lastConnectedInfraId` pointing to `host-labhost-*`, upgrades to Homelab!
  const matchedOffline = resolveConnectedRemoteInfra({
    serverUrl: 'http://127.0.0.1:8420',
    lastConnectedServerUrl: '',
    lastConnectedInfraId: 'host-labhost-deadbeef',
    localInfraNodeName: 'labhost',
    managedInfras: [duplicateAutoPeer, homelab],
    infraLiveEndpoints: {},
    isLocalhost,
    isOffline: true,
  });
  assert.equal(matchedOffline?.id, 'homelab-5ee2ef81');
  assert.equal(matchedOffline?.name, 'Homelab');
});

test('isNativeDaemonTerminal keeps federated peer terminals (e.g. homelab local_shell) in their peer machine folder', () => {
  // Homelab peer terminal runs a local_shell/tmux on homelab, NOT on the local desktop machine!
  assert.equal(
    isNativeDaemonTerminal(
      {
        id: 'peer__homelab-5ee2ef81__term_01a291abc',
        host_id: 'homelab-5ee2ef81',
        transport: 'local_shell',
      },
      'macbook-local-1234'
    ),
    false
  );
  // Even without peer__ prefix, a non-local host_id with local_shell belongs to that machine
  assert.equal(
    isNativeDaemonTerminal(
      {
        id: 'term_01a291def',
        host_id: 'homelab-5ee2ef81',
        transport: 'local_shell',
      },
      'macbook-local-1234'
    ),
    false
  );
  // Genuine local terminals stay in the native daemon machine folder
  assert.equal(
    isNativeDaemonTerminal(
      {
        id: 'term_local_1',
        host_id: 'local-workspace',
        transport: 'local_shell',
      },
      'macbook-local-1234'
    ),
    true
  );
  assert.equal(
    isNativeDaemonTerminal(
      {
        id: 'term_local_2',
        host_id: 'macbook-local-1234',
        transport: 'local_shell',
      },
      'macbook-local-1234'
    ),
    true
  );
  assert.equal(
    isNativeDaemonTerminal(
      {
        id: 'term_wsl_1',
        host_id: 'wsl:Ubuntu',
        transport: 'wsl_distro',
      },
      'win-pc-1234'
    ),
    true
  );
});

test('resolveActiveProjectTerminal never leaks a terminal from another project into the active project stage', () => {
  const projATerm = { id: 'peer__homelab__term_1', project_id: 'proj-a' };
  const projBTerm = { id: 'peer__homelab__term_2', project_id: 'proj-b' };

  // Selected terminal belongs to Project A while viewing Project A -> resolved
  assert.equal(
    resolveActiveProjectTerminal(projATerm.id, [projATerm], 'proj-a'),
    projATerm
  );

  // Switched to Project B while selectedTerminalId still holds Project A's ID -> null (must not stick!)
  assert.equal(
    resolveActiveProjectTerminal(projATerm.id, [projBTerm], 'proj-b'),
    null
  );

  // Even if an un-filtered list accidentally contained Project A's terminal, activeProjectId guard rejects it
  assert.equal(
    resolveActiveProjectTerminal(projATerm.id, [projATerm, projBTerm], 'proj-b'),
    null
  );
});

test('reconcileVmTerminalsSnapshot retains terminals when a machine gets busy and drops explicitly closed ones immediately', () => {
  const busyTerm = { id: 'peer__homelab__term_1', host_id: 'homelab' };
  const healthyTerm = { id: 'term_local_1', host_id: 'local-pc' };
  const misses = new Map<string, number>();

  // 1. Busy/degraded host misses a poll -> terminal is retained unconditionally!
  const keptWhileBusy = reconcileVmTerminalsSnapshot([busyTerm, healthyTerm], [healthyTerm], {
    busyOrUnhealthyHostIds: new Set(['homelab']),
    knownInfraIds: new Set(['homelab', 'local-pc']),
    missCounts: misses,
    peerMissThreshold: 3,
  });
  assert.deepEqual(
    keptWhileBusy.map((t) => t.id),
    ['term_local_1', 'peer__homelab__term_1']
  );

  // 2. Online peer has transient 1-2 poll blips while under load -> retained until 3rd consecutive miss
  const blip1 = reconcileVmTerminalsSnapshot([busyTerm, healthyTerm], [healthyTerm], {
    knownInfraIds: new Set(['homelab', 'local-pc']),
    missCounts: misses,
    peerMissThreshold: 3,
  });
  assert.equal(blip1.length, 2);
  const blip2 = reconcileVmTerminalsSnapshot(blip1, [healthyTerm], {
    knownInfraIds: new Set(['homelab', 'local-pc']),
    missCounts: misses,
    peerMissThreshold: 3,
  });
  assert.equal(blip2.length, 2);
  const blip3 = reconcileVmTerminalsSnapshot(blip2, [healthyTerm], {
    knownInfraIds: new Set(['homelab', 'local-pc']),
    missCounts: misses,
    peerMissThreshold: 3,
  });
  assert.deepEqual(
    blip3.map((t) => t.id),
    ['term_local_1']
  );

  // 3. Explicitly closed terminal is removed immediately even if its host is busy/degraded
  const closed = reconcileVmTerminalsSnapshot([busyTerm, healthyTerm], [busyTerm, healthyTerm], {
    busyOrUnhealthyHostIds: new Set(['homelab']),
    closedTerminalIds: new Set(['peer__homelab__term_1']),
    missCounts: misses,
  });
  assert.deepEqual(
    closed.map((t) => t.id),
    ['term_local_1']
  );
});
