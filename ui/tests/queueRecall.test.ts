import assert from 'node:assert/strict';
import test from 'node:test';

import {
  canStartRecall,
  clampRecallCursor,
  DRAFT_CURSOR,
  moveRecallCursor,
  queueIndexForCursor,
  recallPositionLabel,
} from '../src/utils/queueRecall.ts';

/**
 * Recall runs newest-first while the queue runs in run order, so the mapping between the two is
 * where this can go quietly wrong — editing the wrong queued message looks like it worked.
 */

// ── when Up recalls instead of moving the caret ─────────────────────────────

const base = { value: 'hello', selectionStart: 0, selectionEnd: 0, queueLength: 2 };

test('Up from the first line recalls', () => {
  assert.equal(canStartRecall(base), true);
  assert.equal(canStartRecall({ ...base, selectionStart: 5, selectionEnd: 5 }), true);
});

test('Up from a later line is a normal caret move', () => {
  // Otherwise Up could never walk up through a multi-line prompt.
  const value = 'first line\nsecond line';
  assert.equal(
    canStartRecall({ ...base, value, selectionStart: value.length, selectionEnd: value.length }),
    false
  );
});

test('the boundary is the first newline, not the first character', () => {
  const value = 'first line\nsecond';
  // Caret at the end of line 1 still counts as the top.
  assert.equal(canStartRecall({ ...base, value, selectionStart: 10, selectionEnd: 10 }), true);
  // One past it is on line 2.
  assert.equal(canStartRecall({ ...base, value, selectionStart: 11, selectionEnd: 11 }), false);
});

test('an active selection is never clobbered', () => {
  // Shift+Up extends a selection; recalling would throw it away.
  assert.equal(canStartRecall({ ...base, selectionStart: 0, selectionEnd: 4 }), false);
});

test('an empty queue has nothing to recall', () => {
  assert.equal(canStartRecall({ ...base, queueLength: 0 }), false);
});

test('an empty composer recalls', () => {
  assert.equal(canStartRecall({ ...base, value: '' }), true);
});

// ── walking the cursor ──────────────────────────────────────────────────────

test('Up walks from the draft back through the queue', () => {
  let c = DRAFT_CURSOR;
  c = moveRecallCursor(c, 'older', 3);
  assert.equal(c, 0, 'first Up lands on the newest queued prompt');
  c = moveRecallCursor(c, 'older', 3);
  assert.equal(c, 1);
  c = moveRecallCursor(c, 'older', 3);
  assert.equal(c, 2);
});

test('Up at the oldest stays put rather than wrapping', () => {
  // Wrapping would look like the list jumped, with nothing to announce the end.
  assert.equal(moveRecallCursor(2, 'older', 3), 2);
});

test('Down walks back out to the draft and stops there', () => {
  let c = 1;
  c = moveRecallCursor(c, 'newer', 3);
  assert.equal(c, 0);
  c = moveRecallCursor(c, 'newer', 3);
  assert.equal(c, DRAFT_CURSOR, 'returns to what you were typing');
  c = moveRecallCursor(c, 'newer', 3);
  assert.equal(c, DRAFT_CURSOR);
});

test('an empty queue collapses any cursor back to the draft', () => {
  assert.equal(moveRecallCursor(2, 'older', 0), DRAFT_CURSOR);
  assert.equal(moveRecallCursor(DRAFT_CURSOR, 'older', 0), DRAFT_CURSOR);
});

// ── mapping to the queue ────────────────────────────────────────────────────

test('the first Up reaches the LAST prompt in run order', () => {
  // The queue runs front-to-back, so the newest thing you queued is at the end. Reading this the
  // wrong way round edits the message that is about to run instead of the one you just typed.
  assert.equal(queueIndexForCursor(0, 3), 2);
  assert.equal(queueIndexForCursor(1, 3), 1);
  assert.equal(queueIndexForCursor(2, 3), 0);
});

test('a single queued prompt maps to index 0', () => {
  assert.equal(queueIndexForCursor(0, 1), 0);
});

test('the draft cursor maps to no queue entry', () => {
  assert.equal(queueIndexForCursor(DRAFT_CURSOR, 3), null);
});

test('a cursor past the end maps to nothing rather than a wrong entry', () => {
  assert.equal(queueIndexForCursor(3, 3), null);
  assert.equal(queueIndexForCursor(9, 3), null);
  assert.equal(queueIndexForCursor(0, 0), null);
});

// ── the queue changing mid-recall ───────────────────────────────────────────

test('a drained queue drops recall back to the draft', () => {
  assert.equal(clampRecallCursor(2, 0), DRAFT_CURSOR);
});

test('a shrinking queue clamps instead of pointing past the end', () => {
  // Two prompts drained while editing the third — stay on a real message.
  assert.equal(clampRecallCursor(2, 1), 0);
  assert.equal(clampRecallCursor(5, 3), 2);
});

test('a growing queue leaves the cursor alone', () => {
  assert.equal(clampRecallCursor(1, 4), 1);
});

test('the draft cursor survives any queue change', () => {
  assert.equal(clampRecallCursor(DRAFT_CURSOR, 0), DRAFT_CURSOR);
  assert.equal(clampRecallCursor(DRAFT_CURSOR, 7), DRAFT_CURSOR);
});

// ── the banner ──────────────────────────────────────────────────────────────

test('the position is reported in run order, matching the tray numbering', () => {
  // The tray numbers prompts 1..N in run order, so recall has to agree with it or the banner
  // points at a different row than the one being edited.
  assert.equal(recallPositionLabel(0, 3), '3 of 3');
  assert.equal(recallPositionLabel(2, 3), '1 of 3');
  assert.equal(recallPositionLabel(0, 1), '1 of 1');
});

test('there is no position to report on your own draft', () => {
  assert.equal(recallPositionLabel(DRAFT_CURSOR, 3), '');
  assert.equal(recallPositionLabel(0, 0), '');
});
