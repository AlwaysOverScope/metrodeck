import type { SetupSyncBundle } from '@/types/protocol';
import {
  getFreshCloudSession,
  loadCloudSyncSession,
  pullDriveBundleDirect,
  pushDriveBundleDirect,
} from '@/services/driveSync';
import type {
  CloudSyncProvider,
  CloudSyncPullResult,
  CloudSyncPushResult,
  CloudSyncRemoteStat,
} from './types';

const GOOGLE_DRIVE_BUNDLE_NAME = 'metrodeck-portable-bundle.json';

/**
 * Google Drive `appDataFolder` adapter implementing the provider-agnostic `CloudSyncProvider`
 * contract. Future providers (e.g. Apple iCloud / CloudKit, OneDrive, S3) implement the exact
 * same interface and plug into `registerCloudSyncProvider`.
 */
export const googleDriveCloudSyncProvider: CloudSyncProvider = {
  id: 'google_drive',
  label: 'Google Drive',

  isAuthenticated(): boolean {
    const session = loadCloudSyncSession();
    return Boolean(session && (session.accessToken || session.refreshToken));
  },

  async statRemote(): Promise<CloudSyncRemoteStat | null> {
    const session = await getFreshCloudSession(false);
    if (!session?.accessToken) return null;
    const listUrl = `https://www.googleapis.com/drive/v3/files?spaces=appDataFolder&q=name%3D%27${GOOGLE_DRIVE_BUNDLE_NAME}%27&orderBy=modifiedTime%20desc&fields=files(id,modifiedTime)`;
    const resp = await fetch(listUrl, {
      headers: { Authorization: `Bearer ${session.accessToken}` },
    });
    if (!resp.ok) return null;
    const json = (await resp.json().catch(() => null)) as {
      files?: Array<{ id?: string; modifiedTime?: string }>;
    } | null;
    const first = json?.files?.[0];
    if (!first?.id) return { revision: null, modifiedAt: null };
    const modifiedAt = first.modifiedTime ?? null;
    return {
      revision: `${first.id}:${modifiedAt ?? ''}`,
      modifiedAt,
    };
  },

  async pullBundle(): Promise<CloudSyncPullResult> {
    const { bundle, fileId, session } = await pullDriveBundleDirect();
    return {
      bundle,
      revision: `${fileId}:${bundle.exported_at}`,
      syncedAt: session.lastCloudSyncAt ?? new Date().toISOString(),
    };
  },

  async pushBundle(bundle: SetupSyncBundle): Promise<CloudSyncPushResult> {
    const { fileId, syncedAt } = await pushDriveBundleDirect(bundle);
    return {
      revision: `${fileId}:${bundle.exported_at}`,
      syncedAt,
    };
  },
};
