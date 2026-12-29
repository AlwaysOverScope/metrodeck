import type { CommandAck, OutboxEntry, ServerEvent } from '@/types/protocol';
import { normalizeSyncServerKey } from '@/utils/syncCursor';
import {
  mergeTranscriptSnapshotForPersistence,
  trimTranscriptSnapshotForPersistence,
} from '@/utils/notesReconcile';

const DB_NAME = 'metrodeck_durable_v1';
const DB_VERSION = 2;
const LS_PREFIX = 'ae_durable_v1:';
const TRANSCRIPT_SNAP_PREFIX = 'transcript_snap:';
const TRANSCRIPT_SNAP_V2_PREFIX = 'transcript_snap_v2:';
const TRANSCRIPT_INDEX_KEY = 'transcript_snap_index_v2';
const LEGACY_TRANSCRIPT_KEY = 'transcript_snapshots_v1';
const MOBILE_CONN_BACKUP_KEY = 'mobile_connection_backup_v1';
const MAX_TRANSCRIPT_MESSAGES = 300;
const MAX_TRANSCRIPT_SESSIONS = 80;
const MAX_LS_FALLBACK_TRANSCRIPT_SESSIONS = 2;
const MAX_LS_FALLBACK_TRANSCRIPT_MESSAGES = 20;

export interface MobileConnectionBackup {
  setupComplete: boolean;
  serverUrl: string;
  activeProjectId?: string | null;
  clientId?: string;
  savedAt: string;
}

export interface PersistedNoteEntry {
  key: string;
  serverScope: string;
  projectId: string;
  relPath: string;
  kind: 'note' | 'board' | 'deck' | 'context' | 'tree' | 'specflow';
  content: string;
  versionCount?: number;
  baseVersion?: number;
  baseContent?: string;
  dirty?: boolean;
  updatedAt: number;
}

export interface NotesOutboxEntry {
  id: string;
  serverScope: string;
  projectId: string | null;
  relPath: string;
  kind: 'note' | 'board' | 'deck' | 'context' | 'specflow_state';
  content: string;
  baseVersion?: number | null;
  baseContent?: string;
  baseRevision?: number | null;
  queuedAt: string;
  attempts: number;
  lastError?: string | null;
}

export interface SyncMeta {
  lastSeenSeq: number;
  lastSyncedAt: string | null;
  seqByServer?: Record<string, number>;
}

export interface LocalDraft {
  key: string;
  text: string;
  updatedAt: string;
}

export interface WorkspaceOfflineSnapshot {
  savedAt: string;
  serverUrl?: string;
  connectedInfraId?: string | null;
  overview?: unknown;
  projects?: unknown[];
  tasks?: unknown[];
  agents?: unknown[];
  entities?: unknown[];
  approvals?: unknown[];
  clawtreeSessions?: unknown[];
  managedInfras?: unknown[];
  hosts?: unknown[];
  localInfra?: unknown;
  integrations?: unknown[];
  agentQueues?: Record<string, unknown[]>;
  vmTerminals?: unknown[];
}

export interface PersistedTranscriptSnapshot {
  source: 'agy_jsonl' | 'claude_jsonl' | 'codex_jsonl' | 'events' | string | null;
  messages: unknown[];
  fingerprint: string;
  updatedAt: number;
  totalCount?: number;
  startIndex?: number;
  hasMore?: boolean;
}

class DurableStorage {
  private dbPromise: Promise<IDBDatabase | null> | null = null;
  private activeServerScope = 'default';
  private persistRequested = false;

  setActiveServerKey(serverUrl?: string | null): void {
    const norm = serverUrl ? normalizeSyncServerKey(serverUrl) : '';
    this.activeServerScope = norm || 'default';
  }

  getActiveServerKey(): string {
    return this.activeServerScope;
  }

  async requestPersistentStorage(): Promise<boolean> {
    if (this.persistRequested) return true;
    this.persistRequested = true;
    try {
      if (typeof navigator !== 'undefined' && navigator.storage?.persist) {
        return await navigator.storage.persist();
      }
    } catch {
      // Ignore unsupported environments
    }
    return false;
  }

  private openDb(): Promise<IDBDatabase | null> {
    if (this.dbPromise) return this.dbPromise;
    if (typeof indexedDB === 'undefined') {
      this.dbPromise = Promise.resolve(null);
      return this.dbPromise;
    }

    this.dbPromise = new Promise((resolve) => {
      try {
        const req = indexedDB.open(DB_NAME, DB_VERSION);
        req.onupgradeneeded = () => {
          const db = req.result;
          if (!db.objectStoreNames.contains('meta')) {
            db.createObjectStore('meta', { keyPath: 'key' });
          }
          if (!db.objectStoreNames.contains('outbox')) {
            db.createObjectStore('outbox', { keyPath: 'command_id' });
          }
          if (!db.objectStoreNames.contains('events')) {
            db.createObjectStore('events', { keyPath: 'seq' });
          }
          if (!db.objectStoreNames.contains('drafts')) {
            db.createObjectStore('drafts', { keyPath: 'key' });
          }
          if (!db.objectStoreNames.contains('server_events')) {
            const evStore = db.createObjectStore('server_events', { keyPath: 'key' });
            evStore.createIndex('by_server', 'serverScope', { unique: false });
          }
          if (!db.objectStoreNames.contains('notes_cache')) {
            const notesStore = db.createObjectStore('notes_cache', { keyPath: 'key' });
            notesStore.createIndex('by_server_project', ['serverScope', 'projectId'], {
              unique: false,
            });
          }
          if (!db.objectStoreNames.contains('notes_outbox')) {
            const noStore = db.createObjectStore('notes_outbox', { keyPath: 'id' });
            noStore.createIndex('by_server', 'serverScope', { unique: false });
          }
        };
        req.onsuccess = () => {
          const db = req.result;
          db.onclose = () => {
            this.dbPromise = null;
          };
          db.onversionchange = () => {
            db.close();
            this.dbPromise = null;
          };
          resolve(db);
        };
        req.onerror = () => {
          this.dbPromise = null;
          resolve(null);
        };
      } catch {
        this.dbPromise = null;
        resolve(null);
      }
    });
    return this.dbPromise;
  }

  private lsGet<T>(key: string, fallback: T): T {
    try {
      const raw = localStorage.getItem(LS_PREFIX + key);
      return raw ? (JSON.parse(raw) as T) : fallback;
    } catch {
      return fallback;
    }
  }

  private lsSet<T>(key: string, value: T): void {
    try {
      localStorage.setItem(LS_PREFIX + key, JSON.stringify(value));
    } catch {
      // Ignore quota errors in fallback mode
    }
  }

  private lsRemove(key: string): void {
    try {
      localStorage.removeItem(LS_PREFIX + key);
    } catch {
      // Ignore storage errors
    }
  }

  async getSyncMeta(): Promise<SyncMeta> {
    const db = await this.openDb();
    if (!db) {
      return this.lsGet<SyncMeta>('sync_meta', { lastSeenSeq: 0, lastSyncedAt: null });
    }
    return new Promise((resolve) => {
      try {
        const tx = db.transaction('meta', 'readonly');
        const req = tx.objectStore('meta').get('sync_meta');
        req.onsuccess = () => {
          const rec = req.result as { key: string; value: SyncMeta } | undefined;
          resolve(rec?.value ?? { lastSeenSeq: 0, lastSyncedAt: null });
        };
        req.onerror = () => resolve({ lastSeenSeq: 0, lastSyncedAt: null });
      } catch {
        resolve({ lastSeenSeq: 0, lastSyncedAt: null });
      }
    });
  }

  async setSyncMeta(patch: Partial<SyncMeta>): Promise<SyncMeta> {
    const current = await this.getSyncMeta();
    const next: SyncMeta = {
      lastSeenSeq: patch.lastSeenSeq ?? current.lastSeenSeq,
      lastSyncedAt: patch.lastSyncedAt !== undefined ? patch.lastSyncedAt : current.lastSyncedAt,
      seqByServer:
        patch.seqByServer !== undefined ? patch.seqByServer : current.seqByServer,
    };
    const db = await this.openDb();
    if (!db) {
      this.lsSet('sync_meta', next);
      return next;
    }
    await new Promise<void>((resolve) => {
      try {
        const tx = db.transaction('meta', 'readwrite');
        tx.objectStore('meta').put({ key: 'sync_meta', value: next });
        tx.oncomplete = () => resolve();
        tx.onerror = () => resolve();
      } catch {
        resolve();
      }
    });
    return next;
  }

  async listOutbox(): Promise<OutboxEntry[]> {
    const lsFallback = this.lsGet<OutboxEntry[]>('outbox', []);
    const db = await this.openDb();
    if (!db) {
      return lsFallback.sort((a, b) => a.command.queued_at.localeCompare(b.command.queued_at));
    }
    return new Promise((resolve) => {
      try {
        const tx = db.transaction('outbox', 'readonly');
        const req = tx.objectStore('outbox').getAll();
        req.onsuccess = () => {
          const rows = (req.result as Array<{ command_id: string; entry: OutboxEntry }>) ?? [];
          const merged = new Map<string, OutboxEntry>();
          for (const item of lsFallback) merged.set(item.command.command_id, item);
          for (const row of rows) merged.set(row.entry.command.command_id, row.entry);
          const sorted = Array.from(merged.values()).sort((a, b) =>
            a.command.queued_at.localeCompare(b.command.queued_at)
          );
          resolve(sorted);
        };
        req.onerror = () => resolve(lsFallback);
      } catch {
        resolve(lsFallback);
      }
    });
  }

  async upsertOutboxEntry(entry: OutboxEntry): Promise<void> {
    const db = await this.openDb();
    if (!db) {
      const list = this.lsGet<OutboxEntry[]>('outbox', []);
      const idx = list.findIndex((i) => i.command.command_id === entry.command.command_id);
      if (idx >= 0) list[idx] = entry;
      else list.push(entry);
      this.lsSet('outbox', list);
      return;
    }
    const ok = await new Promise<boolean>((resolve) => {
      try {
        const tx = db.transaction('outbox', 'readwrite');
        tx.objectStore('outbox').put({
          command_id: entry.command.command_id,
          entry: JSON.parse(JSON.stringify(entry)),
        });
        tx.oncomplete = () => resolve(true);
        tx.onerror = () => resolve(false);
        tx.onabort = () => resolve(false);
      } catch {
        this.dbPromise = null;
        resolve(false);
      }
    });
    if (!ok) {
      const list = this.lsGet<OutboxEntry[]>('outbox', []);
      const idx = list.findIndex((i) => i.command.command_id === entry.command.command_id);
      if (idx >= 0) list[idx] = entry;
      else list.push(entry);
      this.lsSet('outbox', list);
    }
  }

  async removeOutboxCommands(commandIds: string[]): Promise<void> {
    if (commandIds.length === 0) return;
    const idSet = new Set(commandIds);
    // Always prune localStorage fallback too so previously fallen-back commands cannot resurrect
    const lsExisting = this.lsGet<OutboxEntry[]>('outbox', []);
    if (lsExisting.length > 0) {
      this.lsSet(
        'outbox',
        lsExisting.filter((i) => !idSet.has(i.command.command_id))
      );
    }
    const db = await this.openDb();
    if (!db) return;
    const ok = await new Promise<boolean>((resolve) => {
      try {
        const tx = db.transaction('outbox', 'readwrite');
        const store = tx.objectStore('outbox');
        for (const id of commandIds) {
          store.delete(id);
        }
        tx.oncomplete = () => resolve(true);
        tx.onerror = () => resolve(false);
        tx.onabort = () => resolve(false);
      } catch {
        this.dbPromise = null;
        resolve(false);
      }
    });
    if (!ok) {
      this.dbPromise = null;
    }
  }

  async listCachedEvents(limit = 150, serverUrl?: string): Promise<ServerEvent[]> {
    const scope = serverUrl ? normalizeSyncServerKey(serverUrl) || 'default' : this.activeServerScope;
    const db = await this.openDb();
    if (!db) {
      return this.lsGet<ServerEvent[]>(`events:${scope}`, this.lsGet<ServerEvent[]>('events', [])).slice(
        -limit
      );
    }
    if (!db.objectStoreNames.contains('server_events')) {
      return new Promise((resolve) => {
        try {
          const tx = db.transaction('events', 'readonly');
          const req = tx.objectStore('events').getAll();
          req.onsuccess = () => {
            const all = ((req.result as ServerEvent[]) ?? []).sort((a, b) => a.seq - b.seq);
            resolve(all.slice(-limit));
          };
          req.onerror = () => resolve([]);
        } catch {
          resolve([]);
        }
      });
    }
    return new Promise((resolve) => {
      try {
        const tx = db.transaction('server_events', 'readonly');
        const idx = tx.objectStore('server_events').index('by_server');
        const req = idx.getAll(IDBKeyRange.only(scope));
        req.onsuccess = () => {
          const rows = (req.result as Array<{ event: ServerEvent }>) ?? [];
          const all = rows.map((r) => r.event).sort((a, b) => a.seq - b.seq);
          resolve(all.slice(-limit));
        };
        req.onerror = () => resolve([]);
      } catch {
        resolve([]);
      }
    });
  }

  async appendCachedEvents(events: ServerEvent[], serverUrl?: string): Promise<void> {
    if (events.length === 0) return;
    const scope = serverUrl ? normalizeSyncServerKey(serverUrl) || 'default' : this.activeServerScope;
    const db = await this.openDb();
    if (!db) {
      const map = new Map<number, ServerEvent>();
      for (const e of this.lsGet<ServerEvent[]>(`events:${scope}`, [])) map.set(e.seq, e);
      for (const e of events) map.set(e.seq, e);
      const merged = Array.from(map.values())
        .sort((a, b) => a.seq - b.seq)
        .slice(-250);
      this.lsSet(`events:${scope}`, merged);
      return;
    }
    if (!db.objectStoreNames.contains('server_events')) return;
    await new Promise<void>((resolve) => {
      try {
        const tx = db.transaction('server_events', 'readwrite');
        const store = tx.objectStore('server_events');
        for (const ev of events) {
          store.put({
            key: `${scope}:${ev.seq}`,
            serverScope: scope,
            seq: ev.seq,
            event: JSON.parse(JSON.stringify(ev)),
          });
        }
        // Keep each server's cached events independently bounded to 250 without reading/sorting
        // the entire store on every flush when already at or under the cap.
        const idx = store.index('by_server');
        const range = IDBKeyRange.only(scope);
        const countReq = idx.count(range);
        countReq.onsuccess = () => {
          if ((countReq.result ?? 0) <= 250) return;
          const rowsReq = idx.getAll(range);
          rowsReq.onsuccess = () => {
            const rows = (rowsReq.result as Array<{ key: string; seq: number }>) ?? [];
            if (rows.length > 250) {
              rows.sort((a, b) => a.seq - b.seq);
              const excess = rows.length - 250;
              for (let i = 0; i < excess; i++) {
                store.delete(rows[i].key);
              }
            }
          };
        };
        tx.oncomplete = () => resolve();
        tx.onerror = () => resolve();
        tx.onabort = () => resolve();
      } catch {
        this.dbPromise = null;
        resolve();
      }
    });
  }

  async getRecentAcks(): Promise<CommandAck[]> {
    const db = await this.openDb();
    if (!db) {
      return this.lsGet<CommandAck[]>('recent_acks', []);
    }
    return new Promise((resolve) => {
      try {
        const tx = db.transaction('meta', 'readonly');
        const req = tx.objectStore('meta').get('recent_acks');
        req.onsuccess = () => {
          const rec = req.result as { key: string; value: CommandAck[] } | undefined;
          resolve(rec?.value ?? []);
        };
        req.onerror = () => resolve([]);
      } catch {
        resolve([]);
      }
    });
  }

  async saveRecentAcks(acks: CommandAck[]): Promise<void> {
    const trimmed = acks.slice(0, 20);
    const db = await this.openDb();
    if (!db) {
      this.lsSet('recent_acks', trimmed);
      return;
    }
    await new Promise<void>((resolve) => {
      try {
        const tx = db.transaction('meta', 'readwrite');
        tx.objectStore('meta').put({
          key: 'recent_acks',
          value: JSON.parse(JSON.stringify(trimmed)),
        });
        tx.oncomplete = () => resolve();
        tx.onerror = () => resolve();
      } catch {
        resolve();
      }
    });
  }

  async saveDraft(key: string, text: string): Promise<void> {
    const rec: LocalDraft = { key, text, updatedAt: new Date().toISOString() };
    const db = await this.openDb();
    if (!db) {
      const drafts = this.lsGet<Record<string, LocalDraft>>('drafts', {});
      drafts[key] = rec;
      this.lsSet('drafts', drafts);
      return;
    }
    await new Promise<void>((resolve) => {
      try {
        const tx = db.transaction('drafts', 'readwrite');
        tx.objectStore('drafts').put(rec);
        tx.oncomplete = () => resolve();
        tx.onerror = () => resolve();
      } catch {
        resolve();
      }
    });
  }

  async loadDraft(key: string): Promise<string> {
    const db = await this.openDb();
    if (!db) {
      const drafts = this.lsGet<Record<string, LocalDraft>>('drafts', {});
      return drafts[key]?.text ?? '';
    }
    return new Promise((resolve) => {
      try {
        const tx = db.transaction('drafts', 'readonly');
        const req = tx.objectStore('drafts').get(key);
        req.onsuccess = () => {
          const rec = req.result as LocalDraft | undefined;
          resolve(rec?.text ?? '');
        };
        req.onerror = () => resolve('');
      } catch {
        resolve('');
      }
    });
  }

  async saveWorkspaceSnapshot(snapshot: WorkspaceOfflineSnapshot): Promise<void> {
    const clean = JSON.parse(JSON.stringify(snapshot)) as WorkspaceOfflineSnapshot;
    const scope = clean.serverUrl
      ? normalizeSyncServerKey(clean.serverUrl) || this.activeServerScope
      : this.activeServerScope;
    const scopedKey = `workspace_snapshot_v2:${scope}`;
    const db = await this.openDb();
    if (!db) {
      this.lsSet(scopedKey, clean);
      return;
    }
    await new Promise<void>((resolve) => {
      try {
        const tx = db.transaction('meta', 'readwrite');
        const store = tx.objectStore('meta');
        store.put({ key: scopedKey, value: clean });
        store.put({ key: 'workspace_snapshot_v1', value: clean });
        tx.oncomplete = () => resolve();
        tx.onerror = () => resolve();
        tx.onabort = () => resolve();
      } catch {
        this.dbPromise = null;
        this.lsSet(scopedKey, clean);
        resolve();
      }
    });
  }

  async loadWorkspaceSnapshot(serverUrl?: string): Promise<WorkspaceOfflineSnapshot | null> {
    const scope = serverUrl
      ? normalizeSyncServerKey(serverUrl) || this.activeServerScope
      : this.activeServerScope;
    const scopedKey = `workspace_snapshot_v2:${scope}`;
    const db = await this.openDb();
    if (!db) {
      return (
        this.lsGet<WorkspaceOfflineSnapshot | null>(scopedKey, null) ??
        this.lsGet<WorkspaceOfflineSnapshot | null>('workspace_snapshot_v1', null)
      );
    }
    return new Promise((resolve) => {
      try {
        const tx = db.transaction('meta', 'readonly');
        const store = tx.objectStore('meta');
        const req = store.get(scopedKey);
        req.onsuccess = () => {
          const rec = req.result as { key: string; value: WorkspaceOfflineSnapshot } | undefined;
          if (rec?.value) {
            resolve(rec.value);
            return;
          }
          const legacyReq = store.get('workspace_snapshot_v1');
          legacyReq.onsuccess = () => {
            const leg = legacyReq.result as { key: string; value: WorkspaceOfflineSnapshot } | undefined;
            if (leg?.value) {
              const legScope = leg.value.serverUrl ? normalizeSyncServerKey(leg.value.serverUrl) : '';
              if (!legScope || scope === 'default' || legScope === scope) {
                resolve(leg.value);
                return;
              }
            }
            resolve(this.lsGet<WorkspaceOfflineSnapshot | null>(scopedKey, null));
          };
          legacyReq.onerror = () => resolve(this.lsGet<WorkspaceOfflineSnapshot | null>(scopedKey, null));
        };
        req.onerror = () => resolve(this.lsGet<WorkspaceOfflineSnapshot | null>(scopedKey, null));
      } catch {
        resolve(this.lsGet<WorkspaceOfflineSnapshot | null>(scopedKey, null));
      }
    });
  }

  private async loadLegacyTranscriptSnapshots(): Promise<Record<string, PersistedTranscriptSnapshot>> {
    const lsLegacy = this.lsGet<Record<string, PersistedTranscriptSnapshot>>(
      LEGACY_TRANSCRIPT_KEY,
      {}
    );
    const db = await this.openDb();
    if (!db) {
      return lsLegacy;
    }
    return new Promise((resolve) => {
      try {
        const tx = db.transaction('meta', 'readonly');
        const req = tx.objectStore('meta').get(LEGACY_TRANSCRIPT_KEY);
        req.onsuccess = () => {
          const rec = req.result as
            | { key: string; value: Record<string, PersistedTranscriptSnapshot> }
            | undefined;
          resolve(rec?.value ?? lsLegacy);
        };
        req.onerror = () => resolve(lsLegacy);
      } catch {
        resolve(lsLegacy);
      }
    });
  }

  private saveTranscriptSnapshotToLocalStorage(
    agentId: string,
    record: PersistedTranscriptSnapshot
  ): void {
    // Strictly cap localStorage fallback (2 sessions x 20 messages) so transcript fallbacks
    // can NEVER trigger QuotaExceededError and starve critical auth/settings keys!
    const compact = trimTranscriptSnapshotForPersistence(
      record,
      MAX_LS_FALLBACK_TRANSCRIPT_MESSAGES
    );
    const snapKey = `${TRANSCRIPT_SNAP_PREFIX}${agentId}`;
    this.lsSet(snapKey, compact);
    const index = this.lsGet<Record<string, number>>(TRANSCRIPT_INDEX_KEY, {});
    index[agentId] = compact.updatedAt;
    const entries = Object.entries(index).sort((a, b) => b[1] - a[1]);
    const nextIndex: Record<string, number> = {};
    for (const [id, ts] of entries.slice(0, MAX_LS_FALLBACK_TRANSCRIPT_SESSIONS)) {
      nextIndex[id] = ts;
    }
    for (const [staleId] of entries.slice(MAX_LS_FALLBACK_TRANSCRIPT_SESSIONS)) {
      if (staleId !== agentId) {
        this.lsRemove(`${TRANSCRIPT_SNAP_PREFIX}${staleId}`);
      }
    }
    this.lsSet(TRANSCRIPT_INDEX_KEY, nextIndex);
  }

  private transcriptSnapKey(agentId: string, serverUrl?: string): string {
    const scope = serverUrl
      ? normalizeSyncServerKey(serverUrl) || this.activeServerScope
      : this.activeServerScope;
    return `${TRANSCRIPT_SNAP_V2_PREFIX}${scope}:${agentId}`;
  }

  private transcriptIndexKey(serverUrl?: string): string {
    const scope = serverUrl
      ? normalizeSyncServerKey(serverUrl) || this.activeServerScope
      : this.activeServerScope;
    return `${TRANSCRIPT_INDEX_KEY}:${scope}`;
  }

  async loadTranscriptSnapshot(
    agentId: string,
    serverUrl?: string
  ): Promise<PersistedTranscriptSnapshot | null> {
    if (!agentId) return null;
    const scopedKey = this.transcriptSnapKey(agentId, serverUrl);
    const legacyKey = `${TRANSCRIPT_SNAP_PREFIX}${agentId}`;
    const lsSnap = this.lsGet<PersistedTranscriptSnapshot | null>(legacyKey, null);

    const db = await this.openDb();
    if (!db) {
      if (lsSnap) return lsSnap;
      const legacy = this.lsGet<Record<string, PersistedTranscriptSnapshot>>(
        LEGACY_TRANSCRIPT_KEY,
        {}
      );
      return legacy[agentId] ?? null;
    }

    const idbSnap = await new Promise<PersistedTranscriptSnapshot | null>((resolve) => {
      try {
        const tx = db.transaction('meta', 'readonly');
        const store = tx.objectStore('meta');
        const req = store.get(scopedKey);
        req.onsuccess = () => {
          const rec = req.result as { key: string; value: PersistedTranscriptSnapshot } | undefined;
          if (rec?.value) {
            resolve(rec.value);
            return;
          }
          const legReq = store.get(legacyKey);
          legReq.onsuccess = () => {
            const legRec = legReq.result as
              | { key: string; value: PersistedTranscriptSnapshot }
              | undefined;
            resolve(legRec?.value ?? null);
          };
          legReq.onerror = () => resolve(null);
        };
        req.onerror = () => resolve(null);
      } catch {
        resolve(null);
      }
    });

    if (idbSnap && lsSnap) {
      return idbSnap.messages.length >= lsSnap.messages.length ? idbSnap : lsSnap;
    }
    if (idbSnap) return idbSnap;
    if (lsSnap) return lsSnap;

    const legacy = await this.loadLegacyTranscriptSnapshots();
    return legacy[agentId] ?? null;
  }

  async loadAllTranscriptSnapshots(
    serverUrl?: string
  ): Promise<Record<string, PersistedTranscriptSnapshot>> {
    const scope = serverUrl
      ? normalizeSyncServerKey(serverUrl) || this.activeServerScope
      : this.activeServerScope;
    const scopedPrefix = `${TRANSCRIPT_SNAP_V2_PREFIX}${scope}:`;
    const merged: Record<string, PersistedTranscriptSnapshot> = {};

    const db = await this.openDb();
    if (!db) {
      const lsIndex = this.lsGet<Record<string, number>>(TRANSCRIPT_INDEX_KEY, {});
      for (const id of Object.keys(lsIndex)) {
        const snap = this.lsGet<PersistedTranscriptSnapshot | null>(
          `${TRANSCRIPT_SNAP_PREFIX}${id}`,
          null
        );
        if (snap && Array.isArray(snap.messages)) {
          merged[id] = snap;
        }
      }
      return merged;
    }

    // 1. Load server-scoped v2 snapshots first
    const scopedRecords = await new Promise<
      Array<{ key: string; value: PersistedTranscriptSnapshot }>
    >((resolve) => {
      try {
        const tx = db.transaction('meta', 'readonly');
        const store = tx.objectStore('meta');
        const range =
          typeof IDBKeyRange !== 'undefined'
            ? IDBKeyRange.bound(scopedPrefix, `${scopedPrefix}\uffff`)
            : undefined;
        const req = range ? store.getAll(range) : store.getAll();
        req.onsuccess = () => {
          resolve(
            (req.result as Array<{ key: string; value: PersistedTranscriptSnapshot }>) ?? []
          );
        };
        req.onerror = () => resolve([]);
      } catch {
        resolve([]);
      }
    });

    for (const rec of scopedRecords) {
      if (!rec?.key || !rec.key.startsWith(scopedPrefix)) continue;
      const id = rec.key.slice(scopedPrefix.length);
      if (!id || !rec.value) continue;
      merged[id] = rec.value;
    }

    // 2. Fall back to legacy pre-v2 unscoped keys ONLY when this server has no v2 keys yet
    if (Object.keys(merged).length === 0) {
      const legacyRecords = await new Promise<
        Array<{ key: string; value: PersistedTranscriptSnapshot }>
      >((resolve) => {
        try {
          const tx = db.transaction('meta', 'readonly');
          const store = tx.objectStore('meta');
          const range =
            typeof IDBKeyRange !== 'undefined'
              ? IDBKeyRange.bound(TRANSCRIPT_SNAP_PREFIX, `${TRANSCRIPT_SNAP_PREFIX}\uffff`)
              : undefined;
          const req = range ? store.getAll(range) : store.getAll();
          req.onsuccess = () => {
            resolve(
              (req.result as Array<{ key: string; value: PersistedTranscriptSnapshot }>) ?? []
            );
          };
          req.onerror = () => resolve([]);
        } catch {
          resolve([]);
        }
      });

      for (const rec of legacyRecords) {
        if (!rec?.key || !rec.key.startsWith(TRANSCRIPT_SNAP_PREFIX)) continue;
        const id = rec.key.slice(TRANSCRIPT_SNAP_PREFIX.length);
        if (!id || !rec.value) continue;
        if (!merged[id] || rec.value.updatedAt >= merged[id].updatedAt) {
          merged[id] = rec.value;
        }
      }
    }

    return merged;
  }

  async saveTranscriptSnapshot(
    agentId: string,
    snap: Omit<PersistedTranscriptSnapshot, 'updatedAt'>,
    serverUrl?: string
  ): Promise<void> {
    if (!agentId) return;
    const now = Date.now();
    const incoming: PersistedTranscriptSnapshot = trimTranscriptSnapshotForPersistence(
      {
        source: snap.source,
        messages: Array.isArray(snap.messages) ? snap.messages : [],
        fingerprint: snap.fingerprint,
        updatedAt: now,
        totalCount: snap.totalCount,
        startIndex: snap.startIndex,
        hasMore: snap.hasMore,
      },
      MAX_TRANSCRIPT_MESSAGES
    );
    const snapKey = this.transcriptSnapKey(agentId, serverUrl);
    const indexKey = this.transcriptIndexKey(serverUrl);
    const scope = serverUrl
      ? normalizeSyncServerKey(serverUrl) || this.activeServerScope
      : this.activeServerScope;
    const scopedPrefix = `${TRANSCRIPT_SNAP_V2_PREFIX}${scope}:`;

    const db = await this.openDb();
    if (!db) {
      this.saveTranscriptSnapshotToLocalStorage(agentId, incoming);
      return;
    }

    await new Promise<boolean>((resolve) => {
      try {
        // Atomic read-before-write transaction: merges with any existing fuller snapshot so
        // smaller tail prefetches (limit=10 / boot limit=45) NEVER discard cached older history,
        // and updates only the lightweight per-server index to prune > 80 sessions.
        const tx = db.transaction('meta', 'readwrite');
        const store = tx.objectStore('meta');
        const existingReq = store.get(snapKey);
        existingReq.onsuccess = () => {
          const existingRec = existingReq.result as
            | { key: string; value: PersistedTranscriptSnapshot }
            | undefined;
          const merged = mergeTranscriptSnapshotForPersistence(
            existingRec?.value,
            incoming,
            MAX_TRANSCRIPT_MESSAGES
          );
          try {
            store.put({ key: snapKey, value: merged });
          } catch {
            // Fallback for callers that passed a Vue reactive Proxy (which IndexedDB cannot clone directly).
            store.put({ key: snapKey, value: JSON.parse(JSON.stringify(merged)) });
          }
        };

        const idxReq = store.get(indexKey);
        idxReq.onsuccess = () => {
          const rec = idxReq.result as { key: string; value: Record<string, number> } | undefined;
          const index: Record<string, number> = { ...(rec?.value ?? {}), [agentId]: now };
          const entries = Object.entries(index).sort((a, b) => b[1] - a[1]);
          const nextIndex: Record<string, number> = {};
          for (const [id, ts] of entries.slice(0, MAX_TRANSCRIPT_SESSIONS)) {
            nextIndex[id] = ts;
          }
          for (const [staleId] of entries.slice(MAX_TRANSCRIPT_SESSIONS)) {
            if (staleId !== agentId) {
              store.delete(`${scopedPrefix}${staleId}`);
            }
          }
          store.put({ key: indexKey, value: nextIndex });
        };

        tx.oncomplete = () => resolve(true);
        tx.onerror = () => resolve(false);
        tx.onabort = () => resolve(false);
      } catch {
        this.dbPromise = null;
        resolve(false);
      }
    });
  }

  async saveMobileConnectionBackup(backup: MobileConnectionBackup): Promise<void> {
    await this.setMetaValue(MOBILE_CONN_BACKUP_KEY, backup);
  }

  async loadMobileConnectionBackup(): Promise<MobileConnectionBackup | null> {
    return await this.getMetaValue<MobileConnectionBackup>(MOBILE_CONN_BACKUP_KEY);
  }

  private noteCacheKey(projectId: string | null | undefined, relPath: string, serverUrl?: string): string {
    const scope = serverUrl
      ? normalizeSyncServerKey(serverUrl) || this.activeServerScope
      : this.activeServerScope;
    const pid = (projectId || 'global').trim();
    return `${scope}:${pid}:${relPath}`;
  }

  async saveCachedNoteEntry(entry: Omit<PersistedNoteEntry, 'key' | 'serverScope' | 'updatedAt'> & { serverUrl?: string }): Promise<void> {
    const scope = entry.serverUrl
      ? normalizeSyncServerKey(entry.serverUrl) || this.activeServerScope
      : this.activeServerScope;
    const pid = (entry.projectId || 'global').trim();
    const record: PersistedNoteEntry = {
      key: `${scope}:${pid}:${entry.relPath}`,
      serverScope: scope,
      projectId: pid,
      relPath: entry.relPath,
      kind: entry.kind,
      content: entry.content,
      versionCount: entry.versionCount,
      baseVersion: entry.baseVersion,
      baseContent: entry.baseContent,
      dirty: entry.dirty,
      updatedAt: Date.now(),
    };
    const db = await this.openDb();
    if (!db || !db.objectStoreNames.contains('notes_cache')) {
      this.lsSet(`note:${record.key}`, record);
      return;
    }
    await new Promise<void>((resolve) => {
      try {
        const tx = db.transaction('notes_cache', 'readwrite');
        tx.objectStore('notes_cache').put(JSON.parse(JSON.stringify(record)));
        tx.oncomplete = () => resolve();
        tx.onerror = () => resolve();
        tx.onabort = () => resolve();
      } catch {
        this.dbPromise = null;
        resolve();
      }
    });
  }

  async loadCachedNoteEntry(
    projectId: string | null | undefined,
    relPath: string,
    serverUrl?: string
  ): Promise<PersistedNoteEntry | null> {
    const key = this.noteCacheKey(projectId, relPath, serverUrl);
    const db = await this.openDb();
    if (!db || !db.objectStoreNames.contains('notes_cache')) {
      return this.lsGet<PersistedNoteEntry | null>(`note:${key}`, null);
    }
    return new Promise((resolve) => {
      try {
        const tx = db.transaction('notes_cache', 'readonly');
        const req = tx.objectStore('notes_cache').get(key);
        req.onsuccess = () => {
          resolve((req.result as PersistedNoteEntry | undefined) ?? null);
        };
        req.onerror = () => resolve(null);
      } catch {
        resolve(null);
      }
    });
  }

  async upsertNotesOutboxEntry(
    entry: Omit<NotesOutboxEntry, 'id' | 'serverScope'> & { serverUrl?: string }
  ): Promise<NotesOutboxEntry> {
    const scope = entry.serverUrl
      ? normalizeSyncServerKey(entry.serverUrl) || this.activeServerScope
      : this.activeServerScope;
    const pid = entry.projectId || 'global';
    const full: NotesOutboxEntry = {
      ...entry,
      id: `${scope}:${pid}:${entry.kind}:${entry.relPath}`,
      serverScope: scope,
    };
    const db = await this.openDb();
    if (!db || !db.objectStoreNames.contains('notes_outbox')) {
      const list = this.lsGet<NotesOutboxEntry[]>('notes_outbox', []);
      const idx = list.findIndex((i) => i.id === full.id);
      if (idx >= 0) list[idx] = full;
      else list.push(full);
      this.lsSet('notes_outbox', list);
      return full;
    }
    await new Promise<void>((resolve) => {
      try {
        const tx = db.transaction('notes_outbox', 'readwrite');
        tx.objectStore('notes_outbox').put(JSON.parse(JSON.stringify(full)));
        tx.oncomplete = () => resolve();
        tx.onerror = () => resolve();
        tx.onabort = () => resolve();
      } catch {
        this.dbPromise = null;
        resolve();
      }
    });
    return full;
  }

  async listNotesOutbox(serverUrl?: string): Promise<NotesOutboxEntry[]> {
    const scope = serverUrl
      ? normalizeSyncServerKey(serverUrl) || this.activeServerScope
      : this.activeServerScope;
    const db = await this.openDb();
    if (!db || !db.objectStoreNames.contains('notes_outbox')) {
      return this.lsGet<NotesOutboxEntry[]>('notes_outbox', []).filter(
        (e) => e.serverScope === scope
      );
    }
    return new Promise((resolve) => {
      try {
        const tx = db.transaction('notes_outbox', 'readonly');
        const idx = tx.objectStore('notes_outbox').index('by_server');
        const req = idx.getAll(IDBKeyRange.only(scope));
        req.onsuccess = () => {
          const list = ((req.result as NotesOutboxEntry[]) ?? []).sort((a, b) =>
            a.queuedAt.localeCompare(b.queuedAt)
          );
          resolve(list);
        };
        req.onerror = () => resolve([]);
      } catch {
        resolve([]);
      }
    });
  }

  async removeNotesOutboxEntry(id: string): Promise<void> {
    const lsList = this.lsGet<NotesOutboxEntry[]>('notes_outbox', []);
    if (lsList.length > 0) {
      this.lsSet(
        'notes_outbox',
        lsList.filter((e) => e.id !== id)
      );
    }
    const db = await this.openDb();
    if (!db || !db.objectStoreNames.contains('notes_outbox')) return;
    await new Promise<void>((resolve) => {
      try {
        const tx = db.transaction('notes_outbox', 'readwrite');
        tx.objectStore('notes_outbox').delete(id);
        tx.oncomplete = () => resolve();
        tx.onerror = () => resolve();
        tx.onabort = () => resolve();
      } catch {
        this.dbPromise = null;
        resolve();
      }
    });
  }

  async getMetaValue<T>(key: string): Promise<T | null> {
    if (!key) return null;
    const db = await this.openDb();
    if (!db) {
      return this.lsGet<T | null>(`meta:${key}`, null);
    }
    return new Promise((resolve) => {
      try {
        const tx = db.transaction('meta', 'readonly');
        const req = tx.objectStore('meta').get(key);
        req.onsuccess = () => {
          const rec = req.result as { key: string; value: T } | undefined;
          resolve(rec?.value ?? this.lsGet<T | null>(`meta:${key}`, null));
        };
        req.onerror = () => resolve(this.lsGet<T | null>(`meta:${key}`, null));
      } catch {
        resolve(this.lsGet<T | null>(`meta:${key}`, null));
      }
    });
  }

  async setMetaValue<T>(key: string, value: T): Promise<void> {
    if (!key) return;
    const clean = JSON.parse(JSON.stringify(value)) as T;
    const db = await this.openDb();
    if (!db) {
      this.lsSet(`meta:${key}`, clean);
      return;
    }
    await new Promise<void>((resolve) => {
      try {
        const tx = db.transaction('meta', 'readwrite');
        tx.objectStore('meta').put({ key, value: clean });
        tx.oncomplete = () => resolve();
        tx.onerror = () => resolve();
        tx.onabort = () => resolve();
      } catch {
        this.dbPromise = null;
        this.lsSet(`meta:${key}`, clean);
        resolve();
      }
    });
  }

  async deleteMetaValue(key: string): Promise<void> {
    if (!key) return;
    this.lsRemove(`meta:${key}`);
    const db = await this.openDb();
    if (!db) return;
    await new Promise<void>((resolve) => {
      try {
        const tx = db.transaction('meta', 'readwrite');
        tx.objectStore('meta').delete(key);
        tx.oncomplete = () => resolve();
        tx.onerror = () => resolve();
        tx.onabort = () => resolve();
      } catch {
        this.dbPromise = null;
        resolve();
      }
    });
  }

  /**
   * Clears all locally cached workspace snapshots, transcripts, events, outbox entries, drafts,
   * SpecFlow caches, notepad offline vault/dispatches, and device sessions from IndexedDB and
   * localStorage (called on account / cloud session sign-out).
   */
  async clearAllLocalData(): Promise<void> {
    try {
      if (typeof localStorage !== 'undefined') {
        const sensitiveExactKeys = new Set([
          'ae_sdd_notepad_offline_vault_v1',
          'ae_sdd_notepad_dispatches_v2',
          'ae_device_sessions_v1',
          'ae_default_session_by_project_v1',
        ]);
        for (let i = localStorage.length - 1; i >= 0; i--) {
          const key = localStorage.key(i);
          if (
            key &&
            (key.startsWith(LS_PREFIX) ||
              key.startsWith('metrodeck.specflow.v1.') ||
              key.startsWith('ae_draft:') ||
              key.startsWith('ae_specflow_agent_draft:') ||
              sensitiveExactKeys.has(key))
          ) {
            localStorage.removeItem(key);
          }
        }
      }
    } catch {
      // ignore storage errors
    }

    const db = await this.openDb();
    if (!db) return;

    await new Promise<void>((resolve) => {
      try {
        const storeNames = [
          'meta',
          'outbox',
          'events',
          'server_events',
          'drafts',
          'notes_cache',
          'notes_outbox',
        ].filter((name) => db.objectStoreNames.contains(name));
        if (storeNames.length === 0) {
          resolve();
          return;
        }
        const tx = db.transaction(storeNames, 'readwrite');
        for (const name of storeNames) {
          tx.objectStore(name).clear();
        }
        tx.oncomplete = () => resolve();
        tx.onerror = () => resolve();
        tx.onabort = () => resolve();
      } catch {
        this.dbPromise = null;
        resolve();
      }
    });
  }
}

export const durableStorage = new DurableStorage();
