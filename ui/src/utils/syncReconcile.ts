export const TERMINAL_APPROVAL_CACHE_TTL_MS = 30_000;
export const LIVE_PROMPT_STATUS_GRACE_MS = 6_000;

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
