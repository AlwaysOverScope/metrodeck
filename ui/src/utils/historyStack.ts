export interface HistoryStackState {
  past: string[];
  present: string;
  future: string[];
  lastEditAt: number;
}

const DEFAULT_MAX_ENTRIES = 100;

export function createHistoryStack(initial: string): HistoryStackState {
  return {
    past: [],
    present: initial,
    future: [],
    lastEditAt: 0,
  };
}

/**
 * Record an edit into a per-file undo/redo stack.
 * - When `coalesceMs > 0` (typical for prose typing), rapid keystrokes within `coalesceMs`
 *   merge into the active edit step while always preserving the initial baseline in `past[0]`.
 * - When `coalesceMs === 0` (typical for Canvas actions, checkbox toggles, or discrete commands),
 *   every distinct value pushes its own undoable snapshot.
 */
export function recordHistoryEdit(
  stack: HistoryStackState,
  next: string,
  opts?: { coalesceMs?: number; now?: number; maxEntries?: number }
): HistoryStackState {
  if (next === stack.present) return stack;
  const now = opts?.now ?? Date.now();
  const coalesceMs = opts?.coalesceMs ?? 0;
  const maxEntries = opts?.maxEntries ?? DEFAULT_MAX_ENTRIES;

  if (
    coalesceMs > 0 &&
    stack.past.length > 0 &&
    stack.future.length === 0 &&
    stack.lastEditAt > 0 &&
    now - stack.lastEditAt <= coalesceMs
  ) {
    return {
      past: stack.past,
      present: next,
      future: [],
      lastEditAt: now,
    };
  }

  const nextPast =
    stack.past.length >= maxEntries
      ? [...stack.past.slice(stack.past.length - maxEntries + 1), stack.present]
      : [...stack.past, stack.present];

  return {
    past: nextPast,
    present: next,
    future: [],
    lastEditAt: now,
  };
}

/**
 * Record a discrete boundary edit (e.g. external agent write or version-history restore)
 * that never coalesces with prior or subsequent user keystrokes.
 */
export function recordHistoryBoundary(
  stack: HistoryStackState,
  next: string,
  opts?: { maxEntries?: number }
): HistoryStackState {
  if (next === stack.present) return stack;
  const maxEntries = opts?.maxEntries ?? DEFAULT_MAX_ENTRIES;
  const nextPast =
    stack.past.length >= maxEntries
      ? [...stack.past.slice(stack.past.length - maxEntries + 1), stack.present]
      : [...stack.past, stack.present];

  return {
    past: nextPast,
    present: next,
    future: [],
    lastEditAt: 0,
  };
}

export function undoHistory(
  stack: HistoryStackState
): { stack: HistoryStackState; value: string } | null {
  if (stack.past.length === 0) return null;
  const previous = stack.past[stack.past.length - 1];
  return {
    value: previous,
    stack: {
      past: stack.past.slice(0, -1),
      present: previous,
      future: [...stack.future, stack.present],
      lastEditAt: 0,
    },
  };
}

export function redoHistory(
  stack: HistoryStackState
): { stack: HistoryStackState; value: string } | null {
  if (stack.future.length === 0) return null;
  const next = stack.future[stack.future.length - 1];
  return {
    value: next,
    stack: {
      past: [...stack.past, stack.present],
      present: next,
      future: stack.future.slice(0, -1),
      lastEditAt: 0,
    },
  };
}

/**
 * When local in-memory `past` is empty (e.g. after a page reload) and the user triggers
 * Undo via server-side `.history` fallback, capture the pre-undo content in `future` so
 * Redo works immediately afterward.
 */
export function applyServerUndoToStack(
  stack: HistoryStackState,
  restoredContent: string,
  opts?: { maxEntries?: number }
): HistoryStackState {
  if (restoredContent === stack.present) return stack;
  const maxEntries = opts?.maxEntries ?? DEFAULT_MAX_ENTRIES;
  const nextFuture =
    stack.future.length >= maxEntries
      ? [...stack.future.slice(stack.future.length - maxEntries + 1), stack.present]
      : [...stack.future, stack.present];
  return {
    past: stack.past,
    present: restoredContent,
    future: nextFuture,
    lastEditAt: 0,
  };
}
