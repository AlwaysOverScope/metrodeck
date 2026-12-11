import type {
  NoteFileResponse,
  NoteHistoryResponse,
  NoteTreeEntry,
  NoteVersionItem,
  NotesTreeResponse,
  SetupSyncBundle,
} from '../../types/protocol.ts';
import type {
  SpecFlowCommentCard,
  SpecFlowCommentMutationRequest,
  SpecFlowContextResponse,
  SpecFlowContextWriteRequest,
  SpecFlowDomainMemory,
  SpecFlowMemorySaveRequest,
  SpecFlowState,
  SpecFlowStateResponse,
} from '../../types/specflow.ts';
import {
  SPECFLOW_STATE_REL_PATH,
  computeSimpleLineDiff,
  contextPathForSpec,
  createDefaultSpecFlowState,
  isForbiddenObjectKey,
  mergeNotesSnapshots,
  normalizeNoteRelPath,
  type NotesMergeResult,
} from './mergeBundle.ts';

export interface ClientVaultKVBackend {
  getMetaValue<T = unknown>(key: string): Promise<T | null>;
  setMetaValue(key: string, value: unknown): Promise<void>;
  deleteMetaValue?(key: string): Promise<void>;
}

let registeredKvBackend: ClientVaultKVBackend | null = null;

export function setClientVaultKVBackend(backend: ClientVaultKVBackend | null): void {
  registeredKvBackend = backend;
}

const VAULT_STORAGE_PREFIX = 'ae_client_notes_vault_v1:';
const GLOBAL_PROJECT_KEY = '__global__';
const MAX_LOCAL_VERSIONS_PER_NOTE = 50;

interface StoredNoteVersion {
  version: number;
  version_id: string;
  rel_path: string;
  created_at: string;
  author_kind: string;
  author_label: string;
  session_id?: string | null;
  runtime?: string | null;
  summary: string;
  added_lines: number;
  removed_lines: number;
  content: string;
}

interface PersistedClientVault {
  schemaVersion: number;
  scopeKey: string;
  notes: Record<string, Record<string, string>>;
  noteMeta: Record<string, Record<string, string>>;
  noteTombstones: Record<string, Record<string, string>>;
  folders: Record<string, string[]>;
  versions: Record<string, Record<string, StoredNoteVersion[]>>;
  updatedAt: string;
}

export interface ClientNoteConflictError extends Error {
  status: number;
  conflict: true;
  rel_path: string;
  current_version: number;
  base_version: number;
  current_content: string;
  latest_author_label?: string | null;
}

export interface ClientSpecFlowConflictError extends Error {
  status: number;
  conflict: true;
  current_revision: number;
  base_revision: number;
  state: SpecFlowState;
}

export interface ClientVaultChangeEvent {
  source: 'local' | 'remote';
  projectId: string | null;
  kind: 'file' | 'tree' | 'specflow' | 'merge';
  relPath?: string;
}

type VaultListener = (event: ClientVaultChangeEvent) => void;

function createSafeMap<T>(): Record<string, T> {
  return Object.create(null) as Record<string, T>;
}

function sanitizeFlatMap<T>(src: Record<string, T> | null | undefined): Record<string, T> {
  const out = createSafeMap<T>();
  if (!src || typeof src !== 'object') return out;
  for (const [k, v] of Object.entries(src)) {
    if (isForbiddenObjectKey(k)) continue;
    out[k] = v;
  }
  return out;
}

function sanitizeNestedMap<T>(
  src: Record<string, Record<string, T>> | null | undefined
): Record<string, Record<string, T>> {
  const out = createSafeMap<Record<string, T>>();
  if (!src || typeof src !== 'object') return out;
  for (const [pid, inner] of Object.entries(src)) {
    if (isForbiddenObjectKey(pid)) continue;
    out[pid] = sanitizeFlatMap(inner);
  }
  return out;
}

function projectKey(projectId?: string | null): string {
  const trimmed = (projectId ?? '').trim();
  if (trimmed && isForbiddenObjectKey(trimmed)) {
    throw new Error(`invalid project identifier '${trimmed}'`);
  }
  return trimmed || GLOBAL_PROJECT_KEY;
}

function makeUuid(prefix: string): string {
  const rand =
    typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
      ? crypto.randomUUID().replace(/-/g, '')
      : `${Date.now().toString(36)}${Math.random().toString(36).slice(2, 10)}`;
  return `${prefix}-${rand}`;
}

function emptyVault(scopeKey: string): PersistedClientVault {
  return {
    schemaVersion: 1,
    scopeKey,
    notes: createSafeMap(),
    noteMeta: createSafeMap(),
    noteTombstones: createSafeMap(),
    folders: createSafeMap(),
    versions: createSafeMap(),
    updatedAt: new Date().toISOString(),
  };
}

function addParentFolders(path: string, out: Set<string>, includeSelf: boolean): void {
  const parts = path.split('/').filter(Boolean);
  const limit = includeSelf ? parts.length : Math.max(0, parts.length - 1);
  let cur = '';
  for (let i = 0; i < limit; i += 1) {
    cur = cur ? `${cur}/${parts[i]}` : parts[i];
    out.add(cur);
  }
}

/**
 * Client-owned notes, FigJam boards, twin `.context`, and SpecFlow vault.
 *
 * Lives persistently on each client machine (Android, Windows Desktop, Mac) via IndexedDB
 * (with localStorage mirror fallback) and syncs across devices through whichever
 * `CloudSyncProvider` is active (Google Drive today; Apple iCloud / CloudKit / S3 later).
 */
export class ClientNotesVault {
  private scopeKey = 'default';
  private data: PersistedClientVault = emptyVault('default');
  private hydratedScope: string | null = null;
  private changeListeners = new Set<VaultListener>();
  private localMutationListeners = new Set<(reason: string) => void>();

  private storageKey(scope: string): string {
    return `${VAULT_STORAGE_PREFIX}${scope}`;
  }

  onChange(listener: VaultListener): () => void {
    this.changeListeners.add(listener);
    return () => this.changeListeners.delete(listener);
  }

  onLocalMutation(listener: (reason: string) => void): () => void {
    this.localMutationListeners.add(listener);
    return () => this.localMutationListeners.delete(listener);
  }

  private emitChange(event: ClientVaultChangeEvent): void {
    for (const listener of this.changeListeners) {
      try {
        listener(event);
      } catch {
        // ignore listener errors
      }
    }
  }

  private emitLocalMutation(reason: string): void {
    for (const listener of this.localMutationListeners) {
      try {
        listener(reason);
      } catch {
        // ignore listener errors
      }
    }
  }

  async ensureHydrated(scopeKey?: string | null): Promise<void> {
    const cleanScope = (scopeKey ?? '').trim().toLowerCase() || 'default';
    if (this.hydratedScope === cleanScope) return;
    this.scopeKey = cleanScope;
    const key = this.storageKey(cleanScope);

    let loaded: PersistedClientVault | null = null;
    if (registeredKvBackend) {
      try {
        loaded = await registeredKvBackend.getMetaValue<PersistedClientVault>(key);
      } catch {
        loaded = null;
      }
    }
    if (!loaded && typeof localStorage !== 'undefined') {
      try {
        const raw = localStorage.getItem(key);
        if (raw) {
          loaded = JSON.parse(raw) as PersistedClientVault;
        }
      } catch {
        loaded = null;
      }
    }

    if (loaded && typeof loaded === 'object' && loaded.notes && typeof loaded.notes === 'object') {
      this.data = {
        schemaVersion: 1,
        scopeKey: cleanScope,
        notes: sanitizeNestedMap(loaded.notes),
        noteMeta: sanitizeNestedMap(loaded.noteMeta),
        noteTombstones: sanitizeNestedMap(loaded.noteTombstones),
        folders: sanitizeFlatMap(loaded.folders),
        versions: sanitizeNestedMap(loaded.versions),
        updatedAt: loaded.updatedAt ?? new Date().toISOString(),
      };
    } else {
      this.data = emptyVault(cleanScope);
    }
    this.hydratedScope = cleanScope;
  }

  /** Reset in-memory state (used on sign-out or tests). Does not delete cloud copies. */
  resetMemory(scopeKey = 'default'): void {
    this.scopeKey = scopeKey;
    this.hydratedScope = null;
    this.data = emptyVault(scopeKey);
  }

  /**
   * Explicitly wipes locally persisted plaintext notes/SpecFlow state from localStorage &
   * IndexedDB on sign-out so notes do not linger on shared devices. Cloud copies are untouched.
   */
  async purgePersistedAccount(scopeKey?: string | null): Promise<void> {
    const scopesToClear = new Set<string>();
    const requested = (scopeKey ?? '').trim().toLowerCase();
    if (requested) scopesToClear.add(requested);
    if (this.scopeKey) scopesToClear.add(this.scopeKey);
    if (this.hydratedScope) scopesToClear.add(this.hydratedScope);
    scopesToClear.add('default');

    if (typeof localStorage !== 'undefined') {
      try {
        for (const s of scopesToClear) {
          localStorage.removeItem(this.storageKey(s));
        }
        if (!requested) {
          for (let i = localStorage.length - 1; i >= 0; i -= 1) {
            const k = localStorage.key(i);
            if (k && k.startsWith(VAULT_STORAGE_PREFIX)) {
              localStorage.removeItem(k);
            }
          }
        }
      } catch {
        // ignore storage errors
      }
    }

    if (registeredKvBackend?.deleteMetaValue) {
      for (const s of scopesToClear) {
        await registeredKvBackend.deleteMetaValue(this.storageKey(s)).catch(() => {});
      }
    } else if (registeredKvBackend) {
      for (const s of scopesToClear) {
        await registeredKvBackend.setMetaValue(this.storageKey(s), null).catch(() => {});
      }
    }

    this.resetMemory('default');
  }

  private persist(): void {
    this.data.updatedAt = new Date().toISOString();
    const key = this.storageKey(this.scopeKey);
    if (registeredKvBackend) {
      void registeredKvBackend.setMetaValue(key, this.data).catch(() => {});
    }
    if (typeof localStorage !== 'undefined') {
      try {
        const serialized = JSON.stringify(this.data);
        // Avoid overflowing 5MB localStorage quota; IndexedDB holds full unbounded vault.
        if (serialized.length < 1_500_000) {
          localStorage.setItem(key, serialized);
        }
      } catch {
        // ignore quota errors; IndexedDB is the primary client store
      }
    }
  }

  exportForBundle(): {
    notes: Record<string, Record<string, string>>;
    note_meta: Record<string, Record<string, string>>;
    note_tombstones: Record<string, Record<string, string>>;
  } {
    const notes: Record<string, Record<string, string>> = createSafeMap();
    const note_meta: Record<string, Record<string, string>> = createSafeMap();
    const note_tombstones: Record<string, Record<string, string>> = createSafeMap();

    for (const [pid, files] of Object.entries(this.data.notes)) {
      if (isForbiddenObjectKey(pid)) continue;
      if (Object.keys(files).length > 0) notes[pid] = sanitizeFlatMap(files);
    }
    for (const [pid, meta] of Object.entries(this.data.noteMeta)) {
      if (isForbiddenObjectKey(pid)) continue;
      if (Object.keys(meta).length > 0) note_meta[pid] = sanitizeFlatMap(meta);
    }
    for (const [pid, tombs] of Object.entries(this.data.noteTombstones)) {
      if (isForbiddenObjectKey(pid)) continue;
      if (Object.keys(tombs).length > 0) note_tombstones[pid] = sanitizeFlatMap(tombs);
    }
    return { notes, note_meta, note_tombstones };
  }

  mergeFromBundle(bundle: SetupSyncBundle): NotesMergeResult {
    const result = mergeNotesSnapshots(
      {
        notes: this.data.notes,
        noteMeta: this.data.noteMeta,
        noteTombstones: this.data.noteTombstones,
      },
      {
        notes: bundle.notes ?? {},
        noteMeta: bundle.note_meta ?? {},
        noteTombstones: bundle.note_tombstones ?? {},
      },
      bundle.exported_at || new Date().toISOString()
    );
    this.data.notes = result.notes;
    this.data.noteMeta = result.noteMeta;
    this.data.noteTombstones = result.noteTombstones;
    if (result.changedCount > 0) {
      this.persist();
      for (const pid of result.changedProjects) {
        this.emitChange({
          source: 'remote',
          projectId: pid === GLOBAL_PROJECT_KEY ? null : pid,
          kind: 'merge',
        });
      }
    }
    return result;
  }

  private rootLabel(projectId?: string | null): string {
    return `client-vault://${projectKey(projectId)}`;
  }

  // ---- Notes & Folders CRUD ----

  async listNotes(projectId?: string | null): Promise<NotesTreeResponse> {
    await this.ensureHydrated(this.scopeKey);
    const pid = projectKey(projectId);
    const rootDir = this.rootLabel(projectId);
    const files = this.data.notes[pid] ?? {};
    const meta = this.data.noteMeta[pid] ?? {};
    const explicitFolders = this.data.folders[pid] ?? [];

    const folderSet = new Set<string>();
    for (const f of explicitFolders) addParentFolders(f, folderSet, true);

    const entries: NoteTreeEntry[] = [];
    let hasVisibleFile = false;
    for (const relPath of Object.keys(files)) {
      if (relPath.startsWith('.') || relPath === SPECFLOW_STATE_REL_PATH) continue;
      hasVisibleFile = true;
      addParentFolders(relPath, folderSet, false);
      const name = relPath.split('/').pop() || relPath;
      entries.push({
        name,
        rel_path: relPath,
        abs_path: `${rootDir}/${relPath}`,
        kind: 'file',
        updated_at: meta[relPath] ?? null,
      });
    }

    for (const folder of folderSet) {
      const name = folder.split('/').pop() || folder;
      entries.push({
        name,
        rel_path: folder,
        abs_path: `${rootDir}/${folder}`,
        kind: 'folder',
        updated_at: null,
      });
    }

    // Match daemon UX: brand-new empty vaults start with a blank Scratchpad.md unless explicitly deleted.
    if (!hasVisibleFile && entries.length === 0) {
      const tombstoned = Boolean(this.data.noteTombstones[pid]?.['Scratchpad.md']);
      if (!tombstoned) {
        entries.push({
          name: 'Scratchpad.md',
          rel_path: 'Scratchpad.md',
          abs_path: `${rootDir}/Scratchpad.md`,
          kind: 'file',
          updated_at: null,
        });
      }
    }

    entries.sort((a, b) => {
      const ka = a.kind === 'folder' ? 0 : 1;
      const kb = b.kind === 'folder' ? 0 : 1;
      if (ka !== kb) return ka - kb;
      return a.rel_path.toLowerCase().localeCompare(b.rel_path.toLowerCase());
    });

    return {
      project_id: projectId ?? null,
      root_dir: rootDir,
      entries,
    };
  }

  async readNote(path: string, projectId?: string | null): Promise<NoteFileResponse> {
    await this.ensureHydrated(this.scopeKey);
    const rel = normalizeNoteRelPath(path, true);
    const pid = projectKey(projectId);
    const rootDir = this.rootLabel(projectId);
    const files = this.data.notes[pid] ?? {};

    let content: string;
    const hasFile = Object.hasOwn(files, rel);
    const scratchTombstoned = Boolean(
      this.data.noteTombstones[pid] && Object.hasOwn(this.data.noteTombstones[pid], 'Scratchpad.md')
    );
    if (hasFile) {
      content = files[rel];
    } else if (rel === 'Scratchpad.md' && !scratchTombstoned) {
      content = '';
    } else {
      throw new Error(`note '${rel}' not found in vault`);
    }

    const versions =
      this.data.versions[pid] && Object.hasOwn(this.data.versions[pid], rel)
        ? this.data.versions[pid][rel]
        : [];
    const latest = versions.length > 0 ? versions[versions.length - 1] : null;
    const versionCount = latest ? latest.version : hasFile ? 1 : 0;

    return {
      rel_path: rel,
      abs_path: `${rootDir}/${rel}`,
      root_dir: rootDir,
      content,
      updated_at: this.data.noteMeta[pid]?.[rel] ?? null,
      version_count: versionCount,
      latest_author_kind: latest?.author_kind ?? null,
      latest_author_label: latest?.author_label ?? null,
    };
  }

  async writeNote(
    path: string,
    content: string,
    projectId?: string | null,
    opts: {
      baseVersion?: number | null;
      authorKind?: string;
      authorLabel?: string;
      sessionId?: string | null;
      runtime?: string | null;
      summary?: string;
    } = {}
  ): Promise<NoteFileResponse> {
    await this.ensureHydrated(this.scopeKey);
    const rel = normalizeNoteRelPath(path, true);
    const pid = projectKey(projectId);
    const rootDir = this.rootLabel(projectId);
    const now = new Date().toISOString();

    if (!Object.hasOwn(this.data.notes, pid)) this.data.notes[pid] = createSafeMap();
    if (!Object.hasOwn(this.data.noteMeta, pid)) this.data.noteMeta[pid] = createSafeMap();
    if (!Object.hasOwn(this.data.versions, pid)) this.data.versions[pid] = createSafeMap();

    const existed = Object.hasOwn(this.data.notes[pid], rel);
    const prevContent = existed ? this.data.notes[pid][rel] : '';
    const existingVers = Object.hasOwn(this.data.versions[pid], rel)
      ? this.data.versions[pid][rel]
      : [];
    const currentVersion =
      existingVers.length > 0 ? existingVers[existingVers.length - 1].version : existed ? 1 : 0;

    if (
      typeof opts.baseVersion === 'number' &&
      Number.isFinite(opts.baseVersion) &&
      currentVersion !== opts.baseVersion
    ) {
      const latest = existingVers.length > 0 ? existingVers[existingVers.length - 1] : null;
      const err = new Error(
        `Note '${rel}' changed since version ${opts.baseVersion} (current version is ${currentVersion})`
      ) as ClientNoteConflictError;
      err.status = 409;
      err.conflict = true;
      err.rel_path = rel;
      err.current_version = currentVersion;
      err.base_version = opts.baseVersion;
      err.current_content = prevContent;
      err.latest_author_label = latest?.author_label ?? null;
      throw err;
    }

    this.data.notes[pid][rel] = content;
    this.data.noteMeta[pid][rel] = now;
    if (this.data.noteTombstones[pid]) {
      delete this.data.noteTombstones[pid][rel];
    }

    const authorKind = opts.authorKind || 'user';
    const authorLabel = opts.authorLabel || (authorKind === 'session' ? 'Agent Session' : 'You');
    const nextVersion = currentVersion + 1;
    const { addedLines, removedLines } = computeSimpleLineDiff(prevContent, content);
    const nextEntry: StoredNoteVersion = {
      version: nextVersion,
      version_id: makeUuid('v'),
      rel_path: rel,
      created_at: now,
      author_kind: authorKind,
      author_label: authorLabel,
      session_id: opts.sessionId ?? null,
      runtime: opts.runtime ?? null,
      summary: opts.summary || (existed ? 'Updated note' : 'Created note'),
      added_lines: addedLines,
      removed_lines: removedLines,
      content,
    };

    const list = [...existingVers, nextEntry];
    if (list.length > MAX_LOCAL_VERSIONS_PER_NOTE) {
      list.splice(0, list.length - MAX_LOCAL_VERSIONS_PER_NOTE);
    }
    this.data.versions[pid][rel] = list;

    this.persist();
    this.emitChange({ source: 'local', projectId: projectId ?? null, kind: 'file', relPath: rel });
    this.emitLocalMutation('notes_write');

    return {
      rel_path: rel,
      abs_path: `${rootDir}/${rel}`,
      root_dir: rootDir,
      content,
      updated_at: now,
      version_count: nextVersion,
      latest_author_kind: authorKind,
      latest_author_label: authorLabel,
    };
  }

  async createFolder(path: string, projectId?: string | null): Promise<NoteTreeEntry> {
    await this.ensureHydrated(this.scopeKey);
    const rel = normalizeNoteRelPath(path, false);
    const pid = projectKey(projectId);
    const rootDir = this.rootLabel(projectId);
    const list = new Set(this.data.folders[pid] ?? []);
    list.add(rel);
    this.data.folders[pid] = Array.from(list);
    this.persist();
    this.emitChange({ source: 'local', projectId: projectId ?? null, kind: 'tree', relPath: rel });
    return {
      name: rel.split('/').pop() || rel,
      rel_path: rel,
      abs_path: `${rootDir}/${rel}`,
      kind: 'folder',
      updated_at: new Date().toISOString(),
    };
  }

  async deleteEntry(path: string, projectId?: string | null): Promise<void> {
    await this.ensureHydrated(this.scopeKey);
    const rel = normalizeNoteRelPath(path, false);
    const pid = projectKey(projectId);
    const now = new Date().toISOString();
    const prefix = `${rel.replace(/\/+$/, '')}/`;

    const files = Object.hasOwn(this.data.notes, pid) ? this.data.notes[pid] : createSafeMap<string>();
    const removedPaths: string[] = [];
    if (Object.hasOwn(files, rel)) {
      delete files[rel];
      removedPaths.push(rel);
    }
    for (const key of Object.keys(files)) {
      if (key.startsWith(prefix)) {
        delete files[key];
        removedPaths.push(key);
      }
    }

    const beforeFolders = this.data.folders[pid] ?? [];
    const afterFolders = beforeFolders.filter((f) => f !== rel && !f.startsWith(prefix));
    const isDir =
      afterFolders.length !== beforeFolders.length ||
      removedPaths.some((p) => p.startsWith(prefix));
    this.data.folders[pid] = afterFolders;

    if (!Object.hasOwn(this.data.noteTombstones, pid)) {
      this.data.noteTombstones[pid] = createSafeMap();
    }
    if (removedPaths.length === 0 && !isDir) {
      this.data.noteTombstones[pid][rel] = now;
    } else {
      for (const p of removedPaths) {
        this.data.noteTombstones[pid][p] = now;
        if (this.data.noteMeta[pid]) delete this.data.noteMeta[pid][p];
        if (this.data.versions[pid]) delete this.data.versions[pid][p];
      }
    }

    // Prune deleted spec entries from `.specflow/state.json`
    const rawSf = files[SPECFLOW_STATE_REL_PATH];
    if (rawSf) {
      try {
        const sf = JSON.parse(rawSf) as SpecFlowState;
        let sfChanged = false;
        if (isDir) {
          for (const k of Object.keys(sf.specs ?? {})) {
            if (k === rel || k.startsWith(prefix)) {
              delete sf.specs[k];
              sfChanged = true;
            }
          }
        } else if (sf.specs && Object.hasOwn(sf.specs, rel)) {
          delete sf.specs[rel];
          sfChanged = true;
        }
        if (sfChanged) {
          sf.revision = (sf.revision ?? 0) + 1;
          sf.updated_at = now;
          files[SPECFLOW_STATE_REL_PATH] = JSON.stringify(sf, null, 2);
          if (!Object.hasOwn(this.data.noteMeta, pid)) {
            this.data.noteMeta[pid] = createSafeMap();
          }
          this.data.noteMeta[pid][SPECFLOW_STATE_REL_PATH] = now;
        }
      } catch {
        // ignore malformed state
      }
    }

    this.persist();
    this.emitChange({ source: 'local', projectId: projectId ?? null, kind: 'tree', relPath: rel });
    this.emitLocalMutation('notes_delete');
  }

  async moveEntry(
    fromPath: string,
    toFolder: string,
    projectId?: string | null
  ): Promise<NoteTreeEntry> {
    await this.ensureHydrated(this.scopeKey);
    const fromRel = normalizeNoteRelPath(fromPath, false);
    const leaf = fromRel.split('/').pop() || fromRel;
    const trimmedDest = toFolder.trim().replace(/^\/+|\/+$/g, '');
    const destRel = trimmedDest ? `${normalizeNoteRelPath(trimmedDest, false)}/${leaf}` : leaf;
    if (destRel === fromRel) {
      throw new Error('source and destination are identical');
    }

    const pid = projectKey(projectId);
    const rootDir = this.rootLabel(projectId);
    const now = new Date().toISOString();
    const files = Object.hasOwn(this.data.notes, pid)
      ? this.data.notes[pid]
      : (this.data.notes[pid] = createSafeMap());
    const meta = Object.hasOwn(this.data.noteMeta, pid)
      ? this.data.noteMeta[pid]
      : (this.data.noteMeta[pid] = createSafeMap());
    const tombs = Object.hasOwn(this.data.noteTombstones, pid)
      ? this.data.noteTombstones[pid]
      : (this.data.noteTombstones[pid] = createSafeMap());
    const oldPrefix = `${fromRel.replace(/\/+$/, '')}/`;
    const newPrefix = `${destRel.replace(/\/+$/, '')}/`;

    let isDir = false;
    if (Object.hasOwn(files, fromRel)) {
      files[destRel] = files[fromRel];
      delete files[fromRel];
      meta[destRel] = now;
      delete meta[fromRel];
      tombs[fromRel] = now;
      delete tombs[destRel];
      if (Object.hasOwn(this.data.versions, pid) && Object.hasOwn(this.data.versions[pid], fromRel)) {
        this.data.versions[pid][destRel] = this.data.versions[pid][fromRel].map((v) => ({
          ...v,
          rel_path: destRel,
        }));
        delete this.data.versions[pid][fromRel];
      }
    } else {
      const nestedKeys = Object.keys(files).filter((k) => k.startsWith(oldPrefix));
      const folderExists = (this.data.folders[pid] ?? []).includes(fromRel);
      if (nestedKeys.length === 0 && !folderExists) {
        throw new Error(`note or folder '${fromRel}' not found in vault`);
      }
      isDir = true;
      for (const oldK of nestedKeys) {
        const newK = `${newPrefix}${oldK.slice(oldPrefix.length)}`;
        files[newK] = files[oldK];
        delete files[oldK];
        meta[newK] = now;
        delete meta[oldK];
        tombs[oldK] = now;
        delete tombs[newK];
      }
      if (this.data.folders[pid]) {
        this.data.folders[pid] = this.data.folders[pid].map((f) => {
          if (f === fromRel) return destRel;
          if (f.startsWith(oldPrefix)) return `${newPrefix}${f.slice(oldPrefix.length)}`;
          return f;
        });
      }
    }

    // Keep `.specflow/state.json` aligned on move
    const rawSf = files[SPECFLOW_STATE_REL_PATH];
    if (rawSf) {
      try {
        const sf = JSON.parse(rawSf) as SpecFlowState;
        let sfChanged = false;
        if (isDir) {
          for (const k of Object.keys(sf.specs ?? {})) {
            if (k.startsWith(oldPrefix)) {
              const newK = `${newPrefix}${k.slice(oldPrefix.length)}`;
              sf.specs[newK] = sf.specs[k];
              delete sf.specs[k];
              sfChanged = true;
            }
          }
        } else if (sf.specs && Object.hasOwn(sf.specs, fromRel)) {
          sf.specs[destRel] = sf.specs[fromRel];
          delete sf.specs[fromRel];
          sfChanged = true;
        }
        if (sfChanged) {
          sf.revision = (sf.revision ?? 0) + 1;
          sf.updated_at = now;
          files[SPECFLOW_STATE_REL_PATH] = JSON.stringify(sf, null, 2);
          meta[SPECFLOW_STATE_REL_PATH] = now;
        }
      } catch {
        // ignore
      }
    }

    this.persist();
    this.emitChange({
      source: 'local',
      projectId: projectId ?? null,
      kind: 'tree',
      relPath: destRel,
    });
    this.emitLocalMutation('notes_move');

    return {
      name: leaf,
      rel_path: destRel,
      abs_path: `${rootDir}/${destRel}`,
      kind: isDir ? 'folder' : 'file',
      updated_at: now,
    };
  }

  // ---- Local Version History, Undo & Restore ----

  async getHistory(path: string, projectId?: string | null): Promise<NoteHistoryResponse> {
    await this.ensureHydrated(this.scopeKey);
    const rel = normalizeNoteRelPath(path, true);
    const pid = projectKey(projectId);
    const stored = this.data.versions[pid]?.[rel] ?? [];
    const items: NoteVersionItem[] = [];
    let prev = '';
    for (const v of stored) {
      const { diffLines } = computeSimpleLineDiff(prev, v.content);
      items.push({
        version_id: v.version_id,
        rel_path: v.rel_path,
        created_at: v.created_at,
        author_kind: v.author_kind,
        author_label: v.author_label,
        session_id: v.session_id ?? null,
        runtime: v.runtime ?? null,
        summary: v.summary,
        added_lines: v.added_lines,
        removed_lines: v.removed_lines,
        diff_lines: diffLines,
      });
      prev = v.content;
    }
    items.reverse();
    return { rel_path: rel, versions: items };
  }

  async checkpoint(payload: {
    project_id?: string | null;
    path: string;
    session_name: string;
    session_id?: string | null;
    runtime?: string | null;
  }): Promise<NoteFileResponse> {
    const current = await this.readNote(payload.path, payload.project_id);
    return this.writeNote(current.rel_path, current.content, payload.project_id, {
      authorKind: 'checkpoint',
      authorLabel: payload.session_name,
      sessionId: payload.session_id ?? null,
      runtime: payload.runtime ?? null,
      summary: `Checkpoint before ${payload.session_name}`,
    });
  }

  async restore(
    path: string,
    versionId: string,
    projectId?: string | null
  ): Promise<NoteFileResponse> {
    await this.ensureHydrated(this.scopeKey);
    const rel = normalizeNoteRelPath(path, true);
    const pid = projectKey(projectId);
    const target = (this.data.versions[pid]?.[rel] ?? []).find((v) => v.version_id === versionId);
    if (!target) {
      throw new Error(`version '${versionId}' not found for ${rel}`);
    }
    return this.writeNote(rel, target.content, projectId, {
      authorKind: 'restore',
      authorLabel: 'Restored version',
      summary: `Restored ${versionId}`,
    });
  }

  async undo(path: string, projectId?: string | null): Promise<NoteFileResponse> {
    await this.ensureHydrated(this.scopeKey);
    const rel = normalizeNoteRelPath(path, true);
    const pid = projectKey(projectId);
    const vers = this.data.versions[pid]?.[rel] ?? [];
    if (vers.length < 2) {
      throw new Error('nothing to undo for this note');
    }
    const prev = vers[vers.length - 2];
    return this.restore(rel, prev.version_id, projectId);
  }

  // ---- SpecFlow State & Context Operations ----

  private readSpecFlowStateSync(pid: string): SpecFlowState {
    const raw = this.data.notes[pid]?.[SPECFLOW_STATE_REL_PATH];
    if (!raw) return createDefaultSpecFlowState();
    try {
      const parsed = JSON.parse(raw) as Partial<SpecFlowState>;
      const def = createDefaultSpecFlowState();
      return {
        ...def,
        ...parsed,
        routing_prefs: { ...def.routing_prefs, ...(parsed.routing_prefs ?? {}) },
        agent_meta: sanitizeFlatMap(parsed.agent_meta),
        domain_memory: Array.isArray(parsed.domain_memory) ? parsed.domain_memory : [],
        specs: sanitizeFlatMap(parsed.specs),
      };
    } catch {
      return createDefaultSpecFlowState();
    }
  }

  private writeSpecFlowStateSync(pid: string, projectId: string | null, state: SpecFlowState): SpecFlowState {
    const now = new Date().toISOString();
    const curRev = this.readSpecFlowStateSync(pid).revision ?? 0;
    const saved: SpecFlowState = {
      ...state,
      version: 1,
      schema_version: 1,
      min_reader_version: 1,
      revision: Math.max(curRev, state.revision ?? 0) + 1,
      updated_at: now,
    };
    if (!Object.hasOwn(this.data.notes, pid)) this.data.notes[pid] = createSafeMap();
    if (!Object.hasOwn(this.data.noteMeta, pid)) this.data.noteMeta[pid] = createSafeMap();
    this.data.notes[pid][SPECFLOW_STATE_REL_PATH] = JSON.stringify(saved, null, 2);
    this.data.noteMeta[pid][SPECFLOW_STATE_REL_PATH] = now;
    this.persist();
    this.emitChange({ source: 'local', projectId, kind: 'specflow' });
    this.emitLocalMutation('specflow_write');
    return saved;
  }

  async getSpecFlowState(projectId?: string | null): Promise<SpecFlowStateResponse> {
    await this.ensureHydrated(this.scopeKey);
    const pid = projectKey(projectId);
    const sf = this.readSpecFlowStateSync(pid);
    return {
      ok: true,
      project_id: projectId ?? null,
      root_dir: this.rootLabel(projectId),
      revision: sf.revision,
      state: sf,
    };
  }

  async putSpecFlowState(
    incoming: SpecFlowState,
    projectId?: string | null,
    baseRevision?: number | null
  ): Promise<SpecFlowStateResponse> {
    await this.ensureHydrated(this.scopeKey);
    const pid = projectKey(projectId);
    const current = this.readSpecFlowStateSync(pid);
    if (
      typeof baseRevision === 'number' &&
      Number.isFinite(baseRevision) &&
      current.revision !== baseRevision
    ) {
      const err = new Error(
        `SpecFlow state conflict: local revision is ${current.revision}, base_revision is ${baseRevision}`
      ) as ClientSpecFlowConflictError;
      err.status = 409;
      err.conflict = true;
      err.current_revision = current.revision;
      err.base_revision = baseRevision;
      err.state = current;
      throw err;
    }
    const saved = this.writeSpecFlowStateSync(pid, projectId ?? null, incoming);
    return {
      ok: true,
      project_id: projectId ?? null,
      root_dir: this.rootLabel(projectId),
      revision: saved.revision,
      state: saved,
    };
  }

  async mutateSpecFlowComment(
    req: SpecFlowCommentMutationRequest
  ): Promise<{ ok: boolean; comment: SpecFlowCommentCard; revision?: number }> {
    await this.ensureHydrated(this.scopeKey);
    const pid = projectKey(req.project_id);
    const sf = this.readSpecFlowStateSync(pid);
    const specPath = normalizeNoteRelPath(req.spec_path, true);
    if (!Object.hasOwn(sf.specs, specPath)) {
      sf.specs[specPath] = {
        status: 'draft',
        archived: false,
        last_explored_content: '',
        linked_agent_ids: [],
        deterministic_tests: [],
        comments: [],
        auto_updates: [],
      };
    }
    const spec = sf.specs[specPath];
    const now = new Date().toISOString();
    let resultCard: SpecFlowCommentCard;

    if (req.action === 'open') {
      const text = (req.text ?? '').trim();
      if (!text) throw new Error('text is required to open a comment card');
      const role = req.role ?? 'user';
      const author = req.agent_name || (role === 'user' ? 'You' : 'agent');
      const quote = req.quote_exact?.trim() || null;
      resultCard = {
        id: req.comment_id?.trim() || makeUuid('cm'),
        agent_id: req.agent_id ?? null,
        agent_name: author,
        model: req.model ?? null,
        machine: req.machine ?? null,
        anchor: {
          quote_exact: quote,
          prefix: req.prefix ?? null,
          suffix: req.suffix ?? null,
          line_hint: req.line_hint ?? null,
        },
        anchor_label: quote || 'General note',
        needs_user: req.needs_user ?? role === 'agent',
        resolved: false,
        agent_state: role === 'agent' ? 'waiting' : 'deciding',
        messages: [{ role, text, author, created_at: now }],
        created_at: now,
        updated_at: now,
      };
      spec.comments.unshift(resultCard);
      if (resultCard.needs_user) spec.status = 'needs_input';
    } else if (req.action === 'reply') {
      const cid = req.comment_id?.trim();
      const text = (req.text ?? '').trim();
      if (!cid || !text) throw new Error('comment_id and text are required to reply');
      const card = spec.comments.find((c) => c.id === cid);
      if (!card) throw new Error(`comment card '${cid}' not found`);
      const role = req.role ?? 'user';
      card.messages.push({
        role,
        text,
        author: req.agent_name ?? null,
        created_at: now,
      });
      card.updated_at = now;
      card.needs_user = req.needs_user ?? role === 'agent';
      card.agent_state = card.needs_user ? 'waiting' : 'deciding';
      resultCard = card;
    } else {
      const cid = req.comment_id?.trim();
      if (!cid) throw new Error('comment_id is required to close');
      const card = spec.comments.find((c) => c.id === cid);
      if (!card) throw new Error(`comment card '${cid}' not found`);
      const noteText = req.text?.trim();
      if (noteText) {
        card.messages.push({
          role: req.role ?? 'user',
          text: noteText,
          author: req.agent_name ?? null,
          created_at: now,
        });
      }
      card.resolved = true;
      card.needs_user = false;
      card.agent_state = 'resolved';
      card.updated_at = now;
      if (!spec.comments.some((c) => !c.resolved && c.needs_user) && spec.status === 'needs_input') {
        spec.status = 'ready_review';
      }
      resultCard = card;
    }

    const saved = this.writeSpecFlowStateSync(pid, req.project_id ?? null, sf);
    return { ok: true, comment: resultCard, revision: saved.revision };
  }

  async saveSpecFlowMemory(
    req: SpecFlowMemorySaveRequest
  ): Promise<{ ok: boolean; memory: SpecFlowDomainMemory; revision?: number }> {
    await this.ensureHydrated(this.scopeKey);
    const domain = req.domain.trim();
    const item = req.item.trim();
    if (!domain || !item) throw new Error('domain and item are required');
    const pid = projectKey(req.project_id);
    const sf = this.readSpecFlowStateSync(pid);
    let entry = sf.domain_memory.find((m) => m.domain.toLowerCase() === domain.toLowerCase());
    if (entry) {
      if (!entry.items.some((i) => i.toLowerCase() === item.toLowerCase())) {
        entry.items.unshift(item);
      }
      if (req.files?.trim()) entry.files = req.files.trim();
    } else {
      entry = {
        id: makeUuid('mem'),
        domain,
        files: req.files?.trim() || '**',
        items: [item],
      };
      sf.domain_memory.push(entry);
    }
    const saved = this.writeSpecFlowStateSync(pid, req.project_id ?? null, sf);
    return { ok: true, memory: entry, revision: saved.revision };
  }

  async getSpecFlowContext(
    specPath: string,
    projectId?: string | null
  ): Promise<SpecFlowContextResponse> {
    const trimmed = specPath.trim();
    if (!trimmed) throw new Error('spec_path is required');
    const ctxPath = contextPathForSpec(trimmed);
    try {
      const file = await this.readNote(ctxPath, projectId);
      return {
        ok: true,
        spec_path: trimmed,
        context_path: file.rel_path,
        exists: true,
        content: file.content,
        abs_path: file.abs_path,
        updated_at: file.updated_at ?? null,
        version_count: file.version_count ?? 1,
      };
    } catch (err) {
      if (err instanceof Error && err.message.includes('not found in vault')) {
        return {
          ok: true,
          spec_path: trimmed,
          context_path: ctxPath,
          exists: false,
          content: '',
          abs_path: null,
          updated_at: null,
          version_count: 0,
        };
      }
      throw err;
    }
  }

  async putSpecFlowContext(
    req: SpecFlowContextWriteRequest
  ): Promise<SpecFlowContextResponse> {
    const trimmed = req.spec_path.trim();
    if (!trimmed) throw new Error('spec_path is required');
    const ctxPath = contextPathForSpec(trimmed);
    const mode = (req.mode ?? 'replace').toLowerCase();
    let finalContent = req.content;
    if (mode === 'append') {
      const prev = await this.getSpecFlowContext(trimmed, req.project_id).catch(() => null);
      const chunk = req.content.replace(/^\n+/, '');
      finalContent = prev?.content?.trim() ? `${prev.content.trimEnd()}\n\n${chunk}` : chunk;
    }
    const written = await this.writeNote(ctxPath, finalContent, req.project_id, {
      baseVersion: req.base_version ?? null,
      authorKind: req.author_kind ?? 'user',
      authorLabel: req.author_label ?? 'You',
      sessionId: null,
      summary: req.summary ?? undefined,
    });
    return {
      ok: true,
      spec_path: trimmed,
      context_path: written.rel_path,
      exists: true,
      content: written.content,
      abs_path: written.abs_path,
      updated_at: written.updated_at ?? null,
      version_count: written.version_count ?? 1,
    };
  }
}

export const clientNotesVault = new ClientNotesVault();
