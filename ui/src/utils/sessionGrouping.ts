import type { ManagedInfraSpec } from '@/types/protocol';

export interface ConnectedInfraMatchInput {
  serverUrl: string;
  lastConnectedServerUrl?: string;
  lastConnectedInfraId?: string | null;
  localInfraNodeName?: string | null;
  localInfraUrls?: string[];
  managedInfras: ManagedInfraSpec[];
  infraLiveEndpoints: Record<string, { url: string; online: boolean }>;
  isLocalhost: (url: string) => boolean;
  /** When explicitly `false` and `serverUrl` is localhost, ignore stale remote `lastConnected*` fallbacks. */
  isOffline?: boolean;
}

function normalizeUrl(url?: string | null): string {
  return (url ?? '').trim().replace(/\/+$/, '').toLowerCase();
}

function extractHost(url: string): string {
  if (!url) return '';
  try {
    return new URL(url).hostname.toLowerCase().replace(/^\[|\]$/g, '').replace(/\.$/, '');
  } catch {
    return '';
  }
}

export function isAutoHostedPeerInfra(
  m: Pick<ManagedInfraSpec, 'mode' | 'metadata' | 'tags'>
): boolean {
  return (
    m.mode === 'local_hosted' ||
    m.metadata?.auto_hosted_peer === 'true' ||
    Boolean(m.tags?.includes('auto_peer'))
  );
}

/**
 * Ranks managed infras so explicit / `control_plane` servers (e.g. `"Homelab"`) ALWAYS take
 * precedence over auto-generated desktop `auto_hosted_peer` records (e.g. `host-labhost-*`)
 * whenever both share a LAN, Tailscale, or public IP/hostname.
 */
export function rankManagedInfrasForMatching(
  infras: ReadonlyArray<ManagedInfraSpec>
): ManagedInfraSpec[] {
  const rank = (m: ManagedInfraSpec): number => {
    const autoPeer = isAutoHostedPeerInfra(m);
    if (m.mode === 'control_plane' && !autoPeer) return 0;
    if (!autoPeer) return 1;
    return 2;
  };
  return [...infras].sort((a, b) => rank(a) - rank(b));
}

function collectInfraUrls(
  m: ManagedInfraSpec,
  infraLiveEndpoints: Record<string, { url: string; online: boolean }>
): string[] {
  return [
    m.endpoint,
    ...(m.endpoints ?? []).map((e) => e.url),
    m.metadata?.daemon_endpoint ?? '',
    ...(m.metadata?.daemon_endpoints ? m.metadata.daemon_endpoints.split(/[,;\n]+/) : []),
    infraLiveEndpoints[m.id]?.url ?? '',
  ]
    .map(normalizeUrl)
    .filter(Boolean);
}

function matchesTargetUrls(
  m: ManagedInfraSpec,
  targetUrls: string[],
  infraLiveEndpoints: Record<string, { url: string; online: boolean }>
): boolean {
  const mUrls = collectInfraUrls(m, infraLiveEndpoints);
  if (mUrls.length === 0) return false;
  const mHosts = new Set(mUrls.map(extractHost).filter(Boolean));
  for (const targetUrl of targetUrls) {
    if (mUrls.includes(targetUrl)) return true;
    const targetHost = extractHost(targetUrl);
    if (targetHost && mHosts.has(targetHost)) return true;
  }
  return false;
}

/**
 * Resolves which managed VM / Machine corresponds to the daemon serving native (`infra_id = null`)
 * sessions — working identically online AND offline (when `infraLiveEndpoints` is empty or
 * `settings.serverUrl` hasn't reconnected yet).
 */
export function resolveConnectedRemoteInfra(
  input: ConnectedInfraMatchInput
): ManagedInfraSpec | null {
  const candidates = rankManagedInfrasForMatching(
    input.managedInfras.filter((m) => m.id !== 'local-pc')
  );
  if (candidates.length === 0) return null;

  const explicitCandidates = candidates.filter((m) => !isAutoHostedPeerInfra(m));
  const activeUrl = normalizeUrl(input.serverUrl);
  const isLiveLocalhost =
    input.isOffline === false && Boolean(activeUrl) && input.isLocalhost(activeUrl);

  const localRemoteUrls = (input.localInfraUrls ?? [])
    .map(normalizeUrl)
    .filter((u) => Boolean(u) && !input.isLocalhost(u));

  const upgradeAutoPeerToExplicit = (matched: ManagedInfraSpec): ManagedInfraSpec => {
    if (!isAutoHostedPeerInfra(matched) || explicitCandidates.length === 0) {
      return matched;
    }
    const overlapUrls = [
      ...collectInfraUrls(matched, input.infraLiveEndpoints).filter((u) => !input.isLocalhost(u)),
      ...localRemoteUrls,
    ];
    if (overlapUrls.length === 0) return matched;
    const explicit = explicitCandidates.find((m) =>
      matchesTargetUrls(m, overlapUrls, input.infraLiveEndpoints)
    );
    return explicit ?? matched;
  };

  if (!isLiveLocalhost) {
    const urlCandidates = [
      activeUrl,
      normalizeUrl(input.lastConnectedServerUrl),
    ].filter((u) => Boolean(u) && !input.isLocalhost(u));

    // 1. Exact URL or hostname match against active or last-connected remote daemon URL
    //    (ranked so explicit / control_plane "Homelab" always wins over duplicate auto_hosted_peer)
    for (const targetUrl of urlCandidates) {
      const byUrl = candidates.find((m) =>
        matchesTargetUrls(m, [targetUrl], input.infraLiveEndpoints)
      );
      if (byUrl) return upgradeAutoPeerToExplicit(byUrl);
    }

    // 1b. Bridge via the connected daemon's own reported LAN/Tailscale/public URLs (e.g. client
    //     connected over a reverse-proxy domain or Tailscale MagicDNS while Homelab stores LAN IP)
    if (localRemoteUrls.length > 0) {
      const byLocalRemote = candidates.find((m) =>
        matchesTargetUrls(m, localRemoteUrls, input.infraLiveEndpoints)
      );
      if (byLocalRemote) return upgradeAutoPeerToExplicit(byLocalRemote);
    }

    // 2. Last known connected infra ID persisted in WorkspaceOfflineSnapshot
    if (input.lastConnectedInfraId && input.lastConnectedInfraId !== 'local-pc') {
      const byId = candidates.find((m) => m.id === input.lastConnectedInfraId);
      if (byId) return upgradeAutoPeerToExplicit(byId);
    }
  }

  // 3. Match daemon's reported `localInfra.node_name` against managed infras
  const localName = input.localInfraNodeName?.trim().toLowerCase();
  if (localName) {
    const byName = candidates.find((m) => m.name.trim().toLowerCase() === localName);
    if (byName) return upgradeAutoPeerToExplicit(byName);
  }

  return null;
}

/**
 * Pure helper to determine which seeded VM folder a native (`infra_id = null`) session should
 * belong to when offline or on a remote daemon, preventing agents from dumping into `"Local"`
 * while leaving their real VM folder empty.
 */
export function resolveFallbackVmFolderId(opts: {
  connectedRemoteInfraId: string | null;
  seededVmFolderIds: string[];
  projectDefaultInfraId?: string | null;
  isOfflineOrRemote: boolean;
  isAndroidMobile: boolean;
}): string | null {
  if (opts.connectedRemoteInfraId && opts.connectedRemoteInfraId !== 'local-pc') {
    return opts.connectedRemoteInfraId;
  }
  // On Android (which never runs local CLI agents) or when offline with a single bound VM
  // or explicit project default VM, keep orphaned native sessions under that VM instead of "Local".
  if (opts.isAndroidMobile || opts.isOfflineOrRemote) {
    if (
      opts.projectDefaultInfraId &&
      opts.projectDefaultInfraId !== 'local-pc' &&
      opts.seededVmFolderIds.includes(opts.projectDefaultInfraId)
    ) {
      return opts.projectDefaultInfraId;
    }
    if (opts.isAndroidMobile && opts.seededVmFolderIds.length === 1) {
      return opts.seededVmFolderIds[0];
    }
  }
  return null;
}

const NATIVE_LOCAL_TERMINAL_HOST_IDS = new Set([
  'local-default',
  'local-workspace',
  'local-pc',
  'windows-host',
]);

/**
 * Returns `true` only when a workspace/VM terminal actually executes on the connected daemon's
 * own host (local shell, Windows host interop, or WSL distro) rather than on a remote peer daemon
 * or SSH host.
 *
 * Federated peer terminals (e.g. `id: "peer__homelab-5ee2ef81__term_..."`, `host_id: "homelab-5ee2ef81"`)
 * run a native shell (`transport: "local_shell"`) on that remote peer, so `transport === 'local_shell'`
 * MUST NOT pull them into the local machine's session folder.
 */
export function isNativeDaemonTerminal(
  term: { id?: string | null; host_id?: string | null; transport?: string | null },
  localMachineInfraId?: string | null
): boolean {
  const id = (term.id ?? '').trim();
  if (id.startsWith('peer__')) {
    return false;
  }

  const hostId = (term.host_id ?? '').trim();
  if (!hostId) {
    return true;
  }

  const hostLower = hostId.toLowerCase();
  if (
    NATIVE_LOCAL_TERMINAL_HOST_IDS.has(hostLower) ||
    hostLower.startsWith('wsl:') ||
    hostLower.startsWith('wsl-')
  ) {
    return true;
  }

  const localId = (localMachineInfraId ?? '').trim();
  if (localId && hostId === localId) {
    return true;
  }

  return false;
}

/**
 * Resolves the currently selected terminal strictly within the active project's terminal list.
 * Never falls back to terminals belonging to another project, preventing a terminal from
 * Project A from sticking in Project B's content panel after switching projects.
 */
export function resolveActiveProjectTerminal<
  T extends { id: string; project_id?: string | null },
>(
  selectedTerminalId: string | null | undefined,
  activeProjectTerminals: ReadonlyArray<T>,
  activeProjectId?: string | null
): T | null {
  if (!selectedTerminalId) return null;
  const match = activeProjectTerminals.find((t) => t.id === selectedTerminalId) ?? null;
  if (!match) return null;
  if (activeProjectId && match.project_id && match.project_id !== activeProjectId) {
    return null;
  }
  return match;
}

export interface ReconcileVmTerminalsOpts {
  /** Infra/host IDs currently offline, degraded, or updating (retain their terminals across polls). */
  busyOrUnhealthyHostIds?: ReadonlySet<string>;
  /** All currently known managed infra IDs (peer terminals for removed infras can prune promptly). */
  knownInfraIds?: ReadonlySet<string>;
  /** Terminal IDs explicitly closed locally or via `terminal.closed` SSE (never resurrect). */
  closedTerminalIds?: ReadonlySet<string>;
  /** Mutable miss-counter map per terminal ID so transient busy-peer blips require consecutive misses. */
  missCounts?: Map<string, number>;
  /** How many consecutive missing polls before an online peer terminal is dropped (default 3). */
  peerMissThreshold?: number;
}

/**
 * Reconciles an incoming `/api/v1/terminals` poll against the client's current terminal list so
 * terminals in the Sessions rail (and any open terminal pane) do not disappear when a remote
 * machine gets busy, overloaded, or briefly misses a federated poll.
 *
 * Explicitly closed terminals (`closedTerminalIds`) are always removed immediately.
 */
export function reconcileVmTerminalsSnapshot<
  T extends { id: string; host_id: string },
>(
  previous: ReadonlyArray<T>,
  incoming: ReadonlyArray<T>,
  opts: ReconcileVmTerminalsOpts = {}
): T[] {
  const closed = opts.closedTerminalIds;
  const busyHosts = opts.busyOrUnhealthyHostIds;
  const knownInfras = opts.knownInfraIds;
  const misses = opts.missCounts;
  const threshold = opts.peerMissThreshold ?? 3;

  const incomingById = new Map<string, T>();
  const out: T[] = [];
  for (const term of incoming) {
    if (closed?.has(term.id)) continue;
    incomingById.set(term.id, term);
    misses?.delete(term.id);
    out.push(term);
  }

  for (const prev of previous) {
    if (incomingById.has(prev.id)) continue;
    if (closed?.has(prev.id)) {
      misses?.delete(prev.id);
      continue;
    }

    // 1. Host is currently busy / degraded / offline / updating -> retain unconditionally.
    if (busyHosts?.has(prev.host_id)) {
      misses?.set(prev.id, 0);
      out.push(prev);
      continue;
    }

    // 2. Federated peer terminal on a still-known host -> require `threshold` consecutive misses
    //    before pruning so a single slow/overloaded poll never flickers or unmounts the terminal.
    const isPeerTerm = prev.id.startsWith('peer__');
    const hostStillKnown = !knownInfras || knownInfras.size === 0 || knownInfras.has(prev.host_id);
    if (isPeerTerm && hostStillKnown && misses) {
      const nextMiss = (misses.get(prev.id) ?? 0) + 1;
      if (nextMiss < threshold) {
        misses.set(prev.id, nextMiss);
        out.push(prev);
        continue;
      }
      misses.delete(prev.id);
    } else {
      misses?.delete(prev.id);
    }
  }

  return out;
}
