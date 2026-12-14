import assert from 'node:assert/strict';
import test from 'node:test';

import { interpretPromptAck } from '../src/utils/promptAck.ts';

/**
 * Reading the server's answer to a sent prompt.
 *
 * The send path used to read this off the outbox entry, which has no `result` field — a cast hid
 * that from the compiler, so the "the server queued it" branch never ran at all. The property
 * worth protecting here is the one that loses messages when it is wrong: **no answer is not the
 * same as a delivery**, and the local copy has to survive it.
 */

interface Item {
  id: string;
}

test('a queued reply hands the message to the tray, with the queue the server reports', () => {
  const out = interpretPromptAck<Item>({
    ok: true,
    result: { queued: true, items: [{ id: 'q1' }, { id: 'q2' }] },
  });
  assert.equal(out.queued, true);
  assert.deepEqual(out.items, [{ id: 'q1' }, { id: 'q2' }]);
  assert.equal(out.unknown, false);
  assert.equal(out.rejected, false);
});

test('a delivered reply leaves the message in the chat', () => {
  // The agent took it, so there is no queue entry to hand it to.
  const out = interpretPromptAck<Item>({ ok: true, result: { queued: false } });
  assert.equal(out.queued, false);
  assert.equal(out.items, null);
  assert.equal(out.unknown, false);
});

test('no answer is unknown — never a delivery', () => {
  // Offline, or the ack did not arrive in the window. The outbox is still holding the command,
  // and treating this as "delivered" is exactly how a message gets dropped from the UI while it
  // is still in flight.
  for (const ack of [null, undefined]) {
    const out = interpretPromptAck<Item>(ack);
    assert.equal(out.unknown, true, String(ack));
    assert.equal(out.queued, false, String(ack));
    assert.equal(out.rejected, false, String(ack));
    assert.equal(out.items, null, String(ack));
  }
});

test('a rejection is surfaced with its reason rather than swallowed', () => {
  const out = interpretPromptAck<Item>({ ok: false, error: 'agent is shutting down' });
  assert.equal(out.rejected, true);
  assert.equal(out.error, 'agent is shutting down');
  assert.equal(out.queued, false);
  assert.equal(out.unknown, false);
});

test('a rejection with no reason still says something', () => {
  // "undefined" in a toast is worse than a plain sentence.
  for (const error of [null, undefined, '   ']) {
    const out = interpretPromptAck<Item>({ ok: false, error });
    assert.equal(out.rejected, true);
    assert.ok(out.error && out.error.length > 0, String(error));
  }
});

test('a replayed command uses the original outcome', () => {
  // `deduplicated` means the server recognised the retry and returned what happened the first
  // time. That is the truth about this prompt, so it is read exactly like a fresh answer.
  const out = interpretPromptAck<Item>({
    ok: true,
    deduplicated: true,
    result: { queued: true, items: [{ id: 'q1' }] },
  });
  assert.equal(out.queued, true);
  assert.deepEqual(out.items, [{ id: 'q1' }]);
});

test('a reply with no result at all is a delivery, not a crash', () => {
  // Older daemons, and commands whose handler returns nothing.
  for (const ack of [{ ok: true }, { ok: true, result: null }, { ok: true, result: 'done' }]) {
    const out = interpretPromptAck<Item>(ack);
    assert.equal(out.queued, false, JSON.stringify(ack));
    assert.equal(out.items, null, JSON.stringify(ack));
    assert.equal(out.unknown, false, JSON.stringify(ack));
  }
});

test('queued is only believed when it is literally true', () => {
  // A truthy-but-not-true value means the shape changed, and guessing would move a delivered
  // message into the tray where nothing will ever run it.
  for (const queued of ['true', 1, {}, []]) {
    const out = interpretPromptAck<Item>({ ok: true, result: { queued } });
    assert.equal(out.queued, false, JSON.stringify(queued));
  }
});

test('a malformed items field does not become a queue', () => {
  // Replacing the tray's contents with garbage would hide prompts that really are queued.
  for (const items of ['q1', 42, { 0: 'q1' }, null]) {
    const out = interpretPromptAck<Item>({ ok: true, result: { queued: true, items } });
    assert.equal(out.queued, true, JSON.stringify(items));
    assert.equal(out.items, null, JSON.stringify(items));
  }
});
