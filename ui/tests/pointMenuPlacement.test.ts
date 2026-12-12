import assert from 'node:assert/strict';
import test from 'node:test';

import {
  resolvePointMenuPlacement,
  type PointMenuInput,
} from '../src/utils/pointMenuPlacement.ts';

/**
 * Keeping a click-anchored context menu inside the window.
 *
 * The session menu was placed with a hardcoded 240px height guess and never measured afterwards.
 * It renders a dozen or more conditional items, so it is routinely twice that — the guess reserved
 * 240px of room and the rest flowed off the bottom of the page, out of reach, with no `max-height`
 * on the element to catch it.
 */

/** A 220×300 menu opened mid-window, with room on every side: nothing to correct. */
const ROOMY: PointMenuInput = {
  menuTop: 200,
  menuLeft: 400,
  menuWidth: 220,
  menuHeight: 300,
  viewportWidth: 1280,
  viewportHeight: 800,
  margin: 8,
};

test('a menu with room is not moved or capped', () => {
  const p = resolvePointMenuPlacement(ROOMY);
  assert.deepEqual(p, { shiftX: 0, shiftY: 0, clampHeight: null });
});

test('a menu hanging off the bottom is lifted exactly into the margin', () => {
  // The reported bug. Opened near the bottom, the real height takes it past the edge.
  const p = resolvePointMenuPlacement({ ...ROOMY, menuTop: 700 });
  // 800 - 8 - 300 = 492 is the lowest the top may sit.
  assert.equal(p.shiftY, 492 - 700);
  assert.equal(p.clampHeight, null, 'it fits once moved, so nothing is capped');
});

test('a menu taller than the window is capped and scrolls instead of moving further', () => {
  // No position fixes this one, which is why moving alone was never enough.
  const p = resolvePointMenuPlacement({ ...ROOMY, menuTop: 400, menuHeight: 2000 });
  assert.equal(p.clampHeight, 800 - 16);
  // Lifted to the top margin, not to `800 - 8 - 2000`, which would be far off-screen above.
  assert.equal(p.shiftY, 8 - 400);
});

test('the cap is measured against the capped height, not the wanted height', () => {
  // Shifting by the uncapped height is how a too-tall menu ends up pinned above the window.
  const p = resolvePointMenuPlacement({ ...ROOMY, menuTop: 100, menuHeight: 5000 });
  assert.equal(p.shiftY, 8 - 100);
  assert.ok(p.clampHeight !== null && p.clampHeight <= 800 - 16);
});

test('a menu hanging off the right is pulled back in', () => {
  const p = resolvePointMenuPlacement({ ...ROOMY, menuLeft: 1200 });
  // 1280 - 8 - 220 = 1052.
  assert.equal(p.shiftX, 1052 - 1200);
});

test('a menu opened past the left or top edge is pushed in', () => {
  // Long-press on a mobile layout can place a menu at a negative offset.
  const p = resolvePointMenuPlacement({ ...ROOMY, menuLeft: -40, menuTop: -20 });
  assert.equal(p.shiftX, 48);
  assert.equal(p.shiftY, 28);
});

test('a menu wider than the window keeps its leading edge', () => {
  // That is where the labels start and where the pointer already is.
  const p = resolvePointMenuPlacement({
    ...ROOMY,
    menuLeft: 30,
    menuWidth: 400,
    viewportWidth: 360,
  });
  assert.equal(p.shiftX, 8 - 30);
});

test('both axes are corrected independently', () => {
  // A menu opened in the bottom-right corner needs both, and neither may swallow the other.
  const p = resolvePointMenuPlacement({ ...ROOMY, menuTop: 700, menuLeft: 1200 });
  assert.equal(p.shiftY, 492 - 700);
  assert.equal(p.shiftX, 1052 - 1200);
});

test('the margin is honoured on every edge', () => {
  const tight = resolvePointMenuPlacement({ ...ROOMY, menuTop: 700, margin: 0 });
  const loose = resolvePointMenuPlacement({ ...ROOMY, menuTop: 700, margin: 40 });
  // A bigger margin lifts it further: 800-0-300=500 against 800-40-300=460.
  assert.equal(tight.shiftY - loose.shiftY, 40);
});

test('a zero-height menu mid-measurement is not treated as needing a cap', () => {
  // The first frame after `v-if` can measure empty; a cap of 0 would then stick at 0.
  const p = resolvePointMenuPlacement({ ...ROOMY, menuHeight: 0 });
  assert.equal(p.clampHeight, null);
});
