export interface PersistedSyncCursorMeta {
  lastSeenSeq: number;
  seqByServer?: Record<string, number>;
}

export interface ServerCursorState {
  activeServerKey: string;
  lastSeenSeq: number;
  seqByServer: Record<string, number>;
}

export function normalizeSyncServerKey(serverUrl: string): string {
  return serverUrl.trim().replace(/\/+$/, '').toLowerCase();
}

/**
 * Hydrates the active cursor for `serverUrl` from persisted metadata.
 * - If `seqByServer` already has an entry for this normalized URL, use it.
 * - If `seqByServer` is absent/empty (legacy storage), adopt `meta.lastSeenSeq` for the initial URL.
 * - Otherwise (switching to a previously unseen machine), start cleanly at 0.
 */
export function resolveInitialCursor(
  meta: PersistedSyncCursorMeta,
  serverUrl: string
): ServerCursorState {
  const serverKey = normalizeSyncServerKey(serverUrl);
  const map: Record<string, number> = {};
  if (meta.seqByServer && typeof meta.seqByServer === 'object') {
    for (const [k, v] of Object.entries(meta.seqByServer)) {
      const nk = normalizeSyncServerKey(k);
      if (nk && typeof v === 'number' && Number.isFinite(v) && v >= 0) {
        map[nk] = Math.floor(v);
      }
    }
  }
  const hasExistingMap = Object.keys(map).length > 0;
  let lastSeenSeq = 0;
  if (serverKey && serverKey in map) {
    lastSeenSeq = map[serverKey];
  } else if (!hasExistingMap && typeof meta.lastSeenSeq === 'number' && meta.lastSeenSeq >= 0) {
    lastSeenSeq = Math.floor(meta.lastSeenSeq);
    if (serverKey) {
      map[serverKey] = lastSeenSeq;
    }
  } else if (serverKey) {
    map[serverKey] = 0;
  }
  return {
    activeServerKey: serverKey,
    lastSeenSeq,
    seqByServer: map,
  };
}

/**
 * Switches the active sync cursor when `settings.serverUrl` changes (e.g. moving between
 * a homelab daemon at seq 3708 and a local laptop daemon at seq 28).
 */
export function switchServerCursor(
  state: ServerCursorState,
  nextServerUrl: string
): ServerCursorState & { changed: boolean } {
  const nextKey = normalizeSyncServerKey(nextServerUrl);
  if (nextKey === state.activeServerKey) {
    return { ...state, changed: false };
  }
  const nextMap = { ...state.seqByServer };
  if (state.activeServerKey) {
    nextMap[state.activeServerKey] = Math.max(0, Math.floor(state.lastSeenSeq));
  }
  const nextSeq = nextKey && nextKey in nextMap ? nextMap[nextKey] : 0;
  if (nextKey) {
    nextMap[nextKey] = nextSeq;
  }
  return {
    changed: true,
    activeServerKey: nextKey,
    lastSeenSeq: nextSeq,
    seqByServer: nextMap,
  };
}

/**
 * Reconciles the client's `lastSeenSeq` against a daemon `/api/v1/sync` response.
 * If the server's `latest_seq` is LOWER than our cursor (e.g., DB recreated, backup restored,
 * or a different daemon instance now listens on the same URL), signals `resetDetected = true`
 * and rewinds to `0` (on the first pass) so the engine immediately replays events from the new
 * daemon instead of missing every event up to the old high-water mark.
 */
export function reconcileCursorWithServerLatest(
  currentSeq: number,
  serverLatestSeq: number,
  maxEventSeq: number | null,
  hasMore: boolean,
  alreadyResetThisPass = false
): { nextSeq: number; resetDetected: boolean } {
  const safeLatest = Math.max(0, Math.floor(serverLatestSeq));
  const safeCurrent = Math.max(0, Math.floor(currentSeq));

  if (safeLatest < safeCurrent) {
    if (!alreadyResetThisPass) {
      return { nextSeq: 0, resetDetected: true };
    }
    return { nextSeq: safeLatest, resetDetected: false };
  }

  let nextSeq = safeCurrent;
  if (maxEventSeq !== null && maxEventSeq > nextSeq) {
    nextSeq = Math.floor(maxEventSeq);
  }
  if (!hasMore && safeLatest > nextSeq) {
    nextSeq = safeLatest;
  }
  return { nextSeq, resetDetected: false };
}
