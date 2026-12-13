/**
 * Reading the server's answer to a sent prompt.
 *
 * Every prompt goes through the durable outbox, which persists it before any network I/O and
 * returns straight away so sending feels instant and survives a dead connection. The cost is that
 * the send path gets the *outbox entry*, not the server's reply — and the reply is what decides
 * where the message should live: delivered to the agent, or parked in the server-side queue
 * because a turn was already running.
 *
 * The send path tried to read that reply off the outbox entry:
 *
 *     const serverResult = (promptRes as { result?: { queued?: boolean } })?.result;
 *     if (serverResult?.queued) { ...move the bubble into the queue tray... }
 *
 * `OutboxEntry` has no `result`, and the cast hid that from the compiler, so the branch never ran.
 * The hand-off to the tray only ever happened later via a sync event — leaving a window where a
 * queued message was shown as if it had been delivered, and where the local copy and the tray
 * could disagree about which of them owned it.
 *
 * The real answer is in the command ack, which carries the server's `result` verbatim. This turns
 * one into a decision.
 */

/** Just the parts of a `CommandAck` this needs. */
export interface PromptAckLike {
  ok: boolean;
  /** True when the server recognised a replayed `command_id` and returned the original outcome. */
  deduplicated?: boolean;
  result?: unknown;
  error?: string | null;
}

export interface PromptAckOutcome<TItem> {
  /** The server parked it in the agent's queue, so the tray owns it from here. */
  queued: boolean;
  /** The queue as the server sees it, when it told us. `null` means it did not. */
  items: TItem[] | null;
  /** The server refused it. The local copy must be surfaced, not silently dropped. */
  rejected: boolean;
  error: string | null;
  /**
   * No answer arrived in time. Not a failure and *not* a delivery — the caller must keep its
   * local copy, because this is exactly the state where discarding it loses the message.
   */
  unknown: boolean;
}

export function interpretPromptAck<TItem>(
  ack: PromptAckLike | null | undefined
): PromptAckOutcome<TItem> {
  // Offline, or the ack did not arrive inside the window. Treated as unknown rather than as
  // either outcome: the durable outbox is still holding the command and will replay it.
  if (!ack) {
    return { queued: false, items: null, rejected: false, error: null, unknown: true };
  }

  if (!ack.ok) {
    return {
      queued: false,
      items: null,
      rejected: true,
      error: ack.error?.trim() || 'The server rejected this prompt',
      unknown: false,
    };
  }

  const result = ack.result;
  const queued =
    typeof result === 'object' &&
    result !== null &&
    (result as { queued?: unknown }).queued === true;

  const rawItems =
    typeof result === 'object' && result !== null
      ? (result as { items?: unknown }).items
      : undefined;

  return {
    queued,
    items: Array.isArray(rawItems) ? (rawItems as TItem[]) : null,
    rejected: false,
    error: null,
    unknown: false,
  };
}
