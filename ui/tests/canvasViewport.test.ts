import assert from 'node:assert/strict';
import test from 'node:test';

import {
  buildCanvasViewportKey,
  CANVAS_VIEWPORT_STORAGE_KEY,
  isDefaultOriginViewport,
  loadSavedCanvasViewport,
  normalizeCanvasViewport,
  remapSavedCanvasViewport,
  resolveBoardLoadViewport,
  saveCanvasViewport,
  type StorageLike,
} from '../src/utils/canvasViewport.ts';

function makeMemoryStorage(): StorageLike {
  const data = new Map<string, string>();
  return {
    getItem: (k) => data.get(k) ?? null,
    setItem: (k, v) => {
      data.set(k, v);
    },
  };
}

test('buildCanvasViewportKey builds normalized, project-scoped viewport keys', () => {
  assert.equal(
    buildCanvasViewportKey('proj-1', '/arch/System.board.json'),
    'proj-1::arch/System.board.json'
  );
  assert.equal(
    buildCanvasViewportKey(null, 'arch\\System.board.json'),
    'global::arch/System.board.json'
  );
  assert.equal(buildCanvasViewportKey('proj-1', '   '), '');
});

test('saveCanvasViewport and loadSavedCanvasViewport persist, round, clamp, and isolate per diagram', () => {
  const storage = makeMemoryStorage();
  const keyA = buildCanvasViewportKey('proj-1', 'Alpha.board.json');
  const keyB = buildCanvasViewportKey('proj-1', 'Beta.board.json');

  saveCanvasViewport(keyA, { x: 241.26, y: -119.84, zoom: 1.4567 }, storage, 1000);
  saveCanvasViewport(keyB, { x: -380, y: 90, zoom: 0.1 }, storage, 2000);

  assert.deepEqual(loadSavedCanvasViewport(keyA, storage), {
    x: 241.3,
    y: -119.8,
    zoom: 1.457,
    updatedAt: 1000,
  });
  assert.deepEqual(loadSavedCanvasViewport(keyB, storage), {
    x: -380,
    y: 90,
    zoom: 0.2,
    updatedAt: 2000,
  });
});

test('saveCanvasViewport evicts oldest entries when storage exceeds the cap', () => {
  const storage = makeMemoryStorage();
  for (let i = 0; i < 260; i++) {
    saveCanvasViewport(`proj-1::Board${i}.board.json`, { x: i, y: i, zoom: 1 }, storage, i + 1);
  }
  const raw = storage.getItem(CANVAS_VIEWPORT_STORAGE_KEY);
  assert.ok(raw);
  const parsed = JSON.parse(raw) as Record<string, unknown>;
  assert.equal(Object.keys(parsed).length, 250);
  assert.equal(loadSavedCanvasViewport('proj-1::Board0.board.json', storage), null);
  assert.deepEqual(loadSavedCanvasViewport('proj-1::Board259.board.json', storage), {
    x: 259,
    y: 259,
    zoom: 1,
    updatedAt: 260,
  });
});

test('remapSavedCanvasViewport migrates saved viewports on file and folder moves', () => {
  const storage = makeMemoryStorage();
  saveCanvasViewport('proj-1::Drafts/Flow.board.json', { x: 50, y: 80, zoom: 1.2 }, storage, 10);
  saveCanvasViewport('proj-1::Drafts/Sub/DB.board.json', { x: -20, y: 40, zoom: 0.8 }, storage, 20);
  saveCanvasViewport('proj-2::Drafts/Flow.board.json', { x: 99, y: 99, zoom: 1.5 }, storage, 30);

  assert.equal(remapSavedCanvasViewport('proj-1', 'Drafts', 'Archive/Drafts', true, storage), true);
  assert.equal(loadSavedCanvasViewport('proj-1::Drafts/Flow.board.json', storage), null);
  assert.deepEqual(loadSavedCanvasViewport('proj-1::Archive/Drafts/Flow.board.json', storage), {
    x: 50,
    y: 80,
    zoom: 1.2,
    updatedAt: 10,
  });
  assert.deepEqual(loadSavedCanvasViewport('proj-1::Archive/Drafts/Sub/DB.board.json', storage), {
    x: -20,
    y: 40,
    zoom: 0.8,
    updatedAt: 20,
  });
  // Other project untouched
  assert.deepEqual(loadSavedCanvasViewport('proj-2::Drafts/Flow.board.json', storage), {
    x: 99,
    y: 99,
    zoom: 1.5,
    updatedAt: 30,
  });
});

test('normalizeCanvasViewport and isDefaultOriginViewport validate bounds and origin', () => {
  assert.equal(normalizeCanvasViewport({ x: Number.NaN, y: 0, zoom: 1 }), null);
  assert.deepEqual(normalizeCanvasViewport({ x: 10, y: 20, zoom: 5 }), { x: 10, y: 20, zoom: 3 });
  assert.equal(isDefaultOriginViewport({ x: 0, y: 0, zoom: 1 }), true);
  assert.equal(isDefaultOriginViewport({ x: 0, y: 0, zoom: 1.2 }), false);
  assert.equal(isDefaultOriginViewport({ x: 12, y: 0, zoom: 1 }), false);
});

test('resolveBoardLoadViewport restores saved local viewport on initial load even at origin', () => {
  const decision = resolveBoardLoadViewport({
    savedLocal: { x: 0, y: 0, zoom: 1 },
    jsonViewport: { x: 0, y: 0, zoom: 1 },
    hasContent: true,
    wasEmpty: true,
    hasLoadedInitialContent: false,
    userInteractedViewport: false,
  });
  assert.deepEqual(decision, {
    action: 'apply',
    viewport: { x: 0, y: 0, zoom: 1 },
  });
});

test('resolveBoardLoadViewport falls back to non-default JSON viewport when no local viewport is saved', () => {
  const decision = resolveBoardLoadViewport({
    savedLocal: null,
    jsonViewport: { x: 180, y: -60, zoom: 1.15 },
    hasContent: true,
    wasEmpty: true,
    hasLoadedInitialContent: false,
    userInteractedViewport: false,
  });
  assert.deepEqual(decision, {
    action: 'apply',
    viewport: { x: 180, y: -60, zoom: 1.15 },
  });
});

test('resolveBoardLoadViewport auto-fits on first open when board has content and default origin viewport', () => {
  const decision = resolveBoardLoadViewport({
    savedLocal: null,
    jsonViewport: { x: 0, y: 0, zoom: 1 },
    hasContent: true,
    wasEmpty: true,
    hasLoadedInitialContent: false,
    userInteractedViewport: false,
  });
  assert.deepEqual(decision, { action: 'fit-to-view' });
});

test('resolveBoardLoadViewport never disturbs camera on remote sync or after user interaction', () => {
  assert.deepEqual(
    resolveBoardLoadViewport({
      savedLocal: { x: 100, y: 50, zoom: 1.2 },
      jsonViewport: { x: 0, y: 0, zoom: 1 },
      hasContent: true,
      wasEmpty: false,
      hasLoadedInitialContent: true,
      userInteractedViewport: false,
    }),
    { action: 'keep-current' }
  );

  assert.deepEqual(
    resolveBoardLoadViewport({
      savedLocal: { x: 100, y: 50, zoom: 1.2 },
      jsonViewport: { x: 0, y: 0, zoom: 1 },
      hasContent: true,
      wasEmpty: true,
      hasLoadedInitialContent: false,
      userInteractedViewport: true,
    }),
    { action: 'keep-current' }
  );
});
