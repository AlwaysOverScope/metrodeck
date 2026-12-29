import { compareSemVer } from '../services/version.ts';

/**
 * Whether to greet this launch with the "What's New" screen.
 *
 * Kept pure and separate from the component because every rule here is a case where showing the
 * screen would be wrong, and those are easier to state as tests than to catch by restarting the
 * app a dozen times.
 */

export interface WhatsNewInput {
  /** Version now running, as reported by the daemon. */
  currentVersion?: string | null;
  /** Version this device last showed (or silently recorded) the screen for. */
  lastSeenVersion?: string | null;
  /** The user ticked "don't show this again". */
  optOut?: boolean;
  /** Release notes / changelog excerpt for the running version. */
  notes?: string | null;
  /**
   * This session has started an update or a restart and is about to be replaced.
   *
   * The restart sequence refreshes the update status AFTER the new daemon comes up but BEFORE
   * the app relaunches, so for a moment the still-running page sees the new version and opened
   * the changelog right then — before the restart, and then threw it away. It also recorded the
   * version as seen, so the screen never appeared at the moment it was meant to.
   */
  restartPending?: boolean;
}

export interface WhatsNewDecision {
  show: boolean;
  /**
   * Version to store as seen, or `null` to leave the stored value alone.
   *
   * Recorded even when the screen is NOT shown, so a first run or an opted-out upgrade cannot
   * surface an old changelog later — on the next real upgrade, or the moment the user turns the
   * setting back on.
   */
  recordSeen: string | null;
}

const NOTHING: WhatsNewDecision = { show: false, recordSeen: null };

export interface WhatsNewSourceInput {
  daemonVersion?: string | null;
  daemonNotes?: string | null;
  appVersion?: string | null;
  appNotes?: string | null;
}

export interface WhatsNewResolvedContent {
  version: string | null;
  notes: string | null;
}

/**
 * Resolve which version + notes the "What's New" modal should consider.
 *
 * Always anchor the version to THIS client build (`appVersion`) when available so connecting to
 * a newer remote daemon never triggers a false "What's New" popup on an un-updated app (or burns
 * `lastSeenWhatsNewVersion` before the user actually updates this client):
 * - When `appVersion === daemonVersion`, prefer the daemon's `changelog_excerpt` if present and
 *   fall back to the app's compiled-in `appNotes`.
 * - When `appVersion !== daemonVersion` (either this client updated ahead of the daemon, or a
 *   remote daemon updated while this client has not), keep `appVersion` + `appNotes`.
 * - Only fall back to `daemonVersion` when `appVersion` is absent.
 */
export function resolveWhatsNewContent({
  daemonVersion,
  daemonNotes,
  appVersion,
  appNotes,
}: WhatsNewSourceInput): WhatsNewResolvedContent {
  const dVer = (daemonVersion ?? '').trim() || null;
  const dNotes = (daemonNotes ?? '').trim() || null;
  const aVer = (appVersion ?? '').trim() || null;
  const aNotes = (appNotes ?? '').trim() || null;

  if (dVer && aVer) {
    const cmp = compareSemVer(aVer, dVer);
    if (cmp === 0) {
      return { version: aVer, notes: dNotes ?? aNotes };
    }
    return { version: aVer, notes: aNotes };
  }

  if (aVer) {
    return { version: aVer, notes: aNotes };
  }
  if (dVer) {
    return { version: dVer, notes: dNotes };
  }
  return { version: null, notes: null };
}

export function decideWhatsNew({
  currentVersion,
  lastSeenVersion,
  optOut = false,
  notes,
  restartPending = false,
}: WhatsNewInput): WhatsNewDecision {
  const current = (currentVersion ?? '').trim();
  if (!current) return NOTHING;

  // Nothing is recorded either: recording here is what lost the screen after the restart.
  if (restartPending) return NOTHING;

  const lastSeen = (lastSeenVersion ?? '').trim();
  if (lastSeen === current) return NOTHING;

  // A fresh install has nothing to be new relative to; opening on a changelog is a worse first
  // impression than opening on the app.
  if (!lastSeen) return { show: false, recordSeen: current };

  if (optOut) return { show: false, recordSeen: current };

  // Only an upgrade. After a rollback the notes describe the build that was just undone, and on
  // an unparseable version (branch and dev builds) there is no upgrade to confirm.
  if (compareSemVer(current, lastSeen) <= 0) return { show: false, recordSeen: current };

  // An empty screen is worse than no screen. Leave the version unrecorded so the notes can still
  // appear once the daemon serves them.
  if (!(notes ?? '').trim()) return NOTHING;

  return { show: true, recordSeen: current };
}
