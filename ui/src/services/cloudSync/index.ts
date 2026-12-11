import { durableStorage } from '@/services/storage';
import { registerCloudSyncProvider } from './types';
import { googleDriveCloudSyncProvider } from './googleDriveProvider';
import { setClientVaultKVBackend } from './clientNotesVault';

// Wire IndexedDB durable storage backend for client-owned notes/SpecFlow vault.
setClientVaultKVBackend(durableStorage);

// Register built-in cloud providers. Additional providers (e.g. Apple iCloud / CloudKit,
// OneDrive, S3) register via `registerCloudSyncProvider(...)` with zero changes to notes/sync.
registerCloudSyncProvider(googleDriveCloudSyncProvider);

export * from './types';
export * from './mergeBundle';
export * from './clientNotesVault';
export { googleDriveCloudSyncProvider } from './googleDriveProvider';
