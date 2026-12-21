/**
 * Pure hierarchical multi-layered folder tree utilities shared across SpecFlow
 * and ProjectsView (notes, specs, and spatial canvas boards).
 */

export interface FolderTreeEntryLike {
  rel_path: string;
  name: string;
  kind: 'file' | 'folder';
}

export interface FolderTreeNode<T extends FolderTreeEntryLike = FolderTreeEntryLike> {
  entry: T;
  depth: number;
  parentFolder: string;
  isFolder: boolean;
  children: FolderTreeNode<T>[];
}

export function normalizeVaultRelPath(raw: string): string {
  return (raw || '').replace(/\\/g, '/').replace(/^\/+|\/+$/g, '');
}

/** Return all ancestor folder paths for a relative path, shallowest to deepest. */
export function ancestorFolderPaths(relPath: string): string[] {
  const parts = normalizeVaultRelPath(relPath).split('/').filter(Boolean);
  const out: string[] = [];
  for (let i = 0; i < parts.length - 1; i++) {
    out.push(parts.slice(0, i + 1).join('/'));
  }
  return out;
}

/** Return the immediate parent folder path (or `''` for vault root). */
export function parentFolderOf(relPath: string): string {
  const norm = normalizeVaultRelPath(relPath);
  const idx = norm.lastIndexOf('/');
  return idx >= 0 ? norm.slice(0, idx) : '';
}

/**
 * Prevent invalid drag-and-drop moves:
 * - Dropping an item into its own current parent folder (no-op)
 * - Dropping a folder into itself or into any of its own nested descendant folders
 */
export function isInvalidFolderDropTarget(
  fromPath: string,
  fromKind: 'file' | 'folder',
  targetFolder: string
): boolean {
  const src = normalizeVaultRelPath(fromPath);
  const dst = normalizeVaultRelPath(targetFolder);
  if (!src) return true;
  if (parentFolderOf(src) === dst) return true;
  if (fromKind === 'folder') {
    if (dst === src || dst.startsWith(`${src}/`)) {
      return true;
    }
  }
  return false;
}

/**
 * Remap a path-keyed map (such as SpecFlow spec metadata or collapsed folder state)
 * when either a single entry or an entire folder subtree is moved from `fromPath` to `toPath`.
 */
export function remapMovedEntryPath(
  path: string,
  fromPath: string,
  toPath: string,
  isFolder: boolean
): string {
  const p = normalizeVaultRelPath(path);
  const src = normalizeVaultRelPath(fromPath);
  const dst = normalizeVaultRelPath(toPath);
  if (!src || src === dst) return path;
  if (p === src) return dst;
  if (isFolder && p.startsWith(`${src}/`)) {
    return `${dst}${p.slice(src.length)}`;
  }
  return path;
}

export function remapMovedRecordKeys<V>(
  record: Record<string, V>,
  fromPath: string,
  toPath: string,
  isFolder: boolean
): { next: Record<string, V>; changed: boolean } {
  const next: Record<string, V> = {};
  let changed = false;
  for (const [k, v] of Object.entries(record)) {
    const mapped = remapMovedEntryPath(k, fromPath, toPath, isFolder);
    if (mapped !== k) changed = true;
    next[mapped] = v;
  }
  return { next, changed };
}

export type FolderOrderMap = Record<string, string[]>;

export type TreeDropPosition = 'before' | 'inside' | 'after' | 'root-end';

export interface TreeDropTarget {
  position: TreeDropPosition;
  /** Hovered row's `rel_path` (or `''` for `root-end`). */
  targetPath: string;
  /** Destination parent folder where the dragged item will live after drop (`''` for vault root). */
  destFolder: string;
}

/**
 * Compute whether dragging `source` over `target` at vertical ratio `yRatio` (`0..1`)
 * is a valid reorder (`before` / `after`) or folder-move (`inside`) target.
 */
export function computeTreeDropTarget(opts: {
  sourcePath: string;
  sourceKind: 'file' | 'folder';
  targetPath: string;
  targetKind: 'file' | 'folder';
  targetParentFolder: string;
  yRatio: number;
}): TreeDropTarget | null {
  const src = normalizeVaultRelPath(opts.sourcePath);
  const dst = normalizeVaultRelPath(opts.targetPath);
  const dstParent = normalizeVaultRelPath(opts.targetParentFolder);
  if (!src || !dst || src === dst) return null;

  // Never allow dropping a folder anywhere inside its own subtree
  if (opts.sourceKind === 'folder') {
    if (
      dst === src ||
      dst.startsWith(`${src}/`) ||
      dstParent === src ||
      dstParent.startsWith(`${src}/`)
    ) {
      return null;
    }
  }

  const ratio = Number.isFinite(opts.yRatio) ? Math.max(0, Math.min(1, opts.yRatio)) : 0.5;
  if (opts.targetKind === 'folder') {
    if (ratio < 0.25) {
      return { position: 'before', targetPath: dst, destFolder: dstParent };
    }
    if (ratio > 0.75) {
      return { position: 'after', targetPath: dst, destFolder: dstParent };
    }
    return { position: 'inside', targetPath: dst, destFolder: dst };
  }

  if (ratio < 0.5) {
    return { position: 'before', targetPath: dst, destFolder: dstParent };
  }
  return { position: 'after', targetPath: dst, destFolder: dstParent };
}

/**
 * Reorder a single folder's visible sibling names by placing `movedName` relative to `anchorName`
 * (or at the end for `inside` / `root-end`).
 */
export function reorderSiblingNames(
  currentOrder: readonly string[],
  movedName: string,
  position: TreeDropPosition,
  anchorName?: string | null
): string[] {
  const cleanMoved = movedName.trim();
  if (!cleanMoved) return [...currentOrder];
  const filtered = currentOrder.filter((n) => n !== cleanMoved);

  if (position === 'inside' || position === 'root-end' || !anchorName) {
    filtered.push(cleanMoved);
    return filtered;
  }

  const anchorIdx = filtered.indexOf(anchorName);
  if (anchorIdx === -1) {
    filtered.push(cleanMoved);
    return filtered;
  }
  const insertAt = position === 'before' ? anchorIdx : anchorIdx + 1;
  filtered.splice(insertAt, 0, cleanMoved);
  return filtered;
}

function compareTreeNodes<T extends FolderTreeEntryLike>(
  a: FolderTreeNode<T>,
  b: FolderTreeNode<T>,
  customOrder?: readonly string[]
): number {
  if (customOrder && customOrder.length > 0) {
    const idxA = customOrder.indexOf(a.entry.name);
    const idxB = customOrder.indexOf(b.entry.name);
    if (idxA !== -1 && idxB !== -1) return idxA - idxB;
    if (idxA !== -1) return -1;
    if (idxB !== -1) return 1;
  }
  if (a.isFolder !== b.isFolder) return a.isFolder ? -1 : 1;
  return a.entry.name.localeCompare(b.entry.name, undefined, { sensitivity: 'base' });
}

function sortTreeRecursive<T extends FolderTreeEntryLike>(
  nodes: FolderTreeNode<T>[],
  parentFolder: string,
  orderMap?: Readonly<Record<string, readonly string[]>>
) {
  const customOrder = orderMap?.[parentFolder];
  nodes.sort((a, b) => compareTreeNodes(a, b, customOrder));
  for (const n of nodes) {
    if (n.children.length > 0) {
      sortTreeRecursive(n.children, normalizeVaultRelPath(n.entry.rel_path), orderMap);
    }
  }
}

/**
 * Build a recursively sorted multi-layered folder tree from a flat vault listing.
 * Honors optional per-folder manual drag-drop ordering (`orderMap`), falling back
 * to folders-before-files (A–Z case-insensitive) for unordered siblings.
 */
export function buildNestedFolderTree<T extends FolderTreeEntryLike>(
  entries: readonly T[],
  orderMap?: Readonly<Record<string, readonly string[]>>
): FolderTreeNode<T>[] {
  const byPath = new Map<string, FolderTreeNode<T>>();
  for (const entry of entries) {
    const norm = normalizeVaultRelPath(entry.rel_path);
    if (!norm) continue;
    const parts = norm.split('/');
    byPath.set(norm, {
      entry,
      depth: parts.length - 1,
      parentFolder: parts.length > 1 ? parts.slice(0, -1).join('/') : '',
      isFolder: entry.kind === 'folder',
      children: [],
    });
  }

  const roots: FolderTreeNode<T>[] = [];
  for (const node of byPath.values()) {
    if (node.parentFolder) {
      const parent = byPath.get(node.parentFolder);
      if (parent && parent.isFolder) {
        parent.children.push(node);
        continue;
      }
    }
    roots.push(node);
  }

  sortTreeRecursive(roots, '', orderMap);
  return roots;
}

/** Flatten a nested folder tree into visible display rows respecting collapsed ancestor folders. */
export function flattenVisibleFolderTree<T extends FolderTreeEntryLike>(
  roots: readonly FolderTreeNode<T>[],
  isCollapsed: (relPath: string) => boolean
): FolderTreeNode<T>[] {
  const out: FolderTreeNode<T>[] = [];
  const walk = (nodes: readonly FolderTreeNode<T>[]) => {
    for (const node of nodes) {
      out.push(node);
      if (node.isFolder && !isCollapsed(node.entry.rel_path)) {
        walk(node.children);
      }
    }
  };
  walk(roots);
  return out;
}

/** Format a nested folder path cleanly for `<select>` dropdowns (e.g. `Product / Mobile / Auth`). */
export function formatFolderSelectLabel(folderRelPath: string): string {
  const norm = normalizeVaultRelPath(folderRelPath);
  if (!norm) return '(Root)';
  return norm.split('/').join(' / ');
}
