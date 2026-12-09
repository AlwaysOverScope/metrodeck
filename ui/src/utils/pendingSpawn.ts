export interface PendingSpawnEntry {
  key: string;
  label: string;
  /** Original name requested from the daemon so reconciliation still matches after an early rename. */
  requestedLabel: string;
  /** Latest name chosen by the user while the session was still spinning up. */
  pendingRename?: string | null;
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
  expired: PendingSpawnEntry[];
  changed: boolean;
}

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
    if (entry.key !== key) return entry;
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
 * Reconcile optimistic pending-spawn placeholders against the live daemon agent list.
 * Matches by original `requestedLabel` (or newly appeared entity_id) and surfaces any
 * `deferredRename` chosen while the session was spinning up.
 */
export function reconcilePendingSpawnList<T extends AgentLikeForSpawn>(
  list: PendingSpawnEntry[],
  agents: T[],
  nowMs: number,
  timeoutMs: number
): ReconcilePendingSpawnsResult<T> {
  if (list.length === 0) {
    return { remaining: list, resolved: [], expired: [], changed: false };
  }

  const remaining: PendingSpawnEntry[] = [];
  const resolved: ResolvedPendingSpawn<T>[] = [];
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
      const desired = p.pendingRename?.trim() || null;
      const serverName = (match.name ?? '').trim();
      const deferredRename = desired && desired !== serverName ? desired : null;
      resolved.push({ pending: p, agent: match, deferredRename });
      continue;
    }

    if (nowMs - p.createdAt > timeoutMs) {
      changed = true;
      expired.push(p);
      continue;
    }

    remaining.push(p);
  }

  return { remaining, resolved, expired, changed };
}
