/**
 * Pure 3-way per-object merge & collaborator color palette for FigJam-style live Canvas collab
 * (`.board.json` boards and inline canvases inside Markdown notes).
 *
 * Design invariants:
 * - Viewport (pan/zoom) is strictly local: a collaborator moving their camera never moves yours.
 * - Nodes, connectors, and freehand strokes merge independently by `id` against the last-synced
 *   `base` snapshot so two devices or teammates can move, edit, add, or delete different objects
 *   simultaneously without clobbering each other.
 * - For concurrent edits to the same node, non-overlapping fields (e.g. position vs color vs text)
 *   are merged field-by-field; actively dragged/edited local nodes (`protectedNodeIds`) are never
 *   overwritten mid-gesture.
 */

export interface CanvasViewportLike {
  x: number;
  y: number;
  zoom: number;
}

export interface CanvasNodeLike {
  id: string;
  type: 'sticky' | 'shape' | 'text' | 'section' | 'mermaid' | 'table' | 'api_flow';
  x: number;
  y: number;
  w: number;
  h: number;
  text: string;
  color: string;
  shape?: string;
  parentId?: string | null;
}

export interface CanvasConnectorLike {
  id: string;
  fromId: string;
  toId: string;
  fromAnchor?: string;
  toAnchor?: string;
  fromPoint?: { x: number; y: number } | null;
  toPoint?: { x: number; y: number } | null;
  label?: string;
  color?: string;
  direction?: string;
}

export interface CanvasStrokeLike {
  id: string;
  color: string;
  width: number;
  points: Array<[number, number]>;
}

export interface CanvasBoardLike {
  version: number;
  viewport: CanvasViewportLike;
  nodes: CanvasNodeLike[];
  connectors: CanvasConnectorLike[];
  strokes: CanvasStrokeLike[];
}

export interface CollabPeerColor {
  id: string;
  stroke: string;
  bg: string;
  pillBg: string;
  pillText: string;
  halo: string;
}

const COLLAB_PALETTE: CollabPeerColor[] = [
  {
    id: 'cyan',
    stroke: '#06B6D4',
    bg: 'rgba(6, 182, 212, 0.14)',
    pillBg: '#0891B2',
    pillText: '#FFFFFF',
    halo: 'rgba(6, 182, 212, 0.35)',
  },
  {
    id: 'violet',
    stroke: '#8B5CF6',
    bg: 'rgba(139, 92, 246, 0.14)',
    pillBg: '#7C3AED',
    pillText: '#FFFFFF',
    halo: 'rgba(139, 92, 246, 0.35)',
  },
  {
    id: 'emerald',
    stroke: '#10B981',
    bg: 'rgba(16, 185, 129, 0.14)',
    pillBg: '#059669',
    pillText: '#FFFFFF',
    halo: 'rgba(16, 185, 129, 0.35)',
  },
  {
    id: 'amber',
    stroke: '#F59E0B',
    bg: 'rgba(245, 158, 11, 0.16)',
    pillBg: '#D97706',
    pillText: '#FFFFFF',
    halo: 'rgba(245, 158, 11, 0.38)',
  },
  {
    id: 'rose',
    stroke: '#F43F5E',
    bg: 'rgba(244, 63, 94, 0.14)',
    pillBg: '#E11D48',
    pillText: '#FFFFFF',
    halo: 'rgba(244, 63, 94, 0.35)',
  },
  {
    id: 'sky',
    stroke: '#0EA5E9',
    bg: 'rgba(14, 165, 233, 0.14)',
    pillBg: '#0284C7',
    pillText: '#FFFFFF',
    halo: 'rgba(14, 165, 233, 0.35)',
  },
];

/**
 * Deterministic, stable Obsidian Glass / Porcelain Crisp accent color for each collaborator peer.
 */
export function getCollabColorForPeer(seed: string): CollabPeerColor {
  const clean = (seed || 'peer').trim();
  let hash = 2166136261;
  for (let i = 0; i < clean.length; i += 1) {
    hash ^= clean.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  const idx = Math.abs(hash) % COLLAB_PALETTE.length;
  return COLLAB_PALETTE[idx] ?? COLLAB_PALETTE[0];
}

function stableJsonEq(a: unknown, b: unknown): boolean {
  return JSON.stringify(a) === JSON.stringify(b);
}

function mergeNodeFields(
  base: CanvasNodeLike,
  local: CanvasNodeLike,
  remote: CanvasNodeLike,
  preferLocalOnConflict: boolean
): CanvasNodeLike {
  const pick = <K extends keyof CanvasNodeLike>(key: K): CanvasNodeLike[K] => {
    const lv = local[key];
    const rv = remote[key];
    const bv = base[key];
    if (lv === rv) return lv;
    const localChanged = lv !== bv;
    const remoteChanged = rv !== bv;
    if (remoteChanged && !localChanged) return rv;
    if (localChanged && !remoteChanged) return lv;
    return preferLocalOnConflict ? lv : rv;
  };
  return {
    id: local.id,
    type: pick('type'),
    x: pick('x'),
    y: pick('y'),
    w: pick('w'),
    h: pick('h'),
    text: pick('text'),
    color: pick('color'),
    shape: pick('shape'),
    parentId: pick('parentId'),
  };
}

function mergeCollectionById<T extends { id: string }>(opts: {
  baseList: ReadonlyArray<T> | null | undefined;
  localList: ReadonlyArray<T>;
  remoteList: ReadonlyArray<T>;
  protectedIds?: ReadonlySet<string>;
  preferLocalOnConflict: boolean;
  mergeConflict?: (base: T, local: T, remote: T, preferLocal: boolean) => T;
}): T[] {
  const baseMap = new Map<string, T>();
  for (const item of opts.baseList ?? []) {
    if (item?.id) baseMap.set(item.id, item);
  }
  const localMap = new Map<string, T>();
  for (const item of opts.localList) {
    if (item?.id) localMap.set(item.id, item);
  }
  const remoteMap = new Map<string, T>();
  for (const item of opts.remoteList) {
    if (item?.id) remoteMap.set(item.id, item);
  }

  const orderedIds: string[] = [];
  const seen = new Set<string>();
  for (const item of opts.localList) {
    if (item?.id && !seen.has(item.id)) {
      seen.add(item.id);
      orderedIds.push(item.id);
    }
  }
  for (const item of opts.remoteList) {
    if (item?.id && !seen.has(item.id)) {
      seen.add(item.id);
      orderedIds.push(item.id);
    }
  }

  const out: T[] = [];
  for (const id of orderedIds) {
    const baseItem = baseMap.get(id);
    const localItem = localMap.get(id);
    const remoteItem = remoteMap.get(id);
    const isProtected = Boolean(opts.protectedIds?.has(id));

    if (isProtected && localItem) {
      out.push(localItem);
      continue;
    }

    if (localItem && remoteItem) {
      if (stableJsonEq(localItem, remoteItem)) {
        out.push(localItem);
      } else if (baseItem) {
        const localChanged = !stableJsonEq(localItem, baseItem);
        const remoteChanged = !stableJsonEq(remoteItem, baseItem);
        if (remoteChanged && !localChanged) {
          out.push(remoteItem);
        } else if (localChanged && !remoteChanged) {
          out.push(localItem);
        } else if (opts.mergeConflict) {
          out.push(opts.mergeConflict(baseItem, localItem, remoteItem, opts.preferLocalOnConflict));
        } else {
          out.push(opts.preferLocalOnConflict ? localItem : remoteItem);
        }
      } else {
        out.push(opts.preferLocalOnConflict ? localItem : remoteItem);
      }
      continue;
    }

    if (localItem && !remoteItem) {
      // Remote deleted an item that we did not modify -> propagate deletion
      if (baseItem && stableJsonEq(localItem, baseItem)) {
        continue;
      }
      out.push(localItem);
      continue;
    }

    if (!localItem && remoteItem) {
      // Local deleted an item that existed in base -> keep deleted unless remote modified it
      if (baseItem && stableJsonEq(remoteItem, baseItem)) {
        continue;
      }
      out.push(remoteItem);
    }
  }
  return out;
}

/**
 * Performs a 3-way per-object merge of `local` and `remote` canvas states against `base`,
 * always keeping `local.viewport` untouched.
 */
export function mergeCanvasBoardStates(opts: {
  base?: CanvasBoardLike | null;
  local: CanvasBoardLike;
  remote: CanvasBoardLike;
  protectedNodeIds?: ReadonlySet<string>;
  preferLocalOnConflict?: boolean;
}): { merged: CanvasBoardLike; changed: boolean } {
  const preferLocal = opts.preferLocalOnConflict ?? false;
  const mergedNodes = mergeCollectionById({
    baseList: opts.base?.nodes,
    localList: opts.local.nodes,
    remoteList: opts.remote.nodes,
    protectedIds: opts.protectedNodeIds,
    preferLocalOnConflict: preferLocal,
    mergeConflict: mergeNodeFields,
  });

  const validNodeIds = new Set(mergedNodes.map((n) => n.id));
  const mergedConnectors = mergeCollectionById({
    baseList: opts.base?.connectors,
    localList: opts.local.connectors,
    remoteList: opts.remote.connectors,
    preferLocalOnConflict: preferLocal,
  }).filter((c) => {
    const fromOk = c.fromId ? validNodeIds.has(c.fromId) : Boolean(c.fromPoint);
    const toOk = c.toId ? validNodeIds.has(c.toId) : Boolean(c.toPoint);
    return fromOk && toOk;
  });

  const mergedStrokes = mergeCollectionById({
    baseList: opts.base?.strokes,
    localList: opts.local.strokes,
    remoteList: opts.remote.strokes,
    preferLocalOnConflict: preferLocal,
  });

  const merged: CanvasBoardLike = {
    version: Math.max(opts.local.version || 1, opts.remote.version || 1),
    viewport: { ...opts.local.viewport },
    nodes: mergedNodes,
    connectors: mergedConnectors,
    strokes: mergedStrokes,
  };

  const changed =
    !stableJsonEq(merged.nodes, opts.local.nodes) ||
    !stableJsonEq(merged.connectors, opts.local.connectors) ||
    !stableJsonEq(merged.strokes, opts.local.strokes);

  return { merged, changed };
}

function tryParseCanvasBoard(raw: string | null | undefined): CanvasBoardLike | null {
  if (!raw || !raw.trim()) return null;
  try {
    const parsed = JSON.parse(raw) as Partial<CanvasBoardLike>;
    if (!parsed || typeof parsed !== 'object') return null;
    const vp = parsed.viewport;
    return {
      version: typeof parsed.version === 'number' && Number.isFinite(parsed.version) ? parsed.version : 1,
      viewport: {
        x: typeof vp?.x === 'number' && Number.isFinite(vp.x) ? vp.x : 0,
        y: typeof vp?.y === 'number' && Number.isFinite(vp.y) ? vp.y : 0,
        zoom:
          typeof vp?.zoom === 'number' && Number.isFinite(vp.zoom)
            ? Math.max(0.2, Math.min(3, vp.zoom))
            : 1,
      },
      nodes: Array.isArray(parsed.nodes) ? parsed.nodes : [],
      connectors: Array.isArray(parsed.connectors) ? parsed.connectors : [],
      strokes: Array.isArray(parsed.strokes) ? parsed.strokes : [],
    };
  } catch {
    return null;
  }
}

/**
 * Convenience JSON wrapper around `mergeCanvasBoardStates` for `.board.json` and inline canvases.
 */
export function mergeCanvasBoardJson(opts: {
  baseJson?: string | null;
  localJson: string;
  remoteJson: string;
  protectedNodeIds?: ReadonlySet<string>;
  preferLocalOnConflict?: boolean;
  pretty?: boolean;
}): { mergedJson: string; changed: boolean } | null {
  const local = tryParseCanvasBoard(opts.localJson);
  const remote = tryParseCanvasBoard(opts.remoteJson);
  if (!remote) return null;
  if (!local) {
    return { mergedJson: opts.remoteJson, changed: true };
  }
  const base = tryParseCanvasBoard(opts.baseJson);
  const { merged, changed } = mergeCanvasBoardStates({
    base,
    local,
    remote,
    protectedNodeIds: opts.protectedNodeIds,
    preferLocalOnConflict: opts.preferLocalOnConflict,
  });
  const mergedJson = opts.pretty ? JSON.stringify(merged, null, 2) : JSON.stringify(merged);
  return { mergedJson, changed };
}
