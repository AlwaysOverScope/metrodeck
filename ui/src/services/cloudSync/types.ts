import type { SetupSyncBundle } from '../../types/protocol.ts';

/**
 * Stable identifier for a pluggable client cloud sync provider.
 * Google Drive ships first; Apple iCloud / CloudKit, OneDrive, S3, or custom providers
 * implement the exact same `CloudSyncProvider` interface.
 */
export type CloudSyncProviderId =
  | 'google_drive'
  | 'apple_icloud'
  | 'onedrive'
  | 's3'
  | (string & {});

export interface CloudSyncRemoteStat {
  revision: string | null;
  modifiedAt: string | null;
}

export interface CloudSyncPullResult {
  bundle: SetupSyncBundle;
  revision?: string | null;
  syncedAt: string;
}

export interface CloudSyncPushResult {
  revision?: string | null;
  syncedAt: string;
}

/**
 * Provider-agnostic cloud sync adapter contract used by the client-owned notes/SpecFlow vault
 * and setup bundle sync engine.
 */
export interface CloudSyncProvider {
  readonly id: CloudSyncProviderId;
  readonly label: string;
  /** Returns true when this provider currently has an active user session on this client. */
  isAuthenticated(): boolean;
  /** Optional cheap metadata check (e.g. Drive `modifiedTime` or CloudKit change tag). */
  statRemote?(): Promise<CloudSyncRemoteStat | null>;
  /** Pull the latest remote bundle snapshot from this cloud provider. */
  pullBundle(): Promise<CloudSyncPullResult>;
  /** Push a secret-free merged bundle snapshot to this cloud provider. */
  pushBundle(bundle: SetupSyncBundle): Promise<CloudSyncPushResult>;
}

const providerRegistry = new Map<string, CloudSyncProvider>();
let preferredProviderId: CloudSyncProviderId | null = null;

export function registerCloudSyncProvider(provider: CloudSyncProvider): void {
  providerRegistry.set(provider.id, provider);
}

export function unregisterCloudSyncProvider(id: CloudSyncProviderId): void {
  providerRegistry.delete(id);
}

export function getCloudSyncProvider(id: CloudSyncProviderId): CloudSyncProvider | null {
  return providerRegistry.get(id) ?? null;
}

export function listCloudSyncProviders(): CloudSyncProvider[] {
  return Array.from(providerRegistry.values());
}

export function setPreferredCloudSyncProviderId(id: CloudSyncProviderId | null): void {
  preferredProviderId = id;
}

export function getPreferredCloudSyncProviderId(): CloudSyncProviderId | null {
  return preferredProviderId;
}

/**
 * Resolves the currently active authenticated `CloudSyncProvider`.
 * Prefers `preferredProviderId` if authenticated, otherwise returns the first registered
 * authenticated provider (e.g. `google_drive`, or future `apple_icloud`).
 */
export function getActiveCloudSyncProvider(): CloudSyncProvider | null {
  if (preferredProviderId) {
    const pref = providerRegistry.get(preferredProviderId);
    if (pref?.isAuthenticated()) return pref;
  }
  for (const provider of providerRegistry.values()) {
    if (provider.isAuthenticated()) return provider;
  }
  return null;
}
