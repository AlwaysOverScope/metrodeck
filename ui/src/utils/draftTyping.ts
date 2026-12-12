/**
 * The "still typing" ellipsis on a session's draft line in the rail.
 *
 * The rail's second line already shows `Draft: <text>` for any session holding an unsent prompt.
 * What it did not show is that the draft is *live* — that what you are typing is being captured
 * for that session rather than going nowhere. A shimmering ellipsis while keystrokes land says so
 * without adding a word to a line that is already truncated.
 */

/**
 * How long after the last keystroke the ellipsis keeps shimmering.
 *
 * Long enough to span a pause for thought mid-sentence, short enough that it reads as "now"
 * rather than as a state the row is stuck in.
 */
export const DRAFT_TYPING_IDLE_MS = 1100;

/**
 * Whether a given session row should show the typing ellipsis.
 *
 * Two conditions, and the second is the one that is easy to miss: the ellipsis annotates the
 * `Draft:` line, so it must not appear on a row that has no draft line to annotate. Deleting the
 * last character of a draft is still a keystroke, and without this the row would drop its draft
 * text and keep a shimmering ellipsis attached to nothing.
 */
export function draftTypingVisible(
  typingKey: string | null | undefined,
  sessionKey: string,
  hasDraft: boolean
): boolean {
  if (!hasDraft) return false;
  // A session key is always `agent:<id>` or `ct:<name>`, so a null or empty `typingKey` simply
  // fails the comparison — no separate emptiness check earns its place here.
  return typingKey === sessionKey;
}
