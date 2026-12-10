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
  /** A restart is in flight. */
  restarting?: boolean;
  updateAvailable?: boolean;
  /** A newer build is on disk but the running process is still the old one. */
  restartRequired?: boolean;
}

export interface UpdateAction {
  kind: UpdateActionKind;
  label: string;
  /** Show a spinner and block input: something is already happening. */
  busy: boolean;
}

export function updateAction({
  checking = false,
  jobState = null,
  applying = false,
  restarting = false,
  updateAvailable = false,
  restartRequired = false,
}: UpdateActionState): UpdateAction {
  // Work in flight always wins, so the button never invites a second press mid-operation.
  if (restarting) return { kind: 'restarting', label: 'Restarting…', busy: true };
  if (applying || isUpdateJobInProgress(jobState)) {
    return { kind: 'updating', label: 'Updating…', busy: true };
  }
  if (checking) return { kind: 'checking', label: 'Checking…', busy: true };

  // Ahead of `update`: the new build is already on disk, and restarting is what activates it.
  // Offering "Update" here would re-download what you already have.
  if (restartRequired) return { kind: 'restart', label: 'Restart to Finish', busy: false };

  if (updateAvailable) return { kind: 'update', label: 'Update', busy: false };
  return { kind: 'check', label: 'Check for Updates', busy: false };
}
