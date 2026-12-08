import test from 'node:test';
import assert from 'node:assert/strict';
import {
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
    endpoint: 'https://sorrerserver.tailaec756.ts.net:8420',
    endpoints: [
      { kind: 'tailscale', url: 'https://sorrerserver.tailaec756.ts.net:8420', priority: 10 },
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
    lastConnectedServerUrl: 'https://sorrerserver.tailaec756.ts.net:8420',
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
    lastConnectedServerUrl: 'https://sorrerserver.tailaec756.ts.net:8420',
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
    serverUrl: 'https://sorrerserver.tailaec756.ts.net:8420',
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
