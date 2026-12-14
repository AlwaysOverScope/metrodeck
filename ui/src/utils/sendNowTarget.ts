/**
 * What Ctrl/Cmd+Enter should send right now.
 *
 * "Send now" already existed in two places — the chord while the composer has text, and a per-item
 * button in the queue tray — but there was a gap between them at exactly the moment you need it.
 * Press Enter while the agent is busy and the prompt is queued: the composer empties, the
 * "Send now" button beside it disappears with the text that justified it, and forcing the thing
 * you just submitted means opening the tray and finding it.
 *
 * So the chord keeps one meaning — *send now* — and the context decides what it acts on: the
 * composer when you are holding text, otherwise the prompt you most recently queued.
 */

export interface SendNowQueued {
  id: string;
  /** ISO creation time. Decides which of several queued prompts is "the one you just sent". */
  createdAt?: string | null;
  /**
   * Set when the item cannot run yet because its machine is disconnected. Forcing one of these
   * cannot work, so it must not silently become the target.
   */
  waitingForInfra?: string | null;
}

export interface SendNowInput {
  /** The composer holds text or images. */
  composerHasContent: boolean;
  /**
   * The composer is showing a recalled queue item for editing. The chord already means "save this
   * edit" there, and quietly turning it into "send something else" would be a nasty surprise.
   */
  isRecalling: boolean;
  queued: readonly SendNowQueued[];
}

export type SendNowTarget =
  /** Send what is in the composer, interrupting the current turn. */
  | { kind: 'composer' }
  /** Force the queued prompt with this id. */
  | { kind: 'queued'; id: string }
  /** Nothing to do. */
  | { kind: 'none' };

export function resolveSendNowTarget(input: SendNowInput): SendNowTarget {
  // Mid-recall the chord is already spoken for; leave it alone.
  if (input.isRecalling) return { kind: 'none' };

  // Text in hand always wins: that is the message the reader is looking at.
  if (input.composerHasContent) return { kind: 'composer' };

  const forceable = input.queued.filter((q) => !q.waitingForInfra);
  if (forceable.length === 0) return { kind: 'none' };

  // The newest, because this fires right after submitting and that is the prompt being chased.
  // Taking the head of the queue instead would run something the reader queued minutes ago.
  let best = forceable[0];
  let bestMs = parseTime(best.createdAt);
  for (const item of forceable.slice(1)) {
    const ms = parseTime(item.createdAt);
    // Neither is dated: fall back to queue order, which is already newest-last. Locally created
    // items are in flight before the server stamps them, so this is a real state, not a defence.
    if (bestMs === null && ms === null) {
      best = item;
      continue;
    }
    // A dated item beats an undated one; an undated one never displaces a dated one.
    if (ms === null) continue;
    // `>=` so the later arrival wins a tie, matching the order the queue is kept in.
    if (bestMs === null || ms >= bestMs) {
      best = item;
      bestMs = ms;
    }
  }
  return { kind: 'queued', id: best.id };
}

function parseTime(raw: string | null | undefined): number | null {
  if (!raw) return null;
  const ms = Date.parse(raw);
  return Number.isFinite(ms) ? ms : null;
}

export interface ComposerCtrlCueInput extends SendNowInput {
  /** Whether Ctrl (or Cmd on macOS) is currently held down. */
  ctrlHeld: boolean;
  /** Whether the session is actively working (so the separate "Send now" button appears for typed text). */
  isSessionBusy: boolean;
}

export interface ComposerCtrlCue {
  /** True when Ctrl+Enter has a live force-send target right now. */
  armed: boolean;
  /** The exact target Ctrl+Enter would force-send. */
  target: SendNowTarget;
  /** Render the double-up-arrow ("send all / force now") icon on the submit button. */
  showDoubleArrow: boolean;
  /** Flip the "Send now" pill to the solid highlighted primary accent. */
  highlightSendNow: boolean;
  /** Flip the submit arrow button to muted/outlined so "Send now" reads as the primary action. */
  demoteSubmitButton: boolean;
  /** Keep the submit button visible & enabled when composer is empty but a queued item can be force-sent. */
  forceShowSubmitForQueued: boolean;
}

export function resolveComposerCtrlCue(input: ComposerCtrlCueInput): ComposerCtrlCue {
  if (!input.ctrlHeld || input.isRecalling) {
    return {
      armed: false,
      target: { kind: 'none' },
      showDoubleArrow: false,
      highlightSendNow: false,
      demoteSubmitButton: false,
      forceShowSubmitForQueued: false,
    };
  }

  const target = resolveSendNowTarget(input);
  if (target.kind === 'none') {
    return {
      armed: false,
      target,
      showDoubleArrow: false,
      highlightSendNow: false,
      demoteSubmitButton: false,
      forceShowSubmitForQueued: false,
    };
  }

  if (target.kind === 'composer') {
    return {
      armed: true,
      target,
      showDoubleArrow: true,
      highlightSendNow: input.isSessionBusy,
      demoteSubmitButton: input.isSessionBusy,
      forceShowSubmitForQueued: false,
    };
  }

  // target.kind === 'queued' (composer is empty, queued prompt(s) ready to force-send)
  return {
    armed: true,
    target,
    showDoubleArrow: true,
    highlightSendNow: false,
    demoteSubmitButton: false,
    forceShowSubmitForQueued: true,
  };
}
