import type { NoteDiffLine, Project, TaskItem } from '../../types/protocol.ts';
import type { SpecFlowState } from '../../types/specflow.ts';

export const SPECFLOW_STATE_REL_PATH = '.specflow/state.json';

export function isForbiddenObjectKey(key: string): boolean {
  return key === '__proto__' || key === 'constructor' || key === 'prototype';
}

function createSafeRecord<T>(): Record<string, T> {
  return Object.create(null) as Record<string, T>;
}

function safeCopyRecord<T>(src: Record<string, T> | null | undefined): Record<string, T> {
  const out = createSafeRecord<T>();
  if (!src || typeof src !== 'object') return out;
  for (const [k, v] of Object.entries(src)) {
    if (isForbiddenObjectKey(k)) continue;
    out[k] = v;
  }
  return out;
}

export interface NotesSnapshotMaps {
  notes: Record<string, Record<string, string>>;
  noteMeta: Record<string, Record<string, string>>;
  noteTombstones: Record<string, Record<string, string>>;
}

export interface NotesMergeResult extends NotesSnapshotMaps {
  changedCount: number;
  changedProjects: string[];
  changedPaths: Array<{ projectId: string; relPath: string }>;
  deletedPaths: Array<{ projectId: string; relPath: string }>;
}

export function isSyncableNotesRelPath(relPath: string): boolean {
  const trimmed = relPath.trim().replace(/^\/+/, '');
  if (!trimmed || trimmed.includes('..') || trimmed.includes('\\') || trimmed.includes('\0')) {
    return false;
  }
  if (trimmed === SPECFLOW_STATE_REL_PATH) return true;
  const segs = trimmed.split('/');
  if (segs.some((seg) => !seg || seg.startsWith('.') || isForbiddenObjectKey(seg))) return false;
  const low = trimmed.toLowerCase();
  return (
    low.endsWith('.md') ||
    low.endsWith('.txt') ||
    low.endsWith('.board.json') ||
    low.endsWith('.deck.json') ||
    low.endsWith('.context')
  );
}

export function normalizeNoteRelPath(raw: string, requireExt: boolean): string {
  const trimmed = raw.trim().replace(/^\/+/, '').replace(/\/+$/, '').replace(/\\/g, '/');
  if (!trimmed) {
    throw new Error('note path must not be empty');
  }
  const parts: string[] = [];
  for (const seg of trimmed.split('/')) {
    if (!seg || seg === '.') continue;
    if (
      seg === '..' ||
      seg === '.git' ||
      seg === '.history' ||
      seg === '.specflow' ||
      isForbiddenObjectKey(seg) ||
      seg.includes('\0')
    ) {
      throw new Error('path traversal or invalid path segment is not permitted');
    }
    parts.push(seg);
  }
  if (parts.length === 0) {
    throw new Error('note path must not be empty');
  }
  let joined = parts.join('/');
  if (requireExt) {
    const low = joined.toLowerCase();
    if (
      !low.endsWith('.md') &&
      !low.endsWith('.board.json') &&
      !low.endsWith('.deck.json') &&
      !low.endsWith('.context')
    ) {
      joined = `${joined}.md`;
    }
  }
  return joined;
}

export function contextPathForSpec(rawSpecPath: string): string {
  const rel = normalizeNoteRelPath(rawSpecPath, true);
  const low = rel.toLowerCase();
  if (low.endsWith('.context')) return rel;
  if (low.endsWith('.board.json')) return `${rel.slice(0, -'.board.json'.length)}.context`;
  if (low.endsWith('.deck.json')) return `${rel.slice(0, -'.deck.json'.length)}.context`;
  if (low.endsWith('.md')) return `${rel.slice(0, -'.md'.length)}.context`;
  if (low.endsWith('.txt')) return `${rel.slice(0, -'.txt'.length)}.context`;
  return `${rel}.context`;
}

function parseIsoMs(iso?: string | null): number | null {
  if (!iso) return null;
  const ms = Date.parse(iso);
  return Number.isFinite(ms) ? ms : null;
}

export function createDefaultSpecFlowState(): SpecFlowState {
  return {
    version: 1,
    schema_version: 1,
    min_reader_version: 1,
    revision: 0,
    updated_at: new Date().toISOString(),
    routing_prefs: {
      router_model: 'auto',
      policy: 'auto_warm',
      pinned_agent_id: null,
      explore_model: 'auto',
      build_model: 'auto',
    },
    agent_meta: {},
    domain_memory: [],
    specs: {},
  };
}

function sanitizeSpecFlowState(state: SpecFlowState): SpecFlowState {
  return {
    ...state,
    agent_meta: safeCopyRecord(state.agent_meta),
    specs: safeCopyRecord(state.specs),
  };
}

/**
 * Revision-guarded semantic merge of `.specflow/state.json` matching Rust `merge_specflow_state_json`.
 * Never lets a lower revision clobber a higher revision, while merging spec maps, comments,
 * and domain memory buckets non-destructively.
 */
export function mergeSpecFlowStateJson(
  localRaw: string | null | undefined,
  remoteRaw: string
): string | null {
  let remote: SpecFlowState;
  try {
    remote = JSON.parse(remoteRaw) as SpecFlowState;
  } catch {
    return null;
  }
  if (!remote || typeof remote !== 'object' || Array.isArray(remote)) return null;
  const cleanRemote = sanitizeSpecFlowState(remote);
  if (!localRaw) return JSON.stringify(cleanRemote, null, 2);

  let local: SpecFlowState;
  try {
    local = JSON.parse(localRaw) as SpecFlowState;
  } catch {
    return JSON.stringify(cleanRemote, null, 2);
  }
  if (!local || typeof local !== 'object' || Array.isArray(local)) {
    return JSON.stringify(cleanRemote, null, 2);
  }
  const cleanLocal = sanitizeSpecFlowState(local);

  const localRev = typeof cleanLocal.revision === 'number' ? cleanLocal.revision : 0;
  const remoteRev = typeof cleanRemote.revision === 'number' ? cleanRemote.revision : 0;
  const base = remoteRev > localRev ? cleanRemote : cleanLocal;
  const other = remoteRev > localRev ? cleanLocal : cleanRemote;

  // Merge specs map (union of spec keys, rejecting reserved prototype keys)
  const baseSpecs = safeCopyRecord(base.specs);
  const otherSpecs = safeCopyRecord(other.specs);
  const mergedSpecs: SpecFlowState['specs'] = createSafeRecord();
  for (const [k, v] of Object.entries(otherSpecs)) {
    mergedSpecs[k] = v;
  }
  for (const [k, v] of Object.entries(baseSpecs)) {
    mergedSpecs[k] = v;
  }
  for (const [specPath, otherSpec] of Object.entries(otherSpecs)) {
    if (isForbiddenObjectKey(specPath)) continue;
    if (!Object.hasOwn(baseSpecs, specPath)) {
      mergedSpecs[specPath] = otherSpec;
      continue;
    }
    const baseSpec = baseSpecs[specPath];
    const commentById = new Map<string, (typeof baseSpec.comments)[number]>();
    for (const c of otherSpec.comments ?? []) commentById.set(c.id, c);
    for (const c of baseSpec.comments ?? []) {
      const prev = commentById.get(c.id);
      if (!prev) {
        commentById.set(c.id, c);
      } else {
        const prevMs = parseIsoMs(prev.updated_at) ?? 0;
        const curMs = parseIsoMs(c.updated_at) ?? 0;
        commentById.set(c.id, curMs >= prevMs ? c : prev);
      }
    }
    const autoById = new Map<string, (typeof baseSpec.auto_updates)[number]>();
    for (const u of otherSpec.auto_updates ?? []) autoById.set(u.id, u);
    for (const u of baseSpec.auto_updates ?? []) autoById.set(u.id, u);

    mergedSpecs[specPath] = {
      ...baseSpec,
      comments: Array.from(commentById.values()).sort(
        (a, b) => (parseIsoMs(b.updated_at) ?? 0) - (parseIsoMs(a.updated_at) ?? 0)
      ),
      auto_updates: Array.from(autoById.values())
        .sort((a, b) => (parseIsoMs(b.at) ?? 0) - (parseIsoMs(a.at) ?? 0))
        .slice(0, 40),
    };
  }

  // Merge domain memory buckets by domain name (case-insensitive)
  const memMap = new Map<string, (typeof base.domain_memory)[number]>();
  for (const m of other.domain_memory ?? []) {
    memMap.set(m.domain.toLowerCase(), { ...m, items: [...(m.items ?? [])] });
  }
  for (const m of base.domain_memory ?? []) {
    const key = m.domain.toLowerCase();
    const existing = memMap.get(key);
    if (!existing) {
      memMap.set(key, { ...m, items: [...(m.items ?? [])] });
    } else {
      const mergedItems = [...(m.items ?? [])];
      for (const item of existing.items) {
        if (!mergedItems.some((x) => x.toLowerCase() === item.toLowerCase())) {
          mergedItems.push(item);
        }
      }
      memMap.set(key, { ...m, items: mergedItems.slice(0, 30) });
    }
  }

  const mergedAgentMeta = safeCopyRecord(other.agent_meta);
  for (const [k, v] of Object.entries(safeCopyRecord(base.agent_meta))) {
    mergedAgentMeta[k] = v;
  }

  const merged: SpecFlowState = {
    ...base,
    revision: Math.max(localRev, remoteRev),
    updated_at:
      (parseIsoMs(cleanRemote.updated_at) ?? 0) > (parseIsoMs(cleanLocal.updated_at) ?? 0)
        ? cleanRemote.updated_at
        : cleanLocal.updated_at,
    agent_meta: mergedAgentMeta,
    domain_memory: Array.from(memMap.values()),
    specs: mergedSpecs,
  };
  return JSON.stringify(merged, null, 2);
}

/**
 * Pure bidirectional Last-Write-Wins merge of client notes, per-file timestamps, and per-note
 * deletion/rename tombstones. Mirrors Rust `cloud_vault::merge_notes_maps` 1:1.
 */
export function mergeNotesSnapshots(
  local: NotesSnapshotMaps,
  remote: Partial<NotesSnapshotMaps>,
  fallbackExportedAt: string
): NotesMergeResult {
  const notes: Record<string, Record<string, string>> = createSafeRecord();
  const noteMeta: Record<string, Record<string, string>> = createSafeRecord();
  const noteTombstones: Record<string, Record<string, string>> = createSafeRecord();

  for (const [pid, files] of Object.entries(local.notes ?? {})) {
    if (isForbiddenObjectKey(pid)) continue;
    notes[pid] = safeCopyRecord(files);
  }
  for (const [pid, meta] of Object.entries(local.noteMeta ?? {})) {
    if (isForbiddenObjectKey(pid)) continue;
    noteMeta[pid] = safeCopyRecord(meta);
  }
  for (const [pid, tombs] of Object.entries(local.noteTombstones ?? {})) {
    if (isForbiddenObjectKey(pid)) continue;
    noteTombstones[pid] = safeCopyRecord(tombs);
  }

  const changedProjectsSet = new Set<string>();
  const changedPaths: Array<{ projectId: string; relPath: string }> = [];
  const deletedPaths: Array<{ projectId: string; relPath: string }> = [];
  let changedCount = 0;

  // 1. Merge per-note deletion tombstones (newest deleted_at wins) & prune older local files.
  for (const [pid, projTombs] of Object.entries(remote.noteTombstones ?? {})) {
    if (isForbiddenObjectKey(pid)) continue;
    if (!Object.hasOwn(noteTombstones, pid)) noteTombstones[pid] = createSafeRecord();
    for (const [rawRel, delAt] of Object.entries(projTombs ?? {})) {
      const trimmed = rawRel.trim().replace(/^\/+/, '');
      if (isForbiddenObjectKey(trimmed) || !isSyncableNotesRelPath(trimmed)) continue;
      const delMs = parseIsoMs(delAt);
      if (delMs === null) continue;
      const curMs = parseIsoMs(
        Object.hasOwn(noteTombstones[pid], trimmed) ? noteTombstones[pid][trimmed] : undefined
      );
      if (curMs === null || delMs > curMs) {
        noteTombstones[pid][trimmed] = delAt;
      }
      const effectiveDelMs = parseIsoMs(noteTombstones[pid][trimmed]) ?? delMs;
      const localMetaMap = Object.hasOwn(noteMeta, pid) ? noteMeta[pid] : undefined;
      const localTsMs = parseIsoMs(
        localMetaMap && Object.hasOwn(localMetaMap, trimmed) ? localMetaMap[trimmed] : undefined
      );
      const localNotesMap = Object.hasOwn(notes, pid) ? notes[pid] : undefined;
      const existsLocally = Boolean(localNotesMap && Object.hasOwn(localNotesMap, trimmed));
      const shouldDelete = existsLocally && (localTsMs === null || effectiveDelMs >= localTsMs);
      if (shouldDelete && localNotesMap) {
        delete localNotesMap[trimmed];
        if (localMetaMap && Object.hasOwn(localMetaMap, trimmed)) {
          delete localMetaMap[trimmed];
        }
        changedCount += 1;
        changedProjectsSet.add(pid);
        deletedPaths.push({ projectId: pid, relPath: trimmed });
      }
    }
  }

  const fallbackMs = parseIsoMs(fallbackExportedAt) ?? Date.now();

  // 2. Merge remote notes & timestamps (respecting tombstones & SpecFlow semantic merge).
  for (const [pid, projFiles] of Object.entries(remote.notes ?? {})) {
    if (isForbiddenObjectKey(pid)) continue;
    if (!Object.hasOwn(notes, pid)) notes[pid] = createSafeRecord();
    if (!Object.hasOwn(noteMeta, pid)) noteMeta[pid] = createSafeRecord();
    const remoteMetaRoot = remote.noteMeta;
    const remoteProjMeta =
      remoteMetaRoot && Object.hasOwn(remoteMetaRoot, pid) ? safeCopyRecord(remoteMetaRoot[pid]) : createSafeRecord<string>();
    const tombs = Object.hasOwn(noteTombstones, pid) ? noteTombstones[pid] : createSafeRecord<string>();

    for (const [rawRel, content] of Object.entries(projFiles ?? {})) {
      if (typeof content !== 'string') continue;
      const trimmed = rawRel.trim().replace(/^\/+/, '');
      if (isForbiddenObjectKey(trimmed) || !isSyncableNotesRelPath(trimmed)) continue;
      const remoteIso =
        (Object.hasOwn(remoteProjMeta, trimmed) && remoteProjMeta[trimmed]) || fallbackExportedAt;
      const remoteMs = parseIsoMs(remoteIso) ?? fallbackMs;

      // Skip if tombstoned at or after this file's timestamp.
      const tombMs = parseIsoMs(Object.hasOwn(tombs, trimmed) ? tombs[trimmed] : undefined);
      if (tombMs !== null && tombMs >= remoteMs) {
        continue;
      }

      if (trimmed === SPECFLOW_STATE_REL_PATH) {
        const localRaw = Object.hasOwn(notes[pid], trimmed) ? notes[pid][trimmed] : undefined;
        const merged = mergeSpecFlowStateJson(localRaw, content);
        if (merged !== null && merged !== localRaw) {
          notes[pid][trimmed] = merged;
          noteMeta[pid][trimmed] = remoteIso;
          changedCount += 1;
          changedProjectsSet.add(pid);
          changedPaths.push({ projectId: pid, relPath: trimmed });
        }
        continue;
      }

      const hasLocal = Object.hasOwn(notes[pid], trimmed);
      const localMs = parseIsoMs(
        Object.hasOwn(noteMeta[pid], trimmed) ? noteMeta[pid][trimmed] : undefined
      );
      if (hasLocal && notes[pid][trimmed] === content) {
        if (localMs === null || remoteMs > localMs) {
          noteMeta[pid][trimmed] = remoteIso;
        }
        continue;
      }

      const shouldWrite =
        !hasLocal || (localMs !== null ? remoteMs > localMs : remoteMs >= fallbackMs);
      if (shouldWrite) {
        notes[pid][trimmed] = content;
        noteMeta[pid][trimmed] = remoteIso;
        changedCount += 1;
        changedProjectsSet.add(pid);
        changedPaths.push({ projectId: pid, relPath: trimmed });
      }
    }
  }

  return {
    notes,
    noteMeta,
    noteTombstones,
    changedCount,
    changedProjects: Array.from(changedProjectsSet),
    changedPaths,
    deletedPaths,
  };
}

export function computeSimpleLineDiff(oldText: string, newText: string): {
  addedLines: number;
  removedLines: number;
  diffLines: NoteDiffLine[];
} {
  const oldLines = oldText ? oldText.replace(/\r\n/g, '\n').split('\n') : [];
  const newLines = newText ? newText.replace(/\r\n/g, '\n').split('\n') : [];
  const diffLines: NoteDiffLine[] = [];
  let addedLines = 0;
  let removedLines = 0;
  const maxLen = Math.max(oldLines.length, newLines.length);
  for (let i = 0; i < maxLen; i += 1) {
    const a = oldLines[i];
    const b = newLines[i];
    if (a !== undefined && b !== undefined && a === b) {
      diffLines.push({ kind: 'same', old_line: i + 1, new_line: i + 1, text: a });
    } else {
      if (a !== undefined) {
        removedLines += 1;
        diffLines.push({ kind: 'del', old_line: i + 1, new_line: null, text: a });
      }
      if (b !== undefined) {
        addedLines += 1;
        diffLines.push({ kind: 'add', old_line: null, new_line: i + 1, text: b });
      }
    }
  }
  return { addedLines, removedLines, diffLines };
}

/**
 * Merges projects returned by the currently connected daemon with projects hydrated from the
 * user's cloud sync bundle so a fresh/unsynced local daemon (e.g. MacBook localhost on first
 * launch) never wipes cloud-synced projects from the UI.
 */
export function mergeDaemonAndCloudProjects(
  daemonProjects: Project[],
  cloudProjects: Project[],
  tombstones: Record<string, string> | null | undefined,
  daemonIsCloudSynced: boolean
): Project[] {
  if (daemonProjects.length === 0 && cloudProjects.length > 0) {
    return cloudProjects.filter((p) => {
      const delMs = parseIsoMs(tombstones?.[p.id]);
      const updMs = parseIsoMs(p.updated_at);
      return delMs === null || (updMs !== null && updMs > delMs);
    });
  }
  if (daemonIsCloudSynced || cloudProjects.length === 0) {
    return daemonProjects;
  }
  const byId = new Map<string, Project>();
  for (const p of daemonProjects) byId.set(p.id, p);
  for (const p of cloudProjects) {
    const delMs = parseIsoMs(tombstones?.[p.id]);
    const updMs = parseIsoMs(p.updated_at);
    if (delMs !== null && (updMs === null || delMs >= updMs)) continue;
    const cur = byId.get(p.id);
    if (!cur) {
      byId.set(p.id, p);
    } else {
      const curMs = parseIsoMs(cur.updated_at);
      if (updMs !== null && (curMs === null || updMs > curMs)) {
        byId.set(p.id, p);
      }
    }
  }
  return Array.from(byId.values());
}

/**
 * Merges tasks returned by the connected daemon with cloud-hydrated tasks when the local daemon
 * has not yet synced with the user's cloud bundle.
 */
export function mergeDaemonAndCloudTasks(
  daemonTasks: TaskItem[],
  cloudTasks: TaskItem[],
  tombstones: Record<string, string> | null | undefined,
  daemonIsCloudSynced: boolean
): TaskItem[] {
  if (daemonTasks.length === 0 && cloudTasks.length > 0) {
    return cloudTasks.filter((t) => {
      const delMs = parseIsoMs(tombstones?.[t.id]);
      const updMs = parseIsoMs(t.updated_at);
      return delMs === null || (updMs !== null && updMs > delMs);
    });
  }
  if (daemonIsCloudSynced || cloudTasks.length === 0) {
    return daemonTasks;
  }
  const byId = new Map<string, TaskItem>();
  for (const t of daemonTasks) byId.set(t.id, t);
  for (const t of cloudTasks) {
    const delMs = parseIsoMs(tombstones?.[t.id]);
    const updMs = parseIsoMs(t.updated_at);
    if (delMs !== null && (updMs === null || delMs >= updMs)) continue;
    const cur = byId.get(t.id);
    if (!cur) {
      byId.set(t.id, t);
    } else {
      const curMs = parseIsoMs(cur.updated_at);
      if (updMs !== null && (curMs === null || updMs > curMs)) {
        byId.set(t.id, t);
      }
    }
  }
  return Array.from(byId.values());
}
