/**
 * Accounts linked on another device.
 *
 * Why sign-in is required per device (do not "fix" this by syncing tokens):
 * - Claude Code, Codex, Gemini/AGY, GitHub (`gh`) and GitLab (`glab`) sign-ins are OAuth sessions
 *   that the provider issued to one user's CLI on one machine. Provider terms treat those
 *   credentials as personal and non-transferable, and copying a session token to another machine
 *   (or letting several machines share it) can break those terms and can get the account flagged.
 * - Many of these providers rotate refresh tokens: two devices sharing one session invalidate
 *   each other, so a synced copy would stop working anyway.
 * - So MetroDeck syncs only a credential-free stub for each account (name, provider, account
 *   label). The "move integrations to vault" migration skips CLI OAuth logins for the same
 *   reason. On a new device the user signs in again, which gives that device its own session.
 *   API-key integrations are different: the user owns the key and may store it in their vault.
 */

/** The integration fields this module needs (structural, so it stays test-friendly). */
export interface LinkedAccountCandidate {
  id: string;
  name: string;
  /** A provider kind string, or `{ custom: name }` for custom providers. */
  provider: unknown;
  auth_method?: string;
  status: string;
  account_label?: string | null;
  last_verified_at?: string | null;
  metadata?: Record<string, string>;
}

/**
 * True when this account was signed in somewhere (it carries an account label or a past
 * verification time from sync) but is not signed in on this device. Built-in placeholder
 * integrations that were never used have neither, so they are not counted.
 */
export function needsSignInOnThisDevice(intg: LinkedAccountCandidate): boolean {
  if (intg.status === 'connected' || intg.status === 'logging_in') return false;
  // Vault-backed credentials resolve on any device that can read the vault.
  if ((intg.metadata?.external_secret_ref ?? '').trim()) return false;
  // A session that expired on this device is reported as "login expired" instead.
  if (intg.metadata?.auth_expired) return false;
  const label = (intg.account_label ?? '').trim();
  const verified = (intg.last_verified_at ?? '').trim();
  return Boolean(label || verified);
}

/** Accounts from another device that still need a sign-in here, in a stable order. */
export function accountsLinkedElsewhere<T extends LinkedAccountCandidate>(integrations: T[]): T[] {
  return integrations
    .filter(needsSignInOnThisDevice)
    .sort((a, b) => a.name.localeCompare(b.name) || a.id.localeCompare(b.id));
}

/** "1 account was" / "3 accounts were" */
export function linkedElsewhereHeadline(count: number): string {
  return count === 1
    ? '1 account was linked on another device'
    : `${count} accounts were linked on another device`;
}
