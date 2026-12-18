import assert from 'node:assert/strict';
import test from 'node:test';

import {
  isCloudSessionRefreshExpired,
  isPrimaryAccountSessionExpired,
  isSessionExpiredSyncError,
  isStorageSyncAuthExpired,
  isTransientAuthRefreshMiss,
  shouldForceSessionReauth,
} from '../src/utils/sessionExpiry.ts';

test('isPrimaryAccountSessionExpired detects missing vault token on primary cloud account', () => {
  assert.equal(
    isPrimaryAccountSessionExpired({
      linked_accounts: [{ provider: 'google', is_primary: true, has_vault_token: false }],
    }),
    true
  );
  assert.equal(
    isPrimaryAccountSessionExpired({
      linked_accounts: [{ provider: 'google', is_primary: true, has_vault_token: true }],
    }),
    false
  );
  assert.equal(
    isPrimaryAccountSessionExpired({
      linked_accounts: [{ provider: 'local', is_primary: true, has_vault_token: false }],
    }),
    false
  );
  assert.equal(isPrimaryAccountSessionExpired(null), false);
});

test('isPrimaryAccountSessionExpired also flags Google Drive storage sync auth failures', () => {
  const healthyProfile = {
    linked_accounts: [{ provider: 'google', is_primary: true, has_vault_token: true }],
  };
  assert.equal(
    isPrimaryAccountSessionExpired(healthyProfile, {
      backend: 'google_drive',
      last_sync_status:
        'Google Drive session expired (HTTP 401 Unauthorized) — sign in again to resume sync.',
    }),
    true
  );
  // Non-auth Drive warnings or healthy sync status must NOT trigger re-auth
  assert.equal(
    isPrimaryAccountSessionExpired(healthyProfile, {
      backend: 'google_drive',
      last_sync_status: 'Synced 12 secret-free files to Google Drive appDataFolder',
    }),
    false
  );
  assert.equal(
    isPrimaryAccountSessionExpired(healthyProfile, {
      backend: 'google_drive',
      last_sync_status: 'Google Drive list failed: network timeout',
    }),
    false
  );
  // Local backend never triggers Drive session expiry
  assert.equal(
    isStorageSyncAuthExpired({
      backend: 'local',
      last_sync_status: 'HTTP 401',
    }),
    false
  );
});

test('isCloudSessionRefreshExpired distinguishes permanent revocation from transient errors', () => {
  assert.equal(isCloudSessionRefreshExpired('revoked'), true);
  assert.equal(isCloudSessionRefreshExpired('no_refresh_token'), true);
  assert.equal(isCloudSessionRefreshExpired('transient_error'), false);
  assert.equal(isCloudSessionRefreshExpired('ok'), false);
});

test('isTransientAuthRefreshMiss never suppresses revoked or exhausted sessions', () => {
  // Revoked Google refresh token + no valid device session -> NOT transient (must boot out)
  assert.equal(
    isTransientAuthRefreshMiss({
      authExpired: true,
      hasUnexpiredDeviceSession: false,
      hasCloudRefreshToken: true,
      lastCloudRefreshOutcome: 'revoked',
    }),
    false
  );
  // Stale/missing refresh token -> NOT transient (must boot out)
  assert.equal(
    isTransientAuthRefreshMiss({
      authExpired: true,
      hasUnexpiredDeviceSession: false,
      hasCloudRefreshToken: false,
      lastCloudRefreshOutcome: 'no_refresh_token',
    }),
    false
  );
  // Previous refresh returned 'ok' yet daemon STILL returned 401 -> NOT transient (token rejected)
  assert.equal(
    isTransientAuthRefreshMiss({
      authExpired: true,
      hasUnexpiredDeviceSession: false,
      hasCloudRefreshToken: true,
      lastCloudRefreshOutcome: 'ok',
    }),
    false
  );
  // Genuine network timeout during refresh -> transient (don't flash false sign-in modal)
  assert.equal(
    isTransientAuthRefreshMiss({
      authExpired: true,
      hasUnexpiredDeviceSession: false,
      hasCloudRefreshToken: true,
      lastCloudRefreshOutcome: 'transient_error',
    }),
    true
  );
  // Active unexpired rotating device session -> transient
  assert.equal(
    isTransientAuthRefreshMiss({
      authExpired: true,
      hasUnexpiredDeviceSession: true,
      hasCloudRefreshToken: false,
      lastCloudRefreshOutcome: 'no_refresh_token',
    }),
    true
  );
});

test('shouldForceSessionReauth boots user on either daemon 401 or expired primary cloud token', () => {
  // Daemon 401 boots user even before initialSyncDone or if accountProfile could not load
  assert.equal(
    shouldForceSessionReauth({
      showCoreSetup: false,
      initialSyncDone: false,
      syncAuthExpired: true,
      primaryAccountExpired: false,
    }),
    true
  );
  // Expired Google Drive vault token on daemon boots user after initial sync
  assert.equal(
    shouldForceSessionReauth({
      showCoreSetup: false,
      initialSyncDone: true,
      syncAuthExpired: false,
      primaryAccountExpired: true,
    }),
    true
  );
  // Does not stack over initial local Core installer wizard
  assert.equal(
    shouldForceSessionReauth({
      showCoreSetup: true,
      initialSyncDone: true,
      syncAuthExpired: true,
      primaryAccountExpired: true,
    }),
    false
  );
  // Direct client-side Google Drive OAuth expiry boots user even when local daemon or 30d device session stays healthy
  assert.equal(
    shouldForceSessionReauth({
      showCoreSetup: false,
      initialSyncDone: true,
      syncAuthExpired: false,
      primaryAccountExpired: false,
      cloudSyncAuthExpired: true,
    }),
    true
  );
  // Healthy session stays in the workspace
  assert.equal(
    shouldForceSessionReauth({
      showCoreSetup: false,
      initialSyncDone: true,
      syncAuthExpired: false,
      primaryAccountExpired: false,
      cloudSyncAuthExpired: false,
    }),
    false
  );
});

test('isSessionExpiredSyncError recognizes 401 and Google Drive session-expired responses', () => {
  assert.equal(
    isSessionExpiredSyncError(
      'Google Drive session expired (HTTP 401 Unauthorized) — sign in again to resume sync.'
    ),
    true
  );
  assert.equal(isSessionExpiredSyncError(new Error('HTTP 401: JWT has expired')), true);
  assert.equal(isSessionExpiredSyncError('Network timeout connecting to server'), false);
});

test('isPrimaryAccountSessionExpired only triggers on authoritative live daemon responses, never cloud bundles', () => {
  // Secret-free Google Drive bundles strip vault tokens (has_vault_token: false)
  const bundleProfile = {
    linked_accounts: [{ provider: 'google', is_primary: true, has_vault_token: false }],
  };
  assert.equal(isPrimaryAccountSessionExpired(bundleProfile, null, 'cloud_bundle'), false);
  assert.equal(isPrimaryAccountSessionExpired(bundleProfile, null, null), false);
  assert.equal(isPrimaryAccountSessionExpired(bundleProfile, null, 'daemon'), true);

  // Even with a stale Drive auth error in storageConfig, non-daemon source must not lock out UI
  assert.equal(
    isPrimaryAccountSessionExpired(
      bundleProfile,
      { backend: 'google_drive', last_sync_status: 'HTTP 401 Unauthorized' },
      'cloud_bundle'
    ),
    false
  );
});
