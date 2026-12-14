import assert from 'node:assert/strict';
import test from 'node:test';

import {
  transcriptCarriesIdentity,
  transcriptHasCommand,
  type IdentifiableMessage,
} from '../src/utils/promptIdentity.ts';

/**
 * Recognising your own message by identity rather than by its text.
 *
 * From a measured failure: the same 150-character prompt was sent at 04:28 and again at 04:51.
 * Both echoes were in the transcript, byte-identical. The client could only match on text inside a
 * window, so the first optimistic copy never settled — it sat on screen for 22 minutes warning the
 * message had never been acknowledged, which is what provoked the second send.
 */

const TMUX_MSG =
  'Also we have a weird issue with tmux where sometimes the first message i send after a few minutes idle shows sent, but never ends up in the tmux chat.';

const transcript: IdentifiableMessage[] = [
  { role: 'user', text: 'earlier thing', command_id: 'cmd-old' } as IdentifiableMessage,
  { role: 'user', text: TMUX_MSG, command_id: 'cmd-first' } as IdentifiableMessage,
  { role: 'assistant', text: 'working on it' } as IdentifiableMessage,
  { role: 'user', text: TMUX_MSG, command_id: 'cmd-second' } as IdentifiableMessage,
];

test('a prompt finds its own echo among identical ones', () => {
  // The whole point: two messages with the same text, told apart.
  assert.equal(transcriptHasCommand(transcript, 'cmd-first'), true);
  assert.equal(transcriptHasCommand(transcript, 'cmd-second'), true);
});

test('a command with no echo yet is not claimed by an identical one', () => {
  // A third send of the same words must not settle against the first two.
  assert.equal(transcriptHasCommand(transcript, 'cmd-third'), false);
});

test('a missing command id never matches', () => {
  // Pending prompts have no command id until the send path returns one, and messages the daemon
  // could not attribute have none either. Neither may be read as a match.
  for (const id of [undefined, null, '']) {
    assert.equal(transcriptHasCommand(transcript, id), false, String(id));
  }
});

test('an unattributed transcript never matches anything', () => {
  // An older daemon stamps nothing. Every lookup must miss so the caller keeps its text fallback
  // rather than settling — or dropping — a copy it cannot actually account for.
  const plain: IdentifiableMessage[] = [
    { role: 'user', command_id: null },
    { role: 'user' },
  ];
  assert.equal(transcriptHasCommand(plain, 'cmd-first'), false);
  assert.equal(transcriptCarriesIdentity(plain), false);
});

test('identity is detected when the daemon has stamped anything at all', () => {
  assert.equal(transcriptCarriesIdentity(transcript), true);
  assert.equal(transcriptCarriesIdentity([{ role: 'user', command_id: '' }]), false);
});

test('an empty transcript is simply a miss, not a crash', () => {
  assert.equal(transcriptHasCommand([], 'cmd-first'), false);
  assert.equal(transcriptCarriesIdentity([]), false);
});

test('the search is not limited to a tail window', () => {
  // The window is exactly what kept going wrong: an echo that had scrolled out of the last few
  // messages was invisible to the old matcher. Identity has no reason to care how far back it is.
  const long: IdentifiableMessage[] = [
    { role: 'user', command_id: 'cmd-ancient' },
    ...Array.from({ length: 500 }, (_, i) => ({ role: 'assistant', command_id: `noise-${i}` })),
  ];
  assert.equal(transcriptHasCommand(long, 'cmd-ancient'), true);
});

test('a match is by exact id, not by prefix or substring', () => {
  // Command ids are UUIDv7, so a prefix match would collide across prompts sent in the same
  // millisecond — the exact case where getting it wrong settles the wrong copy.
  const msgs: IdentifiableMessage[] = [{ role: 'user', command_id: 'cmd-abc123' }];
  assert.equal(transcriptHasCommand(msgs, 'cmd-abc'), false);
  assert.equal(transcriptHasCommand(msgs, 'cmd-abc123'), true);
  // And the other direction: a stored id that is a prefix of the one being looked up must miss
  // too, or a later prompt would settle against an earlier one's echo.
  const stored: IdentifiableMessage[] = [{ role: 'user', command_id: 'cmd-abc' }];
  assert.equal(transcriptHasCommand(stored, 'cmd-abc123'), false);
});
