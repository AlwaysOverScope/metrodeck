import assert from 'node:assert/strict';
import test from 'node:test';

import { queueTrayHint, type QueueHintInput } from '../src/utils/queueHint.ts';

/**
 * The queue tray's hint.
 *
 * The property worth pinning is not the exact prose — it is that the hint only promises automatic
 * delivery when something will actually deliver, and only asks for a click when a click is what is
 * needed. It previously said "Paused — click Send now to run" for an idle agent, which was true of
 * the old daemon and is now the opposite of what happens.
 */

/** Connected client, reachable machine, started session. */
const IDLE: QueueHintInput = { status: 'idle' };

const promisesAutomatic = (hint: string) => /automatically|automatic/i.test(hint);
const asksForAClick = (hint: string) => /send now|start it/i.test(hint);

test('an idle agent is told the queue runs on its own', () => {
  // The behaviour change, stated: this is the case that used to say "Paused".
  const hint = queueTrayHint(IDLE);
  assert.ok(promisesAutomatic(hint), hint);
  assert.ok(!/paused/i.test(hint), 'an idle agent is no longer paused');
});

test('a busy agent is told the queue drains off the current turn', () => {
  for (const status of ['working', 'provisioning']) {
    const hint = queueTrayHint({ status });
    assert.ok(promisesAutomatic(hint), `${status}: ${hint}`);
    assert.ok(!asksForAClick(hint), `${status} should not ask for a click`);
  }
});

test('a waiting_on_subagents agent runs queued prompts automatically without waiting for background tasks', () => {
  const hint = queueTrayHint({ status: 'waiting_on_subagents' });
  assert.ok(promisesAutomatic(hint), hint);
  assert.ok(!/when turn finishes/i.test(hint), hint);
  assert.ok(!asksForAClick(hint), hint);
});

test('needs_input waits for the human when a live blocking permission prompt is open', () => {
  // The supervisor deliberately refuses to answer a trust or permission prompt with the next
  // queued message, so the hint must not claim this one drains by itself.
  for (const input of [
    { status: 'needs_input' },
    { status: 'needs_input', hasBlockingPrompt: true },
  ]) {
    const hint = queueTrayHint(input);
    assert.ok(!promisesAutomatic(hint), hint);
    assert.match(hint, /answer/i);
  }
});

test('needs_input from an async ask_user question card still drains automatically', () => {
  const hint = queueTrayHint({ status: 'needs_input', hasBlockingPrompt: false });
  assert.ok(promisesAutomatic(hint), hint);
  assert.ok(!/waiting on your answer/i.test(hint), hint);
});

test('a stopped or errored session does not pretend a click will help', () => {
  // Send now cannot start a turn on a session that is not running; offering it sends people
  // clicking a button that silently does nothing.
  for (const status of ['stopped', 'error']) {
    const hint = queueTrayHint({ status });
    assert.ok(!promisesAutomatic(hint), `${status}: ${hint}`);
    assert.match(hint, /not running/i, status);
  }
});

test('a session that has not started yet says so', () => {
  const hint = queueTrayHint({ ...IDLE, pending: true });
  assert.match(hint, /starting session/i);
  assert.ok(promisesAutomatic(hint), hint);
});

test('an offline client reports its own outbox, not the daemon queue', () => {
  // These items have not reached the daemon, so no supervisor can be waiting on them.
  const hint = queueTrayHint({ ...IDLE, offline: true });
  assert.match(hint, /offline/i);
  assert.match(hint, /reconnect/i);
});

test('an unreachable machine outranks the agent status', () => {
  // The spec can still read `idle` while its host is gone; the host is the useful fact.
  const hint = queueTrayHint({ ...IDLE, infraOffline: true });
  assert.match(hint, /Machine to reconnect/i);
});

test('starting beats offline beats unreachable beats status', () => {
  // All four can be true at once after a reconnect, and the most specific stage should win so the
  // hint does not flip between three equally true sentences.
  const all: QueueHintInput = {
    pending: true,
    offline: true,
    infraOffline: true,
    status: 'working',
  };
  assert.match(queueTrayHint(all), /starting session/i);
  assert.match(queueTrayHint({ ...all, pending: false }), /offline/i);
  assert.match(queueTrayHint({ ...all, pending: false, offline: false }), /Machine/i);
});

test('an unknown or missing status still reads as automatic', () => {
  // Erring toward "automatic" is deliberate: the queue is on screen, so a prompt that fails to
  // start is visible, whereas a false "paused" makes people re-send by hand and duplicate it.
  for (const status of [undefined, null, '', 'some_new_status']) {
    const hint = queueTrayHint({ status });
    assert.ok(promisesAutomatic(hint), `${String(status)}: ${hint}`);
  }
});

test('every hint is plain prose with no emoji', () => {
  // House style, and these strings are easy to miss in review.
  const inputs: QueueHintInput[] = [
    IDLE,
    { status: 'working' },
    { status: 'needs_input' },
    { status: 'stopped' },
    { pending: true },
    { offline: true },
    { infraOffline: true },
  ];
  for (const input of inputs) {
    const hint = queueTrayHint(input);
    assert.ok(hint.trim().length > 0, 'a hint must not be empty');
    assert.ok(
      !/[\u{1F300}-\u{1FAFF}\u{2600}-\u{27BF}]/u.test(hint),
      `emoji in hint: ${hint}`
    );
  }
});
