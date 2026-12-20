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

/**
 * The same, once the daemon has acked the command that carried the prompt.
 *
 * "Did the daemon take this?" and "is the durable copy visible yet?" are different questions, and
 * the transcript echo only answers the second. A session whose child has exited cold-starts on the
 * next prompt — spawn, load the MCP config, resume the transcript — measured at 13s before the
 * first frame on a real session, against this 15s window. The echo loses that race and the reader
 * is told a message that was delivered and answered had never been acknowledged.
 *
 * So an acked command gets a much longer leash: it is demonstrably not lost, only not echoed yet.
 * It still escalates eventually, because acceptance is not delivery — a prompt can be acked and
 * then dropped further down (pasted into a TUI that was mid-execution, say), which is exactly the
 * case worth surfacing.
 */
export const ACCEPTED_PROMPT_GRACE_MS = 120_000;

/**
 * Hard expiration ceiling for an already-accepted prompt once no turn is active and it is no
 * longer in the outbox. Prevents an accepted bubble whose echo was altered or omitted by the CLI
 * from sticking to the bottom of the chat feed forever, while still preserving a resend window
 * between `ACCEPTED_PROMPT_GRACE_MS` (120s) and `ACCEPTED_PROMPT_EXPIRE_MS` (300s).
 */
export const ACCEPTED_PROMPT_EXPIRE_MS = 300_000;

export interface PersistedPendingPrompt {
  id: string;
  text: string;
  createdAt: string;
  sentAt: number;
  afterServerTs: string | null;
  /** Newest non-synthetic transcript timestamp (user or assistant) at send time. */
  baselineServerTs?: string | null;
  commandId?: string;
  /** Whether the daemon already acked the command carrying this prompt (preserved across reload). */
  accepted?: boolean;
  failedError?: string;
}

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
  /**
   * The daemon acked the command carrying this prompt, so it is not lost — whatever the echo says.
   * Distinct from `reflected`/`queued`, which are about a durable copy being *visible*.
   */
  accepted?: boolean;
  /**
   * The sync engine still holds this command as `queued` or `in_flight`.
   *
   * Also a not-lost state, and the one that was missing: `accepted` only becomes true once the
   * ack comes *back*, so everything before that fell on the short window — including the cold
   * start that takes longer than the window itself. A command the engine is still carrying has
   * not been lost by definition, whatever the clock says.
   */
  inOutbox?: boolean;
  /**
   * A turn is in flight for this agent right now.
   *
   * The third and last thing this badge got wrong, and the one that showed the window itself was
   * the wrong instrument. An ACP turn appends no user echo until it *finishes* —
   * `run_acp_agent_turn_inner` awaits the whole prompt — so a turn that spends four minutes
   * running shell commands has an accepted prompt, no echo, and an expired 120s grace. The reader
   * is told their message was never acknowledged while they watch the agent answer it.
   *
   * No fixed window can fix that, because turn duration has no upper bound. Activity can: an agent
   * mid-turn is working on something, and for an accepted prompt the only candidate is this one.
   * So while a turn runs, age gets no vote — and when the turn ends with still no echo, that is
   * real evidence of loss and the badge fires on the next pass.
   */
  turnActive?: boolean;
  /** A newer real (non-pending, non-queued) user message appeared in the transcript after send. */
  supersededByUser?: boolean;
  /** A subsequent assistant reply appeared in the transcript after send (settled once turn ends). */
  supersededByAssistant?: boolean;
  graceMs?: number;
  /** Optional override for the accepted-prompt age expiration ceiling (defaults to 300s). */
  acceptedExpireMs?: number;
}

export function pendingPromptDisposition(input: PendingPromptInput): PendingPromptDisposition {
  // Either of these means the message exists somewhere that survives a reload, which is the only
  // good reason to forget the local copy.
  if (input.reflected || input.queued) return 'settled';

  // Still in the engine's hands. Not settled — there is no durable copy to show yet — but there
  // is nothing to warn about either, so age does not get a vote.
  if (input.inOutbox) return 'pending';

  // If the daemon already acked this prompt and a newer real user message has since appeared in
  // the transcript, this bubble was either echoed under modified text or superseded by later turns.
  if (input.accepted && input.supersededByUser) return 'settled';

  // The agent is visibly mid-turn. Whatever the echo says, something is being worked on, and an
  // accepted prompt is the only thing it can be. Waiting out the turn costs nothing; crying wolf
  // over a message that is being answered right now is the complaint this exists to avoid.
  if (input.turnActive && input.accepted) return 'pending';

  // Once the turn is no longer active, a subsequent assistant reply after send proves the accepted
  // prompt was processed even if the CLI never echoed a matching user line.
  if (input.accepted && input.supersededByAssistant) return 'settled';

  // Expire very old accepted prompts so a stale bubble cannot permanently stick at the bottom of
  // the feed (unaccepted/offline prompts remain governed by outbox state & explicit user action).
  const expireMs = input.acceptedExpireMs ?? ACCEPTED_PROMPT_EXPIRE_MS;
  if (
    input.accepted &&
    input.graceMs === undefined &&
    Number.isFinite(input.ageMs) &&
    input.ageMs > expireMs
  ) {
    return 'settled';
  }

  const grace =
    input.graceMs ?? (input.accepted ? ACCEPTED_PROMPT_GRACE_MS : PENDING_PROMPT_GRACE_MS);
  // A non-finite age comes from a clock that moved under us (suspend, NTP step). Treat it as
  // fresh: being told "unconfirmed" about a message that is fine is a smaller harm than the
  // reverse, and the next refresh will settle it properly.
  if (!Number.isFinite(input.ageMs) || input.ageMs <= grace) return 'pending';

  return 'unconfirmed';
}

export interface SupersessionTranscriptMessageLike {
  id?: string;
  role: string;
  text?: string | null;
  queued?: boolean;
  created_at?: string | null;
  tool_calls?: readonly unknown[] | null;
}

function isPlumbingUserText(text: string): boolean {
  const trimmed = text.trimStart();
  return (
    trimmed.startsWith('<task-notification>') ||
    trimmed.startsWith('<system-reminder>') ||
    trimmed.startsWith('<local-command') ||
    trimmed.startsWith('<command-name>')
  );
}

/**
 * Inspects a transcript to determine whether a newer non-pending user message or a subsequent
 * assistant reply has appeared since a pending prompt was sent.
 */
export function evaluateTranscriptSupersession(
  messages: readonly SupersessionTranscriptMessageLike[],
  opts: {
    sentAtMs: number;
    afterServerTs?: string | null;
    baselineServerTs?: string | null;
  }
): { supersededByUser: boolean; supersededByAssistant: boolean } {
  const afterMs = opts.afterServerTs ? Date.parse(opts.afterServerTs) : Number.NaN;
  const baselineMs = opts.baselineServerTs ? Date.parse(opts.baselineServerTs) : Number.NaN;
  let supersededByUser = false;
  let supersededByAssistant = false;

  for (const m of messages) {
    if (m.queued || (typeof m.id === 'string' && m.id.startsWith('pending-ev-'))) continue;
    if (!m.created_at) continue;
    const msgMs = Date.parse(m.created_at);
    if (!Number.isFinite(msgMs)) continue;

    if (m.role === 'user') {
      if (isPlumbingUserText(m.text ?? '')) continue;
      if (Number.isFinite(afterMs)) {
        if (msgMs > afterMs) supersededByUser = true;
      } else if (Number.isFinite(opts.sentAtMs) && msgMs > opts.sentAtMs + 5_000) {
        supersededByUser = true;
      }
    } else if (m.role === 'assistant') {
      const hasBody =
        Boolean((m.text ?? '').trim()) || Boolean(m.tool_calls && m.tool_calls.length > 0);
      if (!hasBody) continue;
      if (Number.isFinite(baselineMs)) {
        if (msgMs > baselineMs) supersededByAssistant = true;
      } else if (Number.isFinite(afterMs)) {
        if (msgMs > afterMs && Number.isFinite(opts.sentAtMs) && msgMs > opts.sentAtMs + 5_000) {
          supersededByAssistant = true;
        }
      } else if (Number.isFinite(opts.sentAtMs) && msgMs > opts.sentAtMs + 5_000) {
        supersededByAssistant = true;
      }
    }

    if (supersededByUser && supersededByAssistant) break;
  }

  return { supersededByUser, supersededByAssistant };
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
