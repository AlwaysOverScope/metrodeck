import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import {
  computeDragSnap,
  computeResizeSnap,
  snapThresholdWorld,
  type SnapRect,
} from '../src/utils/canvasSnap.ts';

describe('canvasSnap', () => {
  it('snaps left, center, and right edges to neighboring nodes within threshold', () => {
    const others: SnapRect[] = [{ id: 'a', x: 100, y: 100, w: 200, h: 100 }];

    // Left edge near 100 (at 104 -> dx = -4)
    const leftSnap = computeDragSnap({ x: 104, y: 300, w: 120, h: 80 }, others, 1);
    assert.equal(leftSnap.snappedX, true);
    assert.equal(leftSnap.dx, -4);
    assert.equal(leftSnap.guides.some((g) => g.axis === 'x' && g.pos === 100), true);

    // Center X near 200 (x=143, w=120 -> cx=203 -> dx = -3)
    const centerSnap = computeDragSnap({ x: 143, y: 300, w: 120, h: 80 }, others, 1);
    assert.equal(centerSnap.snappedX, true);
    assert.equal(centerSnap.dx, -3);
    assert.equal(centerSnap.guides.some((g) => g.axis === 'x' && g.pos === 200), true);

    // Beyond threshold -> no snap
    const far = computeDragSnap({ x: 500, y: 500, w: 120, h: 80 }, others, 1);
    assert.equal(far.snappedX, false);
    assert.equal(far.snappedY, false);
    assert.equal(far.guides.length, 0);
  });

  it('snaps equal horizontal spacing when continuing a row of cards', () => {
    const others: SnapRect[] = [
      { id: 'a', x: 0, y: 100, w: 100, h: 80 },
      { id: 'b', x: 140, y: 100, w: 100, h: 80 }, // gap = 40px
    ];
    // Third card near x = 280 (at 283 -> snaps to 280 with gap 40px)
    const res = computeDragSnap({ x: 283, y: 102, w: 100, h: 80 }, others, 1);
    assert.equal(res.snappedX, true);
    assert.equal(res.dx, -3);
    assert.equal(res.snappedY, true);
    assert.equal(res.dy, -2);
    assert.equal(res.spacingGuides.length, 1);
    assert.equal(res.spacingGuides[0].axis, 'x');
    assert.equal(res.spacingGuides[0].distance, 40);
  });

  it('snaps centered between two horizontal neighbors with equal gaps', () => {
    const others: SnapRect[] = [
      { id: 'left', x: 0, y: 100, w: 100, h: 80 },
      { id: 'right', x: 300, y: 100, w: 100, h: 80 },
    ];
    // Available space = 200; dragging w=100 card -> ideal x = 150 (gaps = 50 on each side)
    const res = computeDragSnap({ x: 154, y: 100, w: 100, h: 80 }, others, 1);
    assert.equal(res.snappedX, true);
    assert.equal(res.dx, -4);
    assert.equal(res.spacingGuides.length, 1);
    assert.equal(res.spacingGuides[0].distance, 50);
  });

  it('snaps equal vertical spacing in a column', () => {
    const others: SnapRect[] = [
      { id: 'top', x: 100, y: 0, w: 160, h: 80 },
      { id: 'mid', x: 100, y: 110, w: 160, h: 80 }, // gap = 30px
    ];
    // Third card below mid -> ideal y = 220
    const res = computeDragSnap({ x: 101, y: 224, w: 160, h: 80 }, others, 1);
    assert.equal(res.snappedY, true);
    assert.equal(res.dy, -4);
    assert.equal(res.spacingGuides.some((g) => g.axis === 'y' && g.distance === 30), true);
  });

  it('scales snap threshold inversely with zoom', () => {
    assert.ok(snapThresholdWorld(0.5) > snapThresholdWorld(1));
    assert.ok(snapThresholdWorld(2) < snapThresholdWorld(1));
  });

  it('snaps resize handles to neighbor edges while respecting minimum size', () => {
    const others: SnapRect[] = [{ id: 'ref', x: 100, y: 50, w: 200, h: 120 }];
    // Resize se handle so right edge approaches ref.x + ref.w = 300
    const res = computeResizeSnap({ x: 100, y: 220, w: 196, h: 90 }, 'se', others, 60, 40, 1);
    assert.equal(res.x + res.w, 300);
    assert.equal(res.guides.some((g) => g.axis === 'x' && g.pos === 300), true);
  });

  it('single-edge resize handles (n/e/s/w) snap ONLY the moving edge and leave perpendicular axis untouched', () => {
    const others: SnapRect[] = [{ id: 'ref', x: 100, y: 50, w: 200, h: 120 }];
    // East edge near ref right (300), while bottom edge is also near ref bottom (170):
    // ONLY east edge should snap; y and h must remain untouched!
    const resE = computeResizeSnap({ x: 100, y: 80, w: 197, h: 88 }, 'e', others, 60, 40, 1);
    assert.equal(resE.x, 100);
    assert.equal(resE.w, 200);
    assert.equal(resE.y, 80);
    assert.equal(resE.h, 88);
    assert.equal(resE.guides.length, 1);
    assert.equal(resE.guides[0].axis, 'x');

    // South edge near ref bottom (170), while right edge is near ref right (300):
    // ONLY south edge should snap; x and w must remain untouched!
    const resS = computeResizeSnap({ x: 100, y: 80, w: 197, h: 88 }, 's', others, 60, 40, 1);
    assert.equal(resS.x, 100);
    assert.equal(resS.w, 197);
    assert.equal(resS.y, 80);
    assert.equal(resS.h, 90);
    assert.equal(resS.guides.length, 1);
    assert.equal(resS.guides[0].axis, 'y');

    // West edge near ref left (100)
    const resW = computeResizeSnap({ x: 103, y: 80, w: 150, h: 88 }, 'w', others, 60, 40, 1);
    assert.equal(resW.x, 100);
    assert.equal(resW.w, 153);
    assert.equal(resW.h, 88);

    // North edge near ref top (50)
    const resN = computeResizeSnap({ x: 140, y: 53, w: 150, h: 88 }, 'n', others, 60, 40, 1);
    assert.equal(resN.y, 50);
    assert.equal(resN.h, 91);
    assert.equal(resN.w, 150);
  });
});
