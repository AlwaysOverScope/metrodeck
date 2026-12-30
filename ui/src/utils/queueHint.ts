/**
 * The line under the queue tray that tells you what will happen to the items in it.
 *
 * It used to end on `'Paused — click Send now to run'`, which was accurate: the daemon stored the
 * queue and broadcast it, but nothing drained it, so an item sitting against an idle agent waited
 * for a human to press play. Now a daemon-side supervisor drains any runnable item once its agent
 * has been idle for a couple of passes, and "paused" would be a lie in the common case.
 *
 * Not in every case, though, and the difference matters more than the wording:
 *
 *   - `needs_input` is held deliberately. The agent is asking something — frequently a tool or
 *     trust prompt expecting a `y` — and the supervisor will not answer it with the next queued
 *     prompt. These really do wait for you.
 *   - `stopped` / `error` have no turn to run at all. Send now will not help either, and saying
 *     it will is worse than saying nothing.
 *
 * So the hint is a small decision rather than a ternary, and it lives here because two views ask
 * the same question and had drifted to slightly different answers.
 */

export interface QueueHintInput {
  /** The session is still starting up. */
  pending?: boolean;
  /** This client has no connection, so the items are in its own outbox. */
  offline?: boolean;
  /** The machine hosting the agent is unreachable. */
  infraOffline?: boolean;
  /** Agent status as the UI models it (`working`, `idle`, `needs_input`, ...). */
  status?: string | null;
  /**
   * True when the live terminal or ACP session is physically blocked on a modal permission/trust
   * prompt. False when `needs_input` is solely from an async MetroDeck `ask_user` / Inbox card
   * while the CLI prompt itself is free to run queued messages.
   */
  hasBlockingPrompt?: boolean;
}

/** Statuses where a queued prompt cannot start, whatever anyone clicks. */
const NO_TURN_AVAILABLE = new Set(['stopped', 'error']);

/** Statuses where a parent turn is in flight and the queue drains off its tail. */
const BUSY = new Set(['working', 'provisioning']);

export function queueTrayHint(input: QueueHintInput): string {
  // Ordered by which fact dominates: a session that has not started yet cannot be idle, and an
  // offline client's queue has not reached the daemon at all, so neither should read as "runs
  // automatically when the agent is free".
  if (input.pending) return 'Starting session — sends automatically as soon as ready';
  if (input.offline) return 'Queued offline — sends automatically when reconnected';
  if (input.infraOffline) return 'Waiting for Machine to reconnect — drains automatically';

  const status = input.status ?? '';
  if (BUSY.has(status)) {
    return 'Runs automatically when turn finishes · Ctrl+Enter to jump the queue';
  }
  if (status === 'needs_input') {
    if (input.hasBlockingPrompt === false) {
      return 'Runs automatically · Ctrl+Enter to jump the queue';
    }
    return 'Waiting on your answer above · Ctrl+Enter to send anyway';
  }
  if (NO_TURN_AVAILABLE.has(status)) {
    return 'Session is not running — start it to drain this queue';
  }
  // Idle, or a status we do not recognise. The supervisor picks up anything runnable here, and
  // guessing "automatic" for an unknown status is the better error: the queue is visible, so a
  // prompt that fails to start is obvious, whereas a false "paused" makes people re-send by hand.
  return 'Runs automatically · Ctrl+Enter to jump the queue';
}
