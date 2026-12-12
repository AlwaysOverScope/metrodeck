import assert from 'node:assert/strict';
import test from 'node:test';

import {
  resolveDropdownPlacement,
  type DropdownPlacementInput,
} from '../src/utils/dropdownPlacement.ts';

/**
 * Edge detection for the CSS-anchored dropdowns, which were pinned below their trigger with no
 * regard for the viewport: open one near the bottom and it ran off the screen instead of flipping.
 *
 * The first property any of these tests protect is that a menu with room is left ALONE — the CSS
 * placement is the happy path and this only corrects overflow, which is what makes it safe to add
 * to menus whose layout is already right.
 */

/** A 200x150 menu under a trigger in the middle of a 1200x800 window: nothing to correct. */
const ROOMY: DropdownPlacementInput = {
  trigger: { top: 300, bottom: 330 },
  // Right-aligned under a trigger whose right edge is at 600, so 600 - 200.
  menuLeft: 400,
  menuWidth: 200,
  menuHeight: 150,
  viewportWidth: 1200,
  viewportHeight: 800,
  gap: 6,
  margin: 8,
};

test('a menu with room is not touched', () => {
  const p = resolveDropdownPlacement(ROOMY);
  assert.equal(p.side, 'bottom');
  assert.equal(p.shiftX, 0);
  assert.equal(p.clampHeight, null, 'the stylesheet max-height must be left alone');
});

test('a menu with no room below flips above its trigger', () => {
  // The reported case: the trigger sits near the bottom, so the menu ran off the viewport.
  const p = resolveDropdownPlacement({
    ...ROOMY,
    trigger: { top: 700, bottom: 730 },
  });
  assert.equal(p.side, 'top');
  assert.equal(p.clampHeight, null, 'it fits above, so no cap is needed');
});

test('below is preferred while it still fits, flipping only when it does not', () => {
  // Boundary either side of exactly enough room, since "prefer below" is the whole reason the
  // flip is conditional rather than "whichever side has more space".
  // Space below is `800 - bottom - gap(6) - margin(8)`, so 636 leaves exactly the 150 needed.
  const fits = { ...ROOMY, trigger: { top: 500, bottom: 636 } };
  assert.equal(resolveDropdownPlacement(fits).side, 'bottom', '150 into exactly 150');
  const oneShort = { ...ROOMY, trigger: { top: 500, bottom: 637 } };
  assert.equal(resolveDropdownPlacement(oneShort).side, 'top', 'one pixel short of fitting');
});

test('an exact fit above is still a fit', () => {
  // Same boundary as below, on the side that only gets used after a flip. Space above is
  // `top - gap(6) - margin(8)`, so 164 leaves exactly the 150 needed.
  const fits = { ...ROOMY, trigger: { top: 164, bottom: 700 } };
  const p = resolveDropdownPlacement(fits);
  assert.equal(p.side, 'top');
  assert.equal(p.clampHeight, null, 'it fits exactly, so nothing is capped');
});

test('a trigger taller than the window cannot produce a negative height', () => {
  // The anchor is the menu's `offsetParent`, which is sometimes a large wrapper rather than a
  // small button — so both sides can be negative at once. A negative `max-height` is invalid CSS
  // and would be silently dropped, leaving the overflow this exists to prevent.
  const p = resolveDropdownPlacement({
    ...ROOMY,
    trigger: { top: 0, bottom: 800 },
  });
  assert.ok(p.clampHeight !== null, 'nothing fits, so it must be capped');
  assert.ok(p.clampHeight >= 0, `got ${p.clampHeight}`);
});

test('an oversized menu pins left even when its natural left is on-screen', () => {
  // The distinguishing case for the too-wide rule: clamping to `maxLeft` here would be a
  // NEGATIVE left, pushing the start of every label off the screen to keep the right edge in.
  const p = resolveDropdownPlacement({
    ...ROOMY,
    menuWidth: 400,
    viewportWidth: 360,
    menuLeft: 20,
  });
  assert.equal(p.shiftX, 8 - 20, 'left edge ends at the margin, not off-screen');
});

test('with room on neither side it takes the roomier one and caps the height', () => {
  // A tall menu in a short window: it must scroll inside the viewport rather than overflow it.
  const p = resolveDropdownPlacement({
    ...ROOMY,
    menuHeight: 900,
    viewportHeight: 500,
    trigger: { top: 320, bottom: 350 },
  });
  assert.equal(p.side, 'top', 'above has 306px, below has 136px');
  assert.equal(p.clampHeight, 320 - 6 - 8);
});

test('a tie on space goes below, where the menu is expected to be', () => {
  // Trigger dead centre, menu too tall for either side: no reason to disorient the reader.
  const p = resolveDropdownPlacement({
    ...ROOMY,
    menuHeight: 900,
    viewportHeight: 800,
    trigger: { top: 385, bottom: 415 },
  });
  assert.equal(p.side, 'bottom');
  assert.ok(p.clampHeight !== null && p.clampHeight > 0);
});

test('a right-aligned menu that would hang off the left edge is nudged back in', () => {
  // `right: 0` on a narrow trigger near the left edge puts a wide menu off-screen.
  const p = resolveDropdownPlacement({
    ...ROOMY,
    menuWidth: 340,
    // `right: 0` on a trigger ending at x=80 puts the left edge at 80 - 340.
    menuLeft: -260,
  });
  assert.equal(p.shiftX, 268, 'nudged right to the 8px margin');
});

test('a left-aligned menu that would hang off the right edge is nudged back in', () => {
  const p = resolveDropdownPlacement({
    ...ROOMY,
    menuWidth: 340,
    // `left: 0` on a trigger starting at x=1100.
    menuLeft: 1100,
  });
  // Max allowed left is 1200 - 8 - 340 = 852.
  assert.equal(p.shiftX, 852 - 1100);
});

test('a menu wider than the window pins to the leading edge', () => {
  // Labels are read from the left, so losing the right end is better than losing the start.
  const p = resolveDropdownPlacement({
    ...ROOMY,
    menuWidth: 400,
    viewportWidth: 360,
    menuLeft: -200,
  });
  assert.equal(p.shiftX, 8 - -200, 'pushed to the 8px margin despite not fitting');
});

test('the two corrections are independent', () => {
  // A menu in the bottom-left corner needs both, and neither decision may swallow the other.
  const p = resolveDropdownPlacement({
    ...ROOMY,
    menuWidth: 340,
    menuLeft: -260,
    trigger: { top: 700, bottom: 730 },
  });
  assert.equal(p.side, 'top');
  assert.equal(p.shiftX, 268);
});

test('the gap and margin both come out of the available space', () => {
  // Off-by-one here is how a flipped menu ends up one pixel under the window chrome.
  const base = { ...ROOMY, menuHeight: 900, viewportHeight: 500 };
  const tight = resolveDropdownPlacement({ ...base, gap: 0, margin: 0 });
  const loose = resolveDropdownPlacement({ ...base, gap: 10, margin: 20 });
  assert.ok(
    tight.clampHeight !== null && loose.clampHeight !== null,
    'both overflow, so both are capped'
  );
  assert.equal(tight.clampHeight - loose.clampHeight, 30);
});

test('a trigger already off-screen does not produce a negative height', () => {
  // Scrolled-away triggers and mid-transition measurements both do this; a negative max-height
  // would collapse the menu to nothing instead of simply being wrong.
  const p = resolveDropdownPlacement({
    ...ROOMY,
    menuHeight: 400,
    trigger: { top: -500, bottom: -470 },
  });
  assert.ok(p.clampHeight === null || p.clampHeight >= 0, `got ${p.clampHeight}`);
});
