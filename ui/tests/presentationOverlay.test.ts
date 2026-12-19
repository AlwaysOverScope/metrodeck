import test from 'node:test';
import assert from 'node:assert/strict';
import {
  clampDockPosition,
  commitOverlayStrokes,
  computeArrowheadTriangle,
  createOverlayHistory,
  doesPointHitStroke,
  LASER_TRAIL_TTL_MS,
  laserPointAlpha,
  pointToSegmentDistance,
  pruneLaserTrail,
  redoOverlayHistory,
  resolvePresentationShortcut,
  shouldAppendStrokePoint,
  strokeAlphaForTool,
  strokeWidthForTool,
  undoOverlayHistory,
  type PresentationStroke,
} from '../src/utils/presentationOverlay.ts';

test('laser trail prunes expired samples and fades smoothly to zero', () => {
  const trail = [
    { x: 0, y: 0, t: 100 },
    { x: 10, y: 10, t: 600 },
    { x: 20, y: 20, t: 1500 },
  ];
  const pruned = pruneLaserTrail(trail, 1700, LASER_TRAIL_TTL_MS);
  assert.equal(pruned.length, 1);
  assert.equal(pruned[0].t, 1500);

  assert.equal(laserPointAlpha(0, 1000), 1);
  assert.equal(laserPointAlpha(1000, 1000), 0);
  assert.equal(laserPointAlpha(500, 1000), 0.25);
});

test('stroke hit testing detects pen curves, highlighter bands, and straight arrows accurately', () => {
  assert.equal(pointToSegmentDistance({ x: 5, y: 3 }, { x: 0, y: 0 }, { x: 10, y: 0 }), 3);
  assert.equal(pointToSegmentDistance({ x: 15, y: 0 }, { x: 0, y: 0 }, { x: 10, y: 0 }), 5);

  const penStroke: PresentationStroke = {
    id: 'p1',
    tool: 'pen',
    color: '#F43F5E',
    width: 4,
    alpha: strokeAlphaForTool('pen'),
    points: [
      { x: 100, y: 100 },
      { x: 200, y: 100 },
      { x: 200, y: 200 },
    ],
  };
  assert.equal(doesPointHitStroke({ x: 150, y: 104 }, penStroke, 10), true);
  assert.equal(doesPointHitStroke({ x: 150, y: 145 }, penStroke, 10), false);

  const arrowStroke: PresentationStroke = {
    id: 'a1',
    tool: 'arrow',
    color: '#38BDF8',
    width: 4,
    alpha: strokeAlphaForTool('arrow'),
    points: [
      { x: 50, y: 50 },
      { x: 250, y: 50 },
    ],
  };
  assert.equal(doesPointHitStroke({ x: 150, y: 55 }, arrowStroke, 8), true);
  assert.equal(doesPointHitStroke({ x: 150, y: 95 }, arrowStroke, 8), false);
});

test('arrowhead geometry, stroke point dedup, and width/alpha helpers behave cleanly', () => {
  assert.equal(computeArrowheadTriangle({ x: 0, y: 0 }, { x: 2, y: 0 }, 4), null);
  const tri = computeArrowheadTriangle({ x: 0, y: 0 }, { x: 100, y: 0 }, 4);
  assert.ok(tri !== null);
  assert.deepEqual(tri[0], { x: 100, y: 0 });
  assert.ok(tri[1].x < 100 && tri[2].x < 100);
  assert.ok(Math.abs(tri[1].y + tri[2].y) < 1e-6);

  assert.equal(shouldAppendStrokePoint([], { x: 0, y: 0 }), true);
  assert.equal(shouldAppendStrokePoint([{ x: 10, y: 10 }], { x: 11, y: 10.5 }), false);
  assert.equal(shouldAppendStrokePoint([{ x: 10, y: 10 }], { x: 14, y: 10 }), true);

  assert.ok(strokeWidthForTool('highlighter', 'md') > strokeWidthForTool('pen', 'md'));
  assert.ok(strokeAlphaForTool('highlighter') < 0.5);
  assert.ok(strokeAlphaForTool('pen') > 0.9);
});

test('overlay undo/redo history, dock viewport clamping, and keyboard shortcuts work predictably', () => {
  const s1: PresentationStroke = {
    id: 's1',
    tool: 'pen',
    color: '#F43F5E',
    width: 4,
    alpha: 0.96,
    points: [{ x: 10, y: 10 }, { x: 40, y: 40 }],
  };
  const s2: PresentationStroke = {
    id: 's2',
    tool: 'highlighter',
    color: '#F59E0B',
    width: 24,
    alpha: 0.34,
    points: [{ x: 20, y: 20 }, { x: 80, y: 20 }],
  };

  let h = createOverlayHistory();
  h = commitOverlayStrokes(h, [s1]);
  h = commitOverlayStrokes(h, [s1, s2]);
  assert.equal(h.present.length, 2);

  h = undoOverlayHistory(h);
  assert.equal(h.present.length, 1);
  assert.equal(h.future.length, 1);

  h = redoOverlayHistory(h);
  assert.equal(h.present.length, 2);

  const clamped = clampDockPosition({ x: -100, y: 2000 }, 420, 44, 1280, 720);
  assert.deepEqual(clamped, { x: 12, y: 664 });

  assert.deepEqual(resolvePresentationShortcut('1'), { kind: 'tool', tool: 'passthrough' });
  assert.deepEqual(resolvePresentationShortcut('l'), { kind: 'tool', tool: 'laser' });
  assert.deepEqual(resolvePresentationShortcut('P'), { kind: 'tool', tool: 'pen' });
  assert.deepEqual(resolvePresentationShortcut('h'), { kind: 'tool', tool: 'highlighter' });
  assert.deepEqual(resolvePresentationShortcut('a'), { kind: 'tool', tool: 'arrow' });
  assert.deepEqual(resolvePresentationShortcut('e'), { kind: 'tool', tool: 'eraser' });
  assert.deepEqual(resolvePresentationShortcut('c'), { kind: 'clear' });
  assert.deepEqual(resolvePresentationShortcut('Escape'), { kind: 'exit' });
  assert.equal(resolvePresentationShortcut('z'), null);
});
