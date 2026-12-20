/**
 * Per-project sidebar file & folder custom ordering shared across SpecFlow
 * (`SfSidebar.vue`) and regular Notes (`ProjectsView.vue`).
 */

import {
  normalizeVaultRelPath,
  parentFolderOf,
  remapMovedEntryPath,
  reorderSiblingNames,
  type FolderOrderMap,
  type TreeDropPosition,
} from './folderTree.ts';

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

export const NOTE_TREE_ORDER_STORAGE_KEY = 'ae.notes.treeOrder.v1';
export const NOTE_TREE_ORDER_CHANGED_EVENT = 'ae-note-tree-order-changed';

const memoryByProject = new Map<string, FolderOrderMap>();

function getDefaultStorage(): StorageLike | null {
  if (typeof window === 'undefined') return null;
  try {
    return window.localStorage;
  } catch {
    return null;
  }
}

function projectKey(projectId: string | null | undefined): string {
  return (projectId ?? '').trim() || 'global';
}

function readAllProjects(storage: StorageLike | null): Record<string, FolderOrderMap> {
  if (!storage) {
    return Object.fromEntries(
      Array.from(memoryByProject.entries()).map(([k, v]) => [k, cloneOrderMap(v)])
    );
  }
  try {
    const raw = storage.getItem(NOTE_TREE_ORDER_STORAGE_KEY);
    if (!raw) return {};
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {};
    const out: Record<string, FolderOrderMap> = {};
    for (const [pid, folderMap] of Object.entries(parsed as Record<string, unknown>)) {
      if (!folderMap || typeof folderMap !== 'object' || Array.isArray(folderMap)) continue;
      const cleanMap: FolderOrderMap = {};
      for (const [folder, names] of Object.entries(folderMap as Record<string, unknown>)) {
        if (!Array.isArray(names)) continue;
        const cleanNames = names.filter((n): n is string => typeof n === 'string' && n.trim().length > 0);
        if (cleanNames.length > 0) {
          cleanMap[normalizeVaultRelPath(folder)] = cleanNames;
        }
      }
      if (Object.keys(cleanMap).length > 0) {
        out[pid] = cleanMap;
      }
    }
    return out;
  } catch {
    return Object.fromEntries(
      Array.from(memoryByProject.entries()).map(([k, v]) => [k, cloneOrderMap(v)])
    );
  }
}

function cloneOrderMap(map: FolderOrderMap): FolderOrderMap {
  const copy: FolderOrderMap = {};
  for (const [k, v] of Object.entries(map)) {
    copy[k] = [...v];
  }
  return copy;
}

function writeAllProjects(
  all: Record<string, FolderOrderMap>,
  storage: StorageLike | null,
  changedProjectId: string | null | undefined
): void {
  memoryByProject.clear();
  for (const [pid, map] of Object.entries(all)) {
    memoryByProject.set(pid, cloneOrderMap(map));
  }
  if (storage) {
    try {
      storage.setItem(NOTE_TREE_ORDER_STORAGE_KEY, JSON.stringify(all));
    } catch {
      // Ignore quota / private mode errors; memory fallback preserves session order.
    }
  }
  if (typeof window !== 'undefined' && typeof window.dispatchEvent === 'function') {
    window.dispatchEvent(
      new CustomEvent(NOTE_TREE_ORDER_CHANGED_EVENT, {
        detail: { projectId: projectKey(changedProjectId) },
      })
    );
  }
}

export function loadNoteTreeOrder(
  projectId: string | null | undefined,
  storage: StorageLike | null = getDefaultStorage()
): FolderOrderMap {
  const pid = projectKey(projectId);
  const all = readAllProjects(storage);
  if (all[pid]) return cloneOrderMap(all[pid]);
  const mem = memoryByProject.get(pid);
  return mem ? cloneOrderMap(mem) : {};
}

export function saveNoteTreeOrder(
  projectId: string | null | undefined,
  orderMap: FolderOrderMap,
  storage: StorageLike | null = getDefaultStorage()
): FolderOrderMap {
  const pid = projectKey(projectId);
  const all = readAllProjects(storage);
  const cleaned: FolderOrderMap = {};
  for (const [folder, names] of Object.entries(orderMap)) {
    const uniq = Array.from(new Set(names.filter((n) => typeof n === 'string' && n.trim().length > 0)));
    if (uniq.length > 0) {
      cleaned[normalizeVaultRelPath(folder)] = uniq;
    }
  }
  if (Object.keys(cleaned).length > 0) {
    all[pid] = cleaned;
  } else {
    delete all[pid];
  }
  writeAllProjects(all, storage, projectId);
  return cleaned;
}

export function clearNoteTreeOrder(
  projectId: string | null | undefined,
  storage: StorageLike | null = getDefaultStorage()
): void {
  saveNoteTreeOrder(projectId, {}, storage);
}

export function applyTreeDropOrder(
  projectId: string | null | undefined,
  opts: {
    currentSiblingNames: readonly string[];
    destFolder: string;
    movedName: string;
    position: TreeDropPosition;
    anchorName?: string | null;
    prevParentFolder?: string | null;
    prevName?: string | null;
  },
  storage: StorageLike | null = getDefaultStorage()
): FolderOrderMap {
  const map = loadNoteTreeOrder(projectId, storage);
  const dest = normalizeVaultRelPath(opts.destFolder);

  // If item moved out of another folder, prune its old name from the previous parent's order list
  if (opts.prevParentFolder !== undefined && opts.prevParentFolder !== null) {
    const prevParent = normalizeVaultRelPath(opts.prevParentFolder);
    const prevName = (opts.prevName || opts.movedName).trim();
    if (prevParent !== dest && map[prevParent]) {
      const pruned = map[prevParent].filter((n) => n !== prevName);
      if (pruned.length > 0) map[prevParent] = pruned;
      else delete map[prevParent];
    }
  }

  const nextOrder = reorderSiblingNames(
    opts.currentSiblingNames,
    opts.movedName,
    opts.position,
    opts.anchorName
  );
  if (nextOrder.length > 0) {
    map[dest] = nextOrder;
  }
  return saveNoteTreeOrder(projectId, map, storage);
}

export function remapNoteTreeOrderOnMove(
  projectId: string | null | undefined,
  fromPath: string,
  toPath: string,
  isFolder: boolean,
  storage: StorageLike | null = getDefaultStorage()
): boolean {
  const src = normalizeVaultRelPath(fromPath);
  const dst = normalizeVaultRelPath(toPath);
  if (!src || !dst || src === dst) return false;

  const map = loadNoteTreeOrder(projectId, storage);
  if (Object.keys(map).length === 0) return false;

  const next: FolderOrderMap = {};
  let changed = false;

  const oldParent = parentFolderOf(src);
  const newParent = parentFolderOf(dst);
  const oldName = src.split('/').pop() || src;
  const newName = dst.split('/').pop() || dst;

  for (const [folderKey, names] of Object.entries(map)) {
    const mappedFolder = isFolder
      ? normalizeVaultRelPath(remapMovedEntryPath(folderKey, src, dst, true))
      : folderKey;
    if (mappedFolder !== folderKey) changed = true;

    let nextNames = [...names];
    if (folderKey === oldParent) {
      if (oldParent === newParent) {
        nextNames = nextNames.map((n) => (n === oldName ? newName : n));
        if (oldName !== newName) changed = true;
      } else {
        const filtered = nextNames.filter((n) => n !== oldName);
        if (filtered.length !== nextNames.length) changed = true;
        nextNames = filtered;
      }
    }
    if (nextNames.length > 0) {
      next[mappedFolder] = nextNames;
    }
  }

  if (changed) {
    saveNoteTreeOrder(projectId, next, storage);
  }
  return changed;
}
