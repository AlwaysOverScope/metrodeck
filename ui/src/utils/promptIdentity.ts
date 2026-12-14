/**
 * Recognising your own message in the transcript.
 *
 * From the moment you press Enter the client holds an optimistic copy of the prompt, and it has to
 * let go of that copy exactly when the durable one appears — no earlier, or the message blinks out
 * of existence; no later, or it sits on screen beside the real thing.
 *
 * Deciding that used to mean matching the prompt *text*, among the last few user messages, newer
 * than a timestamp captured at send. Every part of that is a guess, and each part failed in turn:
 *
 *   - the echo arrived after the window had moved on
 *   - the transcript was paginated and the echo was not in the loaded page
 *   - the same words were sent twice, so neither copy could tell which echo was its own
 *
 * Each failure showed up as a duplicate bubble, or as a warning that a delivered message had never
 * been acknowledged — which in one measured case made the reader re-send it, producing the very
 * duplicate the warning was complaining about.
 *
 * The daemon knows the answer: which command it delivered, with what text, at what time, read
 * against the whole transcript rather than a window of it. It now stamps that answer onto the
 * message as `command_id`. This is the client half — ask by identity, and only fall back to
 * guessing when the daemon could not say (a message older than the receipt, or one sent before the
 * last daemon restart).
 */

export interface IdentifiableMessage {
  role?: string;
  queued?: boolean;
  command_id?: string | null;
}

/**
 * Whether the transcript holds the durable copy of the command `commandId` carried.
 *
 * Deliberately scans every loaded message rather than a tail window: identity does not need one,
 * and the window is precisely what kept going wrong.
 */
export function transcriptHasCommand(
  messages: readonly IdentifiableMessage[],
  commandId: string | null | undefined
): boolean {
  if (!commandId) return false;
  return messages.some((m) => m.command_id === commandId);
}

/**
 * Whether the daemon has attributed any message in this transcript.
 *
 * Lets a caller tell "the daemon said nothing about my prompt" from "the daemon is too old to say
 * anything at all", so a mixed fleet or a just-restarted daemon keeps the text fallback instead of
 * treating silence as a verdict.
 */
export function transcriptCarriesIdentity(messages: readonly IdentifiableMessage[]): boolean {
  return messages.some((m) => typeof m.command_id === 'string' && m.command_id.length > 0);
}
