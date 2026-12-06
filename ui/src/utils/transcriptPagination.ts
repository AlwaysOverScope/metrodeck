export interface PaginatedTranscriptMessage {
  id: string;
  role: string;
  text: string;
}

export interface PaginatedTranscriptWindow<T extends PaginatedTranscriptMessage> {
  messages: T[];
  totalCount: number;
  startIndex: number;
  hasMore: boolean;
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

  // Previous cache holds older messages starting at `prev.startIndex < tailStart`.
  // Preserve prefix `[prev.startIndex .. tailStart)` and append the fresh tail `[tailStart .. tailTotal)`.
  const prefixLen = Math.min(prev.messages.length, Math.max(0, tailStart - prev.startIndex));
  const tailIds = new Set(nextMsgs.map((m) => m.id));
  const preservedPrefix = prev.messages
    .slice(0, prefixLen)
    .filter((m) => !tailIds.has(m.id));

  const merged = [...preservedPrefix, ...nextMsgs];
  const mergedStart = Math.max(0, tailStart - preservedPrefix.length);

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
    return {
      ...prev,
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
  const nextTotal =
    typeof older.totalCount === 'number' && older.totalCount > 0
      ? Math.max(older.totalCount, prev.totalCount)
      : Math.max(prev.totalCount, uniqueOlder.length + prev.messages.length);
  const nextHasMore =
    typeof older.hasMore === 'boolean' ? older.hasMore : nextStart > 0;

  return {
    messages: [...uniqueOlder, ...prev.messages],
    totalCount: nextTotal,
    startIndex: nextStart,
    hasMore: nextHasMore,
  };
}
