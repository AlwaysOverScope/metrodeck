/**
 * Telling the reader their message is on its way.
 *
 * Sending a prompt is not instant and never was. The composer clears, the optimistic bubble
 * appears, and then the send path waits — `promptAgent` persists to the outbox, and then up to
 * eight seconds for the daemon's ack, because the server's answer (delivered, or parked in the
 * queue) lives on the ack rather than on the outbox entry. On a cold session the agent's first
 * frame can be another thirteen seconds after that.
 *
 * None of that was visible. `sendingPrompt` was a plain `let`, so nothing could render from it;
 * SpecFlow's composer had a `ref` but only used it to grey the button out. The bubble showed a tag
 * for a prompt that had gone *wrong* and nothing at all for one in flight, so a message that was
 * being sent normally looked exactly like one that had already arrived — and the wait after it read
 * as the app having stalled.
 *
 * These two functions are the whole of that state, kept here because both composers and the chat
 * bubble have to agree about it.
 */

export type SendPhase = 'idle' | 'uploading' | 'sending';

export interface SendProgressInput {
  /** Pasted images are still going up; the prompt cannot leave until they land. */
  uploading?: boolean;
  /** A send is in flight — persisted to the outbox, waiting on the daemon's ack. */
  sending?: boolean;
  /** A turn is already running, so this send becomes a queued follow-up rather than a dispatch. */
  willQueue?: boolean;
}

export interface SendProgress {
  phase: SendPhase;
  /** Show motion and refuse further input: a second send would double-fire the same prompt. */
  busy: boolean;
  label: string;
  /** For the narrow quick-send chip, which cannot fit the full label. */
  shortLabel: string;
  title: string;
}

export function sendProgress(input: SendProgressInput = {}): SendProgress {
  // Uploading outranks sending because it happens first and takes the longest; reporting "sending"
  // while three screenshots are still going up would be the same lie in a new place.
  if (input.uploading) {
    return {
      phase: 'uploading',
      busy: true,
      label: 'Uploading…',
      shortLabel: '…',
      title: 'Uploading attachments before the prompt can be sent',
    };
  }
  if (input.sending) {
    const queueing = !!input.willQueue;
    return {
      phase: 'sending',
      busy: true,
      label: queueing ? 'Queueing…' : 'Sending…',
      shortLabel: '…',
      title: queueing
        ? 'Adding this to the agent’s queue'
        : 'Waiting for the daemon to acknowledge this prompt',
    };
  }
  return {
    phase: 'idle',
    busy: false,
    label: input.willQueue ? 'Queue follow-up' : 'Send message',
    shortLabel: input.willQueue ? 'Queue' : 'Now',
    title: input.willQueue ? 'Queue follow-up (Enter)' : 'Send message (Enter)',
  };
}

/**
 * What to show on the optimistic bubble for a prompt that has no durable copy yet.
 *
 * `null` means show nothing, which is the common and correct case: the message is really there.
 */
export type BubbleSendStatus = 'sending' | 'sent' | 'unconfirmed' | null;

export interface BubbleStatusInput {
  /** From `pendingPromptDisposition`. */
  disposition: 'settled' | 'pending' | 'unconfirmed';
  /** The daemon acked the command carrying this prompt. */
  accepted?: boolean;
}

export function promptBubbleStatus(input: BubbleStatusInput): BubbleSendStatus {
  // The durable record arrived. The bubble is about to be replaced by the real message, so a tag
  // here would flash on every single send.
  if (input.disposition === 'settled') return null;
  if (input.disposition === 'unconfirmed') return 'unconfirmed';
  // Pending splits in two, and the split is the point. Before the ack nothing has taken
  // responsibility for the prompt, so "sending" is the honest word. After it, the daemon demonstrably
  // has the prompt and the remaining wait is the agent's — calling that "sending" for the two
  // minutes the accepted grace allows would be its own kind of lie.
  return input.accepted ? 'sent' : 'sending';
}
