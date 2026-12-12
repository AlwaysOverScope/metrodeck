import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import {
  buildComplexShapePaths,
  CANVAS_SHAPES,
  isCanvasShapeVariant,
  normalizeShapeVariant,
} from '../src/utils/canvasShapes.ts';

describe('canvasShapes', () => {
  it('validates and normalizes all 10 architecture & flowchart shapes', () => {
    assert.equal(CANVAS_SHAPES.length, 10);
    for (const s of CANVAS_SHAPES) {
      assert.equal(isCanvasShapeVariant(s.id), true);
      assert.equal(normalizeShapeVariant(s.id), s.id);
    }
    assert.equal(normalizeShapeVariant('unknown'), 'rect');
  });

  it('builds valid non-empty SVG paths for database, document, hexagon, parallelogram, cloud, and callout', () => {
    for (const variant of ['database', 'document', 'hexagon', 'parallelogram', 'cloud', 'callout'] as const) {
      const paths = buildComplexShapePaths(variant, 180, 120);
      assert.ok(paths && paths.body.startsWith('M ') && paths.body.endsWith('Z'), `Expected closed path for ${variant}`);
      assert.equal(paths.body.includes('NaN'), false, `Path for ${variant} must not contain NaN`);
    }
    const db = buildComplexShapePaths('database', 164, 124);
    assert.ok(db?.detail && db.detail.startsWith('M '), 'Database shape must include cylinder lid arc');
    assert.equal(buildComplexShapePaths('rect', 180, 90), null);
  });
});
