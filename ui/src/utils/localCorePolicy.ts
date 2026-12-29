import { isLoopbackHost } from './urlSafety.ts';

export const DESKTOP_LOCAL_CORE_URL = 'http://127.0.0.1:8420';

export function isLoopbackUrl(raw: string): boolean {
  const rawStr = raw || '';
  if (/[\u0000-\u001f\u007f]/.test(rawStr)) return false;
  const trimmed = rawStr.trim();
  if (!trimmed) return false;
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return false;
    if (parsed.username || parsed.password) return false;
    return isLoopbackHost(parsed.hostname);
  } catch {
    return false;
  }
}

export type ManagedCoreMode =
  | 'desktop_local_core'
  | 'mobile_embedded_core'
  | 'web_remote_core';

export interface ManagedCoreBindingInput {
  isTauri: boolean;
  isAndroid: boolean;
  currentServerUrl: string;
  embeddedCoreUrl?: string | null;
  /** Developer / sandbox explicit override (e.g., branch preview sandbox). */
  allowRemoteOverride?: boolean;
}

export interface ManagedCoreBindingResult {
  mode: ManagedCoreMode;
  serverUrl: string;
  /**
   * When an existing desktop or mobile installation previously pointed `serverUrl` directly at a
   * remote machine (e.g. a homelab), we migrate the UI to the always-local core and return that
   * previous remote URL here so it is automatically registered as a managed peer infra machine.
   */
  migratedRemoteUrl: string | null;
  clientOnly: boolean;
  canHostLocalSessions: boolean;
}

function normalizeUrl(raw: string): string {
  return raw.trim().replace(/\/+$/, '');
}

/**
 * Resolves the canonical Core daemon URL for the current runtime:
 * - Desktop Tauri: always binds to the machine's own local core (`http://127.0.0.1:8420`),
 *   unless an explicit developer remote/branch override is active.
 * - Android Tauri: always binds to the in-process embedded client-only core on loopback.
 * - Plain Web browser: keeps the user's configured daemon URL.
 */
export function resolveManagedCoreBinding(
  input: ManagedCoreBindingInput
): ManagedCoreBindingResult {
  const current = normalizeUrl(input.currentServerUrl || '');

  if (input.isTauri && input.isAndroid) {
    const targetUrl = normalizeUrl(input.embeddedCoreUrl || DESKTOP_LOCAL_CORE_URL);
    const migratedRemoteUrl =
      current && !isLoopbackUrl(current) ? current : null;
    return {
      mode: 'mobile_embedded_core',
      serverUrl: targetUrl,
      migratedRemoteUrl,
      clientOnly: true,
      canHostLocalSessions: false,
    };
  }

  if (input.isTauri && !input.isAndroid) {
    if (input.allowRemoteOverride && current && !isLoopbackUrl(current)) {
      return {
        mode: 'desktop_local_core',
        serverUrl: current,
        migratedRemoteUrl: null,
        clientOnly: false,
        canHostLocalSessions: true,
      };
    }
    const migratedRemoteUrl =
      current && !isLoopbackUrl(current) ? current : null;
    const targetUrl =
      current && isLoopbackUrl(current) ? current : DESKTOP_LOCAL_CORE_URL;
    return {
      mode: 'desktop_local_core',
      serverUrl: targetUrl,
      migratedRemoteUrl,
      clientOnly: false,
      canHostLocalSessions: true,
    };
  }

  return {
    mode: 'web_remote_core',
    serverUrl: current || DESKTOP_LOCAL_CORE_URL,
    migratedRemoteUrl: null,
    clientOnly: false,
    canHostLocalSessions: true,
  };
}

export function canCoreHostLocalSessions(opts: {
  daemonClientOnly: boolean;
  canHostLocalSessions: boolean;
  isAndroid: boolean;
}): boolean {
  if (opts.isAndroid) return false;
  if (opts.daemonClientOnly) return false;
  return opts.canHostLocalSessions !== false;
}

/**
 * On Tauri Desktop & Android, the core daemon is automatic and managed by the app,
 * so the Setup view should not ask users to "choose their Core Daemon" URL by default.
 * On plain Web browsers (including Playwright E2E), the Daemon URL input stays visible.
 */
export function shouldAutoManageCoreDaemon(opts: {
  isTauri: boolean;
  isAndroid: boolean;
}): boolean {
  return Boolean(opts.isTauri || opts.isAndroid);
}

/**
 * Builds a clean peer-infra registration payload for a previously-configured remote daemon URL
 * migrated into `managed_infras` during upgrade to the Always-Local Core architecture.
 */
export function buildMigratedRemoteInfraPayload(remoteUrl: string): {
  name: string;
  endpoint: string;
  mode: 'control_plane';
} | null {
  const normalized = normalizeUrl(remoteUrl);
  if (!normalized || isLoopbackUrl(normalized)) return null;
  let hostLabel = 'Remote Machine';
  try {
    const parsed = new URL(normalized);
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return null;
    if (parsed.username || parsed.password) return null;
    const host = parsed.hostname.replace(/\.ts\.net$/i, '');
    if (host) {
      const isIpLiteral =
        /^\d{1,3}(?:\.\d{1,3}){3}$/.test(host) ||
        (host.includes(':') && /^[0-9a-f:[\]]+$/i.test(host));
      hostLabel = isIpLiteral ? host : host.split('.')[0] || host;
    }
  } catch {
    return null;
  }
  return {
    name: hostLabel,
    endpoint: normalized,
    mode: 'control_plane',
  };
}

export interface InfraLikeForSync {
  name: string;
  endpoint: string;
  mode?: 'control_plane' | 'local_hosted' | 'host_node' | string;
  auth_mode?: 'disabled' | 'pairing_token' | 'oidc' | string;
  endpoints?: Array<{ kind: string; url: string; priority: number }>;
  token?: string | null;
}

export interface PlannedLocalCoreInfraRegistration {
  name: string;
  endpoint: string;
  mode: 'control_plane' | 'host_node';
  endpoints?: Array<{ kind: string; url: string; priority: number }>;
  auth_mode?: 'disabled' | 'pairing_token' | 'oidc';
  use_account_oidc?: boolean;
  auth_token?: string | null;
}

function collectNormalizedEndpointKeys(inf: {
  endpoint?: string;
  endpoints?: Array<{ url: string }>;
}): string[] {
  const keys: string[] = [];
  const primary = normalizeUrl(inf.endpoint || '').toLowerCase();
  if (primary) keys.push(primary);
  for (const e of inf.endpoints ?? []) {
    const u = normalizeUrl(e.url || '').toLowerCase();
    if (u && !keys.includes(u)) keys.push(u);
  }
  return keys;
}

/**
 * Pure planner that computes which remote infras (from a legacy migrated `serverUrl`, Google Drive
 * cloud sync bundle, or saved local pairing profiles) are missing from the local/embedded core's
 * own daemon list and must be registered via `POST /api/v1/infras/connect`.
 *
 * Crucially compares ONLY against `daemonInfras` (what the local daemon actually has persisted),
 * NEVER against cloud-hydrated UI state — and preserves `auth_mode: 'oidc'` / `use_account_oidc`
 * or saved pairing tokens so migrated Homelab machines authenticate cleanly on the very first call.
 */
export function planLocalCoreInfraRegistrations(opts: {
  daemonInfras: ReadonlyArray<{ endpoint: string; endpoints?: Array<{ url: string }> }>;
  cloudInfras?: ReadonlyArray<InfraLikeForSync>;
  savedProfiles?: ReadonlyArray<{ name: string; url: string; token?: string; endpoints?: Array<{ kind: string; url: string; priority: number }> }>;
  migratedRemoteUrl?: string | null;
  alreadyAttemptedEndpoints?: ReadonlySet<string>;
  hasCloudOidcSession?: boolean;
}): PlannedLocalCoreInfraRegistration[] {
  const daemonEndpointSet = new Set<string>();
  for (const d of opts.daemonInfras) {
    for (const k of collectNormalizedEndpointKeys(d)) {
      daemonEndpointSet.add(k);
    }
  }

  const savedTokenByUrl = new Map<string, string>();
  for (const p of opts.savedProfiles ?? []) {
    const tok = (p.token || '').trim();
    if (!tok) continue;
    for (const k of collectNormalizedEndpointKeys({ endpoint: p.url, endpoints: p.endpoints })) {
      savedTokenByUrl.set(k, tok);
    }
  }

  const plannedKeys = new Set<string>();
  const out: PlannedLocalCoreInfraRegistration[] = [];

  const isKnown = (keys: string[]) =>
    keys.some(
      (k) =>
        daemonEndpointSet.has(k) ||
        plannedKeys.has(k) ||
        Boolean(opts.alreadyAttemptedEndpoints?.has(k))
    );

  const markKeys = (keys: string[]) => {
    for (const k of keys) plannedKeys.add(k);
  };

  // 1. Cloud-synced infras carry the richest metadata (multi-endpoint LAN+Tailscale, auth_mode, name)
  for (const inf of opts.cloudInfras ?? []) {
    const ep = normalizeUrl(inf.endpoint || '');
    if (!ep || isLoopbackUrl(ep)) continue;
    if (inf.mode === 'local_hosted') continue;
    const keys = collectNormalizedEndpointKeys(inf);
    if (keys.length === 0 || isKnown(keys)) continue;
    markKeys(keys);

    const savedTok = keys.map((k) => savedTokenByUrl.get(k)).find(Boolean) ?? inf.token ?? null;
    let authMode: 'disabled' | 'pairing_token' | 'oidc' | undefined;
    if (inf.auth_mode === 'oidc' || inf.auth_mode === 'pairing_token' || inf.auth_mode === 'disabled') {
      authMode = inf.auth_mode;
    } else if (opts.hasCloudOidcSession) {
      authMode = 'oidc';
    } else if (savedTok) {
      authMode = 'pairing_token';
    }

    out.push({
      name: inf.name,
      endpoint: ep,
      mode: inf.mode === 'host_node' ? 'host_node' : 'control_plane',
      endpoints: inf.endpoints,
      auth_mode: authMode,
      use_account_oidc: authMode === 'oidc' ? true : undefined,
      auth_token: authMode === 'pairing_token' ? savedTok : undefined,
    });
  }

  // 2. Saved local profiles (from previous desktop/mobile sessions before cloud sync finishes)
  for (const prof of opts.savedProfiles ?? []) {
    const ep = normalizeUrl(prof.url || '');
    if (!ep || isLoopbackUrl(ep)) continue;
    const keys = collectNormalizedEndpointKeys({ endpoint: ep, endpoints: prof.endpoints });
    if (keys.length === 0 || isKnown(keys)) continue;
    markKeys(keys);

    const tok = (prof.token || '').trim() || null;
    const isJwt = Boolean(tok && tok.startsWith('eyJ'));
    const authMode: 'oidc' | 'pairing_token' | undefined =
      opts.hasCloudOidcSession || isJwt ? 'oidc' : tok ? 'pairing_token' : undefined;

    out.push({
      name: prof.name || buildMigratedRemoteInfraPayload(ep)?.name || 'Remote Machine',
      endpoint: ep,
      mode: 'control_plane',
      endpoints: prof.endpoints,
      auth_mode: authMode,
      use_account_oidc: authMode === 'oidc' ? true : undefined,
      auth_token: authMode === 'pairing_token' ? tok : undefined,
    });
  }

  // 3. Fallback: explicitly migrated legacy `settings.serverUrl` (e.g., direct homelab URL)
  if (opts.migratedRemoteUrl) {
    const migrated = buildMigratedRemoteInfraPayload(opts.migratedRemoteUrl);
    if (migrated) {
      const key = migrated.endpoint.toLowerCase();
      if (!isKnown([key])) {
        markKeys([key]);
        const savedTok = savedTokenByUrl.get(key) ?? null;
        const authMode: 'oidc' | 'pairing_token' | undefined = opts.hasCloudOidcSession
          ? 'oidc'
          : savedTok
            ? 'pairing_token'
            : undefined;
        out.push({
          name: migrated.name,
          endpoint: migrated.endpoint,
          mode: 'control_plane',
          auth_mode: authMode,
          use_account_oidc: authMode === 'oidc' ? true : undefined,
          auth_token: authMode === 'pairing_token' ? savedTok : undefined,
        });
      }
    }
  }

  return out;
}
