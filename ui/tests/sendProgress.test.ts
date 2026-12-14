import assert from 'node:assert/strict';
import test from 'node:test';

import {
  promptBubbleStatus,
  sendProgress,
  type SendProgressInput,
} from '../src/utils/sendProgress.ts';

/**
 * Feedback while a prompt is being sent.
 *
 * The complaint these exist for: sending looked identical to having sent, so the wait afterwards
 * read as the app having stalled. The properties worth pinning are that a send in flight is always
 * visibly busy, that it always refuses a second send, and that the words used match which stage it
 * is actually at.
 */

const IDLE: SendProgressInput = {};

test('an idle composer is not busy and offers to send', () => {
  const p = sendProgress(IDLE);
  assert.equal(p.phase, 'idle');
  assert.equal(p.busy, false);
  assert.match(p.label, /send/i);
});

test('a send in flight is busy and says so', () => {
  // The whole bug: this case used to be indistinguishable from idle.
  const p = sendProgress({ sending: true });
  assert.equal(p.phase, 'sending');
  assert.equal(p.busy, true);
  assert.match(p.label, /sending/i);
});

test('a send that will be queued says queueing, not sending', () => {
  // Different outcome, different word — "sending" would imply it reaches the agent now.
  const p = sendProgress({ sending: true, willQueue: true });
  assert.equal(p.busy, true);
  assert.match(p.label, /queue/i);
  assert.ok(!/^sending/i.test(p.label), p.label);
});

test('an idle composer in front of a busy agent offers to queue', () => {
  const p = sendProgress({ willQueue: true });
  assert.equal(p.busy, false);
  assert.match(p.label, /queue/i);
});

test('uploading outranks sending', () => {
  // Attachments go up first and take the longest; reporting "sending" during that is the same
  // lie in a new place.
  const p = sendProgress({ uploading: true, sending: true });
  assert.equal(p.phase, 'uploading');
  assert.match(p.label, /uploading/i);
});

test('every non-idle phase is busy, and idle never is', () => {
  // The invariant the disabled state depends on: busy must mean "refuse a second send", or a
  // double Enter double-fires the same prompt.
  for (const input of [{ sending: true }, { uploading: true }, { uploading: true, willQueue: true }]) {
    assert.equal(sendProgress(input).busy, true, JSON.stringify(input));
  }
  for (const input of [IDLE, { willQueue: true }, { sending: false, uploading: false }]) {
    assert.equal(sendProgress(input).busy, false, JSON.stringify(input));
  }
});

test('a busy phase always has a short label for the narrow chip', () => {
  // The quick-send chip cannot fit "Uploading…", and an empty chip reads as a broken button.
  for (const input of [{ sending: true }, { uploading: true }]) {
    const p = sendProgress(input);
    assert.ok(p.shortLabel.trim().length > 0, JSON.stringify(input));
  }
});

test('every phase explains itself in a title', () => {
  for (const input of [IDLE, { sending: true }, { uploading: true }, { willQueue: true }]) {
    assert.ok(sendProgress(input).title.trim().length > 0, JSON.stringify(input));
  }
});

test('no arguments is the same as idle', () => {
  assert.deepEqual(sendProgress(), sendProgress({}));
});

/**
 * The tag on the optimistic bubble.
 */

test('a settled prompt shows no tag at all', () => {
  // The real message is on screen; a tag here would flash on every single send.
  assert.equal(promptBubbleStatus({ disposition: 'settled' }), null);
  assert.equal(promptBubbleStatus({ disposition: 'settled', accepted: true }), null);
});

test('a prompt with no ack yet reads as sending', () => {
  // Nothing has taken responsibility for it, so this is the genuinely in-flight window.
  assert.equal(promptBubbleStatus({ disposition: 'pending' }), 'sending');
  assert.equal(promptBubbleStatus({ disposition: 'pending', accepted: false }), 'sending');
});

test('an acked prompt reads as sent, not still sending', () => {
  // The daemon demonstrably has it and the remaining wait is the agent's. Saying "sending" for the
  // two minutes the accepted grace allows would be its own lie.
  assert.equal(promptBubbleStatus({ disposition: 'pending', accepted: true }), 'sent');
});

test('an unconfirmed prompt keeps its existing warning', () => {
  // This is the one that means something went wrong, and it must not be softened into "sending".
  assert.equal(promptBubbleStatus({ disposition: 'unconfirmed' }), 'unconfirmed');
  assert.equal(promptBubbleStatus({ disposition: 'unconfirmed', accepted: true }), 'unconfirmed');
});

test('sending and sent are distinct, and neither is the warning', () => {
  // Three states that must stay three states: in flight, accepted, and gone wrong.
  const sending = promptBubbleStatus({ disposition: 'pending' });
  const sent = promptBubbleStatus({ disposition: 'pending', accepted: true });
  const bad = promptBubbleStatus({ disposition: 'unconfirmed' });
  assert.equal(new Set([sending, sent, bad]).size, 3);
});
