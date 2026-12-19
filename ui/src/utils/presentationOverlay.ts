/**
 * Pure, zero-DOM geometry, history, hit-testing, and laser-trail engine for
 * MetroDeck's app-wide Presentation Mode overlay (laser beam, freehand pen,
 * translucent highlighter, directional arrow, object eraser, and click-through).
 */

export type PresentationTool =
  | 'passthrough'
  | 'laser'
  | 'pen'
  | 'highlighter'
  | 'arrow'
  | 'eraser';

export type StrokeSizePreset = 'sm' | 'md' | 'lg';

export interface OverlayPoint {
  x: number;
  y: number;
}

export interface LaserTrailPoint {
  x: number;
  y: number;
  t: number;
}

export interface PresentationStroke {
  id: string;
  tool: 'pen' | 'highlighter' | 'arrow';
  color: string;
  width: number;
  alpha: number;
  points: OverlayPoint[];
}

export interface OverlayColorSwatch {
  id: string;
  label: string;
  hex: string;
}

export const PRESENTATION_COLOR_SWATCHES: OverlayColorSwatch[] = [
  { id: 'rose', label: 'Laser Rose', hex: '#F43F5E' },
  { id: 'amber', label: 'Signal Amber', hex: '#F59E0B' },
  { id: 'emerald', label: 'Emerald', hex: '#10B981' },
  { id: 'sky', label: 'Electric Sky', hex: '#38BDF8' },
  { id: 'violet', label: 'Ultraviolet', hex: '#8B5CF6' },
  { id: 'ink', label: 'Crisp White', hex: '#F8FAFC' },
];

export const LASER_TRAIL_TTL_MS = 1050;
export const MAX_OVERLAY_HISTORY = 60;

export function strokeWidthForTool(
  tool: 'pen' | 'highlighter' | 'arrow' | 'eraser',
  size: StrokeSizePreset
): number {
  if (tool === 'highlighter') {
    return size === 'sm' ? 16 : size === 'lg' ? 32 : 24;
  }
  if (tool === 'eraser') {
    return size === 'sm' ? 14 : size === 'lg' ? 28 : 20;
  }
  if (tool === 'arrow') {
    return size === 'sm' ? 2.5 : size === 'lg' ? 5.5 : 3.8;
  }
  return size === 'sm' ? 2.5 : size === 'lg' ? 6.5 : 4;
}

export function strokeAlphaForTool(tool: 'pen' | 'highlighter' | 'arrow'): number {
  return tool === 'highlighter' ? 0.34 : 0.96;
}

/**
 * Append a point to a stroke only if it moved far enough from the last point to avoid
 * redundant micro-segments while keeping fast curves smooth.
 */
export function shouldAppendStrokePoint(
  points: OverlayPoint[],
  next: OverlayPoint,
  minDistance = 2.2
): boolean {
  if (points.length === 0) return true;
  const prev = points[points.length - 1];
  const dx = next.x - prev.x;
  const dy = next.y - prev.y;
  return dx * dx + dy * dy >= minDistance * minDistance;
}

/**
 * Prune expired laser trail samples older than `ttlMs`.
 */
export function pruneLaserTrail(
  trail: LaserTrailPoint[],
  nowMs: number,
  ttlMs = LASER_TRAIL_TTL_MS
): LaserTrailPoint[] {
  const cutoff = nowMs - ttlMs;
  if (trail.length === 0 || trail[0].t >= cutoff) return trail;
  let firstAlive = 0;
  while (firstAlive < trail.length && trail[firstAlive].t < cutoff) {
    firstAlive += 1;
  }
  return firstAlive >= trail.length ? [] : trail.slice(firstAlive);
}

/**
 * Compute smooth ease-out opacity [0..1] for a laser trail sample given its age in ms.
 */
export function laserPointAlpha(ageMs: number, ttlMs = LASER_TRAIL_TTL_MS): number {
  if (ageMs <= 0) return 1;
  if (ageMs >= ttlMs) return 0;
  const remaining = 1 - ageMs / ttlMs;
  return remaining * remaining;
}

/**
 * Shortest Euclidean distance from point `p` to line segment `a` -> `b`.
 */
export function pointToSegmentDistance(
  p: OverlayPoint,
  a: OverlayPoint,
  b: OverlayPoint
): number {
  const dx = b.x - a.x;
  const dy = b.y - a.y;
  const lenSq = dx * dx + dy * dy;
  if (lenSq < 1e-6) {
    return Math.hypot(p.x - a.x, p.y - a.y);
  }
  const t = Math.max(0, Math.min(1, ((p.x - a.x) * dx + (p.y - a.y) * dy) / lenSq));
  const projX = a.x + t * dx;
  const projY = a.y + t * dy;
  return Math.hypot(p.x - projX, p.y - projY);
}

/**
 * Test whether an eraser point `(x, y)` with `eraserRadius` intersects a drawn stroke.
 */
export function doesPointHitStroke(
  point: OverlayPoint,
  stroke: PresentationStroke,
  eraserRadius: number
): boolean {
  const pts = stroke.points;
  if (pts.length === 0) return false;
  const hitRadius = eraserRadius + stroke.width * 0.5 + 3;
  if (pts.length === 1) {
    return Math.hypot(point.x - pts[0].x, point.y - pts[0].y) <= hitRadius;
  }
  if (stroke.tool === 'arrow') {
    const start = pts[0];
    const end = pts[pts.length - 1];
    return pointToSegmentDistance(point, start, end) <= hitRadius;
  }
  for (let i = 1; i < pts.length; i += 1) {
    if (pointToSegmentDistance(point, pts[i - 1], pts[i]) <= hitRadius) {
      return true;
    }
  }
  return false;
}

/**
 * Compute the 3 triangle vertices of a crisp proportional arrowhead pointing from `start` -> `end`.
 */
export function computeArrowheadTriangle(
  start: OverlayPoint,
  end: OverlayPoint,
  strokeWidth: number
): [OverlayPoint, OverlayPoint, OverlayPoint] | null {
  const dx = end.x - start.x;
  const dy = end.y - start.y;
  const len = Math.hypot(dx, dy);
  if (len < 4) return null;
  const ux = dx / len;
  const uy = dy / len;
  const px = -uy;
  const py = ux;
  const headLen = Math.min(len * 0.45, Math.max(12, strokeWidth * 3.8));
  const headHalfW = headLen * 0.56;
  const baseX = end.x - ux * headLen;
  const baseY = end.y - uy * headLen;
  return [
    { x: end.x, y: end.y },
    { x: baseX + px * headHalfW, y: baseY + py * headHalfW },
    { x: baseX - px * headHalfW, y: baseY - py * headHalfW },
  ];
}

export interface OverlayHistoryState {
  past: PresentationStroke[][];
  present: PresentationStroke[];
  future: PresentationStroke[][];
}

export function createOverlayHistory(initial: PresentationStroke[] = []): OverlayHistoryState {
  return { past: [], present: [...initial], future: [] };
}

export function commitOverlayStrokes(
  state: OverlayHistoryState,
  next: PresentationStroke[]
): OverlayHistoryState {
  const past = [...state.past, state.present];
  const boundedPast =
    past.length > MAX_OVERLAY_HISTORY ? past.slice(past.length - MAX_OVERLAY_HISTORY) : past;
  return {
    past: boundedPast,
    present: [...next],
    future: [],
  };
}

export function undoOverlayHistory(state: OverlayHistoryState): OverlayHistoryState {
  if (state.past.length === 0) return state;
  const previous = state.past[state.past.length - 1];
  return {
    past: state.past.slice(0, -1),
    present: previous,
    future: [state.present, ...state.future],
  };
}

export function redoOverlayHistory(state: OverlayHistoryState): OverlayHistoryState {
  if (state.future.length === 0) return state;
  const next = state.future[0];
  return {
    past: [...state.past, state.present],
    present: next,
    future: state.future.slice(1),
  };
}

/**
 * Clamp floating dock position inside the viewport with comfortable padding.
 */
export function clampDockPosition(
  pos: OverlayPoint,
  dockWidth: number,
  dockHeight: number,
  viewportWidth: number,
  viewportHeight: number,
  margin = 12
): OverlayPoint {
  const maxX = Math.max(margin, viewportWidth - dockWidth - margin);
  const maxY = Math.max(margin, viewportHeight - dockHeight - margin);
  return {
    x: Math.round(Math.max(margin, Math.min(maxX, pos.x))),
    y: Math.round(Math.max(margin, Math.min(maxY, pos.y))),
  };
}

/**
 * Map a single-key presentation shortcut (ignoring modifier chords) to a tool or action.
 */
export function resolvePresentationShortcut(
  key: string
): { kind: 'tool'; tool: PresentationTool } | { kind: 'clear' } | { kind: 'exit' } | null {
  const lower = (key || '').toLowerCase();
  if (lower === 'escape') return { kind: 'exit' };
  if (lower === '1' || lower === 'v') return { kind: 'tool', tool: 'passthrough' };
  if (lower === '2' || lower === 'l') return { kind: 'tool', tool: 'laser' };
  if (lower === '3' || lower === 'p') return { kind: 'tool', tool: 'pen' };
  if (lower === '4' || lower === 'h') return { kind: 'tool', tool: 'highlighter' };
  if (lower === '5' || lower === 'a') return { kind: 'tool', tool: 'arrow' };
  if (lower === '6' || lower === 'e') return { kind: 'tool', tool: 'eraser' };
  if (lower === 'c') return { kind: 'clear' };
  return null;
}
