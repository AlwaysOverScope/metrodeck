/**
 * FigJam-style Spatial Canvas Section Auto-Containment & Nested Section Parenting.
 * Pure tree/geometry logic with cycle guards and legacy fallback support.
 */

export interface SectionableNode {
  id: string;
  type: 'sticky' | 'shape' | 'text' | 'section' | 'mermaid' | 'table' | 'api_flow';
  x: number;
  y: number;
  w: number;
  h: number;
  parentId?: string | null;
}

/** True when `inner` is completely enclosed inside `outer` (with a 1px rounding tolerance). */
export function isRectFullyInside(
  inner: Pick<SectionableNode, 'x' | 'y' | 'w' | 'h'>,
  outer: Pick<SectionableNode, 'x' | 'y' | 'w' | 'h'>,
  tolerance = 1
): boolean {
  return (
    inner.x >= outer.x - tolerance &&
    inner.y >= outer.y - tolerance &&
    inner.x + inner.w <= outer.x + outer.w + tolerance &&
    inner.y + inner.h <= outer.y + outer.h + tolerance
  );
}

/** True when `inner`'s geometric center falls inside `outer`. */
export function isCenterInside(
  inner: Pick<SectionableNode, 'x' | 'y' | 'w' | 'h'>,
  outer: Pick<SectionableNode, 'x' | 'y' | 'w' | 'h'>
): boolean {
  const cx = inner.x + inner.w / 2;
  const cy = inner.y + inner.h / 2;
  return cx >= outer.x && cx <= outer.x + outer.w && cy >= outer.y && cy <= outer.y + outer.h;
}

/** Cycle-safe check: true if `candidateAncestorId` is `nodeId` or an ancestor of `nodeId`. */
export function isSectionAncestorOf(
  nodes: SectionableNode[],
  candidateAncestorId: string,
  nodeId: string
): boolean {
  if (candidateAncestorId === nodeId) return true;
  const byId = new Map(nodes.map((n) => [n.id, n]));
  const visited = new Set<string>([nodeId]);
  let cur = byId.get(nodeId)?.parentId ?? null;
  while (cur) {
    if (cur === candidateAncestorId) return true;
    if (visited.has(cur)) break;
    visited.add(cur);
    cur = byId.get(cur)?.parentId ?? null;
  }
  return false;
}

/** Nesting depth of a node via `parentId` chain (0 = top-level). Cycle-safe. */
export function getNodeNestingDepth(nodes: SectionableNode[], nodeId: string): number {
  const byId = new Map(nodes.map((n) => [n.id, n]));
  const visited = new Set<string>([nodeId]);
  let depth = 0;
  let cur = byId.get(nodeId)?.parentId ?? null;
  while (cur && byId.has(cur) && !visited.has(cur)) {
    visited.add(cur);
    depth += 1;
    cur = byId.get(cur)?.parentId ?? null;
  }
  return depth;
}

/**
 * Sort sections outermost-first (smaller depth first; tie-break larger area first)
 * so inner nested sections always render and hit-test above their enclosing parent section.
 */
export function sortSectionsForRender<T extends SectionableNode>(
  allNodes: SectionableNode[],
  sections: T[]
): T[] {
  const depthMap = new Map<string, number>();
  for (const s of sections) {
    depthMap.set(s.id, getNodeNestingDepth(allNodes, s.id));
  }
  return [...sections].sort((a, b) => {
    const da = depthMap.get(a.id) ?? 0;
    const db = depthMap.get(b.id) ?? 0;
    if (da !== db) return da - db;
    // Larger outer section paints underneath smaller inner section if depths tie
    return b.w * b.h - a.w * a.h;
  });
}

/**
 * Find the tightest (smallest-area) enclosing section for `node`, excluding `node` itself
 * and any section inside `node`'s own descendant subtree.
 * - For non-section nodes: center inside section is sufficient (FigJam drop behavior).
 * - For sections: requires full containment (strictly smaller area) so overlapping sections
 *   never accidentally swallow each other unless fully contained.
 */
export function findEnclosingSection(
  nodes: SectionableNode[],
  node: SectionableNode,
  excludeIds?: Set<string>
): SectionableNode | null {
  let best: SectionableNode | null = null;
  let bestArea = Infinity;
  const nodeArea = node.w * node.h;

  for (const candidate of nodes) {
    if (candidate.type !== 'section') continue;
    if (candidate.id === node.id) continue;
    if (excludeIds?.has(candidate.id)) continue;
    if (isSectionAncestorOf(nodes, node.id, candidate.id)) continue;

    const candArea = candidate.w * candidate.h;
    const contained =
      node.type === 'section'
        ? candArea > nodeArea && isRectFullyInside(node, candidate)
        : isCenterInside(node, candidate);

    if (contained && candArea < bestArea) {
      best = candidate;
      bestArea = candArea;
    }
  }
  return best;
}

/**
 * Preview which node IDs would be newly captured if a section with bounds `draftRect`
 * is released right now (includes non-sections AND smaller nested sections fully inside `draftRect`).
 */
export function findNodesFullyContainedByRect(
  nodes: SectionableNode[],
  draftRect: Pick<SectionableNode, 'x' | 'y' | 'w' | 'h'>,
  draftSectionId: string
): string[] {
  const draftArea = draftRect.w * draftRect.h;
  const result: string[] = [];
  for (const n of nodes) {
    if (n.id === draftSectionId) continue;
    if (n.type === 'section' && n.w * n.h >= draftArea) continue;
    if (isRectFullyInside(n, draftRect)) {
      result.push(n.id);
    }
  }
  return result;
}

/**
 * Called after drawing a new section or finishing a section resize.
 * 1. Parents the section itself to any strictly larger enclosing section.
 * 2. Parents any node (including smaller sections!) that is fully contained inside `sectionId`
 *    and doesn't already have a tighter enclosing section inside `sectionId`.
 * 3. Detaches any child whose `parentId === sectionId` that is no longer inside `sectionId`.
 */
export function reparentForSectionBounds(nodes: SectionableNode[], sectionId: string): boolean {
  const section = nodes.find((n) => n.id === sectionId && n.type === 'section');
  if (!section) return false;

  let changed = false;
  const sectionArea = section.w * section.h;

  // 1. Check if this section itself sits fully inside an even larger section
  const outer = findEnclosingSection(nodes, section);
  const nextSelfParent = outer?.id ?? null;
  if ((section.parentId ?? null) !== nextSelfParent) {
    section.parentId = nextSelfParent;
    changed = true;
  }

  // 2. Capture items (and smaller sections!) fully contained inside this section
  for (const n of nodes) {
    if (n.id === section.id) continue;
    if (isSectionAncestorOf(nodes, n.id, section.id)) continue;

    const fullyInside =
      n.type === 'section'
        ? n.w * n.h < sectionArea && isRectFullyInside(n, section)
        : isRectFullyInside(n, section);

    if (fullyInside) {
      // Keep existing parent if that parent is a tighter section ALSO inside `section`
      const currentParent = n.parentId ? nodes.find((p) => p.id === n.parentId) : null;
      const keepTighterParent =
        currentParent &&
        currentParent.type === 'section' &&
        currentParent.id !== section.id &&
        currentParent.w * currentParent.h < sectionArea &&
        isRectFullyInside(currentParent, section) &&
        (n.type === 'section'
          ? isRectFullyInside(n, currentParent)
          : isCenterInside(n, currentParent));

      if (!keepTighterParent && (n.parentId ?? null) !== section.id) {
        n.parentId = section.id;
        changed = true;
      }
    } else if (n.parentId === section.id) {
      // Child was previously parented here, check if it escaped during resize
      const stillInside = n.type === 'section' ? isRectFullyInside(n, section) : isCenterInside(n, section);
      if (!stillInside) {
        const fallback = findEnclosingSection(nodes, n, new Set([section.id]));
        n.parentId = fallback?.id ?? null;
        changed = true;
      }
    }
  }

  return changed;
}

/**
 * Called after finishing a drag of `draggedRootIds`.
 * Re-parents every dragged root node (including dragged sections!) into the tightest enclosing
 * section (or clears `parentId` when dragged outside onto blank canvas).
 */
export function reparentAfterDrag(
  nodes: SectionableNode[],
  draggedRootIds: Iterable<string>
): boolean {
  const roots = new Set(draggedRootIds);
  if (roots.size === 0) return false;

  // Exclude the whole moving subtree from being chosen as a drop target
  const movingAll = collectSectionDescendants(nodes, roots);
  let changed = false;

  for (const id of roots) {
    const node = nodes.find((n) => n.id === id);
    if (!node) continue;
    // If this node's parent was ALSO dragged, keep the internal hierarchy intact!
    if (node.parentId && movingAll.has(node.parentId)) continue;

    const target = findEnclosingSection(nodes, node, movingAll);
    const nextParent = target?.id ?? null;
    if ((node.parentId ?? null) !== nextParent) {
      node.parentId = nextParent;
      changed = true;
    }

    // If a section was dragged over unparented items, capture items now fully inside it
    if (node.type === 'section') {
      if (reparentForSectionBounds(nodes, node.id)) {
        changed = true;
      }
    }
  }

  return changed;
}

/**
 * Collect all node IDs in `rootIds` plus all recursively nested descendants
 * (via explicit `parentId`, plus legacy geometric containment for non-section nodes
 * that have no `parentId` set on older boards).
 */
export function collectSectionDescendants(
  nodes: SectionableNode[],
  rootIds: Iterable<string>
): Set<string> {
  const result = new Set<string>(rootIds);
  const queue = [...result];

  while (queue.length > 0) {
    const currentId = queue.shift()!;
    const current = nodes.find((n) => n.id === currentId);
    if (!current || current.type !== 'section') continue;

    for (const candidate of nodes) {
      if (result.has(candidate.id)) continue;
      const isDirectChild = candidate.parentId === current.id;
      const isLegacyContained =
        !candidate.parentId &&
        candidate.type !== 'section' &&
        isCenterInside(candidate, current);
      if (isDirectChild || isLegacyContained) {
        result.add(candidate.id);
        queue.push(candidate.id);
      }
    }
  }

  return result;
}

/** Count direct + nested children currently parented inside `sectionId`. */
export function countSectionChildren(nodes: SectionableNode[], sectionId: string): number {
  const all = collectSectionDescendants(nodes, [sectionId]);
  return Math.max(0, all.size - 1);
}

/**
 * When deleting nodes in `deletedIds`, detach surviving children of any deleted section
 * up to the nearest surviving ancestor section (or `null` for top-level).
 */
export function detachChildrenOfDeletedSections(
  nodes: SectionableNode[],
  deletedIds: Set<string>
): void {
  const byId = new Map(nodes.map((n) => [n.id, n]));
  for (const n of nodes) {
    if (deletedIds.has(n.id)) continue;
    if (!n.parentId || !deletedIds.has(n.parentId)) continue;
    // Walk up until we find a surviving ancestor or null
    const visited = new Set<string>([n.id]);
    let cur: string | null | undefined = n.parentId;
    while (cur && deletedIds.has(cur) && !visited.has(cur)) {
      visited.add(cur);
      cur = byId.get(cur)?.parentId ?? null;
    }
    n.parentId = cur && !deletedIds.has(cur) ? cur : null;
  }
}
