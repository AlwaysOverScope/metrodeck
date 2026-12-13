import assert from 'node:assert/strict';
import test from 'node:test';

import {
  PENDING_PROMPT_GRACE_MS,
  pendingPromptDisposition,
  shouldKeepPendingPrompt,
  type PendingPromptInput,
} from '../src/utils/pendingPromptLifecycle.ts';

/**
 * The fate of the optimistic bubble shown for a prompt you just sent.
 *
 * It used to be swept on a 15s timer whether or not the message had landed anywhere durable, so a
 * prompt that never reached the agent was deleted — the only copy of it, silently. The property
 * these tests exist for is the one that was missing: **an unacknowledged prompt is kept.**
 */

/** Just sent, nothing confirming it yet. */
const JUST_SENT: PendingPromptInput = {
  reflected: false,
  queued: false,
  ageMs: 500,
};

test('a prompt the transcript has echoed is settled', () => {
  // The durable record arrived, so the local copy has done its job.
  assert.equal(pendingPromptDisposition({ ...JUST_SENT, reflected: true }), 'settled');
});

test('a prompt the server queued is settled', () => {
  // The queue tray renders it instead, and that survives a reload.
  assert.equal(pendingPromptDisposition({ ...JUST_SENT, queued: true }), 'settled');
});

test('a prompt sent moments ago is simply pending', () => {
  assert.equal(pendingPromptDisposition(JUST_SENT), 'pending');
  assert.equal(
    pendingPromptDisposition({ ...JUST_SENT, ageMs: PENDING_PROMPT_GRACE_MS }),
    'pending',
    'the grace boundary is still pending'
  );
});

test('an unacknowledged prompt becomes unconfirmed, and is KEPT', () => {
  // The bug, stated as a test: past the grace period with nothing confirming it, the old code
  // deleted the item. It must survive, so the reader still has their words.
  const stale = { ...JUST_SENT, ageMs: PENDING_PROMPT_GRACE_MS + 1 };
  assert.equal(pendingPromptDisposition(stale), 'unconfirmed');
  assert.equal(shouldKeepPendingPrompt('unconfirmed'), true);
});

test('only a settled prompt is dropped', () => {
  // The inverse of the above, since "which states are dropped" is the whole decision.
  assert.equal(shouldKeepPendingPrompt('settled'), false);
  assert.equal(shouldKeepPendingPrompt('pending'), true);
});

test('age never overrides a durable record', () => {
  // An old prompt that DID land must still settle — otherwise every long turn would end with a
  // permanent "not acknowledged" bubble next to the message it duplicates.
  const old = { ...JUST_SENT, ageMs: 10 * 60 * 1000 };
  assert.equal(pendingPromptDisposition({ ...old, reflected: true }), 'settled');
  assert.equal(pendingPromptDisposition({ ...old, queued: true }), 'settled');
});

test('the grace period is configurable for callers that need a different one', () => {
  assert.equal(pendingPromptDisposition({ ...JUST_SENT, ageMs: 3000, graceMs: 1000 }), 'unconfirmed');
  assert.equal(pendingPromptDisposition({ ...JUST_SENT, ageMs: 3000, graceMs: 9000 }), 'pending');
});

test('a clock that moved under us reads as pending, not unconfirmed', () => {
  // Suspend/resume and NTP steps both produce a nonsense age. Claiming a healthy message was not
  // acknowledged is the more alarming way to be wrong, and the next refresh settles it anyway.
  for (const ageMs of [Number.NaN, Number.POSITIVE_INFINITY, -5000]) {
    assert.equal(pendingPromptDisposition({ ...JUST_SENT, ageMs }), 'pending', String(ageMs));
  }
});

test('the grace period is long enough to not cry wolf', () => {
  // A transcript round trip is a second or two; this only fires when something is actually wrong.
  assert.ok(
    PENDING_PROMPT_GRACE_MS >= 5_000,
    `${PENDING_PROMPT_GRACE_MS}ms would flag healthy sends`
  );
});
