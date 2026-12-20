/**
 * Shared cross-diagram Spatial Canvas clipboard.
 *
 * Persists copied selections (nodes, nested sections & their children, connectors,
 * and freehand strokes) across diagram switches, SpecFlow <-> Projects views,
 * standalone <-> inline canvases, and browser reloads.
 */

import { collectSectionDescendants, type SectionableNode } from './canvasSections.ts';

export interface ClipboardNodeLike extends SectionableNode {
  text?: string;
}

export interface ClipboardConnectorLike {
  id: string;
  fromId: string;
  toId: string;
  fromPoint?: { x: number; y: number } | null;
  toPoint?: { x: number; y: number } | null;
  label?: string;
}

export interface ClipboardStrokeLike {
  id: string;
  points: [number, number][];
}

export interface CanvasClipboardPayload<
  TNode extends ClipboardNodeLike = ClipboardNodeLike,
  TConnector extends ClipboardConnectorLike = ClipboardConnectorLike,
  TStroke extends ClipboardStrokeLike = ClipboardStrokeLike,
> {
  version: 1;
  sourceBoardKey: string;
  copiedAt: number;
  pasteCount: number;
  nodes: TNode[];
  connectors: TConnector[];
  strokes: TStroke[];
}

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem?(key: string): void;
}

export const CANVAS_CLIPBOARD_STORAGE_KEY = 'ae.canvas.clipboard.v1';
export const CANVAS_CLIPBOARD_CHANGED_EVENT = 'ae-canvas-clipboard-changed';

let memoryClipboard: CanvasClipboardPayload | null = null;

function getDefaultStorage(): StorageLike | null {
  if (typeof window === 'undefined') return null;
  try {
    return window.localStorage;
  } catch {
    return null;
  }
}

function cloneNode<T extends ClipboardNodeLike>(node: T): T {
  return JSON.parse(JSON.stringify(node)) as T;
}

function cloneConnector<T extends ClipboardConnectorLike>(conn: T): T {
  return JSON.parse(JSON.stringify(conn)) as T;
}

function cloneStroke<T extends ClipboardStrokeLike>(stroke: T): T {
  return {
    ...stroke,
    points: stroke.points.map(([px, py]) => [px, py] as [number, number]),
  };
}

function clonePayload<
  TNode extends ClipboardNodeLike,
  TConnector extends ClipboardConnectorLike,
  TStroke extends ClipboardStrokeLike,
>(payload: CanvasClipboardPayload<TNode, TConnector, TStroke>): CanvasClipboardPayload<TNode, TConnector, TStroke> {
  return {
    version: 1,
    sourceBoardKey: payload.sourceBoardKey,
    copiedAt: payload.copiedAt,
    pasteCount: payload.pasteCount,
    nodes: payload.nodes.map(cloneNode),
    connectors: payload.connectors.map(cloneConnector),
    strokes: payload.strokes.map(cloneStroke),
  };
}

function strokeInsideSection(stroke: ClipboardStrokeLike, sec: ClipboardNodeLike): boolean {
  if (!stroke.points.length) return false;
  let minX = Infinity;
  let minY = Infinity;
  let maxX = -Infinity;
  let maxY = -Infinity;
  for (const [px, py] of stroke.points) {
    minX = Math.min(minX, px);
    minY = Math.min(minY, py);
    maxX = Math.max(maxX, px);
    maxY = Math.max(maxY, py);
  }
  return minX >= sec.x && maxX <= sec.x + sec.w && minY >= sec.y && maxY <= sec.y + sec.h;
}

/**
 * Snapshot the active selection (expanding selected sections to include nested children,
 * internal connectors, and enclosed strokes) into a portable clipboard payload.
 */
export function buildCanvasClipboardSelection<
  TNode extends ClipboardNodeLike,
  TConnector extends ClipboardConnectorLike,
  TStroke extends ClipboardStrokeLike,
>(
  board: {
    nodes: readonly TNode[];
    connectors: readonly TConnector[];
    strokes: readonly TStroke[];
  },
  selection: {
    nodeIds: ReadonlySet<string>;
    connectorIds?: ReadonlySet<string>;
    strokeIds?: ReadonlySet<string>;
  },
  sourceBoardKey = '',
  now = Date.now()
): CanvasClipboardPayload<TNode, TConnector, TStroke> | null {
  const expandedNodeIds = collectSectionDescendants([...board.nodes], selection.nodeIds);
  const selectedConnectors = selection.connectorIds ?? new Set<string>();
  const selectedStrokes = selection.strokeIds ?? new Set<string>();

  // If a connector is explicitly selected and attached to nodes, keep attached nodes only if already selected;
  // free-point connectors can be copied on their own.
  const nodes = board.nodes.filter((n) => expandedNodeIds.has(n.id)).map(cloneNode);
  const includedNodeSet = new Set(nodes.map((n) => n.id));
  const includedSections = nodes.filter((n) => n.type === 'section');

  const connectors = board.connectors
    .filter((c) => {
      const fromIncluded = c.fromId ? includedNodeSet.has(c.fromId) : Boolean(c.fromPoint);
      const toIncluded = c.toId ? includedNodeSet.has(c.toId) : Boolean(c.toPoint);
      if (selectedConnectors.has(c.id)) {
        return fromIncluded && toIncluded;
      }
      return Boolean(c.fromId && c.toId && includedNodeSet.has(c.fromId) && includedNodeSet.has(c.toId));
    })
    .map(cloneConnector);

  const strokes = board.strokes
    .filter((s) => {
      if (selectedStrokes.has(s.id)) return true;
      return includedSections.some((sec) => strokeInsideSection(s, sec));
    })
    .map(cloneStroke);

  if (nodes.length === 0 && connectors.length === 0 && strokes.length === 0) {
    return null;
  }

  return {
    version: 1,
    sourceBoardKey: sourceBoardKey.trim(),
    copiedAt: now,
    pasteCount: 0,
    nodes,
    connectors,
    strokes,
  };
}

export function computeCanvasClipboardBounds(payload: {
  nodes: readonly ClipboardNodeLike[];
  connectors: readonly ClipboardConnectorLike[];
  strokes: readonly ClipboardStrokeLike[];
}): { minX: number; minY: number; maxX: number; maxY: number; cx: number; cy: number } | null {
  let minX = Infinity;
  let minY = Infinity;
  let maxX = -Infinity;
  let maxY = -Infinity;

  for (const n of payload.nodes) {
    minX = Math.min(minX, n.x);
    minY = Math.min(minY, n.y);
    maxX = Math.max(maxX, n.x + n.w);
    maxY = Math.max(maxY, n.y + n.h);
  }
  for (const c of payload.connectors) {
    if (c.fromPoint) {
      minX = Math.min(minX, c.fromPoint.x);
      minY = Math.min(minY, c.fromPoint.y);
      maxX = Math.max(maxX, c.fromPoint.x);
      maxY = Math.max(maxY, c.fromPoint.y);
    }
    if (c.toPoint) {
      minX = Math.min(minX, c.toPoint.x);
      minY = Math.min(minY, c.toPoint.y);
      maxX = Math.max(maxX, c.toPoint.x);
      maxY = Math.max(maxY, c.toPoint.y);
    }
  }
  for (const s of payload.strokes) {
    for (const [px, py] of s.points) {
      minX = Math.min(minX, px);
      minY = Math.min(minY, py);
      maxX = Math.max(maxX, px);
      maxY = Math.max(maxY, py);
    }
  }

  if (!Number.isFinite(minX)) return null;
  return {
    minX,
    minY,
    maxX,
    maxY,
    cx: (minX + maxX) / 2,
    cy: (minY + maxY) / 2,
  };
}

/**
 * Materialize fresh nodes, connectors, and strokes with unique IDs, remapped section parentIds,
 * remapped connector endpoints, and smart positioning (centered into viewport when pasting across
 * diagrams, or cascaded when duplicating onto the same diagram).
 */
export function materializeClipboardPaste<
  TNode extends ClipboardNodeLike,
  TConnector extends ClipboardConnectorLike,
  TStroke extends ClipboardStrokeLike,
>(
  payload: CanvasClipboardPayload<TNode, TConnector, TStroke>,
  opts: {
    targetWorld?: { x: number; y: number } | null;
    viewportCenterWorld?: { x: number; y: number } | null;
    targetBoardKey?: string;
    pasteIndex: number;
    makeId: (prefix: string) => string;
  }
): {
  nodes: TNode[];
  connectors: TConnector[];
  strokes: TStroke[];
  dx: number;
  dy: number;
} {
  const bounds = computeCanvasClipboardBounds(payload);
  const cascadeStep = Math.max(1, opts.pasteIndex);
  const targetKey = (opts.targetBoardKey ?? '').trim();
  const isDifferentBoard =
    Boolean(targetKey && payload.sourceBoardKey && targetKey !== payload.sourceBoardKey) ||
    (!payload.sourceBoardKey && Boolean(opts.viewportCenterWorld));

  let dx = 24 * cascadeStep;
  let dy = 24 * cascadeStep;

  if (opts.targetWorld && bounds) {
    dx = opts.targetWorld.x - bounds.cx;
    dy = opts.targetWorld.y - bounds.cy;
  } else if (isDifferentBoard && opts.viewportCenterWorld && bounds) {
    const repeatOffset = 24 * (cascadeStep - 1);
    dx = opts.viewportCenterWorld.x - bounds.cx + repeatOffset;
    dy = opts.viewportCenterWorld.y - bounds.cy + repeatOffset;
  }

  const idMap = new Map<string, string>();
  const newNodes: TNode[] = [];
  for (const orig of payload.nodes) {
    const cloned = cloneNode(orig);
    const nextId = opts.makeId(orig.type || 'node');
    cloned.id = nextId;
    cloned.x = Math.round(orig.x + dx);
    cloned.y = Math.round(orig.y + dy);
    delete cloned.parentId;
    idMap.set(orig.id, nextId);
    newNodes.push(cloned);
  }

  // Remap parentId only when the parent section was also part of the copied bundle
  for (let i = 0; i < payload.nodes.length; i++) {
    const origParent = payload.nodes[i].parentId;
    if (origParent && idMap.has(origParent)) {
      newNodes[i].parentId = idMap.get(origParent);
    }
  }

  const newConnectors: TConnector[] = [];
  for (const orig of payload.connectors) {
    const nextFromId = orig.fromId ? idMap.get(orig.fromId) ?? '' : '';
    const nextToId = orig.toId ? idMap.get(orig.toId) ?? '' : '';
    const hasFrom = Boolean(nextFromId || orig.fromPoint);
    const hasTo = Boolean(nextToId || orig.toPoint);
    if (!hasFrom || !hasTo) continue;

    const cloned = cloneConnector(orig);
    cloned.id = opts.makeId('conn');
    cloned.fromId = nextFromId;
    cloned.toId = nextToId;
    if (cloned.fromPoint) {
      cloned.fromPoint = {
        x: Math.round((cloned.fromPoint.x + dx) * 10) / 10,
        y: Math.round((cloned.fromPoint.y + dy) * 10) / 10,
      };
    }
    if (cloned.toPoint) {
      cloned.toPoint = {
        x: Math.round((cloned.toPoint.x + dx) * 10) / 10,
        y: Math.round((cloned.toPoint.y + dy) * 10) / 10,
      };
    }
    newConnectors.push(cloned);
  }

  const newStrokes: TStroke[] = payload.strokes.map((orig) => {
    const cloned = cloneStroke(orig);
    cloned.id = opts.makeId('stroke');
    cloned.points = orig.points.map(
      ([px, py]) => [Math.round((px + dx) * 10) / 10, Math.round((py + dy) * 10) / 10] as [number, number]
    );
    return cloned;
  });

  return {
    nodes: newNodes,
    connectors: newConnectors,
    strokes: newStrokes,
    dx,
    dy,
  };
}

function isValidClipboardPayload(raw: unknown): raw is CanvasClipboardPayload {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return false;
  const obj = raw as Partial<CanvasClipboardPayload>;
  if (obj.version !== 1) return false;
  if (!Array.isArray(obj.nodes) || !Array.isArray(obj.connectors) || !Array.isArray(obj.strokes)) {
    return false;
  }
  return obj.nodes.length > 0 || obj.connectors.length > 0 || obj.strokes.length > 0;
}

function notifyClipboardChanged() {
  if (typeof window !== 'undefined' && typeof window.dispatchEvent === 'function') {
    window.dispatchEvent(new CustomEvent(CANVAS_CLIPBOARD_CHANGED_EVENT));
  }
}

export function readCanvasClipboard<
  TNode extends ClipboardNodeLike = ClipboardNodeLike,
  TConnector extends ClipboardConnectorLike = ClipboardConnectorLike,
  TStroke extends ClipboardStrokeLike = ClipboardStrokeLike,
>(storage: StorageLike | null = getDefaultStorage()): CanvasClipboardPayload<TNode, TConnector, TStroke> | null {
  if (storage) {
    try {
      const raw = storage.getItem(CANVAS_CLIPBOARD_STORAGE_KEY);
      if (raw) {
        const parsed = JSON.parse(raw) as unknown;
        if (isValidClipboardPayload(parsed)) {
          memoryClipboard = clonePayload(parsed);
          return clonePayload(parsed) as CanvasClipboardPayload<TNode, TConnector, TStroke>;
        }
      }
    } catch {
      // fall through to memory clipboard
    }
  }
  return memoryClipboard
    ? (clonePayload(memoryClipboard) as CanvasClipboardPayload<TNode, TConnector, TStroke>)
    : null;
}

export function writeCanvasClipboard<
  TNode extends ClipboardNodeLike = ClipboardNodeLike,
  TConnector extends ClipboardConnectorLike = ClipboardConnectorLike,
  TStroke extends ClipboardStrokeLike = ClipboardStrokeLike,
>(
  payload: CanvasClipboardPayload<TNode, TConnector, TStroke>,
  storage: StorageLike | null = getDefaultStorage()
): void {
  const cloned = clonePayload(payload);
  memoryClipboard = cloned;
  if (storage) {
    try {
      storage.setItem(CANVAS_CLIPBOARD_STORAGE_KEY, JSON.stringify(cloned));
    } catch {
      // Ignore quota / private browsing errors; memory clipboard still works in-session
    }
  }
  notifyClipboardChanged();
}

export function bumpCanvasClipboardPasteCount(
  storage: StorageLike | null = getDefaultStorage()
): number {
  const current = readCanvasClipboard(storage);
  if (!current) return 1;
  current.pasteCount = (Number.isFinite(current.pasteCount) ? current.pasteCount : 0) + 1;
  writeCanvasClipboard(current, storage);
  return current.pasteCount;
}

export function clearCanvasClipboard(storage: StorageLike | null = getDefaultStorage()): void {
  memoryClipboard = null;
  if (storage) {
    try {
      if (storage.removeItem) storage.removeItem(CANVAS_CLIPBOARD_STORAGE_KEY);
      else storage.setItem(CANVAS_CLIPBOARD_STORAGE_KEY, '');
    } catch {
      // ignore
    }
  }
  notifyClipboardChanged();
}
