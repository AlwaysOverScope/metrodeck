import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  buildUtilizationPaths,
  dedupeStandaloneInfraNodes,
  extractMetricValues,
  mergeTelemetryHistory,
  telemetryToHistoryPoint,
} from '../src/utils/resourceUtilization.ts';
import {
  dedupeLegacyHostsAgainstInfras,
  dedupeManagedInfrasByHost,
  dedupeManagedInfrasWithAliases,
  isRawIpOrUrlName,
} from '../src/utils/cloudPeerMerge.ts';
import { buildMigratedRemoteInfraPayload } from '../src/utils/localCorePolicy.ts';
import type { HostSpec, InfraSnapshot, ManagedInfraSpec, TelemetryHistoryPoint } from '../src/types/protocol.ts';

function makeInfra(id: string, name: string): ManagedInfraSpec {
  return {
    id,
    name,
    mode: 'host_node',
    endpoint: 'http://100.70.189.55:8420',
    endpoints: [],
    connectivity: 'tailscale',
    auth_mode: 'oidc',
    allocation_mode: 'shared_host',
    drivers: ['local', 'tmux'],
    has_credentials: false,
    health: 'healthy',
    tags: [],
    metadata: {},
    created_at: '2026-12-17T00:00:00Z',
    updated_at: '2026-12-17T00:00:00Z',
  };
}

function makeSnapshot(overrides: Partial<InfraSnapshot> & { node_id: string; name: string }): InfraSnapshot {
  return {
    node_id: overrides.node_id,
    name: overrides.name,
    kind: overrides.kind ?? 'homelab_host',
    health: overrides.health ?? 'healthy',
    compute: overrides.compute ?? null,
    ups: overrides.ups ?? null,
    labels: overrides.labels ?? {},
    extra: overrides.extra ?? {},
    alerts: overrides.alerts ?? [],
    observed_at: overrides.observed_at ?? '2026-12-17T00:00:00Z',
  };
}

describe('resourceUtilization helpers', () => {
  it('converts ComputeTelemetry into TelemetryHistoryPoint with clamped percentages', () => {
    const pt = telemetryToHistoryPoint(
      {
        cpu_usage_pct: 37.44,
        memory_used_mb: 16384,
        memory_total_mb: 65536,
        disk_used_gb: 500,
        disk_total_gb: 2000,
      },
      '2026-12-17T12:00:00Z'
    );
    assert.ok(pt);
    assert.equal(pt.cpu_usage_pct, 37.4);
    assert.equal(pt.memory_pct, 25);
    assert.equal(pt.disk_pct, 25);
    assert.equal(telemetryToHistoryPoint({}), null);
  });

  it('merges daemon history and live polls chronologically, deduping bursts and capping length', () => {
    const existing: TelemetryHistoryPoint[] = [
      { observed_at: '2026-12-17T12:00:00Z', cpu_usage_pct: 10, memory_pct: 30 },
      { observed_at: '2026-12-17T12:00:15Z', cpu_usage_pct: 20, memory_pct: 32 },
    ];
    const incoming: TelemetryHistoryPoint[] = [
      // Burst within 1s of 12:00:15 replaces that slot
      { observed_at: '2026-12-17T12:00:16Z', cpu_usage_pct: 22, memory_pct: 33 },
      { observed_at: '2026-12-17T12:00:30Z', cpu_usage_pct: 45, memory_pct: 40 },
    ];

    const merged = mergeTelemetryHistory(existing, incoming, 60);
    assert.equal(merged.length, 3);
    assert.deepEqual(extractMetricValues(merged, 'cpu'), [10, 22, 45]);
    assert.deepEqual(extractMetricValues(merged, 'memory'), [30, 33, 40]);

    const capped = mergeTelemetryHistory(merged, [], 2);
    assert.deepEqual(extractMetricValues(capped, 'cpu'), [22, 45]);
  });

  it('renders a clean baseline path even on a single live telemetry sample', () => {
    const single = buildUtilizationPaths([40], 640, 128, 10, 8);
    assert.equal(single.pointCount, 1);
    assert.ok(single.linePath.startsWith('M0,'));
    assert.ok(single.linePath.includes('L640.0,'));
    assert.ok(single.areaPath.endsWith('Z'));
    assert.equal(single.lastPoint?.value, 40);

    const multi = buildUtilizationPaths([10, 50, 90], 640, 128, 10, 8);
    assert.equal(multi.pointCount, 3);
    assert.equal(multi.lastPoint?.x, 640);
    assert.equal(multi.lastPoint?.value, 90);

    const empty = buildUtilizationPaths([], 640, 128);
    assert.equal(empty.linePath, '');
    assert.equal(empty.lastPoint, null);
  });

  it('deduplicates managed machine snapshots like homelab while keeping standalone UPS and unlinked nodes', () => {
    const managed = [makeInfra('infra-homelab', 'homelab'), makeInfra('infra-mbp', 'Alexanders-MBP')];
    const nodes: InfraSnapshot[] = [
      makeSnapshot({ node_id: 'infra-homelab', name: 'homelab', compute: { cpu_usage_pct: 25 } }),
      makeSnapshot({ node_id: 'legacy-homelab-id', name: 'Homelab', compute: { cpu_usage_pct: 25 } }),
      makeSnapshot({ node_id: 'do-nyc3-01', name: 'do-nyc3-01', compute: { cpu_usage_pct: 55 } }),
      makeSnapshot({
        node_id: 'infra-homelab',
        name: 'Homelab UPS',
        ups: { status: 'OL', battery_charge_pct: 100 },
      }),
    ];

    const standalone = dedupeStandaloneInfraNodes(nodes, managed, 'infra-local-win');
    assert.deepEqual(
      standalone.map((n) => n.name),
      ['do-nyc3-01', 'Homelab UPS']
    );
  });

  it('collapses 192.168.50.95 and homelab sharing the same IP into one homelab machine with merged endpoints', () => {
    const rawIpDup: ManagedInfraSpec = {
      ...makeInfra('infra-ip-dup', '192.168.50.95'),
      endpoint: 'http://192.168.50.95:8430',
      endpoints: [{ kind: 'lan', url: 'http://192.168.50.95:8430', priority: 10 }],
      auth_mode: 'disabled',
      health: 'offline',
    };
    const homelab: ManagedInfraSpec = {
      ...makeInfra('infra-homelab', 'homelab'),
      endpoint: 'http://192.168.50.95:8420',
      endpoints: [
        { kind: 'tailscale', url: 'http://100.70.189.55:8420', priority: 10 },
        { kind: 'lan', url: 'http://192.168.50.95:8420', priority: 20 },
      ],
      auth_mode: 'oidc',
      health: 'healthy',
    };
    const macbook: ManagedInfraSpec = {
      ...makeInfra('infra-mbp', 'Alexanders-MBP'),
      endpoint: 'http://100.101.132.27:8420',
      endpoints: [{ kind: 'tailscale', url: 'http://100.101.132.27:8420', priority: 10 }],
    };

    const deduped = dedupeManagedInfrasByHost([rawIpDup, homelab, macbook]);
    assert.deepEqual(
      deduped.map((m) => m.name),
      ['homelab', 'Alexanders-MBP']
    );
    assert.ok(deduped[0].endpoints?.some((e) => e.url === 'http://100.70.189.55:8420'));
    assert.ok(deduped[0].endpoints?.some((e) => e.url === 'http://192.168.50.95:8420'));

    const legacyHosts: HostSpec[] = [
      {
        id: 'host-lan-192',
        name: '192.168.50.95',
        provider: 'ssh',
        lockai_endpoint: 'http://192.168.50.95:8430',
        default_driver: 'local',
        multi_tenant_vm: false,
        config: {},
      },
      {
        id: 'host-proxmox',
        name: 'proxmox-01',
        provider: 'proxmox',
        lockai_endpoint: 'https://10.0.0.50:8006',
        default_driver: 'proxmox',
        multi_tenant_vm: true,
        config: {},
      },
    ];
    const filteredHosts = dedupeLegacyHostsAgainstInfras(legacyHosts, deduped);
    assert.deepEqual(
      filteredHosts.map((h) => h.name),
      ['proxmox-01']
    );

    const ipNamedSnap = makeSnapshot({
      node_id: 'node-192',
      name: '192.168.50.95',
      compute: { cpu_usage_pct: 12 },
    });
    assert.deepEqual(dedupeStandaloneInfraNodes([ipNamedSnap], deduped), []);
  });

  it('collapses truncated "192" / "192-tailscale" migrated duplicates into homelab and stops IPv4 truncation', () => {
    assert.equal(isRawIpOrUrlName('192'), true);
    assert.equal(isRawIpOrUrlName('192-tailscale'), true);
    assert.equal(isRawIpOrUrlName('192 · tailscale'), true);
    assert.equal(isRawIpOrUrlName('192.168.50.95'), true);
    assert.equal(isRawIpOrUrlName('homelab'), false);

    // Migrated IPv4 URL must keep full IP, never truncate to "192".
    assert.equal(
      buildMigratedRemoteInfraPayload('http://192.168.50.95:8420')?.name,
      '192.168.50.95'
    );

    const truncated192: ManagedInfraSpec = {
      ...makeInfra('infra-192-dup', '192'),
      endpoint: 'http://192.168.50.95:8420',
      endpoints: [
        { kind: 'lan', url: 'http://192.168.50.95:8420', priority: 10 },
        { kind: 'tailscale', url: 'http://100.70.189.55:8420', priority: 5 },
      ],
      auth_mode: 'oidc',
      health: 'healthy',
      updated_at: '2026-12-18T00:00:00Z',
    };
    const homelab: ManagedInfraSpec = {
      ...makeInfra('infra-homelab', 'homelab'),
      endpoint: 'http://100.70.189.55:8420',
      endpoints: [{ kind: 'tailscale', url: 'http://100.70.189.55:8420', priority: 10 }],
      auth_mode: 'oidc',
      health: 'healthy',
      updated_at: '2026-12-17T00:00:00Z',
    };

    const { items, droppedIds } = dedupeManagedInfrasWithAliases([truncated192, homelab]);
    assert.deepEqual(
      items.map((m) => m.name),
      ['homelab']
    );
    assert.equal(droppedIds.has('infra-192-dup'), true);

    // Even a standalone "192" record upgrades its display name from its Tailscale DNS endpoint
    const solo192: ManagedInfraSpec = {
      ...makeInfra('infra-solo-192', '192'),
      endpoint: 'http://192.168.50.95:8420',
      endpoints: [
        { kind: 'tailscale', url: 'http://sorrerserver.tailaec756.ts.net:8420', priority: 10 },
        { kind: 'lan', url: 'http://192.168.50.95:8420', priority: 20 },
      ],
    };
    assert.deepEqual(
      dedupeManagedInfrasByHost([solo192]).map((m) => m.name),
      ['sorrerserver']
    );
  });
});
