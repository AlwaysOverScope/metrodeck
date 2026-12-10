/**
 * Walking back through queued prompts from the composer with the arrow keys.
 *
 * Shell-style history recall: Up at the top of the composer pulls the most recently queued prompt
 * in so it can be edited in place, Up again reaches the one before it, and Down walks back out to
 * whatever you were typing.
 *
 * The cursor is kept separate from the queue array because the two run in opposite directions —
 * the queue is in run order (index 0 goes next), while recall starts from the newest thing you
 * queued. Conflating them is the kind of off-by-one that silently edits the wrong message.
 */

/** Cursor value meaning "not recalling — this is your own draft". */
export const DRAFT_CURSOR = -1;

export type RecallDirection = 'older' | 'newer';

/**
 * Whether Up should recall rather than move the caret.
 *
 * Only from the first line, so Up stays a normal caret movement inside a multi-line draft, and
 * only with a collapsed selection, so it cannot destroy a selection the user is extending.
 */
export function canStartRecall(opts: {
  value: string;
  selectionStart: number;
  selectionEnd: number;
  queueLength: number;
}): boolean {
  if (opts.queueLength <= 0) return false;
  if (opts.selectionStart !== opts.selectionEnd) return false;
  return !opts.value.slice(0, opts.selectionStart).includes('\n');
}

/**
 * Next cursor position, clamped at both ends.
 *
 * Up from the oldest queued prompt stays there rather than wrapping — wrapping to the newest
 * would look like the list jumped, and there is no "end of history" to announce.
 */
export function moveRecallCursor(
  cursor: number,
  direction: RecallDirection,
  queueLength: number
): number {
  if (queueLength <= 0) return DRAFT_CURSOR;
  if (direction === 'older') {
    return Math.min(cursor + 1, queueLength - 1);
  }
  return Math.max(cursor - 1, DRAFT_CURSOR);
}

/**
 * Queue array index for a cursor, or `null` while on your own draft.
 *
 * Reversed: the queue runs front-to-back, recall runs newest-first.
 */
export function queueIndexForCursor(cursor: number, queueLength: number): number | null {
  if (cursor <= DRAFT_CURSOR || queueLength <= 0) return null;
  if (cursor >= queueLength) return null;
  return queueLength - 1 - cursor;
}

/**
 * Cursor to use after the queue changes under an active recall.
 *
 * A prompt can drain or be revoked while you are editing one. Clamping to the new last position
 * keeps you on a real message instead of silently saving your edit over an unrelated one.
 */
export function clampRecallCursor(cursor: number, queueLength: number): number {
  if (cursor <= DRAFT_CURSOR) return DRAFT_CURSOR;
  if (queueLength <= 0) return DRAFT_CURSOR;
  return Math.min(cursor, queueLength - 1);
}

/** Human position for the recall banner: "2 of 3", counted in run order. */
export function recallPositionLabel(cursor: number, queueLength: number): string {
  const index = queueIndexForCursor(cursor, queueLength);
  if (index === null) return '';
  return `${index + 1} of ${queueLength}`;
}
