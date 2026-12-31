export interface PendingSpawnPromptImage {
  id: string;
  name: string;
  mimeType: string;
  sizeBytes: number;
  dataUrl: string;
}

export interface PendingSpawnPrompt {
  id: string;
  text: string;
  images: PendingSpawnPromptImage[];
  immediate: boolean;
  createdAt: string;
}

export interface PendingSpawnEntry {
  key: string;
  label: string;
  /** Original name requested from the daemon so reconciliation still matches after an early rename. */
  requestedLabel: string;
  /** Latest name chosen by the user while the session was still spinning up. */
  pendingRename?: string | null;
  /** Prompts sent by the user while the session was still spinning up, flushed FIFO once live. */
  pendingPrompts?: PendingSpawnPrompt[];
  /** True once the user deleted/cancelled this placeholder while spin-up was still in flight. */
  markedForDelete?: boolean;
  /** Linked outbox command ID when the spawn fell back to offline durable queueing. */
  commandId?: string | null;
  runtime: string;
  projectId: string | null;
  infraId: string | null;
  hostId?: string;
  sandboxId?: string;
  createdAt: number;
  /** Agent IDs that already existed, so an unnamed new arrival can still be matched. */
  knownAgentIds: Set<string>;
}

export interface AgentLikeForSpawn {
  entity_id: string;
  name?: string | null;
  project_id?: string | null;
}

export interface ResolvedPendingSpawn<T extends AgentLikeForSpawn> {
  pending: PendingSpawnEntry;
  agent: T;
  /** Non-null when the user renamed the placeholder before spin-up completed and the daemon still has a different name. */
  deferredRename: string | null;
}

export interface ReconcilePendingSpawnsResult<T extends AgentLikeForSpawn> {
  remaining: PendingSpawnEntry[];
  resolved: ResolvedPendingSpawn<T>[];
  /** Agents that finished spinning up after the user already marked the placeholder for deletion. */
  autoDelete: ResolvedPendingSpawn<T>[];
  /** Only active (non-deleted) placeholders that timed out waiting for the daemon. */
  expired: PendingSpawnEntry[];
  changed: boolean;
}

export type DirectSpawnResolution<T extends AgentLikeForSpawn> =
  | {
      action: 'resolved';
      pending: PendingSpawnEntry;
      agent: T;
      deferredRename: string | null;
      list: PendingSpawnEntry[];
    }
  | {
      action: 'auto_delete';
      pending: PendingSpawnEntry;
      agent: T;
      list: PendingSpawnEntry[];
    }
  | {
      action: 'already_handled';
      list: PendingSpawnEntry[];
    };

/**
 * Apply an optimistic rename to a still-spinning-up placeholder session.
 * Preserves `requestedLabel` so reconciliation can still match the daemon's newly created agent.
 */
export function applyPendingSpawnRename(
  list: PendingSpawnEntry[],
  key: string,
  nextName: string
): { updated: boolean; list: PendingSpawnEntry[] } {
  const trimmed = nextName.trim();
  if (!trimmed) return { updated: false, list };
  let updated = false;
  const next = list.map((entry) => {
    if (entry.key !== key || entry.markedForDelete) return entry;
    updated = true;
    return {
      ...entry,
      label: trimmed,
      pendingRename: trimmed,
    };
  });
  return { updated, list: updated ? next : list };
}

/**
 * Queue a user prompt (and optional pasted images) onto a still-spinning-up placeholder session
 * so it dispatches automatically in FIFO order the instant the daemon creates the live agent.
 */
export function enqueuePendingSpawnPrompt(
  list: PendingSpawnEntry[],
  key: string,
  prompt: PendingSpawnPrompt
): { updated: boolean; list: PendingSpawnEntry[] } {
  const hasPayload = prompt.text.trim().length > 0 || prompt.images.length > 0;
  if (!hasPayload) return { updated: false, list };
  let updated = false;
  const next = list.map((entry) => {
    if (entry.key !== key || entry.markedForDelete) return entry;
    updated = true;
    return {
      ...entry,
      pendingPrompts: [...(entry.pendingPrompts ?? []), prompt],
    };
  });
  return { updated, list: updated ? next : list };
}

/**
 * Edit the text of a queued prompt attached to a spinning-up placeholder session.
 */
export function updatePendingSpawnPrompt(
  list: PendingSpawnEntry[],
  key: string,
  promptId: string,
  nextText: string
): { updated: boolean; list: PendingSpawnEntry[] } {
  const trimmed = nextText.trim();
  if (!trimmed) return { updated: false, list };
  let updated = false;
  const next = list.map((entry) => {
    if (entry.key !== key || !entry.pendingPrompts?.length) return entry;
    let itemChanged = false;
    const nextPrompts = entry.pendingPrompts.map((p) => {
      if (p.id !== promptId) return p;
      itemChanged = true;
      return { ...p, text: trimmed };
    });
    if (!itemChanged) return entry;
    updated = true;
    return { ...entry, pendingPrompts: nextPrompts };
  });
  return { updated, list: updated ? next : list };
}

/**
 * Remove a queued prompt from a spinning-up placeholder session.
 */
export function removePendingSpawnPrompt(
  list: PendingSpawnEntry[],
  key: string,
  promptId: string
): { updated: boolean; list: PendingSpawnEntry[] } {
  let updated = false;
  const next = list.map((entry) => {
    if (entry.key !== key || !entry.pendingPrompts?.length) return entry;
    const filtered = entry.pendingPrompts.filter((p) => p.id !== promptId);
    if (filtered.length === entry.pendingPrompts.length) return entry;
    updated = true;
    return { ...entry, pendingPrompts: filtered };
  });
  return { updated, list: updated ? next : list };
}

/**
 * Mark a spinning-up placeholder for deletion so it vanishes immediately from the UI rail
 * while retaining enough metadata to automatically shut down the live session if the in-flight
 * spawn finishes on the daemon.
 */
export function markPendingSpawnForDelete(
  list: PendingSpawnEntry[],
  key: string
): { updated: boolean; entry: PendingSpawnEntry | null; list: PendingSpawnEntry[] } {
  let matched: PendingSpawnEntry | null = null;
  const next = list.map((entry) => {
    if (entry.key !== key) return entry;
    matched = { ...entry, markedForDelete: true };
    return matched;
  });
  return {
    updated: matched !== null,
    entry: matched,
    list: matched ? next : list,
  };
}

/**
 * Attach an offline outbox `commandId` to an existing pending-spawn entry.
 */
export function attachPendingSpawnCommandId(
  list: PendingSpawnEntry[],
  key: string,
  commandId: string
): PendingSpawnEntry[] {
  let changed = false;
  const next = list.map((entry) => {
    if (entry.key !== key) return entry;
    changed = true;
    return { ...entry, commandId };
  });
  return changed ? next : list;
}

/**
 * Remove a pending-spawn entry whose linked outbox `commandId` was rejected by the daemon.
 */
export function dropPendingSpawnByCommandId(
  list: PendingSpawnEntry[],
  commandId: string
): { dropped: PendingSpawnEntry | null; list: PendingSpawnEntry[] } {
  const dropped = list.find((entry) => entry.commandId === commandId) ?? null;
  if (!dropped) return { dropped: null, list };
  return {
    dropped,
    list: list.filter((entry) => entry.commandId !== commandId),
  };
}

/**
 * Resolve a placeholder directly when `POST /api/v1/agents` returns the created `AgentSessionSpec`,
 * honoring either an early rename or an early delete requested while the HTTP call was in flight.
 */
export function consumeDirectPendingSpawn<T extends AgentLikeForSpawn>(
  list: PendingSpawnEntry[],
  key: string,
  agent: T
): DirectSpawnResolution<T> {
  const entry = list.find((p) => p.key === key);
  if (!entry) {
    return { action: 'already_handled', list };
  }
  const next = list.filter((p) => p.key !== key);
  if (entry.markedForDelete) {
    return { action: 'auto_delete', pending: entry, agent, list: next };
  }
  const desired = entry.pendingRename?.trim() || null;
  const serverName = (agent.name ?? '').trim();
  const deferredRename = desired && desired !== serverName ? desired : null;
  return { action: 'resolved', pending: entry, agent, deferredRename, list: next };
}

/**
 * Reconcile optimistic pending-spawn placeholders against the live daemon agent list.
 * Matches by original `requestedLabel` (or newly appeared entity_id), surfaces any
 * `deferredRename` chosen while spinning up, and routes any `markedForDelete` matches
 * into `autoDelete` so cancelled spawns are immediately shut down cleanly.
 */
export function reconcilePendingSpawnList<T extends AgentLikeForSpawn>(
  list: PendingSpawnEntry[],
  agents: T[],
  nowMs: number,
  timeoutMs: number
): ReconcilePendingSpawnsResult<T> {
  if (list.length === 0) {
    return { remaining: list, resolved: [], autoDelete: [], expired: [], changed: false };
  }

  const remaining: PendingSpawnEntry[] = [];
  const resolved: ResolvedPendingSpawn<T>[] = [];
  const autoDelete: ResolvedPendingSpawn<T>[] = [];
  const expired: PendingSpawnEntry[] = [];
  const claimed = new Set<string>();
  let changed = false;

  for (const p of list) {
    const sameProject = agents.filter(
      (a) => (a.project_id ?? null) === p.projectId && !claimed.has(a.entity_id)
    );
    const matchName = (p.requestedLabel || p.label).trim();
    const match =
      sameProject.find((a) => (a.name ?? '').trim() === matchName) ??
      sameProject.find((a) => !p.knownAgentIds.has(a.entity_id));

    if (match) {
      claimed.add(match.entity_id);
      changed = true;
      if (p.markedForDelete) {
        autoDelete.push({ pending: p, agent: match, deferredRename: null });
      } else {
        const desired = p.pendingRename?.trim() || null;
        const serverName = (match.name ?? '').trim();
        const deferredRename = desired && desired !== serverName ? desired : null;
        resolved.push({ pending: p, agent: match, deferredRename });
      }
      continue;
    }

    if (nowMs - p.createdAt > timeoutMs) {
      changed = true;
      if (!p.markedForDelete) {
        expired.push(p);
      }
      continue;
    }

    remaining.push(p);
  }

  return { remaining, resolved, autoDelete, expired, changed };
}

/**
 * Returns true when a direct `POST /api/v1/agents` error looks like a client, proxy, or peer
 * timeout where the daemon may still be finishing git worktree setup & session launch in the
 * background. In that case the UI should keep the placeholder alive and poll for arrival instead
 * of dropping it (which made sessions disappear and then reappear minutes later) or re-queuing a
 * duplicate spawn in the offline outbox.
 */
export function isSpawnTimeoutError(err: unknown): boolean {
  if (!err || typeof err !== 'object') return false;
  const e = err as { name?: unknown; message?: unknown; status?: unknown };
  if (e.status === 504 || e.status === 408) return true;
  if (e.name === 'AbortError' || e.name === 'TimeoutError') return true;
  const msg = typeof e.message === 'string' ? e.message.toLowerCase() : '';
  return (
    msg.includes('timed out') ||
    msg.includes('timeout') ||
    msg.includes('aborted') ||
    msg.includes('deadline')
  );
}
