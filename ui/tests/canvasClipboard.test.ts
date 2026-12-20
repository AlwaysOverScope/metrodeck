import assert from 'node:assert/strict';
import test from 'node:test';

import {
  buildCanvasClipboardSelection,
  bumpCanvasClipboardPasteCount,
  clearCanvasClipboard,
  computeCanvasClipboardBounds,
  materializeClipboardPaste,
  readCanvasClipboard,
  writeCanvasClipboard,
  type ClipboardConnectorLike,
  type ClipboardNodeLike,
  type ClipboardStrokeLike,
  type StorageLike,
} from '../src/utils/canvasClipboard.ts';

function makeMemoryStorage(): StorageLike {
  const data = new Map<string, string>();
  return {
    getItem: (k) => data.get(k) ?? null,
    setItem: (k, v) => {
      data.set(k, v);
    },
    removeItem: (k) => {
      data.delete(k);
    },
  };
}

test('buildCanvasClipboardSelection expands selected sections to include child nodes, internal connectors, and enclosed strokes', () => {
  const nodes: ClipboardNodeLike[] = [
    { id: 'sec_1', type: 'section', x: 100, y: 100, w: 400, h: 300, text: 'Auth Plane' },
    { id: 'n_a', type: 'sticky', x: 140, y: 150, w: 120, h: 80, text: 'Gateway', parentId: 'sec_1' },
    { id: 'n_b', type: 'shape', x: 320, y: 150, w: 120, h: 80, text: 'Token DB', parentId: 'sec_1' },
    { id: 'n_outside', type: 'sticky', x: 700, y: 100, w: 140, h: 80, text: 'Outside' },
  ];
  const connectors: ClipboardConnectorLike[] = [
    { id: 'c_in', fromId: 'n_a', toId: 'n_b', label: 'verify' },
    { id: 'c_out', fromId: 'n_b', toId: 'n_outside', label: 'leak' },
  ];
  const strokes: ClipboardStrokeLike[] = [
    { id: 's_in', points: [[150, 260], [280, 290]] },
    { id: 's_out', points: [[720, 220], [820, 250]] },
  ];

  const payload = buildCanvasClipboardSelection(
    { nodes, connectors, strokes },
    { nodeIds: new Set(['sec_1']) },
    'proj-1::Source.board.json',
    12345
  );

  assert.ok(payload);
  assert.deepEqual(payload.nodes.map((n) => n.id), ['sec_1', 'n_a', 'n_b']);
  assert.deepEqual(payload.connectors.map((c) => c.id), ['c_in']);
  assert.deepEqual(payload.strokes.map((s) => s.id), ['s_in']);
  assert.equal(payload.sourceBoardKey, 'proj-1::Source.board.json');
});

test('materializeClipboardPaste remaps IDs & parentIds, drops uncopied parentId, and centers into viewport on cross-diagram paste', () => {
  const nodes: ClipboardNodeLike[] = [
    { id: 'sec_1', type: 'section', x: 2000, y: 1500, w: 400, h: 300, text: 'Auth' },
    { id: 'n_child', type: 'sticky', x: 2050, y: 1560, w: 140, h: 90, text: 'Child', parentId: 'sec_1' },
  ];
  const connectors: ClipboardConnectorLike[] = [
    { id: 'c_free', fromId: '', toId: '', fromPoint: { x: 2050, y: 1700 }, toPoint: { x: 2250, y: 1700 } },
  ];
  const strokes: ClipboardStrokeLike[] = [
    { id: 's_1', points: [[2020, 1520], [2100, 1580]] },
  ];

  const payload = buildCanvasClipboardSelection(
    { nodes, connectors, strokes },
    { nodeIds: new Set(['sec_1']), connectorIds: new Set(['c_free']) },
    'proj-1::BoardA.board.json'
  )!;

  let seq = 0;
  const pasted = materializeClipboardPaste(payload, {
    viewportCenterWorld: { x: 400, y: 300 },
    targetBoardKey: 'proj-1::BoardB.board.json',
    pasteIndex: 1,
    makeId: (prefix) => `${prefix}_new_${++seq}`,
  });

  assert.equal(pasted.nodes.length, 2);
  const newSec = pasted.nodes[0];
  const newChild = pasted.nodes[1];
  assert.notEqual(newSec.id, 'sec_1');
  assert.equal(newChild.parentId, newSec.id);

  // Centered around viewportCenterWorld (400, 300) instead of far-off (2200, 1650)
  const bounds = computeCanvasClipboardBounds(pasted)!;
  assert.ok(Math.abs(bounds.cx - 400) <= 2, `Expected cx near 400, got ${bounds.cx}`);
  assert.ok(Math.abs(bounds.cy - 300) <= 2, `Expected cy near 300, got ${bounds.cy}`);
  assert.equal(pasted.connectors.length, 1);
  assert.equal(pasted.strokes.length, 1);

  // Copying only a child node without its section strips dangling parentId
  const childOnlyPayload = buildCanvasClipboardSelection(
    { nodes, connectors: [], strokes: [] },
    { nodeIds: new Set(['n_child']) },
    'proj-1::BoardA.board.json'
  )!;
  const pastedChild = materializeClipboardPaste(childOnlyPayload, {
    viewportCenterWorld: { x: 200, y: 200 },
    targetBoardKey: 'proj-1::BoardB.board.json',
    pasteIndex: 1,
    makeId: (prefix) => `${prefix}_solo_${++seq}`,
  });
  assert.equal(pastedChild.nodes[0].parentId, undefined);
});

test('writeCanvasClipboard, readCanvasClipboard, bumpCanvasClipboardPasteCount, and clearCanvasClipboard persist across mounts', () => {
  const storage = makeMemoryStorage();
  const payload = buildCanvasClipboardSelection(
    {
      nodes: [{ id: 'n_1', type: 'sticky', x: 10, y: 20, w: 120, h: 80, text: 'Hello' }],
      connectors: [],
      strokes: [],
    },
    { nodeIds: new Set(['n_1']) },
    'proj-1::BoardA.board.json',
    5000
  )!;

  writeCanvasClipboard(payload, storage);
  const loaded = readCanvasClipboard(storage);
  assert.ok(loaded);
  assert.equal(loaded.nodes[0].text, 'Hello');
  assert.equal(loaded.pasteCount, 0);

  assert.equal(bumpCanvasClipboardPasteCount(storage), 1);
  assert.equal(bumpCanvasClipboardPasteCount(storage), 2);
  assert.equal(readCanvasClipboard(storage)?.pasteCount, 2);

  clearCanvasClipboard(storage);
  assert.equal(readCanvasClipboard(storage), null);
});
