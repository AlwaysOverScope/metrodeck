/**
 * Edge detection for the CSS-anchored dropdown menus.
 *
 * Every menu in the app is `position: absolute; top: calc(100% + gap)` against a
 * `position: relative` wrapper, which means "always below, always aligned to one edge" with no
 * regard for where that lands. Open one near the bottom of the window and it runs off the
 * viewport instead of flipping above its trigger; open a wide one near the right and it hangs
 * off the side.
 *
 * This is the decision half of the fix, kept pure because the arithmetic is the whole substance
 * and it is the part that is easy to get subtly wrong in a way nobody notices until a menu is
 * unreachable. The DOM half lives in `directives/edgeGuard.ts`.
 *
 * Deliberately a correction rather than a positioning engine: the CSS placement stays the happy
 * path and this only overrides what would otherwise overflow. A menu that already fits is left
 * completely alone, which is why adding it to an existing menu cannot regress its layout.
 */

export interface TriggerSpan {
  top: number;
  bottom: number;
}

export interface DropdownPlacementInput {
  /** The anchor's vertical span (the menu's `offsetParent`), in viewport coordinates. */
  trigger: TriggerSpan;
  /**
   * Where the stylesheet actually put the menu's left edge, in viewport coordinates.
   *
   * Measured rather than derived from the trigger and an alignment flag. The CSS pins these menus
   * by `right: 0` or `left: 0`, and reading which one is active back out of `getComputedStyle` is
   * unreliable — browsers resolve the `auto` side to a used pixel value for positioned elements.
   * Guessing wrong there would nudge a menu that was sitting perfectly well.
   */
  menuLeft: number;
  /** The menu's natural size, measured with the CSS placement still applied. */
  menuWidth: number;
  menuHeight: number;
  viewportWidth: number;
  viewportHeight: number;
  /** The `calc(100% + gap)` offset the CSS already applies between trigger and menu. */
  gap: number;
  /** How close to the viewport edge the menu may come. */
  margin: number;
}

export interface DropdownPlacement {
  /** `top` means flipped above the trigger. */
  side: 'bottom' | 'top';
  /** Horizontal correction in px, applied on top of the CSS alignment. 0 means none needed. */
  shiftX: number;
  /**
   * A height cap for the chosen side, or `null` to leave the stylesheet's own `max-height`
   * untouched — which is the common case, and the reason this does not quietly widen menus that
   * were deliberately kept short.
   */
  clampHeight: number | null;
}

/** Space between the trigger and a viewport edge, less the gap and margin. */
function spaceBelow(i: DropdownPlacementInput): number {
  return i.viewportHeight - i.trigger.bottom - i.gap - i.margin;
}

function spaceAbove(i: DropdownPlacementInput): number {
  return i.trigger.top - i.gap - i.margin;
}

export function resolveDropdownPlacement(i: DropdownPlacementInput): DropdownPlacement {
  const below = spaceBelow(i);
  const above = spaceAbove(i);

  // Below is the design intent, so it wins whenever the menu actually fits there. Flipping is
  // only worth the disorientation when it buys the reader the whole menu.
  let side: 'bottom' | 'top';
  if (i.menuHeight <= below) {
    side = 'bottom';
  } else if (i.menuHeight <= above) {
    side = 'top';
  } else {
    // Neither side fits: take the roomier one and let it scroll rather than overflow. Ties go
    // to below, again because that is where the menu is expected to be.
    side = above > below ? 'top' : 'bottom';
  }

  const available = side === 'top' ? above : below;
  // Only cap when the menu would otherwise overflow — see `clampHeight`.
  const clampHeight = i.menuHeight > available ? Math.max(0, available) : null;

  return { side, shiftX: resolveShiftX(i), clampHeight };
}

/**
 * How far to nudge the menu horizontally so it sits inside the viewport.
 *
 * Positive moves right. Split out because the vertical and horizontal decisions are independent
 * — a menu can need one, both or neither.
 */
function resolveShiftX(i: DropdownPlacementInput): number {
  const naturalLeft = i.menuLeft;
  const minLeft = i.margin;
  const maxLeft = i.viewportWidth - i.margin - i.menuWidth;

  // Wider than the viewport allows: pin to the leading edge. Centring or right-pinning it would
  // push the start of each label off-screen, and labels are read from the left.
  if (maxLeft < minLeft) {
    return minLeft - naturalLeft;
  }
  if (naturalLeft < minLeft) {
    return minLeft - naturalLeft;
  }
  if (naturalLeft > maxLeft) {
    return maxLeft - naturalLeft;
  }
  return 0;
}
