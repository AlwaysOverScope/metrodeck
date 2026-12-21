import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';

import {
  buildNestedFolderTree,
  computeTreeDropTarget,
  reorderSiblingNames,
  type FolderTreeEntryLike,
} from '../src/utils/folderTree.ts';
import {
  applyTreeDropOrder,
  clearNoteTreeOrder,
  loadNoteTreeOrder,
  remapNoteTreeOrderOnMove,
  type StorageLike,
} from '../src/utils/noteTreeOrder.ts';

function makeMemoryStorage(): StorageLike {
  const data = new Map<string, string>();
  return {
    getItem: (k) => data.get(k) ?? null,
    setItem: (k, v) => {
      data.set(k, v);
    },
  };
}

test('computeTreeDropTarget resolves before, inside, and after zones and blocks cycles', () => {
  // File row: top half = before, bottom half = after
  assert.deepEqual(
    computeTreeDropTarget({
      sourcePath: 'Gamma.md',
      sourceKind: 'file',
      targetPath: 'Alpha.md',
      targetKind: 'file',
      targetParentFolder: '',
      yRatio: 0.2,
    }),
    { position: 'before', targetPath: 'Alpha.md', destFolder: '' }
  );
  assert.deepEqual(
    computeTreeDropTarget({
      sourcePath: 'Gamma.md',
      sourceKind: 'file',
      targetPath: 'Alpha.md',
      targetKind: 'file',
      targetParentFolder: '',
      yRatio: 0.8,
    }),
    { position: 'after', targetPath: 'Alpha.md', destFolder: '' }
  );

  // Folder row: top 25% = before, middle 50% = inside, bottom 25% = after
  assert.deepEqual(
    computeTreeDropTarget({
      sourcePath: 'Alpha.md',
      sourceKind: 'file',
      targetPath: 'Product',
      targetKind: 'folder',
      targetParentFolder: '',
      yRatio: 0.1,
    }),
    { position: 'before', targetPath: 'Product', destFolder: '' }
  );
  assert.deepEqual(
    computeTreeDropTarget({
      sourcePath: 'Alpha.md',
      sourceKind: 'file',
      targetPath: 'Product',
      targetKind: 'folder',
      targetParentFolder: '',
      yRatio: 0.5,
    }),
    { position: 'inside', targetPath: 'Product', destFolder: 'Product' }
  );
  assert.deepEqual(
    computeTreeDropTarget({
      sourcePath: 'Alpha.md',
      sourceKind: 'file',
      targetPath: 'Product',
      targetKind: 'folder',
      targetParentFolder: '',
      yRatio: 0.9,
    }),
    { position: 'after', targetPath: 'Product', destFolder: '' }
  );

  // Self-drop and folder cycle drops are rejected
  assert.equal(
    computeTreeDropTarget({
      sourcePath: 'Alpha.md',
      sourceKind: 'file',
      targetPath: 'Alpha.md',
      targetKind: 'file',
      targetParentFolder: '',
      yRatio: 0.5,
    }),
    null
  );
  assert.equal(
    computeTreeDropTarget({
      sourcePath: 'Product',
      sourceKind: 'folder',
      targetPath: 'Product/Mobile/Auth.md',
      targetKind: 'file',
      targetParentFolder: 'Product/Mobile',
      yRatio: 0.2,
    }),
    null
  );
});

test('buildNestedFolderTree honors custom manual ordering while keeping unordered siblings sorted', () => {
  const entries: FolderTreeEntryLike[] = [
    { rel_path: 'Alpha.md', name: 'Alpha.md', kind: 'file' },
    { rel_path: 'Beta.md', name: 'Beta.md', kind: 'file' },
    { rel_path: 'Gamma.md', name: 'Gamma.md', kind: 'file' },
    { rel_path: 'FolderA', name: 'FolderA', kind: 'folder' },
    { rel_path: 'FolderA/One.md', name: 'One.md', kind: 'file' },
    { rel_path: 'FolderA/Two.md', name: 'Two.md', kind: 'file' },
    { rel_path: 'BrandNew.md', name: 'BrandNew.md', kind: 'file' },
  ];

  const orderMap = {
    '': ['Gamma.md', 'FolderA', 'Alpha.md'],
    FolderA: ['Two.md', 'One.md'],
  };

  const roots = buildNestedFolderTree(entries, orderMap);
  assert.deepEqual(
    roots.map((n) => n.entry.name),
    ['Gamma.md', 'FolderA', 'Alpha.md', 'Beta.md', 'BrandNew.md']
  );

  const folderA = roots.find((n) => n.entry.name === 'FolderA')!;
  assert.deepEqual(
    folderA.children.map((n) => n.entry.name),
    ['Two.md', 'One.md']
  );
});

test('reorderSiblingNames and applyTreeDropOrder persist and remap cleanly across projects and moves', () => {
  assert.deepEqual(
    reorderSiblingNames(['Alpha.md', 'Beta.md', 'Gamma.md'], 'Gamma.md', 'before', 'Alpha.md'),
    ['Gamma.md', 'Alpha.md', 'Beta.md']
  );
  assert.deepEqual(
    reorderSiblingNames(['Alpha.md', 'Beta.md', 'Gamma.md'], 'Alpha.md', 'after', 'Beta.md'),
    ['Beta.md', 'Alpha.md', 'Gamma.md']
  );

  const storage = makeMemoryStorage();
  applyTreeDropOrder(
    'proj-1',
    {
      currentSiblingNames: ['Alpha.md', 'Beta.md', 'Gamma.md'],
      destFolder: '',
      movedName: 'Gamma.md',
      position: 'before',
      anchorName: 'Alpha.md',
    },
    storage
  );
  applyTreeDropOrder(
    'proj-1',
    {
      currentSiblingNames: ['One.md', 'Two.md'],
      destFolder: 'Drafts',
      movedName: 'Two.md',
      position: 'before',
      anchorName: 'One.md',
    },
    storage
  );

  assert.deepEqual(loadNoteTreeOrder('proj-1', storage), {
    '': ['Gamma.md', 'Alpha.md', 'Beta.md'],
    Drafts: ['Two.md', 'One.md'],
  });
  assert.deepEqual(loadNoteTreeOrder('proj-2', storage), {});

  // Moving folder Drafts -> Archive/Drafts preserves its inner custom order
  assert.equal(remapNoteTreeOrderOnMove('proj-1', 'Drafts', 'Archive/Drafts', true, storage), true);
  assert.deepEqual(loadNoteTreeOrder('proj-1', storage)['Archive/Drafts'], ['Two.md', 'One.md']);

  // Resetting clears the project's order
  clearNoteTreeOrder('proj-1', storage);
  assert.deepEqual(loadNoteTreeOrder('proj-1', storage), {});
});

test('tauri.conf.json disables native dragDropEnabled so HTML5 sidebar and canvas drag-and-drop work on Desktop', () => {
  const confPath = path.resolve(import.meta.dirname, '../src-tauri/tauri.conf.json');
  const parsed = JSON.parse(fs.readFileSync(confPath, 'utf8')) as {
    app?: { windows?: Array<{ label?: string; dragDropEnabled?: boolean }> };
  };
  const mainWin = parsed.app?.windows?.find((w) => w.label === 'main');
  assert.ok(mainWin, 'main window must be configured in tauri.conf.json');
  assert.equal(mainWin.dragDropEnabled, false);
});
