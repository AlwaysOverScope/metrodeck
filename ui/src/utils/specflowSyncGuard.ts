/**
 * Pure concurrency guards and async write serialization helpers for SpecFlow.
 *
 * Prevents self-inflicted HTTP 409 Conflicts when debounced UI autosaves
 * (`PUT /api/v1/specflow/state`, `PUT /api/v1/notes/file`, `PUT /api/v1/specflow/context`)
 * overlap with server-mutating SpecFlow endpoints (`POST /api/v1/specflow/tasks`,
 * task actions, comments) or out-of-order background/SSE GET refreshes.
 */

export interface SilentNoteReadCheck {
  pathMatches: boolean;
  dirty: boolean;
  saving: boolean;
  startSeq: number;
  currentSeq: number;
  knownVersion: number;
  serverVersion: number | null | undefined;
}

/**
 * Decide whether a background/SSE `notesReadFile` or `getSpecFlowContext` response
 * may safely overwrite in-memory content & `versionCountByPath`.
 *
 * Rejects stale reads that started before a local edit or write, and never lets a
 * silent read roll `versionCountByPath` backwards (which would cause the next write
 * to send a stale `base_version` and fail with HTTP 409).
 */
export function shouldApplySilentNoteRead(check: SilentNoteReadCheck): boolean {
  if (!check.pathMatches || check.dirty || check.saving) return false;
  if (check.startSeq !== check.currentSeq) return false;
  if (typeof check.serverVersion === 'number' && check.serverVersion < check.knownVersion) {
    return false;
  }
  return true;
}

export interface ServerStateRefreshCheck {
  projectMatches: boolean;
  savingState: boolean;
  stateDirty: boolean;
  timerPending: boolean;
  startSeq: number;
  currentSeq: number;
  currentRevision: number;
  serverRevision: number;
  force: boolean;
}

/**
 * Decide whether a `getSpecFlowState` response may replace local `state.value`.
 *
 * Never overwrites while a local state mutation is dirty, queued on a debounce timer,
 * or actively saving — preventing local edits from being clobbered or revision numbers
 * from rolling backwards.
 */
export function shouldApplyServerStateRefresh(check: ServerStateRefreshCheck): boolean {
  if (!check.projectMatches) return false;
  if (check.savingState || check.stateDirty || check.timerPending) return false;
  if (check.startSeq !== check.currentSeq) return false;
  return check.force
    ? check.serverRevision >= check.currentRevision
    : check.serverRevision > check.currentRevision;
}

export interface SerializedWriteRunnerOptions {
  /** Returns true while there are unsaved local changes waiting to be written. */
  isDirty: () => boolean;
  /** Performs one atomic write round-trip. Receives whether this run was timer-driven. */
  writeOnce: (fromDebounce: boolean) => Promise<void>;
  /** Called once all pending writes finish and no timer is armed (e.g. deferred SSE refresh). */
  onIdle?: () => void;
  /** Default debounce interval in milliseconds. */
  debounceMs: number;
  /** Safety cap on sequential flush iterations to prevent infinite loops on permanent errors. */
  maxFlushIterations?: number;
}

export interface SerializedWriteRunner {
  /** Schedule a debounced write. Never starts a second concurrent write if one is in flight. */
  schedule: () => void;
  /**
   * Cancel any pending debounce timer, await any in-flight write, and flush any remaining
   * dirty changes sequentially before resolving.
   */
  flushAll: () => Promise<void>;
  /** Cancel any pending debounce timer without flushing (e.g. sign-out cleanup). */
  cancelTimer: () => void;
  /** True while a write Promise is actively in flight. */
  isInFlight: () => boolean;
  /** True while a debounce timer is armed. */
  hasPendingTimer: () => boolean;
}

/**
 * Serializes debounced autosaves and explicit `flushAll()` barriers so at most ONE write
 * can ever be in flight at a time, and any caller awaiting `flushAll()` is guaranteed
 * that every in-flight + pending write has completed before proceeding.
 */
export function createSerializedWriteRunner(
  opts: SerializedWriteRunnerOptions
): SerializedWriteRunner {
  let timer: ReturnType<typeof setTimeout> | null = null;
  let inFlight: Promise<void> | null = null;
  let explicitFlushDepth = 0;
  const maxIter = opts.maxFlushIterations ?? 5;

  function clearTimer() {
    if (timer !== null) {
      clearTimeout(timer);
      timer = null;
    }
  }

  function startOne(fromDebounce: boolean): Promise<void> {
    if (inFlight) return inFlight;
    const run = opts
      .writeOnce(fromDebounce)
      .finally(() => {
        if (inFlight === run) {
          inFlight = null;
        }
        if (explicitFlushDepth > 0) {
          return;
        }
        if (opts.isDirty() && timer === null) {
          schedule();
        } else if (!opts.isDirty() && timer === null) {
          opts.onIdle?.();
        }
      });
    inFlight = run;
    return run;
  }

  function schedule() {
    clearTimer();
    timer = setTimeout(() => {
      timer = null;
      if (inFlight) {
        // Active write's finally block will re-schedule if still dirty.
        return;
      }
      if (!opts.isDirty()) {
        opts.onIdle?.();
        return;
      }
      void startOne(true);
    }, opts.debounceMs);
  }

  async function flushAll(): Promise<void> {
    clearTimer();
    explicitFlushDepth += 1;
    try {
      let guard = 0;
      while ((inFlight !== null || opts.isDirty()) && guard++ < maxIter) {
        if (inFlight) {
          await inFlight;
        }
        clearTimer();
        if (!opts.isDirty()) break;
        await startOne(false);
      }
    } finally {
      explicitFlushDepth = Math.max(0, explicitFlushDepth - 1);
      if (explicitFlushDepth === 0 && !inFlight && !opts.isDirty() && timer === null) {
        opts.onIdle?.();
      }
    }
  }

  return {
    schedule,
    flushAll,
    cancelTimer: clearTimer,
    isInFlight: () => inFlight !== null,
    hasPendingTimer: () => timer !== null,
  };
}
