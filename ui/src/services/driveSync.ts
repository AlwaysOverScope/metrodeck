import type { SetupSyncBundle } from '@/types/protocol';
import { DEFAULT_AUTH_BROKER_URL } from './authBroker';
import {
  DesktopNotSetUpError,
  fetchGoogleDriveSyncBundle,
  isSafeBearerEndpoint,
  transportAwareFetch,
} from './endpointRace';
import { durableStorage } from './storage';

const GOOGLE_DRIVE_BUNDLE_NAME = 'metrodeck-portable-bundle.json';
const CLOUD_SESSION_KEY = 'ae_cloud_sync_session_v1';
const DEVICE_SESSIONS_KEY = 'ae_device_sessions_v1';
const CACHED_BUNDLE_KEY = 'ae_cached_drive_bundle_v1';
const SETTINGS_STORAGE_KEY = 'metrodeck_settings_v1';
const PROACTIVE_REFRESH_MARGIN_MS = 10 * 60 * 1000; // Refresh 10 min before expiry
const DEVICE_SESSION_REFRESH_MARGIN_MS = 2 * 60 * 60 * 1000; // Refresh 24h access token 2h before expiry
export const CLOUD_SESSION_SCHEMA_VERSION = 2;
export const SETUP_BUNDLE_SCHEMA_VERSION = 2;

export interface DeviceSessionRecord {
  serverOrigin: string;
  sessionId: string;
  accessToken: string;
  refreshToken: string;
  accessExpiresAt: number; // ms epoch
  refreshExpiresAt: number; // ms epoch
  clientId: string;
  /** Optional daemon instance_id verified from `/health` to prevent cross-instance token re-association. */
  instanceId?: string;
}

export interface LoadDeviceSessionOptions {
  /** Verified `/health` `instance_id` of `serverUrl` when re-associating across sibling endpoints. */
  expectedInstanceId?: string | null;
}

export type CloudRefreshOutcome = 'ok' | 'transient_error' | 'revoked' | 'no_refresh_token';
let lastCloudRefreshOutcome: CloudRefreshOutcome = 'ok';

export class CloudSyncAuthExpiredError extends Error {
  readonly code = 'CLOUD_SYNC_AUTH_EXPIRED';
  constructor(
    message = 'Google Drive session expired (HTTP 401 Unauthorized) — sign in again to resume sync.'
  ) {
    super(message);
    this.name = 'CloudSyncAuthExpiredError';
  }
}

export function getLastCloudRefreshOutcome(): CloudRefreshOutcome {
  return lastCloudRefreshOutcome;
}

export function resetCloudRefreshOutcome(): void {
  lastCloudRefreshOutcome = 'ok';
}

export function markCloudRefreshTransientError(): void {
  if (lastCloudRefreshOutcome !== 'revoked') {
    lastCloudRefreshOutcome = 'transient_error';
  }
}

/**
 * Safely decodes the `exp` claim (in milliseconds epoch) of a JWT without external deps.
 */
export function getJwtExpMs(token?: string | null): number | null {
  if (!token) return null;
  const parts = token.trim().split('.');
  if (parts.length !== 3) return null;
  try {
    const b64 = parts[1].replace(/-/g, '+').replace(/_/g, '/');
    const pad = b64.length % 4 === 0 ? '' : '='.repeat(4 - (b64.length % 4));
    const decoded = atob(b64 + pad);
    const payload = JSON.parse(decoded) as { exp?: unknown };
    if (typeof payload.exp === 'number' && Number.isFinite(payload.exp)) {
      return payload.exp * 1000;
    }
  } catch {
    // ignore malformed JWT
  }
  return null;
}

function normalizeServerOrigin(url: string): string {
  const trimmed = url.trim().replace(/\/+$/, '');
  if (!trimmed) return '';
  try {
    return new URL(trimmed).origin.toLowerCase();
  } catch {
    return trimmed.toLowerCase();
  }
}

function loadDeviceSessionMap(): Record<string, DeviceSessionRecord> {
  try {
    const raw = localStorage.getItem(DEVICE_SESSIONS_KEY);
    if (!raw) return {};
    const parsed = JSON.parse(raw) as Record<string, DeviceSessionRecord>;
    return parsed && typeof parsed === 'object' ? parsed : {};
  } catch {
    return {};
  }
}

function saveDeviceSessionMap(map: Record<string, DeviceSessionRecord>): void {
  try {
    localStorage.setItem(DEVICE_SESSIONS_KEY, JSON.stringify(map));
  } catch {
    // ignore storage errors
  }
  void durableStorage.setMetaValue(DEVICE_SESSIONS_KEY, map).catch(() => {});
}

function isLoopbackOrigin(origin: string): boolean {
  try {
    const h = new URL(origin).hostname.toLowerCase().replace(/^\[|\]$/g, '');
    return h === 'localhost' || h === '127.0.0.1' || h === '::1';
  } catch {
    return false;
  }
}

export function loadDeviceSession(
  serverUrl: string,
  fallbackUrls?: readonly string[],
  opts?: LoadDeviceSessionOptions
): DeviceSessionRecord | null {
  const origin = normalizeServerOrigin(serverUrl);
  if (!origin) return null;
  const map = loadDeviceSessionMap();
  const hasExpectedInstance = opts !== undefined && 'expectedInstanceId' in opts;
  const expectedInstance = opts?.expectedInstanceId?.trim() || '';

  const direct = Object.prototype.hasOwnProperty.call(map, origin) ? map[origin] : undefined;
  if (direct && direct.accessToken && direct.refreshToken) {
    if (expectedInstance && direct.instanceId && direct.instanceId !== expectedInstance) {
      return null;
    }
    return direct;
  }
  if (fallbackUrls && fallbackUrls.length > 0 && isSafeBearerEndpoint(serverUrl)) {
    const targetIsLoopback = isLoopbackOrigin(origin);
    for (const candidate of fallbackUrls) {
      const altOrigin = normalizeServerOrigin(candidate);
      if (!altOrigin || altOrigin === origin) continue;
      // Never re-associate between loopback and non-loopback origins.
      if (isLoopbackOrigin(altOrigin) !== targetIsLoopback) continue;
      const alt = Object.prototype.hasOwnProperty.call(map, altOrigin) ? map[altOrigin] : undefined;
      if (!alt || !alt.accessToken || !alt.refreshToken) continue;
      // When instance identity is known on either side, require an exact match before
      // re-associating a rotating device session onto a different origin.
      if (alt.instanceId) {
        if (hasExpectedInstance) {
          if (!expectedInstance || alt.instanceId !== expectedInstance) continue;
        }
      }
      const reassociated: DeviceSessionRecord = {
        ...alt,
        serverOrigin: origin,
        ...(expectedInstance ? { instanceId: expectedInstance } : {}),
      };
      map[origin] = reassociated;
      saveDeviceSessionMap(map);
      return reassociated;
    }
  }
  return null;
}

export function saveDeviceSession(serverUrl: string, rec: DeviceSessionRecord): void {
  const origin = normalizeServerOrigin(serverUrl);
  if (!origin) return;
  const map = loadDeviceSessionMap();
  map[origin] = { ...rec, serverOrigin: origin };
  // Keep any sibling LAN/Tailscale origin entries sharing the same sessionId synchronized
  // so rotating a single-use refresh token on Tailscale never leaves a stale token under LAN.
  if (rec.sessionId) {
    for (const [key, existing] of Object.entries(map)) {
      if (key !== origin && existing?.sessionId === rec.sessionId) {
        map[key] = { ...rec, serverOrigin: key };
      }
    }
  }
  saveDeviceSessionMap(map);
}

export function clearDeviceSession(serverUrl: string): void {
  const origin = normalizeServerOrigin(serverUrl);
  if (!origin) return;
  const map = loadDeviceSessionMap();
  if (origin in map) {
    const removedSessionId = map[origin]?.sessionId;
    delete map[origin];
    if (removedSessionId) {
      for (const [key, existing] of Object.entries(map)) {
        if (existing?.sessionId === removedSessionId) {
          delete map[key];
        }
      }
    }
    saveDeviceSessionMap(map);
  }
}

export function clearAllDeviceSessions(): void {
  try {
    localStorage.removeItem(DEVICE_SESSIONS_KEY);
  } catch {
    // ignore
  }
  void durableStorage.deleteMetaValue(DEVICE_SESSIONS_KEY).catch(() => {});
}

export async function hydrateAuthSessionsFromDurableStorage(): Promise<CloudSyncSession | null> {
  let cloud = loadCloudSyncSession();
  if (!cloud) {
    const backed = await durableStorage.getMetaValue<CloudSyncSession>(CLOUD_SESSION_KEY).catch(() => null);
    if (backed && (backed.accessToken || backed.refreshToken)) {
      saveCloudSyncSession(backed);
      cloud = backed;
    }
  }
  const existingDevMap = loadDeviceSessionMap();
  if (Object.keys(existingDevMap).length === 0) {
    const backedDev = await durableStorage
      .getMetaValue<Record<string, DeviceSessionRecord>>(DEVICE_SESSIONS_KEY)
      .catch(() => null);
    if (backedDev && Object.keys(backedDev).length > 0) {
      saveDeviceSessionMap(backedDev);
    }
  }
  return cloud;
}

const deviceRefreshInFlight = new Map<string, Promise<DeviceSessionRecord | null>>();

/**
 * Enrolls a long-lived rotating device session (`mdk_ds_` 24h access + `mdk_dr_` 30d single-use
 * rotating refresh) on an OIDC-protected daemon using an already-verified Google ID token.
 * Safe no-op on older daemons (404) or non-HTTPS remote endpoints.
 */
export async function enrollDeviceSession(
  serverUrl: string,
  oidcBearerToken: string,
  clientId: string,
  deviceName: string,
  fallbackUrls?: readonly string[],
  instanceId?: string | null
): Promise<DeviceSessionRecord | null> {
  const base = serverUrl.trim().replace(/\/+$/, '');
  const tok = oidcBearerToken.trim();
  if (!base || !tok || !isSafeBearerEndpoint(base)) return null;
  // Already have a healthy non-expiring device session for this server (or a sibling LAN/Tailscale endpoint)
  const existing = loadDeviceSession(
    base,
    fallbackUrls,
    instanceId !== undefined ? { expectedInstanceId: instanceId } : undefined
  );
  if (existing && existing.refreshExpiresAt - Date.now() > 7 * 24 * 3600 * 1000) {
    return existing;
  }
  try {
    const ctrl = new AbortController();
    const tid = setTimeout(() => ctrl.abort(), 10_000);
    const resp = await transportAwareFetch(
      `${base}/api/v1/auth/device-session`,
      {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          Accept: 'application/json',
          Authorization: `Bearer ${tok}`,
        },
        body: JSON.stringify({
          client_id: clientId,
          device_name: deviceName,
        }),
        signal: ctrl.signal,
      },
      10_000
    ).finally(() => clearTimeout(tid));
    if (!resp.ok) return null;
    const data = (await resp.json().catch(() => null)) as {
      ok?: boolean;
      session_id?: string;
      instance_id?: string;
      access_token?: string;
      refresh_token?: string;
      expires_in?: number;
      refresh_expires_in?: number;
      expires_at?: number;
      refresh_expires_at?: number;
    } | null;
    if (!data?.ok || !data.access_token || !data.refresh_token) return null;
    const now = Date.now();
    const resolvedInstanceId =
      (typeof data.instance_id === 'string' && data.instance_id.trim()) ||
      (typeof instanceId === 'string' && instanceId.trim()) ||
      undefined;
    const rec: DeviceSessionRecord = {
      serverOrigin: normalizeServerOrigin(base),
      sessionId: data.session_id || '',
      accessToken: data.access_token,
      refreshToken: data.refresh_token,
      accessExpiresAt: data.expires_at ? data.expires_at * 1000 : now + (data.expires_in ?? 86400) * 1000,
      refreshExpiresAt: data.refresh_expires_at
        ? data.refresh_expires_at * 1000
        : now + (data.refresh_expires_in ?? 30 * 86400) * 1000,
      clientId,
      ...(resolvedInstanceId ? { instanceId: resolvedInstanceId } : {}),
    };
    saveDeviceSession(base, rec);
    return rec;
  } catch {
    return null;
  }
}

/**
 * Rotates a stored `mdk_dr_...` refresh token for a fresh `mdk_ds_...` 24h access token directly
 * against the daemon (works on LAN/Tailscale even without public internet or auth broker!).
 */
export async function refreshDeviceSession(
  serverUrl: string,
  clientId: string,
  force = false,
  fallbackUrls?: readonly string[]
): Promise<DeviceSessionRecord | null> {
  const base = serverUrl.trim().replace(/\/+$/, '');
  const origin = normalizeServerOrigin(base);
  if (!origin || !isSafeBearerEndpoint(base)) return null;
  const current = loadDeviceSession(base, fallbackUrls);
  if (!current) return null;
  const now = Date.now();
  if (!force && current.accessExpiresAt - now > DEVICE_SESSION_REFRESH_MARGIN_MS) {
    return current;
  }
  if (current.refreshExpiresAt <= now) {
    clearDeviceSession(base);
    return null;
  }
  const existingFlight = deviceRefreshInFlight.get(origin);
  if (existingFlight) return existingFlight;

  const task = (async (): Promise<DeviceSessionRecord | null> => {
    // Single-use rotating refresh tokens (`mdk_dr_`) MUST NOT be blindly retried after a
    // post-send transport drop (replaying a rotated token triggers family reuse revocation).
    try {
      const ctrl = new AbortController();
      const tid = setTimeout(() => ctrl.abort(), 12_000);
      const resp = await transportAwareFetch(
        `${base}/api/v1/auth/device-session/refresh`,
        {
          method: 'POST',
          headers: {
            'Content-Type': 'application/json',
            Accept: 'application/json',
          },
          body: JSON.stringify({
            refresh_token: current.refreshToken,
            client_id: clientId || current.clientId,
          }),
          signal: ctrl.signal,
        },
        12_000
      ).finally(() => clearTimeout(tid));
      if (resp.status === 401 || resp.status === 403) {
        // Guard against station Wi-Fi captive portals returning HTML 401/403: only clear the
        // 30-day device session when the response is a genuine JSON auth rejection from MetroDeck.
        const ct = resp.headers.get('content-type') || '';
        const errBody = ct.includes('json')
          ? ((await resp.json().catch(() => null)) as { ok?: boolean; error?: string } | null)
          : null;
        if (errBody && (errBody.ok === false || typeof errBody.error === 'string')) {
          clearDeviceSession(base);
        }
        return null;
      }
      if (!resp.ok) {
        markCloudRefreshTransientError();
        return null;
      }
      const data = (await resp.json().catch(() => null)) as {
        ok?: boolean;
        session_id?: string;
        access_token?: string;
        refresh_token?: string;
        expires_in?: number;
        refresh_expires_in?: number;
        expires_at?: number;
        refresh_expires_at?: number;
      } | null;
      if (!data?.ok || !data.access_token || !data.refresh_token) return null;
      const ts = Date.now();
      const next: DeviceSessionRecord = {
        serverOrigin: origin,
        sessionId: data.session_id || current.sessionId,
        accessToken: data.access_token,
        refreshToken: data.refresh_token,
        accessExpiresAt: data.expires_at ? data.expires_at * 1000 : ts + (data.expires_in ?? 86400) * 1000,
        refreshExpiresAt: data.refresh_expires_at
          ? data.refresh_expires_at * 1000
          : ts + (data.refresh_expires_in ?? 30 * 86400) * 1000,
        clientId: clientId || current.clientId,
        ...(current.instanceId ? { instanceId: current.instanceId } : {}),
      };
      saveDeviceSession(base, next);
      return next;
    } catch {
      markCloudRefreshTransientError();
      return null;
    }
  })().finally(() => {
    deviceRefreshInFlight.delete(origin);
  });

  deviceRefreshInFlight.set(origin, task);
  return task;
}

export async function revokeDeviceSession(
  serverUrl: string,
  fallbackUrls?: readonly string[]
): Promise<void> {
  const base = serverUrl.trim().replace(/\/+$/, '');
  const rec = loadDeviceSession(base, fallbackUrls);
  clearDeviceSession(base);
  if (!rec || !base || !isSafeBearerEndpoint(base)) return;
  try {
    await transportAwareFetch(
      `${base}/api/v1/auth/device-session/revoke`,
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          refresh_token: rec.refreshToken,
          access_token: rec.accessToken,
        }),
      },
      10_000
    );
  } catch {
    // best-effort revoke
  }
}

export interface CloudSyncSession {
  schemaVersion?: number;
  provider: 'google';
  accessToken: string;
  refreshToken?: string;
  idToken?: string;
  expiresAt: number;
  email?: string;
  displayName?: string;
  fileId?: string;
  lastCloudSyncAt?: string;
}

type CloudSessionRefreshListener = (session: CloudSyncSession, prevIdToken?: string) => void;
const cloudSessionRefreshListeners = new Set<CloudSessionRefreshListener>();

export function onCloudSessionRefreshed(listener: CloudSessionRefreshListener): () => void {
  cloudSessionRefreshListeners.add(listener);
  return () => {
    cloudSessionRefreshListeners.delete(listener);
  };
}

function syncPersistedOidcAuthToken(nextIdToken: string, prevSession: CloudSyncSession): void {
  try {
    const raw = localStorage.getItem(SETTINGS_STORAGE_KEY);
    if (!raw) return;
    const parsed = JSON.parse(raw) as { authToken?: string } & Record<string, unknown>;
    const current = typeof parsed.authToken === 'string' ? parsed.authToken.trim() : '';
    // Never clobber an active rotating device session token (`mdk_ds_...`) with a shorter-lived Google JWT
    if (current.startsWith('mdk_ds_')) return;
    const isOidcLike =
      !current ||
      current === prevSession.idToken ||
      current === prevSession.accessToken ||
      current.startsWith('eyJ');
    if (isOidcLike && current !== nextIdToken) {
      parsed.authToken = nextIdToken;
      localStorage.setItem(SETTINGS_STORAGE_KEY, JSON.stringify(parsed));
    }
  } catch {
    // ignore storage failure
  }
}

export function loadCloudSyncSession(): CloudSyncSession | null {
  try {
    const raw = localStorage.getItem(CLOUD_SESSION_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as Partial<CloudSyncSession>;
    if (!parsed.accessToken && !parsed.refreshToken) return null;
    return {
      schemaVersion: CLOUD_SESSION_SCHEMA_VERSION,
      provider: 'google',
      accessToken: parsed.accessToken ?? '',
      refreshToken: parsed.refreshToken,
      idToken: parsed.idToken,
      expiresAt: typeof parsed.expiresAt === 'number' ? parsed.expiresAt : 0,
      email: parsed.email,
      displayName: parsed.displayName,
      fileId: parsed.fileId,
      lastCloudSyncAt: parsed.lastCloudSyncAt,
    };
  } catch {
    return null;
  }
}

export function saveCloudSyncSession(session: CloudSyncSession): void {
  const payload = { ...session, schemaVersion: CLOUD_SESSION_SCHEMA_VERSION };
  if (payload.accessToken && payload.expiresAt > Date.now()) {
    lastCloudRefreshOutcome = 'ok';
  }
  try {
    localStorage.setItem(CLOUD_SESSION_KEY, JSON.stringify(payload));
  } catch {
    // ignore storage failure
  }
  // Mirror to IndexedDB so Android WebView localStorage eviction never logs the user out
  void durableStorage.setMetaValue(CLOUD_SESSION_KEY, payload).catch(() => {});
}

export function clearCloudSyncSession(): void {
  lastCloudRefreshOutcome = 'ok';
  try {
    localStorage.removeItem(CLOUD_SESSION_KEY);
    localStorage.removeItem(CACHED_BUNDLE_KEY);
  } catch {
    // ignore
  }
  void durableStorage.deleteMetaValue(CLOUD_SESSION_KEY).catch(() => {});
}

/**
 * Forward-migrates legacy v0/v1 SetupSyncBundle payloads (cached locally or downloaded from
 * Google Drive appDataFolder) to `SETUP_BUNDLE_SCHEMA_VERSION`.
 */
export function migrateSetupSyncBundle(raw: unknown): SetupSyncBundle | null {
  if (!raw || typeof raw !== 'object') return null;
  const obj = { ...(raw as Record<string, unknown>) };
  const origVer = typeof obj.schema_version === 'number' ? obj.schema_version : 1;
  if (origVer > SETUP_BUNDLE_SCHEMA_VERSION) {
    return null;
  }
  if (!Array.isArray(obj.secrets) && Array.isArray(obj.project_secrets)) {
    obj.secrets = obj.project_secrets;
  }
  // Remove legacy alias so canonical v2 bundles never carry duplicate `secrets` + `project_secrets`.
  if ('project_secrets' in obj && Array.isArray(obj.secrets)) {
    delete obj.project_secrets;
  }
  obj.schema_version = SETUP_BUNDLE_SCHEMA_VERSION;
  return obj as unknown as SetupSyncBundle;
}

export function loadCachedDriveBundle(): SetupSyncBundle | null {
  try {
    const raw = localStorage.getItem(CACHED_BUNDLE_KEY);
    if (!raw) return null;
    return migrateSetupSyncBundle(JSON.parse(raw));
  } catch {
    return null;
  }
}

export function saveCachedDriveBundle(bundle: SetupSyncBundle): void {
  try {
    const versioned: SetupSyncBundle = {
      ...bundle,
      schema_version: SETUP_BUNDLE_SCHEMA_VERSION,
    };
    localStorage.setItem(CACHED_BUNDLE_KEY, JSON.stringify(versioned));
  } catch {
    // ignore
  }
}

export async function fetchGoogleUserInfo(
  accessToken: string
): Promise<{ email?: string; name?: string; sub?: string } | null> {
  try {
    const resp = await fetch('https://www.googleapis.com/oauth2/v3/userinfo', {
      headers: { Authorization: `Bearer ${accessToken}` },
    });
    if (!resp.ok) return null;
    return (await resp.json()) as { email?: string; name?: string; sub?: string };
  } catch {
    return null;
  }
}

let refreshInFlight: Promise<CloudSyncSession | null> | null = null;

/**
 * Returns a fresh Google OAuth access & ID token, auto-refreshing via the stateless
 * `metrodeck-auth` broker whenever within 10 minutes of expiry (checking both `expiresAt`
 * and the JWT `exp` claim of `idToken`) or forced.
 * Deduplicates concurrent refresh calls, retries once on transient network/Doze hiccups,
 * and never returns an already-expired token on failure.
 */
export async function getFreshCloudSession(
  forceRefresh = false,
  brokerUrl = DEFAULT_AUTH_BROKER_URL
): Promise<CloudSyncSession | null> {
  const session = loadCloudSyncSession();
  if (!session) {
    lastCloudRefreshOutcome = 'no_refresh_token';
    return null;
  }

  const now = Date.now();
  const idExpMs = getJwtExpMs(session.idToken);
  const effectiveExpMs =
    idExpMs !== null && session.expiresAt > 0
      ? Math.min(session.expiresAt, idExpMs)
      : idExpMs ?? session.expiresAt;
  const isExpired = !session.accessToken || effectiveExpMs <= now;
  const needsRefresh =
    forceRefresh || isExpired || effectiveExpMs - now < PROACTIVE_REFRESH_MARGIN_MS;
  if (!needsRefresh) {
    lastCloudRefreshOutcome = 'ok';
    return session;
  }

  if (!session.refreshToken) {
    lastCloudRefreshOutcome = isExpired ? 'no_refresh_token' : 'ok';
    return !isExpired && session.accessToken ? session : null;
  }

  if (refreshInFlight) {
    return refreshInFlight;
  }

  refreshInFlight = (async (): Promise<CloudSyncSession | null> => {
    for (let attempt = 0; attempt < 2; attempt++) {
      try {
        const controller = new AbortController();
        const tid = setTimeout(() => controller.abort(), 6_000);
        const resp = await fetch(`${brokerUrl.replace(/\/+$/, '')}/v1/oauth/google/refresh`, {
          method: 'POST',
          headers: {
            'Content-Type': 'application/json',
            Accept: 'application/json',
          },
          body: JSON.stringify({ refresh_token: session.refreshToken }),
          signal: controller.signal,
        }).finally(() => clearTimeout(tid));

        if (!resp.ok) {
          const errText = await resp.text().catch(() => '');
          const isRevoked =
            (resp.status === 400 || resp.status === 401) &&
            (/invalid_grant|unauthorized_client|invalid_token|token_expired|revoked|expired|unauthorized|refresh_failed|deleted_client|re-?auth/i.test(
              errText
            ) ||
              (resp.status === 401 &&
                (!errText.trim() || /"ok"\s*:\s*false|"error"\s*:/i.test(errText))));
          if (isRevoked) {
            lastCloudRefreshOutcome = 'revoked';
            return !isExpired && !forceRefresh && session.accessToken ? session : null;
          }
          lastCloudRefreshOutcome = 'transient_error';
          if (attempt === 0) {
            await new Promise((r) => setTimeout(r, 600));
            continue;
          }
          return !isExpired && !forceRefresh && session.accessToken ? session : null;
        }
        const data = (await resp.json()) as {
          access_token?: string;
          refresh_token?: string;
          id_token?: string;
          expires_in?: number;
        };
        if (data.access_token) {
          const nextIdToken = data.id_token || session.idToken;
          const nextIdExp = getJwtExpMs(nextIdToken);
          const accessExp = Date.now() + (data.expires_in ?? 3500) * 1000;
          const updated: CloudSyncSession = {
            ...session,
            accessToken: data.access_token,
            refreshToken: data.refresh_token || session.refreshToken,
            idToken: nextIdToken,
            expiresAt: nextIdExp ? Math.min(accessExp, nextIdExp) : accessExp,
          };
          saveCloudSyncSession(updated);
          if (data.id_token && updated.idToken) {
            syncPersistedOidcAuthToken(updated.idToken, session);
          }
          lastCloudRefreshOutcome = 'ok';
          for (const listener of cloudSessionRefreshListeners) {
            try {
              listener(updated, session.idToken);
            } catch {
              // ignore listener errors
            }
          }
          return updated;
        }
      } catch {
        lastCloudRefreshOutcome = 'transient_error';
        if (attempt === 0) {
          await new Promise((r) => setTimeout(r, 600));
          continue;
        }
      }
    }
    return !isExpired && !forceRefresh && session.accessToken ? session : null;
  })().finally(() => {
    refreshInFlight = null;
  });

  return refreshInFlight;
}

/**
 * Pulls `metrodeck-portable-bundle.json` directly from Google Drive `appDataFolder`,
 * automatically refreshing the token once on HTTP 401 and caching locally for offline use.
 */
export async function pullDriveBundleDirect(): Promise<{
  bundle: SetupSyncBundle;
  fileId: string;
  session: CloudSyncSession;
}> {
  let session = await getFreshCloudSession(false);
  if (!session?.accessToken) {
    if (lastCloudRefreshOutcome === 'revoked' || lastCloudRefreshOutcome === 'no_refresh_token') {
      throw new CloudSyncAuthExpiredError();
    }
    throw new Error('Not signed in to Google Drive sync.');
  }

  try {
    const { bundle, fileId } = await fetchGoogleDriveSyncBundle(session.accessToken);
    const updated: CloudSyncSession = {
      ...session,
      fileId,
      lastCloudSyncAt: new Date().toISOString(),
    };
    saveCloudSyncSession(updated);
    saveCachedDriveBundle(bundle);
    return { bundle, fileId, session: updated };
  } catch (err) {
    if (err instanceof DesktopNotSetUpError) throw err;
    const msg = err instanceof Error ? err.message : String(err);
    if (msg.includes('401')) {
      if (session.refreshToken) {
        session = await getFreshCloudSession(true);
        if (session?.accessToken) {
          try {
            const { bundle, fileId } = await fetchGoogleDriveSyncBundle(session.accessToken);
            const updated: CloudSyncSession = {
              ...session,
              fileId,
              lastCloudSyncAt: new Date().toISOString(),
            };
            saveCloudSyncSession(updated);
            saveCachedDriveBundle(bundle);
            return { bundle, fileId, session: updated };
          } catch (retryErr) {
            if (retryErr instanceof DesktopNotSetUpError) throw retryErr;
            const retryMsg = retryErr instanceof Error ? retryErr.message : String(retryErr);
            if (retryMsg.includes('401')) {
              lastCloudRefreshOutcome = 'revoked';
              throw new CloudSyncAuthExpiredError();
            }
            throw retryErr;
          }
        }
        if (lastCloudRefreshOutcome === 'revoked' || lastCloudRefreshOutcome === 'no_refresh_token') {
          throw new CloudSyncAuthExpiredError();
        }
      } else {
        lastCloudRefreshOutcome = 'no_refresh_token';
        throw new CloudSyncAuthExpiredError();
      }
    }
    throw err;
  }
}

const CLIENT_SECRET_SCAN_PATTERNS: ReadonlyArray<{ pattern: string | RegExp; label: string }> = [
  { pattern: 'ghp_', label: 'GitHub personal access token' },
  { pattern: 'gho_', label: 'GitHub OAuth token' },
  { pattern: 'github_pat_', label: 'GitHub fine-grained PAT' },
  { pattern: 'glpat-', label: 'GitLab personal access token' },
  { pattern: 'sk-ant-', label: 'Anthropic API key' },
  { pattern: 'sk-proj-', label: 'OpenAI project API key' },
  { pattern: /\bsk-(?:live|test)_[A-Za-z0-9]{16,}/, label: 'Stripe secret key' },
  { pattern: /\b(?:AKIA|ASIA)[0-9A-Z]{16}\b/, label: 'AWS access key ID' },
  { pattern: /\bxox[baprs]-[0-9A-Za-z-]{10,}/, label: 'Slack token' },
  { pattern: 'AIzaSy', label: 'Google API key' },
  { pattern: 'BEGIN PRIVATE KEY', label: 'PEM private key' },
  { pattern: 'BEGIN RSA PRIVATE KEY', label: 'RSA private key' },
  { pattern: 'BEGIN EC PRIVATE KEY', label: 'EC private key' },
  { pattern: 'BEGIN OPENSSH PRIVATE KEY', label: 'OpenSSH private key' },
  { pattern: 'BEGIN PGP PRIVATE KEY BLOCK', label: 'PGP private key' },
  { pattern: 'aei_', label: 'Raw Infra pairing token' },
  { pattern: 'mdk_ds_', label: 'MetroDeck device session token' },
  { pattern: 'mdk_dr_', label: 'MetroDeck device refresh token' },
  { pattern: 'mdk_irt_', label: 'MetroDeck infra bootstrap token' },
  { pattern: '"access_token"', label: 'OAuth access_token field' },
  { pattern: '"refresh_token"', label: 'OAuth refresh_token field' },
];

/**
 * Client-side secret-leak guard mirroring server `storage_sync::scan_for_secrets`.
 * Blocks accidental upload of raw private keys, cloud/API tokens, or OAuth credentials to Drive.
 */
export function scanPayloadForSecrets(content: string): void {
  for (const { pattern, label } of CLIENT_SECRET_SCAN_PATTERNS) {
    const matched =
      typeof pattern === 'string' ? content.includes(pattern) : pattern.test(content);
    if (matched) {
      throw new Error(
        `Cloud sync blocked by secret-leak guard: detected potential ${label}. Remove raw credentials from notes or settings before syncing.`
      );
    }
  }
}

async function findExistingDriveFileId(accessToken: string): Promise<string | null> {
  const listUrl = `https://www.googleapis.com/drive/v3/files?spaces=appDataFolder&q=name%3D%27${GOOGLE_DRIVE_BUNDLE_NAME}%27&orderBy=modifiedTime%20desc&fields=files(id,modifiedTime)`;
  const resp = await fetch(listUrl, {
    headers: { Authorization: `Bearer ${accessToken}` },
  });
  if (!resp.ok) {
    throw new Error(`Google Drive list failed (HTTP ${resp.status})`);
  }
  const json = (await resp.json()) as { files?: Array<{ id: string }> };
  return json.files?.[0]?.id ?? null;
}

/**
 * Writes the secret-free `SetupSyncBundle` directly to Google Drive `appDataFolder`
 * (creating `metrodeck-portable-bundle.json` if needed, or updating it in place).
 */
export async function pushDriveBundleDirect(
  bundle: SetupSyncBundle
): Promise<{ fileId: string; syncedAt: string }> {
  const serializedBundle = JSON.stringify(bundle, null, 2);
  scanPayloadForSecrets(serializedBundle);

  saveCachedDriveBundle(bundle);

  let session = await getFreshCloudSession(false);
  if (!session?.accessToken) {
    if (lastCloudRefreshOutcome === 'revoked' || lastCloudRefreshOutcome === 'no_refresh_token') {
      throw new CloudSyncAuthExpiredError();
    }
    throw new Error('Not signed in to Google Drive sync.');
  }

  const doUpload = async (tok: string, existingId?: string): Promise<string> => {
    const fileId = existingId || (await findExistingDriveFileId(tok));
    const jsonBody = serializedBundle;

    if (fileId) {
      const resp = await fetch(
        `https://www.googleapis.com/upload/drive/v3/files/${encodeURIComponent(fileId)}?uploadType=media`,
        {
          method: 'PATCH',
          headers: {
            Authorization: `Bearer ${tok}`,
            'Content-Type': 'application/json; charset=UTF-8',
          },
          body: jsonBody,
        }
      );
      if (!resp.ok) {
        throw new Error(`Google Drive update failed (HTTP ${resp.status})`);
      }
      return fileId;
    }

    // Create new file inside appDataFolder via multipart/related
    const boundary = `ae_boundary_${Date.now()}`;
    const metadata = JSON.stringify({
      name: GOOGLE_DRIVE_BUNDLE_NAME,
      parents: ['appDataFolder'],
    });
    const multipartBody =
      `--${boundary}\r\n` +
      `Content-Type: application/json; charset=UTF-8\r\n\r\n` +
      `${metadata}\r\n` +
      `--${boundary}\r\n` +
      `Content-Type: application/json; charset=UTF-8\r\n\r\n` +
      `${jsonBody}\r\n` +
      `--${boundary}--`;

    const resp = await fetch(
      'https://www.googleapis.com/upload/drive/v3/files?uploadType=multipart&fields=id',
      {
        method: 'POST',
        headers: {
          Authorization: `Bearer ${tok}`,
          'Content-Type': `multipart/related; boundary=${boundary}`,
        },
        body: multipartBody,
      }
    );
    if (!resp.ok) {
      throw new Error(`Google Drive create failed (HTTP ${resp.status})`);
    }
    const created = (await resp.json()) as { id?: string };
    return created.id ?? '';
  };

  let finalId: string;
  try {
    finalId = await doUpload(session.accessToken, session.fileId);
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    if (msg.includes('401')) {
      if (session.refreshToken) {
        session = await getFreshCloudSession(true);
        if (!session?.accessToken) {
          if (lastCloudRefreshOutcome === 'revoked' || lastCloudRefreshOutcome === 'no_refresh_token') {
            throw new CloudSyncAuthExpiredError();
          }
          throw err;
        }
        try {
          finalId = await doUpload(session.accessToken, session.fileId);
        } catch (retryErr) {
          const retryMsg = retryErr instanceof Error ? retryErr.message : String(retryErr);
          if (retryMsg.includes('404')) {
            finalId = await doUpload(session.accessToken, undefined);
          } else if (retryMsg.includes('401')) {
            lastCloudRefreshOutcome = 'revoked';
            throw new CloudSyncAuthExpiredError();
          } else {
            throw retryErr;
          }
        }
      } else {
        lastCloudRefreshOutcome = 'no_refresh_token';
        throw new CloudSyncAuthExpiredError();
      }
    } else if (msg.includes('404')) {
      // Stale cached fileId -> re-create
      finalId = await doUpload(session.accessToken, undefined);
    } else {
      throw err;
    }
  }

  const syncedAt = new Date().toISOString();
  saveCloudSyncSession({
    ...session,
    fileId: finalId || session.fileId,
    lastCloudSyncAt: syncedAt,
  });
  return { fileId: finalId, syncedAt };
}

export function createInitialCloudBundle(opts: {
  email?: string;
  displayName?: string;
  clientId: string;
  deviceName: string;
  theme: 'dark' | 'light';
}): SetupSyncBundle {
  const now = new Date().toISOString();
  return {
    schema_version: SETUP_BUNDLE_SCHEMA_VERSION,
    profile: {
      profile_id: `prof_${Date.now().toString(36)}`,
      onboarding_completed: true,
      storage_mode: 'account_sync',
      display_name: opts.displayName || opts.email?.split('@')[0] || 'Operator',
      primary_email: opts.email ?? null,
      cloud_sync_endpoint: 'google_drive:appDataFolder',
      auto_sync_android: true,
      linked_accounts: opts.email
        ? [
            {
              id: `acct_${Date.now().toString(36)}`,
              provider: 'google',
              email: opts.email,
              display_name: opts.displayName || opts.email.split('@')[0] || 'Operator',
              subject: opts.email,
              avatar_url: null,
              linked_at: now,
              is_primary: true,
              has_vault_token: true,
            },
          ]
        : [],
      devices: [
        {
          client_id: opts.clientId,
          device_name: opts.deviceName,
          platform: 'android',
          last_sync_at: now,
        },
      ],
      preferences: {
        project_tab_order: [],
        active_project_id: null,
        theme: opts.theme,
        spawn_yolo_mode: false,
        pinned_project_tabs: true,
        extra: {},
      },
      collab_ready: false,
      sync_revision: 1,
      updated_at: now,
    },
    projects: [],
    managed_infras: [],
    extensions: [],
    tasks: [],
    notes: {},
    secrets: [],
    tombstones: {},
    exported_at: now,
  };
}
