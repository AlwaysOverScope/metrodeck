import assert from 'node:assert/strict';
import test from 'node:test';

import {
  correlateTranscript,
  trailingInterruptDivider,
  type ChatTranscriptMessage,
} from '../src/utils/chatMessage.ts';

/**
 * Contract for the correlator now shared by the Work and SpecFlow chat views.
 *
 * This is the piece that decides what a "turn" is, so these pin the grouping rules themselves
 * rather than the rendering. Both views call it, so a change here silently changes both.
 */

const assistant = (
  id: string,
  over: Partial<ChatTranscriptMessage> = {}
): ChatTranscriptMessage => ({ id, role: 'assistant', text: '', ...over });

const user = (id: string, text: string, over: Partial<ChatTranscriptMessage> = {}) =>
  ({ id, role: 'user', text, ...over }) as ChatTranscriptMessage;

// ── grouping ────────────────────────────────────────────────────────────────

test('thinking, tool calls and the reply collapse into one turn', () => {
  const { items } = correlateTranscript([
    assistant('a1', { thinking: 'let me look' }),
    assistant('a2', { tool_calls: [{ name: 'Read', summary: 'src/main.rs' }] }),
    assistant('a3', { text: 'The bug is in the parser.' }),
  ]);
  assert.equal(items.length, 1, 'three messages are one reply, not three blocks');
  assert.deepEqual(items[0].thoughts, ['let me look']);
  assert.equal(items[0].calls.length, 1);
  assert.equal(items[0].text, 'The bug is in the parser.');
});

test('a reply with no further tools closes its block, so a later wakeup is its own turn', () => {
  const { items } = correlateTranscript([
    assistant('a1', { tool_calls: [{ name: 'Bash', summary: 'cargo test' }] }),
    assistant('a2', { text: 'Tests pass.' }),
    // An async wakeup arriving later must not be appended to the finished reply.
    assistant('a3', { text: 'Timer fired 10s later.' }),
  ]);
  assert.equal(items.length, 2);
  assert.equal(items[0].text, 'Tests pass.');
  assert.equal(items[1].text, 'Timer fired 10s later.');
});

test('brief transition text before more tools becomes a note, not the reply body', () => {
  const { items } = correlateTranscript([
    assistant('a1', { tool_calls: [{ name: 'Read', summary: 'a.ts' }] }),
    assistant('a2', { text: 'Now checking the other file.' }),
    assistant('a3', { tool_calls: [{ name: 'Read', summary: 'b.ts' }] }),
    assistant('a4', { text: 'Both files agree.' }),
  ]);
  assert.equal(items.length, 1);
  assert.deepEqual(items[0].notes, ['Now checking the other file.']);
  assert.equal(items[0].text, 'Both files agree.');
});

test('long prose is the body even when tool calls follow', () => {
  const long = 'x'.repeat(200);
  const { items } = correlateTranscript([
    assistant('a1', { tool_calls: [{ name: 'Read', summary: 'a.ts' }], text: long }),
    assistant('a2', { tool_calls: [{ name: 'Read', summary: 'b.ts' }] }),
  ]);
  assert.equal(items.length, 1);
  assert.equal(items[0].text, long, '200 chars is a real answer, not a transition note');
  assert.deepEqual(items[0].notes, []);
});

test('a user message ends the assistant block before it', () => {
  const { items } = correlateTranscript([
    assistant('a1', { tool_calls: [{ name: 'Bash', summary: 'ls' }] }),
    user('u1', 'stop there'),
  ]);
  assert.deepEqual(items.map((i) => i.role), ['assistant', 'user']);
});

// ── filtering ───────────────────────────────────────────────────────────────

test('harness plumbing never reaches the feed', () => {
  const { items } = correlateTranscript([
    user('u1', '<task-notification>done</task-notification>'),
    user('u2', '<system-reminder>be good</system-reminder>'),
    user('u3', '<local-command-stdout>x</local-command-stdout>'),
    user('u4', '<command-name>/foo</command-name>'),
    user('u5', 'a real message'),
  ]);
  assert.equal(items.length, 1);
  assert.equal(items[0].text, 'a real message');
});

// Two independent rules skip a queued prompt, and each needs its own case — covering only one
// lets the other be deleted without any test noticing.
test('a queued-flagged message is not duplicated in the feed', () => {
  const { items } = correlateTranscript(
    [user('u1', 'queued text', { queued: true }), user('u2', 'not queued')],
    { queuedNorms: new Set(['queued text']) }
  );
  assert.deepEqual(items.map((i) => i.text), ['not queued']);
});

test('an optimistic pending-ev echo of a queued prompt is not duplicated either', () => {
  // This one is not flagged `queued`; it is recognised by its id prefix instead.
  const { items } = correlateTranscript(
    [user('pending-ev-1', 'queued text'), user('u2', 'not queued')],
    { queuedNorms: new Set(['queued text']) }
  );
  assert.deepEqual(items.map((i) => i.text), ['not queued']);
});

test('without a queue tray nothing is skipped', () => {
  const { items } = correlateTranscript([
    user('u1', 'queued text', { queued: true }),
    user('pending-ev-1', 'queued text'),
  ]);
  assert.equal(items.length, 2, 'a view with no queue must show every message');
});

// ── interrupts ──────────────────────────────────────────────────────────────

test('a dangling interrupt is handed back, not emitted', () => {
  const { items, trailingInterrupt } = correlateTranscript([
    assistant('a1', { text: 'working on it' }),
    user('u1', '[Request interrupted by user]'),
  ]);
  // Held, because a user message arriving next may want it as an inline tag. Emitting it here
  // would take that choice away from the caller — Work attaches it to a pending prompt.
  assert.ok(trailingInterrupt, 'should be returned for the caller to place');
  assert.equal(trailingInterrupt?.kind, 'turn');
  assert.ok(!items.some((i) => i.interruptedKind), 'must not already be in the items');
});

test('an interrupt followed by a message becomes a tag on that message', () => {
  const { items, trailingInterrupt } = correlateTranscript([
    user('u1', '[Request interrupted by user]'),
    user('u2', 'actually do this instead'),
  ]);
  assert.equal(trailingInterrupt, null, 'consumed by the following message');
  assert.equal(items.length, 1);
  assert.equal(items[0].text, 'actually do this instead');
  assert.equal(items[0].interruptedKind, 'turn');
});

test('tool-use interrupts keep their own kind', () => {
  const { trailingInterrupt } = correlateTranscript([
    user('u1', '[Request interrupted by user for tool use]'),
  ]);
  assert.equal(trailingInterrupt?.kind, 'tool_use');
});

test('trailingInterruptDivider turns a dangling marker into a system turn', () => {
  const { trailingInterrupt } = correlateTranscript([user('u1', '[Request interrupted by user]')]);
  assert.ok(trailingInterrupt);
  const divider = trailingInterruptDivider(trailingInterrupt!);
  assert.equal(divider.role, 'system');
  assert.equal(divider.interruptedKind, 'turn');
  assert.ok(divider.text.length > 0);
});

// ── structured messages ─────────────────────────────────────────────────────

test('injected prompts keep their structured card through correlation', () => {
  const { items } = correlateTranscript([
    user(
      'u1',
      `[MetroDeck Code Review APPROVED] "Some title" on branch 'feat/x' (PR created: https://example.com/pr/1). Review is complete.`
    ),
  ]);
  assert.equal(items.length, 1);
  assert.ok(items[0].specialMessage, 'an approval must not fall through as a plain bubble');
  assert.equal(items[0].specialMessage?.kind, 'code_review');
});

test('error and system turns pass through with their role intact', () => {
  const { items } = correlateTranscript([
    { id: 'e1', role: 'error', text: 'reply is incomplete' },
    { id: 's1', role: 'system', text: 'session restarted' },
  ]);
  assert.deepEqual(items.map((i) => i.role), ['error', 'system']);
  assert.equal(items[0].text, 'reply is incomplete');
});

// ── edges ───────────────────────────────────────────────────────────────────

test('an empty transcript produces nothing to render', () => {
  const { items, trailingInterrupt } = correlateTranscript([]);
  assert.deepEqual(items, []);
  assert.equal(trailingInterrupt, null);
});

test('nullable model and created_at from the wire are tolerated', () => {
  // `AgentTranscriptMessage` types both as `string | null`; neither view should have to map first.
  const { items } = correlateTranscript([
    assistant('a1', { text: 'hi', model: null, created_at: null }),
  ]);
  assert.equal(items.length, 1);
  assert.equal(items[0].model, undefined);
  assert.equal(items[0].created_at, undefined);
});
