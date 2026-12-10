import assert from 'node:assert/strict';
import test from 'node:test';

import { shouldPersistDraft } from '../src/utils/chatDraftGate.ts';

/**
 * The draft composable's contract, exercised through the same ordering the composer uses.
 *
 * The composable itself needs a Vue reactivity scope and IndexedDB, neither of which exists in
 * this runner. What actually matters — and what loses your text when it is wrong — is the
 * ORDERING: the outgoing draft must be flushed before the field is repointed at the next
 * conversation. So that sequence is modelled directly here.
 */

interface Store {
  mem: Record<string, string>;
  disk: Record<string, string>;
}

/**
 * Mirrors `useChatDraft`'s switch handler: flush the old key, then load the new one.
 *
 * Returning early when the key is unchanged is not a shortcut — it is what Vue does. `watch`
 * only fires on a real change, so a re-render reporting the same conversation never reaches the
 * handler at all. Modelling it as a flush-and-reload would test a path that cannot happen, and
 * would wrongly suggest the live field needs protecting from it.
 */
function switchConversation(store: Store, from: string | null, to: string | null, live: string): string {
  if (from === to) return live;
  if (from && from !== to) {
    store.mem[from] = live;
    if (live) store.disk[from] = live;
    else delete store.disk[from];
  }
  if (!to) return '';
  if (Object.prototype.hasOwnProperty.call(store.mem, to)) return store.mem[to];
  return store.disk[to] ?? '';
}

function freshStore(): Store {
  return { mem: {}, disk: {} };
}

test('switching away and back keeps the half-written draft', () => {
  const s = freshStore();
  let live = switchConversation(s, null, 'agent-a', '');
  live = 'half a thought';
  live = switchConversation(s, 'agent-a', 'agent-b', live);
  assert.equal(live, '', 'agent-b should start empty');
  live = switchConversation(s, 'agent-b', 'agent-a', live);
  assert.equal(live, 'half a thought');
});

test('each conversation keeps its own draft', () => {
  const s = freshStore();
  let live = switchConversation(s, null, 'a', '');
  live = 'for a';
  live = switchConversation(s, 'a', 'b', live);
  live = 'for b';
  live = switchConversation(s, 'b', 'a', live);
  assert.equal(live, 'for a');
  live = switchConversation(s, 'a', 'b', live);
  assert.equal(live, 'for b');
});

test('a draft survives a reload once memory is gone', () => {
  const s = freshStore();
  let live = switchConversation(s, null, 'a', '');
  live = 'survives';
  switchConversation(s, 'a', null, live);
  // Reload: memory is lost, persisted storage is not.
  s.mem = {};
  const afterReload = switchConversation(s, null, 'a', '');
  assert.equal(afterReload, 'survives');
});

test('clearing after a send does not resurrect the old text', () => {
  const s = freshStore();
  let live = switchConversation(s, null, 'a', '');
  live = 'sent already';
  // clear() writes '' through immediately rather than waiting on the debounce.
  s.mem['a'] = '';
  delete s.disk['a'];
  live = '';
  live = switchConversation(s, 'a', 'b', live);
  live = switchConversation(s, 'b', 'a', live);
  assert.equal(live, '');
});

test('switching to the same conversation does not wipe the draft', () => {
  const s = freshStore();
  let live = switchConversation(s, null, 'a', '');
  live = 'still typing';
  // A re-render that reports the same key must be a no-op, not a flush-and-reload of ''.
  const same = switchConversation(s, 'a', 'a', live);
  assert.equal(same, 'still typing');
});

test('an empty draft clears its persisted copy rather than lingering', () => {
  const s = freshStore();
  let live = switchConversation(s, null, 'a', '');
  live = 'temporary';
  live = switchConversation(s, 'a', 'b', live);
  live = switchConversation(s, 'b', 'a', live);
  assert.equal(live, 'temporary');
  live = '';
  switchConversation(s, 'a', 'b', live);
  assert.ok(!('a' in s.disk), 'emptied draft should not stay on disk');
});

/**
 * The persist gate. Three separate reasons not to write through, each one a different way of
 * losing someone's half-written message if it is collapsed into the others.
 */

test('an ordinary keystroke in a real conversation is persisted', () => {
  assert.equal(shouldPersistDraft({ loading: false, paused: false, hasKey: true }), true);
});

test('text we put there ourselves during a switch is not written back', () => {
  assert.equal(shouldPersistDraft({ loading: true, paused: false, hasKey: true }), false);
});

test('a recalled queued prompt is not written over the stashed draft', () => {
  // The composer is borrowed to edit a queued message; persisting it would overwrite the draft
  // the user stashed and resurrect the queued text on a reload.
  assert.equal(shouldPersistDraft({ loading: false, paused: true, hasKey: true }), false);
});

test('with no conversation there is nothing to file a draft under', () => {
  assert.equal(shouldPersistDraft({ loading: false, paused: false, hasKey: false }), false);
});

test('any single reason is enough to withhold the write', () => {
  for (const loading of [true, false]) {
    for (const paused of [true, false]) {
      for (const hasKey of [true, false]) {
        const expected = !loading && !paused && hasKey;
        assert.equal(
          shouldPersistDraft({ loading, paused, hasKey }),
          expected,
          `loading=${loading} paused=${paused} hasKey=${hasKey}`
        );
      }
    }
  }
});
