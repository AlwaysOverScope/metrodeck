/**
 * Keeping a click-anchored menu inside the window.
 *
 * The session, VM-terminal and VM-folder context menus are `position: fixed` at the click point,
 * placed by code that guesses how big they will be:
 *
 *     const menuH = 240;
 *     const y = Math.min(e.clientY, Math.max(8, window.innerHeight - menuH - 8));
 *
 * The session menu renders up to a dozen or more of its conditional items, so it is routinely
 * twice that guess — the guess reserves 240px of room and the rest of the menu flows off the
 * bottom of the page, where it cannot be reached. Nothing measured it afterwards, and the
 * stylesheet gave `.ctx-menu` no `max-height` either, so there was nothing to catch it.
 *
 * This is the correction, computed from the menu's *measured* size. It deliberately returns
 * deltas rather than absolute coordinates: the position is bound to reactive state in the
 * template, and a delta can be applied as a `transform` that composes with that binding instead
 * of fighting it on every re-render.
 */

export interface PointMenuInput {
  /** The menu's current position, in viewport coordinates. */
  menuTop: number;
  menuLeft: number;
  /** Its natural size — `scrollHeight`, not a clipped rect. */
  menuWidth: number;
  menuHeight: number;
  viewportWidth: number;
  viewportHeight: number;
  /** How close to the window edge the menu may come. */
  margin: number;
}

export interface PointMenuPlacement {
  /** Horizontal correction in px. 0 means none needed. */
  shiftX: number;
  /** Vertical correction in px. 0 means none needed. */
  shiftY: number;
  /**
   * A height cap, or `null` to leave the stylesheet alone.
   *
   * Only set when the menu cannot fit the window at any position, which is the case no amount of
   * moving can fix — it has to scroll instead.
   */
  clampHeight: number | null;
}

export function resolvePointMenuPlacement(i: PointMenuInput): PointMenuPlacement {
  const roomForHeight = i.viewportHeight - 2 * i.margin;
  const clampHeight = i.menuHeight > roomForHeight ? Math.max(0, roomForHeight) : null;

  // The shift is computed from the height the menu *wants*, not the capped one, and the two
  // cannot disagree: a cap only exists when the menu exceeds the window, and at exactly that
  // height the only legal position is the leading margin — which is where both answers land.
  return {
    shiftX: shiftInto(i.menuLeft, i.menuWidth, i.viewportWidth, i.margin),
    shiftY: shiftInto(i.menuTop, i.menuHeight, i.viewportHeight, i.margin),
    clampHeight,
  };
}

/**
 * How far to move a span of `size` starting at `start` so it sits inside `[margin, extent - margin]`.
 *
 * Shared by both axes because the arithmetic is identical and getting one of them subtly
 * different from the other is the kind of thing nobody notices until a menu opens in a corner.
 */
function shiftInto(start: number, size: number, extent: number, margin: number): number {
  const minStart = margin;
  const maxStart = extent - margin - size;

  // Bigger than the window even after capping: the leading edge is the one to keep, since that is
  // where the labels and the pointer are.
  if (maxStart < minStart) return minStart - start;
  if (start < minStart) return minStart - start;
  if (start > maxStart) return maxStart - start;
  return 0;
}
