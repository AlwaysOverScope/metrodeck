/**
 * Newest `agent.output` event per session, indexed in one pass.
 *
 * The session rail shows "last response" timing for every row, and each row used to find its own
 * event by scanning the shared event log. That is `sessions × log` work, redone whenever the log
 * changes — which is on every server event, including the `agent.output` stream of a session that
 * is actively working. So the rail re-derived itself hardest exactly while the app was busiest.
 *
 * Keyed on `entity_id`, which is how both agent ids and ClawTree names arrive, and resolved by
 * `seq` rather than by position so it does not depend on how the log happens to be sorted.
 */

export interface EventLike {
  seq: number;
  event_type: string;
  entity_id?: string | null;
  created_at: string;
  payload?: unknown;
}

export interface LatestAgentOutput {
  seq: number;
  createdAt: string;
  /** `duration_seconds` from the payload when it is a positive number. */
  durationSeconds: number | null;
}

function readDurationSeconds(payload: unknown): number | null {
  if (!payload || typeof payload !== 'object') return null;
  const raw = (payload as { duration_seconds?: unknown }).duration_seconds;
  return typeof raw === 'number' && raw > 0 ? raw : null;
}

export function indexLatestAgentOutputs(
  events: readonly EventLike[]
): Map<string, LatestAgentOutput> {
  const out = new Map<string, LatestAgentOutput>();
  for (const ev of events) {
    if (ev.event_type !== 'agent.output') continue;
    const id = ev.entity_id;
    if (!id) continue;
    const existing = out.get(id);
    if (existing && existing.seq >= ev.seq) continue;
    out.set(id, {
      seq: ev.seq,
      createdAt: ev.created_at,
      durationSeconds: readDurationSeconds(ev.payload),
    });
  }
  return out;
}

/**
 * The newer of a session's two possible identities.
 *
 * A session can be addressed by its agent `entity_id` or by its ClawTree name, and events can
 * arrive under either, so both are looked up and the later one wins.
 */
export function latestOutputForSession(
  index: ReadonlyMap<string, LatestAgentOutput>,
  keys: readonly (string | null | undefined)[]
): LatestAgentOutput | null {
  let best: LatestAgentOutput | null = null;
  for (const key of keys) {
    if (!key) continue;
    const found = index.get(key);
    if (found && (!best || found.seq > best.seq)) best = found;
  }
  return best;
}
