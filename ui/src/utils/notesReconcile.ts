/**
 * Pure reconciliation helpers for:
 *  1. Offline transcript snapshot trimming & no-shrink merging (subway-tunnel history preservation)
 *  2. 3-way Markdown / `.context` text merging on `409 Conflict` or offline reconnect
 *  3. Structural `.board.json` Canvas merging (nodes, connectors, strokes by ID)
 *  4. Client-side `SpecFlowState` set-union merging on `409 Conflict`
 */

import type { SpecFlowCommentCard, SpecFlowDomainMemory, SpecFlowState } from '../types/specflow.ts';

export interface TranscriptSnapshotShape {
  source: string | null;
  messages: unknown[];
  fingerprint: string;
  updatedAt?: number;
  totalCount?: number;
  startIndex?: number;
  hasMore?: boolean;
}

function getMessageId(msg: unknown): string | null {
  if (!msg || typeof msg !== 'object') return null;
  const id = (msg as { id?: unknown }).id;
  return typeof id === 'string' && id.length > 0 ? id : null;
}

function getMessageRoleAndText(msg: unknown): { id: string; role: string; text: string } | null {
  if (!msg || typeof msg !== 'object') return null;
  const rec = msg as { id?: unknown; role?: unknown; text?: unknown };
  const id = typeof rec.id === 'string' ? rec.id : '';
  const role = typeof rec.role === 'string' ? rec.role : '';
  const text = typeof rec.text === 'string' ? rec.text : '';
  if (!role) return null;
  return { id, role, text };
}

function isSyntheticOverlayMessage(msg: unknown): boolean {
  if (!msg || typeof msg !== 'object') return false;
  const rec = msg as { id?: unknown; queued?: unknown };
  if (rec.queued === true) return true;
  return typeof rec.id === 'string' && rec.id.startsWith('pending-ev-');
}

function stripPersistenceSeamOverlap(prefix: readonly unknown[], tail: readonly unknown[]): unknown[] {
  let out = prefix.slice();
  if (out.length === 0 || tail.length === 0) return out;

  const maxK = Math.min(6, out.length, tail.length);
  for (let k = maxK; k >= 1; k -= 1) {
    let allMatch = true;
    for (let j = 0; j < k; j += 1) {
      const a = getMessageRoleAndText(out[out.length - k + j]);
      const b = getMessageRoleAndText(tail[j]);
      if (!a || !b) {
        allMatch = false;
        break;
      }
      const aText = a.text.trim();
      const bText = b.text.trim();
      if (a.role !== b.role || !aText || aText !== bText) {
        allMatch = false;
        break;
      }
    }
    if (allMatch) {
      out = out.slice(0, out.length - k);
      break;
    }
  }

  if (out.length === 0) return out;

  const isLiveAcp = (msg: unknown) => {
    const id = getMessageId(msg);
    return Boolean(id && (id.startsWith('acp-u-') || id.startsWith('acp-a-')));
  };
  let runStart = out.length;
  const minRunStart = Math.max(0, out.length - 8);
  while (runStart > minRunStart && isLiveAcp(out[runStart - 1])) {
    runStart -= 1;
  }
  if (runStart < out.length) {
    const tailHead = tail
      .slice(0, 12)
      .map((m) => getMessageRoleAndText(m))
      .filter((x): x is { id: string; role: string; text: string } => Boolean(x));
    let cutAt = -1;
    for (let idx = runStart; idx < out.length; idx += 1) {
      const cand = getMessageRoleAndText(out[idx]);
      if (!cand) continue;
      const candText = cand.text.trim();
      if (!candText) continue;
      const matched = tailHead.some((t) => {
        if (t.role !== cand.role) return false;
        const tText = t.text.trim();
        if (!tText) return false;
        if (candText === tText) return true;
        if (cand.role === 'assistant' && Math.min(candText.length, tText.length) >= 12) {
          return candText.includes(tText) || tText.includes(candText);
        }
        return false;
      });
      if (matched) {
        cutAt = idx;
        break;
      }
    }
    if (cutAt !== -1) {
      out = out.slice(0, cutAt);
    }
  }

  return out;
}

/**
 * Safely trims a transcript snapshot to at most `maxMessages` (keeping the newest tail)
 * while stripping synthetic `pending-ev-*` / `queued: true` overlays and adjusting
 * `startIndex` and `hasMore` so pagination metadata is NEVER corrupted.
 */
export function trimTranscriptSnapshotForPersistence<T extends TranscriptSnapshotShape>(
  snap: T,
  maxMessages = 300
): T {
  const rawMsgs = Array.isArray(snap.messages)
    ? snap.messages.filter((m) => !isSyntheticOverlayMessage(m))
    : [];
  const cap = Math.max(1, Math.floor(maxMessages));
  const dropped = Math.max(0, rawMsgs.length - cap);
  const trimmedMsgs = dropped > 0 ? rawMsgs.slice(-cap) : rawMsgs.slice();
  const baseStart =
    typeof snap.startIndex === 'number' && Number.isFinite(snap.startIndex) && snap.startIndex >= 0
      ? Math.floor(snap.startIndex)
      : 0;
  const nextStart = baseStart + dropped;
  const minTotal = nextStart + trimmedMsgs.length;
  const nextTotal =
    typeof snap.totalCount === 'number' && Number.isFinite(snap.totalCount)
      ? Math.max(Math.floor(snap.totalCount), minTotal)
      : minTotal;
  const nextHasMore = Boolean(snap.hasMore) || dropped > 0 || nextStart > 0;

  return {
    ...snap,
    messages: trimmedMsgs,
    startIndex: nextStart,
    totalCount: nextTotal,
    hasMore: nextHasMore,
  };
}

/**
 * Merges an incoming transcript snapshot with an existing persisted snapshot so that
 * smaller tail prefetches (`limit=10` or boot `limit=45`) NEVER overwrite and discard
 * richer cached history that the user already paged up to read offline.
 */
export function mergeTranscriptSnapshotForPersistence<T extends TranscriptSnapshotShape>(
  existing: T | null | undefined,
  incoming: T,
  maxMessages = 300
): T {
  const normIncoming = trimTranscriptSnapshotForPersistence(incoming, maxMessages);
  if (!existing || !Array.isArray(existing.messages) || existing.messages.length === 0) {
    return normIncoming;
  }
  const normExisting = trimTranscriptSnapshotForPersistence(existing, maxMessages);
  if (normExisting.messages.length === 0) {
    return normIncoming;
  }
  if (normIncoming.messages.length === 0) {
    return {
      ...normExisting,
      updatedAt: normIncoming.updatedAt ?? normExisting.updatedAt,
    };
  }

  const prevStart = normExisting.startIndex ?? 0;
  const incStart = normIncoming.startIndex ?? 0;
  const prevEnd = prevStart + normExisting.messages.length;

  // Case 1: Incoming explicitly starts AFTER existing (classic tail refresh / boot limit=45 / prefetch limit=10)
  if (incStart > prevStart) {
    let rawPrefix: unknown[] | null = null;
    if (incStart <= prevEnd) {
      // Contiguous/overlapping range: preserve `[prevStart .. incStart)`.
      const keepPrefixCount = Math.min(normExisting.messages.length, incStart - prevStart);
      rawPrefix = normExisting.messages.slice(0, keepPrefixCount);
    } else {
      // Disjoint range: only stitch when there is a shared message ID anchor; otherwise replace
      // cleanly with `normIncoming` so a gap never corrupts `startIndex`.
      const firstIncId = getMessageId(normIncoming.messages[0]);
      if (firstIncId) {
        const overlapIdx = normExisting.messages.findIndex((m) => getMessageId(m) === firstIncId);
        if (overlapIdx > 0) {
          rawPrefix = normExisting.messages.slice(0, overlapIdx);
        }
      }
    }

    if (!rawPrefix) {
      return normIncoming;
    }

    const incIds = new Set(
      normIncoming.messages.map((m) => getMessageId(m)).filter((id): id is string => Boolean(id))
    );
    const dedupPrefix = stripPersistenceSeamOverlap(
      rawPrefix.filter((m) => {
        const id = getMessageId(m);
        return !id || !incIds.has(id);
      }),
      normIncoming.messages
    );
    if (dedupPrefix.length === 0) {
      return normIncoming;
    }
    const firstKeptIdx = normExisting.messages.indexOf(dedupPrefix[0]);
    const mergedStart = Math.max(0, prevStart + (firstKeptIdx >= 0 ? firstKeptIdx : 0));
    const mergedMsgs = [...dedupPrefix, ...normIncoming.messages];
    return trimTranscriptSnapshotForPersistence(
      {
        ...normIncoming,
        messages: mergedMsgs,
        startIndex: mergedStart,
        totalCount: Math.max(normIncoming.totalCount ?? 0, mergedStart + mergedMsgs.length),
        hasMore: Boolean(normExisting.hasMore) || mergedStart > 0,
      },
      maxMessages
    );
  }

  // Case 2: Incoming has fewer messages than existing AND no server startIndex metadata (e.g. legacy daemon or limit=10 prefetch)
  // Check if incoming's first message appears inside existing; if so, stitch prefix + incoming tail!
  if (normIncoming.messages.length < normExisting.messages.length) {
    const firstIncId = getMessageId(normIncoming.messages[0]);
    if (firstIncId) {
      const overlapIdx = normExisting.messages.findIndex((m) => getMessageId(m) === firstIncId);
      if (overlapIdx > 0) {
        const mergedMsgs = [...normExisting.messages.slice(0, overlapIdx), ...normIncoming.messages];
        return trimTranscriptSnapshotForPersistence(
          {
            ...normIncoming,
            messages: mergedMsgs,
            startIndex: prevStart,
            totalCount: Math.max(normIncoming.totalCount ?? 0, prevStart + mergedMsgs.length),
            hasMore: Boolean(normExisting.hasMore) || prevStart > 0,
          },
          maxMessages
        );
      }
    }
    // If incoming is a strict smaller window with totalCount <= existing.totalCount and matching source,
    // refuse to shrink existing when existing ends with the same last message ID.
    const lastPrevId = getMessageId(normExisting.messages[normExisting.messages.length - 1]);
    const lastIncId = getMessageId(normIncoming.messages[normIncoming.messages.length - 1]);
    if (lastPrevId && lastIncId && lastPrevId === lastIncId) {
      return {
        ...normExisting,
        updatedAt: normIncoming.updatedAt ?? normExisting.updatedAt,
      };
    }
  }

  return normIncoming;
}

export interface ThreeWayMergeResult {
  merged: string;
  hasConflict: boolean;
  conflictCount: number;
}

/**
 * Deterministic line-level 3-way merge for Markdown specs and `.context` files.
 * Auto-merges non-overlapping edits cleanly; wraps truly overlapping divergent regions
 * in standard conflict markers without dropping either author's text.
 */
export function threeWayMergeText(
  base: string,
  local: string,
  remote: string,
  remoteLabel = 'Server'
): ThreeWayMergeResult {
  const norm = (s: string) => s.replace(/\r\n/g, '\n');
  const b = norm(base);
  const l = norm(local);
  const r = norm(remote);

  if (l === r) return { merged: l, hasConflict: false, conflictCount: 0 };
  if (l === b) return { merged: r, hasConflict: false, conflictCount: 0 };
  if (r === b) return { merged: l, hasConflict: false, conflictCount: 0 };

  const bLines = b.length ? b.split('\n') : [];
  const lLines = l.length ? l.split('\n') : [];
  const rLines = r.length ? r.split('\n') : [];

  // Trim shared unchanged prefix and suffix lines first
  let prefix = 0;
  while (
    prefix < bLines.length &&
    prefix < lLines.length &&
    prefix < rLines.length &&
    bLines[prefix] === lLines[prefix] &&
    bLines[prefix] === rLines[prefix]
  ) {
    prefix += 1;
  }

  let bEnd = bLines.length;
  let lEnd = lLines.length;
  let rEnd = rLines.length;
  while (
    bEnd > prefix &&
    lEnd > prefix &&
    rEnd > prefix &&
    bLines[bEnd - 1] === lLines[lEnd - 1] &&
    bLines[bEnd - 1] === rLines[rEnd - 1]
  ) {
    bEnd -= 1;
    lEnd -= 1;
    rEnd -= 1;
  }

  const bMid = bLines.slice(prefix, bEnd);
  const lMid = lLines.slice(prefix, lEnd);
  const rMid = rLines.slice(prefix, rEnd);

  const head = bLines.slice(0, prefix);
  const tail = bLines.slice(bEnd);

  // Check for clean disjoint front/back edits against base
  // If local only edited the front of bMid and remote only edited the end (or vice versa):
  const findDisjointSplit = (
    firstMid: string[],
    secondMid: string[]
  ): string[] | null => {
    // Check if `firstMid` preserves a suffix of `bMid` and `secondMid` preserves the matching prefix of `bMid`
    for (let split = 1; split < bMid.length; split++) {
      const bHead = bMid.slice(0, split);
      const bTail = bMid.slice(split);
      const firstEndsWithTail =
        firstMid.length >= bTail.length &&
        bTail.every((line, idx) => firstMid[firstMid.length - bTail.length + idx] === line);
      const secondStartsWithHead =
        secondMid.length >= bHead.length &&
        bHead.every((line, idx) => secondMid[idx] === line);
      if (firstEndsWithTail && secondStartsWithHead) {
        const firstChanged = firstMid.slice(0, firstMid.length - bTail.length);
        const secondChanged = secondMid.slice(bHead.length);
        return [...firstChanged, ...secondChanged];
      }
    }
    return null;
  };

  const disjointLR = findDisjointSplit(lMid, rMid);
  if (disjointLR) {
    return {
      merged: [...head, ...disjointLR, ...tail].join('\n'),
      hasConflict: false,
      conflictCount: 0,
    };
  }
  const disjointRL = findDisjointSplit(rMid, lMid);
  if (disjointRL) {
    return {
      merged: [...head, ...disjointRL, ...tail].join('\n'),
      hasConflict: false,
      conflictCount: 0,
    };
  }

  // Pure append on both sides (common when both user & agent add checklist items or notes at bottom)
  if (bMid.length === 0) {
    return {
      merged: [...head, ...rMid, ...lMid, ...tail].join('\n'),
      hasConflict: false,
      conflictCount: 0,
    };
  }

  // True overlapping edit: preserve both versions cleanly with standard conflict markers
  const conflictBlock = [
    '<<<<<<< Your edits',
    ...lMid,
    '=======',
    ...rMid,
    `>>>>>>> ${remoteLabel}`,
  ];
  return {
    merged: [...head, ...conflictBlock, ...tail].join('\n'),
    hasConflict: true,
    conflictCount: 1,
  };
}

interface BoardRecordLike {
  id: string;
  [k: string]: unknown;
}

interface BoardDocumentLike {
  version?: number;
  viewport?: Record<string, unknown>;
  nodes?: BoardRecordLike[];
  connectors?: BoardRecordLike[];
  strokes?: BoardRecordLike[];
  [k: string]: unknown;
}

function stableStringify(value: unknown): string {
  if (value === null || typeof value !== 'object') {
    return JSON.stringify(value);
  }
  if (Array.isArray(value)) {
    return `[${value.map((item) => stableStringify(item)).join(',')}]`;
  }
  const obj = value as Record<string, unknown>;
  const keys = Object.keys(obj)
    .filter((k) => obj[k] !== undefined)
    .sort();
  return `{${keys.map((k) => `${JSON.stringify(k)}:${stableStringify(obj[k])}`).join(',')}}`;
}

function mergeByIdWithBase(
  baseList: BoardRecordLike[],
  localList: BoardRecordLike[],
  remoteList: BoardRecordLike[]
): BoardRecordLike[] {
  const baseById = new Map(baseList.map((item) => [item.id, stableStringify(item)]));
  const localById = new Map(localList.map((item) => [item.id, item]));
  const remoteById = new Map(remoteList.map((item) => [item.id, item]));

  const orderedIds: string[] = [];
  const seen = new Set<string>();
  for (const list of [remoteList, localList]) {
    for (const item of list) {
      if (item?.id && !seen.has(item.id)) {
        seen.add(item.id);
        orderedIds.push(item.id);
      }
    }
  }

  const out: BoardRecordLike[] = [];
  for (const id of orderedIds) {
    const baseStr = baseById.get(id);
    const localItem = localById.get(id);
    const remoteItem = remoteById.get(id);

    if (localItem && remoteItem) {
      const localStr = stableStringify(localItem);
      const remoteStr = stableStringify(remoteItem);
      if (localStr === remoteStr) {
        out.push(localItem);
      } else if (baseStr && localStr === baseStr) {
        out.push(remoteItem);
      } else if (baseStr && remoteStr === baseStr) {
        out.push(localItem);
      } else {
        // Both modified same node: shallow-merge properties preferring local text/position edits
        out.push({ ...remoteItem, ...localItem });
      }
    } else if (localItem && !remoteItem) {
      // Added locally OR deleted remotely: keep if added locally (not in base) or modified locally
      if (!baseStr || stableStringify(localItem) !== baseStr) {
        out.push(localItem);
      }
    } else if (!localItem && remoteItem) {
      // Added remotely OR deleted locally: keep if added remotely (not in base) or modified remotely
      if (!baseStr || stableStringify(remoteItem) !== baseStr) {
        out.push(remoteItem);
      }
    }
  }
  return out;
}

/**
 * Structural 3-way merge for `.board.json` canvases: merges nodes, connectors, and strokes
 * by ID so edits to different cards/arrows on mobile + desktop/agent never erase each other.
 */
export function mergeCanvasBoardJson(
  baseJson: string | null | undefined,
  localJson: string,
  remoteJson: string
): { merged: string; ok: boolean } {
  try {
    const localDoc = JSON.parse(localJson) as BoardDocumentLike;
    const remoteDoc = JSON.parse(remoteJson) as BoardDocumentLike;
    const baseDoc = baseJson ? (JSON.parse(baseJson) as BoardDocumentLike) : {};

    const mergedDoc: BoardDocumentLike = {
      ...remoteDoc,
      ...localDoc,
      version: Math.max(Number(remoteDoc.version ?? 1), Number(localDoc.version ?? 1)),
      viewport: localDoc.viewport ?? remoteDoc.viewport,
      nodes: mergeByIdWithBase(
        Array.isArray(baseDoc.nodes) ? baseDoc.nodes : [],
        Array.isArray(localDoc.nodes) ? localDoc.nodes : [],
        Array.isArray(remoteDoc.nodes) ? remoteDoc.nodes : []
      ),
      connectors: mergeByIdWithBase(
        Array.isArray(baseDoc.connectors) ? baseDoc.connectors : [],
        Array.isArray(localDoc.connectors) ? localDoc.connectors : [],
        Array.isArray(remoteDoc.connectors) ? remoteDoc.connectors : []
      ),
      strokes: mergeByIdWithBase(
        Array.isArray(baseDoc.strokes) ? baseDoc.strokes : [],
        Array.isArray(localDoc.strokes) ? localDoc.strokes : [],
        Array.isArray(remoteDoc.strokes) ? remoteDoc.strokes : []
      ),
    };
    return { merged: JSON.stringify(mergedDoc, null, 2), ok: true };
  } catch {
    return { merged: localJson, ok: false };
  }
}

interface DeckDocumentLike {
  version?: number;
  title?: string;
  mode?: string;
  theme?: string;
  aspectRatio?: string;
  customCss?: string;
  slides?: BoardRecordLike[];
  [k: string]: unknown;
}

/**
 * Structural 3-way merge for `.deck.json` presentations: merges slides by ID so
 * concurrent edits to different slides on desktop/agent never erase each other.
 */
export function mergePresentationDeckJson(
  baseJson: string | null | undefined,
  localJson: string,
  remoteJson: string
): { merged: string; ok: boolean } {
  try {
    const localDoc = JSON.parse(localJson) as DeckDocumentLike;
    const remoteDoc = JSON.parse(remoteJson) as DeckDocumentLike;
    const baseDoc = baseJson ? (JSON.parse(baseJson) as DeckDocumentLike) : {};

    const mergedDoc: DeckDocumentLike = {
      ...remoteDoc,
      ...localDoc,
      version: Math.max(Number(remoteDoc.version ?? 1), Number(localDoc.version ?? 1)),
      slides: mergeByIdWithBase(
        Array.isArray(baseDoc.slides) ? baseDoc.slides : [],
        Array.isArray(localDoc.slides) ? localDoc.slides : [],
        Array.isArray(remoteDoc.slides) ? remoteDoc.slides : []
      ),
    };
    return { merged: JSON.stringify(mergedDoc, null, 2), ok: true };
  } catch {
    return { merged: localJson, ok: false };
  }
}

function mergeComments(
  primary: SpecFlowCommentCard[],
  secondary: SpecFlowCommentCard[]
): SpecFlowCommentCard[] {
  const byId = new Map<string, SpecFlowCommentCard>();
  const order: string[] = [];
  for (const c of primary) {
    if (!byId.has(c.id)) order.push(c.id);
    byId.set(c.id, { ...c, messages: [...(c.messages ?? [])] });
  }
  for (const c of secondary) {
    const existing = byId.get(c.id);
    if (existing) {
      for (const m of c.messages ?? []) {
        const dup = existing.messages.some(
          (x) => x.role === m.role && x.text === m.text && x.created_at === m.created_at
        );
        if (!dup) existing.messages.push(m);
      }
      if ((c.updated_at ?? '') > (existing.updated_at ?? '')) {
        existing.resolved = c.resolved;
        existing.needs_user = c.needs_user;
        existing.agent_state = c.agent_state;
        existing.updated_at = c.updated_at;
      }
    } else {
      order.push(c.id);
      byId.set(c.id, { ...c, messages: [...(c.messages ?? [])] });
    }
  }
  return order.map((id) => byId.get(id)!).filter(Boolean);
}

function mergeMemoryBuckets(
  primary: SpecFlowDomainMemory[],
  secondary: SpecFlowDomainMemory[]
): SpecFlowDomainMemory[] {
  const out = primary.map((b) => ({ ...b, items: [...(b.items ?? [])] }));
  for (const bucket of secondary) {
    const existing = out.find(
      (b) => b.id === bucket.id || b.domain.toLowerCase() === bucket.domain.toLowerCase()
    );
    if (existing) {
      for (const item of bucket.items ?? []) {
        if (!existing.items.some((x) => x.toLowerCase() === item.toLowerCase())) {
          existing.items.push(item);
        }
      }
    } else {
      out.push({ ...bucket, items: [...(bucket.items ?? [])] });
    }
  }
  return out;
}

/**
 * Client-side set-union merge for `SpecFlowState` when `PUT /api/v1/specflow/state` returns
 * `409 Conflict` because an agent or another device added comments/memory/auto-updates.
 * Keeps all server comments, memory items, and auto-updates while preserving local user edits.
 */
export function mergeSpecFlowStateConflict(
  local: SpecFlowState,
  server: SpecFlowState
): SpecFlowState {
  const mergedSpecs: SpecFlowState['specs'] = { ...(server.specs ?? {}) };
  for (const [specPath, localSpec] of Object.entries(local.specs ?? {})) {
    const serverSpec = mergedSpecs[specPath];
    if (!serverSpec) {
      mergedSpecs[specPath] = localSpec;
      continue;
    }
    const autoUpdates = [...(serverSpec.auto_updates ?? [])];
    for (const au of localSpec.auto_updates ?? []) {
      if (!autoUpdates.some((x) => x.id === au.id)) {
        autoUpdates.push(au);
      }
    }
    autoUpdates.sort((a, b) => (b.at ?? '').localeCompare(a.at ?? ''));
    const linkedAgentIds = Array.from(
      new Set([...(serverSpec.linked_agent_ids ?? []), ...(localSpec.linked_agent_ids ?? [])])
    );
    mergedSpecs[specPath] = {
      ...serverSpec,
      ...localSpec,
      owner_agent_id:
        localSpec.owner_agent_id !== undefined
          ? localSpec.owner_agent_id
          : (serverSpec.owner_agent_id ?? null),
      linked_agent_ids: linkedAgentIds,
      comments: mergeComments(serverSpec.comments ?? [], localSpec.comments ?? []),
      auto_updates: autoUpdates,
    };
  }

  return {
    ...server,
    ...local,
    revision: server.revision,
    domain_memory: mergeMemoryBuckets(server.domain_memory ?? [], local.domain_memory ?? []),
    specs: mergedSpecs,
  };
}
