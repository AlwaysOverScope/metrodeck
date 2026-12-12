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
 * Sorted by name, which is stable, and findable in a way an opaque id is not. Creation order
 * would arguably read better for a work rail, but the server does not record a `created_at` for
 * agent sessions — only `updated_at` — so it is not available to sort by without a schema change.
 *
 * Sessions started *during* a run still append at the bottom, since they claim the next free slot
 * when they appear. That is the same behaviour as before and the right one: a session you just
 * started should not insert itself into the middle of the list you are looking at.
 */
export function compareSessionSeed(a: SessionSeed, b: SessionSeed): number {
  const byLabel = a.label.localeCompare(b.label, undefined, {
    sensitivity: 'base',
    numeric: true,
  });
  if (byLabel !== 0) return byLabel;
  return a.key < b.key ? -1 : a.key > b.key ? 1 : 0;
}
