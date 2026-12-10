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

export function decideWhatsNew({
  currentVersion,
  lastSeenVersion,
  optOut = false,
  notes,
}: WhatsNewInput): WhatsNewDecision {
  const current = (currentVersion ?? '').trim();
  if (!current) return NOTHING;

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
