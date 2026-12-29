//! Multi-Endpoint Racer (LAN -> Tailscale -> Public) & Google Drive `appDataFolder` Cloud Bootstrap.
//!
//! Shared by both Desktop and Android (`MobileConnectView.vue`):
//! 1. Sign in with Google -> `fetchGoogleDriveSyncBundle(accessToken)` downloads the secret-free
//!    `metrodeck-portable-bundle.json` containing all Projects & Managed Infras with `endpoints[]`.
//! 2. `raceInfraEndpoints(infra.endpoints, oidcIdToken)` probes LAN, Tailscale, and Public URLs
//!    in parallel and automatically picks the fastest healthy route (LAN at home, Tailscale/Public on 5G).

import type {
  InfraEndpointCandidate,
  InfraEndpointKind,
  ManagedInfraSpec,
  SetupSyncBundle,
} from '@/types/protocol';

const GOOGLE_DRIVE_BUNDLE_NAME = 'metrodeck-portable-bundle.json';

export class DesktopNotSetUpError extends Error {
  readonly code = 'DESKTOP_NOT_SET_UP';
  constructor(
    message = 'The desktop app has not been set up yet. Sign in on the MetroDeck desktop app first, then try again.'
  ) {
    super(message);
    this.name = 'DesktopNotSetUpError';
  }
}

export interface EndpointRaceResult {
  reachable: boolean;
  url: string;
  kind: InfraEndpointKind;
  latencyMs: number;
  isDaemon: boolean;
  info?: Record<string, unknown>;
  tried: Array<{ url: string; kind: InfraEndpointKind; ok: boolean; latencyMs: number; error?: string }>;
}

export interface RaceEndpointOptions {
  preferTailscale?: boolean;
  /** Tight 120ms failover window so deadlocked Tailscale/LAN sockets switch to the fastest live route immediately. */
  fastFailover?: boolean;
}

function looksLikeCoreDaemon(info?: Record<string, unknown>): boolean {
  if (!info || typeof info !== 'object') return false;
  if (info.service === 'metrodeck') return true;
  if (info.ok === true && !info.infra_id && typeof info.latest_seq === 'number') return true;
  return false;
}

function parseIpv4Octets(host: string): [number, number, number, number] | null {
  const ipv4 = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(host);
  if (!ipv4) return null;
  const a = Number(ipv4[1]);
  const b = Number(ipv4[2]);
  const c = Number(ipv4[3]);
  const d = Number(ipv4[4]);
  if (a > 255 || b > 255 || c > 255 || d > 255) return null;
  return [a, b, c, d];
}

function expandIpv6Hextets(host: string): number[] | null {
  const clean = host
    .trim()
    .toLowerCase()
    .replace(/^\[|\]$/g, '')
    .replace(/%.*$/, '');
  if (!clean.includes(':')) return null;

  let working = clean;
  const lastColon = working.lastIndexOf(':');
  const tail = working.slice(lastColon + 1);
  if (tail.includes('.')) {
    const octets = parseIpv4Octets(tail);
    if (!octets) return null;
    const hi = ((octets[0] << 8) | octets[1]).toString(16);
    const lo = ((octets[2] << 8) | octets[3]).toString(16);
    working = `${working.slice(0, lastColon + 1)}${hi}:${lo}`;
  }

  const dbl = working.split('::');
  if (dbl.length > 2) return null;
  const left = dbl[0] ? dbl[0].split(':') : [];
  const right = dbl.length === 2 && dbl[1] ? dbl[1].split(':') : [];

  const parsePart = (parts: string[]): number[] | null => {
    const nums: number[] = [];
    for (const part of parts) {
      if (!/^[0-9a-f]{1,4}$/.test(part)) return null;
      nums.push(Number.parseInt(part, 16));
    }
    return nums;
  };

  const leftNums = parsePart(left);
  const rightNums = parsePart(right);
  if (!leftNums || !rightNums) return null;

  if (dbl.length === 1) {
    return leftNums.length === 8 ? leftNums : null;
  }
  const missing = 8 - (leftNums.length + rightNums.length);
  if (missing < 1) return null;
  return [...leftNums, ...new Array<number>(missing).fill(0), ...rightNums];
}

function isCloudMetadataIpv4(a: number, b: number, c: number, d: number): boolean {
  // AWS/GCP/Azure link-local metadata (169.254.169.254)
  if (a === 169 && b === 254 && c === 169 && d === 254) return true;
  // Alibaba Cloud metadata (100.100.100.200) — sits inside RFC 6598 100.64.0.0/10!
  if (a === 100 && b === 100 && c === 100 && d === 200) return true;
  return false;
}

function isCloudMetadataHost(host: string): boolean {
  const clean = host.trim().toLowerCase().replace(/^\[|\]$/g, '').replace(/\.$/, '');
  if (!clean) return false;
  const ipv4 = parseIpv4Octets(clean);
  if (ipv4) {
    return isCloudMetadataIpv4(ipv4[0], ipv4[1], ipv4[2], ipv4[3]);
  }
  const hextets = expandIpv6Hextets(clean);
  if (hextets) {
    // AWS IPv6 IMDSv2 metadata address: fd00:ec2::254 (normalized across any shorthand/expanded form)
    if (
      hextets[0] === 0xfd00 &&
      hextets[1] === 0x0ec2 &&
      hextets[2] === 0 &&
      hextets[3] === 0 &&
      hextets[4] === 0 &&
      hextets[5] === 0 &&
      hextets[6] === 0 &&
      hextets[7] === 0x0254
    ) {
      return true;
    }
    // IPv4-mapped IPv6 (::ffff:a.b.c.d)
    if (
      hextets[0] === 0 &&
      hextets[1] === 0 &&
      hextets[2] === 0 &&
      hextets[3] === 0 &&
      hextets[4] === 0 &&
      hextets[5] === 0xffff
    ) {
      return isCloudMetadataIpv4(
        hextets[6] >> 8,
        hextets[6] & 0xff,
        hextets[7] >> 8,
        hextets[7] & 0xff
      );
    }
  }
  return false;
}

function isPrivateOrMeshHttpHost(host: string): boolean {
  const clean = host.toLowerCase().replace(/^\[|\]$/g, '').replace(/\.$/, '');
  if (!clean) return false;
  if (isCloudMetadataHost(clean)) return false;
  // Loopback
  if (clean === 'localhost' || clean === '127.0.0.1' || clean === '::1') {
    return true;
  }
  // WireGuard mesh VPN hostnames (encrypted end-to-end at Layer 3) & mDNS/LAN domains
  if (
    clean.endsWith('.ts.net') ||
    clean.endsWith('.netbird.cloud') ||
    clean.endsWith('.netbird.selfhosted') ||
    clean.endsWith('.local') ||
    clean.endsWith('.lan') ||
    clean.endsWith('.home.arpa')
  ) {
    return true;
  }
  // IPv4: RFC1918 private LAN & RFC6598 Tailscale/NetBird CGNAT (100.64.0.0/10).
  // Explicitly excludes link-local / cloud metadata (169.254.0.0/16, 100.100.100.200), 0.0.0.0, and public IPs.
  const ipv4 = parseIpv4Octets(clean);
  if (ipv4) {
    const [a, b] = ipv4;
    if (a === 127) return true; // 127.0.0.0/8 loopback
    if (a === 10) return true; // 10.0.0.0/8 RFC1918
    if (a === 172 && b >= 16 && b <= 31) return true; // 172.16.0.0/12 RFC1918
    if (a === 192 && b === 168) return true; // 192.168.0.0/16 RFC1918
    if (a === 100 && b >= 64 && b <= 127) return true; // 100.64.0.0/10 Tailscale / NetBird WireGuard
    return false;
  }
  // IPv6 Unique Local Address (fc00::/7, includes Tailscale fd7a:115c:a1e0::/48).
  // Explicitly excludes cloud metadata (fd00:ec2::254), link-local fe80::/10, and global unicast.
  const hextets = expandIpv6Hextets(clean);
  if (hextets) {
    if ((hextets[0] & 0xfe00) === 0xfc00) return true;
  }
  return false;
}

function isMeshVpnOrLoopbackHttpHost(host: string): boolean {
  const clean = host.toLowerCase().replace(/^\[|\]$/g, '').replace(/\.$/, '');
  if (!clean) return false;
  if (isCloudMetadataHost(clean)) return false;
  if (clean === 'localhost' || clean.endsWith('.localhost') || clean === '127.0.0.1' || clean === '::1') {
    return true;
  }
  if (
    clean.endsWith('.ts.net') ||
    clean.endsWith('.netbird.cloud') ||
    clean.endsWith('.netbird.selfhosted')
  ) {
    return true;
  }
  const ipv4 = parseIpv4Octets(clean);
  if (ipv4) {
    const [a, b] = ipv4;
    if (a === 127) return true;
    if (a === 100 && b >= 64 && b <= 127) return true; // 100.64.0.0/10 Tailscale / NetBird WireGuard
    return false;
  }
  if (clean.startsWith('fd7a:115c:a1e0:')) return true;
  return false;
}

/**
 * Stricter credential-safety check for unverified probes & automatic OIDC transmission:
 * allows ONLY `https://` (non-metadata), loopback `http://`, or WireGuard-encrypted mesh VPN
 * `http://` (Tailscale / NetBird) — NEVER plaintext RFC1918 LAN `http://`.
 */
export function isEncryptedOrMeshEndpoint(url: string): boolean {
  const raw = url.trim();
  if (!raw) return false;
  try {
    const parsed = new URL(raw);
    if (isCloudMetadataHost(parsed.hostname)) return false;
    if (parsed.protocol === 'https:') return true;
    if (parsed.protocol !== 'http:') return false;
    return isMeshVpnOrLoopbackHttpHost(parsed.hostname);
  } catch {
    return false;
  }
}

/**
 * Returns true when an endpoint is safe to receive a `Bearer` token:
 * - Any `https://` endpoint (TLS-encrypted), except cloud metadata IPs
 * - `http://` ONLY on loopback, WireGuard mesh VPN (Tailscale/NetBird), or private RFC1918 LAN
 * - Never plaintext public-internet `http://` or link-local/cloud-metadata (`169.254.x.x`, `100.100.100.200`, `fd00:ec2::254`, `fe80::`)
 */
export function isSafeBearerEndpoint(url: string): boolean {
  const raw = url.trim();
  if (!raw) return false;
  try {
    const parsed = new URL(raw);
    if (isCloudMetadataHost(parsed.hostname)) return false;
    if (parsed.protocol === 'https:') return true;
    if (parsed.protocol !== 'http:') return false;
    return isPrivateOrMeshHttpHost(parsed.hostname);
  } catch {
    return false;
  }
}

/**
 * Returns true when `url` is plaintext `http://` targeting a raw RFC1918 LAN IP,
 * Tailscale/NetBird CGNAT IP (`100.64.0.0/10`, excluding Alibaba metadata `100.100.100.200`),
 * or IPv6 ULA (`fc00::/7`, excluding AWS metadata `fd00:ec2::254`).
 * Android's XML `network_security_config.xml` cannot express IP CIDRs when global cleartext
 * is disabled, so Android Tauri routes these through `mobile_private_http_fetch` in Rust.
 */
export function isRawPrivateIpHttpUrl(url: string): boolean {
  const raw = url.trim();
  if (!raw) return false;
  try {
    const parsed = new URL(raw);
    if (parsed.protocol !== 'http:') return false;
    const clean = parsed.hostname.toLowerCase().replace(/^\[|\]$/g, '');
    if (isCloudMetadataHost(clean)) return false;
    const ipv4 = parseIpv4Octets(clean);
    if (ipv4) {
      const [a, b] = ipv4;
      if (a === 10) return true;
      if (a === 172 && b >= 16 && b <= 31) return true;
      if (a === 192 && b === 168) return true;
      if (a === 100 && b >= 64 && b <= 127) return true;
      return false;
    }
    if (clean.includes(':') && clean !== '::1') {
      const hextets = expandIpv6Hextets(clean);
      if (hextets && (hextets[0] & 0xfe00) === 0xfc00) {
        return true;
      }
    }
    return false;
  } catch {
    return false;
  }
}

function getAndroidTauriInvoke():
  | ((cmd: string, args?: Record<string, unknown>) => Promise<unknown>)
  | null {
  if (typeof window === 'undefined' || typeof navigator === 'undefined') return null;
  if (!/Android/i.test(navigator.userAgent)) return null;
  const internals = (
    window as unknown as {
      __TAURI_INTERNALS__?: {
        invoke?: (cmd: string, args?: Record<string, unknown>) => Promise<unknown>;
      };
    }
  ).__TAURI_INTERNALS__;
  return typeof internals?.invoke === 'function' ? internals.invoke : null;
}

/**
 * Drop-in `fetch()` wrapper that routes raw private-IP `http://` calls on Android Tauri
 * through Rust's CIDR-validated `mobile_private_http_fetch` command while keeping all HTTPS,
 * Tailscale MagicDNS (`*.ts.net`), and Desktop calls on native WebView `fetch()`.
 */
export async function transportAwareFetch(
  url: string,
  init: RequestInit = {},
  timeoutMs = 15_000
): Promise<Response> {
  const nativeInvoke = isRawPrivateIpHttpUrl(url) ? getAndroidTauriInvoke() : null;
  const bodyCanBridge =
    init.body === undefined || init.body === null || typeof init.body === 'string';
  if (!nativeInvoke || !bodyCanBridge) {
    return fetch(url, init);
  }

  if (init.signal?.aborted) {
    throw new DOMException('Aborted', 'AbortError');
  }

  const hdrs: Record<string, string> = {};
  if (init.headers instanceof Headers) {
    init.headers.forEach((v, k) => {
      hdrs[k] = v;
    });
  } else if (Array.isArray(init.headers)) {
    for (const [k, v] of init.headers) {
      hdrs[k] = v;
    }
  } else if (init.headers && typeof init.headers === 'object') {
    for (const [k, v] of Object.entries(init.headers)) {
      if (v !== undefined) hdrs[k] = String(v);
    }
  }

  const resPromise = nativeInvoke('mobile_private_http_fetch', {
    req: {
      url,
      method: (init.method ?? 'GET').toUpperCase(),
      headers: hdrs,
      body: typeof init.body === 'string' ? init.body : null,
      timeout_ms: timeoutMs,
    },
  }) as Promise<{
    status: number;
    ok: boolean;
    body: string;
    content_type?: string | null;
  }>;

  const bridged = await new Promise<{
    status: number;
    ok: boolean;
    body: string;
    content_type?: string | null;
  }>((resolve, reject) => {
    const onAbort = () => reject(new DOMException('Aborted', 'AbortError'));
    init.signal?.addEventListener('abort', onAbort, { once: true });
    resPromise.then(
      (val) => {
        init.signal?.removeEventListener('abort', onAbort);
        resolve(val);
      },
      (err) => {
        init.signal?.removeEventListener('abort', onAbort);
        reject(err);
      }
    );
  });

  const respHeaders = new Headers();
  if (bridged.content_type) {
    respHeaders.set('content-type', bridged.content_type);
  }
  return new Response(bridged.body, {
    status: bridged.status,
    headers: respHeaders,
  });
}

async function probeSingleEndpoint(
  cand: InfraEndpointCandidate,
  bearerToken?: string,
  timeoutMs = 2600,
  externalSignal?: AbortSignal
): Promise<{
  cand: InfraEndpointCandidate;
  ok: boolean;
  isDaemon: boolean;
  latencyMs: number;
  info?: Record<string, unknown>;
  error?: string;
}> {
  const start = performance.now();
  const base = cand.url.trim().replace(/\/+$/, '');
  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), timeoutMs);
  const onExternalAbort = () => ctrl.abort();
  if (externalSignal) {
    if (externalSignal.aborted) {
      clearTimeout(timer);
      return { cand, ok: false, isDaemon: false, latencyMs: 0, error: 'aborted' };
    }
    externalSignal.addEventListener('abort', onExternalAbort, { once: true });
  }
  const publicHeaders: Record<string, string> = { Accept: 'application/json' };
  const authHeaders: Record<string, string> = { Accept: 'application/json' };
  // Never send Authorization: Bearer to plaintext RFC1918 LAN http:// on an unverified
  // /infra/v1/info fallback probe — only attach Bearer on HTTPS, loopback, or WireGuard mesh VPN.
  if (bearerToken?.trim() && isEncryptedOrMeshEndpoint(base)) {
    authHeaders.Authorization = `Bearer ${bearerToken.trim()}`;
  }

  try {
    // Check /health unauthenticated first — /health is public and must never leak Bearer tokens
    // to unverified plaintext LAN endpoints during parallel endpoint races.
    const healthResp = await transportAwareFetch(
      `${base}/health`,
      {
        method: 'GET',
        headers: publicHeaders,
        signal: ctrl.signal,
      },
      timeoutMs
    );
    const latencyMs = Math.round(performance.now() - start);
    if (healthResp.ok) {
      const info = (await healthResp.json().catch(() => ({}))) as Record<string, unknown>;
      return {
        cand,
        ok: true,
        isDaemon: looksLikeCoreDaemon(info),
        latencyMs,
        info,
      };
    }

    const resp = await transportAwareFetch(
      `${base}/infra/v1/info`,
      {
        method: 'GET',
        headers: authHeaders,
        signal: ctrl.signal,
      },
      timeoutMs
    );
    const infoMs = Math.round(performance.now() - start);
    if (resp.ok) {
      const info = (await resp.json().catch(() => ({}))) as Record<string, unknown>;
      return { cand, ok: true, isDaemon: false, latencyMs: infoMs, info };
    }
    return { cand, ok: false, isDaemon: false, latencyMs: infoMs, error: `HTTP ${resp.status}` };
  } catch (err) {
    return {
      cand,
      ok: false,
      isDaemon: false,
      latencyMs: Math.round(performance.now() - start),
      error: err instanceof Error ? err.message : String(err),
    };
  } finally {
    clearTimeout(timer);
    externalSignal?.removeEventListener('abort', onExternalAbort);
  }
}

/**
 * Distinguishes whether a base URL is a core `ae-daemon`, a standalone `ae-infra` compute node,
 * or simply unreachable (e.g., device is offline / server is asleep).
 */
export async function probeEndpointRole(
  baseUrl: string,
  bearerToken?: string,
  timeoutMs = 2000
): Promise<'daemon' | 'standalone_infra' | 'unreachable'> {
  const clean = baseUrl.trim().replace(/\/+$/, '');
  if (!clean) return 'unreachable';
  const res = await probeSingleEndpoint(
    { kind: 'lan', url: clean, priority: 10 },
    bearerToken,
    timeoutMs
  );
  if (!res.ok) return 'unreachable';
  return res.isDaemon ? 'daemon' : 'standalone_infra';
}

/**
 * Checks whether a given base URL serves the core `ae-daemon` API (`/health` with `service: "metrodeck"`),
 * as opposed to a standalone `ae-infra` compute node (`/infra/v1/*` only).
 */
export async function probeIsDaemonEndpoint(
  baseUrl: string,
  bearerToken?: string,
  timeoutMs = 2000
): Promise<boolean> {
  return (await probeEndpointRole(baseUrl, bearerToken, timeoutMs)) === 'daemon';
}

/**
 * Races all candidate endpoints for an Infra in parallel (LAN, Tailscale, Public) with early-exit:
 * - Resolves immediately once a top-tier preferred route answers (aborting slow/unreachable
 *   Docker/bridge IPs instead of waiting 2.4s for them to time out!).
 * - Desktop default: prefers LAN (priority 10) over Tailscale (20) over Public (30).
 * - Mobile (`preferTailscale: true`): prefers Tailscale when reachable, falling back to LAN/Public.
 */
export async function raceInfraEndpoints(
  endpoints: InfraEndpointCandidate[],
  bearerToken?: string,
  timeoutMs = 2600,
  opts: RaceEndpointOptions = {}
): Promise<EndpointRaceResult> {
  const deduped: InfraEndpointCandidate[] = [];
  const seen = new Set<string>();
  for (const ep of endpoints) {
    const clean = ep.url.trim().replace(/\/+$/, '');
    if (!clean || seen.has(clean)) continue;
    seen.add(clean);
    deduped.push({ ...ep, url: clean });
  }
  if (deduped.length === 0) {
    return {
      reachable: false,
      url: '',
      kind: 'lan',
      latencyMs: 0,
      isDaemon: false,
      tried: [],
    };
  }

  const effectivePriority = (c: InfraEndpointCandidate): number => {
    const isDaemonTier = c.priority < 10;
    const isMeshVpn = c.kind === 'tailscale' || c.kind === 'netbird';
    if (opts.preferTailscale) {
      if (isDaemonTier) {
        if (isMeshVpn) return 1;
        if (c.kind === 'public') return 3;
        if (c.kind === 'lan') return 5;
        return c.priority;
      }
      if (isMeshVpn) return c.priority <= 20 ? 11 : 12;
      if (c.kind === 'public') return 15;
      if (c.kind === 'lan') return 25;
    }
    return c.priority;
  };

  const bestPossiblePriority = Math.min(...deduped.map(effectivePriority));
  const raceCtrl = new AbortController();

  type SingleRes = Awaited<ReturnType<typeof probeSingleEndpoint>>;
  const completed: SingleRes[] = [];
  const healthy: SingleRes[] = [];

  const graceWindowMs = opts.fastFailover ? 120 : 350;

  await new Promise<void>((resolve) => {
    let settled = false;
    let remaining = deduped.length;
    let graceTimer: ReturnType<typeof setTimeout> | null = null;

    const finish = () => {
      if (settled) return;
      settled = true;
      if (graceTimer) clearTimeout(graceTimer);
      raceCtrl.abort();
      resolve();
    };

    for (const cand of deduped) {
      void probeSingleEndpoint(cand, bearerToken, timeoutMs, raceCtrl.signal).then((r) => {
        completed.push(r);
        remaining -= 1;

        if (r.ok && !settled) {
          healthy.push(r);
          const p = effectivePriority(r.cand);
          // Top-priority route responded — win immediately without waiting on dead bridge IPs!
          if (p <= bestPossiblePriority) {
            finish();
            return;
          }
          // Lower-priority route responded first — allow a short grace window for higher-priority route
          if (!graceTimer) {
            graceTimer = setTimeout(finish, graceWindowMs);
          }
        }

        if (remaining <= 0) {
          finish();
        }
      });
    }
  });

  const tried = completed.map((r) => ({
    url: r.cand.url,
    kind: r.cand.kind,
    ok: r.ok,
    latencyMs: r.latencyMs,
    error: r.error,
  }));

  healthy.sort((a, b) => {
    if (a.isDaemon !== b.isDaemon) {
      return a.isDaemon ? -1 : 1;
    }
    const pa = effectivePriority(a.cand);
    const pb = effectivePriority(b.cand);
    if (pa !== pb && Math.abs(a.latencyMs - b.latencyMs) <= graceWindowMs) {
      return pa - pb;
    }
    return a.latencyMs - b.latencyMs;
  });

  if (healthy.length === 0) {
    return {
      reachable: false,
      url: deduped[0].url,
      kind: deduped[0].kind,
      latencyMs: completed[0]?.latencyMs ?? 0,
      isDaemon: false,
      tried,
    };
  }

  const winner = healthy[0];
  return {
    reachable: true,
    url: winner.cand.url,
    kind: winner.cand.kind,
    latencyMs: winner.latencyMs,
    isDaemon: winner.isDaemon,
    info: winner.info,
    tried,
  };
}

/**
 * Resolves the best SSH target (`user@host[:port]`) for THIS device without mutating the shared
 * Infra spec (so Desktop keeps LAN and Android uses Tailscale seamlessly).
 */
export function resolveSshTargetForDevice(
  infra: ManagedInfraSpec,
  winningEndpointUrl?: string | null,
  preferTailscale = false
): string | null {
  const metaSsh = infra.metadata?.ssh_target?.trim() || '';
  let user = 'root';
  let customPort: string | null = null;
  let metaHost = '';

  if (metaSsh) {
    const clean = metaSsh.replace(/^ssh:\/\//i, '').trim();
    const atIdx = clean.indexOf('@');
    const hostPort = atIdx >= 0 ? clean.slice(atIdx + 1) : clean;
    if (atIdx > 0) user = clean.slice(0, atIdx).trim();
    const colonIdx = hostPort.lastIndexOf(':');
    if (colonIdx > 0 && !hostPort.includes(']')) {
      metaHost = hostPort.slice(0, colonIdx);
      customPort = hostPort.slice(colonIdx + 1);
    } else {
      metaHost = hostPort;
    }
  }

  const hostFromUrl = (raw?: string | null): string | null => {
    if (!raw) return null;
    try {
      return new URL(raw).hostname || null;
    } catch {
      return null;
    }
  };

  let chosenHost = hostFromUrl(winningEndpointUrl);

  if (!chosenHost && preferTailscale) {
    const vpnCand = collectInfraCandidates(infra)
      .filter((c) => c.kind === 'tailscale' || c.kind === 'netbird')
      .sort((a, b) => a.priority - b.priority)[0];
    chosenHost = hostFromUrl(vpnCand?.url);
  }

  if (!chosenHost) {
    chosenHost = metaHost || hostFromUrl(infra.endpoint);
  }

  if (!chosenHost) return null;
  return customPort ? `${user}@${chosenHost}:${customPort}` : `${user}@${chosenHost}`;
}

export function isLocalhostUrl(url?: string | null): boolean {
  if (!url) return false;
  const raw = url.trim().toLowerCase();
  if (!raw) return false;
  try {
    const parsed = new URL(raw.includes('://') ? raw : `http://${raw}`);
    const host = parsed.hostname.replace(/^\[|\]$/g, '');
    return host === 'localhost' || host === '127.0.0.1' || host === '::1' || host === '0.0.0.0';
  } catch {
    return (
      raw.includes('127.0.0.1') ||
      raw.includes('localhost') ||
      raw.includes('[::1]') ||
      raw.includes('0.0.0.0')
    );
  }
}

function isTailscaleCgnatIp(host: string): boolean {
  const octets = parseIpv4Octets(host);
  if (!octets) return false;
  if (isCloudMetadataIpv4(octets[0], octets[1], octets[2], octets[3])) return false;
  return octets[0] === 100 && octets[1] >= 64 && octets[1] <= 127;
}

function classifyEndpointKind(url: string): InfraEndpointKind {
  if (isLocalhostUrl(url)) return 'localhost';
  try {
    const parsed = new URL(url.includes('://') ? url : `http://${url}`);
    const host = parsed.hostname.toLowerCase().replace(/^\[|\]$/g, '').replace(/\.$/, '');
    if (host.endsWith('.netbird.cloud') || host.endsWith('.netbird.selfhosted')) {
      return 'netbird';
    }
    if (
      host.endsWith('.ts.net') ||
      isTailscaleCgnatIp(host) ||
      host.startsWith('fd7a:115c:a1e0:')
    ) {
      return 'tailscale';
    }
    if (parsed.protocol === 'https:') return 'public';
    return 'lan';
  } catch {
    return 'lan';
  }
}

/**
 * Returns `true` for container/hypervisor virtual bridge gateways (`docker0`/`br-*` 172.17–31.0.1,
 * libvirt `virbr0` 192.168.122.1, and link-local 169.254.x.x) that are unreachable from remote
 * devices and would otherwise flood endpoint racing with hanging `SYN_SENT` probes.
 */
export function isLikelyVirtualBridgeUrl(url: string): boolean {
  try {
    const host = new URL(url).hostname.replace(/^\[|\]$/g, '').toLowerCase();
    if (host.startsWith('169.254.') || host === '192.168.122.1') return true;
    const m = /^172\.(\d+)\.0\.1$/.exec(host);
    if (m) {
      const oct2 = Number(m[1]);
      if (oct2 >= 17 && oct2 <= 31) return true;
    }
    return false;
  } catch {
    return false;
  }
}

function pruneVirtualBridgeCandidates(
  list: InfraEndpointCandidate[]
): InfraEndpointCandidate[] {
  const real = list.filter((c) => !isLikelyVirtualBridgeUrl(c.url));
  return real.length > 0 ? real : list;
}

/**
 * Extract Core Daemon (`ae-daemon`, e.g. :8420) endpoints attached to a unified Managed Infra node
 * via `metadata.daemon_endpoints` / `metadata.daemon_endpoint`.
 */
export function collectDaemonCandidates(infra: ManagedInfraSpec): InfraEndpointCandidate[] {
  const rawUrls: string[] = [];
  const metaList = infra.metadata?.daemon_endpoints;
  if (metaList) {
    for (const part of metaList.split(/[,;\n]+/)) {
      const clean = part.trim().replace(/\/+$/, '');
      if (clean) rawUrls.push(clean);
    }
  }
  const metaSingle = infra.metadata?.daemon_endpoint?.trim().replace(/\/+$/, '');
  if (metaSingle) rawUrls.push(metaSingle);

  const seen = new Set<string>();
  const out: InfraEndpointCandidate[] = [];
  for (const u of rawUrls) {
    if (seen.has(u)) continue;
    seen.add(u);
    const kind = classifyEndpointKind(u);
    const priority =
      kind === 'lan'
        ? 4
        : kind === 'tailscale' || kind === 'netbird'
          ? 5
          : kind === 'public'
            ? 7
            : 9;
    out.push({ kind, url: u, priority });
  }
  return pruneVirtualBridgeCandidates(out);
}

/**
 * Build candidate list from a `ManagedInfraSpec` (combining unified Core Daemon metadata endpoints,
 * `endpoints[]`, and fallback `endpoint`). Daemon endpoints get higher priority (<10) so clients
 * prefer the full Core Daemon when a node hosts both `ae-infra` and `ae-daemon`.
 */
export function collectInfraCandidates(infra: ManagedInfraSpec): InfraEndpointCandidate[] {
  const daemonList = collectDaemonCandidates(infra);
  const hasDaemon = daemonList.length > 0;
  const list: InfraEndpointCandidate[] = [...daemonList];
  const seen = new Set<string>(daemonList.map((e) => e.url.replace(/\/+$/, '')));

  for (const ep of infra.endpoints ?? []) {
    const clean = ep.url.trim().replace(/\/+$/, '');
    if (!clean || seen.has(clean)) continue;
    seen.add(clean);
    list.push({
      ...ep,
      url: clean,
      priority: hasDaemon ? Math.max(15, ep.priority + 10) : ep.priority,
    });
  }
  if (infra.endpoint) {
    const clean = infra.endpoint.trim().replace(/\/+$/, '');
    if (clean && !seen.has(clean)) {
      list.push({
        kind: classifyEndpointKind(clean),
        url: clean,
        priority: hasDaemon ? 35 : 25,
      });
    }
  }
  return pruneVirtualBridgeCandidates(list);
}

/**
 * Downloads the secret-free `SetupSyncBundle` directly from the user's hidden Google Drive
 * `appDataFolder` using their Google OAuth access token (zero daemon IP or QR needed!).
 */
export async function fetchGoogleDriveSyncBundle(
  googleAccessToken: string
): Promise<{ bundle: SetupSyncBundle; fileId: string }> {
  const tok = googleAccessToken.trim();
  if (!tok) {
    throw new Error('Google OAuth access token with drive.appdata scope is required.');
  }
  const listUrl = `https://www.googleapis.com/drive/v3/files?spaces=appDataFolder&q=name%3D%27${GOOGLE_DRIVE_BUNDLE_NAME}%27&fields=files(id,name,modifiedTime)`;
  const listResp = await fetch(listUrl, {
    headers: { Authorization: `Bearer ${tok}` },
  });
  if (!listResp.ok) {
    if (listResp.status === 404) {
      throw new DesktopNotSetUpError();
    }
    throw new Error(`Google Drive list failed (HTTP ${listResp.status})`);
  }
  const listJson = (await listResp.json()) as { files?: Array<{ id: string; name: string }> };
  const fileId = listJson.files?.[0]?.id;
  if (!fileId) {
    throw new DesktopNotSetUpError();
  }

  const dlResp = await fetch(
    `https://www.googleapis.com/drive/v3/files/${encodeURIComponent(fileId)}?alt=media`,
    {
      headers: { Authorization: `Bearer ${tok}` },
    }
  );
  if (!dlResp.ok) {
    if (dlResp.status === 404) {
      throw new DesktopNotSetUpError();
    }
    throw new Error(`Google Drive download failed (HTTP ${dlResp.status})`);
  }
  const bundle = (await dlResp.json()) as SetupSyncBundle;
  return { bundle, fileId };
}

/**
 * End-to-end zero-config phone/laptop bootstrap:
 * 1. Pulls secret-free `SetupSyncBundle` from Google Drive `appDataFolder`.
 * 2. Races LAN -> Tailscale -> Public endpoints on the user's synced Infras using their OIDC token.
 * 3. Returns the winning Infra + reachable URL so the client connects immediately!
 */
export async function bootstrapFromGoogleDrive(
  googleAccessToken: string,
  oidcIdToken?: string,
  opts?: { preferTailscale?: boolean }
): Promise<{
  bundle: SetupSyncBundle;
  winningInfra: ManagedInfraSpec | null;
  race: EndpointRaceResult | null;
}> {
  const { bundle } = await fetchGoogleDriveSyncBundle(googleAccessToken);
  const infras = bundle.managed_infras ?? [];
  // Prefer local-pc hosted Infra first, then other registered Infras
  const ordered = [...infras].sort((a, b) => {
    if (a.mode === 'local_hosted' && b.mode !== 'local_hosted') return -1;
    if (b.mode === 'local_hosted' && a.mode !== 'local_hosted') return 1;
    return 0;
  });

  const preferTailscale =
    opts?.preferTailscale ??
    (typeof window !== 'undefined' &&
      Boolean((window as unknown as { MetroDeckAndroid?: unknown }).MetroDeckAndroid));

  for (const infra of ordered) {
    const candidates = collectInfraCandidates(infra).filter((c) => c.kind !== 'localhost');
    if (candidates.length === 0) continue;
    // Never pass googleAccessToken (Drive OAuth token) to MetroDeck daemon/infra endpoints!
    const race = await raceInfraEndpoints(candidates, oidcIdToken, 2400, {
      preferTailscale,
    });
    if (race.reachable) {
      return { bundle, winningInfra: infra, race };
    }
  }
  return { bundle, winningInfra: ordered[0] ?? null, race: null };
}
