import { contextPathForSpec, isContextPath } from './specflow.ts';

export interface NoteDeleteEntryLike {
  rel_path: string;
  name: string;
  kind: 'file' | 'folder';
}

export type NoteDeleteKind = 'folder' | 'board' | 'deck' | 'context' | 'note';

export interface NoteDeleteImpact {
  kind: NoteDeleteKind;
  kindLabel: string;
  displayName: string;
  relPath: string;
  nestedFilesCount: number;
  nestedFoldersCount: number;
  hasTwinContext: boolean;
  requiresNameConfirmation: boolean;
  confirmPhrase: string;
}

function normalizePath(p: string): string {
  return (p || '').replace(/\\/g, '/').replace(/^\/+|\/+$/g, '');
}

export function classifyNoteDeleteKind(entry: NoteDeleteEntryLike): NoteDeleteKind {
  if (entry.kind === 'folder') return 'folder';
  const lower = (entry.name || entry.rel_path || '').toLowerCase();
  if (lower.endsWith('.board.json')) return 'board';
  if (lower.endsWith('.deck.json')) return 'deck';
  if (isContextPath(lower)) return 'context';
  return 'note';
}

export function displayNameForNoteDelete(entry: NoteDeleteEntryLike): string {
  const raw = (entry.name || normalizePath(entry.rel_path).split('/').pop() || entry.rel_path).trim();
  if (entry.kind === 'folder') return raw;
  return raw.replace(/\.(board\.json|deck\.json|md|context)$/i, '') || raw;
}

export function kindLabelForNoteDelete(kind: NoteDeleteKind): string {
  switch (kind) {
    case 'folder':
      return 'Folder';
    case 'board':
      return 'Canvas Board';
    case 'deck':
      return 'Presentation';
    case 'context':
      return 'Context File';
    default:
      return 'Note';
  }
}

/**
 * Inspect the vault tree to quantify the exact blast radius of deleting a note, board,
 * context file, or folder. Non-empty folders require typing the folder name to confirm.
 */
export function analyzeNoteDeleteImpact(
  target: NoteDeleteEntryLike,
  allEntries: readonly NoteDeleteEntryLike[]
): NoteDeleteImpact {
  const kind = classifyNoteDeleteKind(target);
  const relPath = normalizePath(target.rel_path);
  const displayName = displayNameForNoteDelete(target);

  let nestedFilesCount = 0;
  let nestedFoldersCount = 0;
  let hasTwinContext = false;

  if (kind === 'folder') {
    const prefix = `${relPath}/`;
    for (const entry of allEntries) {
      const p = normalizePath(entry.rel_path);
      if (!p.startsWith(prefix)) continue;
      if (entry.kind === 'folder') nestedFoldersCount += 1;
      else nestedFilesCount += 1;
    }
  } else if (kind === 'note' || kind === 'board' || kind === 'deck') {
    const twinLower = normalizePath(contextPathForSpec(relPath)).toLowerCase();
    hasTwinContext = allEntries.some(
      (e) => e.kind === 'file' && normalizePath(e.rel_path).toLowerCase() === twinLower
    );
  }

  const requiresNameConfirmation =
    kind === 'folder' && (nestedFilesCount > 0 || nestedFoldersCount > 0);

  return {
    kind,
    kindLabel: kindLabelForNoteDelete(kind),
    displayName,
    relPath,
    nestedFilesCount,
    nestedFoldersCount,
    hasTwinContext,
    requiresNameConfirmation,
    confirmPhrase: displayName,
  };
}

/** Returns true when the user's typed confirmation satisfies the impact's safeguard. */
export function isNoteDeleteConfirmed(impact: NoteDeleteImpact, typedInput: string): boolean {
  if (!impact.requiresNameConfirmation) return true;
  return typedInput.trim() === impact.confirmPhrase.trim();
}
