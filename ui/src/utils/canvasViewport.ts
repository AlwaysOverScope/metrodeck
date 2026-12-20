/**
 * Per-diagram Spatial Canvas viewport persistence and load resolution.
 *
 * Keeps each diagram's camera (`x`, `y`, `zoom`) persisted locally per
 * `(projectId, relPath)` so switching between diagrams, switching between
 * SpecFlow and Projects views, or reloading the app never resets or leaks
 * another diagram's viewport — without polluting undo history or server
 * note version logs on pan/zoom.
 */

export interface CanvasViewportState {
  x: number;
  y: number;
  zoom: number;
}

export interface SavedCanvasViewport extends CanvasViewportState {
  updatedAt: number;
}

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

export const CANVAS_VIEWPORT_STORAGE_KEY = 'ae.canvas.viewports.v1';
const MAX_SAVED_VIEWPORTS = 250;

const memoryFallback = new Map<string, SavedCanvasViewport>();

function getDefaultStorage(): StorageLike | null {
  if (typeof window === 'undefined') return null;
  try {
    return window.localStorage;
  } catch {
    return null;
  }
}

function normalizeRelPath(raw: string | null | undefined): string {
  if (!raw) return '';
  return raw
    .trim()
    .replace(/\\/g, '/')
    .replace(/^\/+/, '')
    .replace(/\/+/g, '/');
}

export function buildCanvasViewportKey(
  projectId: string | null | undefined,
  relPath: string | null | undefined
): string {
  const path = normalizeRelPath(relPath);
  if (!path) return '';
  const pid = (projectId ?? '').trim() || 'global';
  return `${pid}::${path}`;
}

export function normalizeCanvasViewport(
  vp: Partial<CanvasViewportState> | null | undefined
): CanvasViewportState | null {
  if (!vp || typeof vp !== 'object') return null;
  if (
    typeof vp.x !== 'number' ||
    !Number.isFinite(vp.x) ||
    typeof vp.y !== 'number' ||
    !Number.isFinite(vp.y) ||
    typeof vp.zoom !== 'number' ||
    !Number.isFinite(vp.zoom)
  ) {
    return null;
  }
  const clampedZoom = Math.max(0.2, Math.min(3, vp.zoom));
  return {
    x: Math.round(vp.x * 10) / 10,
    y: Math.round(vp.y * 10) / 10,
    zoom: Math.round(clampedZoom * 1000) / 1000,
  };
}

export function isDefaultOriginViewport(vp: CanvasViewportState): boolean {
  return (
    Math.abs(vp.x) < 0.05 &&
    Math.abs(vp.y) < 0.05 &&
    Math.abs(vp.zoom - 1) < 0.001
  );
}

function readViewportMap(storage: StorageLike | null): Record<string, SavedCanvasViewport> {
  if (!storage) {
    return Object.fromEntries(memoryFallback.entries());
  }
  try {
    const raw = storage.getItem(CANVAS_VIEWPORT_STORAGE_KEY);
    if (!raw) return {};
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {};
    const out: Record<string, SavedCanvasViewport> = {};
    for (const [k, v] of Object.entries(parsed as Record<string, unknown>)) {
      if (!v || typeof v !== 'object') continue;
      const rec = v as Partial<SavedCanvasViewport>;
      const norm = normalizeCanvasViewport(rec);
      if (!norm) continue;
      out[k] = {
        ...norm,
        updatedAt: typeof rec.updatedAt === 'number' && Number.isFinite(rec.updatedAt) ? rec.updatedAt : 0,
      };
    }
    return out;
  } catch {
    return Object.fromEntries(memoryFallback.entries());
  }
}

function writeViewportMap(
  map: Record<string, SavedCanvasViewport>,
  storage: StorageLike | null
): void {
  const entries = Object.entries(map);
  if (entries.length > MAX_SAVED_VIEWPORTS) {
    entries.sort((a, b) => b[1].updatedAt - a[1].updatedAt);
    entries.length = MAX_SAVED_VIEWPORTS;
  }
  const trimmed = Object.fromEntries(entries);
  memoryFallback.clear();
  for (const [k, v] of entries) {
    memoryFallback.set(k, v);
  }
  if (!storage) return;
  try {
    storage.setItem(CANVAS_VIEWPORT_STORAGE_KEY, JSON.stringify(trimmed));
  } catch {
    // Ignore quota / private-browsing errors; in-memory fallback still preserves the session.
  }
}

export function loadSavedCanvasViewport(
  key: string | null | undefined,
  storage: StorageLike | null = getDefaultStorage()
): SavedCanvasViewport | null {
  const trimmed = (key ?? '').trim();
  if (!trimmed) return null;
  const map = readViewportMap(storage);
  const found = map[trimmed];
  if (found) return { ...found };
  const mem = memoryFallback.get(trimmed);
  return mem ? { ...mem } : null;
}

export function saveCanvasViewport(
  key: string | null | undefined,
  vp: CanvasViewportState,
  storage: StorageLike | null = getDefaultStorage(),
  now = Date.now()
): SavedCanvasViewport | null {
  const trimmed = (key ?? '').trim();
  if (!trimmed) return null;
  const norm = normalizeCanvasViewport(vp);
  if (!norm) return null;
  const entry: SavedCanvasViewport = {
    ...norm,
    updatedAt: now,
  };
  const map = readViewportMap(storage);
  map[trimmed] = entry;
  writeViewportMap(map, storage);
  return entry;
}

export function remapSavedCanvasViewport(
  projectId: string | null | undefined,
  fromPath: string,
  toPath: string,
  isFolder: boolean,
  storage: StorageLike | null = getDefaultStorage()
): boolean {
  const normFrom = normalizeRelPath(fromPath);
  const normTo = normalizeRelPath(toPath);
  if (!normFrom || !normTo || normFrom === normTo) return false;
  const pid = (projectId ?? '').trim() || 'global';
  const prefix = `${pid}::`;
  const map = readViewportMap(storage);
  let changed = false;

  if (!isFolder) {
    const oldKey = `${prefix}${normFrom}`;
    const newKey = `${prefix}${normTo}`;
    if (map[oldKey]) {
      map[newKey] = { ...map[oldKey] };
      delete map[oldKey];
      changed = true;
    }
  } else {
    const oldPrefix = `${prefix}${normFrom}/`;
    const newPrefix = `${prefix}${normTo}/`;
    for (const [k, v] of Object.entries({ ...map })) {
      if (k.startsWith(oldPrefix)) {
        const nextKey = `${newPrefix}${k.slice(oldPrefix.length)}`;
        map[nextKey] = { ...v };
        delete map[k];
        changed = true;
      }
    }
  }

  if (changed) {
    writeViewportMap(map, storage);
  }
  return changed;
}

export type BoardViewportDecision =
  | { action: 'keep-current' }
  | { action: 'apply'; viewport: CanvasViewportState }
  | { action: 'fit-to-view' };

/**
 * Decides how a Spatial Canvas should update its camera when board JSON arrives.
 *
 * - Never yanks the camera away if the user already panned/zoomed this mount.
 * - Never yanks the camera away on live remote sync / undo / redo once initial
 *   content has loaded.
 * - On initial load (mount or first payload arriving after loading placeholder),
 *   restores the saved local viewport if present; otherwise falls back to a
 *   non-default viewport stored inside the board JSON; otherwise fits content
 *   into view once.
 */
export function resolveBoardLoadViewport(opts: {
  savedLocal: CanvasViewportState | null;
  jsonViewport: CanvasViewportState;
  hasContent: boolean;
  wasEmpty: boolean;
  hasLoadedInitialContent: boolean;
  userInteractedViewport: boolean;
}): BoardViewportDecision {
  if (opts.userInteractedViewport) {
    return { action: 'keep-current' };
  }
  if (opts.hasLoadedInitialContent && !opts.wasEmpty) {
    return { action: 'keep-current' };
  }
  if (opts.savedLocal) {
    return {
      action: 'apply',
      viewport: {
        x: opts.savedLocal.x,
        y: opts.savedLocal.y,
        zoom: opts.savedLocal.zoom,
      },
    };
  }
  if (!isDefaultOriginViewport(opts.jsonViewport)) {
    return {
      action: 'apply',
      viewport: {
        x: opts.jsonViewport.x,
        y: opts.jsonViewport.y,
        zoom: opts.jsonViewport.zoom,
      },
    };
  }
  if (opts.hasContent) {
    return { action: 'fit-to-view' };
  }
  return {
    action: 'apply',
    viewport: {
      x: opts.jsonViewport.x,
      y: opts.jsonViewport.y,
      zoom: opts.jsonViewport.zoom,
    },
  };
}
