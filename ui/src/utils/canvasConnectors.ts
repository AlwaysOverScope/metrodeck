/**
 * FigJam-style Spatial Canvas Connector Anchor Hotspots & Smooth Bezier Geometry.
 * Pure TypeScript with zero DOM/Vue dependencies for deterministic unit testing.
 */

export type AnchorSide = 'auto' | 'top' | 'right' | 'bottom' | 'left';
export type ConcreteAnchorSide = 'top' | 'right' | 'bottom' | 'left';

export interface ConnectorBox {
  id: string;
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface ConnectorEndpointLike {
  fromId: string;
  toId: string;
  fromAnchor?: AnchorSide;
  toAnchor?: AnchorSide;
  fromPoint?: { x: number; y: number } | null;
  toPoint?: { x: number; y: number } | null;
}

export interface HotspotPoint {
  nodeId: string;
  side: ConcreteAnchorSide;
  x: number;
  y: number;
  nx: number;
  ny: number;
}

export interface HotspotHit extends HotspotPoint {
  /** True when the pointer landed directly within a hotspot port's magnetic radius;
   *  false when matched via the node interior fallback. */
  exactPort: boolean;
}

export interface ResolvedConnectorGeometry {
  x1: number;
  y1: number;
  x2: number;
  y2: number;
  p0: { x: number; y: number };
  c1: { x: number; y: number };
  c2: { x: number; y: number };
  p3: { x: number; y: number };
  midX: number;
  midY: number;
  d: string;
  fromSide: ConcreteAnchorSide | null;
  toSide: ConcreteAnchorSide | null;
}

export const CONCRETE_ANCHOR_SIDES: ConcreteAnchorSide[] = ['top', 'right', 'bottom', 'left'];

export function normalizeAnchorSide(raw?: string | null): AnchorSide {
  if (raw === 'top' || raw === 'right' || raw === 'bottom' || raw === 'left' || raw === 'auto') {
    return raw;
  }
  return 'auto';
}

export function getNodeHotspot(node: ConnectorBox, side: ConcreteAnchorSide): HotspotPoint {
  switch (side) {
    case 'top':
      return { nodeId: node.id, side: 'top', x: node.x + node.w / 2, y: node.y, nx: 0, ny: -1 };
    case 'right':
      return { nodeId: node.id, side: 'right', x: node.x + node.w, y: node.y + node.h / 2, nx: 1, ny: 0 };
    case 'bottom':
      return { nodeId: node.id, side: 'bottom', x: node.x + node.w / 2, y: node.y + node.h, nx: 0, ny: 1 };
    case 'left':
      return { nodeId: node.id, side: 'left', x: node.x, y: node.y + node.h / 2, nx: -1, ny: 0 };
  }
}

export function getNodeHotspots(node: ConnectorBox): HotspotPoint[] {
  return CONCRETE_ANCHOR_SIDES.map((side) => getNodeHotspot(node, side));
}

export function pickAutoSideTowardPoint(
  node: ConnectorBox,
  targetX: number,
  targetY: number
): ConcreteAnchorSide {
  const cx = node.x + node.w / 2;
  const cy = node.y + node.h / 2;
  const dx = targetX - cx;
  const dy = targetY - cy;
  if (Math.abs(dx) >= Math.abs(dy)) {
    return dx >= 0 ? 'right' : 'left';
  }
  return dy >= 0 ? 'bottom' : 'top';
}

/**
 * Find the best magnetic hotspot near `(worldX, worldY)` across candidate nodes.
 * 1. First checks exact proximity to any node's 4 hotspot ports within `radiusWorld` (`exactPort: true`).
 * 2. If `(worldX, worldY)` lies inside a node's bounds, snaps to the side facing `sourcePoint` (if given)
 *    or that node's closest edge hotspot (`exactPort: false`).
 */
export function findNearestHotspot(
  nodes: ConnectorBox[],
  worldX: number,
  worldY: number,
  zoom = 1,
  opts?: {
    excludeNodeId?: string | null;
    screenRadiusPx?: number;
    sourcePoint?: { x: number; y: number } | null;
  }
): HotspotHit | null {
  const safeZoom = Number.isFinite(zoom) && zoom > 0.05 ? zoom : 1;
  const screenRadius = opts?.screenRadiusPx ?? 24;
  const radius = Math.max(16, Math.min(48, screenRadius / safeZoom));

  let bestPort: HotspotPoint | null = null;
  let bestDist = radius + 0.001;

  for (const node of nodes) {
    if (opts?.excludeNodeId && node.id === opts.excludeNodeId) continue;
    for (const hp of getNodeHotspots(node)) {
      const dist = Math.hypot(worldX - hp.x, worldY - hp.y);
      if (dist < bestDist) {
        bestDist = dist;
        bestPort = hp;
      }
    }
  }
  if (bestPort) return { ...bestPort, exactPort: true };

  // Fallback: if pointer is inside a node (iterate reverse so topmost painted node wins),
  // snap to the side facing sourcePoint (when dragging a line from another node) or nearest edge hotspot.
  for (let i = nodes.length - 1; i >= 0; i--) {
    const node = nodes[i];
    if (opts?.excludeNodeId && node.id === opts.excludeNodeId) continue;
    if (
      worldX >= node.x &&
      worldX <= node.x + node.w &&
      worldY >= node.y &&
      worldY <= node.y + node.h
    ) {
      if (opts?.sourcePoint) {
        const facing = pickAutoSideTowardPoint(node, opts.sourcePoint.x, opts.sourcePoint.y);
        return { ...getNodeHotspot(node, facing), exactPort: false };
      }
      let nearest: HotspotPoint | null = null;
      let nearestD = Infinity;
      for (const hp of getNodeHotspots(node)) {
        const d = Math.hypot(worldX - hp.x, worldY - hp.y);
        if (d < nearestD) {
          nearestD = d;
          nearest = hp;
        }
      }
      return nearest ? { ...nearest, exactPort: false } : null;
    }
  }

  return null;
}

/**
 * Compute smooth cubic Bezier curve & exact midpoint between two endpoints,
 * respecting explicit hotspot sides (`top`, `right`, `bottom`, `left`), `'auto'` routing,
 * and detached free world-space coordinates (`fromPoint` / `toPoint`).
 */
export function computeConnectorGeometry(
  conn: ConnectorEndpointLike,
  nodeById: (id: string) => ConnectorBox | undefined
): ResolvedConnectorGeometry | null {
  const fromNode = conn.fromId ? nodeById(conn.fromId) : undefined;
  const toNode = conn.toId ? nodeById(conn.toId) : undefined;

  const hasFromPoint = Boolean(conn.fromPoint && !fromNode);
  const hasToPoint = Boolean(conn.toPoint && !toNode);
  if (!fromNode && !hasFromPoint) return null;
  if (!toNode && !hasToPoint) return null;

  // Approximate reference centers for 'auto' side selection
  const refToX = toNode ? toNode.x + toNode.w / 2 : conn.toPoint!.x;
  const refToY = toNode ? toNode.y + toNode.h / 2 : conn.toPoint!.y;
  const refFromX = fromNode ? fromNode.x + fromNode.w / 2 : conn.fromPoint!.x;
  const refFromY = fromNode ? fromNode.y + fromNode.h / 2 : conn.fromPoint!.y;

  let x1: number;
  let y1: number;
  let nx1 = 0;
  let ny1 = 0;
  let fromSide: ConcreteAnchorSide | null = null;

  if (fromNode) {
    const explicit = normalizeAnchorSide(conn.fromAnchor);
    fromSide = explicit === 'auto' ? pickAutoSideTowardPoint(fromNode, refToX, refToY) : explicit;
    const hp = getNodeHotspot(fromNode, fromSide);
    x1 = hp.x;
    y1 = hp.y;
    nx1 = hp.nx;
    ny1 = hp.ny;
  } else {
    x1 = conn.fromPoint!.x;
    y1 = conn.fromPoint!.y;
  }

  let x2: number;
  let y2: number;
  let nx2 = 0;
  let ny2 = 0;
  let toSide: ConcreteAnchorSide | null = null;

  if (toNode) {
    const explicit = normalizeAnchorSide(conn.toAnchor);
    toSide = explicit === 'auto' ? pickAutoSideTowardPoint(toNode, x1, y1) : explicit;
    const hp = getNodeHotspot(toNode, toSide);
    x2 = hp.x;
    y2 = hp.y;
    nx2 = hp.nx;
    ny2 = hp.ny;
  } else {
    x2 = conn.toPoint!.x;
    y2 = conn.toPoint!.y;
  }

  const dist = Math.hypot(x2 - x1, y2 - y1);
  const handleLen = Math.max(36, Math.min(180, dist * 0.42));

  // If an endpoint is detached (no outward normal), aim tangent smoothly toward the other endpoint
  if (nx1 === 0 && ny1 === 0 && dist > 1) {
    nx1 = (x2 - x1) / dist;
    ny1 = (y2 - y1) / dist;
  }
  if (nx2 === 0 && ny2 === 0 && dist > 1) {
    nx2 = (x1 - x2) / dist;
    ny2 = (y1 - y2) / dist;
  }

  const c1x = x1 + nx1 * handleLen;
  const c1y = y1 + ny1 * handleLen;
  const c2x = x2 + nx2 * handleLen;
  const c2y = y2 + ny2 * handleLen;

  // Exact cubic Bezier midpoint at t = 0.5
  const midX = 0.125 * x1 + 0.375 * c1x + 0.375 * c2x + 0.125 * x2;
  const midY = 0.125 * y1 + 0.375 * c1y + 0.375 * c2y + 0.125 * y2;

  return {
    x1,
    y1,
    x2,
    y2,
    p0: { x: x1, y: y1 },
    c1: { x: c1x, y: c1y },
    c2: { x: c2x, y: c2y },
    p3: { x: x2, y: y2 },
    midX,
    midY,
    d: `M ${x1.toFixed(1)} ${y1.toFixed(1)} C ${c1x.toFixed(1)} ${c1y.toFixed(1)}, ${c2x.toFixed(1)} ${c2y.toFixed(1)}, ${x2.toFixed(1)} ${y2.toFixed(1)}`,
    fromSide,
    toSide,
  };
}
