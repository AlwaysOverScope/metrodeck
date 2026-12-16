export const DESKTOP_LOCAL_CORE_URL = 'http://127.0.0.1:8420';

function isLoopbackUrl(raw: string): boolean {
  const s = (raw || '').trim().toLowerCase();
  return (
    s.startsWith('http://127.0.0.1') ||
    s.startsWith('https://127.0.0.1') ||
    s.startsWith('http://localhost') ||
    s.startsWith('https://localhost') ||
    s.startsWith('http://[::1]') ||
    s.startsWith('https://[::1]')
  );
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
    const host = parsed.hostname.replace(/\.ts\.net$/i, '');
    if (host) {
      hostLabel = host.split('.')[0] || host;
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
