export const DEFAULT_LOCAL_DAEMON_URL = 'http://127.0.0.1:8420';

const DISALLOWED_SCHEMES = /^(?:javascript|data|vbscript|file):/i;

/**
 * Normalizes a daemon/server URL entered by a user or loaded from persisted storage.
 * - Bare host[:port] inputs like `127.0.0.1:8420`, `localhost:8420`, `192.168.77.95:8420`,
 *   or `[::1]:8420` automatically get `http://` prepended so `fetch()` / `new URL()` never fail.
 * - Trailing slashes are stripped.
 * - Non-HTTP(S) schemes (e.g. `javascript:`, `ftp://`) or unparseable values fall back safely.
 */
export function normalizeServerUrl(
  raw: string | null | undefined,
  fallback = DEFAULT_LOCAL_DAEMON_URL
): string {
  const trimmed = (raw ?? '').trim().replace(/\/+$/, '');
  if (!trimmed) return fallback;
  if (DISALLOWED_SCHEMES.test(trimmed)) return fallback;

  let candidate: string;
  if (/^https?:\/\//i.test(trimmed)) {
    candidate = trimmed.replace(/^https?:\/\//i, (scheme) => scheme.toLowerCase());
  } else if (trimmed.startsWith('//')) {
    candidate = `http:${trimmed}`;
  } else if (/^[a-z][a-z0-9+.-]*:\/\//i.test(trimmed)) {
    // Explicit non-HTTP(S) scheme (e.g. ftp://, ws://)
    return fallback;
  } else {
    candidate = `http://${trimmed}`;
  }

  try {
    const parsed = new URL(candidate);
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
      return fallback;
    }
    if (!parsed.hostname) return fallback;
    return candidate.replace(/\/+$/, '');
  } catch {
    return fallback;
  }
}

export function serverOriginOf(raw: string | null | undefined): string {
  const normalized = normalizeServerUrl(raw, '');
  if (!normalized) return '';
  try {
    return new URL(normalized).origin.toLowerCase();
  } catch {
    return normalized.toLowerCase();
  }
}

export interface ResolveAuthTokenForServerSwitchParams {
  previousUrl: string;
  nextUrl: string;
  inputToken: string;
  currentToken: string;
  targetDeviceAccessToken?: string | null;
  fallbackCloudIdToken?: string | null;
}

/**
 * Picks the right auth token when the user saves/tests a Daemon URL in Setup.
 *
 * Prevents a per-daemon device session token (`mdk_ds_...`) issued by one machine
 * (e.g. a peer laptop) from being carried onto another daemon (e.g. homelab or localhost)
 * when switching `Daemon URL`.
 */
export function resolveAuthTokenForServerSwitch(
  params: ResolveAuthTokenForServerSwitchParams
): string {
  const prevOrigin = serverOriginOf(params.previousUrl);
  const nextOrigin = serverOriginOf(params.nextUrl);
  const sameOrigin = Boolean(prevOrigin) && prevOrigin === nextOrigin;

  const inputTrimmed = (params.inputToken ?? '').trim();
  const currentTrimmed = (params.currentToken ?? '').trim();
  const targetDev = (params.targetDeviceAccessToken ?? '').trim();
  const cloudId = (params.fallbackCloudIdToken ?? '').trim();

  // If the user explicitly typed/pasted a brand-new non-empty token, honor it.
  if (inputTrimmed && inputTrimmed !== currentTrimmed) {
    return inputTrimmed;
  }

  // Staying on the same server: honor whatever is in the field (including manual clear).
  if (sameOrigin) {
    return inputTrimmed;
  }

  // Switching to a different server origin without manually pasting a new token:
  // 1) Prefer an unexpired device session stored specifically for the target server.
  if (targetDev) {
    return targetDev;
  }
  // 2) Never carry another daemon's `mdk_ds_` device session across servers.
  if (currentTrimmed.startsWith('mdk_ds_') || inputTrimmed.startsWith('mdk_ds_')) {
    return cloudId;
  }
  // 3) Otherwise keep a non-device-session token (or fall back to the cloud OIDC ID token).
  return inputTrimmed || cloudId;
}
