import assert from 'node:assert/strict';
import test from 'node:test';

import { DRAFT_TYPING_IDLE_MS, draftTypingVisible } from '../src/utils/draftTyping.ts';

/**
 * The shimmering ellipsis that marks a draft as being typed right now.
 *
 * Small enough to be obvious and still has one case worth pinning: it annotates the `Draft:` line,
 * so it must never outlive the draft it is attached to.
 */

test('the session being typed into shows it', () => {
  assert.equal(draftTypingVisible('agent:a', 'agent:a', true), true);
});

test('other sessions do not', () => {
  // The rail renders every row from the same state, so this is the difference between marking one
  // session and marking the whole list.
  assert.equal(draftTypingVisible('agent:a', 'agent:b', true), false);
});

test('nobody typing shows nothing', () => {
  for (const key of [null, undefined, '']) {
    assert.equal(draftTypingVisible(key, 'agent:a', true), false, String(key));
  }
});

test('an empty draft never shimmers, even mid-keystroke', () => {
  // Deleting the last character is still a keystroke. Without this the row would drop its draft
  // text and keep a shimmering ellipsis attached to nothing.
  assert.equal(draftTypingVisible('agent:a', 'agent:a', false), false);
});

test('the idle window is a pause for thought, not a state to get stuck in', () => {
  assert.ok(
    DRAFT_TYPING_IDLE_MS >= 600 && DRAFT_TYPING_IDLE_MS <= 2000,
    `${DRAFT_TYPING_IDLE_MS}ms is outside the range that reads as "now"`
  );
});
