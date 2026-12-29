/**
 * Whether a change to a composer field should be written through as the user's draft.
 *
 * Lives apart from `useChatDraft` so it can be exercised without a Vue reactivity scope or
 * IndexedDB, and because the three reasons not to persist are easy to collapse into each other by
 * accident — and each one corresponds to a different way of losing someone's half-written
 * message.
 */
export interface DraftPersistGate {
  /** We are populating the field ourselves while switching conversation. */
  loading: boolean;
  /** The composer is borrowed to edit something that is not a draft — e.g. a queued prompt. */
  paused: boolean;
  /** There is a conversation to file the draft under. */
  hasKey: boolean;
}

export function shouldPersistDraft({ loading, paused, hasKey }: DraftPersistGate): boolean {
  return !loading && !paused && hasKey;
}

export interface FlushDraftGate {
  value: string;
  sessionKey: string | null | undefined;
  /** The session key whose persisted draft has actually been hydrated into the composer. */
  hydratedKey: string | null | undefined;
  /** True only for explicit clears (e.g. immediately after sending a prompt). */
  forceClear?: boolean;
}

/**
 * Guard against an unhydrated empty composer overwriting a saved draft on disk (for example,
 * when WorkView mounts, assigns `selectedKey` synchronously, and unmounts or switches before
 * hydration runs). Non-empty values are always safe to persist.
 */
export function shouldFlushDraftValue({
  value,
  sessionKey,
  hydratedKey,
  forceClear = false,
}: FlushDraftGate): boolean {
  if (!sessionKey) return false;
  if (value.length > 0) return true;
  return forceClear || hydratedKey === sessionKey;
}

/**
 * When flushing the draft on switch/unmount/hide, never overwrite the user's stashed draft with
 * a recalled queued prompt currently borrowed by the composer.
 */
export function effectiveDraftTextForFlush(opts: {
  liveText: string;
  isRecalling: boolean;
  stashedDraft: string;
}): string {
  return opts.isRecalling ? opts.stashedDraft : opts.liveText;
}

/**
 * Pick which session should be selected when `WorkView` mounts (e.g. after returning from
 * Settings) or when the session list updates: keep the current selection if still valid,
 * otherwise restore the last session the user had open in this project, falling back to the
 * first session in the list.
 */
export function resolveInitialSelectedSessionKey(opts: {
  currentKey: string | null;
  savedKey: string | null | undefined;
  sessionKeys: string[];
}): string | null {
  const { currentKey, savedKey, sessionKeys } = opts;
  if (currentKey && sessionKeys.includes(currentKey)) {
    return currentKey;
  }
  if (savedKey && sessionKeys.includes(savedKey)) {
    return savedKey;
  }
  return sessionKeys[0] ?? null;
}

export interface PendingDraftClearPayload {
  roomId: string;
  projectId: string;
  sessionKey: string;
  version: number;
}

export interface CollabDraftClearQueue {
  /** Session keys whose clear has not yet been flushed over a live collab connection. */
  readonly pendingDraftClears: Set<string>;
  /** Records an offline clear to be flushed immediately upon collab reconnect. */
  recordOfflineClear: (payload: PendingDraftClearPayload) => void;
  /** Clears any pending offline clear or snapshot suppression when the user types new text. */
  markLocalDraftEdited: (sessionKey: string) => void;
  /** Flushes all pending offline clears via `publish` before stale snapshots can apply. */
  flushOnReconnect: (
    publish: (payload: PendingDraftClearPayload) => void
  ) => PendingDraftClearPayload[];
  /**
   * Returns `true` when an incoming remote draft update/snapshot for `sessionKey` must be
   * ignored so an offline-cleared (already sent) draft is never resurrected into the composer.
   */
  shouldIgnoreIncomingDraft: (sessionKey: string, fromSnapshot: boolean) => boolean;
}

/**
 * Tracks collab draft clears performed while disconnected so they flush immediately upon
 * reconnect BEFORE stale remote room snapshots can resurrect already-sent text.
 */
export function createCollabDraftClearQueue(): CollabDraftClearQueue {
  const pendingPayloads = new Map<string, PendingDraftClearPayload>();
  const pendingDraftClears = new Set<string>();
  const suppressedSnapshotKeys = new Set<string>();

  return {
    pendingDraftClears,
    recordOfflineClear(payload) {
      pendingPayloads.set(payload.sessionKey, payload);
      pendingDraftClears.add(payload.sessionKey);
      suppressedSnapshotKeys.add(payload.sessionKey);
    },
    markLocalDraftEdited(sessionKey) {
      pendingPayloads.delete(sessionKey);
      pendingDraftClears.delete(sessionKey);
      suppressedSnapshotKeys.delete(sessionKey);
    },
    flushOnReconnect(publish) {
      if (pendingPayloads.size === 0) return [];
      const entries = Array.from(pendingPayloads.values());
      pendingPayloads.clear();
      pendingDraftClears.clear();
      for (const entry of entries) {
        suppressedSnapshotKeys.add(entry.sessionKey);
        publish(entry);
      }
      return entries;
    },
    shouldIgnoreIncomingDraft(sessionKey, fromSnapshot) {
      if (pendingDraftClears.has(sessionKey)) {
        return true;
      }
      if (fromSnapshot && suppressedSnapshotKeys.has(sessionKey)) {
        return true;
      }
      if (!fromSnapshot) {
        suppressedSnapshotKeys.delete(sessionKey);
      }
      return false;
    },
  };
}
