/**
 * Splitting background work into what is still running and what has finished.
 *
 * The pill above the chat printed `subagents.length` — every subagent seen this turn, finished
 * ones included — so a session with one agent still working and four already done advertised
 * five. The number was not a count of anything the session was waiting on.
 *
 * The obvious client-side fix is wrong. A subagent's `status` cannot answer "is this still
 * running": for one derived from a `subagents/*.jsonl` transcript it means "written to recently",
 * which stays `running` for an agent that finished a second ago, and `running` forever for one
 * abandoned mid tool-use. Getting it right needs the `end_turn` marker and a silence bound, which
 * the daemon already applies — so it now says so per row in `outstanding`, and this reads that
 * rather than re-deriving it.
 *
 * Finished subagents are kept and shown in a sub-section instead of dropped. Knowing which agents
 * ran is useful; hiding them would trade one wrong answer for another.
 */

export interface BackgroundSubagentLike {
  id: string;
  status?: string;
  /** The daemon's verdict on whether the session is still waiting on this one. */
  outstanding?: boolean;
}

export interface BackgroundShellLike {
  id: string;
  status?: string;
}

export interface BackgroundSplit<TSub, TShell> {
  activeSubagents: TSub[];
  completedSubagents: TSub[];
  activeShells: TShell[];
  /** What the pill should count: work the session is actually still waiting on. */
  activeCount: number;
}

/**
 * Whether the daemon has given a verdict on these rows.
 *
 * An older daemon omits `outstanding` entirely, and `false` is its serde default — indistinguishable
 * from "finished". Treating that silence as "everything is done" would empty the panel on a live
 * session, so an unstamped payload falls back to `status`, which is what it had before.
 */
function daemonStamped(subagents: readonly BackgroundSubagentLike[]): boolean {
  return subagents.some((s) => typeof s.outstanding === 'boolean');
}

const RUNNING_STATUSES = new Set(['running', 'working', 'active']);

function looksRunning(status: string | undefined): boolean {
  return RUNNING_STATUSES.has((status ?? '').toLowerCase());
}

export function splitBackgroundActivity<
  TSub extends BackgroundSubagentLike,
  TShell extends BackgroundShellLike,
>(subagents: readonly TSub[], shells: readonly TShell[]): BackgroundSplit<TSub, TShell> {
  const stamped = daemonStamped(subagents);
  const isActive = (s: TSub) => (stamped ? s.outstanding === true : looksRunning(s.status));

  const activeSubagents = subagents.filter(isActive);
  const completedSubagents = subagents.filter((s) => !isActive(s));
  // Shells come from `/proc`, so their liveness is observed rather than inferred and `status` is
  // trustworthy on its own.
  const activeShells = shells.filter((s) => looksRunning(s.status));

  return {
    activeSubagents,
    completedSubagents,
    activeShells,
    activeCount: activeSubagents.length + activeShells.length,
  };
}

/** The pill's label: only work still in flight, in the compact form the strip has room for. */
export function backgroundPillLabel(split: {
  activeSubagents: readonly unknown[];
  activeShells: readonly unknown[];
}): string {
  const subs = split.activeSubagents.length;
  const shells = split.activeShells.length;
  if (subs > 0 && shells > 0) return `${subs} sub · ${shells} bg`;
  if (subs > 0) return `${subs} ${subs === 1 ? 'subagent' : 'subagents'}`;
  if (shells > 0) return `${shells} bg ${shells === 1 ? 'task' : 'tasks'}`;
  // The pill is hidden in this case; an empty string beats rendering "0 bg tasks" if it is not.
  return '';
}

/** Ultra-compact numeric badge for narrow mobile headers so the session title stays clickable. */
export function backgroundPillCompactLabel(split: {
  activeSubagents: readonly unknown[];
  activeShells: readonly unknown[];
}): string {
  const total = split.activeSubagents.length + split.activeShells.length;
  return total > 0 ? String(total) : '';
}
