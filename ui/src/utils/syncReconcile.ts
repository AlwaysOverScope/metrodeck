import { infraMatchesServerUrl, type FailoverInfraLike } from './endpointFailover.ts';
import { isActiveUpdateJobState } from './machineUpdateState.ts';

export const TERMINAL_APPROVAL_CACHE_TTL_MS = 30_000;
export const PENDING_APPROVAL_ABSENCE_GRACE_MS = 90_000;
export const LIVE_PROMPT_STATUS_GRACE_MS = 6_000;
export const DISMISSED_QUEUE_ITEM_TTL_MS = 12_000;
export const OUTBOX_INFLIGHT_STABILITY_MS = 1_200;
export const FEDERATED_PEER_WAKE_GRACE_MS = 15_000;
export const FEDERATED_PEER_BOOT_GRACE_MS = 30_000;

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
 * Reconciles a polled full approval list (`pending_only=false`) against both recently observed
 * terminal approvals AND recently observed pending approvals (e.g. `user_question` prompts).
 *
 * Why both directions matter:
 * - Terminal cache prevents an in-flight `refreshAll` from resurrecting an already-answered card.
 * - Pending absence grace prevents a stale peer SWR hit, in-flight `refreshAll` racing ahead of
 *   SSE `approval.created`, or transient peer timeout during a heavy action from wiping a live
 *   question prompt off the screen and making it reappear on the next poll.
 *
 * Because `listApprovals(pending_only=false)` always returns resolved approvals with a terminal
 * status (`approved`/`denied`/`fulfilled`/`cancelled`/`expired`), a genuinely answered question
 * is ALWAYS present in `incoming` with a terminal status and clears immediately.
 */
export function reconcileApprovalsSnapshot<T extends ApprovalStatusLike>(params: {
  incoming: T[];
  existing: T[];
  terminalCache: Map<string, { item: T; at: number }>;
  pendingSeenAt: Map<string, number>;
  nowMs: number;
  terminalTtlMs?: number;
  pendingGraceMs?: number;
}): T[] {
  const {
    incoming,
    existing,
    terminalCache,
    pendingSeenAt,
    nowMs,
    terminalTtlMs = TERMINAL_APPROVAL_CACHE_TTL_MS,
    pendingGraceMs = PENDING_APPROVAL_ABSENCE_GRACE_MS,
  } = params;

  for (const [id, entry] of terminalCache.entries()) {
    if (nowMs - entry.at > terminalTtlMs) {
      terminalCache.delete(id);
    }
  }
  for (const [id, seenAt] of pendingSeenAt.entries()) {
    if (nowMs - seenAt > pendingGraceMs) {
      pendingSeenAt.delete(id);
    }
  }

  const incomingIds = new Set<string>();
  const merged = incoming.map((item) => {
    incomingIds.add(item.id);
    const cachedTerm = terminalCache.get(item.id);
    if (cachedTerm && !isTerminalApprovalStatus(item.status)) {
      pendingSeenAt.delete(item.id);
      return cachedTerm.item;
    }
    if (isTerminalApprovalStatus(item.status)) {
      terminalCache.set(item.id, { item, at: nowMs });
      pendingSeenAt.delete(item.id);
    } else if (item.status === 'pending') {
      pendingSeenAt.set(item.id, nowMs);
    }
    return item;
  });

  // Retain live pending approvals that are completely absent from an incomplete/stale poll
  // within the grace window (never if already terminal locally).
  const retainedPending: T[] = [];
  for (const prev of existing) {
    if (prev.status !== 'pending') continue;
    if (incomingIds.has(prev.id)) continue;
    if (terminalCache.has(prev.id)) {
      pendingSeenAt.delete(prev.id);
      continue;
    }
    const seenAt = pendingSeenAt.get(prev.id);
    if (seenAt !== undefined && nowMs - seenAt <= pendingGraceMs) {
      retainedPending.push(prev);
    }
  }

  return retainedPending.length > 0 ? [...retainedPending, ...merged] : merged;
}

/**
 * Upserts a single approval update from SSE or direct API response without ever regressing
 * an existing terminal approval back to `pending`.
 */
export function mergeApprovalUpsert<T extends ApprovalStatusLike>(
  current: T[],
  item: T,
  terminalCache: Map<string, { item: T; at: number }>,
  nowMs: number,
  pendingSeenAt?: Map<string, number>
): T[] {
  if (!item?.id) return current;
  if (isTerminalApprovalStatus(item.status)) {
    terminalCache.set(item.id, { item, at: nowMs });
    pendingSeenAt?.delete(item.id);
  } else if (item.status === 'pending' && !terminalCache.has(item.id)) {
    pendingSeenAt?.set(item.id, nowMs);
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
  if (terminalCache.has(item.id) && !isTerminalApprovalStatus(item.status)) {
    return current;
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
  isStranded?: boolean;
  /**
   * When explicitly `false`, this outbox entry has no optimistic bubble in `localPendingPrompts`
   * (e.g. it was queued while offline/reconnecting), so it must stay calmly in the Queue Tray
   * while `isSyncing` retries instead of jumping into the chat feed and back on every retry cycle.
   */
  hasLocalPendingBubble?: boolean;
}

/**
 * Decides whether a durable outbox prompt entry should appear in the docked Queue Tray.
 * Keeps offline/retrying prompts visible steadily while `syncing`/`in_flight` (preventing
 * mobile strobe flicker on reconnect retries) without flashing healthy instant online sends.
 * Also surfaces stranded entries recorded against a different server origin so the user can
 * see why they are not flushing and explicitly discard them.
 */
export function shouldShowOutboxEntryInQueueTray(input: OutboxQueueTrayVisibilityInput): boolean {
  if (input.isStranded) {
    return true;
  }
  if (input.status === 'failed' || input.status === 'ambiguous_retry') {
    return true;
  }
  if (input.isDisconnected) {
    return true;
  }
  if (input.isSyncing && (input.status === 'in_flight' || input.status === 'queued')) {
    if (input.hasLocalPendingBubble === false) {
      return true;
    }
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

export interface OutboxEntryLike {
  command: { command_id: string };
  status: 'queued' | 'in_flight' | 'ambiguous_retry' | 'failed';
  serverOrigin?: string;
  lastError?: string;
}

function normalizeOutboxOrigin(url?: string | null): string {
  return (url ?? '').trim().replace(/\/+$/, '').toLowerCase();
}

/**
 * Returns true when an outbox entry is bound to a specific server origin that differs
 * from the currently active server URL AND does not belong to the same logical machine
 * (e.g. LAN <-> Tailscale failover for a shared ManagedInfra).
 *
 * Commands for the SAME logical machine flush seamlessly across LAN <-> Tailscale failovers;
 * commands for a genuinely different machine remain stranded and are surfaced for explicit discard.
 */
export function isOutboxEntryStranded(
  entry: Pick<OutboxEntryLike, 'serverOrigin'>,
  activeServerUrl?: string | null,
  knownInfras?: readonly FailoverInfraLike[]
): boolean {
  const entryOrigin = normalizeOutboxOrigin(entry.serverOrigin);
  const activeOrigin = normalizeOutboxOrigin(activeServerUrl);
  if (!entryOrigin || !activeOrigin) {
    return false;
  }
  if (entryOrigin === activeOrigin) {
    return false;
  }
  if (knownInfras && knownInfras.length > 0) {
    const sameMachine = knownInfras.some(
      (inf) =>
        infraMatchesServerUrl(inf, entryOrigin) &&
        infraMatchesServerUrl(inf, activeOrigin)
    );
    if (sameMachine) {
      return false;
    }
  }
  return true;
}

export function formatOutboxOriginHost(origin?: string | null): string {
  const clean = (origin ?? '').trim().replace(/\/+$/, '');
  if (!clean) return '';
  return clean.replace(/^https?:\/\//i, '');
}

/**
 * Selects the outbox entries eligible to flush to `activeServerUrl`.
 * Allows LAN <-> Tailscale failover for the same logical machine when `knownInfras` is provided,
 * while never including entries recorded against a different daemon.
 */
export function filterDeliverableOutboxEntries<T extends OutboxEntryLike>(
  outbox: readonly T[],
  activeServerUrl?: string | null,
  knownInfras?: readonly FailoverInfraLike[]
): T[] {
  return outbox.filter(
    (e) =>
      (e.status === 'queued' || e.status === 'ambiguous_retry') &&
      !isOutboxEntryStranded(e, activeServerUrl, knownInfras)
  );
}

/**
 * Returns true when any `ambiguous_retry` entry belongs to the active server (or same logical machine).
 * Stranded entries from a different server must not lock the active connection into
 * the `ambiguous_retry` / "Verifying" state.
 */
export function hasActiveServerAmbiguousOutbox<T extends OutboxEntryLike>(
  outbox: readonly T[],
  activeServerUrl?: string | null,
  knownInfras?: readonly FailoverInfraLike[]
): boolean {
  return outbox.some(
    (e) => e.status === 'ambiguous_retry' && !isOutboxEntryStranded(e, activeServerUrl, knownInfras)
  );
}

/**
 * Transitions any `in_flight` entries back to `ambiguous_retry` (e.g. after an aborted
 * `forceReconnectNow` or mid-flight network error) so the next flush can safely retry them
 * with their original idempotency key instead of stranding them in `in_flight`.
 */
export function demoteInFlightToAmbiguous<T extends OutboxEntryLike>(outbox: T[]): T[] {
  const demoted: T[] = [];
  for (const item of outbox) {
    if (item.status === 'in_flight') {
      item.status = 'ambiguous_retry';
      demoted.push(item);
    }
  }
  return demoted;
}

/**
 * After `/api/v1/sync` returns HTTP 200 and processes `resp.acks`, any sent command still
 * marked `in_flight` was omitted from `resp.acks`. Demote it to `ambiguous_retry` with a
 * diagnostic note instead of leaving it permanently stuck in `in_flight`.
 */
export function reconcileUnacknowledgedInFlight<T extends OutboxEntryLike>(
  outbox: T[],
  sentCommandIds: ReadonlySet<string>
): T[] {
  if (sentCommandIds.size === 0) return [];
  const unacked: T[] = [];
  for (const item of outbox) {
    if (item.status === 'in_flight' && sentCommandIds.has(item.command.command_id)) {
      item.status = 'ambiguous_retry';
      item.lastError =
        item.lastError || 'Server response did not acknowledge this command — retrying safely';
      unacked.push(item);
    }
  }
  return unacked;
}

export interface PeerAgentLike {
  entity_id: string;
  infra_id?: string | null;
  project_id?: string | null;
}

export interface PeerInfraHealthLike {
  id: string;
  health?: string | null;
  metadata?: Record<string, string> | null;
}

export const RECENTLY_SPAWNED_AGENT_GRACE_MS = 45_000;

/**
 * Retains cached federated peer sessions when `GET /api/v1/agents` omits ALL sessions for a
 * remote `infra_id` whose health is `offline`/`unknown`, whose `metadata.update_state` is
 * `'updating'`, or during the wake/boot grace windows — and retains any locally spawned session
 * within `RECENTLY_SPAWNED_AGENT_GRACE_MS` even when a stale peer SWR snapshot still contains
 * other sessions from the same host — as long as no explicit `agent.shutdown` or
 * `project.deleted` event removed them.
 * Keeps `selectedKey` sticky and prevents overwriting IndexedDB during brief restarts or wakes.
 */
export function reconcileFederatedPeerAgents<T extends PeerAgentLike>(opts: {
  incoming: readonly T[];
  existing: readonly T[];
  managedInfras: readonly PeerInfraHealthLike[];
  selfMachineInfraId?: string | null;
  explicitlyRemovedAgentIds?: ReadonlySet<string>;
  explicitlyDeletedProjectIds?: ReadonlySet<string>;
  recentlySpawnedAgents?: ReadonlyMap<string, number>;
  nowMs?: number;
  recentlySpawnedGraceMs?: number;
  inWakeGraceWindow?: boolean;
  inBootGraceWindow?: boolean;
}): T[] {
  const incomingIds = new Set(opts.incoming.map((a) => a.entity_id));
  const incomingInfraIds = new Set(
    opts.incoming
      .map((a) => a.infra_id?.trim())
      .filter((id): id is string => Boolean(id))
  );
  const healthByInfra = new Map<string, string>();
  const updatingInfraIds = new Set<string>();
  for (const inf of opts.managedInfras) {
    if (!inf.id) continue;
    healthByInfra.set(inf.id, inf.health ?? 'unknown');
    if (isActiveUpdateJobState(inf.metadata?.update_state)) {
      updatingInfraIds.add(inf.id);
    }
  }
  const selfId = opts.selfMachineInfraId?.trim() || null;
  const nowMs = opts.nowMs ?? Date.now();
  const spawnGraceMs = opts.recentlySpawnedGraceMs ?? RECENTLY_SPAWNED_AGENT_GRACE_MS;

  const retained: T[] = [];
  for (const prev of opts.existing) {
    if (incomingIds.has(prev.entity_id)) continue;
    if (opts.explicitlyRemovedAgentIds?.has(prev.entity_id)) continue;
    if (prev.project_id && opts.explicitlyDeletedProjectIds?.has(prev.project_id)) continue;
    const spawnedAt = opts.recentlySpawnedAgents?.get(prev.entity_id);
    if (spawnedAt !== undefined && nowMs - spawnedAt < spawnGraceMs) {
      retained.push(prev);
      continue;
    }
    const peerId = prev.infra_id?.trim() || null;
    if (!peerId || peerId === 'local-pc' || (selfId && peerId === selfId)) continue;
    if (incomingInfraIds.has(peerId)) continue;
    const health = healthByInfra.get(peerId) ?? 'unknown';
    const peerUnavailable = health === 'offline' || health === 'unknown';
    const peerUpdating = updatingInfraIds.has(peerId);
    if (peerUnavailable || peerUpdating || opts.inWakeGraceWindow || opts.inBootGraceWindow) {
      retained.push(prev);
    }
  }
  return retained.length > 0 ? [...opts.incoming, ...retained] : [...opts.incoming];
}

function parseIsoMsSafe(iso?: string | null): number | null {
  if (!iso) return null;
  const ms = Date.parse(iso);
  return Number.isFinite(ms) ? ms : null;
}

/**
 * Pure LWW + tombstone merge for synced projects/tasks across devices and Google Drive bundles.
 * Never resurrects a tombstoned item unless its `updated_at` is strictly newer than the tombstone,
 * and never overwrites another device's items on a fresh desktop boot.
 */
export function mergeLwwEntitiesWithTombstones<
  T extends { id: string; updated_at?: string | null },
>(
  localItems: readonly T[],
  remoteItems: readonly T[] | null | undefined,
  tombstones?: Record<string, string> | null
): T[] {
  const byId = new Map<string, T>();
  const isTombstoned = (item: T): boolean => {
    const tombMs = parseIsoMsSafe(tombstones?.[item.id]);
    if (tombMs === null) return false;
    const updMs = parseIsoMsSafe(item.updated_at);
    return updMs === null || tombMs >= updMs;
  };
  const upsert = (item: T) => {
    if (!item?.id || isTombstoned(item)) return;
    const cur = byId.get(item.id);
    if (!cur) {
      byId.set(item.id, item);
      return;
    }
    const curMs = parseIsoMsSafe(cur.updated_at);
    const nextMs = parseIsoMsSafe(item.updated_at);
    if (nextMs !== null && (curMs === null || nextMs > curMs)) {
      byId.set(item.id, item);
    }
  };
  for (const item of localItems) upsert(item);
  for (const item of remoteItems ?? []) upsert(item);
  return Array.from(byId.values());
}
