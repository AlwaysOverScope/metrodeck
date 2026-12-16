/**
 * Whether a session list reorders itself as statuses change.
 *
 * Sorting by status means a session jumps to the top the moment it starts working or asks for
 * input, and drops back when it goes idle — so rows move under the pointer and the list never
 * looks the same twice. The rail already holds each session in the slot it first appeared in; the
 * Fleet list did not, and this makes the choice explicit and shared rather than per-view.
 *
 * Status stays legible without moving anything: every row carries a coloured dot and a state
 * label. Reordering is a convenience for triage, not the only way to see what is happening.
 */

/**
 * Lower sorts first: the states that want attention, then the ones that are busy, then the rest.
 *
 * Tolerant of statuses outside `ClawtreeStatus` — views also pass raw entity statuses like
 * `provisioning` and `error`, and an unknown one must sort last rather than ahead of everything
 * by scoring `undefined`.
 */
export function sessionStatusRank(status: string | null | undefined): number {
  switch ((status ?? '').trim().toLowerCase()) {
    case 'needs_input':
      return 0;
    case 'error':
    case 'degraded':
      return 1;
    case 'working':
    case 'provisioning':
      return 2;
    case 'waiting_on_subagents':
      return 3;
    case 'idle':
      return 4;
    default:
      return 5;
  }
}

/** Comparator for status alone. `0` means "same rank — fall through to your own tiebreak". */
export function compareSessionStatus(
  a: string | null | undefined,
  b: string | null | undefined
): number {
  return sessionStatusRank(a) - sessionStatusRank(b);
}

/**
 * Whether session lists should reorder by status, given whatever was in stored settings.
 *
 * Defaults to OFF for anything that is not an explicit `true`: a list that holds still is the
 * behaviour to fall back to, because the failure mode of the alternative is clicking the wrong
 * session when a row moves as you reach for it.
 */
export function resolveSortSessionsByStatus(stored: unknown): boolean {
  return stored === true;
}

/**
 * A session as the first-seen ordering pass sees it.
 *
 * `key` is required because it is the tiebreak of last resort: the comparator has to be a total
 * order, or the engine's choice of sort algorithm becomes visible as a wobble between runs.
 */
export interface SessionSeed {
  key: string;
  label: string;
  /** ISO timestamp from the daemon. Absent for sessions created before it recorded one. */
  createdAt?: string | null;
}

/**
 * Order in which sessions claim their permanent slot in the rail.
 *
 * The rail keeps each session in the slot it was first seen in, which holds it still while you
 * work. But "first seen" was whatever order the API returned, and that is
 * `ORDER BY updated_at DESC` — and `updated_at` is rewritten on every status change. So the seed
 * was different on every launch: the list held still within a session and shuffled between them,
 * which is exactly as disorienting as reordering live, just harder to catch in the act.
 *
 * Creation order, oldest first. Ascending is the consistent direction rather than merely a
 * choice: a session created later gets the next free slot and lands at the bottom, so the rail
 * reads oldest-to-newest whether a session was there at load or started five minutes ago.
 *
 * A missing timestamp means the session predates the daemon recording one, so it sorts as OLDER
 * than anything with a timestamp — which is what it is. That keeps one coherent order during the
 * changeover rather than two groups, and needs no invented creation time backfilled from
 * `updated_at`, a value that has already churned.
 */
export function compareSessionSeed(a: SessionSeed, b: SessionSeed): number {
  const aTime = parseSeedTime(a.createdAt);
  const bTime = parseSeedTime(b.createdAt);

  if (aTime !== bTime) {
    if (aTime === null) return -1;
    if (bTime === null) return 1;
    return aTime - bTime;
  }

  // Same instant, or both unknown. Names keep the legacy sessions in a findable order and settle
  // the two-sessions-in-one-millisecond case.
  const byLabel = a.label.localeCompare(b.label, undefined, {
    sensitivity: 'base',
    numeric: true,
  });
  if (byLabel !== 0) return byLabel;
  return a.key < b.key ? -1 : a.key > b.key ? 1 : 0;
}

/** `null` for anything unusable, so a malformed timestamp is treated as unknown, not as 1970. */
function parseSeedTime(raw: string | null | undefined): number | null {
  if (!raw) return null;
  const ms = Date.parse(raw);
  return Number.isFinite(ms) ? ms : null;
}

/**
 * A manual rail order, laid over the creation-order seed above.
 *
 * The rail holds each session in the slot it first appeared in, which keeps rows still but gives
 * no say in where they sit. Dragging one to a new position records an explicit order for the keys
 * involved; everything else keeps falling back to the seed.
 *
 * Sessions with no recorded position sort *after* the ordered ones. That matches what the seed
 * already does — creation ascending, so the newest is at the bottom — rather than dropping a
 * freshly spawned session into the middle of an arrangement someone made on purpose.
 */

/** Compare two keys against a recorded order. Returns `null` when the order has nothing to say. */
export function compareManualOrder(
  manualOrder: readonly string[],
  aKey: string,
  bKey: string
): number | null {
  const ia = manualOrder.indexOf(aKey);
  const ib = manualOrder.indexOf(bKey);
  if (ia >= 0 && ib >= 0) return ia - ib;
  // One side was placed deliberately and the other was not, so the placed one keeps its slot
  // above the unplaced remainder.
  if (ia >= 0) return -1;
  if (ib >= 0) return 1;
  return null;
}

/**
 * Move `movedKey` to sit where `targetKey` is, returning the new order.
 *
 * Takes the keys currently on screen so the recorded order is always a real arrangement of real
 * rows rather than an accumulation of everything ever seen.
 */
export function reorderSessionKeys(
  visibleKeys: readonly string[],
  movedKey: string,
  targetKey: string
): string[] {
  const from = visibleKeys.indexOf(movedKey);
  const to = visibleKeys.indexOf(targetKey);
  if (from < 0 || to < 0) return [...visibleKeys];
  const next = [...visibleKeys];
  next.splice(from, 1);
  // `to` is already right in both directions once the dragged row is gone: dragging downward
  // shifts the target down one, so landing *after* it is the same index; dragging upward leaves
  // the target where it was, so landing *before* it is that index too. Dropping a row on itself
  // needs no special case either — removing and reinserting at the same index is inert.
  next.splice(to, 0, movedKey);
  return next;
}

/**
 * Drop keys that are no longer on screen.
 *
 * A recorded order that keeps every session ever closed would slowly fill with keys that mean
 * nothing, and a recycled key would inherit a stranger's slot.
 */
export function pruneManualOrder(
  manualOrder: readonly string[],
  visibleKeys: readonly string[]
): string[] {
  const live = new Set(visibleKeys);
  return manualOrder.filter((k) => live.has(k));
}
