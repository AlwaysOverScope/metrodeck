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

// ── the post-#64 ACP shape ──────────────────────────────────────────────────

/**
 * ACP used to emit ONE fat assistant message per turn. Since #64 it emits one per Claude
 * assistant message, which is the shape the on-disk JSONL has always produced for tmux — so both
 * transports now feed this correlator the same thing.
 *
 * Pinned here because turn boundaries are owned elsewhere while the grouping is owned by this
 * file, and #64 changed the former without the latter noticing. If the shape moves again, these
 * fail rather than the chat quietly rendering one reply as several.
 */

test('an ACP turn split across assistant messages still reads as one reply', () => {
  const { items } = correlateTranscript([
    assistant('a1', { text: 'Checking the config:', tool_calls: [{ name: 'Read', summary: 'a.toml' }] }),
    assistant('a2', { text: 'Now the other file:', tool_calls: [{ name: 'Read', summary: 'b.toml' }] }),
    assistant('a3', { text: 'Both files set the same port.' }),
  ]);
  assert.equal(items.length, 1, 'three messages are one turn, not three blocks');
  assert.equal(items[0].calls.length, 2, 'each message brings its own calls to the shared work log');
  assert.deepEqual(items[0].notes, ['Checking the config:', 'Now the other file:']);
  assert.equal(items[0].text, 'Both files set the same port.');
});

test('narration arriving without its tool calls does not split the turn', () => {
  // Holds because the lookahead asks whether the NEXT message carries tools or reasoning, not
  // whether this one does.
  const { items } = correlateTranscript([
    assistant('a1', { text: 'Let me check the config.' }),
    assistant('a2', { tool_calls: [{ name: 'Read', summary: 'a.toml' }] }),
    assistant('a3', { text: 'Port 8420.' }),
  ]);
  assert.equal(items.length, 1);
  assert.deepEqual(items[0].notes, ['Let me check the config.']);
  assert.equal(items[0].text, 'Port 8420.');
});

test('narration followed by reasoning alone does not split the turn', () => {
  // The lookahead has to count reasoning as "the turn is still going", not just tool calls:
  // Claude routinely emits a thinking block between the narration and the work.
  const { items } = correlateTranscript([
    assistant('a1', { text: 'Let me think about the config.' }),
    assistant('a2', { thinking: 'both files declare a port, compare them' }),
    assistant('a3', { tool_calls: [{ name: 'Read', summary: 'a.toml' }] }),
    assistant('a4', { text: 'Port 8420.' }),
  ]);
  assert.equal(items.length, 1);
  assert.deepEqual(items[0].notes, ['Let me think about the config.']);
  assert.deepEqual(items[0].thoughts, ['both files declare a port, compare them']);
  assert.equal(items[0].text, 'Port 8420.');
});

test('consecutive text-only replies stay separate turns', () => {
  // Measured on the AGY transport: 59 of these across 59 transcripts, and every one is a
  // distinct reply arriving later — "Started two more 10-second timers" then "Timer #1 is up!"
  // seconds later, or a progress note then its result two minutes on. None is a truncated answer
  // continuing, so grouping them would merge replies the operator received separately.
  //
  // Claude does not produce this shape at all: a text-only assistant message ends the turn
  // unless it stopped on `max_tokens`, which does not occur in 10,911 measured records.
  //
  // The invariant the grouping rests on is narrower than either "a mid-turn message is never
  // text-only" (AGY makes those routinely) or "a text-only assistant message means the reply is
  // complete" (a truncated ACP stream keeps its partial text as exactly that). What the code
  // needs is only a boundary, not completeness:
  //
  //   a text-only assistant message ENDS ITS BLOCK — nothing following belongs to the same reply
  //
  // Which holds for all three observed shapes, for three different reasons: Claude ends the turn,
  // AGY has moved on to a separate reply, and a cut-off ACP stream has nothing left to send. A
  // `max_tokens` continuation is the one shape that would violate it, and it has never occurred.
  const { items } = correlateTranscript([
    assistant('a1', { text: 'Started two more 10-second timers.' }),
    assistant('a2', { text: 'Timer #1 is up. Still waiting on the other two.' }),
    assistant('a3', { text: 'Timers #2 and #3 are both up. All timers have finished.' }),
  ]);
  assert.equal(items.length, 3, 'three replies the operator received separately');
  assert.deepEqual(items.map((i) => i.calls.length), [0, 0, 0]);
});

test('a cut-off reply keeps its partial text as content, with the marker beneath it', () => {
  // The case that separates "ends its block" from "is a complete reply": ACP keeps the text that
  // did arrive and appends an error-role truncation marker. The partial text is still the end of
  // its block — the stream died, so nothing follows it — which is why closing there is right even
  // though the reply plainly is not finished.
  const { items } = correlateTranscript([
    { id: 'u1', role: 'user', text: 'explain the config' },
    { id: 'a1', role: 'assistant', text: 'Here is the first half of an answ' },
    { id: 'e1', role: 'error', text: 'Reply above is incomplete — the stream ended (exit code 9)' },
  ]);
  assert.deepEqual(items.map((i) => i.role), ['user', 'assistant', 'error']);
  assert.equal(
    items[1].text,
    'Here is the first half of an answ',
    'the partial text is the reply body, not an activity note — it is what you read'
  );
  assert.deepEqual(items[1].notes, [], 'burying it in the work log would hide the only answer');
  assert.match(items[2].text, /incomplete/);
});

test('the old one-blob-per-turn ACP shape still groups', () => {
  // The running daemon predates #64, so both shapes are live at once until it is deployed.
  const { items } = correlateTranscript([
    assistant('a1', {
      text: 'Checked both files. Both set the same port.',
      tool_calls: [
        { name: 'Read', summary: 'a.toml' },
        { name: 'Read', summary: 'b.toml' },
      ],
    }),
  ]);
  assert.equal(items.length, 1);
  assert.equal(items[0].calls.length, 2);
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

// ── stale synthetic pending-ev-* overlays ───────────────────────────────────

test('stale pending-ev-* older by position than the newest real user message is dropped', () => {
  const { items } = correlateTranscript([
    user('pending-ev-1', 'stale overlay above', { created_at: '2026-12-20T01:00:00Z' }),
    user('u1', 'delivered prompt', { created_at: '2026-12-20T01:00:05Z' }),
    assistant('a1', { text: 'done' }),
  ]);
  assert.deepEqual(
    items.map((i) => i.id),
    ['u1', 'a1']
  );
});

test('stale pending-ev-* lingering below a newer real user message with older timestamp is dropped', () => {
  const { items } = correlateTranscript([
    user('u1', 'newer delivered prompt', { created_at: '2026-12-20T01:00:10Z' }),
    assistant('a1', { text: 'working on it' }),
    user('pending-ev-2', 'stale overlay below', { created_at: '2026-12-20T01:00:02Z' }),
  ]);
  assert.deepEqual(
    items.map((i) => i.id),
    ['u1', 'a1']
  );
});

test('a genuinely newer trailing pending-ev-* after the newest real user message is kept', () => {
  const { items } = correlateTranscript([
    user('u1', 'earlier delivered prompt', { created_at: '2026-12-20T01:00:00Z' }),
    assistant('a1', { text: 'answered' }),
    user('pending-ev-3', 'just sent prompt', { created_at: '2026-12-20T01:00:15Z' }),
  ]);
  assert.deepEqual(
    items.map((i) => i.id),
    ['u1', 'a1', 'pending-ev-3']
  );
});
