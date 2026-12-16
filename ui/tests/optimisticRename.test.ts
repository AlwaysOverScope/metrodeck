import assert from 'node:assert/strict';
import test from 'node:test';

import {
  applyRename,
  renameNeedsCorrection,
  revertRename,
  type RenameTargets,
} from '../src/utils/optimisticRename.ts';

/**
 * Showing a rename immediately, and putting it back if the save fails.
 *
 * The rollback is the risky half: a session's name is held in three collections under two
 * different keys, and missing one would leave the UI disagreeing with itself — a worse outcome
 * than the wait this replaces.
 */

function targets() {
  return {
    agent: { name: 'old' },
    clawtree: { nickname: 'old' },
    entity: { name: 'old' },
  };
}

test('a rename reaches all three holders at once', () => {
  const t = targets();
  applyRename(t, 'new');
  assert.equal(t.agent.name, 'new');
  assert.equal(t.clawtree.nickname, 'new');
  assert.equal(t.entity.name, 'new');
});

test('a failed save puts every holder back', () => {
  // THE property. Anything left showing the new name after a failure is a lie on screen.
  const t = targets();
  const snapshot = applyRename(t, 'new');
  revertRename(t, snapshot);
  assert.equal(t.agent.name, 'old');
  assert.equal(t.clawtree.nickname, 'old');
  assert.equal(t.entity.name, 'old');
});

test('holders that differed before are each restored to their own value', () => {
  // They can legitimately disagree — a clawtree nickname need not match the agent name — so a
  // rollback that restores one value everywhere would quietly rewrite the others.
  const t = {
    agent: { name: 'agent-name' },
    clawtree: { nickname: 'nickname' },
    entity: { name: 'entity-name' },
  };
  const snapshot = applyRename(t, 'new');
  revertRename(t, snapshot);
  assert.equal(t.agent.name, 'agent-name');
  assert.equal(t.clawtree.nickname, 'nickname');
  assert.equal(t.entity.name, 'entity-name');
});

test('a missing holder is skipped rather than invented', () => {
  // Not every session has all three; a clawtree row in particular may not exist.
  const t: RenameTargets = { agent: { name: 'old' }, clawtree: null, entity: undefined };
  const snapshot = applyRename(t, 'new');
  assert.equal(t.agent!.name, 'new');
  assert.equal(snapshot.clawtree, undefined);
  assert.equal(snapshot.entity, undefined);
  revertRename(t, snapshot);
  assert.equal(t.agent!.name, 'old');
});

test('reverting without a snapshot entry leaves a holder alone', () => {
  // A holder that appeared between apply and revert must not be overwritten with `undefined`.
  const t = targets();
  revertRename(t, {});
  assert.equal(t.agent.name, 'old');
  assert.equal(t.clawtree.nickname, 'old');
  assert.equal(t.entity.name, 'old');
});

test('an empty previous name round-trips', () => {
  // `''` is falsy, so a snapshot checked with `||` instead of `!== undefined` would silently fail
  // to restore it.
  const t: RenameTargets = { agent: { name: '' } };
  const snapshot = applyRename(t, 'new');
  revertRename(t, snapshot);
  assert.equal(t.agent!.name, '');
});

test('an undefined previous name is restored, not left as the new one', () => {
  // `AgentSessionSpec.name` is optional, so "had no name" is a real prior state — and one a bare
  // `undefined` snapshot could not tell apart from "never captured".
  const t: RenameTargets = { agent: { name: undefined } };
  const snapshot = applyRename(t, 'new');
  assert.equal(t.agent!.name, 'new');
  revertRename(t, snapshot);
  assert.equal(t.agent!.name, undefined);
});

test('reverting twice is harmless', () => {
  const t = targets();
  const snapshot = applyRename(t, 'new');
  revertRename(t, snapshot);
  revertRename(t, snapshot);
  assert.equal(t.agent.name, 'old');
});

/** Reconciling with whatever the daemon actually saved. */

test('a saved name that matches needs no correction', () => {
  assert.equal(renameNeedsCorrection('new', 'new'), false);
});

test('a saved name that differs needs correcting', () => {
  // The server may dedupe or truncate; leaving the optimistic name would make a rejection look
  // like an acceptance.
  assert.equal(renameNeedsCorrection('new', 'new-2'), true);
});

test('no saved name means nothing to correct to', () => {
  // An older daemon, or a response without the agent. Keeping what was shown beats blanking it.
  assert.equal(renameNeedsCorrection('new', null), false);
  assert.equal(renameNeedsCorrection('new', undefined), false);
  assert.equal(renameNeedsCorrection('new', ''), false);
});
