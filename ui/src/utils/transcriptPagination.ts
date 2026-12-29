export interface PaginatedTranscriptMessage {
  id: string;
  role: string;
  text: string;
  queued?: boolean;
}

export interface PaginatedTranscriptWindow<T extends PaginatedTranscriptMessage> {
  messages: T[];
  totalCount: number;
  startIndex: number;
  hasMore: boolean;
}

function isSyntheticOverlayMessage(msg: PaginatedTranscriptMessage): boolean {
  return Boolean(msg.queued || msg.id.startsWith('pending-ev-'));
}

function isLiveAcpMessageId(id: string): boolean {
  return id.startsWith('acp-u-') || id.startsWith('acp-a-');
}

function assistantTextsOverlap(aText: string, bText: string): boolean {
  if (!aText || !bText) return false;
  if (aText === bText) return true;
  const minLen = Math.min(aText.length, bText.length);
  if (minLen < 12) return false;
  return aText.includes(bText) || bText.includes(aText);
}

/**
 * Strips trailing seam duplicates from `prefix` that overlap with the beginning of `tail`
 * even when message IDs changed (for example, when an ACP session transitions from live
 * in-memory `acp-u-*`/`acp-a-*` IDs to on-disk JSONL UUIDs or splits a turn into a different
 * number of assistant blocks).
 */
export function stripPaginationSeamOverlap<T extends PaginatedTranscriptMessage>(
  prefix: readonly T[],
  tail: readonly T[]
): T[] {
  let out = prefix.slice();
  if (out.length === 0 || tail.length === 0) return out;

  // 1. Exact contiguous suffix-prefix match on `(role, trimmed text)` up to 6 messages.
  const maxK = Math.min(6, out.length, tail.length);
  for (let k = maxK; k >= 1; k -= 1) {
    let allMatch = true;
    for (let j = 0; j < k; j += 1) {
      const a = out[out.length - k + j];
      const b = tail[j];
      const aText = (a.text ?? '').trim();
      const bText = (b.text ?? '').trim();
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

  // 2. Trailing live ACP IDs (`acp-u-*` / `acp-a-*`) transitioning to disk UUIDs (possibly with
  // different assistant block splitting): find the earliest message in the trailing live-ACP run
  // (up to 8 messages) that matches a message near the start of `tail` and drop from there.
  let runStart = out.length;
  const minRunStart = Math.max(0, out.length - 8);
  while (runStart > minRunStart && isLiveAcpMessageId(out[runStart - 1].id)) {
    runStart -= 1;
  }
  if (runStart < out.length) {
    const tailHead = tail.slice(0, 12);
    let cutAt = -1;
    for (let idx = runStart; idx < out.length; idx += 1) {
      const cand = out[idx];
      const candText = (cand.text ?? '').trim();
      if (!candText) continue;
      const matched = tailHead.some((t) => {
        if (t.role !== cand.role) return false;
        const tText = (t.text ?? '').trim();
        if (!tText) return false;
        if (candText === tText) return true;
        return cand.role === 'assistant' && assistantTextsOverlap(candText, tText);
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
 * Merges a fresh newest-tail page (`[tailStartIndex .. tailTotalCount)`) into an existing
 * client transcript cache WITHOUT discarding older pages the user already scrolled up to load.
 */
export function mergeTailTranscriptPage<T extends PaginatedTranscriptMessage>(
  prev: PaginatedTranscriptWindow<T> | undefined,
  incoming: {
    messages: T[];
    totalCount?: number;
    startIndex?: number;
    hasMore?: boolean;
  }
): PaginatedTranscriptWindow<T> {
  const nextMsgs = incoming.messages ?? [];
  const hasServerMeta = typeof incoming.totalCount === 'number' && incoming.totalCount >= nextMsgs.length;
  const tailTotal = hasServerMeta ? incoming.totalCount! : nextMsgs.length;
  const tailStart = hasServerMeta
    ? Math.max(0, Math.min(incoming.startIndex ?? Math.max(0, tailTotal - nextMsgs.length), tailTotal))
    : 0;
  const tailHasMore = hasServerMeta ? Boolean(incoming.hasMore ?? tailStart > 0) : false;

  // No previous older window loaded, or previous window starts at or after the new tail -> replace directly
  if (!prev || prev.messages.length === 0 || tailStart <= prev.startIndex) {
    return {
      messages: nextMsgs,
      totalCount: tailTotal,
      startIndex: tailStart,
      hasMore: tailHasMore,
    };
  }

  // Strip trailing synthetic `pending-ev-*` and `queued: true` overlays from `prev.messages`
  // BEFORE computing overlap/stitching so ephemeral overlays never skew range bounds or linger.
  let prevCleanEnd = prev.messages.length;
  while (prevCleanEnd > 0 && isSyntheticOverlayMessage(prev.messages[prevCleanEnd - 1])) {
    prevCleanEnd -= 1;
  }
  const prevClean = prev.messages.slice(0, prevCleanEnd);
  if (prevClean.length === 0) {
    return {
      messages: nextMsgs,
      totalCount: tailTotal,
      startIndex: tailStart,
      hasMore: tailHasMore,
    };
  }

  const prevEnd = prev.startIndex + prevClean.length;
  const tailIds = new Set(nextMsgs.map((m) => m.id));

  let rawPrefix: T[] | null = null;
  if (tailStart <= prevEnd) {
    // Contiguous or overlapping index range: preserve `[prev.startIndex .. tailStart)`.
    const prefixLen = Math.min(prevClean.length, Math.max(0, tailStart - prev.startIndex));
    rawPrefix = prevClean.slice(0, prefixLen);
  } else if (nextMsgs.length > 0) {
    // Disjoint index range: only stitch if there is a proven shared real message ID anchor.
    const firstAnchor = nextMsgs.find((m) => !isSyntheticOverlayMessage(m));
    if (firstAnchor) {
      const overlapIdx = prevClean.findIndex(
        (m) => !isSyntheticOverlayMessage(m) && m.id === firstAnchor.id
      );
      if (overlapIdx > 0) {
        rawPrefix = prevClean.slice(0, overlapIdx);
      }
    }
  }

  // Disjoint gap with no range overlap and no shared message anchor -> replace cleanly with incoming
  // instead of stitching across a gap and corrupting `startIndex`.
  if (!rawPrefix) {
    return {
      messages: nextMsgs,
      totalCount: tailTotal,
      startIndex: tailStart,
      hasMore: tailHasMore,
    };
  }

  const keptById = rawPrefix.filter((m) => !isSyntheticOverlayMessage(m) && !tailIds.has(m.id));
  const preservedPrefix = stripPaginationSeamOverlap(keptById, nextMsgs);

  if (preservedPrefix.length === 0) {
    return {
      messages: nextMsgs,
      totalCount: tailTotal,
      startIndex: tailStart,
      hasMore: tailHasMore,
    };
  }

  const firstKeptIdx = prevClean.indexOf(preservedPrefix[0]);
  const leadingDropped = firstKeptIdx >= 0 ? firstKeptIdx : 0;
  const merged = [...preservedPrefix, ...nextMsgs];
  const mergedStart = Math.max(0, prev.startIndex + leadingDropped);

  return {
    messages: merged,
    totalCount: Math.max(tailTotal, mergedStart + merged.length),
    startIndex: mergedStart,
    hasMore: mergedStart > 0,
  };
}

/**
 * Prepends an older transcript page (`before_index = prev.startIndex`) above the currently
 * loaded window, deduplicating by message ID and updating `startIndex` / `hasMore`.
 */
export function prependOlderTranscriptPage<T extends PaginatedTranscriptMessage>(
  prev: PaginatedTranscriptWindow<T>,
  older: {
    messages: T[];
    totalCount?: number;
    startIndex?: number;
    hasMore?: boolean;
  }
): PaginatedTranscriptWindow<T> {
  const olderMsgs = older.messages ?? [];
  if (olderMsgs.length === 0) {
    const emptyTotal =
      typeof older.totalCount === 'number' && older.totalCount > 0
        ? Math.max(older.totalCount, prev.totalCount)
        : prev.totalCount;
    return {
      ...prev,
      totalCount: emptyTotal,
      startIndex: 0,
      hasMore: false,
    };
  }
  const existingIds = new Set(prev.messages.map((m) => m.id));
  const uniqueOlder = olderMsgs.filter((m) => !existingIds.has(m.id));
  const nextStart =
    typeof older.startIndex === 'number'
      ? Math.max(0, older.startIndex)
      : Math.max(0, prev.startIndex - uniqueOlder.length);
  const combinedLen = uniqueOlder.length + prev.messages.length;
  const nextTotal =
    typeof older.totalCount === 'number' && older.totalCount > 0
      ? Math.max(older.totalCount, prev.totalCount, nextStart + combinedLen)
      : Math.max(prev.totalCount, nextStart + combinedLen);
  const nextHasMore =
    typeof older.hasMore === 'boolean' ? older.hasMore : nextStart > 0;

  return {
    messages: [...uniqueOlder, ...prev.messages],
    totalCount: nextTotal,
    startIndex: nextStart,
    hasMore: nextHasMore,
  };
}

/**
 * Trims an expanded transcript window back down to its newest `keepCount` messages once its
 * length exceeds `maxBeforeTrim` (used when the operator returns to the bottom of the stream
 * to reclaim DOM nodes while keeping `startIndex`/`hasMore` canonical for future scroll-up).
 */
export function trimTranscriptWindowToTail<T extends PaginatedTranscriptMessage>(
  win: PaginatedTranscriptWindow<T>,
  keepCount: number,
  maxBeforeTrim: number
): PaginatedTranscriptWindow<T> {
  if (
    win.messages.length <= maxBeforeTrim ||
    keepCount <= 0 ||
    keepCount >= win.messages.length
  ) {
    return win;
  }
  const dropped = win.messages.length - keepCount;
  const trimmed = win.messages.slice(dropped);
  const nextStart = win.startIndex + dropped;
  return {
    messages: trimmed,
    totalCount: Math.max(win.totalCount, nextStart + trimmed.length),
    startIndex: nextStart,
    hasMore: true,
  };
}
