/**
 * A shallower "something is still running" note, shown while the agent's own turn is working.
 *
 * `waiting_on_subagents` already covers the deep case: the turn has finished and only spawned
 * work remains. The gap is the middle — the agent launches a long shell or a subagent, carries on,
 * and the live activity line goes quiet while that work runs. Nothing on screen then distinguishes
 * "thinking" from "waiting on a ten-minute test run", which is the dead air this fills.
 *
 * Deliberately subordinate to the main label rather than replacing it: the agent IS working, and
 * the background count is extra context, not a different state.
 */

export interface BackgroundWorkBadgeInput {
  /** Outstanding background work, from `AgentBackgroundActivity.active_count`. */
  activeCount?: number | null;
  /**
   * The session is in the deep `waiting_on_subagents` state, where the main label already reads
   * "Waiting on N background jobs" in full.
   */
  awaitingBackground?: boolean;
}

/**
 * Badge text, or `null` to show nothing.
 *
 * Returning `null` rather than an empty string so the caller's `v-if` is the single decision
 * about whether the element exists at all.
 */
export function backgroundWorkBadge({
  activeCount,
  awaitingBackground = false,
}: BackgroundWorkBadgeInput): string | null {
  // Saying it twice, in two different shapes, reads as two separate things happening.
  if (awaitingBackground) return null;

  const count = typeof activeCount === 'number' && Number.isFinite(activeCount) ? activeCount : 0;
  if (count <= 0) return null;

  return count === 1 ? '1 background job' : `${count} background jobs`;
}
