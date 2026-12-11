import test from 'node:test';
import assert from 'node:assert/strict';
import {
  analyzeNoteDeleteImpact,
  isNoteDeleteConfirmed,
  type NoteDeleteEntryLike,
} from '../src/utils/noteDeleteGuard.ts';

const SAMPLE_VAULT: NoteDeleteEntryLike[] = [
  { rel_path: 'Welcome.md', name: 'Welcome.md', kind: 'file' },
  { rel_path: 'Welcome.context', name: 'Welcome.context', kind: 'file' },
  { rel_path: 'Roadmap.board.json', name: 'Roadmap.board.json', kind: 'file' },
  { rel_path: 'EmptyFolder', name: 'EmptyFolder', kind: 'folder' },
  { rel_path: 'Specs', name: 'Specs', kind: 'folder' },
  { rel_path: 'Specs/Auth.md', name: 'Auth.md', kind: 'file' },
  { rel_path: 'Specs/Billing', name: 'Billing', kind: 'folder' },
  { rel_path: 'Specs/Billing/Checkout.md', name: 'Checkout.md', kind: 'file' },
  { rel_path: 'Specs-Archive', name: 'Specs-Archive', kind: 'folder' },
  { rel_path: 'Specs-Archive/Old.md', name: 'Old.md', kind: 'file' },
];

test('non-empty folders report exact nested blast radius and require typing folder name', () => {
  const impact = analyzeNoteDeleteImpact(
    { rel_path: 'Specs', name: 'Specs', kind: 'folder' },
    SAMPLE_VAULT
  );

  assert.equal(impact.kind, 'folder');
  assert.equal(impact.displayName, 'Specs');
  // Must count Specs/Auth.md + Specs/Billing/Checkout.md (2 files) and Specs/Billing (1 folder),
  // and must NOT miscount sibling prefix Specs-Archive/Old.md!
  assert.equal(impact.nestedFilesCount, 2);
  assert.equal(impact.nestedFoldersCount, 1);
  assert.equal(impact.requiresNameConfirmation, true);
  assert.equal(impact.confirmPhrase, 'Specs');

  assert.equal(isNoteDeleteConfirmed(impact, ''), false);
  assert.equal(isNoteDeleteConfirmed(impact, 'specs'), false);
  assert.equal(isNoteDeleteConfirmed(impact, 'Specs-Archive'), false);
  assert.equal(isNoteDeleteConfirmed(impact, 'Specs'), true);
  assert.equal(isNoteDeleteConfirmed(impact, '  Specs  '), true);
});

test('empty folders do not require typing name but still classify as Folder', () => {
  const impact = analyzeNoteDeleteImpact(
    { rel_path: 'EmptyFolder', name: 'EmptyFolder', kind: 'folder' },
    SAMPLE_VAULT
  );

  assert.equal(impact.kind, 'folder');
  assert.equal(impact.kindLabel, 'Folder');
  assert.equal(impact.nestedFilesCount, 0);
  assert.equal(impact.nestedFoldersCount, 0);
  assert.equal(impact.requiresNameConfirmation, false);
  assert.equal(isNoteDeleteConfirmed(impact, ''), true);
});

test('notes, boards, and context files detect twin .context impact accurately', () => {
  const noteWithCtx = analyzeNoteDeleteImpact(
    { rel_path: 'Welcome.md', name: 'Welcome.md', kind: 'file' },
    SAMPLE_VAULT
  );
  assert.equal(noteWithCtx.kind, 'note');
  assert.equal(noteWithCtx.displayName, 'Welcome');
  assert.equal(noteWithCtx.hasTwinContext, true);
  assert.equal(noteWithCtx.requiresNameConfirmation, false);

  const board = analyzeNoteDeleteImpact(
    { rel_path: 'Roadmap.board.json', name: 'Roadmap.board.json', kind: 'file' },
    SAMPLE_VAULT
  );
  assert.equal(board.kind, 'board');
  assert.equal(board.kindLabel, 'Canvas Board');
  assert.equal(board.displayName, 'Roadmap');
  assert.equal(board.hasTwinContext, false);

  const ctx = analyzeNoteDeleteImpact(
    { rel_path: 'Welcome.context', name: 'Welcome.context', kind: 'file' },
    SAMPLE_VAULT
  );
  assert.equal(ctx.kind, 'context');
  assert.equal(ctx.kindLabel, 'Context File');
  assert.equal(ctx.hasTwinContext, false);
});
