import assert from 'node:assert/strict';
import test from 'node:test';

import {
  isPrimaryAccountSessionExpired,
  isSessionExpiredSyncError,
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
  // Healthy session stays in the workspace
  assert.equal(
    shouldForceSessionReauth({
      showCoreSetup: false,
      initialSyncDone: true,
      syncAuthExpired: false,
      primaryAccountExpired: false,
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
