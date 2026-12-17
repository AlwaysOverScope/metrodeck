/**
 * Pure merge & self-machine identification helpers for multi-machine Direct Machines and
 * automatic same-account collaboration across Mac, PC, Linux, and Android.
 */

import type {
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
    const delAt = tombstones[inf.id];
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

function extractComparableHost(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (isLoopbackUrl(trimmed)) return null;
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
    id.startsWith('wsl-')
  ) {
    return true;
  }
  const transport = (target.transport ?? '').trim().toLowerCase();
  if (transport === 'local_shell' || transport === 'windows_host' || transport === 'wsl_distro') {
    return true;
  }
  const relation = (target.relation ?? '').trim().toLowerCase();
  if (relation === 'local_workspace') return true;
  const driver = (target.default_driver ?? '').trim().toLowerCase();
  if (driver === 'wsl' || driver === 'windows-interop') return true;
  return false;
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

