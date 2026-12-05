import type { SetupSyncBundle } from '@/types/protocol';
import { DEFAULT_AUTH_BROKER_URL } from './authBroker';
import { DesktopNotSetUpError, fetchGoogleDriveSyncBundle } from './endpointRace';

const GOOGLE_DRIVE_BUNDLE_NAME = 'metrodeck-portable-bundle.json';
const CLOUD_SESSION_KEY = 'ae_cloud_sync_session_v1';
const CACHED_BUNDLE_KEY = 'ae_cached_drive_bundle_v1';
const SETTINGS_STORAGE_KEY = 'metrodeck_settings_v1';
export const CLOUD_SESSION_SCHEMA_VERSION = 2;
export const SETUP_BUNDLE_SCHEMA_VERSION = 2;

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
  try {
    localStorage.setItem(
      CLOUD_SESSION_KEY,
      JSON.stringify({ ...session, schemaVersion: CLOUD_SESSION_SCHEMA_VERSION })
    );
  } catch {
    // ignore storage failure
  }
}

export function clearCloudSyncSession(): void {
  try {
    localStorage.removeItem(CLOUD_SESSION_KEY);
    localStorage.removeItem(CACHED_BUNDLE_KEY);
  } catch {
    // ignore
  }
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
 * Returns a fresh Google OAuth access token, auto-refreshing via the stateless
 * `metrodeck-auth` broker whenever within 2 minutes of expiry or forced.
 * Deduplicates concurrent refresh calls and never returns an already-expired token on failure.
 */
export async function getFreshCloudSession(
  forceRefresh = false,
  brokerUrl = DEFAULT_AUTH_BROKER_URL
): Promise<CloudSyncSession | null> {
  const session = loadCloudSyncSession();
  if (!session) return null;

  const isExpired = !session.accessToken || session.expiresAt <= Date.now();
  const needsRefresh = forceRefresh || isExpired || session.expiresAt - Date.now() < 120_000;
  if (!needsRefresh) {
    return session;
  }

  if (!session.refreshToken) {
    return !isExpired && session.accessToken ? session : null;
  }

  if (refreshInFlight) {
    return refreshInFlight;
  }

  refreshInFlight = (async (): Promise<CloudSyncSession | null> => {
    try {
      const controller = new AbortController();
      const tid = setTimeout(() => controller.abort(), 15_000);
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
        return !isExpired && !forceRefresh && session.accessToken ? session : null;
      }
      const data = (await resp.json()) as {
        access_token?: string;
        refresh_token?: string;
        id_token?: string;
        expires_in?: number;
      };
      if (data.access_token) {
        const updated: CloudSyncSession = {
          ...session,
          accessToken: data.access_token,
          refreshToken: data.refresh_token || session.refreshToken,
          idToken: data.id_token || session.idToken,
          expiresAt: Date.now() + (data.expires_in ?? 3500) * 1000,
        };
        saveCloudSyncSession(updated);
        if (data.id_token && updated.idToken) {
          syncPersistedOidcAuthToken(updated.idToken, session);
        }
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
      // Offline / transient network error: keep non-expired token if still valid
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
    if (msg.includes('401') && session.refreshToken) {
      session = await getFreshCloudSession(true);
      if (session?.accessToken) {
        const { bundle, fileId } = await fetchGoogleDriveSyncBundle(session.accessToken);
        const updated: CloudSyncSession = {
          ...session,
          fileId,
          lastCloudSyncAt: new Date().toISOString(),
        };
        saveCloudSyncSession(updated);
        saveCachedDriveBundle(bundle);
        return { bundle, fileId, session: updated };
      }
    }
    throw err;
  }
}

async function findExistingDriveFileId(accessToken: string): Promise<string | null> {
  const listUrl = `https://www.googleapis.com/drive/v3/files?spaces=appDataFolder&q=name%3D%27${GOOGLE_DRIVE_BUNDLE_NAME}%27&fields=files(id)`;
  const resp = await fetch(listUrl, {
    headers: { Authorization: `Bearer ${accessToken}` },
  });
  if (!resp.ok) return null;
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
  saveCachedDriveBundle(bundle);

  let session = await getFreshCloudSession(false);
  if (!session?.accessToken) {
    throw new Error('Not signed in to Google Drive sync.');
  }

  const doUpload = async (tok: string, existingId?: string): Promise<string> => {
    const fileId = existingId || (await findExistingDriveFileId(tok));
    const jsonBody = JSON.stringify(bundle, null, 2);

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
    if (msg.includes('401') && session.refreshToken) {
      session = await getFreshCloudSession(true);
      if (!session?.accessToken) throw err;
      try {
        finalId = await doUpload(session.accessToken, session.fileId);
      } catch (retryErr) {
        const retryMsg = retryErr instanceof Error ? retryErr.message : String(retryErr);
        if (retryMsg.includes('404')) {
          finalId = await doUpload(session.accessToken, undefined);
        } else {
          throw retryErr;
        }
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
    project_secrets: [],
    tombstones: {},
    exported_at: now,
  };
}
