/**
 * Showing a rename immediately, and putting it back if the save fails.
 *
 * Renaming a session waited for the HTTP round trip before anything on screen changed: the store
 * awaited `api.renameAgent` and only then touched local state, while the modal held a spinner. So
 * the whole latency of the request — plus whatever the daemon's store lock was busy with — was
 * time the reader spent looking at the old name wondering whether the rename had taken.
 *
 * A rename is a safe thing to show first. It changes a label, nothing acts on it, and if the save
 * fails the only correct response is to put the old one back and say so. The risky half of doing
 * that is the putting back, which is why it lives here with tests rather than inline in the store:
 * a rollback that misses one of the three places a session's name is held would leave the UI
 * disagreeing with itself, which is worse than the wait it replaced.
 *
 * A session's name lives in three collections, under two different keys:
 *
 *   - `agents[].name`
 *   - `clawtreeSessions[].nickname`
 *   - `entities[].name`
 */

/** The holders of a session's display name, as far as a rename is concerned. */
export interface RenameTargets {
  agent?: { name?: string } | null;
  clawtree?: { nickname?: string | null } | null;
  entity?: { name?: string } | null;
}

/**
 * What each holder said before, so it can be restored exactly.
 *
 * Wrapped rather than stored bare because a name can legitimately be `undefined`, and a bare
 * `undefined` could not be told apart from "this holder was never captured" — which is the
 * difference between restoring a name and erasing one.
 */
export interface RenameSnapshot {
  agent?: { prev: string | undefined };
  clawtree?: { prev: string | null | undefined };
  entity?: { prev: string | undefined };
}

/**
 * Apply `name` to every holder present, returning what they said before.
 *
 * Absent holders are skipped and left out of the snapshot, so a later revert cannot invent a name
 * for a collection that never had one.
 */
export function applyRename(targets: RenameTargets, name: string): RenameSnapshot {
  const snapshot: RenameSnapshot = {};
  if (targets.agent) {
    snapshot.agent = { prev: targets.agent.name };
    targets.agent.name = name;
  }
  if (targets.clawtree) {
    snapshot.clawtree = { prev: targets.clawtree.nickname };
    targets.clawtree.nickname = name;
  }
  if (targets.entity) {
    snapshot.entity = { prev: targets.entity.name };
    targets.entity.name = name;
  }
  return snapshot;
}

/**
 * Put back exactly what `applyRename` found.
 *
 * Only the holders that were actually changed are touched: restoring a key the snapshot never
 * captured would write `undefined` into a name the rename never owned.
 */
export function revertRename(targets: RenameTargets, snapshot: RenameSnapshot): void {
  if (targets.agent && snapshot.agent) {
    targets.agent.name = snapshot.agent.prev;
  }
  if (targets.clawtree && snapshot.clawtree) {
    targets.clawtree.nickname = snapshot.clawtree.prev;
  }
  if (targets.entity && snapshot.entity) {
    targets.entity.name = snapshot.entity.prev;
  }
}

/**
 * Whether the daemon's saved name differs from what was shown optimistically.
 *
 * The server is free to return something else — deduplicated, trimmed differently, truncated — and
 * when it does, the optimistic name was wrong and has to be corrected rather than left to look
 * accepted.
 */
export function renameNeedsCorrection(shown: string, saved: string | null | undefined): boolean {
  if (!saved) return false;
  return saved !== shown;
}
