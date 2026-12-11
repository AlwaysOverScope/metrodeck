/**
 * Which note to open when a project's note tree loads.
 *
 * Switching project left `activeSpecPath` pointing at the previous project's note, which is not
 * in the new project's tree — so the fallback fired and you landed on `Scratchpad.md` every time,
 * losing whatever you had open in that project.
 *
 * Kept pure because the ordering of the fallbacks is the whole substance, and getting it wrong
 * either discards a valid selection or opens a note that does not exist.
 */

/** The note the app opens when a project has no history and no obvious choice. */
export const DEFAULT_NOTE_FILENAME = 'scratchpad.md';

export interface NoteSelectionInput {
  /** Path currently open, which may belong to the project just switched away from. */
  currentPath?: string | null;
  /** Path this project was last on, if any. */
  rememberedPath?: string | null;
  /** Selectable notes in the project — already filtered of archived and twin `.context` files. */
  availablePaths: readonly string[];
  /**
   * Whether the tree came from the server. Before it has, an unknown path may simply not have
   * loaded yet, and discarding the selection would flash a different note and then correct.
   */
  treeLoadedFromServer: boolean;
}

/**
 * `null` means nothing can be opened. Otherwise the path to open.
 *
 * Preference order, and each step is a case that went wrong without it:
 *
 * 1. the path already open, when it is still valid — re-selecting is not a reason to move you;
 * 2. the path this project was last on, which is the fix: it survives a round trip to another
 *    project and back;
 * 3. `Scratchpad.md`, the conventional landing note;
 * 4. the first note available;
 * 5. nothing.
 */
export function pickActiveNotePath({
  currentPath,
  rememberedPath,
  availablePaths,
  treeLoadedFromServer,
}: NoteSelectionInput): string | null {
  const available = new Set(availablePaths);
  const current = (currentPath ?? '').trim();

  // An unverified tree cannot disprove the current selection, so keep it rather than flashing.
  if (current && (!treeLoadedFromServer || available.has(current))) {
    return current;
  }

  const remembered = (rememberedPath ?? '').trim();
  if (remembered && available.has(remembered)) {
    return remembered;
  }

  const scratchpad = availablePaths.find(
    (p) => p.toLowerCase() === DEFAULT_NOTE_FILENAME
  );
  return scratchpad ?? availablePaths[0] ?? null;
}
