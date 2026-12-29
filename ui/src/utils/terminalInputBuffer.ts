/**
 * Short-lived input buffer for terminal WebSockets while `CONNECTING`.
 *
 * When a user switches to the Terminal tab (or wakes a device and triggers a reconnect) and
 * immediately presses Esc/Ctrl+C and pastes their next message, the WebSocket handshake is often
 * still in flight for 50–500ms. Dropping input while `CONNECTING` silently loses the paste.
 *
 * Buffering bounded, fresh chunks and flushing them in strict FIFO order on `socket.onopen`
 * preserves fast pastes without replaying stale keystrokes after a long outage.
 */

export const TERMINAL_INPUT_BUFFER_MAX_BYTES = 64 * 1024;
export const TERMINAL_INPUT_BUFFER_TTL_MS = 5_000;

export interface PendingTerminalInputChunk {
  data: string;
  enqueuedAt: number;
}

export interface PendingTerminalInputBuffer {
  chunks: PendingTerminalInputChunk[];
  bytes: number;
}

export function createPendingTerminalInputBuffer(): PendingTerminalInputBuffer {
  return { chunks: [], bytes: 0 };
}

export function clearPendingTerminalInput(buf: PendingTerminalInputBuffer): void {
  buf.chunks.length = 0;
  buf.bytes = 0;
}

/**
 * Append `data` to the connecting buffer, pruning expired entries first.
 * Returns `true` if buffered, `false` if empty or over the byte cap.
 */
export function enqueuePendingTerminalInput(
  buf: PendingTerminalInputBuffer,
  data: string,
  nowMs = Date.now(),
  maxBytes = TERMINAL_INPUT_BUFFER_MAX_BYTES,
  ttlMs = TERMINAL_INPUT_BUFFER_TTL_MS
): boolean {
  if (!data) return false;
  pruneExpiredPendingInput(buf, nowMs, ttlMs);
  if (buf.bytes + data.length > maxBytes) {
    return false;
  }
  buf.chunks.push({ data, enqueuedAt: nowMs });
  buf.bytes += data.length;
  return true;
}

/**
 * Drain all non-expired buffered chunks in FIFO order and reset the buffer.
 */
export function drainPendingTerminalInput(
  buf: PendingTerminalInputBuffer,
  nowMs = Date.now(),
  ttlMs = TERMINAL_INPUT_BUFFER_TTL_MS
): string[] {
  pruneExpiredPendingInput(buf, nowMs, ttlMs);
  const out = buf.chunks.map((c) => c.data);
  clearPendingTerminalInput(buf);
  return out;
}

function pruneExpiredPendingInput(
  buf: PendingTerminalInputBuffer,
  nowMs: number,
  ttlMs: number
): void {
  if (buf.chunks.length === 0) return;
  let keptBytes = 0;
  const kept: PendingTerminalInputChunk[] = [];
  for (const c of buf.chunks) {
    if (nowMs - c.enqueuedAt <= ttlMs) {
      kept.push(c);
      keptBytes += c.data.length;
    }
  }
  buf.chunks = kept;
  buf.bytes = keptBytes;
}
