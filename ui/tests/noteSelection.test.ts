import assert from 'node:assert/strict';
import test from 'node:test';

import { pickActiveNotePath } from '../src/utils/noteSelection.ts';

/**
 * Which note opens when a project's tree loads.
 *
 * The bug: switching project left the previous project's note selected, which is absent from the
 * new tree, so the fallback fired and you landed on Scratchpad every time — losing whatever that
 * project had open, and losing it again on the way back.
 */

const TREE = ['Scratchpad.md', 'Roadmap.md', 'design/API.md'];

// ── the fix ─────────────────────────────────────────────────────────────────

test('a project returns to the note it was last editing', () => {
  // Arriving from another project: the current path belongs to the project just left.
  const picked = pickActiveNotePath({
    currentPath: 'OtherProjectNote.md',
    rememberedPath: 'design/API.md',
    availablePaths: TREE,
    treeLoadedFromServer: true,
  });
  assert.equal(picked, 'design/API.md');
});

test('a remembered note that has since been deleted falls back rather than failing', () => {
  // Opening a path absent from the tree would show an empty editor for a file that is gone.
  const picked = pickActiveNotePath({
    currentPath: 'OtherProjectNote.md',
    rememberedPath: 'design/Deleted.md',
    availablePaths: TREE,
    treeLoadedFromServer: true,
  });
  assert.equal(picked, 'Scratchpad.md');
});

test('a project with no history still lands on Scratchpad', () => {
  // The behaviour before this change, preserved for a project visited for the first time.
  for (const rememberedPath of [null, undefined, '', '   ']) {
    assert.equal(
      pickActiveNotePath({
        currentPath: null,
        rememberedPath,
        availablePaths: TREE,
        treeLoadedFromServer: true,
      }),
      'Scratchpad.md',
      JSON.stringify(rememberedPath) ?? 'undefined'
    );
  }
});

// ── not moving a valid selection ────────────────────────────────────────────

test('a valid open note is kept, even when a different one is remembered', () => {
  // You navigated here deliberately since the last switch; the memory is older than that.
  const picked = pickActiveNotePath({
    currentPath: 'Roadmap.md',
    rememberedPath: 'design/API.md',
    availablePaths: TREE,
    treeLoadedFromServer: true,
  });
  assert.equal(picked, 'Roadmap.md');
});

test('an unverified tree cannot disprove the open note', () => {
  // Before the server tree arrives, an unknown path may simply not have loaded. Discarding it
  // would flash a different note and then correct itself.
  const picked = pickActiveNotePath({
    currentPath: 'design/API.md',
    rememberedPath: 'Roadmap.md',
    availablePaths: [],
    treeLoadedFromServer: false,
  });
  assert.equal(picked, 'design/API.md');
});

// ── fallbacks and edges ─────────────────────────────────────────────────────

test('Scratchpad is matched regardless of case', () => {
  assert.equal(
    pickActiveNotePath({
      currentPath: null,
      availablePaths: ['Notes.md', 'SCRATCHPAD.MD'],
      treeLoadedFromServer: true,
    }),
    'SCRATCHPAD.MD'
  );
});

test('without a Scratchpad the first note is used', () => {
  assert.equal(
    pickActiveNotePath({
      currentPath: null,
      availablePaths: ['design/API.md', 'Roadmap.md'],
      treeLoadedFromServer: true,
    }),
    'design/API.md'
  );
});

test('an empty project opens nothing rather than inventing a path', () => {
  assert.equal(
    pickActiveNotePath({
      currentPath: 'Gone.md',
      rememberedPath: 'AlsoGone.md',
      availablePaths: [],
      treeLoadedFromServer: true,
    }),
    null
  );
});

test('the remembered note wins over Scratchpad, which is the whole point', () => {
  // If Scratchpad were preferred, the memory would be dead weight — it is in every tree.
  assert.equal(
    pickActiveNotePath({
      currentPath: null,
      rememberedPath: 'Roadmap.md',
      availablePaths: TREE,
      treeLoadedFromServer: true,
    }),
    'Roadmap.md'
  );
});

test('remembered diagram (.board.json) is restored when switching between projects that both have Scratchpad.md', () => {
  assert.equal(
    pickActiveNotePath({
      currentPath: '',
      rememberedPath: 'Architecture.board.json',
      availablePaths: ['Scratchpad.md', 'Architecture.board.json', 'Notes.md'],
      treeLoadedFromServer: true,
    }),
    'Architecture.board.json'
  );
});
