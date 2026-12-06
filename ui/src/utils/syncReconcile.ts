export const TERMINAL_APPROVAL_CACHE_TTL_MS = 30_000;
export const LIVE_PROMPT_STATUS_GRACE_MS = 6_000;
export const DISMISSED_QUEUE_ITEM_TTL_MS = 12_000;
export const OUTBOX_INFLIGHT_STABILITY_MS = 1_200;

export interface ApprovalStatusLike {
  id: string;
  status: string;
}

export interface AgentStatusLike {
  entity_id: string;
  status: string;
}

export interface ClawtreeStatusLike {
  entity_id?: string | null;
  status: string;
}

export function isTerminalApprovalStatus(status?: string | null): boolean {
  return (
    status === 'approved' ||
    status === 'denied' ||
    status === 'fulfilled' ||
    status === 'expired' ||
    status === 'cancelled'
  );
}

/**
 * Reconciles a polled approval list against recently observed terminal approvals so an
 * in-flight `refreshAll` captured before an SSE decision or local click never resurrects
 * an already-answered question back to `pending`.
 */
export function reconcileApprovalsWithTerminalCache<T extends ApprovalStatusLike>(
  incoming: T[],
  terminalCache: Map<string, { item: T; at: number }>,
  nowMs: number,
  ttlMs = TERMINAL_APPROVAL_CACHE_TTL_MS
): T[] {
  for (const [id, entry] of terminalCache.entries()) {
    if (nowMs - entry.at > ttlMs) {
      terminalCache.delete(id);
    }
  }
  return incoming.map((item) => {
    const cachedTerm = terminalCache.get(item.id);
    if (cachedTerm && !isTerminalApprovalStatus(item.status)) {
      return cachedTerm.item;
    }
    if (isTerminalApprovalStatus(item.status)) {
      terminalCache.set(item.id, { item, at: nowMs });
    }
    return item;
  });
}

/**
 * Upserts a single approval update from SSE or direct API response without ever regressing
 * an existing terminal approval back to `pending`.
 */
export function mergeApprovalUpsert<T extends ApprovalStatusLike>(
  current: T[],
  item: T,
  terminalCache: Map<string, { item: T; at: number }>,
  nowMs: number
): T[] {
  if (!item?.id) return current;
  if (isTerminalApprovalStatus(item.status)) {
    terminalCache.set(item.id, { item, at: nowMs });
  }
  const idx = current.findIndex((a) => a.id === item.id);
  if (idx >= 0) {
    if (
      isTerminalApprovalStatus(current[idx].status) &&
      !isTerminalApprovalStatus(item.status)
    ) {
      return current;
    }
    const next = [...current];
    next[idx] = item;
    return next;
  }
  return [item, ...current];
}

/**
 * Preserves live `needs_input` status across `refreshAll` (`GET /api/v1/agents`) while an
 * interactive TUI permission prompt was positively sighted within the grace window and not
 * yet explicitly cleared — preventing permission cards from disappearing and reappearing.
 */
export function preserveLivePromptOnAgents<T extends AgentStatusLike>(
  incoming: T[],
  sightedAtByAgent: Map<string, number>,
  nowMs: number,
  graceMs = LIVE_PROMPT_STATUS_GRACE_MS
): T[] {
  return incoming.map((ag) => {
    const sightedAt = sightedAtByAgent.get(ag.entity_id);
    if (sightedAt !== undefined && nowMs - sightedAt < graceMs && ag.status !== 'needs_input') {
      return { ...ag, status: 'needs_input' };
    }
    return ag;
  });
}

export function preserveLivePromptOnClawtree<T extends ClawtreeStatusLike>(
  incoming: T[],
  sightedAtByAgent: Map<string, number>,
  nowMs: number,
  graceMs = LIVE_PROMPT_STATUS_GRACE_MS
): T[] {
  return incoming.map((ct) => {
    if (!ct.entity_id) return ct;
    const sightedAt = sightedAtByAgent.get(ct.entity_id);
    if (sightedAt !== undefined && nowMs - sightedAt < graceMs && ct.status !== 'needs_input') {
      return { ...ct, status: 'needs_input' };
    }
    return ct;
  });
}

/**
 * Returns true only when no newer SSE `agent.queue_updated`, ack, or local queue mutation
 * landed while a `/transcript` GET was in flight.
 */
export function shouldApplyTranscriptQueueSnapshot(
  startQueueMutationSeq: number,
  currentQueueMutationSeq: number
): boolean {
  return startQueueMutationSeq === currentQueueMutationSeq;
}

/**
 * Drops already-seen `/api/v1/sync` events that arrived while live SSE had already advanced
 * `lastSeenSeq` past them, preventing stale historical `agent.queue_updated` replays from
 * resurrecting already-sent queued prompts.
 */
export function filterFreshSyncEvents<T extends { seq: number }>(
  events: T[],
  lastSeenSeq: number,
  cursorReset = false
): T[] {
  if (cursorReset) return events;
  return events.filter((ev) => ev.seq > lastSeenSeq);
}

/**
 * Enforces monotonic server event sequence ordering for per-agent queue snapshots coming from
 * SSE (`ev.seq`), `/api/v1/sync` command acks (`ack.seq`), direct REST queue actions (`res.seq`),
 * and `/transcript` (`queue_seq`).
 */
export function shouldAcceptQueueServerSeq(
  incomingSeq: number | null | undefined,
  lastAppliedSeq: number | undefined
): boolean {
  if (typeof incomingSeq !== 'number' || !Number.isFinite(incomingSeq)) {
    return true;
  }
  if (lastAppliedSeq === undefined) {
    return true;
  }
  return incomingSeq >= lastAppliedSeq;
}

/**
 * Strips queue items that were just sent or removed locally (within `ttlMs`) so stale
 * responses from older daemons or federated peers never briefly resurrect a handled item.
 */
export function filterDismissedQueueItems<T extends { id: string }>(
  items: T[],
  dismissedMap: Map<string, number> | undefined,
  nowMs: number,
  ttlMs = DISMISSED_QUEUE_ITEM_TTL_MS
): T[] {
  if (!dismissedMap || dismissedMap.size === 0) {
    return items;
  }
  for (const [id, at] of dismissedMap.entries()) {
    if (nowMs - at > ttlMs) {
      dismissedMap.delete(id);
    }
  }
  if (dismissedMap.size === 0) {
    return items;
  }
  return items.filter((item) => !dismissedMap.has(item.id));
}

export interface OutboxQueueTrayVisibilityInput {
  status: 'queued' | 'in_flight' | 'ambiguous_retry' | 'failed';
  attempts: number;
  queuedAtMs: number;
  isDisconnected: boolean;
  isSyncing: boolean;
  nowMs: number;
}

/**
 * Decides whether a durable outbox prompt entry should appear in the docked Queue Tray.
 * Keeps offline/retrying prompts visible steadily while `syncing`/`in_flight` (preventing
 * mobile strobe flicker on reconnect retries) without flashing healthy instant online sends.
 */
export function shouldShowOutboxEntryInQueueTray(input: OutboxQueueTrayVisibilityInput): boolean {
  if (input.status === 'failed' || input.status === 'ambiguous_retry') {
    return true;
  }
  if (input.isDisconnected) {
    return true;
  }
  if (input.isSyncing && (input.status === 'in_flight' || input.status === 'queued')) {
    if (input.attempts > 1) {
      return true;
    }
    if (
      Number.isFinite(input.queuedAtMs) &&
      input.nowMs - input.queuedAtMs >= OUTBOX_INFLIGHT_STABILITY_MS
    ) {
      return true;
    }
  }
  return false;
}
