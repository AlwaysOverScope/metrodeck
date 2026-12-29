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
  const rawStr = raw ?? '';
  if (/[\u0000-\u001f\u007f]/.test(rawStr)) return fallback;
  const trimmed = rawStr.trim().replace(/\/+$/, '');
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

  if (candidate.includes('?') || candidate.includes('#')) {
    return fallback;
  }

  try {
    const parsed = new URL(candidate);
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
      return fallback;
    }
    if (!parsed.hostname) return fallback;
    if (parsed.username || parsed.password) return fallback;
    if (parsed.search || parsed.hash) return fallback;
    const cleanPath = parsed.pathname.replace(/\/+$/, '');
    return `${parsed.origin}${cleanPath}`;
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
  /**
   * Must be explicitly `true` (e.g. target matches a known same-account encrypted/mesh infra)
   * before attaching `fallbackCloudIdToken` to a different origin.
   */
  targetTrustedForCloudOidc?: boolean;
}

/**
 * Picks the right auth token when the user saves/tests a Daemon URL in Setup.
 *
 * Security invariants:
 * - Never carries ANY previous server's credential (`mdk_ds_` device session OR static
 *   pairing/bearer token) onto a different server origin unless the user explicitly typed
 *   a new replacement token.
 * - Never blindly auto-attaches `fallbackCloudIdToken` to an arbitrary unverified third-party
 *   origin unless `targetTrustedForCloudOidc === true`.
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
  // 2) Only attach the account's cloud OIDC ID token when the target origin is verified
  //    as a trusted same-account machine (never to arbitrary third-party origins!).
  if (params.targetTrustedForCloudOidc === true && cloudId) {
    return cloudId;
  }
  // 3) Clear ALL previous server credentials (both `mdk_ds_` and static pairing/bearer tokens).
  return '';
}
