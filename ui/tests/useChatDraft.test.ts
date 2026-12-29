import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';

import {
  createCollabDraftClearQueue,
  effectiveDraftTextForFlush,
  resolveInitialSelectedSessionKey,
  shouldFlushDraftValue,
  shouldPersistDraft,
} from '../src/utils/chatDraftGate.ts';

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

test('shouldFlushDraftValue refuses to wipe a saved draft with an unhydrated empty mount', () => {
  // Returning from Settings remounts WorkView with `selectedKey` populated before draft hydration:
  // an unhydrated empty string must NEVER clobber what is already saved on disk.
  assert.equal(
    shouldFlushDraftValue({ value: '', sessionKey: 'agent:1', hydratedKey: null }),
    false
  );
  assert.equal(
    shouldFlushDraftValue({ value: '', sessionKey: 'agent:1', hydratedKey: 'agent:2' }),
    false
  );
  // Once hydrated for that session, intentionally deleting the text clears it.
  assert.equal(
    shouldFlushDraftValue({ value: '', sessionKey: 'agent:1', hydratedKey: 'agent:1' }),
    true
  );
  // Explicit send clear always clears immediately.
  assert.equal(
    shouldFlushDraftValue({ value: '', sessionKey: 'agent:1', hydratedKey: null, forceClear: true }),
    true
  );
  // Non-empty text is always safe to save.
  assert.equal(
    shouldFlushDraftValue({ value: 'my long prompt', sessionKey: 'agent:1', hydratedKey: null }),
    true
  );
});

test('resolveInitialSelectedSessionKey restores the session open before visiting Settings', () => {
  const keys = ['agent:a', 'agent:b', 'agent:c'];
  // Remount after Settings: currentKey is null, savedKey restores agent:b instead of jumping to agent:a
  assert.equal(
    resolveInitialSelectedSessionKey({ currentKey: null, savedKey: 'agent:b', sessionKeys: keys }),
    'agent:b'
  );
  // If already selected and still present, keep it
  assert.equal(
    resolveInitialSelectedSessionKey({
      currentKey: 'agent:c',
      savedKey: 'agent:b',
      sessionKeys: keys,
    }),
    'agent:c'
  );
  // If saved session was deleted, fall back cleanly to first available
  assert.equal(
    resolveInitialSelectedSessionKey({
      currentKey: null,
      savedKey: 'agent:gone',
      sessionKeys: keys,
    }),
    'agent:a'
  );
  assert.equal(
    resolveInitialSelectedSessionKey({ currentKey: null, savedKey: null, sessionKeys: [] }),
    null
  );
});

test('effectiveDraftTextForFlush protects stashed draft while recalling a queued prompt', () => {
  assert.equal(
    effectiveDraftTextForFlush({
      liveText: 'recalled queued item',
      isRecalling: true,
      stashedDraft: 'my original unsent prompt',
    }),
    'my original unsent prompt'
  );
  assert.equal(
    effectiveDraftTextForFlush({
      liveText: 'typing normally',
      isRecalling: false,
      stashedDraft: '',
    }),
    'typing normally'
  );
});

test('createCollabDraftClearQueue flushes offline clears on reconnect and blocks stale snapshot resurrection', () => {
  const q = createCollabDraftClearQueue();
  const payload = {
    roomId: 'draft:proj1:specflow:ag-1',
    projectId: 'proj1',
    sessionKey: 'specflow:ag-1',
    version: 3,
  };

  // Clear happens while collab WS is offline
  q.recordOfflineClear(payload);
  assert.equal(q.pendingDraftClears.has('specflow:ag-1'), true);
  // Any incoming remote draft/snapshot before flush is ignored
  assert.equal(q.shouldIgnoreIncomingDraft('specflow:ag-1', true), true);
  assert.equal(q.shouldIgnoreIncomingDraft('specflow:ag-1', false), true);

  // Collab reconnects -> flush publishDraftClear BEFORE applying snapshots
  const published: typeof payload[] = [];
  q.flushOnReconnect((p) => published.push(p));
  assert.deepEqual(published, [payload]);
  assert.equal(q.pendingDraftClears.size, 0);

  // Stale room_snapshot arriving right after reconnect is STILL ignored so sent text never resurrects
  assert.equal(q.shouldIgnoreIncomingDraft('specflow:ag-1', true), true);
  // A genuinely new live remote edit after reconnect lifts the guard and is allowed
  assert.equal(q.shouldIgnoreIncomingDraft('specflow:ag-1', false), false);
  assert.equal(q.shouldIgnoreIncomingDraft('specflow:ag-1', true), false);

  // If the user types a brand-new local draft before reconnect, the offline clear is cancelled
  q.recordOfflineClear(payload);
  q.markLocalDraftEdited('specflow:ag-1');
  const publishedAfterEdit: typeof payload[] = [];
  q.flushOnReconnect((p) => publishedAfterEdit.push(p));
  assert.deepEqual(publishedAfterEdit, []);
  assert.equal(q.shouldIgnoreIncomingDraft('specflow:ag-1', true), false);
});

test('useChatDraft cancels collabTimer in clear() and flushes offline pendingDraftClears on reconnect', () => {
  const src = fs.readFileSync(
    path.resolve(import.meta.dirname, '../src/composables/useChatDraft.ts'),
    'utf8'
  );
  // Verify clear() cancels the pending 80ms collabTimer immediately
  const clearBody = src.slice(src.indexOf('function clear()'), src.indexOf('function readSync('));
  assert.match(clearBody, /if\s*\(\s*collabTimer\s*\)\s*\{\s*clearTimeout\(collabTimer\);\s*collabTimer\s*=\s*null;\s*\}/);
  assert.match(clearBody, /recordOfflineClear/);
  // Verify reconnect watcher flushes pending clears before stale snapshots apply
  assert.match(src, /pendingDraftClears/);
  assert.match(src, /collab\.connectionState/);
  assert.match(src, /flushPendingDraftClears\(\)/);
  assert.match(src, /shouldIgnoreIncomingDraft/);
});
