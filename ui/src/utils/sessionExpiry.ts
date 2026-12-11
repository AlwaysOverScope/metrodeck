/**
 * Pure rules governing when an expired daemon or cloud-sync session must boot the user back
 * to sign-in — without discarding synced projects, notes, or local unsynced changes.
 */

export type CloudRefreshOutcomeLike = 'ok' | 'revoked' | 'no_refresh_token' | 'transient_error';

export interface LinkedAccountLike {
  provider: string;
  is_primary?: boolean;
  has_vault_token?: boolean;
}

export interface AccountProfileLike {
  linked_accounts?: LinkedAccountLike[] | null;
}

/**
 * True when the daemon's primary non-local sync account (e.g. Google Drive) no longer has a
 * valid token in its local 0600 vault (expired, revoked, or cleared).
 */
export function isPrimaryAccountSessionExpired(
  profile: AccountProfileLike | null | undefined
): boolean {
  const accounts = profile?.linked_accounts ?? [];
  if (accounts.length === 0) return false;
  const primary = accounts.find((a) => a.is_primary) ?? accounts[0];
  return Boolean(primary && primary.provider !== 'local' && !primary.has_vault_token);
}

/**
 * Decide whether a 401 reported by `syncEngine` is merely a transient network/Doze hiccup
 * (keep silent) vs a genuine expired/revoked session (must surface `syncAuthExpired = true`).
 *
 * Unlike the older check — which suppressed expiry whenever *any* `localStorage` device-session
 * entry existed or whenever `lastCloudRefreshOutcome !== 'revoked'` — this only suppresses
 * expiry when a refresh genuinely hit a transient network/timeout error or an unexpired rotating
 * device session is still valid.
 */
export function isTransientAuthRefreshMiss({
  authExpired,
  hasUnexpiredDeviceSession,
  hasCloudRefreshToken,
  lastCloudRefreshOutcome,
}: {
  authExpired: boolean;
  hasUnexpiredDeviceSession: boolean;
  hasCloudRefreshToken: boolean;
  lastCloudRefreshOutcome: CloudRefreshOutcomeLike;
}): boolean {
  if (!authExpired) return false;
  if (hasUnexpiredDeviceSession) return true;
  if (hasCloudRefreshToken && lastCloudRefreshOutcome === 'transient_error') return true;
  return false;
}

/**
 * True when the app must boot the user to a non-dismissible Sign-In screen because either:
 * - the connected daemon rejected our bearer/device session (`syncAuthExpired`), OR
 * - the primary cloud-sync account's vault token expired (`primaryAccountExpired`).
 *
 * Intentionally ignores `firstRunDismissed` and applies on both Desktop and Mobile so a
 * mid-session token expiration never leaves the user silently failing to sync.
 */
export function shouldForceSessionReauth({
  showCoreSetup = false,
  initialSyncDone = false,
  syncAuthExpired = false,
  primaryAccountExpired = false,
}: {
  showCoreSetup?: boolean;
  initialSyncDone?: boolean;
  syncAuthExpired?: boolean;
  primaryAccountExpired?: boolean;
}): boolean {
  if (showCoreSetup) return false;
  if (syncAuthExpired) return true;
  return Boolean(initialSyncDone && primaryAccountExpired);
}

/** True when a storage/account sync error indicates an expired or revoked OAuth/OIDC session. */
export function isSessionExpiredSyncError(raw: unknown): boolean {
  const msg = raw instanceof Error ? raw.message : String(raw ?? '');
  return /\b401\b|unauthenticated|unauthorized|session expired|invalid_grant|invalid or expired.*token|missing authorization/i.test(
    msg
  );
}
