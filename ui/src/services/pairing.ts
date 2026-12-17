import type { InfraEndpointCandidate } from '@/types/protocol';
import { isSafeBearerEndpoint } from '@/services/endpointRace';

export type DetectedAuthMode = 'disabled' | 'pairing_token' | 'oidc' | 'unknown';

export interface ParsedPairingPayload {
  url: string;
  token?: string;
  name?: string;
  authMode?: DetectedAuthMode;
  oidcIssuer?: string;
  profileId?: string;
  email?: string;
}

export interface RemoteInfraProbeResult {
  reachable: boolean;
  url: string;
  latencyMs: number;
  kind: 'ae-daemon' | 'ae-infra' | 'unknown';
  name: string;
  version?: string;
  mode?: string;
  authMode: DetectedAuthMode;
  oidcIssuer?: string;
  oidcClientId?: string;
  drivers: string[];
  endpoints?: InfraEndpointCandidate[];
  requiresAuth: boolean;
  error?: string;
}

export interface SavedInfraProfile {
  id: string;
  name: string;
  url: string;
  endpoints?: InfraEndpointCandidate[];
  token: string;
  authMode: DetectedAuthMode;
  lastConnectedAt: string;
  lastLatencyMs?: number;
}

const SAVED_INFRAS_KEY = 'metrodeck_mobile_saved_infras_v1';

export function normalizeEndpointUrl(input: string): string {
  const trimmed = input.trim();
  if (!trimmed) return '';
  if (/^https?:\/\//i.test(trimmed)) {
    return trimmed.replace(/\/+$/, '');
  }
  // Bare IP / MagicDNS / hostname[:port]
  return `http://${trimmed}`.replace(/\/+$/, '');
}

/**
 * Parses QR codes, deep links, JSON payloads, or plain URLs produced by:
 * - Desktop "Host this PC as Infra" (`metrodeck://pair?url=...&token=...`)
 * - JSON QR payload (`{"url":"...","token":"...","name":"...","auth_mode":"..."}`)
 * - Plain HTTP/HTTPS URL with optional `?token=` or `?pairing_token=`
 */
export function parsePairingPayload(raw: string): ParsedPairingPayload | null {
  const text = raw.trim();
  if (!text) return null;

  // 1. JSON payload
  if (text.startsWith('{') && text.endsWith('}')) {
    try {
      const obj = JSON.parse(text) as Record<string, unknown>;
      const rawUrl = String(
        obj.url ?? obj.endpoint ?? obj.pairing_url ?? obj.endpoint_lan ?? obj.server_url ?? ''
      ).trim();
      if (!rawUrl) return null;
      const token = String(
        obj.token ?? obj.pairing_token ?? obj.auth_token ?? ''
      ).trim();
      const name = String(obj.name ?? obj.label ?? '').trim() || undefined;
      const authMode = normalizeAuthMode(obj.auth_mode);
      const oidcIssuer = String(obj.oidc_issuer ?? obj.issuer_url ?? '').trim() || undefined;
      const profileId = String(obj.profile_id ?? '').trim() || undefined;
      const email = String(obj.email ?? '').trim() || undefined;
      return {
        url: normalizeEndpointUrl(rawUrl),
        token: token || undefined,
        name,
        authMode,
        oidcIssuer,
        profileId,
        email,
      };
    } catch {
      return null;
    }
  }

  // 2. Deep link: metrodeck://pair?url=...&token=...&name=...
  if (/^metrodeck:\/\//i.test(text)) {
    try {
      const parsed = new URL(text);
      const targetUrl =
        parsed.searchParams.get('url') ??
        parsed.searchParams.get('endpoint') ??
        parsed.searchParams.get('server') ??
        '';
      if (!targetUrl.trim()) return null;
      const token =
        parsed.searchParams.get('token') ??
        parsed.searchParams.get('pairing_token') ??
        undefined;
      const name = parsed.searchParams.get('name') ?? undefined;
      const authMode = normalizeAuthMode(parsed.searchParams.get('auth_mode'));
      const oidcIssuer = parsed.searchParams.get('oidc_issuer') ?? undefined;
      const profileId = parsed.searchParams.get('profile_id') ?? undefined;
      const email = parsed.searchParams.get('email') ?? undefined;
      return {
        url: normalizeEndpointUrl(targetUrl),
        token: token?.trim() || undefined,
        name: name?.trim() || undefined,
        authMode,
        oidcIssuer: oidcIssuer?.trim() || undefined,
        profileId: profileId?.trim() || undefined,
        email: email?.trim() || undefined,
      };
    } catch {
      return null;
    }
  }

  // 3. HTTP(S) URL (possibly containing ?token= or ?pairing_token=)
  if (/^https?:\/\//i.test(text)) {
    try {
      const parsed = new URL(text);
      const token =
        parsed.searchParams.get('token') ??
        parsed.searchParams.get('pairing_token') ??
        undefined;
      const name = parsed.searchParams.get('name') ?? undefined;
      const authMode = normalizeAuthMode(parsed.searchParams.get('auth_mode'));
      const cleanUrl = `${parsed.protocol}//${parsed.host}${parsed.pathname === '/' ? '' : parsed.pathname}`.replace(
        /\/+$/,
        ''
      );
      return {
        url: cleanUrl,
        token: token?.trim() || undefined,
        name: name?.trim() || undefined,
        authMode,
      };
    } catch {
      return null;
    }
  }

  // 4. Bare host:port or Tailscale hostname
  if (/^[a-zA-Z0-9._-]+(:\d{2,5})?(\/.*)?$/.test(text)) {
    return {
      url: normalizeEndpointUrl(text),
    };
  }

  return null;
}

function normalizeAuthMode(value: unknown): DetectedAuthMode | undefined {
  if (typeof value !== 'string') return undefined;
  const v = value.toLowerCase().trim();
  if (v === 'disabled' || v === 'none' || v === 'open') return 'disabled';
  if (v === 'pairing_token' || v === 'token' || v === 'bearer') return 'pairing_token';
  if (v === 'oidc' || v === 'multi_tenant' || v === 'jwt') return 'oidc';
  return undefined;
}

async function fetchJsonWithTimeout(
  url: string,
  token?: string,
  timeoutMs = 4500
): Promise<{ ok: boolean; status: number; data: Record<string, unknown> | null }> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  try {
    const headers: Record<string, string> = { Accept: 'application/json' };
    if (token?.trim() && isSafeBearerEndpoint(url)) {
      headers.Authorization = `Bearer ${token.trim()}`;
    }
    const resp = await fetch(url, { headers, signal: controller.signal });
    let data: Record<string, unknown> | null = null;
    try {
      data = (await resp.json()) as Record<string, unknown>;
    } catch {
      data = null;
    }
    return { ok: resp.ok, status: resp.status, data };
  } finally {
    clearTimeout(timer);
  }
}

/**
 * Auto-detects an MetroDeck Core (`ae-daemon` / "Host PC as Infra") or standalone `ae-infra` node.
 */
export async function probeRemoteInfra(
  rawUrl: string,
  token?: string
): Promise<RemoteInfraProbeResult> {
  const url = normalizeEndpointUrl(rawUrl);
  const start = performance.now();

  if (!url) {
    return {
      reachable: false,
      url: '',
      latencyMs: 0,
      kind: 'unknown',
      name: 'Invalid URL',
      authMode: 'unknown',
      drivers: [],
      requiresAuth: false,
      error: 'Enter a Machine URL or scan a pairing QR code.',
    };
  }

  // First try `/infra/v1/info` (implemented by both ae-infra and ae-daemon Local Hosted Infra)
  try {
    const infraRes = await fetchJsonWithTimeout(`${url}/infra/v1/info`, token);
    const latencyMs = Math.round(performance.now() - start);
    if (infraRes.ok && infraRes.data) {
      const d = infraRes.data;
      const authMode = normalizeAuthMode(d.auth_mode) ?? 'disabled';
      const oidcObj = (d.oidc ?? {}) as Record<string, unknown>;
      const drivers = Array.isArray(d.drivers)
        ? d.drivers.filter((x): x is string => typeof x === 'string')
        : [];
      const endpoints: InfraEndpointCandidate[] | undefined = Array.isArray(d.endpoints)
        ? (d.endpoints as Array<Record<string, unknown>>)
            .filter((e) => e && typeof e.url === 'string')
            .map((e) => ({
              kind: (typeof e.kind === 'string' ? e.kind : 'lan') as InfraEndpointCandidate['kind'],
              url: String(e.url),
              priority: typeof e.priority === 'number' ? e.priority : 25,
            }))
        : undefined;
      const detectedMode = typeof d.kind === 'string'
        ? d.kind
        : typeof d.mode === 'string'
          ? d.mode
          : undefined;
      const isUnifiedDaemon =
        d.service === 'metrodeck-daemon' ||
        d.service === 'metrodeck' ||
        detectedMode === 'local_hosted';
      return {
        reachable: true,
        url,
        latencyMs,
        kind: isUnifiedDaemon ? 'ae-daemon' : 'ae-infra',
        name: String(d.name ?? d.hostname ?? new URL(url).host),
        version: typeof d.version === 'string' ? d.version : undefined,
        mode: detectedMode,
        authMode,
        oidcIssuer:
          typeof d.oidc_issuer === 'string'
            ? d.oidc_issuer
            : typeof oidcObj.issuer_url === 'string'
              ? oidcObj.issuer_url
              : undefined,
        oidcClientId:
          typeof d.oidc_client_id === 'string'
            ? d.oidc_client_id
            : typeof oidcObj.client_id === 'string'
              ? oidcObj.client_id
              : undefined,
        drivers,
        endpoints,
        requiresAuth: authMode !== 'disabled',
      };
    }
    if (infraRes.status === 401 || infraRes.status === 403) {
      return {
        reachable: true,
        url,
        latencyMs,
        kind: 'ae-infra',
        name: new URL(url).host,
        authMode: 'pairing_token',
        drivers: [],
        requiresAuth: true,
        error: 'Authentication token required by this machine.',
      };
    }
  } catch {
    // Fall back to `/health`
  }

  // Fallback: probe standard `ae-daemon` `/health` endpoint
  try {
    const healthRes = await fetchJsonWithTimeout(`${url}/health`, token);
    const latencyMs = Math.round(performance.now() - start);
    if (healthRes.ok && healthRes.data) {
      const d = healthRes.data;
      return {
        reachable: true,
        url,
        latencyMs,
        kind: 'ae-daemon',
        name: String(d.node_name ?? d.service ?? new URL(url).host),
        version: typeof d.version === 'string' ? d.version : undefined,
        mode: 'local_hosted',
        authMode: token?.trim() ? 'pairing_token' : 'disabled',
        drivers: ['local'],
        requiresAuth: false,
      };
    }
    if (healthRes.status === 401 || healthRes.status === 403) {
      return {
        reachable: true,
        url,
        latencyMs,
        kind: 'ae-daemon',
        name: new URL(url).host,
        authMode: 'pairing_token',
        drivers: [],
        requiresAuth: true,
        error: 'Pairing token or bearer token required.',
      };
    }
    return {
      reachable: false,
      url,
      latencyMs,
      kind: 'unknown',
      name: new URL(url).host,
      authMode: 'unknown',
      drivers: [],
      requiresAuth: false,
      error: `Server responded with HTTP ${healthRes.status}`,
    };
  } catch (err) {
    const latencyMs = Math.round(performance.now() - start);
    const msg =
      err instanceof Error && err.name === 'AbortError'
        ? 'Connection timed out (check LAN / Tailscale VPN)'
        : err instanceof Error
          ? err.message
          : 'Unable to reach machine endpoint';
    return {
      reachable: false,
      url,
      latencyMs,
      kind: 'unknown',
      name: url,
      authMode: 'unknown',
      drivers: [],
      requiresAuth: false,
      error: msg,
    };
  }
}

const SAVED_INFRAS_SCHEMA_VERSION = 2;

interface SavedInfrasEnvelope {
  schemaVersion: number;
  profiles: SavedInfraProfile[];
}

function writeSavedInfrasEnvelope(profiles: SavedInfraProfile[]): void {
  try {
    const envelope: SavedInfrasEnvelope = {
      schemaVersion: SAVED_INFRAS_SCHEMA_VERSION,
      profiles,
    };
    localStorage.setItem(SAVED_INFRAS_KEY, JSON.stringify(envelope));
  } catch {
    // ignore
  }
}

export function loadSavedInfras(): SavedInfraProfile[] {
  try {
    const raw = localStorage.getItem(SAVED_INFRAS_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw) as unknown;
    // Support both versioned v2 envelope and legacy v1 raw array (auto-migrates on read)
    const items = Array.isArray(parsed)
      ? parsed
      : parsed &&
          typeof parsed === 'object' &&
          Array.isArray((parsed as Partial<SavedInfrasEnvelope>).profiles)
        ? (parsed as SavedInfrasEnvelope).profiles
        : [];
    const valid = items.filter(
      (item): item is SavedInfraProfile =>
        Boolean(item) && typeof item.url === 'string' && typeof item.name === 'string'
    );
    if (Array.isArray(parsed)) {
      writeSavedInfrasEnvelope(valid);
    }
    return valid;
  } catch {
    return [];
  }
}

export function saveInfraProfile(profile: Omit<SavedInfraProfile, 'id'>): SavedInfraProfile[] {
  const list = loadSavedInfras();
  const normalizedUrl = normalizeEndpointUrl(profile.url);
  const id = normalizedUrl.toLowerCase();
  const next: SavedInfraProfile = {
    ...profile,
    id,
    url: normalizedUrl,
  };
  const filtered = list.filter((p) => p.id !== id);
  const updated = [next, ...filtered].slice(0, 12);
  writeSavedInfrasEnvelope(updated);
  return updated;
}

export function removeSavedInfraProfile(id: string): SavedInfraProfile[] {
  const updated = loadSavedInfras().filter((p) => p.id !== id);
  writeSavedInfrasEnvelope(updated);
  return updated;
}

export function clearSavedInfraTokens(): void {
  try {
    const existing = loadSavedInfras();
    if (existing.length === 0) {
      localStorage.removeItem(SAVED_INFRAS_KEY);
      return;
    }
    const stripped = existing.map((profile) => ({
      ...profile,
      token: '',
    }));
    writeSavedInfrasEnvelope(stripped);
  } catch {
    try {
      localStorage.removeItem(SAVED_INFRAS_KEY);
    } catch {
      // ignore
    }
  }
}
