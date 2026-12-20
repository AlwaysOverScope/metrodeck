import assert from 'node:assert/strict';
import test from 'node:test';

import {
  ACCEPTED_PROMPT_EXPIRE_MS,
  ACCEPTED_PROMPT_GRACE_MS,
  PENDING_PROMPT_GRACE_MS,
  evaluateTranscriptSupersession,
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

/**
 * Acceptance vs. echo.
 *
 * The badge was telling readers their delivered messages had never been acknowledged. A session
 * whose child had exited cold-started on the prompt and took 13s to produce its first frame — the
 * daemon had the prompt the whole time and the agent answered it, but the transcript echo lost its
 * race with the 15s window. Acceptance is a separate fact from visibility, so it gets its own input.
 */
const ACCEPTED: PendingPromptInput = { ...JUST_SENT, accepted: true };

test('an accepted prompt is not called unacknowledged just because the echo is slow', () => {
  // The reported bug: 13s cold start, 15s window, message delivered and answered.
  const coldStart = { ...ACCEPTED, ageMs: 13_000 };
  assert.equal(pendingPromptDisposition(coldStart), 'pending');
  // And well past the old window, which is where it used to flip.
  assert.equal(
    pendingPromptDisposition({ ...ACCEPTED, ageMs: PENDING_PROMPT_GRACE_MS + 1 }),
    'pending',
    'the daemon has it; nothing is lost yet'
  );
});

test('an unaccepted prompt still escalates on the short window', () => {
  // Nothing took responsibility for this one, so the original behaviour must be untouched.
  assert.equal(
    pendingPromptDisposition({ ...JUST_SENT, ageMs: PENDING_PROMPT_GRACE_MS + 1 }),
    'unconfirmed'
  );
});

test('acceptance is not delivery — an accepted prompt escalates eventually', () => {
  // A prompt can be acked and then dropped below (pasted into a TUI that was mid-execution), so
  // acceptance must buy time rather than silence.
  assert.equal(
    pendingPromptDisposition({ ...ACCEPTED, ageMs: ACCEPTED_PROMPT_GRACE_MS + 1 }),
    'unconfirmed'
  );
  assert.equal(
    pendingPromptDisposition({ ...ACCEPTED, ageMs: ACCEPTED_PROMPT_GRACE_MS }),
    'pending',
    'the boundary itself is still pending'
  );
});

test('a durable record settles an accepted prompt at any age', () => {
  const ancient = { ...ACCEPTED, ageMs: 10 * ACCEPTED_PROMPT_GRACE_MS };
  assert.equal(pendingPromptDisposition({ ...ancient, reflected: true }), 'settled');
  assert.equal(pendingPromptDisposition({ ...ancient, queued: true }), 'settled');
});

test('an explicit graceMs still wins over the accepted window', () => {
  // Callers that know better keep control; otherwise this would be two knobs fighting.
  assert.equal(
    pendingPromptDisposition({ ...ACCEPTED, ageMs: 3000, graceMs: 1000 }),
    'unconfirmed'
  );
});

test('the accepted window covers a cold agent start with room to spare', () => {
  // 13s measured on a real cold start; the window should not be a near-miss away from it.
  assert.ok(
    ACCEPTED_PROMPT_GRACE_MS >= 60_000,
    `${ACCEPTED_PROMPT_GRACE_MS}ms is too tight for a cold start plus a poll interval`
  );
  assert.ok(
    ACCEPTED_PROMPT_GRACE_MS > PENDING_PROMPT_GRACE_MS,
    'acceptance must buy more time, not less'
  );
});

/**
 * In the engine's hands.
 *
 * `accepted` only turns true once the ack comes *back*, so every prompt spent its first seconds
 * on the short window — including the cold start that takes longer than the window itself. The
 * badge then fired on a prompt that was mid-delivery, which is the exact complaint: a message
 * reported as never acknowledged while it was being answered.
 */
const IN_OUTBOX: PendingPromptInput = { ...JUST_SENT, inOutbox: true };

test('a command the engine is still carrying is never called unacknowledged', () => {
  // No ack yet, well past the short window — but the sync engine still holds the command, so it
  // demonstrably has not been lost.
  assert.equal(
    pendingPromptDisposition({ ...IN_OUTBOX, ageMs: PENDING_PROMPT_GRACE_MS + 1 }),
    'pending'
  );
  assert.equal(
    pendingPromptDisposition({ ...IN_OUTBOX, ageMs: 10 * ACCEPTED_PROMPT_GRACE_MS }),
    'pending',
    'age gets no vote while the engine is still working on it'
  );
});

test('leaving the outbox unacknowledged still escalates', () => {
  // The entry is gone — acked or dropped — and nothing durable shows the message. That is the
  // state the badge exists for, and it must survive this change.
  assert.equal(
    pendingPromptDisposition({ ...JUST_SENT, ageMs: PENDING_PROMPT_GRACE_MS + 1 }),
    'unconfirmed'
  );
});

test('a durable record still settles a command that is in the outbox', () => {
  // Being carried must not outrank having actually arrived, or the bubble would linger next to
  // the real message it duplicates.
  assert.equal(pendingPromptDisposition({ ...IN_OUTBOX, reflected: true }), 'settled');
  assert.equal(pendingPromptDisposition({ ...IN_OUTBOX, queued: true }), 'settled');
});

test('an explicit grace does not override being in the engine', () => {
  // A caller tightening the window is asking "how long before I worry", and the answer while the
  // command is still held is "not yet".
  assert.equal(
    pendingPromptDisposition({ ...IN_OUTBOX, ageMs: 60_000, graceMs: 10 }),
    'pending'
  );
});

/**
 * Mid-turn.
 *
 * The third thing this badge got wrong, and the one that showed a fixed window was the wrong
 * instrument entirely. An ACP turn appends no user echo until it finishes — the daemon awaits the
 * whole prompt — so a turn that spends four minutes running shell commands has an accepted prompt,
 * no echo, and an expired 120s grace. The reader was told their message had never been
 * acknowledged while they watched the agent answer it.
 *
 * Turn duration has no upper bound, so no window can fix this. Activity can.
 */
const MID_TURN: PendingPromptInput = { ...ACCEPTED, turnActive: true };

test('an accepted prompt is never called unacknowledged while the agent is mid-turn', () => {
  // The reported bug: a long ACP turn, visibly running shell commands, badge showing.
  assert.equal(
    pendingPromptDisposition({ ...MID_TURN, ageMs: ACCEPTED_PROMPT_GRACE_MS + 1 }),
    'pending'
  );
  assert.equal(
    pendingPromptDisposition({ ...MID_TURN, ageMs: 30 * ACCEPTED_PROMPT_GRACE_MS }),
    'pending',
    'turn duration has no upper bound, so neither can the patience'
  );
});

test('a turn that ends with no echo still escalates', () => {
  // The other half, and the reason this suppresses rather than settles: once the turn is over,
  // a missing echo is real evidence of loss and the badge must still fire.
  assert.equal(
    pendingPromptDisposition({ ...ACCEPTED, turnActive: false, ageMs: ACCEPTED_PROMPT_GRACE_MS + 1 }),
    'unconfirmed'
  );
});

test('a mid-turn prompt that was never accepted still escalates', () => {
  // An agent can be mid-turn on an *earlier* prompt while this one was dropped on the way. Without
  // an ack there is nothing tying this message to the work being done, so the warning stands.
  assert.equal(
    pendingPromptDisposition({
      ...JUST_SENT,
      turnActive: true,
      ageMs: PENDING_PROMPT_GRACE_MS + 1,
    }),
    'unconfirmed'
  );
});

test('a durable record settles a mid-turn prompt', () => {
  // Being answered must not outrank having actually arrived, or the bubble would linger beside the
  // real message for the whole turn.
  assert.equal(pendingPromptDisposition({ ...MID_TURN, reflected: true }), 'settled');
  assert.equal(pendingPromptDisposition({ ...MID_TURN, queued: true }), 'settled');
});

test('an explicit grace does not override an active turn', () => {
  // Same reasoning as the outbox case: a caller tightening the window is asking "how long before I
  // worry", and while the agent is working the answer is still "not yet".
  assert.equal(
    pendingPromptDisposition({ ...MID_TURN, ageMs: 10 * 60_000, graceMs: 10 }),
    'pending'
  );
});

test('accepted prompts expire past ACCEPTED_PROMPT_EXPIRE_MS while unaccepted prompts stay unconfirmed', () => {
  assert.equal(
    pendingPromptDisposition({
      ...ACCEPTED,
      turnActive: false,
      inOutbox: false,
      ageMs: ACCEPTED_PROMPT_EXPIRE_MS + 1,
    }),
    'settled'
  );
  // Unaccepted prompt is NOT silently dropped by age
  assert.equal(
    pendingPromptDisposition({
      ...JUST_SENT,
      accepted: false,
      turnActive: false,
      inOutbox: false,
      ageMs: ACCEPTED_PROMPT_EXPIRE_MS + 1,
    }),
    'unconfirmed'
  );
  // Mid-turn accepted prompt stays pending even past expire ceiling
  assert.equal(
    pendingPromptDisposition({
      ...MID_TURN,
      ageMs: ACCEPTED_PROMPT_EXPIRE_MS + 60_000,
    }),
    'pending'
  );
});

test('accepted prompts settle when superseded by a newer real user message or post-turn assistant reply', () => {
  // Newer real user message settles an accepted prompt immediately
  assert.equal(
    pendingPromptDisposition({
      ...ACCEPTED,
      supersededByUser: true,
    }),
    'settled'
  );
  // Subsequent assistant reply settles once the turn ends (not while mid-turn)
  assert.equal(
    pendingPromptDisposition({
      ...ACCEPTED,
      turnActive: true,
      supersededByAssistant: true,
    }),
    'pending'
  );
  assert.equal(
    pendingPromptDisposition({
      ...ACCEPTED,
      turnActive: false,
      supersededByAssistant: true,
    }),
    'settled'
  );
  // Unaccepted/in-outbox prompts are NOT prematurely settled by supersession
  assert.equal(
    pendingPromptDisposition({
      ...JUST_SENT,
      supersededByUser: true,
      supersededByAssistant: true,
    }),
    'pending'
  );
});

test('evaluateTranscriptSupersession ignores synthetic overlays and prior replies while detecting newer turns', () => {
  const sentAtMs = Date.parse('2026-12-20T02:00:00Z');
  const prior = [
    { id: 'u1', role: 'user', text: 'first', created_at: '2026-12-20T01:59:00Z' },
    { id: 'a1', role: 'assistant', text: 'prior reply', created_at: '2026-12-20T01:59:50Z' },
    { id: 'pending-ev-1', role: 'user', text: 'overlay', created_at: '2026-12-20T02:00:05Z' },
    { id: 'q-1', role: 'user', text: 'queued', queued: true, created_at: '2026-12-20T02:00:06Z' },
  ];
  assert.deepEqual(
    evaluateTranscriptSupersession(prior, {
      sentAtMs,
      afterServerTs: '2026-12-20T01:59:00Z',
      baselineServerTs: '2026-12-20T01:59:50Z',
    }),
    { supersededByUser: false, supersededByAssistant: false }
  );

  const afterReply = [
    ...prior,
    { id: 'a2', role: 'assistant', text: 'new reply', created_at: '2026-12-20T02:00:08Z' },
  ];
  assert.deepEqual(
    evaluateTranscriptSupersession(afterReply, {
      sentAtMs,
      afterServerTs: '2026-12-20T01:59:00Z',
      baselineServerTs: '2026-12-20T01:59:50Z',
    }),
    { supersededByUser: false, supersededByAssistant: true }
  );

  const afterNewUser = [
    ...prior,
    { id: 'u2', role: 'user', text: 'follow up', created_at: '2026-12-20T02:00:10Z' },
  ];
  assert.deepEqual(
    evaluateTranscriptSupersession(afterNewUser, {
      sentAtMs,
      afterServerTs: '2026-12-20T01:59:00Z',
      baselineServerTs: '2026-12-20T01:59:50Z',
    }),
    { supersededByUser: true, supersededByAssistant: false }
  );
});
