export const BACKGROUND_WRITE_FLUSH_MS = 250;
export const BACKGROUND_PENDING_BYTES_CAP = 512 * 1024;

export interface PaneWriteQueueState {
  pendingWrites: Array<Uint8Array | string>;
  pendingBytes: number;
  writeRafId: number | null;
  bgWriteTimer: ReturnType<typeof setTimeout> | null;
}

export interface WriteScheduleHost {
  requestAnimationFrame?: (cb: () => void) => number;
  cancelAnimationFrame?: (id: number) => void;
  setTimeout: (cb: () => void, ms: number) => ReturnType<typeof setTimeout>;
  clearTimeout: (id: ReturnType<typeof setTimeout>) => void;
}

const defaultHost: WriteScheduleHost = {
  requestAnimationFrame:
    typeof requestAnimationFrame === 'function' ? (cb) => requestAnimationFrame(cb) : undefined,
  cancelAnimationFrame:
    typeof cancelAnimationFrame === 'function' ? (id) => cancelAnimationFrame(id) : undefined,
  setTimeout: (cb, ms) => setTimeout(cb, ms),
  clearTimeout: (id) => clearTimeout(id),
};

export function estimateWriteChunkBytes(data: Uint8Array | string): number {
  return data instanceof Uint8Array ? data.byteLength : data.length;
}

export function isPaneForeground(opts: {
  isActivePane: boolean;
  componentVisible: boolean;
  documentHidden: boolean;
}): boolean {
  return opts.isActivePane && opts.componentVisible && !opts.documentHidden;
}

export function cancelScheduledWriteTimers(
  state: PaneWriteQueueState,
  host: WriteScheduleHost = defaultHost
): void {
  if (state.writeRafId !== null) {
    host.cancelAnimationFrame?.(state.writeRafId);
    state.writeRafId = null;
  }
  if (state.bgWriteTimer !== null) {
    host.clearTimeout(state.bgWriteTimer);
    state.bgWriteTimer = null;
  }
}

export function enqueueScheduledWrite(
  state: PaneWriteQueueState,
  data: Uint8Array | string,
  foreground: boolean,
  flush: () => void,
  host: WriteScheduleHost = defaultHost
): void {
  state.pendingWrites.push(data);
  state.pendingBytes += estimateWriteChunkBytes(data);

  if (foreground) {
    if (state.bgWriteTimer !== null) {
      host.clearTimeout(state.bgWriteTimer);
      state.bgWriteTimer = null;
    }
    if (state.writeRafId === null) {
      if (host.requestAnimationFrame) {
        state.writeRafId = host.requestAnimationFrame(() => {
          state.writeRafId = null;
          flush();
        });
      } else {
        flush();
      }
    }
    return;
  }

  // Background warm pane: coalesce writes on a 250ms timer to avoid 60fps main-thread churn,
  // but flush early if buffered output exceeds 512 KiB so memory stays bounded.
  if (state.pendingBytes > BACKGROUND_PENDING_BYTES_CAP) {
    cancelScheduledWriteTimers(state, host);
    flush();
    return;
  }

  if (state.bgWriteTimer === null && state.writeRafId === null) {
    state.bgWriteTimer = host.setTimeout(() => {
      state.bgWriteTimer = null;
      flush();
    }, BACKGROUND_WRITE_FLUSH_MS);
  }
}

export function flushScheduledWritesNow(
  state: PaneWriteQueueState,
  flush: () => void,
  host: WriteScheduleHost = defaultHost
): void {
  cancelScheduledWriteTimers(state, host);
  if (state.pendingWrites.length > 0) {
    flush();
  }
}

export function clearScheduledWrites(
  state: PaneWriteQueueState,
  host: WriteScheduleHost = defaultHost
): void {
  state.pendingWrites.length = 0;
  state.pendingBytes = 0;
  cancelScheduledWriteTimers(state, host);
}
