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

test('an empty composer forces the first queued prompt in FIFO order', () => {
  assert.deepEqual(
    resolveSendNowTarget({
      ...EMPTY,
      queued: [
        { id: 'middle', createdAt: T(2) },
        { id: 'first', createdAt: T(1) },
        { id: 'newest', createdAt: T(3) },
      ],
    }),
    { kind: 'queued', id: 'first' }
  );
});

test('the head of the queue is chosen, not the most recent', () => {
  const out = resolveSendNowTarget({
    ...EMPTY,
    queued: [
      { id: 'head', createdAt: T(1) },
      { id: 'tail', createdAt: T(9) },
    ],
  });
  assert.deepEqual(out, { kind: 'queued', id: 'head' });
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

test('a blocked head falls through to the first runnable queued prompt', () => {
  const out = resolveSendNowTarget({
    ...EMPTY,
    queued: [
      { id: 'blocked', createdAt: T(1), waitingForInfra: 'mac-mini' },
      { id: 'runnable-first', createdAt: T(2) },
      { id: 'runnable-later', createdAt: T(8) },
    ],
  });
  assert.deepEqual(out, { kind: 'queued', id: 'runnable-first' });
});

test('queued prompts with no timestamps fall back to first in queue order', () => {
  // Locally-created items can be in flight before the server stamps them; the list is already
  // kept in FIFO order, so the first entry is the head.
  const out = resolveSendNowTarget({
    ...EMPTY,
    queued: [{ id: 'first' }, { id: 'second' }],
  });
  assert.deepEqual(out, { kind: 'queued', id: 'first' });
});

test('two prompts queued in the same instant resolve to the earlier one', () => {
  // A batch submit can stamp several identically; keep FIFO list order so the first entry wins.
  const out = resolveSendNowTarget({
    ...EMPTY,
    queued: [
      { id: 'earlier', createdAt: T(5) },
      { id: 'later', createdAt: T(5) },
    ],
  });
  assert.deepEqual(out, { kind: 'queued', id: 'earlier' });
});

test('Ctrl held with empty composer and queued messages shows double arrow and arms first queued item', () => {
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
  assert.deepEqual(cue.target, { kind: 'queued', id: 'q1' });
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
