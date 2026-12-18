import assert from 'node:assert/strict';
import test from 'node:test';

import {
  resolveComposerCtrlCue,
  resolveSendNowTarget,
  type SendNowInput,
} from '../src/utils/sendNowTarget.ts';

/**
 * What Ctrl/Cmd+Enter acts on.
 *
 * The chord keeps one meaning — send now — and the context picks the target. The case this was
 * added for is the gap right after pressing Enter on a busy session: the prompt is queued, the
 * composer is empty, and the "Send now" button has vanished along with the text that justified it.
 */

const T = (n: number) => `2026-12-13T09:0${n}:00.000Z`;

const EMPTY: SendNowInput = {
  composerHasContent: false,
  isRecalling: false,
  queued: [],
};

test('text in the composer is always the target', () => {
  // That is the message the reader is looking at, queue or no queue.
  assert.deepEqual(
    resolveSendNowTarget({
      ...EMPTY,
      composerHasContent: true,
      queued: [{ id: 'q1', createdAt: T(1) }],
    }),
    { kind: 'composer' }
  );
});

test('an empty composer forces the prompt just queued', () => {
  // The reported gap: Enter queued it, the composer emptied, and the button went with the text.
  assert.deepEqual(
    resolveSendNowTarget({
      ...EMPTY,
      queued: [
        { id: 'old', createdAt: T(1) },
        { id: 'newest', createdAt: T(3) },
        { id: 'middle', createdAt: T(2) },
      ],
    }),
    { kind: 'queued', id: 'newest' }
  );
});

test('the newest is chosen, not the head of the queue', () => {
  // Taking the head would run something queued minutes ago instead of the one being chased.
  const out = resolveSendNowTarget({
    ...EMPTY,
    queued: [
      { id: 'head', createdAt: T(1) },
      { id: 'tail', createdAt: T(9) },
    ],
  });
  assert.deepEqual(out, { kind: 'queued', id: 'tail' });
});

test('nothing queued and nothing typed does nothing', () => {
  assert.deepEqual(resolveSendNowTarget(EMPTY), { kind: 'none' });
});

test('mid-recall the chord is left alone', () => {
  // It already means "save this edit" there. Silently turning it into "send something else" is
  // the kind of surprise that makes a shortcut untrustworthy.
  assert.deepEqual(
    resolveSendNowTarget({
      ...EMPTY,
      isRecalling: true,
      composerHasContent: true,
      queued: [{ id: 'q1', createdAt: T(1) }],
    }),
    { kind: 'none' }
  );
});

test('a prompt waiting on a disconnected machine is never the target', () => {
  // Forcing one cannot work, so picking it would turn the shortcut into a confusing no-op.
  assert.deepEqual(
    resolveSendNowTarget({
      ...EMPTY,
      queued: [{ id: 'blocked', createdAt: T(5), waitingForInfra: 'mac-mini' }],
    }),
    { kind: 'none' }
  );
});

test('a blocked newest falls through to the newest runnable one', () => {
  const out = resolveSendNowTarget({
    ...EMPTY,
    queued: [
      { id: 'runnable', createdAt: T(2) },
      { id: 'blocked', createdAt: T(8), waitingForInfra: 'mac-mini' },
    ],
  });
  assert.deepEqual(out, { kind: 'queued', id: 'runnable' });
});

test('queued prompts with no timestamps fall back to queue order', () => {
  // Locally-created items can be in flight before the server stamps them; the list is already
  // kept in order, so the last one is still the most recent.
  const out = resolveSendNowTarget({
    ...EMPTY,
    queued: [{ id: 'first' }, { id: 'second' }],
  });
  assert.deepEqual(out, { kind: 'queued', id: 'second' });
});

test('two prompts queued in the same instant resolve to the later one', () => {
  // A batch submit can stamp several identically; the queue is kept newest-last, so list order
  // is the tiebreak that matches what the reader just did.
  const out = resolveSendNowTarget({
    ...EMPTY,
    queued: [
      { id: 'earlier', createdAt: T(5) },
      { id: 'later', createdAt: T(5) },
    ],
  });
  assert.deepEqual(out, { kind: 'queued', id: 'later' });
});

test('Ctrl held with empty composer and queued messages shows double arrow and arms send-queued', () => {
  const cue = resolveComposerCtrlCue({
    ctrlHeld: true,
    isSessionBusy: true,
    composerHasContent: false,
    isRecalling: false,
    queued: [
      { id: 'q1', createdAt: T(1) },
      { id: 'q2', createdAt: T(2) },
    ],
  });
  assert.equal(cue.armed, true);
  assert.deepEqual(cue.target, { kind: 'queued', id: 'q2' });
  assert.equal(cue.showDoubleArrow, true);
  assert.equal(cue.forceShowSubmitForQueued, true);
  assert.equal(cue.highlightSendNow, false);
  assert.equal(cue.demoteSubmitButton, false);
});

test('Ctrl held with text on a busy session flips highlight onto Send now and demotes the double-arrow submit button', () => {
  const cue = resolveComposerCtrlCue({
    ctrlHeld: true,
    isSessionBusy: true,
    composerHasContent: true,
    isRecalling: false,
    queued: [],
  });
  assert.equal(cue.armed, true);
  assert.deepEqual(cue.target, { kind: 'composer' });
  assert.equal(cue.showDoubleArrow, true);
  assert.equal(cue.highlightSendNow, true);
  assert.equal(cue.demoteSubmitButton, true);
  assert.equal(cue.forceShowSubmitForQueued, false);
});

test('Ctrl held with text on an idle session shows double arrow without demoting submit', () => {
  const cue = resolveComposerCtrlCue({
    ctrlHeld: true,
    isSessionBusy: false,
    composerHasContent: true,
    isRecalling: false,
    queued: [],
  });
  assert.equal(cue.armed, true);
  assert.equal(cue.showDoubleArrow, true);
  assert.equal(cue.highlightSendNow, false);
  assert.equal(cue.demoteSubmitButton, false);
});

test('Ctrl released or mid-recall leaves composer buttons in their default state', () => {
  assert.equal(
    resolveComposerCtrlCue({
      ctrlHeld: false,
      isSessionBusy: true,
      composerHasContent: true,
      isRecalling: false,
      queued: [{ id: 'q1', createdAt: T(1) }],
    }).armed,
    false
  );
  assert.equal(
    resolveComposerCtrlCue({
      ctrlHeld: true,
      isSessionBusy: true,
      composerHasContent: true,
      isRecalling: true,
      queued: [{ id: 'q1', createdAt: T(1) }],
    }).armed,
    false
  );
});

test('a malformed timestamp does not win over a real one', () => {
  const out = resolveSendNowTarget({
    ...EMPTY,
    queued: [
      { id: 'real', createdAt: T(4) },
      { id: 'junk', createdAt: 'not a date' },
    ],
  });
  assert.deepEqual(out, { kind: 'queued', id: 'real' });
});

test('a single queued prompt is the target whatever its stamp looks like', () => {
  assert.deepEqual(resolveSendNowTarget({ ...EMPTY, queued: [{ id: 'only' }] }), {
    kind: 'queued',
    id: 'only',
  });
});
