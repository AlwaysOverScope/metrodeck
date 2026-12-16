import { compareSemVer } from '../services/version.ts';

/**
 * Which single button the Updates page should show.
 *
 * The page used to render its actions independently — a "Check for Updates" in the header plus
 * "Restart to Activate" and "Download & Install Update" in the banner, so a pending update
 * offered two or three competing buttons and you had to work out which one moved you forward.
 * Collapsing them means one rule set deciding what the next step is, which is what this is.
 *
 * Pure so the precedence can be tested directly: the ordering is the whole substance, and it is
 * invisible in a template full of `v-if`s.
 */

export type UpdateActionKind =
  | 'check'
  | 'checking'
  | 'update'
  | 'updating'
  | 'restart'
  | 'restarting';

/** Job states the daemon reports while an update is in flight. */
export const UPDATE_JOB_IN_PROGRESS_STATES = [
  'checking',
  'downloading',
  'pulling',
  'building',
  'installing',
] as const;

export function isUpdateJobInProgress(jobState?: string | null): boolean {
  return (UPDATE_JOB_IN_PROGRESS_STATES as readonly string[]).includes(jobState ?? '');
}

export interface UpdateActionState {
  /** A manual update check is in flight. */
  checking?: boolean;
  /** `job.state` from the daemon. */
  jobState?: string | null;
  /** The apply request itself is in flight, before the job appears. */
  applying?: boolean;
  /** The Desktop App installer download/verification/install is in flight. */
  desktopUpdating?: boolean;
  /** A restart is in flight. */
  restarting?: boolean;
  updateAvailable?: boolean;
  /** A newer Desktop App release (`app-v*`) is available for this machine. */
  desktopUpdateAvailable?: boolean;
  /** A newer build is on disk but the running process is still the old one. */
  restartRequired?: boolean;
}

export interface UpdateAction {
  kind: UpdateActionKind;
  label: string;
  /** Show a spinner and block input: something is already happening. */
  busy: boolean;
}

export interface UpdateExecutionPlan {
  /** Run the connected Core Daemon update job first. */
  updateDaemon: boolean;
  /** Download, SHA-256 verify, and apply the native Desktop App installer. */
  updateDesktop: boolean;
}

/**
 * Decide which component(s) pressing "Update" should upgrade.
 *
 * Branch channel is strictly for dev git builds of the daemon/UI — never overwrite the Desktop
 * shell with an Alpha GitHub Release while testing a feature branch.
 */
export function planUpdateExecution({
  daemonUpdateAvailable,
  desktopUpdateAvailable,
  isBranchChannel,
}: {
  daemonUpdateAvailable: boolean;
  desktopUpdateAvailable: boolean;
  isBranchChannel: boolean;
}): UpdateExecutionPlan {
  return {
    updateDaemon: daemonUpdateAvailable,
    updateDesktop: !isBranchChannel && desktopUpdateAvailable,
  };
}

/**
 * Detect when Desktop discovered a newer GitHub release (`app-v*`) before the connected daemon's
 * cached `last_check` noticed it. In that window we must ask the daemon to refresh its own check
 * first so pressing Update upgrades the daemon BEFORE replacing/relaunching the Desktop UI.
 */
export function shouldRefreshDaemonBeforeDesktopUpdate({
  daemonVersion,
  daemonUpdateAvailable,
  desktopAvailableVersion,
  isBranchChannel,
}: {
  daemonVersion?: string | null;
  daemonUpdateAvailable: boolean;
  desktopAvailableVersion?: string | null;
  isBranchChannel: boolean;
}): boolean {
  if (isBranchChannel || daemonUpdateAvailable) return false;
  const dv = (daemonVersion ?? '').trim();
  const avail = (desktopAvailableVersion ?? '').trim();
  if (!dv || !avail) return false;
  return compareSemVer(avail, dv) > 0;
}

/** How the running UI's version relates to the daemon it is talking to. */
export type UiDaemonSkew = 'none' | 'ui-behind' | 'ui-ahead' | 'unknown';

/**
 * Whether the UI on screen is older than the daemon it is connected to.
 *
 * "Check for update" reported **Up to date** whenever neither the daemon nor the Desktop shell had
 * an update to install — which is not the same question. On the branch channel the Desktop shell
 * is deliberately never replaced from a GitHub release, so a daemon that has been rebuilt from
 * source leaves the UI behind by design, and the check then cheerfully said everything was
 * current. The skew was already computed for the Updates page and simply never reached the one
 * place someone goes to ask.
 *
 * This does not change what gets installed. It changes what gets claimed.
 */
export function uiDaemonSkew(
  uiVersion?: string | null,
  daemonVersion?: string | null
): UiDaemonSkew {
  const ui = (uiVersion ?? '').trim();
  const daemon = (daemonVersion ?? '').trim();
  // Not connected yet, or a build without a stamped version. Silence beats a guess either way.
  if (!ui || !daemon) return 'unknown';
  const cmp = compareSemVer(daemon, ui);
  if (cmp > 0) return 'ui-behind';
  if (cmp < 0) return 'ui-ahead';
  return 'none';
}

/**
 * What to tell someone whose check found nothing to install.
 *
 * `null` when there is genuinely nothing to say, so the caller keeps its "Up to date".
 */
export function skewNotice(
  skew: UiDaemonSkew,
  uiVersion?: string | null,
  daemonVersion?: string | null
): { title: string; detail: string } | null {
  if (skew === 'ui-behind') {
    return {
      title: `Interface is older than the daemon (v${uiVersion} vs v${daemonVersion})`,
      detail:
        'Reload to pick up a newer bundle. A Desktop App on the branch channel is not replaced ' +
        'automatically — rebuild it to match.',
    };
  }
  if (skew === 'ui-ahead') {
    // Normal while developing against a daemon you have not redeployed. Worth saying once, since
    // it explains features that appear to do nothing.
    return {
      title: `Interface is newer than the daemon (v${uiVersion} vs v${daemonVersion})`,
      detail: 'Deploy the daemon to match, or expect newer UI features to have no backend yet.',
    };
  }
  return null;
}

export function updateAction({
  checking = false,
  jobState = null,
  applying = false,
  desktopUpdating = false,
  restarting = false,
  updateAvailable = false,
  desktopUpdateAvailable = false,
  restartRequired = false,
}: UpdateActionState): UpdateAction {
  // Work in flight always wins, so the button never invites a second press mid-operation.
  if (restarting) return { kind: 'restarting', label: 'Restarting…', busy: true };
  if (applying || desktopUpdating || isUpdateJobInProgress(jobState)) {
    return { kind: 'updating', label: 'Updating…', busy: true };
  }
  if (checking) return { kind: 'checking', label: 'Checking…', busy: true };

  // Ahead of `update`: the new build is already on disk, and restarting is what activates it.
  // Offering "Update" here would re-download what you already have.
  if (restartRequired) return { kind: 'restart', label: 'Restart to Finish', busy: false };

  if (updateAvailable || desktopUpdateAvailable) {
    return { kind: 'update', label: 'Update', busy: false };
  }
  return { kind: 'check', label: 'Check for Updates', busy: false };
}
