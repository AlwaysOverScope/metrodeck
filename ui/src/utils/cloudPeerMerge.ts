/**
 * Pure merge & self-machine identification helpers for multi-machine Direct Machines and
 * automatic same-account collaboration across Mac, PC, Linux, and Android.
 */

import type {
  HostSpec,
  InfraEndpointCandidate,
  LocalInfraStatusResponse,
  ManagedInfraSpec,
  SetupSyncBundle,
  SyncedDeviceRecord,
} from '@/types/protocol';

function isLoopbackUrl(raw: string): boolean {
  try {
    const u = new URL(raw.trim());
    const h = u.hostname.toLowerCase().replace(/^\[|\]$/g, '');
    return h === 'localhost' || h === '127.0.0.1' || h === '::1';
  } catch {
    return true;
  }
}

function normalizeOrigin(raw: string): string {
  try {
    const u = new URL(raw.trim());
    return `${u.protocol}//${u.host}`.toLowerCase();
  } catch {
    return raw.trim().replace(/\/+$/, '').toLowerCase();
  }
}

/**
 * Extracts non-loopback reachable daemon endpoints for advertising on `profile.devices`
 * so same-account peers can auto-elect this machine as a realtime collab hub.
 */
export function extractLocalCollabEndpoints(
  localInfra: Pick<
    LocalInfraStatusResponse,
    'config' | 'detected_urls' | 'endpoints' | 'peer_listener_urls' | 'peer_listener_active'
  > | null | undefined
): string[] {
  if (!localInfra) return [];
  const enabled = Boolean(localInfra.config?.enabled);
  const peerActive = Boolean(localInfra.peer_listener_active) || (localInfra.peer_listener_urls?.length ?? 0) > 0;
  if (!enabled && !peerActive) return [];

  const raw: Array<string | null | undefined> = [
    ...(localInfra.peer_listener_urls ?? []),
    ...(localInfra.endpoints ?? []).map((e) => e.url),
    ...(localInfra.detected_urls ?? []),
    localInfra.config?.public_url,
  ];
  const seen = new Set<string>();
  const out: string[] = [];
  for (const item of raw) {
    const clean = (item ?? '').trim().replace(/\/+$/, '');
    if (!clean || isLoopbackUrl(clean)) continue;
    const key = normalizeOrigin(clean);
    if (seen.has(key)) continue;
    seen.add(key);
    out.push(clean);
  }
  return out;
}

/**
 * LWW-merges `profile.devices` across local & remote cloud snapshots (by `client_id`),
 * keeping the newer `last_sync_at` while preserving non-empty `collab_endpoints`.
 */
export function mergeSyncedDevicesList(
  localDevices: ReadonlyArray<SyncedDeviceRecord> | null | undefined,
  remoteDevices: ReadonlyArray<SyncedDeviceRecord> | null | undefined
): SyncedDeviceRecord[] {
  const byId = new Map<string, SyncedDeviceRecord>();

  const upsert = (dev: SyncedDeviceRecord) => {
    const cid = (dev.client_id ?? '').trim();
    if (!cid) return;
    const existing = byId.get(cid);
    if (!existing) {
      byId.set(cid, {
        ...dev,
        client_id: cid,
        collab_endpoints: dev.collab_endpoints ? [...dev.collab_endpoints] : undefined,
      });
      return;
    }
    const existingTs = existing.last_sync_at || '';
    const incomingTs = dev.last_sync_at || '';
    const incomingNewer = incomingTs >= existingTs;
    const primary = incomingNewer ? dev : existing;
    const fallback = incomingNewer ? existing : dev;
    const endpoints =
      primary.collab_endpoints && primary.collab_endpoints.length > 0
        ? [...primary.collab_endpoints]
        : fallback.collab_endpoints && fallback.collab_endpoints.length > 0
          ? [...fallback.collab_endpoints]
          : undefined;
    byId.set(cid, {
      ...primary,
      client_id: cid,
      collab_endpoints: endpoints,
    });
  };

  for (const d of remoteDevices ?? []) upsert(d);
  for (const d of localDevices ?? []) upsert(d);
  return Array.from(byId.values());
}

function dedupEndpoints(list: InfraEndpointCandidate[]): InfraEndpointCandidate[] {
  const seen = new Set<string>();
  const out: InfraEndpointCandidate[] = [];
  for (const ep of list) {
    const k = (ep?.url ?? '').trim().replace(/\/+$/, '').toLowerCase();
    if (!k || seen.has(k)) continue;
    seen.add(k);
    out.push(ep);
  }
  return out;
}

/**
 * LWW-merges `managed_infras` across local & remote cloud bundles while:
 * - Always stripping the machine-local `"local-pc"` alias so Mac and PC never collide on sync.
 * - Respecting deletion tombstones (`deleted_at >= updated_at`).
 * - Preserving both machines' unique `host-<machine_id>` Direct Machine records!
 */
export function mergeSyncedManagedInfrasList(opts: {
  localInfras: ReadonlyArray<ManagedInfraSpec> | null | undefined;
  remoteInfras: ReadonlyArray<ManagedInfraSpec> | null | undefined;
  tombstones?: Record<string, string> | null;
  excludeLocalPc?: boolean;
  selfMachineInfraId?: string | null;
}): ManagedInfraSpec[] {
  const tombstones = opts.tombstones ?? {};
  const excludeLocalPc = opts.excludeLocalPc ?? true;
  const selfId = (opts.selfMachineInfraId ?? '').trim();
  const byId = new Map<string, ManagedInfraSpec>();

  const isTombstoned = (inf: ManagedInfraSpec): boolean => {
    if (selfId && inf.id === selfId) return false;
    const delAt = Object.prototype.hasOwnProperty.call(tombstones, inf.id)
      ? tombstones[inf.id]
      : undefined;
    if (!delAt) return false;
    return !inf.updated_at || delAt >= inf.updated_at;
  };

  for (const inf of opts.remoteInfras ?? []) {
    if (!inf?.id) continue;
    if (excludeLocalPc && inf.id === 'local-pc') continue;
    if (isTombstoned(inf)) continue;
    byId.set(inf.id, inf);
  }

  for (const inf of opts.localInfras ?? []) {
    if (!inf?.id) continue;
    if (excludeLocalPc && inf.id === 'local-pc') continue;
    if (isTombstoned(inf)) continue;
    const prev = byId.get(inf.id);
    if (!prev) {
      byId.set(inf.id, inf);
      continue;
    }
    const localNewer =
      (selfId && inf.id === selfId) ||
      !prev.updated_at ||
      (Boolean(inf.updated_at) && inf.updated_at >= prev.updated_at);
    const winner = localNewer ? inf : prev;
    const loser = localNewer ? prev : inf;
    byId.set(inf.id, {
      ...winner,
      endpoints: dedupEndpoints([...(winner.endpoints ?? []), ...(loser.endpoints ?? [])]),
    });
  }

  return Array.from(byId.values());
}

export function extractComparableHost(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  let host = '';
  try {
    const withScheme = trimmed.includes('://') ? trimmed : `http://${trimmed}`;
    host = new URL(withScheme).hostname.toLowerCase();
  } catch {
    host = trimmed.replace(/^https?:\/\//i, '').split('/')[0].split(':')[0].toLowerCase();
  }
  host = host.replace(/^\[|\]$/g, '').replace(/\.$/, '');
  if (!host || host === 'localhost' || host === '127.0.0.1' || host === '::1' || host === '0.0.0.0') {
    return null;
  }
  // Never match on common Docker / libvirt / Hyper-V local virtual bridge gateways,
  // since multiple physical machines can share 172.17.0.1 or 192.168.122.1.
  if (
    /^172\.(1[6-9]|2\d|3[01])\.\d+\.1$/.test(host) ||
    host === '192.168.122.1' ||
    host === '10.0.2.2'
  ) {
    return null;
  }
  return host;
}

/**
 * Returns `true` when `infra` represents *this* desktop machine itself (so Desktop UI keeps it
 * under "Local PC" / "This Machine" while showing all other same-account Mac/PC/Homelab machines).
 */
export function isSelfDesktopMachineInfra(
  infra: Pick<ManagedInfraSpec, 'id' | 'mode' | 'endpoint' | 'endpoints' | 'metadata'>,
  localInfra: Pick<
    LocalInfraStatusResponse,
    'machine_infra_id' | 'config' | 'detected_urls' | 'endpoints' | 'peer_listener_urls' | 'tailscale'
  > | null | undefined
): boolean {
  if (infra.id === 'local-pc' || infra.mode === 'local_hosted') return true;
  const selfId = localInfra?.machine_infra_id?.trim();
  if (selfId && infra.id === selfId) return true;

  if (localInfra) {
    const localOrigins = new Set<string>();
    const localHosts = new Set<string>();
    const rawLocal: Array<string | null | undefined> = [
      ...(localInfra.peer_listener_urls ?? []),
      ...(localInfra.endpoints ?? []).map((e) => e.url),
      ...(localInfra.detected_urls ?? []),
      localInfra.config?.public_url,
      localInfra.tailscale?.ip ? `http://${localInfra.tailscale.ip}` : null,
      localInfra.tailscale?.dns_name ? `http://${localInfra.tailscale.dns_name}` : null,
    ];
    for (const u of rawLocal) {
      if (!u || isLoopbackUrl(u)) continue;
      const host = extractComparableHost(u);
      if (!host) continue;
      localOrigins.add(normalizeOrigin(u));
      localHosts.add(host);
    }
    if (localOrigins.size > 0 || localHosts.size > 0) {
      const daemonEndpointsFromMeta = (infra.metadata?.daemon_endpoints ?? '')
        .split(/[,;\n]/)
        .map((s) => s.trim())
        .filter(Boolean);
      const infraUrls = [
        infra.endpoint,
        ...(infra.endpoints ?? []).map((e) => e.url),
        infra.metadata?.daemon_endpoint,
        ...daemonEndpointsFromMeta,
      ].filter((u): u is string => Boolean(u && !isLoopbackUrl(u)));
      if (
        infraUrls.some((u) => {
          const h = extractComparableHost(u);
          if (!h) return false;
          return localOrigins.has(normalizeOrigin(u)) || localHosts.has(h);
        })
      ) {
        return true;
      }
    }
  }
  return false;
}

/**
 * Returns `true` for local cross-boundary sub-environments (WSL distros, Windows host interop,
 * local shell workspace) that belong grouped under "Local PC" rather than as separate computers
 * in the new-session Host selector.
 */
export function isLocalSubEnvironmentHost(target: {
  id?: string | null;
  host_id?: string | null;
  transport?: string | null;
  relation?: string | null;
  default_driver?: string | null;
}): boolean {
  const id = (target.host_id ?? target.id ?? '').trim().toLowerCase();
  if (
    id === 'local-default' ||
    id === 'local-workspace' ||
    id === 'local-pc' ||
    id === 'windows-host' ||
    id.startsWith('wsl:') ||
    id.startsWith('wsl-')
  ) {
    return true;
  }
  const relation = (target.relation ?? '').trim().toLowerCase();
  if (relation === 'local_workspace') return true;
  const driver = (target.default_driver ?? '').trim().toLowerCase();
  if (driver === 'wsl' || driver === 'windows-interop') return true;
  const transport = (target.transport ?? '').trim().toLowerCase();
  if (transport === 'windows_host' || transport === 'wsl_distro') {
    return true;
  }
  if (transport === 'local_shell') {
    // Peer-federated remote infras (e.g. `homelab-*`) also advertise `transport: 'local_shell'`
    // when connecting over peer federation instead of SSH; only treat `local_shell` as a local
    // sub-environment when no remote machine ID/relation is present.
    const isRemoteRelation =
      relation === 'default_host' ||
      relation === 'linked_resource' ||
      relation === 'active_agent' ||
      relation === 'registered_host' ||
      relation === 'remote';
    if (!id && !isRemoteRelation) {
      return true;
    }
  }
  return false;
}

export function isRawIpOrUrlName(name: string | null | undefined): boolean {
  const trimmed = (name ?? '').trim();
  if (!trimmed) return true;
  if (/^https?:\/\//i.test(trimmed)) return true;
  const hostPart = trimmed.replace(/:\d+$/, '');
  // Full IPv4, truncated IPv4 octet prefix (e.g. "192" from "192.168.77.95".split('.')[0]),
  // or IP-prefix + transport suffix (e.g. "192-tailscale", "192 · tailscale", "100-lan").
  if (/^\d{1,3}(?:\.\d{1,3}){0,3}$/.test(hostPart)) return true;
  if (/^\d{1,3}(?:\.\d{1,3}){0,3}(?:[\s·_-]+(?:tailscale|netbird|lan|local|vpn|host|node|peer|http|https))$/i.test(hostPart)) {
    return true;
  }
  if (/^\[?[0-9a-f:]+\]?$/i.test(hostPart) && hostPart.includes(':')) return true;
  return false;
}

export function extractMachineComparableHosts(
  infra: Pick<ManagedInfraSpec, 'endpoint' | 'endpoints' | 'metadata'>,
  extraUrls?: ReadonlyArray<string | null | undefined>
): string[] {
  const daemonEndpointsFromMeta = (infra.metadata?.daemon_endpoints ?? '')
    .split(/[,;\n]/)
    .map((s) => s.trim())
    .filter(Boolean);
  const rawUrls = [
    infra.endpoint,
    ...(infra.endpoints ?? []).map((e) => e.url),
    infra.metadata?.daemon_endpoint,
    infra.metadata?.tailscale_dns,
    infra.metadata?.tailscale_ip,
    infra.metadata?.lan_ip,
    ...daemonEndpointsFromMeta,
    ...(extraUrls ?? []),
  ].filter((u): u is string => Boolean(u && !isLoopbackUrl(u)));
  const hosts = new Set<string>();
  for (const u of rawUrls) {
    const h = extractComparableHost(u);
    if (h) hosts.add(h);
  }
  return Array.from(hosts);
}

function inferFriendlyMachineName(
  winner: ManagedInfraSpec,
  endpoints: ReadonlyArray<InfraEndpointCandidate>
): string {
  if (!isRawIpOrUrlName(winner.name)) return winner.name;
  for (const candidate of [winner.metadata?.node_name, winner.metadata?.hostname]) {
    const trimmed = (candidate ?? '').trim();
    if (trimmed && !isRawIpOrUrlName(trimmed)) return trimmed;
  }
  const allUrls = [winner.endpoint, ...endpoints.map((e) => e.url)].filter(Boolean);
  for (const raw of allUrls) {
    const host = extractComparableHost(raw);
    if (!host) continue;
    if (host.endsWith('.ts.net')) {
      const prefix = host.split('.')[0]?.trim();
      if (prefix && !isRawIpOrUrlName(prefix)) return prefix;
    }
  }
  return winner.name;
}

function scoreInfraDuplicateCandidate(inf: ManagedInfraSpec): number {
  let score = 0;
  if (!isRawIpOrUrlName(inf.name)) score += 100;
  if (inf.health === 'healthy') score += 40;
  else if (inf.health === 'warning') score += 20;
  if (inf.auth_mode === 'oidc') score += 15;
  if ((inf.endpoints ?? []).some((e) => e.kind === 'tailscale' || e.kind === 'netbird')) score += 15;
  if (/:8420(\/|$)/.test(inf.endpoint || '')) score += 10;
  score += Math.min(10, (inf.endpoints ?? []).length * 2);
  return score;
}

/**
 * Collapses duplicate `ManagedInfraSpec` records that represent the exact same physical remote
 * machine (sharing a non-virtual, non-loopback LAN or Tailscale IP/hostname — e.g. an IP-named
 * `192` or `192.168.77.95` entry alongside a named `homelab` entry), preferring the human-named
 * healthy daemon record while preserving unique endpoints from all duplicates and reporting
 * absorbed duplicate IDs so project bindings cannot resurrect dropped entries.
 */
export function dedupeManagedInfrasWithAliases(
  infras: ReadonlyArray<ManagedInfraSpec>,
  liveEndpoints?: Record<string, { url?: string } | undefined>
): { items: ManagedInfraSpec[]; droppedIds: Set<string> } {
  const groups: Array<{ hostSet: Set<string>; items: ManagedInfraSpec[] }> = [];

  for (const inf of infras) {
    const liveUrl =
      liveEndpoints && Object.prototype.hasOwnProperty.call(liveEndpoints, inf.id)
        ? liveEndpoints[inf.id]?.url
        : undefined;
    const hosts = extractMachineComparableHosts(inf, liveUrl ? [liveUrl] : undefined);
    if (hosts.length === 0) {
      groups.push({ hostSet: new Set(), items: [inf] });
      continue;
    }
    // Find all existing groups sharing any host with `inf` (handles transitive LAN <-> Tailscale overlap).
    const matchingIdxs: number[] = [];
    for (let i = 0; i < groups.length; i++) {
      if (hosts.some((h) => groups[i].hostSet.has(h))) {
        matchingIdxs.push(i);
      }
    }
    if (matchingIdxs.length === 0) {
      groups.push({ hostSet: new Set(hosts), items: [inf] });
    } else {
      const target = groups[matchingIdxs[0]];
      target.items.push(inf);
      for (const h of hosts) target.hostSet.add(h);
      for (let m = matchingIdxs.length - 1; m >= 1; m--) {
        const other = groups[matchingIdxs[m]];
        target.items.push(...other.items);
        for (const h of other.hostSet) target.hostSet.add(h);
        groups.splice(matchingIdxs[m], 1);
      }
    }
  }

  const droppedIds = new Set<string>();
  const items = groups.map((g) => {
    const sorted =
      g.items.length === 1
        ? g.items
        : [...g.items].sort((a, b) => {
            const diff = scoreInfraDuplicateCandidate(b) - scoreInfraDuplicateCandidate(a);
            if (diff !== 0) return diff;
            return (b.updated_at || '').localeCompare(a.updated_at || '');
          });
    const winner = sorted[0];
    for (let i = 1; i < sorted.length; i++) {
      droppedIds.add(sorted[i].id);
    }
    const allEndpoints: InfraEndpointCandidate[] = [];
    for (const item of sorted) {
      for (const ep of item.endpoints ?? []) allEndpoints.push(ep);
      if (item.endpoint) {
        allEndpoints.push({
          kind: item.endpoint.includes('.ts.net') || /100\.(6[4-9]|[7-9]\d|1[0-1]\d|12[0-7])\./.test(item.endpoint)
            ? 'tailscale'
            : 'lan',
          url: item.endpoint,
          priority: 25,
        });
      }
    }
    const mergedEndpoints = dedupEndpoints(allEndpoints);
    const resolvedName = inferFriendlyMachineName(winner, mergedEndpoints);
    if (g.items.length === 1 && resolvedName === winner.name) {
      return winner;
    }
    return {
      ...winner,
      name: resolvedName,
      endpoints: g.items.length === 1 ? winner.endpoints : mergedEndpoints,
    };
  });

  return { items, droppedIds };
}

export function dedupeManagedInfrasByHost(
  infras: ReadonlyArray<ManagedInfraSpec>,
  liveEndpoints?: Record<string, { url?: string } | undefined>
): ManagedInfraSpec[] {
  return dedupeManagedInfrasWithAliases(infras, liveEndpoints).items;
}

/**
 * Filters legacy `HostSpec` entries whose `lockai_endpoint` points to the same non-virtual host IP
 * or hostname as an already-registered `ManagedInfraSpec` (preventing e.g. `192.168.77.95` and
 * `homelab` from showing up as two separate machines).
 */
export function dedupeLegacyHostsAgainstInfras(
  hosts: ReadonlyArray<HostSpec>,
  managedInfras: ReadonlyArray<ManagedInfraSpec>
): HostSpec[] {
  const infraHosts = new Set<string>();
  const infraNames = new Set<string>();
  for (const inf of managedInfras) {
    if (inf.name.trim()) infraNames.add(inf.name.trim().toLowerCase());
    for (const h of extractMachineComparableHosts(inf)) infraHosts.add(h);
  }
  return hosts.filter((h) => {
    const epHost = extractComparableHost(h.lockai_endpoint || '');
    if (epHost && infraHosts.has(epHost)) return false;
    const nameHost = extractComparableHost(h.name || '');
    if (nameHost && infraHosts.has(nameHost)) return false;
    const normName = (h.name || '').trim().toLowerCase();
    if (normName && infraNames.has(normName)) return false;
    return true;
  });
}

/**
 * Returns `true` when this desktop machine has a local `host-<machine_id>` peer record or
 * advertisable `collab_endpoints` that are missing or stale in the latest synced cloud bundle —
 * meaning we should automatically push once so other Mac/PC devices immediately discover us.
 */
export function needsCloudMachinePublish(opts: {
  cloudBundle: Pick<SetupSyncBundle, 'managed_infras' | 'profile'> | null | undefined;
  localManagedInfras: ReadonlyArray<ManagedInfraSpec> | null | undefined;
  localInfra: Pick<
    LocalInfraStatusResponse,
    'machine_infra_id' | 'config' | 'detected_urls' | 'endpoints' | 'peer_listener_urls' | 'peer_listener_active'
  > | null | undefined;
  selfClientId: string;
}): boolean {
  const selfMachineId = opts.localInfra?.machine_infra_id?.trim() || '';
  const selfLocalInfra = selfMachineId
    ? (opts.localManagedInfras ?? []).find((m) => m.id === selfMachineId) ?? null
    : null;
  const selfCollabEndpoints = extractLocalCollabEndpoints(opts.localInfra);

  if (!selfLocalInfra && selfCollabEndpoints.length === 0) {
    return false;
  }

  if (!opts.cloudBundle) {
    return true;
  }

  if (selfLocalInfra) {
    const remoteEntry = (opts.cloudBundle.managed_infras ?? []).find((m) => m.id === selfMachineId);
    if (!remoteEntry) return true;
    const localUrls = (selfLocalInfra.endpoints ?? []).map((e) => normalizeOrigin(e.url)).sort();
    const remoteUrls = (remoteEntry.endpoints ?? []).map((e) => normalizeOrigin(e.url)).sort();
    if (
      normalizeOrigin(selfLocalInfra.endpoint || '') !== normalizeOrigin(remoteEntry.endpoint || '') ||
      JSON.stringify(localUrls) !== JSON.stringify(remoteUrls) ||
      selfLocalInfra.auth_mode !== remoteEntry.auth_mode
    ) {
      return true;
    }
  }

  if (selfCollabEndpoints.length > 0 && opts.selfClientId.trim()) {
    const remoteDev = (opts.cloudBundle.profile?.devices ?? []).find(
      (d) => d.client_id === opts.selfClientId
    );
    if (!remoteDev) return true;
    const localEps = [...selfCollabEndpoints].map(normalizeOrigin).sort();
    const remoteEps = [...(remoteDev.collab_endpoints ?? [])].map(normalizeOrigin).sort();
    if (JSON.stringify(localEps) !== JSON.stringify(remoteEps)) {
      return true;
    }
  }

  return false;
}

