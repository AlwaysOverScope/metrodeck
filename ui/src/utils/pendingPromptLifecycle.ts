/**
 * What becomes of the optimistic bubble shown for a prompt the moment you send it.
 *
 * The bubble is local: the durable record is supposed to arrive seconds later, either as a user
 * message in the agent's transcript or as an entry in the server-side queue. Until then the
 * local copy is the only place your words exist.
 *
 * It used to be swept on a timer:
 *
 *     if (now - item.sentAt > 15000) continue;   // dropped, reflected or not
 *
 * Normally that never fires, because the transcript catches up in a second or two. When it does
 * fire, it deletes the only copy of something you typed — and silently, so the message simply is
 * not there when you come back to the session. Worse, the deletion happens on a transcript
 * refresh, and sending your *next* prompt triggers one: the lost message flashes up and vanishes
 * as the sweep runs, which is what makes the whole thing look haunted rather than broken.
 *
 * So age no longer decides whether to keep a prompt — only whether to admit we cannot confirm it.
 */

/** How long a prompt may go unacknowledged before the bubble says so. */
export const PENDING_PROMPT_GRACE_MS = 15_000;

export type PendingPromptDisposition =
  /** Represented somewhere durable. The local copy has done its job and can go. */
  | 'settled'
  /** Sent moments ago; the durable record is still plausibly on its way. */
  | 'pending'
  /** Long enough that something has gone wrong. Kept, and labelled. */
  | 'unconfirmed';

export interface PendingPromptInput {
  /** A matching user message appeared in the transcript. */
  reflected: boolean;
  /** The server took it and put it in the queue, which the queue tray renders instead. */
  queued: boolean;
  /** How long since it was sent, in ms. */
  ageMs: number;
  graceMs?: number;
}

export function pendingPromptDisposition(input: PendingPromptInput): PendingPromptDisposition {
  // Either of these means the message exists somewhere that survives a reload, which is the only
  // good reason to forget the local copy.
  if (input.reflected || input.queued) return 'settled';

  const grace = input.graceMs ?? PENDING_PROMPT_GRACE_MS;
  // A non-finite age comes from a clock that moved under us (suspend, NTP step). Treat it as
  // fresh: being told "unconfirmed" about a message that is fine is a smaller harm than the
  // reverse, and the next refresh will settle it properly.
  if (!Number.isFinite(input.ageMs) || input.ageMs <= grace) return 'pending';

  return 'unconfirmed';
}

/**
 * Whether to hold on to the local copy.
 *
 * The whole point of the change: this is false *only* for `settled`. An unconfirmed prompt is
 * exactly the one worth keeping, because it is the one that is nowhere else.
 */
export function shouldKeepPendingPrompt(disposition: PendingPromptDisposition): boolean {
  return disposition !== 'settled';
}
