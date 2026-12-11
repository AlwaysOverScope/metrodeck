import test from 'node:test';
import assert from 'node:assert/strict';
import {
  ancestorFolderPaths,
  buildNestedFolderTree,
  flattenVisibleFolderTree,
  formatFolderSelectLabel,
  isInvalidFolderDropTarget,
  remapMovedEntryPath,
  remapMovedRecordKeys,
  type FolderTreeEntryLike,
} from '../src/utils/folderTree.ts';

const MULTI_LAYER_ENTRIES: FolderTreeEntryLike[] = [
  { rel_path: 'Zebra.md', name: 'Zebra.md', kind: 'file' },
  { rel_path: 'Product', name: 'Product', kind: 'folder' },
  { rel_path: 'Product/Roadmap.board.json', name: 'Roadmap.board.json', kind: 'file' },
  { rel_path: 'Product/Mobile', name: 'Mobile', kind: 'folder' },
  { rel_path: 'Product/Mobile/Auth', name: 'Auth', kind: 'folder' },
  { rel_path: 'Product/Mobile/Auth/OAuth.md', name: 'OAuth.md', kind: 'file' },
  { rel_path: 'Product/Mobile/Auth/Flows.board.json', name: 'Flows.board.json', kind: 'file' },
  { rel_path: 'Archive', name: 'Archive', kind: 'folder' },
];

test('buildNestedFolderTree builds 3+ nested folder layers with folders sorted before files at every depth', () => {
  const roots = buildNestedFolderTree(MULTI_LAYER_ENTRIES);
  assert.deepEqual(
    roots.map((n) => n.entry.rel_path),
    ['Archive', 'Product', 'Zebra.md']
  );

  const product = roots[1];
  assert.equal(product.depth, 0);
  // Inside Product: Mobile folder comes before Roadmap.board.json
  assert.deepEqual(
    product.children.map((n) => n.entry.rel_path),
    ['Product/Mobile', 'Product/Roadmap.board.json']
  );

  const mobile = product.children[0];
  assert.equal(mobile.depth, 1);
  const auth = mobile.children[0];
  assert.equal(auth.depth, 2);
  assert.deepEqual(
    auth.children.map((n) => ({ path: n.entry.rel_path, depth: n.depth })),
    [
      { path: 'Product/Mobile/Auth/Flows.board.json', depth: 3 },
      { path: 'Product/Mobile/Auth/OAuth.md', depth: 3 },
    ]
  );

  // Flattening respects collapsed intermediate folders cleanly
  const flatExpanded = flattenVisibleFolderTree(roots, () => false);
  assert.equal(flatExpanded.length, 8);
  const flatCollapsedMobile = flattenVisibleFolderTree(roots, (p) => p === 'Product/Mobile');
  assert.deepEqual(
    flatCollapsedMobile.map((n) => n.entry.rel_path),
    ['Archive', 'Product', 'Product/Mobile', 'Product/Roadmap.board.json', 'Zebra.md']
  );
});

test('isInvalidFolderDropTarget prevents cycles and no-op moves across nested folders', () => {
  // No-op: already in Product/Mobile
  assert.equal(isInvalidFolderDropTarget('Product/Mobile/Auth', 'folder', 'Product/Mobile'), true);
  // Cycle: cannot drop folder into itself or its own descendant
  assert.equal(isInvalidFolderDropTarget('Product', 'folder', 'Product'), true);
  assert.equal(isInvalidFolderDropTarget('Product', 'folder', 'Product/Mobile'), true);
  assert.equal(isInvalidFolderDropTarget('Product', 'folder', 'Product/Mobile/Auth'), true);
  // Valid: move subfolder into another folder or back to root
  assert.equal(isInvalidFolderDropTarget('Product/Mobile/Auth', 'folder', 'Archive'), false);
  assert.equal(isInvalidFolderDropTarget('Product/Mobile/Auth', 'folder', ''), false);
  assert.equal(isInvalidFolderDropTarget('Product/Mobile/Auth/Flows.board.json', 'file', 'Archive'), false);
});

test('remapMovedRecordKeys migrates nested spec metadata and collapsed states when moving a folder', () => {
  const specs = {
    'Product/Mobile/Auth/OAuth.md': { status: 'draft' },
    'Product/Mobile/Auth/Flows.board.json': { status: 'ready_review' },
    'Product/Roadmap.board.json': { status: 'completed' },
  };
  const { next, changed } = remapMovedRecordKeys(
    specs,
    'Product/Mobile',
    'Archive/Mobile',
    true
  );
  assert.equal(changed, true);
  assert.deepEqual(Object.keys(next).sort(), [
    'Archive/Mobile/Auth/Flows.board.json',
    'Archive/Mobile/Auth/OAuth.md',
    'Product/Roadmap.board.json',
  ]);
  assert.equal(
    remapMovedEntryPath('Product/Mobile/Auth/OAuth.md', 'Product/Mobile', 'Archive/Mobile', true),
    'Archive/Mobile/Auth/OAuth.md'
  );
});

test('ancestorFolderPaths and formatFolderSelectLabel handle arbitrary depth cleanly', () => {
  assert.deepEqual(ancestorFolderPaths('Product/Mobile/Auth/OAuth.md'), [
    'Product',
    'Product/Mobile',
    'Product/Mobile/Auth',
  ]);
  assert.equal(formatFolderSelectLabel(''), '(Root)');
  assert.equal(formatFolderSelectLabel('Product/Mobile/Auth'), 'Product / Mobile / Auth');
});
