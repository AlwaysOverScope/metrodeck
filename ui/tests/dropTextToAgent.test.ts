import assert from 'node:assert/strict';
import test from 'node:test';

import {
  MAX_DROPPED_PROMPT_CHARS,
  dragCarriesText,
  dropTargetRefusalMessage,
  droppedPromptRefusalMessage,
  prepareDroppedPrompt,
  resolveDropTarget,
  type DroppedPromptRefusal,
  type DropTargetRefusal,
} from '../src/utils/dropTextToAgent.ts';

/**
 * Dragging a selection onto another agent to send it there.
 *
 * A drop is a send, and a send cannot be taken back, so the refusals matter as much as the happy
 * path: an accidental drag must not fire a transcript at an agent, and a refusal must say why
 * rather than silently doing nothing.
 */

test('a selection becomes the prompt verbatim', () => {
  // The request was to send the text. Quoting or attributing it would answer a different one.
  const result = prepareDroppedPrompt('  look at the queue supervisor  ');
  assert.deepEqual(result, { ok: true, text: 'look at the queue supervisor' });
});

test('a multi-line selection keeps its shape', () => {
  // Dragging a code block is the obvious use; collapsing it would make that useless.
  const code = 'fn main() {\n    println!("hi");\n}';
  const result = prepareDroppedPrompt(code);
  assert.equal(result.ok && result.text, code);
});

test('windows line endings are normalised', () => {
  // A selection dragged out of a terminal should behave like one from the chat.
  const result = prepareDroppedPrompt('one\r\ntwo');
  assert.equal(result.ok && result.text, 'one\ntwo');
});

test('a whitespace-only selection is refused, not sent', () => {
  for (const raw of ['', '   ', '\n\n', '\t']) {
    const result = prepareDroppedPrompt(raw);
    assert.equal(result.ok, false, JSON.stringify(raw));
    assert.equal(result.ok === false && result.reason, 'empty');
  }
});

test('a drag carrying nothing is refused', () => {
  for (const raw of [null, undefined]) {
    const result = prepareDroppedPrompt(raw);
    assert.equal(result.ok === false && result.reason, 'no-text');
  }
});

test('an enormous selection is refused rather than truncated', () => {
  // `Ctrl+A` and a stray drag is one slip from sending a whole transcript. Sending the front half
  // of it would be a quieter failure than declining.
  const huge = 'x'.repeat(MAX_DROPPED_PROMPT_CHARS + 1);
  const result = prepareDroppedPrompt(huge);
  assert.equal(result.ok, false);
  assert.equal(result.ok === false && result.reason, 'too-long');
  assert.equal(result.ok === false && result.chars, huge.length);
});

test('a selection exactly at the cap is accepted', () => {
  const atCap = 'x'.repeat(MAX_DROPPED_PROMPT_CHARS);
  assert.equal(prepareDroppedPrompt(atCap).ok, true);
});

test('the cap is generous enough for any deliberate selection', () => {
  // Small enough to stop an accident, large enough that highlighting a long passage never trips.
  assert.ok(MAX_DROPPED_PROMPT_CHARS >= 5_000, 'too small for a real selection');
  assert.ok(MAX_DROPPED_PROMPT_CHARS <= 100_000, 'too large to catch an accident');
});

test('every refusal explains itself', () => {
  const reasons: DroppedPromptRefusal[] = ['no-text', 'empty', 'too-long'];
  for (const r of reasons) {
    assert.ok(droppedPromptRefusalMessage(r).trim().length > 0, r);
  }
});

/** Choosing the target. */

test('a started session is a valid target', () => {
  assert.deepEqual(resolveDropTarget({ entityId: 'agent-1', label: 'worker' }), {
    ok: true,
    agentId: 'agent-1',
  });
});

test('a session that has not started yet declines the drop', () => {
  // It has no agent to address. Declining is better than inventing a second holding area, and the
  // reader can drop again a moment later — nothing is swallowed in the meantime.
  const result = resolveDropTarget({ label: 'spawning…' });
  assert.equal(result.ok, false);
  assert.equal(result.ok === false && result.reason, 'not-started');
});

test('dropping a session text back onto itself is treated as a slip', () => {
  // If they meant to say it there, the composer is already open on that session.
  const result = resolveDropTarget({ entityId: 'agent-1' }, 'agent-1');
  assert.equal(result.ok === false && result.reason, 'same-session');
});

test('a different session is fine even when a source is known', () => {
  assert.equal(resolveDropTarget({ entityId: 'agent-2' }, 'agent-1').ok, true);
});

test('with no known source, any started session accepts', () => {
  // Text dragged in from outside the app has no originating session.
  assert.equal(resolveDropTarget({ entityId: 'agent-1' }, null).ok, true);
  assert.equal(resolveDropTarget({ entityId: 'agent-1' }).ok, true);
});

test('every target refusal explains itself', () => {
  const reasons: DropTargetRefusal[] = ['not-started', 'same-session'];
  for (const r of reasons) {
    assert.ok(dropTargetRefusalMessage(r).trim().length > 0, r);
  }
});

/** Deciding whether to light up a row mid-drag. */

test('a text drag lights up the row', () => {
  assert.equal(dragCarriesText(['text/plain']), true);
  assert.equal(dragCarriesText(['text/plain', 'text/html']), true);
});

test('a drag with no text does not', () => {
  // Dragging a file over the rail must not pretend it can be sent as a prompt.
  assert.equal(dragCarriesText(['Files']), false);
  assert.equal(dragCarriesText([]), false);
  assert.equal(dragCarriesText(undefined), false);
});
