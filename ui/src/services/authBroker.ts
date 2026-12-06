const ENV_BROKER_URL =
  typeof import.meta !== 'undefined' &&
  typeof (import.meta as { env?: Record<string, unknown> }).env?.VITE_AUTH_BROKER_URL === 'string'
    ? String((import.meta as { env?: Record<string, unknown> }).env?.VITE_AUTH_BROKER_URL).trim()
    : '';

export const DEFAULT_AUTH_BROKER_URL =
  ENV_BROKER_URL || 'https://auth.metrodeck.app';
export const MOBILE_OAUTH_CALLBACK_URI = 'metrodeck://auth/callback';

export type BrokerProvider = 'google' | 'github' | 'gitlab';

interface PendingPkceSession {
  provider: BrokerProvider;
  codeVerifier: string;
  state: string;
  targetServerUrl?: string;
  startedAt: number;
}

export interface BrokerExchangeResult {
  provider: BrokerProvider;
  accessToken: string;
  refreshToken?: string;
  idToken?: string;
  expiresIn?: number;
  scope?: string;
  targetServerUrl?: string;
}

export interface BrokerProvidersStatus {
  google: boolean;
  github: boolean;
  gitlab: boolean;
}

const PKCE_STORAGE_KEY = 'ae_mobile_broker_pkce_v1';
const DAEMON_OAUTH_STATE_KEY = 'ae_mobile_daemon_oauth_state_v1';
const PENDING_OAUTH_TTL_MS = 15 * 60 * 1000;

interface PendingDaemonOAuthState {
  state: string;
  targetServerUrl?: string;
  startedAt: number;
}

function getSessionStorage(): Storage | null {
  try {
    return typeof sessionStorage !== 'undefined' ? sessionStorage : null;
  } catch {
    return null;
  }
}

function getLocalStorage(): Storage | null {
  try {
    return typeof localStorage !== 'undefined' ? localStorage : null;
  } catch {
    return null;
  }
}

function persistPendingOAuthItem(key: string, serialized: string): void {
  // Write to sessionStorage AND localStorage so short-lived (15-min TTL, single-use) PKCE/state
  // survives Android Activity recreation / WebView reload during browser OAuth round-trips.
  try {
    getSessionStorage()?.setItem(key, serialized);
  } catch {
    // ignore storage failure
  }
  try {
    getLocalStorage()?.setItem(key, serialized);
  } catch {
    // ignore storage failure
  }
}

function readPendingOAuthItem(key: string): string | null {
  try {
    const fromSession = getSessionStorage()?.getItem(key);
    if (fromSession) return fromSession;
  } catch {
    // fall through
  }
  try {
    return getLocalStorage()?.getItem(key) ?? null;
  } catch {
    return null;
  }
}

function removePendingOAuthItem(key: string): void {
  try {
    getSessionStorage()?.removeItem(key);
  } catch {
    // ignore
  }
  try {
    getLocalStorage()?.removeItem(key);
  } catch {
    // ignore
  }
}

function toBase64Url(bytes: Uint8Array): string {
  let binary = '';
  for (let i = 0; i < bytes.length; i++) {
    binary += String.fromCharCode(bytes[i]);
  }
  return btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/g, '');
}

function randomUrlSafeString(byteLen: number): string {
  const arr = new Uint8Array(byteLen);
  crypto.getRandomValues(arr);
  return toBase64Url(arr);
}

async function computeS256Challenge(verifier: string): Promise<string> {
  const data = new TextEncoder().encode(verifier);
  const digest = await crypto.subtle.digest('SHA-256', data);
  return toBase64Url(new Uint8Array(digest));
}

export async function fetchBrokerProviders(
  brokerUrl = DEFAULT_AUTH_BROKER_URL
): Promise<BrokerProvidersStatus | null> {
  try {
    const resp = await fetch(`${brokerUrl.replace(/\/+$/, '')}/v1/providers`, {
      headers: { Accept: 'application/json' },
    });
    if (!resp.ok) return null;
    const data = (await resp.json()) as { providers?: Partial<BrokerProvidersStatus> };
    return {
      google: Boolean(data.providers?.google),
      github: Boolean(data.providers?.github),
      gitlab: Boolean(data.providers?.gitlab),
    };
  } catch {
    return null;
  }
}

export async function createBrokerOAuthStartUrl(
  provider: BrokerProvider,
  options?: {
    brokerUrl?: string;
    targetServerUrl?: string;
    redirectTo?: string;
  }
): Promise<{ authUrl: string; state: string }> {
  const broker = (options?.brokerUrl || DEFAULT_AUTH_BROKER_URL).replace(/\/+$/, '');
  const codeVerifier = randomUrlSafeString(48);
  const codeChallenge = await computeS256Challenge(codeVerifier);
  const state = randomUrlSafeString(24);

  const pending: PendingPkceSession = {
    provider,
    codeVerifier,
    state,
    targetServerUrl: options?.targetServerUrl?.trim() || undefined,
    startedAt: Date.now(),
  };
  persistPendingOAuthItem(PKCE_STORAGE_KEY, JSON.stringify(pending));

  const params = new URLSearchParams({
    redirect_to: options?.redirectTo || MOBILE_OAUTH_CALLBACK_URI,
    code_challenge: codeChallenge,
    code_challenge_method: 'S256',
    state,
  });

  return {
    authUrl: `${broker}/v1/oauth/${encodeURIComponent(provider)}/start?${params.toString()}`,
    state,
  };
}

export function loadPendingPkce(): PendingPkceSession | null {
  try {
    const raw = readPendingOAuthItem(PKCE_STORAGE_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as PendingPkceSession;
    // Expire pending PKCE sessions after 15 minutes
    if (
      !parsed.codeVerifier ||
      !parsed.state ||
      Date.now() - parsed.startedAt > PENDING_OAUTH_TTL_MS
    ) {
      removePendingOAuthItem(PKCE_STORAGE_KEY);
      return null;
    }
    return parsed;
  } catch {
    return null;
  }
}

export function clearPendingPkce(): void {
  removePendingOAuthItem(PKCE_STORAGE_KEY);
}

export function createPendingOAuthCallbackState(targetServerUrl?: string): string {
  const state = randomUrlSafeString(24);
  const pending: PendingDaemonOAuthState = {
    state,
    targetServerUrl: targetServerUrl?.trim() || undefined,
    startedAt: Date.now(),
  };
  persistPendingOAuthItem(DAEMON_OAUTH_STATE_KEY, JSON.stringify(pending));
  return state;
}

export function loadPendingOAuthCallbackState(): PendingDaemonOAuthState | null {
  try {
    const raw = readPendingOAuthItem(DAEMON_OAUTH_STATE_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as PendingDaemonOAuthState;
    if (!parsed.state || Date.now() - parsed.startedAt > PENDING_OAUTH_TTL_MS) {
      removePendingOAuthItem(DAEMON_OAUTH_STATE_KEY);
      return null;
    }
    return parsed;
  } catch {
    return null;
  }
}

export function clearPendingOAuthCallbackState(): void {
  removePendingOAuthItem(DAEMON_OAUTH_STATE_KEY);
}

export function consumePendingOAuthCallbackState(
  state: string | null | undefined
): { valid: boolean; targetServerUrl?: string } {
  const incoming = state?.trim() || '';
  const pending = loadPendingOAuthCallbackState();
  clearPendingOAuthCallbackState();
  if (!pending || !incoming || pending.state !== incoming) {
    return { valid: false };
  }
  return { valid: true, targetServerUrl: pending.targetServerUrl };
}

export async function exchangeBrokerOAuthCode(
  callbackUrl: string,
  brokerUrl = DEFAULT_AUTH_BROKER_URL
): Promise<BrokerExchangeResult> {
  const u = new URL(callbackUrl);
  const err = u.searchParams.get('error');
  if (err) {
    clearPendingPkce();
    throw new Error(u.searchParams.get('error_description') || err);
  }

  const code = u.searchParams.get('code')?.trim();
  const state = u.searchParams.get('state')?.trim();
  if (!code) {
    throw new Error('Missing authorization code in OAuth callback.');
  }

  const pending = loadPendingPkce();
  if (!pending) {
    throw new Error('Sign-in session expired. Please try signing in again.');
  }
  if (!state || pending.state !== state) {
    clearPendingPkce();
    throw new Error('OAuth state verification failed. Please retry sign-in.');
  }

  clearPendingPkce();
  const broker = brokerUrl.replace(/\/+$/, '');
  const resp = await fetch(`${broker}/v1/oauth/${encodeURIComponent(pending.provider)}/exchange`, {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Accept: 'application/json',
    },
    body: JSON.stringify({
      code,
      code_verifier: pending.codeVerifier,
    }),
  });

  const data = (await resp.json().catch(() => ({}))) as {
    ok?: boolean;
    access_token?: string;
    refresh_token?: string;
    id_token?: string;
    expires_in?: number;
    scope?: string;
    error?: string;
    message?: string;
  };

  if (!resp.ok || !data.access_token) {
    throw new Error(data.error || data.message || `OAuth exchange failed (HTTP ${resp.status})`);
  }

  return {
    provider: pending.provider,
    accessToken: data.access_token,
    refreshToken: data.refresh_token,
    idToken: data.id_token,
    expiresIn: data.expires_in,
    scope: data.scope,
    targetServerUrl: pending.targetServerUrl,
  };
}
