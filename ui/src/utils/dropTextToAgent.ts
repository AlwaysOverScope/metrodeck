/**
 * Dropping selected text onto a session to send it there.
 *
 * A text selection is already draggable in every browser — dragging one produces a `dragstart`
 * carrying `text/plain` with no help from us — so only the receiving half needs building. That
 * makes "select a passage, drag it onto another agent, it goes to them" close to free, and it
 * saves the copy, switch session, click composer, paste, send round trip entirely.
 *
 * The decisions worth stating, since a drop is a send and a send is not undoable:
 *
 *   - **Verbatim.** The selection is what gets sent, with no quoting or attribution wrapper. The
 *     request was to send the text; reformatting it would be answering a different one. An agent
 *     receiving a bare fragment has less context than it might like, but that is the sender's
 *     call to make in what they select.
 *   - **Bounded.** A drag can accidentally carry a whole transcript — `Ctrl+A` then a stray drag
 *     is one slip away — and silently firing half a megabyte at an agent is worse than refusing.
 *     The cap is generous enough that no deliberate selection hits it.
 *   - **Refused, not truncated.** Cutting a selection in half and sending the front of it would
 *     be a quieter failure than declining with a reason.
 */

/**
 * Longest selection accepted, in characters.
 *
 * Roughly five thousand tokens: far past any passage someone means to highlight and drag, far
 * short of a whole conversation.
 */
export const MAX_DROPPED_PROMPT_CHARS = 20_000;

export type DroppedPromptRefusal = 'no-text' | 'empty' | 'too-long';

export type DroppedPrompt =
  | { ok: true; text: string }
  | { ok: false; reason: DroppedPromptRefusal; chars?: number };

/** Turn whatever a drop carried into a prompt, or say why it cannot be one. */
export function prepareDroppedPrompt(raw: string | null | undefined): DroppedPrompt {
  if (raw === null || raw === undefined) return { ok: false, reason: 'no-text' };

  // Normalise line endings so a selection dragged out of a terminal matches one from the chat.
  const text = raw.replace(/\r\n/g, '\n').trim();
  if (!text) return { ok: false, reason: 'empty' };
  if (text.length > MAX_DROPPED_PROMPT_CHARS) {
    return { ok: false, reason: 'too-long', chars: text.length };
  }
  return { ok: true, text };
}

/** What to tell the reader when a drop is refused. */
export function droppedPromptRefusalMessage(refusal: DroppedPromptRefusal): string {
  switch (refusal) {
    case 'too-long':
      return `Selection is longer than ${MAX_DROPPED_PROMPT_CHARS.toLocaleString()} characters`;
    case 'empty':
      return 'That selection is only whitespace';
    case 'no-text':
      return 'That drag carried no text';
  }
}

export interface DropTargetSession {
  /** Absent until the daemon has created the session. */
  entityId?: string;
  label?: string;
}

export type DropTargetRefusal = 'not-started' | 'same-session';

export type DropTarget =
  | { ok: true; agentId: string }
  | { ok: false; reason: DropTargetRefusal };

/**
 * Whether a session can receive a dropped prompt.
 *
 * A session still being spawned has no agent to address yet. Rather than inventing a second
 * holding area for dropped text, the row simply declines the drop — the reader can drop it again
 * a moment later, and nothing is silently swallowed in the meantime.
 */
export function resolveDropTarget(
  target: DropTargetSession,
  sourceAgentId?: string | null
): DropTarget {
  if (!target.entityId) return { ok: false, reason: 'not-started' };
  // Dropping a session's own text back onto itself is a slip, not an instruction — the reader
  // already has a composer open on that session if they meant to say it.
  if (sourceAgentId && target.entityId === sourceAgentId) {
    return { ok: false, reason: 'same-session' };
  }
  return { ok: true, agentId: target.entityId };
}

/** What to tell the reader when a target declines. */
export function dropTargetRefusalMessage(refusal: DropTargetRefusal): string {
  switch (refusal) {
    case 'not-started':
      return 'That session has not started yet';
    case 'same-session':
      return 'That text is already in this session';
  }
}

/**
 * Whether a drag looks like it is carrying text we could accept.
 *
 * Used during `dragover` to decide whether to show the row as a drop target. The payload itself
 * is deliberately not read here: browsers withhold drag data until the drop for privacy, so the
 * only thing available mid-drag is the list of types being offered.
 */
export function dragCarriesText(types: readonly string[] | undefined): boolean {
  if (!types) return false;
  return types.includes('text/plain');
}
