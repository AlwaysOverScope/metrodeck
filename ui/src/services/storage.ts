import type { CommandAck, OutboxEntry, ServerEvent } from '@/types/protocol';

const DB_NAME = 'metrodeck_durable_v1';
const DB_VERSION = 1;
const LS_PREFIX = 'ae_durable_v1:';
const TRANSCRIPT_SNAP_PREFIX = 'transcript_snap:';
const TRANSCRIPT_INDEX_KEY = 'transcript_snap_index_v2';
const LEGACY_TRANSCRIPT_KEY = 'transcript_snapshots_v1';
const MAX_TRANSCRIPT_MESSAGES = 300;
const MAX_TRANSCRIPT_SESSIONS = 80;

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

  async listCachedEvents(limit = 150): Promise<ServerEvent[]> {
    const db = await this.openDb();
    if (!db) {
      return this.lsGet<ServerEvent[]>('events', []).slice(-limit);
    }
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

  async appendCachedEvents(events: ServerEvent[]): Promise<void> {
    if (events.length === 0) return;
    const db = await this.openDb();
    if (!db) {
      const map = new Map<number, ServerEvent>();
      for (const e of this.lsGet<ServerEvent[]>('events', [])) map.set(e.seq, e);
      for (const e of events) map.set(e.seq, e);
      const merged = Array.from(map.values())
        .sort((a, b) => a.seq - b.seq)
        .slice(-250);
      this.lsSet('events', merged);
      return;
    }
    await new Promise<void>((resolve) => {
      try {
        const tx = db.transaction('events', 'readwrite');
        const store = tx.objectStore('events');
        for (const ev of events) {
          store.put(JSON.parse(JSON.stringify(ev)));
        }
        // Keep IDB bounded to the latest 250 events so mobile storage never grows unbounded
        const keysReq = store.getAllKeys();
        keysReq.onsuccess = () => {
          const keys = (keysReq.result as number[]) ?? [];
          if (keys.length > 250) {
            keys.sort((a, b) => a - b);
            const excess = keys.length - 250;
            for (let i = 0; i < excess; i++) {
              store.delete(keys[i]);
            }
          }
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
    const db = await this.openDb();
    if (!db) {
      this.lsSet('workspace_snapshot_v1', clean);
      return;
    }
    await new Promise<void>((resolve) => {
      try {
        const tx = db.transaction('meta', 'readwrite');
        tx.objectStore('meta').put({ key: 'workspace_snapshot_v1', value: clean });
        tx.oncomplete = () => resolve();
        tx.onerror = () => resolve();
        tx.onabort = () => resolve();
      } catch {
        this.dbPromise = null;
        this.lsSet('workspace_snapshot_v1', clean);
        resolve();
      }
    });
  }

  async loadWorkspaceSnapshot(): Promise<WorkspaceOfflineSnapshot | null> {
    const db = await this.openDb();
    if (!db) {
      return this.lsGet<WorkspaceOfflineSnapshot | null>('workspace_snapshot_v1', null);
    }
    return new Promise((resolve) => {
      try {
        const tx = db.transaction('meta', 'readonly');
        const req = tx.objectStore('meta').get('workspace_snapshot_v1');
        req.onsuccess = () => {
          const rec = req.result as { key: string; value: WorkspaceOfflineSnapshot } | undefined;
          resolve(rec?.value ?? this.lsGet<WorkspaceOfflineSnapshot | null>('workspace_snapshot_v1', null));
        };
        req.onerror = () =>
          resolve(this.lsGet<WorkspaceOfflineSnapshot | null>('workspace_snapshot_v1', null));
      } catch {
        resolve(this.lsGet<WorkspaceOfflineSnapshot | null>('workspace_snapshot_v1', null));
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
    const snapKey = `${TRANSCRIPT_SNAP_PREFIX}${agentId}`;
    this.lsSet(snapKey, record);
    const index = this.lsGet<Record<string, number>>(TRANSCRIPT_INDEX_KEY, {});
    index[agentId] = record.updatedAt;
    const entries = Object.entries(index).sort((a, b) => b[1] - a[1]);
    const nextIndex: Record<string, number> = {};
    for (const [id, ts] of entries.slice(0, MAX_TRANSCRIPT_SESSIONS)) {
      nextIndex[id] = ts;
    }
    for (const [staleId] of entries.slice(MAX_TRANSCRIPT_SESSIONS)) {
      if (staleId !== agentId) {
        this.lsRemove(`${TRANSCRIPT_SNAP_PREFIX}${staleId}`);
      }
    }
    this.lsSet(TRANSCRIPT_INDEX_KEY, nextIndex);
  }

  async loadTranscriptSnapshot(agentId: string): Promise<PersistedTranscriptSnapshot | null> {
    if (!agentId) return null;
    const snapKey = `${TRANSCRIPT_SNAP_PREFIX}${agentId}`;
    const lsSnap = this.lsGet<PersistedTranscriptSnapshot | null>(snapKey, null);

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
        const req = tx.objectStore('meta').get(snapKey);
        req.onsuccess = () => {
          const rec = req.result as { key: string; value: PersistedTranscriptSnapshot } | undefined;
          resolve(rec?.value ?? null);
        };
        req.onerror = () => resolve(null);
      } catch {
        resolve(null);
      }
    });

    if (idbSnap && lsSnap) {
      return lsSnap.updatedAt > idbSnap.updatedAt ? lsSnap : idbSnap;
    }
    if (idbSnap) return idbSnap;
    if (lsSnap) return lsSnap;

    // Backwards compatibility: fall back to legacy single-blob key on first miss
    const legacy = await this.loadLegacyTranscriptSnapshots();
    return legacy[agentId] ?? null;
  }

  async loadAllTranscriptSnapshots(): Promise<Record<string, PersistedTranscriptSnapshot>> {
    const merged: Record<string, PersistedTranscriptSnapshot> = {};

    // Start with legacy blob so pre-upgrade sessions remain available until overwritten
    const legacy = await this.loadLegacyTranscriptSnapshots();
    for (const [id, snap] of Object.entries(legacy)) {
      if (snap && Array.isArray(snap.messages)) {
        merged[id] = snap;
      }
    }

    // Overlay per-session localStorage snapshots (if any fallback writes occurred)
    const lsIndex = this.lsGet<Record<string, number>>(TRANSCRIPT_INDEX_KEY, {});
    for (const id of Object.keys(lsIndex)) {
      const snap = this.lsGet<PersistedTranscriptSnapshot | null>(
        `${TRANSCRIPT_SNAP_PREFIX}${id}`,
        null
      );
      if (snap && (!merged[id] || snap.updatedAt >= merged[id].updatedAt)) {
        merged[id] = snap;
      }
    }

    const db = await this.openDb();
    if (!db) {
      return merged;
    }

    const idbRecords = await new Promise<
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

    for (const rec of idbRecords) {
      if (!rec?.key || !rec.key.startsWith(TRANSCRIPT_SNAP_PREFIX)) continue;
      const id = rec.key.slice(TRANSCRIPT_SNAP_PREFIX.length);
      if (!id || !rec.value) continue;
      if (!merged[id] || rec.value.updatedAt >= merged[id].updatedAt) {
        merged[id] = rec.value;
      }
    }

    return merged;
  }

  async saveTranscriptSnapshot(
    agentId: string,
    snap: Omit<PersistedTranscriptSnapshot, 'updatedAt'>
  ): Promise<void> {
    if (!agentId) return;
    const trimmedMsgs = Array.isArray(snap.messages)
      ? snap.messages.slice(-MAX_TRANSCRIPT_MESSAGES)
      : [];
    const now = Date.now();
    const record: PersistedTranscriptSnapshot = {
      source: snap.source,
      messages: JSON.parse(JSON.stringify(trimmedMsgs)) as unknown[],
      fingerprint: snap.fingerprint,
      updatedAt: now,
      totalCount: snap.totalCount,
      startIndex: snap.startIndex,
      hasMore: snap.hasMore,
    };
    const snapKey = `${TRANSCRIPT_SNAP_PREFIX}${agentId}`;

    const db = await this.openDb();
    if (!db) {
      this.saveTranscriptSnapshotToLocalStorage(agentId, record);
      return;
    }

    const ok = await new Promise<boolean>((resolve) => {
      try {
        // Atomic single-transaction write: stores this session under its own key
        // (`transcript_snap:${agentId}`) and updates only the lightweight index to prune > 40 sessions.
        const tx = db.transaction('meta', 'readwrite');
        const store = tx.objectStore('meta');
        store.put({ key: snapKey, value: record });

        const idxReq = store.get(TRANSCRIPT_INDEX_KEY);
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
              store.delete(`${TRANSCRIPT_SNAP_PREFIX}${staleId}`);
            }
          }
          store.put({ key: TRANSCRIPT_INDEX_KEY, value: nextIndex });
        };

        tx.oncomplete = () => resolve(true);
        tx.onerror = () => resolve(false);
        tx.onabort = () => resolve(false);
      } catch {
        this.dbPromise = null;
        resolve(false);
      }
    });

    if (!ok) {
      this.saveTranscriptSnapshotToLocalStorage(agentId, record);
    }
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
        ]);
        for (let i = localStorage.length - 1; i >= 0; i--) {
          const key = localStorage.key(i);
          if (
            key &&
            (key.startsWith(LS_PREFIX) ||
              key.startsWith('metrodeck.specflow.v1.') ||
              key.startsWith('ae_draft:') ||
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
        const storeNames = ['meta', 'outbox', 'events', 'drafts'].filter((name) =>
          db.objectStoreNames.contains(name)
        );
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
