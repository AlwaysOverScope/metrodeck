/**
 * Pacing for the during-a-turn background-activity poll.
 *
 * The poll exists so background work the agent spawns *mid-turn* becomes visible — the status
 * watcher only fetches at the moment the session turns `working`, which is before anything has
 * been spawned. But the server side of each fetch walks tmux panes, `/proc` and the subagent
 * transcripts, so a fixed 5s tick spends that on a ten-minute turn 120 times, usually to be told
 * the same thing it was told five seconds earlier.
 *
 * Two rules, both about not asking a question whose answer is not moving:
 *
 * - never while an answer is still outstanding, so a fetch slower than the tick cannot pile up;
 * - widen the gap as consecutive answers come back identical, and snap back the moment one does
 *   not. A changing picture is polled as fast as before.
 */

/** The cadence while the picture is still moving. */
export const BACKGROUND_POLL_BASE_MS = 5_000;
/** The slowest it will ever go, reached only after the answer has been still for a while. */
export const BACKGROUND_POLL_MAX_MS = 20_000;
/** Identical answers tolerated before widening at all. */
export const BACKGROUND_POLL_SETTLE_POLLS = 3;

/**
 * How long to wait before the next fetch, given how many consecutive fetches changed nothing.
 *
 * Stepped rather than smooth so the cadence is predictable when reading logs: base until the
 * answer has held `SETTLE_POLLS` times, then double per further `SETTLE_POLLS`, capped.
 */
export function backgroundPollIntervalMs(unchangedStreak: number): number {
  const streak = Number.isFinite(unchangedStreak) ? Math.floor(unchangedStreak) : 0;
  const steps = Math.floor(streak / BACKGROUND_POLL_SETTLE_POLLS);
  if (steps <= 0) return BACKGROUND_POLL_BASE_MS;
  const widened = BACKGROUND_POLL_BASE_MS * 2 ** steps;
  return Math.min(widened, BACKGROUND_POLL_MAX_MS);
}

export interface BackgroundPollDecision {
  nowMs: number;
  /** When the last fetch was *started*, or 0 if none yet. */
  lastFetchAtMs: number;
  /** A fetch is still outstanding. */
  inFlight: boolean;
  /** Consecutive fetches that returned the same count. */
  unchangedStreak: number;
}

/**
 * Whether this tick should fetch. The caller has already decided it *wants* the data (visible tab,
 * chat open, session working); this is only about cadence.
 */
export function shouldFetchBackgroundNow(input: BackgroundPollDecision): boolean {
  if (input.inFlight) return false;
  // `lastFetchAtMs` is 0 before the first fetch, which against a wall clock is an enormous
  // elapsed — so the first poll of a session goes immediately, with no special case for it.
  const elapsed = input.nowMs - input.lastFetchAtMs;
  // A clock that jumped backwards (suspend/resume, NTP step) must not strand the poll.
  if (elapsed < 0) return true;
  return elapsed >= backgroundPollIntervalMs(input.unchangedStreak);
}

/**
 * The streak after an answer arrives: one longer when nothing changed, zero when something did.
 *
 * `previousCount` is `null` before the first answer, which counts as a change — there was no
 * picture to be unchanged from.
 */
export function nextUnchangedStreak(
  streak: number,
  previousCount: number | null,
  nextCount: number
): number {
  // `previousCount` is `null` before the first answer, and nothing is equal to `null`, so that
  // case falls out of the comparison as a change — there was no picture to be unchanged from.
  if (previousCount !== nextCount) return 0;
  const base = Number.isFinite(streak) ? Math.floor(streak) : 0;
  return base + 1;
}
