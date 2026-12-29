import { raceInfraEndpoints } from '../services/endpointRace.ts';

/**
 * Deterministic Same-Account Collab Hub Election for Standalone Multi-PC Setups.
 *
 * When two standalone computers sign into the same MetroDeck account (Google Drive, Homelab Peer,
 * Private Git, NAS, or CloudKit), both receive the same `managed_infras` and `profile.devices`
 * lists. Instead of forcing the user to manually copy/paste a WebSocket relay URL:
 *
 * 1. Both computers build the exact same deterministically ordered candidate list:
 *    - Tier 0: Always-on `control_plane` hubs (e.g. Homelab daemon)
 *    - Tier 1: Reachable standalone desktop peers (`local_hosted` infras & synced devices with
 *      non-loopback `collab_endpoints`)
 *    - Tier 2: Other registered infras with daemon endpoints
 *    - Ties broken identically by canonical `id` (`localeCompare`), independent of boot order!
 * 2. Each computer walks the list in order:
 *    - If a remote peer ahead of it is reachable -> connect to that peer's `/api/v1/collab/ws`
 *      using the shared account's OIDC ID token (or saved pairing token).
 *    - If `self` is reached first -> host locally on `ws://127.0.0.1:8420/api/v1/collab/ws`,
 *      knowing every other machine on the account will converge onto this machine!
 *    - If a peer sleeps/goes offline -> automatically fail over to the next reachable peer or self.
 */

export interface AutoCollabInfraLike {
  id: string;
  name: string;
  mode?: string;
  endpoint?: string | null;
  endpoints?: Array<{ kind?: string; url: string; priority?: number }> | null;
  metadata?: Record<string, string> | null;
  auth_mode?: string;
}

export interface AutoCollabDeviceLike {
  client_id: string;
  device_name: string;
  platform: string;
  last_sync_at?: string;
  collab_endpoints?: string[] | null;
}

export interface AutoCollabLocalInfraLike {
  machine_infra_id?: string | null;
  peer_listener_active?: boolean;
  peer_listener_urls?: string[] | null;
  config?: {
    enabled?: boolean;
    bind_addr?: string;
    public_url?: string | null;
  } | null;
  detected_urls?: string[] | null;
  endpoints?: Array<{ url: string }> | null;
}

export interface AutoCollabCandidate {
  id: string;
  name: string;
  tier: 0 | 1 | 2;
  urls: string[];
  isSelf: boolean;
  infraId?: string;
  authMode?: string;
}

export type AutoCollabElectionSource =
  | 'connected_daemon'
  | 'daemon_relay'
  | 'elected_self'
  | 'auto_peer'
  | 'local_fallback';

export interface AutoCollabElectionResult {
  source: AutoCollabElectionSource;
  targetUrl: string;
  hubLabel: string;
  isRemotePeer: boolean;
  infraId?: string;
  authMode?: string;
  candidateId?: string;
  /** Which network the hub is reached over, from Core's route ranking (e.g. "Tailscale"). */
  routeLabel?: string;
  /** Whether the elected route is safe for transmitting OIDC/pairing credentials (HTTPS, loopback, or WireGuard mesh). */
  credentialSafe?: boolean;
}

/** Core's verdict on one route (`POST /api/v1/network/rank`). */
export interface RankedRoute {
  url: string;
  rank: number;
  label: string;
  credential_safe: boolean;
}

function normalizeRouteKey(url: string): string {
  return url.trim().replace(/\/+$/, '').toLowerCase();
}

/**
 * Returns `true` when `rawUrl` is safe for transmitting credentials without risking LAN sniffing:
 * HTTPS (excluding cloud metadata), loopback HTTP, or WireGuard-encrypted mesh HTTP (Tailscale / NetBird).
 * Plaintext RFC1918 LAN (`http://192.168.*`, `http://10.*`, `http://172.16-31.*`) returns `false`.
 */
export function isCredentialSafeCollabUrl(rawUrl: string): boolean {
  try {
    const u = new URL(rawUrl.trim());
    if (u.username || u.password) return false;
    const h = u.hostname.toLowerCase().replace(/^\[|\]$/g, '').replace(/\.$/, '');
    if (
      !h ||
      h === '169.254.169.254' ||
      h === '100.100.100.200' ||
      h === 'fd00:ec2::254' ||
      h === 'metadata.google.internal' ||
      h === 'metadata.goog'
    ) {
      return false;
    }
    if (u.protocol === 'https:') return true;
    if (u.protocol !== 'http:') return false;
    if (h === 'localhost' || h.endsWith('.localhost') || h === '127.0.0.1' || h === '::1') {
      return true;
    }
    if (
      h.endsWith('.ts.net') ||
      h.endsWith('.netbird.cloud') ||
      h.endsWith('.netbird.selfhosted') ||
      h.startsWith('fd7a:115c:a1e0:')
    ) {
      return true;
    }
    const v4 = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(h);
    if (v4) {
      const a = Number(v4[1]);
      const b = Number(v4[2]);
      const c = Number(v4[3]);
      const d = Number(v4[4]);
      if (a <= 255 && b <= 255 && c <= 255 && d <= 255) {
        if (a === 127) return true;
        if (a === 100 && b >= 64 && b <= 127) return true;
      }
    }
    return false;
  } catch {
    return false;
  }
}

/**
 * Re-orders each candidate's URLs by Core's ranking (credential-safe routes strictly ahead of
 * non-credential-safe plaintext LAN routes, then by Core rank), so the app never lets plaintext
 * LAN outrank encrypted HTTPS or mesh VPN routes. Pure for testing.
 */
export function applyCoreRouteRanking(
  candidates: AutoCollabCandidate[],
  ranked: RankedRoute[]
): AutoCollabCandidate[] {
  const byUrl = new Map(ranked.map((r) => [normalizeRouteKey(r.url), r]));
  return candidates.map((c) => {
    const order = c.urls.map((url, idx) => ({ url, idx, r: byUrl.get(normalizeRouteKey(url)) }));
    order.sort((a, b) => {
      const aSafe = a.r ? (a.r.credential_safe ? 0 : 1) : isCredentialSafeCollabUrl(a.url) ? 0 : 1;
      const bSafe = b.r ? (b.r.credential_safe ? 0 : 1) : isCredentialSafeCollabUrl(b.url) ? 0 : 1;
      if (aSafe !== bSafe) return aSafe - bSafe;
      return (a.r?.rank ?? 99) - (b.r?.rank ?? 99) || a.idx - b.idx;
    });
    return { ...c, urls: order.map((o) => o.url) };
  });
}

function isLoopbackHost(rawUrl: string): boolean {
  try {
    const u = new URL(rawUrl.trim());
    const h = u.hostname.toLowerCase().replace(/^\[|\]$/g, '');
    return h === 'localhost' || h === '127.0.0.1' || h === '::1';
  } catch {
    return true;
  }
}

function normalizeUrlOrigin(rawUrl: string): string {
  try {
    const u = new URL(rawUrl.trim());
    return `${u.protocol}//${u.host}`.toLowerCase();
  } catch {
    return rawUrl.trim().replace(/\/+$/, '').toLowerCase();
  }
}

function endpointSortRank(rawUrl: string): number {
  try {
    const u = new URL(rawUrl.trim());
    const h = u.hostname.toLowerCase().replace(/^\[|\]$/g, '');
    const isInfraPort = u.port === '8430' ? 10 : 0;
    // Prefer encrypted/mesh routes first (HTTPS, Tailscale MagicDNS/IP, NetBird), then LAN,
    // and prefer core daemon ports (:8420 / default HTTPS) over standalone infra (:8430).
    if (u.protocol === 'https:') return 1 + isInfraPort;
    if (h.endsWith('.ts.net') || h.endsWith('.netbird.cloud') || h.endsWith('.netbird.selfhosted')) {
      return 2 + isInfraPort;
    }
    if (/^100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7])\./.test(h)) return 3 + isInfraPort;
    return 4 + isInfraPort;
  } catch {
    return 99;
  }
}

function deriveCompanionDaemonUrl(rawUrl: string): string | null {
  try {
    const parsed = new URL(rawUrl.trim());
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return null;
    if (parsed.port === '8430') {
      parsed.port = '8420';
      return parsed.toString().replace(/\/+$/, '');
    }
    return null;
  } catch {
    return null;
  }
}

function collectNonLoopbackUrls(rawUrls: Array<string | null | undefined>): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const raw of rawUrls) {
    const clean = (raw ?? '').trim().replace(/\/+$/, '');
    if (!clean || isLoopbackHost(clean)) continue;
    let parsed: URL;
    try {
      parsed = new URL(clean);
    } catch {
      continue;
    }
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') continue;
    const key = normalizeUrlOrigin(clean);
    if (seen.has(key)) continue;
    seen.add(key);
    out.push(clean);
  }
  out.sort((a, b) => endpointSortRank(a) - endpointSortRank(b) || a.localeCompare(b));
  return out;
}

function isExplicitServerInfra(infra: AutoCollabInfraLike): boolean {
  const isAutoDesktopPeer =
    infra.mode === 'local_hosted' || infra.metadata?.auto_hosted_peer === 'true';
  return !isAutoDesktopPeer && infra.id !== 'local-pc';
}

function collectInfraNonLoopbackUrls(infra: AutoCollabInfraLike): string[] {
  const raw: string[] = [];
  const metaList = infra.metadata?.daemon_endpoints;
  if (metaList) {
    for (const part of metaList.split(/[,;\n]+/)) {
      if (part.trim()) raw.push(part.trim());
    }
  }
  if (infra.metadata?.daemon_endpoint) {
    raw.push(infra.metadata.daemon_endpoint);
  }
  const baseUrls: string[] = [];
  for (const ep of infra.endpoints ?? []) {
    if (ep?.url) baseUrls.push(ep.url);
  }
  if (infra.endpoint) {
    baseUrls.push(infra.endpoint);
  }
  const shouldDeriveDaemonPort = isExplicitServerInfra(infra);
  for (const u of baseUrls) {
    raw.push(u);
    // Dedicated/always-on servers (e.g. Homelab registered as `control_plane` or explicit
    // `host_node`) often store their :8430 infra endpoint while the realtime collab hub lives
    // on the companion :8420 metrodeck-daemon port on the same host.
    if (shouldDeriveDaemonPort) {
      const daemonCompanion = deriveCompanionDaemonUrl(u);
      if (daemonCompanion) raw.push(daemonCompanion);
    }
  }
  return collectNonLoopbackUrls(raw);
}

/**
 * Builds the deterministic candidate list of same-account machines that can host the
 * `/api/v1/collab/ws` hub. Every standalone PC on the same account computes the exact same
 * ordering (tier first, then canonical id).
 */
export function buildAutoCollabCandidates(opts: {
  managedInfras: AutoCollabInfraLike[];
  syncedDevices: AutoCollabDeviceLike[];
  localInfra?: AutoCollabLocalInfraLike | null;
  selfClientId: string;
  selfMachineInfraId?: string | null;
}): AutoCollabCandidate[] {
  const selfMachineId = (
    opts.selfMachineInfraId ??
    opts.localInfra?.machine_infra_id ??
    ''
  ).trim();
  const selfRawUrls: Array<string | null | undefined> = [
    ...(opts.localInfra?.peer_listener_urls ?? []),
    ...(opts.localInfra?.detected_urls ?? []),
    ...(opts.localInfra?.endpoints ?? []).map((e) => e.url),
    opts.localInfra?.config?.public_url,
  ];
  const selfOrigins = new Set(collectNonLoopbackUrls(selfRawUrls).map(normalizeUrlOrigin));
  const candidates: AutoCollabCandidate[] = [];
  const coveredOrigins = new Set<string>();

  // Process Tier-0 control_plane hubs first so their daemon origins register in `coveredOrigins`
  // before any duplicate auto-generated desktop peer record sharing the exact same host/IP.
  const orderedInfras = [...(opts.managedInfras ?? [])].sort((a, b) => {
    const rank = (inf: AutoCollabInfraLike): number => {
      const isAutoPeer = inf.mode === 'local_hosted' || inf.metadata?.auto_hosted_peer === 'true';
      if (inf.mode === 'control_plane' && !isAutoPeer) return 0;
      if (!isAutoPeer) return 1;
      return 2;
    };
    return rank(a) - rank(b) || a.id.localeCompare(b.id);
  });

  for (const infra of orderedInfras) {
    // Skip legacy `local-pc` when a unique `host-*` self machine record is also present so we
    // never duplicate self under two different IDs.
    if (
      infra.id === 'local-pc' &&
      selfMachineId &&
      orderedInfras.some((m) => m.id === selfMachineId)
    ) {
      continue;
    }
    const urls = collectInfraNonLoopbackUrls(infra);
    if (urls.length === 0) continue;
    const isAutoDesktopPeer =
      infra.mode === 'local_hosted' || infra.metadata?.auto_hosted_peer === 'true';
    // Skip redundant auto-hosted peer entries whose reachable origins are already completely
    // covered by an explicit Tier-0 control_plane hub (e.g. stale `host-labhost-*` next to
    // `"Homelab"`).
    if (isAutoDesktopPeer && urls.every((u) => coveredOrigins.has(normalizeUrlOrigin(u)))) {
      continue;
    }
    const isSelf =
      (Boolean(selfMachineId) && infra.id === selfMachineId) ||
      (infra.id === 'local-pc' && Boolean(opts.localInfra?.config?.enabled)) ||
      urls.some((u) => selfOrigins.has(normalizeUrlOrigin(u)));
    const tier: 0 | 1 | 2 =
      infra.mode === 'control_plane' || isExplicitServerInfra(infra)
        ? 0
        : isAutoDesktopPeer
          ? 1
          : 2;
    const canonicalId =
      infra.id === 'local-pc' && isSelf ? `device:${opts.selfClientId}` : `infra:${infra.id}`;

    candidates.push({
      id: canonicalId,
      name: infra.name || infra.id,
      tier,
      urls,
      isSelf,
      infraId: infra.id,
      authMode: infra.auth_mode,
    });
    for (const u of urls) coveredOrigins.add(normalizeUrlOrigin(u));
  }

  for (const dev of opts.syncedDevices ?? []) {
    if (!dev.client_id || dev.platform === 'android') continue;
    const urls = collectNonLoopbackUrls(dev.collab_endpoints ?? []);
    if (urls.length === 0) continue;
    // Skip if already represented by a managed_infra entry with the exact same reachable URLs
    const allCovered = urls.every((u) => coveredOrigins.has(normalizeUrlOrigin(u)));
    if (allCovered) continue;

    const isSelf =
      dev.client_id === opts.selfClientId ||
      urls.some((u) => selfOrigins.has(normalizeUrlOrigin(u)));
    candidates.push({
      id: `device:${dev.client_id}`,
      name: dev.device_name || dev.client_id,
      tier: 1,
      urls,
      isSelf,
      authMode: 'oidc',
    });
    for (const u of urls) coveredOrigins.add(normalizeUrlOrigin(u));
  }

  candidates.sort((a, b) => a.tier - b.tier || a.id.localeCompare(b.id));
  return candidates;
}

/**
 * Stable topology signature for auto-collab hub election so periodic telemetry updates
 * (CPU/RAM/last_seen_at heartbeats inside `managed_infras`) do not re-trigger probing loops.
 */
export function computeAutoCollabCandidateSignature(opts: {
  serverUrl: string;
  daemonRelayUrl?: string | null;
  candidates: AutoCollabCandidate[];
}): string {
  const srv = opts.serverUrl.trim().replace(/\/+$/, '').toLowerCase();
  const relay = (opts.daemonRelayUrl ?? '').trim().replace(/\/+$/, '').toLowerCase();
  const cands = opts.candidates
    .map((c) => `${c.tier}:${c.id}:${c.isSelf ? '1' : '0'}:${c.urls.join(',')}`)
    .join('|');
  return `${srv}#${relay}#${cands}`;
}

/**
 * Early-exit priority race across candidate URLs using a custom `probeDaemonUrl`:
 * resolves immediately as soon as index 0 responds `true`, or after a short grace window
 * when a lower-priority URL responds `true`, without waiting on dead 3s timeouts.
 */
async function raceProbeDaemonUrls(
  urls: readonly string[],
  probeDaemonUrl: (url: string) => Promise<boolean>,
  graceWindowMs = 120
): Promise<string | null> {
  if (urls.length === 0) return null;
  if (urls.length === 1) {
    const ok = await probeDaemonUrl(urls[0]).catch(() => false);
    return ok ? urls[0] : null;
  }
  return await new Promise<string | null>((resolve) => {
    let settled = false;
    let remaining = urls.length;
    let graceTimer: ReturnType<typeof setTimeout> | null = null;
    const healthyByIdx = new Map<number, string>();

    const finish = () => {
      if (settled) return;
      settled = true;
      if (graceTimer) clearTimeout(graceTimer);
      for (let i = 0; i < urls.length; i += 1) {
        const match = healthyByIdx.get(i);
        if (match) {
          resolve(match);
          return;
        }
      }
      resolve(null);
    };

    urls.forEach((url, idx) => {
      void probeDaemonUrl(url)
        .catch(() => false)
        .then((ok) => {
          remaining -= 1;
          if (ok && !settled) {
            healthyByIdx.set(idx, url);
            // Highest-priority URL succeeded — win immediately without waiting on dead URLs
            if (idx === 0) {
              finish();
              return;
            }
            if (!graceTimer) {
              graceTimer = setTimeout(finish, graceWindowMs);
            }
          }
          if (remaining <= 0) {
            finish();
          }
        });
    });
  });
}

export function classifyCollabCandidateKind(url: string): 'tailscale' | 'netbird' | 'public' | 'lan' {
  try {
    const u = new URL(url);
    const h = u.hostname.toLowerCase().replace(/^\[|\]$/g, '').replace(/\.$/, '');
    if (h.endsWith('.netbird.cloud') || h.endsWith('.netbird.selfhosted')) {
      return 'netbird';
    }
    if (
      h.endsWith('.ts.net') ||
      (/^100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.\d{1,3}\.\d{1,3}$/.test(h) &&
        h !== '100.100.100.200') ||
      h.startsWith('fd7a:115c:a1e0:')
    ) {
      return 'tailscale';
    }
    if (u.protocol === 'https:') return 'public';
    return 'lan';
  } catch {
    return 'lan';
  }
}

/**
 * Deterministically elects the collaboration hub for two or more standalone computers signed into
 * the same account.
 */
export async function electAutoCollabHub(opts: {
  serverUrl: string;
  daemonRelayUrl?: string | null;
  candidates: AutoCollabCandidate[];
  probeDaemonUrl?: (url: string) => Promise<boolean>;
  /** Early-exit candidate URL racer (defaults to `raceInfraEndpoints` with 1500ms timeout). */
  raceCandidateUrls?: (urls: string[]) => Promise<string | null>;
  /** Core's route ranking; when given it decides the order (see `applyCoreRouteRanking`). */
  rankRoutes?: (urls: string[]) => Promise<RankedRoute[] | null>;
}): Promise<AutoCollabElectionResult> {
  const cleanServer = opts.serverUrl.trim().replace(/\/+$/, '');
  const cleanRelay = (opts.daemonRelayUrl ?? '').trim().replace(/\/+$/, '');

  // 1. If already connected to a shared non-localhost daemon (e.g. Homelab or peer PC), use it directly.
  if (cleanServer && !isLoopbackHost(cleanServer)) {
    return {
      source: 'connected_daemon',
      targetUrl: cleanServer,
      hubLabel: 'Connected daemon',
      isRemotePeer: false,
    };
  }

  // 2. If the daemon/org explicitly configured a shared relay URL, honor it automatically.
  if (cleanRelay) {
    return {
      source: 'daemon_relay',
      targetUrl: cleanRelay,
      hubLabel: 'Account relay',
      isRemotePeer: true,
    };
  }

  // 3. Walk the deterministically sorted same-account candidates, routes ordered by Core.
  let candidates = opts.candidates;
  let ranked: RankedRoute[] = [];
  if (opts.rankRoutes) {
    const all = candidates.flatMap((c) => (c.isSelf ? [] : c.urls));
    ranked = (all.length ? await opts.rankRoutes(all).catch(() => null) : null) ?? [];
    if (ranked.length) candidates = applyCoreRouteRanking(candidates, ranked);
  }
  const rankedByUrl = new Map(ranked.map((r) => [normalizeRouteKey(r.url), r]));
  const routeLabelFor = (url: string) => rankedByUrl.get(normalizeRouteKey(url))?.label;
  const isRouteCredentialSafe = (url: string): boolean => {
    const r = rankedByUrl.get(normalizeRouteKey(url));
    if (r) return Boolean(r.credential_safe);
    return isCredentialSafeCollabUrl(url);
  };

  const raceUrls = async (urls: string[]): Promise<string | null> => {
    if (urls.length === 0) return null;
    if (opts.raceCandidateUrls) {
      return opts.raceCandidateUrls(urls).catch(() => null);
    }
    if (opts.probeDaemonUrl) {
      return raceProbeDaemonUrls(urls, opts.probeDaemonUrl);
    }
    const epCands = urls.map((url, idx) => ({
      kind: classifyCollabCandidateKind(url),
      url,
      priority: idx + 1,
    }));
    const hasEncrypted = epCands.some((c) => c.kind !== 'lan');
    const race = await raceInfraEndpoints(epCands, undefined, 1500, {
      preferTailscale: hasEncrypted,
      fastFailover: !hasEncrypted,
    });
    return race.reachable && race.isDaemon ? race.url : null;
  };

  for (const cand of candidates) {
    if (cand.isSelf) {
      return {
        source: 'elected_self',
        targetUrl: cleanServer,
        hubLabel: `${cand.name} (hosting hub)`,
        isRemotePeer: false,
        infraId: cand.infraId,
        candidateId: cand.id,
        credentialSafe: true,
      };
    }

    // Never allow a plaintext LAN (`credential_safe === false`) route to abort or outrace an
    // encrypted HTTPS/Tailscale/NetBird route: probe credential-safe routes in an isolated Phase 1
    // before ever considering plaintext LAN fallback.
    const shouldSplitBySafety =
      ranked.length > 0 || (cand.urls.length > 1 && isCredentialSafeCollabUrl(cand.urls[0]));

    let winnerUrl: string | null = null;
    if (shouldSplitBySafety) {
      const safeUrls = cand.urls.filter((u) => isRouteCredentialSafe(u));
      const unsafeUrls = cand.urls.filter((u) => !isRouteCredentialSafe(u));
      if (safeUrls.length > 0) {
        winnerUrl = await raceUrls(safeUrls);
      }
      if (!winnerUrl && unsafeUrls.length > 0) {
        winnerUrl = await raceUrls(unsafeUrls);
      }
    } else {
      winnerUrl = await raceUrls(cand.urls);
    }

    if (winnerUrl) {
      return {
        source: 'auto_peer',
        targetUrl: winnerUrl,
        hubLabel: cand.name,
        isRemotePeer: true,
        infraId: cand.infraId,
        authMode: cand.authMode,
        candidateId: cand.id,
        routeLabel: routeLabelFor(winnerUrl),
        credentialSafe: isRouteCredentialSafe(winnerUrl),
      };
    }
  }

  return {
    source: 'local_fallback',
    targetUrl: cleanServer,
    hubLabel: 'Local daemon',
    isRemotePeer: false,
  };
}
