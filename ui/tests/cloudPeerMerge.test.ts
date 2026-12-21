import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  extractLocalCollabEndpoints,
  isLocalSubEnvironmentHost,
  isSelfDesktopMachineInfra,
  mergeSyncedDevicesList,
  mergeSyncedManagedInfrasList,
  needsCloudMachinePublish,
} from '../src/utils/cloudPeerMerge.ts';
import {
  buildAutoCollabCandidates,
  electAutoCollabHub,
} from '../src/utils/collabAutoPeer.ts';
import type { ManagedInfraSpec, SyncedDeviceRecord } from '../src/types/protocol.ts';

function makeInfra(overrides: Partial<ManagedInfraSpec> & { id: string; name: string }): ManagedInfraSpec {
  return {
    id: overrides.id,
    name: overrides.name,
    mode: overrides.mode ?? 'host_node',
    endpoint: overrides.endpoint ?? 'http://100.64.0.10:8420',
    endpoints: overrides.endpoints ?? [
      { kind: 'tailscale', url: overrides.endpoint ?? 'http://100.64.0.10:8420', priority: 20, label: 'Tailscale' },
    ],
    connectivity: overrides.connectivity ?? 'tailscale',
    auth_mode: overrides.auth_mode ?? 'oidc',
    allocation_mode: overrides.allocation_mode ?? 'shared_host',
    drivers: overrides.drivers ?? ['local', 'tmux'],
    has_credentials: overrides.has_credentials ?? false,
    health: overrides.health ?? 'healthy',
    tags: overrides.tags ?? ['desktop', 'auto_peer'],
    metadata: overrides.metadata ?? { auto_hosted_peer: 'true', local_machine_id: overrides.id },
    created_at: overrides.created_at ?? '2026-12-11T10:00:00Z',
    updated_at: overrides.updated_at ?? '2026-12-11T10:00:00Z',
  };
}

describe('cloudPeerMerge — Mac & PC Direct Machines and collab discovery', () => {
  it('merges profile.devices across Mac and PC without wiping peer devices or collab_endpoints', () => {
    const macDevice: SyncedDeviceRecord = {
      client_id: 'mac-client-1',
      device_name: 'MacBook Pro',
      platform: 'desktop',
      last_sync_at: '2026-12-12T00:10:00Z',
      collab_endpoints: ['http://100.64.0.11:8420'],
    };
    const pcDevice: SyncedDeviceRecord = {
      client_id: 'pc-client-2',
      device_name: 'Gaming PC',
      platform: 'desktop',
      last_sync_at: '2026-12-12T00:09:00Z',
      collab_endpoints: ['http://100.64.0.22:8420'],
    };
    // Mac only knows about itself locally; remote Google Drive bundle has PC
    const merged = mergeSyncedDevicesList([macDevice], [pcDevice]);
    assert.equal(merged.length, 2);
    const mac = merged.find((d) => d.client_id === 'mac-client-1');
    const pc = merged.find((d) => d.client_id === 'pc-client-2');
    assert.deepEqual(mac?.collab_endpoints, ['http://100.64.0.11:8420']);
    assert.deepEqual(pc?.collab_endpoints, ['http://100.64.0.22:8420']);
  });

  it('merges managed_infras across Mac and PC, strips legacy local-pc, and respects tombstones', () => {
    const localPcAlias = makeInfra({
      id: 'local-pc',
      name: 'Local PC (Hosted Infra)',
      mode: 'local_hosted',
      endpoint: 'http://100.64.0.11:8420',
    });
    const macHost = makeInfra({
      id: 'host-macbook-1111aaaa',
      name: 'MacBook Pro',
      endpoint: 'http://100.64.0.11:8420',
      updated_at: '2026-12-12T00:10:00Z',
    });
    const pcHost = makeInfra({
      id: 'host-gaming-pc-2222bbbb',
      name: 'Gaming PC',
      endpoint: 'http://100.64.0.22:8420',
      updated_at: '2026-12-12T00:09:00Z',
    });
    const deletedHost = makeInfra({
      id: 'host-old-box-3333cccc',
      name: 'Old Box',
      endpoint: 'http://100.64.0.33:8420',
      updated_at: '2026-12-11T00:00:00Z',
    });

    const merged = mergeSyncedManagedInfrasList({
      localInfras: [localPcAlias, macHost],
      remoteInfras: [localPcAlias, pcHost, deletedHost],
      tombstones: { 'host-old-box-3333cccc': '2026-12-12T00:00:00Z' },
      excludeLocalPc: true,
      selfMachineInfraId: 'host-macbook-1111aaaa',
    });

    assert.deepEqual(
      merged.map((m) => m.id).sort(),
      ['host-gaming-pc-2222bbbb', 'host-macbook-1111aaaa']
    );
  });

  it('hides only this machine from Direct Machines while keeping the other same-account machine visible', () => {
    const macHost = makeInfra({
      id: 'host-macbook-1111aaaa',
      name: 'MacBook Pro',
      endpoint: 'http://100.64.0.11:8420',
    });
    const pcHost = makeInfra({
      id: 'host-gaming-pc-2222bbbb',
      name: 'Gaming PC',
      endpoint: 'http://100.64.0.22:8420',
    });
    const localPc = makeInfra({
      id: 'local-pc',
      name: 'MacBook Pro',
      mode: 'local_hosted',
      endpoint: 'http://100.64.0.11:8420',
    });

    const macLocalInfra = {
      machine_infra_id: 'host-macbook-1111aaaa',
      config: { enabled: true },
      detected_urls: ['http://127.0.0.1:8420', 'http://100.64.0.11:8420'],
      endpoints: [{ kind: 'tailscale' as const, url: 'http://100.64.0.11:8420', priority: 20, label: 'TS' }],
      peer_listener_urls: ['http://100.64.0.11:8420'],
      peer_listener_active: true,
    };

    const allOnMac = [localPc, macHost, pcHost];
    const directMachinesOnMac = allOnMac.filter((inf) => !isSelfDesktopMachineInfra(inf, macLocalInfra));
    assert.deepEqual(directMachinesOnMac.map((m) => m.id), ['host-gaming-pc-2222bbbb']);

    const pcLocalInfra = {
      machine_infra_id: 'host-gaming-pc-2222bbbb',
      config: { enabled: true },
      detected_urls: ['http://127.0.0.1:8420', 'http://100.64.0.22:8420'],
      endpoints: [{ kind: 'tailscale' as const, url: 'http://100.64.0.22:8420', priority: 20, label: 'TS' }],
      peer_listener_urls: ['http://100.64.0.22:8420'],
      peer_listener_active: true,
    };
    const directMachinesOnPc = allOnMac.filter((inf) => !isSelfDesktopMachineInfra(inf, pcLocalInfra));
    assert.deepEqual(directMachinesOnPc.map((m) => m.id), ['host-macbook-1111aaaa']);
  });

  it('extracts only non-loopback endpoints when peer hosting is active', () => {
    const urls = extractLocalCollabEndpoints({
      config: { enabled: true, bind_addr: '0.0.0.0:8420', auth_mode: 'oidc', connectivity: 'tailscale', endpoints: [], monitoring_enabled: true, ups_policy_enabled: false, updated_at: '2026-12-12T00:00:00Z' },
      detected_urls: ['http://127.0.0.1:8420', 'http://192.168.1.50:8420'],
      peer_listener_urls: ['http://100.64.0.11:8420'],
      peer_listener_active: true,
    });
    assert.deepEqual(urls, ['http://100.64.0.11:8420', 'http://192.168.1.50:8420']);

    const disabledUrls = extractLocalCollabEndpoints({
      config: { enabled: false, bind_addr: '0.0.0.0:8420', auth_mode: 'oidc', connectivity: 'tailscale', endpoints: [], monitoring_enabled: true, ups_policy_enabled: false, updated_at: '2026-12-12T00:00:00Z' },
      detected_urls: ['http://192.168.1.50:8420'],
      peer_listener_urls: [],
      peer_listener_active: false,
    });
    assert.deepEqual(disabledUrls, []);
  });

  it('Mac and PC with unique host-* auto_hosted_peer records converge on the exact same collab hub', async () => {
    const macHost = makeInfra({
      id: 'host-macbook-1111aaaa',
      name: 'MacBook Pro',
      endpoint: 'http://100.64.0.11:8420',
    });
    const pcHost = makeInfra({
      id: 'host-gaming-pc-2222bbbb',
      name: 'Gaming PC',
      endpoint: 'http://100.64.0.22:8420',
    });

    const macCandidates = buildAutoCollabCandidates({
      managedInfras: [macHost, pcHost],
      syncedDevices: [],
      localInfra: { machine_infra_id: 'host-macbook-1111aaaa', peer_listener_urls: ['http://100.64.0.11:8420'] },
      selfClientId: 'mac-client',
      selfMachineInfraId: 'host-macbook-1111aaaa',
    });
    const pcCandidates = buildAutoCollabCandidates({
      managedInfras: [macHost, pcHost],
      syncedDevices: [],
      localInfra: { machine_infra_id: 'host-gaming-pc-2222bbbb', peer_listener_urls: ['http://100.64.0.22:8420'] },
      selfClientId: 'pc-client',
      selfMachineInfraId: 'host-gaming-pc-2222bbbb',
    });

    // Both compute identical canonical ordering: host-gaming-pc-2222bbbb < host-macbook-1111aaaa
    assert.deepEqual(
      macCandidates.map((c) => c.id),
      pcCandidates.map((c) => c.id)
    );

    const macElection = await electAutoCollabHub({
      serverUrl: 'http://127.0.0.1:8420',
      candidates: macCandidates,
      probeDaemonUrl: async () => true,
    });
    const pcElection = await electAutoCollabHub({
      serverUrl: 'http://127.0.0.1:8420',
      candidates: pcCandidates,
      probeDaemonUrl: async () => true,
    });

    // PC hosts locally; Mac connects to PC over Tailscale -> SAME HUB!
    assert.equal(pcElection.source, 'elected_self');
    assert.equal(pcElection.targetUrl, 'http://127.0.0.1:8420');
    assert.equal(macElection.source, 'auto_peer');
    assert.equal(macElection.targetUrl, 'http://100.64.0.22:8420');
  });

  it('needsCloudMachinePublish triggers once when host-* or collab_endpoints are missing/changed and settles once synced', () => {
    const macHost = makeInfra({
      id: 'host-macbook-1111aaaa',
      name: 'MacBook Pro',
      endpoint: 'http://100.64.0.11:8420',
      endpoints: [
        { kind: 'tailscale', url: 'http://100.64.0.11:8420', priority: 20, label: 'TS' },
        { kind: 'lan', url: 'http://192.168.1.42:8420', priority: 10, label: 'LAN' },
      ],
    });
    const macLocalInfra = {
      machine_infra_id: 'host-macbook-1111aaaa',
      config: { enabled: true, bind_addr: '0.0.0.0:8420', auth_mode: 'oidc' as const, connectivity: 'tailscale' as const, endpoints: [], monitoring_enabled: true, ups_policy_enabled: false, updated_at: '2026-12-12T00:00:00Z' },
      detected_urls: ['http://192.168.1.42:8420', 'http://100.64.0.11:8420'],
      peer_listener_urls: ['http://192.168.1.42:8420', 'http://100.64.0.11:8420'],
      peer_listener_active: true,
    };

    // 1. Cloud bundle missing Mac -> must auto-publish
    assert.equal(
      needsCloudMachinePublish({
        cloudBundle: {
          managed_infras: [],
          profile: { devices: [] } as never,
        },
        localManagedInfras: [macHost],
        localInfra: macLocalInfra,
        selfClientId: 'mac-client-1',
      }),
      true
    );

    // 2. Once published with matching endpoints -> no redundant push
    assert.equal(
      needsCloudMachinePublish({
        cloudBundle: {
          managed_infras: [macHost],
          profile: {
            devices: [
              {
                client_id: 'mac-client-1',
                device_name: 'MacBook Pro',
                platform: 'desktop',
                last_sync_at: '2026-12-12T01:00:00Z',
                collab_endpoints: ['http://100.64.0.11:8420', 'http://192.168.1.42:8420'],
              },
            ],
          } as never,
        },
        localManagedInfras: [macHost],
        localInfra: macLocalInfra,
        selfClientId: 'mac-client-1',
      }),
      false
    );

    // 3. If Mac switches Wi-Fi IP -> must republish updated endpoint
    const movedMacHost = makeInfra({
      id: 'host-macbook-1111aaaa',
      name: 'MacBook Pro',
      endpoint: 'http://100.64.0.11:8420',
      endpoints: [
        { kind: 'tailscale', url: 'http://100.64.0.11:8420', priority: 20, label: 'TS' },
        { kind: 'lan', url: 'http://10.0.0.99:8420', priority: 10, label: 'LAN' },
      ],
    });
    assert.equal(
      needsCloudMachinePublish({
        cloudBundle: {
          managed_infras: [macHost],
          profile: {
            devices: [
              {
                client_id: 'mac-client-1',
                device_name: 'MacBook Pro',
                platform: 'desktop',
                last_sync_at: '2026-12-12T01:00:00Z',
                collab_endpoints: ['http://100.64.0.11:8420', 'http://192.168.1.42:8420'],
              },
            ],
          } as never,
        },
        localManagedInfras: [movedMacHost],
        localInfra: { ...macLocalInfra, peer_listener_urls: ['http://100.64.0.11:8420', 'http://10.0.0.99:8420'] },
        selfClientId: 'mac-client-1',
      }),
      true
    );
  });

  it('isSelfDesktopMachineInfra deduplicates this PC remote-access entry by LAN/Tailscale host without false-matching other hosts or bridges', () => {
    const windowsLocalInfra = {
      machine_infra_id: 'host-workstation-current',
      detected_urls: ['http://192.168.77.129:8420', 'http://172.17.0.1:8420'],
      peer_listener_urls: ['http://192.168.77.129:8420'],
      tailscale: { ip: '100.101.132.99', dns_name: 'workstation.tailnet.ts.net' },
    };

    // Remote-access record for THIS PC (even with a different ID, port, or missing auto_hosted_peer)
    const selfRemoteEntry = makeInfra({
      id: 'infra-workstation-legacy',
      name: 'WORKSTATION',
      endpoint: 'http://192.168.77.129:8430',
      endpoints: [{ kind: 'lan', url: 'http://192.168.77.129:8430', priority: 10 }],
      metadata: {},
    });
    const selfByTailscale = makeInfra({
      id: 'infra-workstation-ts',
      name: 'WORKSTATION',
      endpoint: 'http://100.101.132.99:8420',
      endpoints: [{ kind: 'tailscale', url: 'http://100.101.132.99:8420', priority: 20 }],
      metadata: {},
    });

    // Other real computers on the same account must remain visible
    const homelab = makeInfra({
      id: 'infra-homelab',
      name: 'homelab',
      endpoint: 'http://192.168.77.95:8420',
      endpoints: [
        { kind: 'lan', url: 'http://192.168.77.95:8420', priority: 10 },
        { kind: 'lan', url: 'http://172.17.0.1:8420', priority: 50 },
      ],
      metadata: {},
    });
    const macbook = makeInfra({
      id: 'infra-mbp',
      name: 'Alices-MBP',
      endpoint: 'http://100.101.132.27:8420',
      endpoints: [{ kind: 'tailscale', url: 'http://100.101.132.27:8420', priority: 20 }],
      metadata: {},
    });

    assert.equal(isSelfDesktopMachineInfra(selfRemoteEntry, windowsLocalInfra), true);
    assert.equal(isSelfDesktopMachineInfra(selfByTailscale, windowsLocalInfra), true);
    assert.equal(isSelfDesktopMachineInfra(homelab, windowsLocalInfra), false);
    assert.equal(isSelfDesktopMachineInfra(macbook, windowsLocalInfra), false);
  });

  it('isLocalSubEnvironmentHost groups local WSL distros and Windows interop under Local PC while keeping remote hosts', () => {
    assert.equal(
      isLocalSubEnvironmentHost({
        host_id: 'wsl-Ubuntu',
        transport: 'wsl_distro',
        relation: 'local_workspace',
        default_driver: 'wsl',
      }),
      true
    );
    assert.equal(isLocalSubEnvironmentHost({ id: 'wsl-Debian' }), true);
    assert.equal(isLocalSubEnvironmentHost({ host_id: 'windows-host', transport: 'windows_host' }), true);
    assert.equal(isLocalSubEnvironmentHost({ id: 'local-default' }), true);
    assert.equal(
      isLocalSubEnvironmentHost({
        host_id: 'proxmox-homelab',
        transport: 'ssh',
        relation: 'remote',
        default_driver: 'proxmox',
      }),
      false
    );
    // Peer-federated remote infra (connects via peer daemon without SSH) uses transport='local_shell'
    assert.equal(
      isLocalSubEnvironmentHost({
        host_id: 'homelab-5ee2ef81',
        transport: 'local_shell',
        relation: 'linked_resource',
      }),
      false
    );
  });
});
