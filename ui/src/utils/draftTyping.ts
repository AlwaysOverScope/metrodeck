/**
 * Whether a session's draft line in the rail is being typed into right now.
 *
 * The rail's second line already shows `Draft: <text>` for any session holding an unsent prompt.
 * What it did not show is that the draft is *live* — that what you are typing is being captured
 * for that session rather than going nowhere. The draft text shimmers while keystrokes land,
 * which says so without adding anything to a line that is already truncated.
 *
 * It shimmers the text rather than a trailing ellipsis of its own: the preview is truncated with
 * `text-overflow: ellipsis`, so an appended one sat right beside the truncation mark and read as
 * a doubled `… …`.
 */

/**
 * How long after the last keystroke the draft keeps shimmering.
 *
 * Long enough to span a pause for thought mid-sentence, short enough that it reads as "now"
 * rather than as a state the row is stuck in.
 */
export const DRAFT_TYPING_IDLE_MS = 1100;

/**
 * Whether a given session row should shimmer its draft text.
 *
 * Two conditions, and the second is the one that is easy to miss: the shimmer marks the `Draft:`
 * line, so it means nothing on a row that has no draft. Deleting the last character of a draft is
 * still a keystroke, and without this the row would be shimmering an empty line.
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
