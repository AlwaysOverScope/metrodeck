/**
 * FigJam-style context-based smart snapping & alignment guide engine.
 * Pure world-space geometry helpers with zero DOM/Vue dependencies.
 */

export interface SnapRect {
  id: string;
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface SnapAlignmentGuide {
  axis: 'x' | 'y';
  /** World-space coordinate along `axis` (x for vertical line, y for horizontal line). */
  pos: number;
  /** World-space span along the perpendicular axis. */
  start: number;
  end: number;
  kind: 'edge' | 'center';
}

export interface SnapSpacingGuide {
  axis: 'x' | 'y';
  /** Gap distance in world pixels. */
  distance: number;
  /** Perpendicular coordinate where the measurement line sits. */
  crossPos: number;
  /** Span segments to draw (each segment represents one equal gap). */
  segments: Array<{ start: number; end: number }>;
}

export interface DragSnapResult {
  dx: number;
  dy: number;
  snappedX: boolean;
  snappedY: boolean;
  guides: SnapAlignmentGuide[];
  spacingGuides: SnapSpacingGuide[];
}

export type SnapResizeHandle = 'nw' | 'ne' | 'sw' | 'se' | 'n' | 'e' | 's' | 'w';

export interface ResizeSnapResult {
  x: number;
  y: number;
  w: number;
  h: number;
  guides: SnapAlignmentGuide[];
}

/** Convert a screen-pixel snap threshold (~7px) into zoom-compensated world pixels. */
export function snapThresholdWorld(zoom: number, screenPx = 7): number {
  const safeZoom = Number.isFinite(zoom) && zoom > 0.05 ? zoom : 1;
  return Math.max(3, Math.min(18, screenPx / safeZoom));
}

function rangesOverlap(aStart: number, aEnd: number, bStart: number, bEnd: number): boolean {
  return Math.min(aEnd, bEnd) - Math.max(aStart, bStart) > 0;
}

function overlapMidpoint(aStart: number, aEnd: number, bStart: number, bEnd: number): number {
  const lo = Math.max(aStart, bStart);
  const hi = Math.min(aEnd, bEnd);
  return (lo + hi) / 2;
}

/**
 * Compute FigJam-style alignment + equal-spacing snapping for a dragged bounding box
 * against neighboring context rectangles.
 */
export function computeDragSnap(
  dragRect: { x: number; y: number; w: number; h: number },
  others: SnapRect[],
  zoom = 1,
  screenThresholdPx = 7
): DragSnapResult {
  if (others.length === 0) {
    return { dx: 0, dy: 0, snappedX: false, snappedY: false, guides: [], spacingGuides: [] };
  }

  const threshold = snapThresholdWorld(zoom, screenThresholdPx);
  const dragLeft = dragRect.x;
  const dragCx = dragRect.x + dragRect.w / 2;
  const dragRight = dragRect.x + dragRect.w;
  const dragTop = dragRect.y;
  const dragCy = dragRect.y + dragRect.h / 2;
  const dragBottom = dragRect.y + dragRect.h;

  // 1. Edge & center alignment candidates along X and Y
  let bestDx = 0;
  let bestAbsDx = threshold + 0.001;
  let snappedX = false;

  let bestDy = 0;
  let bestAbsDy = threshold + 0.001;
  let snappedY = false;

  const dragAnchorsX = [
    { val: dragLeft, kind: 'edge' as const },
    { val: dragCx, kind: 'center' as const },
    { val: dragRight, kind: 'edge' as const },
  ];
  const dragAnchorsY = [
    { val: dragTop, kind: 'edge' as const },
    { val: dragCy, kind: 'center' as const },
    { val: dragBottom, kind: 'edge' as const },
  ];

  for (const o of others) {
    const oAnchorsX = [o.x, o.x + o.w / 2, o.x + o.w];
    for (const da of dragAnchorsX) {
      for (const oa of oAnchorsX) {
        const delta = oa - da.val;
        const abs = Math.abs(delta);
        if (abs < bestAbsDx) {
          bestAbsDx = abs;
          bestDx = delta;
          snappedX = true;
        }
      }
    }

    const oAnchorsY = [o.y, o.y + o.h / 2, o.y + o.h];
    for (const da of dragAnchorsY) {
      for (const oa of oAnchorsY) {
        const delta = oa - da.val;
        const abs = Math.abs(delta);
        if (abs < bestAbsDy) {
          bestAbsDy = abs;
          bestDy = delta;
          snappedY = true;
        }
      }
    }
  }

  // 2. Equal-spacing distribution snapping (horizontal row & vertical column)
  const spacingGuides: SnapSpacingGuide[] = [];

  // Horizontal equal-spacing among Y-overlapping neighbors
  const rowNeighbors = others
    .filter((o) => rangesOverlap(dragTop + (snappedY ? bestDy : 0), dragBottom + (snappedY ? bestDy : 0), o.y, o.y + o.h))
    .sort((a, b) => a.x - b.x);

  if (rowNeighbors.length >= 2) {
    let bestSpacingDx: number | null = null;
    let bestSpacingDist = threshold + 0.001;
    let bestSpacingGuide: SnapSpacingGuide | null = null;

    // A) Dragged item centered between two adjacent neighbors A and B
    for (let i = 0; i < rowNeighbors.length - 1; i++) {
      const leftN = rowNeighbors[i];
      const rightN = rowNeighbors[i + 1];
      const leftEdge = leftN.x + leftN.w;
      const rightEdge = rightN.x;
      const available = rightEdge - leftEdge - dragRect.w;
      if (available >= 4) {
        const idealGap = available / 2;
        const idealX = leftEdge + idealGap;
        const delta = idealX - dragLeft;
        const abs = Math.abs(delta);
        if (abs <= threshold && abs < bestSpacingDist) {
          bestSpacingDist = abs;
          bestSpacingDx = delta;
          const crossPos = overlapMidpoint(
            dragTop + (snappedY ? bestDy : 0),
            dragBottom + (snappedY ? bestDy : 0),
            Math.min(leftN.y, rightN.y),
            Math.max(leftN.y + leftN.h, rightN.y + rightN.h)
          );
          bestSpacingGuide = {
            axis: 'x',
            distance: Math.round(idealGap),
            crossPos,
            segments: [
              { start: leftEdge, end: idealX },
              { start: idealX + dragRect.w, end: rightEdge },
            ],
          };
        }
      }
    }

    // B) Dragged item continuing a gap from an adjacent pair (A, B) -> C on right or C -> (A, B) on left
    for (let i = 0; i < rowNeighbors.length - 1; i++) {
      const a = rowNeighbors[i];
      const b = rowNeighbors[i + 1];
      const gap = b.x - (a.x + a.w);
      if (gap < 4 || gap > 800) continue;

      // Trailing to the right of B
      const rightIdealX = b.x + b.w + gap;
      const rightDelta = rightIdealX - dragLeft;
      if (Math.abs(rightDelta) <= threshold && Math.abs(rightDelta) < bestSpacingDist) {
        bestSpacingDist = Math.abs(rightDelta);
        bestSpacingDx = rightDelta;
        const crossPos = overlapMidpoint(
          dragTop + (snappedY ? bestDy : 0),
          dragBottom + (snappedY ? bestDy : 0),
          b.y,
          b.y + b.h
        );
        bestSpacingGuide = {
          axis: 'x',
          distance: Math.round(gap),
          crossPos,
          segments: [
            { start: a.x + a.w, end: b.x },
            { start: b.x + b.w, end: rightIdealX },
          ],
        };
      }

      // Leading to the left of A
      const leftIdealX = a.x - gap - dragRect.w;
      const leftDelta = leftIdealX - dragLeft;
      if (Math.abs(leftDelta) <= threshold && Math.abs(leftDelta) < bestSpacingDist) {
        bestSpacingDist = Math.abs(leftDelta);
        bestSpacingDx = leftDelta;
        const crossPos = overlapMidpoint(
          dragTop + (snappedY ? bestDy : 0),
          dragBottom + (snappedY ? bestDy : 0),
          a.y,
          a.y + a.h
        );
        bestSpacingGuide = {
          axis: 'x',
          distance: Math.round(gap),
          crossPos,
          segments: [
            { start: leftIdealX + dragRect.w, end: a.x },
            { start: a.x + a.w, end: b.x },
          ],
        };
      }
    }

    if (bestSpacingDx !== null && bestSpacingGuide && (!snappedX || bestSpacingDist < bestAbsDx)) {
      bestDx = bestSpacingDx;
      snappedX = true;
      spacingGuides.push(bestSpacingGuide);
    }
  }

  // Vertical equal-spacing among X-overlapping neighbors
  const colNeighbors = others
    .filter((o) => rangesOverlap(dragLeft + (snappedX ? bestDx : 0), dragRight + (snappedX ? bestDx : 0), o.x, o.x + o.w))
    .sort((a, b) => a.y - b.y);

  if (colNeighbors.length >= 2) {
    let bestSpacingDy: number | null = null;
    let bestSpacingDist = threshold + 0.001;
    let bestSpacingGuide: SnapSpacingGuide | null = null;

    // A) Centered vertically between two neighbors
    for (let i = 0; i < colNeighbors.length - 1; i++) {
      const topN = colNeighbors[i];
      const botN = colNeighbors[i + 1];
      const topEdge = topN.y + topN.h;
      const botEdge = botN.y;
      const available = botEdge - topEdge - dragRect.h;
      if (available >= 4) {
        const idealGap = available / 2;
        const idealY = topEdge + idealGap;
        const delta = idealY - dragTop;
        const abs = Math.abs(delta);
        if (abs <= threshold && abs < bestSpacingDist) {
          bestSpacingDist = abs;
          bestSpacingDy = delta;
          const crossPos = overlapMidpoint(
            dragLeft + (snappedX ? bestDx : 0),
            dragRight + (snappedX ? bestDx : 0),
            Math.min(topN.x, botN.x),
            Math.max(topN.x + topN.w, botN.x + botN.w)
          );
          bestSpacingGuide = {
            axis: 'y',
            distance: Math.round(idealGap),
            crossPos,
            segments: [
              { start: topEdge, end: idealY },
              { start: idealY + dragRect.h, end: botEdge },
            ],
          };
        }
      }
    }

    // B) Trailing below or leading above an adjacent vertical pair
    for (let i = 0; i < colNeighbors.length - 1; i++) {
      const a = colNeighbors[i];
      const b = colNeighbors[i + 1];
      const gap = b.y - (a.y + a.h);
      if (gap < 4 || gap > 800) continue;

      const belowIdealY = b.y + b.h + gap;
      const belowDelta = belowIdealY - dragTop;
      if (Math.abs(belowDelta) <= threshold && Math.abs(belowDelta) < bestSpacingDist) {
        bestSpacingDist = Math.abs(belowDelta);
        bestSpacingDy = belowDelta;
        const crossPos = overlapMidpoint(
          dragLeft + (snappedX ? bestDx : 0),
          dragRight + (snappedX ? bestDx : 0),
          b.x,
          b.x + b.w
        );
        bestSpacingGuide = {
          axis: 'y',
          distance: Math.round(gap),
          crossPos,
          segments: [
            { start: a.y + a.h, end: b.y },
            { start: b.y + b.h, end: belowIdealY },
          ],
        };
      }

      const aboveIdealY = a.y - gap - dragRect.h;
      const aboveDelta = aboveIdealY - dragTop;
      if (Math.abs(aboveDelta) <= threshold && Math.abs(aboveDelta) < bestSpacingDist) {
        bestSpacingDist = Math.abs(aboveDelta);
        bestSpacingDy = aboveDelta;
        const crossPos = overlapMidpoint(
          dragLeft + (snappedX ? bestDx : 0),
          dragRight + (snappedX ? bestDx : 0),
          a.x,
          a.x + a.w
        );
        bestSpacingGuide = {
          axis: 'y',
          distance: Math.round(gap),
          crossPos,
          segments: [
            { start: aboveIdealY + dragRect.h, end: a.y },
            { start: a.y + a.h, end: b.y },
          ],
        };
      }
    }

    if (bestSpacingDy !== null && bestSpacingGuide && (!snappedY || bestSpacingDist < bestAbsDy)) {
      bestDy = bestSpacingDy;
      snappedY = true;
      spacingGuides.push(bestSpacingGuide);
    }
  }

  // 3. Collect visual alignment guide lines at the final snapped position
  const finalX = dragRect.x + (snappedX ? bestDx : 0);
  const finalY = dragRect.y + (snappedY ? bestDy : 0);
  const finalLeft = finalX;
  const finalCx = finalX + dragRect.w / 2;
  const finalRight = finalX + dragRect.w;
  const finalTop = finalY;
  const finalCy = finalY + dragRect.h / 2;
  const finalBottom = finalY + dragRect.h;

  const guides: SnapAlignmentGuide[] = [];
  const EPS = 0.75;

  if (snappedX) {
    const xBuckets = new Map<number, { start: number; end: number; kind: 'edge' | 'center' }>();
    const finalXAnchors = [
      { val: finalLeft, kind: 'edge' as const },
      { val: finalCx, kind: 'center' as const },
      { val: finalRight, kind: 'edge' as const },
    ];
    for (const o of others) {
      const oAnchors = [o.x, o.x + o.w / 2, o.x + o.w];
      for (const fa of finalXAnchors) {
        for (const oa of oAnchors) {
          if (Math.abs(fa.val - oa) <= EPS) {
            const key = Math.round(oa * 2) / 2;
            const prev = xBuckets.get(key);
            const segStart = Math.min(finalTop, o.y);
            const segEnd = Math.max(finalBottom, o.y + o.h);
            if (!prev) {
              xBuckets.set(key, { start: segStart, end: segEnd, kind: fa.kind });
            } else {
              prev.start = Math.min(prev.start, segStart);
              prev.end = Math.max(prev.end, segEnd);
            }
          }
        }
      }
    }
    for (const [pos, info] of xBuckets.entries()) {
      guides.push({ axis: 'x', pos, start: info.start, end: info.end, kind: info.kind });
    }
  }

  if (snappedY) {
    const yBuckets = new Map<number, { start: number; end: number; kind: 'edge' | 'center' }>();
    const finalYAnchors = [
      { val: finalTop, kind: 'edge' as const },
      { val: finalCy, kind: 'center' as const },
      { val: finalBottom, kind: 'edge' as const },
    ];
    for (const o of others) {
      const oAnchors = [o.y, o.y + o.h / 2, o.y + o.h];
      for (const fa of finalYAnchors) {
        for (const oa of oAnchors) {
          if (Math.abs(fa.val - oa) <= EPS) {
            const key = Math.round(oa * 2) / 2;
            const prev = yBuckets.get(key);
            const segStart = Math.min(finalLeft, o.x);
            const segEnd = Math.max(finalRight, o.x + o.w);
            if (!prev) {
              yBuckets.set(key, { start: segStart, end: segEnd, kind: fa.kind });
            } else {
              prev.start = Math.min(prev.start, segStart);
              prev.end = Math.max(prev.end, segEnd);
            }
          }
        }
      }
    }
    for (const [pos, info] of yBuckets.entries()) {
      guides.push({ axis: 'y', pos, start: info.start, end: info.end, kind: info.kind });
    }
  }

  return {
    dx: snappedX ? bestDx : 0,
    dy: snappedY ? bestDy : 0,
    snappedX,
    snappedY,
    guides,
    spacingGuides,
  };
}

/**
 * Compute edge snapping while resizing a node from a corner (`nw`, `ne`, `sw`, `se`)
 * or single-edge (`n`, `e`, `s`, `w`) handle. Only snaps edges that are actually moving.
 */
export function computeResizeSnap(
  rect: { x: number; y: number; w: number; h: number },
  handle: SnapResizeHandle,
  others: SnapRect[],
  minW: number,
  minH: number,
  zoom = 1,
  screenThresholdPx = 7
): ResizeSnapResult {
  if (others.length === 0) {
    return { ...rect, guides: [] };
  }

  const threshold = snapThresholdWorld(zoom, screenThresholdPx);
  let { x, y, w, h } = rect;
  const guides: SnapAlignmentGuide[] = [];

  const movingLeft = handle === 'nw' || handle === 'sw' || handle === 'w';
  const movingRight = handle === 'ne' || handle === 'se' || handle === 'e';
  const movingTop = handle === 'nw' || handle === 'ne' || handle === 'n';
  const movingBottom = handle === 'sw' || handle === 'se' || handle === 's';

  // Snap moving vertical edge (left or right) only when resizing horizontally
  if (movingLeft || movingRight) {
    const targetEdgeX = movingLeft ? x : x + w;
    let bestDeltaX = 0;
    let bestAbsX = threshold + 0.001;
    let matchedX: { pos: number; start: number; end: number } | null = null;

    for (const o of others) {
      const candidates = [o.x, o.x + o.w / 2, o.x + o.w];
      for (const c of candidates) {
        const d = c - targetEdgeX;
        const abs = Math.abs(d);
        if (abs < bestAbsX) {
          const nextW = movingLeft ? w - d : w + d;
          if (nextW >= minW) {
            bestAbsX = abs;
            bestDeltaX = d;
            matchedX = { pos: c, start: Math.min(y, o.y), end: Math.max(y + h, o.y + o.h) };
          }
        }
      }
    }

    if (matchedX) {
      if (movingLeft) {
        x += bestDeltaX;
        w -= bestDeltaX;
      } else if (movingRight) {
        w += bestDeltaX;
      }
      guides.push({ axis: 'x', pos: matchedX.pos, start: matchedX.start, end: matchedX.end, kind: 'edge' });
    }
  }

  // Snap moving horizontal edge (top or bottom) only when resizing vertically
  if (movingTop || movingBottom) {
    const targetEdgeY = movingTop ? y : y + h;
    let bestDeltaY = 0;
    let bestAbsY = threshold + 0.001;
    let matchedY: { pos: number; start: number; end: number } | null = null;

    for (const o of others) {
      const candidates = [o.y, o.y + o.h / 2, o.y + o.h];
      for (const c of candidates) {
        const d = c - targetEdgeY;
        const abs = Math.abs(d);
        if (abs < bestAbsY) {
          const nextH = movingTop ? h - d : h + d;
          if (nextH >= minH) {
            bestAbsY = abs;
            bestDeltaY = d;
            matchedY = { pos: c, start: Math.min(x, o.x), end: Math.max(x + w, o.x + o.w) };
          }
        }
      }
    }

    if (matchedY) {
      if (movingTop) {
        y += bestDeltaY;
        h -= bestDeltaY;
      } else if (movingBottom) {
        h += bestDeltaY;
      }
      guides.push({ axis: 'y', pos: matchedY.pos, start: matchedY.start, end: matchedY.end, kind: 'edge' });
    }
  }

  return { x: Math.round(x), y: Math.round(y), w: Math.round(w), h: Math.round(h), guides };
}
