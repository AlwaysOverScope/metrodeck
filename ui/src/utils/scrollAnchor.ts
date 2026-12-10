/**
 * Keeping the turn you are reading still while content is inserted above it.
 *
 * The chat stream sets `overflow-anchor: none`, so the browser will not do this for us, and the
 * turns set `content-visibility: auto` with a 96px `contain-intrinsic-size`. That combination
 * breaks the obvious approach of "measure the height gained and add it to `scrollTop`": the
 * freshly prepended turns are offscreen, so they report the 96px placeholder rather than their
 * real height, and the measured gain is a large underestimate. The correction lands short, and
 * then the real heights arrive and slide the content further.
 *
 * Anchoring on an element that is already on screen avoids the whole problem — it has been
 * rendered, so its geometry is real, and holding its on-screen position is exactly what the
 * reader perceives as "nothing moved".
 */

export interface AnchorCandidate {
  id: string;
  /** Offset of the element's top edge from the container's top edge, in px. */
  top: number;
  height: number;
}

export interface ScrollAnchor {
  id: string;
  /** Where the anchored element sat relative to the container's top edge. */
  screenOffset: number;
}

/**
 * Pick the turn to hold still: the first one that is at least partly on screen.
 *
 * On-screen matters. An offscreen turn under `content-visibility: auto` reports a placeholder
 * height, so anchoring to one would reintroduce the measurement error this exists to avoid.
 */
export function pickScrollAnchor(
  candidates: readonly AnchorCandidate[],
  viewportTop = 0
): ScrollAnchor | null {
  if (candidates.length === 0) return null;
  for (const c of candidates) {
    if (c.top + c.height > viewportTop) {
      return { id: c.id, screenOffset: c.top };
    }
  }
  // Everything is above the viewport (the container was scrolled past its own content, which can
  // happen mid-relayout). The last turn is the closest thing to what the reader can see.
  const last = candidates[candidates.length - 1];
  return { id: last.id, screenOffset: last.top };
}

/**
 * Scroll offset that puts the anchored element back where it was.
 *
 * Never negative: a correction that would scroll above the top of the content is a sign the
 * anchor moved for some other reason, and clamping is less disruptive than bouncing.
 */
export function anchoredScrollTop(opts: {
  currentScrollTop: number;
  screenOffsetBefore: number;
  screenOffsetAfter: number;
}): number {
  const delta = opts.screenOffsetAfter - opts.screenOffsetBefore;
  return Math.max(0, opts.currentScrollTop + delta);
}
