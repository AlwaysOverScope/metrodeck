/**
 * Same-machine failover & deterministic initial attach selection for Managed Infras.
 *
 * Critical invariant:
 * When a client is already configured for a specific remote daemon (e.g. homelab on
 * `http://192.168.77.95:8420`), endpoint failover may ONLY switch between alternate routes
 * of THAT SAME machine (LAN <-> Tailscale <-> Public). It must NEVER silently hijack the
 * client onto a completely different machine (e.g. a MacBook Direct Machine peer on LAN)
 * during a brief update/restart — because each daemon holds its own isolated CLI OAuth
 * logins, local sessions, and credentials.
 */

export interface FailoverInfraLike {
  id: string;
  mode?: string;
  endpoint?: string;
  endpoints?: Array<{ url: string; kind?: string; priority?: number }>;
  metadata?: Record<string, string>;
}

export interface FailoverSavedProfileLike {
  url: string;
  endpoints?: Array<{ url: string; kind?: string; priority?: number }>;
}

export interface ReachableDaemonProbeLike {
  reachable: boolean;
  isDaemon: boolean;
  url: string;
}

function normalizeUrl(raw?: string | null): string {
  return (raw ?? '').trim().replace(/\/+$/, '').toLowerCase();
}

export function isLoopbackServerUrl(raw?: string | null): boolean {
  const clean = normalizeUrl(raw);
  if (!clean) return false;
  try {
    const parsed = new URL(clean.includes('://') ? clean : `http://${clean}`);
    const host = parsed.hostname.replace(/^\[|\]$/g, '').toLowerCase();
    return host === 'localhost' || host === '127.0.0.1' || host === '::1' || host === '0.0.0.0';
  } catch {
    return (
      clean.includes('127.0.0.1') ||
      clean.includes('localhost') ||
      clean.includes('[::1]') ||
      clean.includes('0.0.0.0')
    );
  }
}

export function extractServerHostLower(raw?: string | null): string {
  const clean = normalizeUrl(raw);
  if (!clean) return '';
  try {
    const parsed = new URL(clean.includes('://') ? clean : `http://${clean}`);
    return parsed.hostname.replace(/^\[|\]$/g, '').toLowerCase();
  } catch {
    return '';
  }
}

function extractServerHostPortLower(raw?: string | null): string {
  const clean = normalizeUrl(raw);
  if (!clean) return '';
  try {
    const parsed = new URL(clean.includes('://') ? clean : `http://${clean}`);
    const host = parsed.hostname.replace(/^\[|\]$/g, '').toLowerCase();
    if (!host) return '';
    const port = parsed.port || (parsed.protocol === 'https:' ? '443' : '80');
    return `${host}:${port}`;
  } catch {
    return '';
  }
}

function collectAllUrlsForInfra(infra: FailoverInfraLike): string[] {
  const out: string[] = [];
  const push = (u?: string | null) => {
    const n = normalizeUrl(u);
    if (n) out.push(n);
  };
  push(infra.endpoint);
  for (const ep of infra.endpoints ?? []) {
    push(ep.url);
  }
  const metaList = infra.metadata?.daemon_endpoints;
  if (metaList) {
    for (const part of metaList.split(/[,;\n]+/)) {
      push(part);
    }
  }
  push(infra.metadata?.daemon_endpoint);
  return out;
}

function urlMatchesTarget(
  candidateUrl: string,
  targetNorm: string,
  targetHostPort: string
): boolean {
  if (!candidateUrl) return false;
  if (candidateUrl === targetNorm) return true;
  // Require both hostname AND port to match so two unrelated services on different ports
  // of the same host never cross-match or share device session tokens.
  if (targetHostPort && !isLoopbackServerUrl(candidateUrl)) {
    const candHostPort = extractServerHostPortLower(candidateUrl);
    if (candHostPort && candHostPort === targetHostPort) return true;
  }
  return false;
}

/**
 * Returns true when `serverUrl` refers to the same machine & service port as `infra`
 * (matching any daemon endpoint, infra endpoint, or non-loopback host:port on `infra`).
 */
export function infraMatchesServerUrl(
  infra: FailoverInfraLike,
  serverUrl?: string | null
): boolean {
  const targetNorm = normalizeUrl(serverUrl);
  if (!targetNorm || isLoopbackServerUrl(targetNorm)) return false;
  const targetHostPort = extractServerHostPortLower(targetNorm);
  return collectAllUrlsForInfra(infra).some((u) =>
    urlMatchesTarget(u, targetNorm, targetHostPort)
  );
}

export function infraAttachPriority(infra: Pick<FailoverInfraLike, 'mode'>): number {
  if (infra.mode === 'control_plane') return 0;
  if (infra.mode === 'local_hosted') return 1;
  return 2;
}

/**
 * Selects which Managed Infras may be attached as `settings.serverUrl`:
 * - If `currentServerUrl` is already a configured remote daemon, returns ONLY the infra(s)
 *   belonging to that same machine (allowing LAN <-> Tailscale <-> Public failover while
 *   never silently jumping to a different machine during a daemon restart/update).
 * - If `currentServerUrl` is empty or localhost (initial mobile/cloud bootstrap), returns
 *   all infras sorted deterministically by role (`control_plane` -> `local_hosted` -> `host_node`).
 */
export function selectAttachableInfras<T extends FailoverInfraLike>(
  infras: readonly T[],
  currentServerUrl?: string | null
): T[] {
  const ordered = [...infras].sort((a, b) => infraAttachPriority(a) - infraAttachPriority(b));
  const curNorm = normalizeUrl(currentServerUrl);
  if (curNorm && !isLoopbackServerUrl(curNorm)) {
    return ordered.filter((inf) => infraMatchesServerUrl(inf, curNorm));
  }
  return ordered;
}

/**
 * Filters persisted localStorage Infra profiles for failover so that when a remote daemon
 * is already selected, failover only races alternate routes of THAT same profile.
 */
export function selectMatchingSavedProfiles<T extends FailoverSavedProfileLike>(
  profiles: readonly T[],
  currentServerUrl?: string | null
): T[] {
  const curNorm = normalizeUrl(currentServerUrl);
  if (!curNorm || isLoopbackServerUrl(curNorm)) {
    return [...profiles];
  }
  const curHostPort = extractServerHostPortLower(curNorm);
  return profiles.filter((p) => {
    const urls = [normalizeUrl(p.url), ...(p.endpoints ?? []).map((e) => normalizeUrl(e.url))];
    return urls.some((u) => urlMatchesTarget(u, curNorm, curHostPort));
  });
}

/**
 * Picks the highest-priority reachable Core Daemon deterministically after parallel probes
 * complete (so a faster laptop `host_node` never beats a `control_plane` on initial attach).
 */
export function pickBestReachableAttachCandidate<
  T extends FailoverInfraLike,
  R extends ReachableDaemonProbeLike,
>(
  orderedAttachable: readonly T[],
  probeResultsById: ReadonlyMap<string, R>
): { infra: T; race: R } | null {
  for (const infra of orderedAttachable) {
    const race = probeResultsById.get(infra.id);
    if (race && race.reachable && race.isDaemon) {
      return { infra, race };
    }
  }
  return null;
}
