//! Durable SQLite (WAL) persistence engine, monotonic event log, and idempotency ledger.
//!
//! All state transitions append a strictly-ordered `ServerEvent` and optionally broadcast
//! live notifications to active SSE subscribers, enabling subway-proof offline sync.

use std::path::Path;
use std::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use metrodeck_protocol::{
    AgentRuntime, AgentSessionSpec, AiProviderKind, ApprovalItem, ApprovalKind, ApprovalStatus,
    BillingMode, CommandAck, Entity, EntityKind, EntityStatus, ExtensionPackage, HealthState,
    HostSpec, InfraLeaseAuditAction, InfraLeaseAuditEvent, InfraLeaseStatus, InfraSnapshot,
    InfraTelemetryIngest, InfraTokenFamilyInfo, IntegrationStatus, IntegrationUsageConfig,
    ManagedInfraSpec, NotificationRecord, PermissionRule, Project, ProjectInfraBinding,
    ProjectResource, ProjectSecretSpec, ProviderIntegration, ServerEvent, TaskItem, TaskStatus,
    ToolDefinition, UpdateTaskRequest, UpsertEntityRequest, UsageRecord,
};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde_json::Value;
use thiserror::Error;
use tokio::sync::broadcast;
use uuid::Uuid;

pub mod migrations;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("unsupported database schema version v{found} (this build supports up to v{max_supported}; please upgrade MetroDeck)")]
    UnsupportedSchemaVersion { found: u32, max_supported: u32 },
    #[error("store lock poisoned")]
    LockPoisoned,
    #[error("invalid database path: {0}")]
    InvalidPath(String),
    #[error("forbidden: {0}")]
    Forbidden(String),
    #[error("conflict: {0}")]
    Conflict(String),
}

pub type StoreResult<T> = Result<T, StoreError>;

/// Number of dedicated read-only SQLite WAL connections opened for file-backed stores.
const READ_POOL_SIZE: usize = 4;

/// Thread-safe handle to the durable `metrodeck` SQLite store + live event broadcast bus.
#[derive(Clone)]
pub struct Store {
    conn: Arc<Mutex<Connection>>,
    /// Small pool of dedicated read-only SQLite WAL connections for file-backed stores so
    /// concurrent HTTP reads (`/api/v1/agents`, `/transcript`, SSE catch-up, settings) never
    /// head-of-line block behind SQLite write transactions, WAL checkpoints, or another slow read.
    /// Falls back to `conn` for `:memory:` test stores.
    read_conns: Arc<Vec<Mutex<Connection>>>,
    read_rr: Arc<AtomicUsize>,
    event_tx: broadcast::Sender<ServerEvent>,
    /// Monotonic cached `MAX(seq)` updated on every `append_event` so `/healthz` and lightweight
    /// cursor checks never stall behind the SQLite write mutex during WAL checkpoints or disk I/O.
    latest_seq_cache: Arc<AtomicI64>,
    /// Monotonic generation bumped on every `system_settings` write so hot-path caches
    /// (such as OIDC audience resolution in `/health` and `daemon_auth_middleware`) stay exact
    /// with zero SQLite locking or disk I/O.
    system_settings_version: Arc<AtomicU64>,
}

impl Store {
    /// Open (or create) a durable WAL-mode SQLite database at `path`.
    pub fn open(path: impl AsRef<Path>) -> StoreResult<Self> {
        let path_ref = path.as_ref();
        if let Ok(meta) = std::fs::symlink_metadata(path_ref) {
            if meta.file_type().is_symlink() {
                return Err(StoreError::InvalidPath(format!(
                    "refusing symlink database path '{}'",
                    path_ref.display()
                )));
            }
        }
        for suffix in ["-wal", "-shm"] {
            let sidecar = std::path::PathBuf::from(format!("{}{suffix}", path_ref.display()));
            if let Ok(meta) = std::fs::symlink_metadata(&sidecar) {
                if meta.file_type().is_symlink() {
                    return Err(StoreError::InvalidPath(format!(
                        "refusing symlink database sidecar '{}'",
                        sidecar.display()
                    )));
                }
            }
        }
        if let Some(parent) = path_ref.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        let newly_created = std::fs::symlink_metadata(path_ref).is_err();
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            let mode = std::fs::Permissions::from_mode(0o600);
            if newly_created {
                let _ = std::fs::OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .mode(0o600)
                    .open(path_ref);
            } else {
                let _ = std::fs::set_permissions(path_ref, mode.clone());
            }
            for suffix in ["-wal", "-shm"] {
                let sidecar = std::path::PathBuf::from(format!("{}{suffix}", path_ref.display()));
                if sidecar.exists() {
                    let _ = std::fs::set_permissions(sidecar, mode.clone());
                }
            }
        }
        let conn = Connection::open(path_ref)?;
        let store = Self::init_connection(conn, Some(path_ref))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::Permissions::from_mode(0o600);
            let _ = std::fs::set_permissions(path_ref, mode.clone());
            for suffix in ["-wal", "-shm"] {
                let sidecar = std::path::PathBuf::from(format!("{}{suffix}", path_ref.display()));
                if sidecar.exists() {
                    let _ = std::fs::set_permissions(sidecar, mode.clone());
                }
            }
        }
        Ok(store)
    }

    /// Open an isolated in-memory SQLite database (great for tests and ephemeral sandboxes).
    pub fn open_in_memory() -> StoreResult<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init_connection(conn, None)
    }

    fn init_connection(conn: Connection, db_path: Option<&Path>) -> StoreResult<Self> {
        #[cfg(target_pointer_width = "64")]
        const MMAP_BYTES: &str = "268435456"; // 256 MiB shared OS page-cache mmap
        #[cfg(not(target_pointer_width = "64"))]
        const MMAP_BYTES: &str = "33554432"; // 32 MiB on 32-bit targets

        conn.execute_batch(&format!(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;
             PRAGMA temp_store = MEMORY;
             PRAGMA cache_size = -16384;
             PRAGMA mmap_size = {MMAP_BYTES};
             PRAGMA wal_autocheckpoint = 4000;
             PRAGMA journal_size_limit = 67108864;"
        ))?;
        migrations::run_migrations_with_backup(&conn, db_path)?;
        // Non-breaking composite indexes for fast filtered transcript overlays and recent-type
        // lookups without bumping CURRENT_SCHEMA_VERSION (preserves rollback compatibility).
        let _ = conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_events_entity_type_seq
                ON events(entity_id, event_type, seq DESC);
             CREATE INDEX IF NOT EXISTS idx_events_type_seq
                ON events(event_type, seq DESC);",
        );
        let initial_seq: i64 = conn
            .query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))
            .unwrap_or(0);
        let mut pool = Vec::new();
        if let Some(p) = db_path {
            let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
            let read_pragmas = format!(
                "PRAGMA query_only = ON;
                 PRAGMA busy_timeout = 5000;
                 PRAGMA temp_store = MEMORY;
                 PRAGMA cache_size = -16384;
                 PRAGMA mmap_size = {MMAP_BYTES};"
            );
            for _ in 0..READ_POOL_SIZE {
                if let Ok(rc) = Connection::open_with_flags(p, flags) {
                    let _ = rc.execute_batch(&read_pragmas);
                    pool.push(Mutex::new(rc));
                }
            }
        }
        let (event_tx, _) = broadcast::channel(2048);
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            read_conns: Arc::new(pool),
            read_rr: Arc::new(AtomicUsize::new(0)),
            event_tx,
            latest_seq_cache: Arc::new(AtomicI64::new(initial_seq)),
            system_settings_version: Arc::new(AtomicU64::new(1)),
        })
    }

    /// Inspect the current SQLite schema version and applied migration history.
    pub fn schema_info(&self) -> StoreResult<migrations::StoreSchemaInfo> {
        let conn = self.read_lock()?;
        migrations::inspect_schema_info(&conn)
    }

    /// Subscribe to live server events as they are durably appended.
    pub fn subscribe_events(&self) -> broadcast::Receiver<ServerEvent> {
        self.event_tx.subscribe()
    }

    fn lock(&self) -> StoreResult<std::sync::MutexGuard<'_, Connection>> {
        self.conn.lock().map_err(|_| StoreError::LockPoisoned)
    }

    fn read_lock(&self) -> StoreResult<std::sync::MutexGuard<'_, Connection>> {
        let n = self.read_conns.len();
        if n == 0 {
            return self.lock();
        }
        let start = self.read_rr.fetch_add(1, Ordering::Relaxed) % n;
        // Prefer an uncontended reader slot before blocking on any slot.
        for offset in 0..n {
            if let Ok(guard) = self.read_conns[(start + offset) % n].try_lock() {
                return Ok(guard);
            }
        }
        self.read_conns[start]
            .lock()
            .map_err(|_| StoreError::LockPoisoned)
    }

    /// Lock-free monotonic generation counter incremented whenever `system_settings` changes.
    pub fn system_settings_version(&self) -> u64 {
        self.system_settings_version.load(Ordering::Acquire)
    }

    // -------------------------------------------------------------------------
    // Monotonic Event Log
    // -------------------------------------------------------------------------

    /// Durably append an event to the monotonic log and fan it out to live subscribers.
    pub fn append_event(
        &self,
        event_type: impl Into<String>,
        entity_id: Option<String>,
        project_id: Option<String>,
        payload: Value,
    ) -> StoreResult<ServerEvent> {
        let event_id = Uuid::now_v7().to_string();
        let event_type = event_type.into();
        let created_at = Utc::now();
        let payload_json = serde_json::to_string(&payload)?;

        let seq = {
            let conn = self.lock()?;
            conn.execute(
                "INSERT INTO events (event_id, event_type, entity_id, project_id, payload_json, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    event_id,
                    event_type,
                    entity_id,
                    project_id,
                    payload_json,
                    created_at.to_rfc3339()
                ],
            )?;
            conn.last_insert_rowid()
        };
        self.latest_seq_cache.fetch_max(seq, Ordering::AcqRel);

        let ev = ServerEvent {
            seq,
            event_id,
            event_type,
            entity_id,
            project_id,
            payload,
            created_at,
        };
        let _ = self.event_tx.send(ev.clone());
        Ok(ev)
    }

    /// Broadcast a high-frequency ephemeral live event (such as `agent.transcript_updated`)
    /// directly to connected SSE subscribers without acquiring SQLite locks or writing to disk.
    ///
    /// Uses sentinel `seq = 0` so SSE streams forward the notification immediately without
    /// advancing or corrupting clients' durable `Last-Event-ID` cursor.
    pub fn broadcast_ephemeral_event(
        &self,
        event_type: impl Into<String>,
        entity_id: Option<String>,
        project_id: Option<String>,
        payload: Value,
    ) -> ServerEvent {
        let ev = ServerEvent {
            seq: 0,
            event_id: Uuid::now_v7().to_string(),
            event_type: event_type.into(),
            entity_id,
            project_id,
            payload,
            created_at: Utc::now(),
        };
        let _ = self.event_tx.send(ev.clone());
        ev
    }

    /// Run a non-blocking `PRAGMA wal_checkpoint(PASSIVE)` off the hot HTTP write path.
    /// Returns `(busy, log_frames, checkpointed_frames)`.
    pub fn wal_checkpoint_passive(&self) -> StoreResult<(i64, i64, i64)> {
        let conn = self.lock()?;
        let row = conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
        })?;
        Ok(row)
    }

    /// Delete up to `batch_size` obsolete rows from the `events` table in small, bounded
    /// transactions so old high-frequency pings and ancient history never bloat SQLite or cause
    /// slow disk scans, while strictly preserving the newest row (`seq < max_seq`) so `MAX(seq)`
    /// never regresses across restarts.
    pub fn prune_events_batch(
        &self,
        ephemeral_types: &[&str],
        max_durable_rows: usize,
        batch_size: usize,
    ) -> StoreResult<usize> {
        let batch = batch_size.clamp(1, 5000) as i64;
        let conn = self.lock()?;
        let max_seq: i64 = conn
            .query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))
            .unwrap_or(0);
        if max_seq <= 1 {
            return Ok(0);
        }

        // 1. Reclaim legacy ephemeral rows (e.g. historical `agent.transcript_updated` pings) first.
        if !ephemeral_types.is_empty() {
            let placeholders = (0..ephemeral_types.len())
                .map(|i| format!("?{}", i + 1))
                .collect::<Vec<_>>()
                .join(", ");
            let max_param = ephemeral_types.len() + 1;
            let limit_param = ephemeral_types.len() + 2;
            let sql = format!(
                "DELETE FROM events WHERE seq IN (
                    SELECT seq FROM events
                    WHERE event_type IN ({placeholders}) AND seq < ?{max_param}
                    ORDER BY seq ASC
                    LIMIT ?{limit_param}
                )"
            );
            let mut bound: Vec<&dyn rusqlite::ToSql> =
                Vec::with_capacity(ephemeral_types.len() + 2);
            for et in ephemeral_types {
                bound.push(et);
            }
            bound.push(&max_seq);
            bound.push(&batch);
            let deleted = conn.execute(&sql, bound.as_slice())?;
            if deleted > 0 {
                return Ok(deleted);
            }
        }

        // 2. Cap total retained durable rows to `max_durable_rows` (oldest-first, keeping max_seq).
        if max_durable_rows > 0 {
            let keep = max_durable_rows as i64;
            let cutoff: Option<i64> = conn
                .query_row(
                    "SELECT seq FROM events ORDER BY seq DESC LIMIT 1 OFFSET ?1",
                    params![keep],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(cutoff_seq) = cutoff {
                let effective_cutoff = cutoff_seq.min(max_seq - 1);
                if effective_cutoff > 0 {
                    let deleted = conn.execute(
                        "DELETE FROM events WHERE seq IN (
                            SELECT seq FROM events
                            WHERE seq <= ?1
                            ORDER BY seq ASC
                            LIMIT ?2
                        )",
                        params![effective_cutoff, batch],
                    )?;
                    return Ok(deleted);
                }
            }
        }

        Ok(0)
    }

    /// Fetch events strictly after `after_seq`, up to `limit` items, plus `(latest_seq, has_more)`.
    pub fn list_events_after(
        &self,
        after_seq: i64,
        limit: usize,
    ) -> StoreResult<(Vec<ServerEvent>, i64, bool)> {
        let capped = limit.clamp(1, 1000) as i64;
        let conn = self.read_lock()?;

        let latest_seq: i64 = conn
            .query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))?;
        self.latest_seq_cache
            .fetch_max(latest_seq, Ordering::AcqRel);

        let mut stmt = conn.prepare(
            "SELECT seq, event_id, event_type, entity_id, project_id, payload_json, created_at
             FROM events
             WHERE seq > ?1
             ORDER BY seq ASC
             LIMIT ?2",
        )?;

        let rows = stmt.query_map(params![after_seq, capped + 1], |row| {
            let payload_str: String = row.get(5)?;
            let created_str: String = row.get(6)?;
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
                payload_str,
                created_str,
            ))
        })?;

        let mut events = Vec::new();
        for row in rows {
            let (seq, event_id, event_type, entity_id, project_id, payload_str, created_str) =
                row?;
            let payload = serde_json::from_str(&payload_str).unwrap_or(Value::Null);
            let created_at = parse_dt(&created_str);
            events.push(ServerEvent {
                seq,
                event_id,
                event_type,
                entity_id,
                project_id,
                payload,
                created_at,
            });
        }

        let has_more = events.len() > capped as usize;
        if has_more {
            events.truncate(capped as usize);
        }

        Ok((events, latest_seq, has_more))
    }

    /// Lock-free read of the monotonic latest event sequence number.
    ///
    /// Initialized from SQLite on store open and monotonically advanced on every `append_event`,
    /// so `/healthz` and status probes never block on SQLite mutex contention or WAL checkpoints.
    pub fn latest_seq(&self) -> StoreResult<i64> {
        Ok(self.latest_seq_cache.load(Ordering::Acquire))
    }

    /// Acquire the SQLite connection lock to run a closure directly (test/diagnostic helper).
    #[doc(hidden)]
    pub fn with_connection_lock_for_test<T>(&self, f: impl FnOnce() -> T) -> StoreResult<T> {
        let _guard = self.lock()?;
        Ok(f())
    }

    /// Fetch the most recent `limit` events targeting a specific `entity_id` (returned in ascending
    /// `seq` order). Unlike `list_events_after(0, 1000)`, this never misses recent events once the
    /// global `events` table grows past 1000 rows.
    pub fn list_events_for_entity(
        &self,
        entity_id: &str,
        limit: usize,
    ) -> StoreResult<Vec<ServerEvent>> {
        let capped = limit.clamp(1, 2000) as i64;
        let conn = self.read_lock()?;
        let mut stmt = conn.prepare(
            "SELECT seq, event_id, event_type, entity_id, project_id, payload_json, created_at
             FROM events
             WHERE entity_id = ?1
             ORDER BY seq DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![entity_id, capped], |row| {
            let payload_str: String = row.get(5)?;
            let created_str: String = row.get(6)?;
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
                payload_str,
                created_str,
            ))
        })?;
        let mut events = Vec::new();
        for row in rows {
            let (seq, event_id, event_type, eid, project_id, payload_str, created_str) = row?;
            let payload = serde_json::from_str(&payload_str).unwrap_or(Value::Null);
            let created_at = parse_dt(&created_str);
            events.push(ServerEvent {
                seq,
                event_id,
                event_type,
                entity_id: eid,
                project_id,
                payload,
                created_at,
            });
        }
        events.reverse();
        Ok(events)
    }

    /// Fetch the most recent `limit` events targeting `entity_id` restricted to `event_types`
    /// (returned in ascending `seq` order). Filtering by `event_type` in SQL prevents high-volume
    /// events (such as `agent.transcript_updated`) from pushing older lifecycle/prompt events out
    /// of the `LIMIT` window.
    pub fn list_events_for_entity_by_types(
        &self,
        entity_id: &str,
        event_types: &[&str],
        limit: usize,
    ) -> StoreResult<Vec<ServerEvent>> {
        if event_types.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let capped = limit.clamp(1, 2000) as i64;
        let placeholders = (0..event_types.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let limit_param = event_types.len() + 2;
        let sql = format!(
            "SELECT seq, event_id, event_type, entity_id, project_id, payload_json, created_at
             FROM events
             WHERE entity_id = ?1 AND event_type IN ({placeholders})
             ORDER BY seq DESC
             LIMIT ?{limit_param}"
        );
        let conn = self.read_lock()?;
        let mut stmt = conn.prepare(&sql)?;
        let mut bound: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(event_types.len() + 2);
        bound.push(&entity_id);
        for et in event_types {
            bound.push(et);
        }
        bound.push(&capped);
        let rows = stmt.query_map(bound.as_slice(), |row| {
            let payload_str: String = row.get(5)?;
            let created_str: String = row.get(6)?;
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
                payload_str,
                created_str,
            ))
        })?;
        let mut events = Vec::new();
        for row in rows {
            let (seq, event_id, event_type, eid, project_id, payload_str, created_str) = row?;
            let payload = serde_json::from_str(&payload_str).unwrap_or(Value::Null);
            let created_at = parse_dt(&created_str);
            events.push(ServerEvent {
                seq,
                event_id,
                event_type,
                entity_id: eid,
                project_id,
                payload,
                created_at,
            });
        }
        events.reverse();
        Ok(events)
    }

    /// The newest `limit` events of any of `event_types`, newest first, across every entity.
    pub fn list_recent_events_by_types(
        &self,
        event_types: &[&str],
        limit: usize,
    ) -> StoreResult<Vec<ServerEvent>> {
        if event_types.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let capped = limit.clamp(1, 2000) as i64;
        let placeholders = (0..event_types.len())
            .map(|i| format!("?{}", i + 1))
            .collect::<Vec<_>>()
            .join(", ");
        let limit_param = event_types.len() + 1;
        let sql = format!(
            "SELECT seq, event_id, event_type, entity_id, project_id, payload_json, created_at
             FROM events
             WHERE event_type IN ({placeholders})
             ORDER BY seq DESC
             LIMIT ?{limit_param}"
        );
        let conn = self.read_lock()?;
        let mut stmt = conn.prepare(&sql)?;
        let mut bound: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(event_types.len() + 1);
        for et in event_types {
            bound.push(et);
        }
        bound.push(&capped);
        let rows = stmt.query_map(bound.as_slice(), |row| {
            let payload_str: String = row.get(5)?;
            let created_str: String = row.get(6)?;
            Ok(ServerEvent {
                seq: row.get(0)?,
                event_id: row.get(1)?,
                event_type: row.get(2)?,
                entity_id: row.get(3)?,
                project_id: row.get(4)?,
                payload: serde_json::from_str(&payload_str).unwrap_or(Value::Null),
                created_at: parse_dt(&created_str),
            })
        })?;
        let mut events = Vec::new();
        for row in rows {
            events.push(row?);
        }
        Ok(events)
    }

    /// Durable per-agent prompt queue persistence (survives daemon restarts & reconnects).
    pub fn list_agent_prompt_queue(&self, agent_id: &str) -> StoreResult<Vec<Value>> {
        let conn = self.read_lock()?;
        let mut stmt = conn.prepare(
            "SELECT payload_json FROM agent_prompt_queue
             WHERE agent_id = ?1
             ORDER BY position ASC, created_at ASC",
        )?;
        let rows = stmt.query_map(params![agent_id], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            if let Ok(v) = serde_json::from_str::<Value>(&row?) {
                out.push(v);
            }
        }
        Ok(out)
    }

    pub fn list_all_agent_prompt_queues(&self) -> StoreResult<Vec<(String, Value)>> {
        let conn = self.read_lock()?;
        let mut stmt = conn.prepare(
            "SELECT agent_id, payload_json FROM agent_prompt_queue
             ORDER BY agent_id ASC, position ASC, created_at ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (aid, raw) = row?;
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                out.push((aid, v));
            }
        }
        Ok(out)
    }

    pub fn upsert_agent_prompt_queue_item(
        &self,
        id: &str,
        agent_id: &str,
        position: i64,
        payload: &Value,
        created_at: &str,
    ) -> StoreResult<()> {
        let conn = self.lock()?;
        let raw = serde_json::to_string(payload).unwrap_or_else(|_| "{}".into());
        conn.execute(
            "INSERT INTO agent_prompt_queue (id, agent_id, position, payload_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(id) DO UPDATE SET
               agent_id = excluded.agent_id,
               position = excluded.position,
               payload_json = excluded.payload_json",
            params![id, agent_id, position, raw, created_at],
        )?;
        Ok(())
    }

    /// Record which client command delivered a prompt to an agent.
    ///
    /// `ON CONFLICT DO NOTHING`: a retry replays the same `command_id`, and a second row would let
    /// one send claim two transcript entries.
    pub fn insert_agent_prompt_receipt(
        &self,
        command_id: &str,
        agent_id: &str,
        prompt_norm: &str,
        delivered_at: &str,
        event_seq: Option<i64>,
    ) -> StoreResult<()> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO agent_prompt_receipts
               (command_id, agent_id, prompt_norm, delivered_at, event_seq)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(command_id) DO NOTHING",
            params![command_id, agent_id, prompt_norm, delivered_at, event_seq],
        )?;
        Ok(())
    }

    /// Receipts for one agent, oldest first — the order they must be matched in.
    pub fn list_agent_prompt_receipts(
        &self,
        agent_id: &str,
    ) -> StoreResult<Vec<(String, String, String, Option<i64>)>> {
        let conn = self.read_lock()?;
        let mut stmt = conn.prepare(
            "SELECT command_id, prompt_norm, delivered_at, event_seq FROM agent_prompt_receipts
             WHERE agent_id = ?1 ORDER BY delivered_at ASC, rowid ASC",
        )?;
        let rows = stmt.query_map(params![agent_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<i64>>(3)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Drop an agent's receipts older than `cutoff`, keeping at most `keep` of the newest.
    ///
    /// Receipts matter for the minutes between sending a prompt and seeing it echoed, but a
    /// session that never reloads its transcript would accumulate them forever.
    pub fn prune_agent_prompt_receipts(
        &self,
        agent_id: &str,
        cutoff: &str,
        keep: usize,
    ) -> StoreResult<()> {
        let conn = self.lock()?;
        conn.execute(
            "DELETE FROM agent_prompt_receipts WHERE agent_id = ?1 AND delivered_at < ?2",
            params![agent_id, cutoff],
        )?;
        conn.execute(
            "DELETE FROM agent_prompt_receipts
             WHERE agent_id = ?1 AND command_id NOT IN (
               SELECT command_id FROM agent_prompt_receipts
               WHERE agent_id = ?1 ORDER BY delivered_at DESC, rowid DESC LIMIT ?2
             )",
            params![agent_id, keep as i64],
        )?;
        Ok(())
    }

    pub fn delete_agent_prompt_queue_item(&self, id: &str) -> StoreResult<()> {
        let conn = self.lock()?;
        conn.execute("DELETE FROM agent_prompt_queue WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn clear_agent_prompt_queue(&self, agent_id: &str) -> StoreResult<()> {
        let conn = self.lock()?;
        conn.execute(
            "DELETE FROM agent_prompt_queue WHERE agent_id = ?1",
            params![agent_id],
        )?;
        Ok(())
    }

    pub fn list_tool_allow_rules(&self) -> StoreResult<Vec<metrodeck_protocol::ToolAllowRule>> {
        Ok(self
            .get_system_setting::<Vec<metrodeck_protocol::ToolAllowRule>>("agent_tool_allow_rules_v1")?
            .unwrap_or_default())
    }

    pub fn save_tool_allow_rules(&self, rules: &[metrodeck_protocol::ToolAllowRule]) -> StoreResult<()> {
        self.set_system_setting("agent_tool_allow_rules_v1", &rules)
    }

    pub fn list_mcp_integrations(&self) -> StoreResult<Vec<metrodeck_protocol::McpServerIntegration>> {
        Ok(self
            .get_system_setting::<Vec<metrodeck_protocol::McpServerIntegration>>("mcp_integrations_v1")?
            .unwrap_or_default())
    }

    pub fn save_mcp_integrations(
        &self,
        items: &[metrodeck_protocol::McpServerIntegration],
    ) -> StoreResult<()> {
        self.set_system_setting("mcp_integrations_v1", &items)
    }

    // -------------------------------------------------------------------------
    // Idempotency Ledger (NYC Subway / Flaky Signal Deduplication)
    // -------------------------------------------------------------------------

    pub fn get_idempotent_ack(&self, command_id: &str) -> StoreResult<Option<CommandAck>> {
        let conn = self.read_lock()?;
        let row = conn
            .query_row(
                "SELECT command_id, ok, result_json, error_text, event_seq, processed_at
                 FROM idempotency_keys WHERE command_id = ?1",
                params![command_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)? != 0,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<i64>>(4)?,
                        r.get::<_, String>(5)?,
                    ))
                },
            )
            .optional()?;

        match row {
            None => Ok(None),
            Some((command_id, ok, result_json, error, event_seq, processed_at)) => {
                let result = match result_json {
                    Some(s) => Some(serde_json::from_str(&s)?),
                    None => None,
                };
                Ok(Some(CommandAck {
                    command_id,
                    ok,
                    deduplicated: true,
                    result,
                    error,
                    event_seq,
                    processed_at: parse_dt(&processed_at),
                }))
            }
        }
    }

    pub fn record_idempotent_ack(&self, client_id: &str, ack: &CommandAck) -> StoreResult<()> {
        let conn = self.lock()?;
        let result_json = ack
            .result
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        conn.execute(
            "INSERT OR IGNORE INTO idempotency_keys
             (command_id, client_id, ok, result_json, error_text, event_seq, processed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                ack.command_id,
                client_id,
                if ack.ok { 1 } else { 0 },
                result_json,
                ack.error,
                ack.event_seq,
                ack.processed_at.to_rfc3339()
            ],
        )?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Generic Entity Graph
    // -------------------------------------------------------------------------

    /// Upsert an entity while preventing self-escalation on creation and updates:
    /// - On creation, unprivileged callers cannot create `EntityKind::Project`, cannot assign
    ///   `labels["role"]` or `attributes["role"]`, and cannot bind `parent_id` to an existing project.
    /// - On update, `kind`, `parent_id`, `labels["role"]`, `attributes["role"]`, and
    ///   `granted_capabilities` are preserved from the persisted record (even if `req.attributes`
    ///   is non-object).
    pub fn upsert_entity(&self, req: UpsertEntityRequest) -> StoreResult<(Entity, i64)> {
        self.upsert_entity_inner(req, false)
    }

    /// Privileged entity upsert for trusted internal control-plane operations that
    /// intentionally modify `kind`, `parent_id`, or `role`.
    pub fn upsert_entity_privileged(&self, req: UpsertEntityRequest) -> StoreResult<(Entity, i64)> {
        self.upsert_entity_inner(req, true)
    }

    fn upsert_entity_inner(
        &self,
        req: UpsertEntityRequest,
        allow_privileged_fields: bool,
    ) -> StoreResult<(Entity, i64)> {
        let now = Utc::now();
        let id = req
            .id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| metrodeck_protocol::unique_id(&req.name, req.kind.as_str()));

        let entity = {
            let conn = self.lock()?;
            let existing: Option<Entity> = conn
                .query_row(
                    "SELECT id, kind, name, status, parent_id, labels_json, attributes_json, granted_capabilities_json, created_at, updated_at
                     FROM entities WHERE id = ?1",
                    params![&id],
                    row_to_entity,
                )
                .optional()?;

            let (created_at, kind, parent_id, mut labels, mut attributes, granted_capabilities) =
                match existing {
                    Some(prev) if !allow_privileged_fields => {
                        let mut labels = req.labels;
                        labels.retain(|k, _| !k.eq_ignore_ascii_case("role"));
                        let prev_label_role = prev
                            .labels
                            .get("role")
                            .or_else(|| {
                                prev.labels
                                    .iter()
                                    .find(|(k, _)| k.eq_ignore_ascii_case("role"))
                                    .map(|(_, v)| v)
                            })
                            .cloned();
                        if let Some(prev_role) = prev_label_role {
                            labels.insert("role".into(), prev_role);
                        }

                        let prev_attr_role = prev
                            .attributes
                            .as_object()
                            .and_then(|o| {
                                o.get("role").or_else(|| {
                                    o.iter()
                                        .find(|(k, _)| k.eq_ignore_ascii_case("role"))
                                        .map(|(_, v)| v)
                                })
                            })
                            .cloned();
                        let mut attributes = req.attributes;
                        if let Some(obj) = attributes.as_object_mut() {
                            obj.retain(|k, _| !k.eq_ignore_ascii_case("role"));
                            if let Some(prev_role) = prev_attr_role {
                                obj.insert("role".into(), prev_role);
                            }
                        } else if let Some(prev_role) = prev_attr_role {
                            // Never allow non-object attributes (`null`, `[]`, string, etc.)
                            // to wipe a persisted `attributes["role"]`.
                            let mut obj = serde_json::Map::new();
                            obj.insert("role".into(), prev_role);
                            attributes = Value::Object(obj);
                        }
                        (
                            prev.created_at,
                            prev.kind,
                            prev.parent_id,
                            labels,
                            attributes,
                            prev.granted_capabilities,
                        )
                    }
                    Some(prev) => (
                        prev.created_at,
                        req.kind,
                        req.parent_id,
                        req.labels,
                        req.attributes,
                        prev.granted_capabilities,
                    ),
                    None if !allow_privileged_fields => {
                        if req.kind == EntityKind::Project {
                            return Err(StoreError::Forbidden(
                                "unprivileged entity creation cannot create EntityKind::Project"
                                    .into(),
                            ));
                        }
                        let mut labels = req.labels;
                        labels.retain(|k, _| !k.eq_ignore_ascii_case("role"));
                        let mut attributes = req.attributes;
                        if let Some(obj) = attributes.as_object_mut() {
                            obj.retain(|k, _| !k.eq_ignore_ascii_case("role"));
                        }
                        let parent_id = match req.parent_id {
                            Some(ref pid) if !pid.trim().is_empty() => {
                                let trimmed = pid.trim();
                                // Only permit binding `parent_id` when it references an ALREADY-EXISTING
                                // non-Project entity (and never a project ID or non-existent ID that could
                                // later be claimed by `create_project` in a pre-creation race).
                                let valid_existing_non_project_parent: bool = conn.query_row(
                                    "SELECT EXISTS(SELECT 1 FROM entities WHERE id = ?1 AND kind != 'project')
                                         AND NOT EXISTS(SELECT 1 FROM projects WHERE id = ?1)",
                                    params![trimmed],
                                    |r| r.get(0),
                                )?;
                                if valid_existing_non_project_parent {
                                    Some(trimmed.to_string())
                                } else {
                                    None
                                }
                            }
                            _ => None,
                        };
                        (now, req.kind, parent_id, labels, attributes, Vec::new())
                    }
                    None => (
                        now,
                        req.kind,
                        req.parent_id,
                        req.labels,
                        req.attributes,
                        Vec::new(),
                    ),
                };

            // Suppress unused-mut warnings
            let _ = (&mut labels, &mut attributes);

            let entity = Entity {
                id: id.clone(),
                kind,
                name: req.name,
                status: req.status,
                parent_id,
                labels,
                attributes,
                granted_capabilities,
                created_at,
                updated_at: now,
            };

            conn.execute(
                "INSERT INTO entities
                 (id, kind, name, status, parent_id, labels_json, attributes_json, granted_capabilities_json, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(id) DO UPDATE SET
                   kind = excluded.kind,
                   name = excluded.name,
                   status = excluded.status,
                   parent_id = excluded.parent_id,
                   labels_json = excluded.labels_json,
                   attributes_json = excluded.attributes_json,
                   granted_capabilities_json = excluded.granted_capabilities_json,
                   updated_at = excluded.updated_at",
                params![
                    entity.id,
                    entity.kind.as_str(),
                    entity.name,
                    serde_json::to_string(&entity.status)?,
                    entity.parent_id,
                    serde_json::to_string(&entity.labels)?,
                    serde_json::to_string(&entity.attributes)?,
                    serde_json::to_string(&entity.granted_capabilities)?,
                    entity.created_at.to_rfc3339(),
                    entity.updated_at.to_rfc3339(),
                ],
            )?;
            entity
        };

        let ev = self.append_event(
            "entity.upserted",
            Some(entity.id.clone()),
            None,
            serde_json::to_value(&entity)?,
        )?;
        Ok((entity, ev.seq))
    }

    pub fn save_entity_row(&self, entity: &Entity) -> StoreResult<()> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO entities
             (id, kind, name, status, parent_id, labels_json, attributes_json, granted_capabilities_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(id) DO UPDATE SET
               kind = excluded.kind,
               name = excluded.name,
               status = excluded.status,
               parent_id = excluded.parent_id,
               labels_json = excluded.labels_json,
               attributes_json = excluded.attributes_json,
               granted_capabilities_json = excluded.granted_capabilities_json,
               updated_at = excluded.updated_at",
            params![
                entity.id,
                entity.kind.as_str(),
                entity.name,
                serde_json::to_string(&entity.status)?,
                entity.parent_id,
                serde_json::to_string(&entity.labels)?,
                serde_json::to_string(&entity.attributes)?,
                serde_json::to_string(&entity.granted_capabilities)?,
                entity.created_at.to_rfc3339(),
                entity.updated_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn get_entity(&self, id: &str) -> StoreResult<Entity> {
        let conn = self.read_lock()?;
        let row = conn
            .query_row(
                "SELECT id, kind, name, status, parent_id, labels_json, attributes_json, granted_capabilities_json, created_at, updated_at
                 FROM entities WHERE id = ?1",
                params![id],
                row_to_entity,
            )
            .optional()?;
        row.ok_or_else(|| StoreError::NotFound(format!("entity {id}")))
    }

    pub fn list_entities(&self, kind_filter: Option<&str>) -> StoreResult<Vec<Entity>> {
        let conn = self.read_lock()?;
        let mut out = Vec::new();
        if let Some(kind) = kind_filter {
            let mut stmt = conn.prepare(
                "SELECT id, kind, name, status, parent_id, labels_json, attributes_json, granted_capabilities_json, created_at, updated_at
                 FROM entities WHERE kind = ?1 ORDER BY updated_at DESC",
            )?;
            let rows = stmt.query_map(params![kind], row_to_entity)?;
            for r in rows {
                out.push(r?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, kind, name, status, parent_id, labels_json, attributes_json, granted_capabilities_json, created_at, updated_at
                 FROM entities ORDER BY updated_at DESC",
            )?;
            let rows = stmt.query_map([], row_to_entity)?;
            for r in rows {
                out.push(r?);
            }
        }
        Ok(out)
    }

    pub fn update_entity_status(&self, id: &str, status: EntityStatus) -> StoreResult<Entity> {
        let mut entity = self.get_entity(id)?;
        entity.status = status;
        entity.updated_at = Utc::now();
        self.save_entity_row(&entity)?;
        self.append_event(
            "entity.status_changed",
            Some(entity.id.clone()),
            None,
            serde_json::json!({ "id": entity.id, "status": entity.status }),
        )?;
        Ok(entity)
    }

    pub fn update_entity_name(&self, id: &str, name: &str) -> StoreResult<Entity> {
        let mut entity = self.get_entity(id)?;
        entity.name = name.to_string();
        entity.updated_at = Utc::now();
        self.save_entity_row(&entity)?;
        Ok(entity)
    }

    // -------------------------------------------------------------------------
    // Projects & Tasks (Todos)
    // -------------------------------------------------------------------------

    pub fn create_project(&self, project: Project) -> StoreResult<(Project, i64)> {
        let existing_mirrored: Option<Entity> = {
            let conn = self.lock()?;
            let existing_entity: Option<Entity> = conn
                .query_row(
                    "SELECT id, kind, name, status, parent_id, labels_json, attributes_json, granted_capabilities_json, created_at, updated_at
                     FROM entities WHERE id = ?1",
                    params![&project.id],
                    row_to_entity,
                )
                .optional()?;
            if let Some(ref ent) = existing_entity {
                if ent.kind != EntityKind::Project {
                    return Err(StoreError::Conflict(format!(
                        "cannot create project '{}': entity already exists with kind '{}'",
                        project.id,
                        ent.kind.as_str()
                    )));
                }
            }
            conn.execute(
                "INSERT INTO projects
                 (id, name, description, category, status, workspace_seed, default_host_id, default_infra_id, infra_bindings_json, allowed_capabilities_json, resources_json, metadata_json, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    project.id,
                    project.name,
                    project.description,
                    project.category,
                    serde_json::to_string(&project.status)?,
                    project.workspace_seed,
                    project.default_host_id,
                    project.default_infra_id,
                    serde_json::to_string(&project.infra_bindings)?,
                    serde_json::to_string(&project.allowed_capabilities)?,
                    serde_json::to_string(&project.resources)?,
                    serde_json::to_string(&project.metadata)?,
                    project.created_at.to_rfc3339(),
                    project.updated_at.to_rfc3339(),
                ],
            )?;
            existing_entity
        };
        // Mirror project into the unified entity graph so dashboards can query uniformly.
        // Strip any case-insensitive `role` key from mirrored labels so unprivileged
        // project metadata cannot inject privileged RBAC roles into `entities.labels`.
        let mut mirrored_labels = project.metadata.clone();
        mirrored_labels.retain(|k, _| !k.eq_ignore_ascii_case("role"));
        let mut mirrored_attrs = serde_json::json!({
            "category": project.category,
            "workspace_seed": project.workspace_seed,
            "default_host_id": project.default_host_id,
            "resources": project.resources,
        });
        if let Some(prev) = existing_mirrored.as_ref() {
            if let Some(prev_label_role) = prev
                .labels
                .get("role")
                .or_else(|| {
                    prev.labels
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("role"))
                        .map(|(_, v)| v)
                })
                .cloned()
            {
                mirrored_labels.insert("role".into(), prev_label_role);
            }
            if let Some(prev_attr_role) = prev
                .attributes
                .as_object()
                .and_then(|o| {
                    o.get("role").or_else(|| {
                        o.iter()
                            .find(|(k, _)| k.eq_ignore_ascii_case("role"))
                            .map(|(_, v)| v)
                    })
                })
                .cloned()
            {
                if let Some(obj) = mirrored_attrs.as_object_mut() {
                    obj.insert("role".into(), prev_attr_role);
                }
            }
        }
        let _ = self.save_entity_row(&Entity {
            id: project.id.clone(),
            kind: EntityKind::Project,
            name: project.name.clone(),
            status: EntityStatus::Active,
            parent_id: None,
            labels: mirrored_labels,
            attributes: mirrored_attrs,
            granted_capabilities: project.allowed_capabilities.clone(),
            created_at: project.created_at,
            updated_at: project.updated_at,
        });

        let ev = self.append_event(
            "project.created",
            Some(project.id.clone()),
            Some(project.id.clone()),
            serde_json::to_value(&project)?,
        )?;
        Ok((project, ev.seq))
    }

    pub fn update_project(&self, mut project: Project) -> StoreResult<(Project, i64)> {
        project.updated_at = Utc::now();
        {
            let conn = self.lock()?;
            let affected = conn.execute(
                "UPDATE projects
                 SET name = ?2, description = ?3, category = ?4, status = ?5,
                     workspace_seed = ?6, default_host_id = ?7,
                     default_infra_id = ?8, infra_bindings_json = ?9,
                     allowed_capabilities_json = ?10, resources_json = ?11,
                     metadata_json = ?12, updated_at = ?13
                 WHERE id = ?1",
                params![
                    project.id,
                    project.name,
                    project.description,
                    project.category,
                    serde_json::to_string(&project.status)?,
                    project.workspace_seed,
                    project.default_host_id,
                    project.default_infra_id,
                    serde_json::to_string(&project.infra_bindings)?,
                    serde_json::to_string(&project.allowed_capabilities)?,
                    serde_json::to_string(&project.resources)?,
                    serde_json::to_string(&project.metadata)?,
                    project.updated_at.to_rfc3339(),
                ],
            )?;
            if affected == 0 {
                return Err(StoreError::NotFound(format!("project {}", project.id)));
            }
        }
        let existing_mirrored = self.get_entity(&project.id).ok();
        let mut mirrored_labels = project.metadata.clone();
        mirrored_labels.retain(|k, _| !k.eq_ignore_ascii_case("role"));
        let mut mirrored_attrs = serde_json::json!({
            "category": project.category,
            "workspace_seed": project.workspace_seed,
            "default_host_id": project.default_host_id,
            "resources": project.resources,
        });
        if let Some(prev) = existing_mirrored.as_ref() {
            if let Some(prev_label_role) = prev
                .labels
                .get("role")
                .or_else(|| {
                    prev.labels
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("role"))
                        .map(|(_, v)| v)
                })
                .cloned()
            {
                mirrored_labels.insert("role".into(), prev_label_role);
            }
            if let Some(prev_attr_role) = prev
                .attributes
                .as_object()
                .and_then(|o| {
                    o.get("role").or_else(|| {
                        o.iter()
                            .find(|(k, _)| k.eq_ignore_ascii_case("role"))
                            .map(|(_, v)| v)
                    })
                })
                .cloned()
            {
                if let Some(obj) = mirrored_attrs.as_object_mut() {
                    obj.insert("role".into(), prev_attr_role);
                }
            }
        }
        let _ = self.save_entity_row(&Entity {
            id: project.id.clone(),
            kind: EntityKind::Project,
            name: project.name.clone(),
            status: EntityStatus::Active,
            parent_id: None,
            labels: mirrored_labels,
            attributes: mirrored_attrs,
            granted_capabilities: project.allowed_capabilities.clone(),
            created_at: existing_mirrored
                .as_ref()
                .map(|e| e.created_at)
                .unwrap_or(project.created_at),
            updated_at: project.updated_at,
        });
        let ev = self.append_event(
            "project.updated",
            Some(project.id.clone()),
            Some(project.id.clone()),
            serde_json::to_value(&project)?,
        )?;
        Ok((project, ev.seq))
    }

    pub fn link_project_resource(
        &self,
        project_id: &str,
        resource: ProjectResource,
    ) -> StoreResult<(Project, i64)> {
        let project = {
            let conn = self.lock()?;
            let mut project = conn
                .query_row(
                    "SELECT id, name, description, category, status, workspace_seed, default_host_id, allowed_capabilities_json, resources_json, metadata_json, created_at, updated_at, default_infra_id, infra_bindings_json
                     FROM projects WHERE id = ?1",
                    params![project_id],
                    row_to_project,
                )
                .optional()?
                .ok_or_else(|| StoreError::NotFound(format!("project {project_id}")))?;
            project.resources.retain(|r| r.id != resource.id);
            project.resources.push(resource);
            project.updated_at = Utc::now();
            conn.execute(
                "UPDATE projects SET resources_json = ?2, updated_at = ?3 WHERE id = ?1",
                params![
                    project.id,
                    serde_json::to_string(&project.resources)?,
                    project.updated_at.to_rfc3339(),
                ],
            )?;
            project
        };
        let ev = self.append_event(
            "project.updated",
            Some(project.id.clone()),
            Some(project.id.clone()),
            serde_json::to_value(&project)?,
        )?;
        Ok((project, ev.seq))
    }

    pub fn unlink_project_resource(
        &self,
        project_id: &str,
        resource_id: &str,
    ) -> StoreResult<(Project, i64)> {
        let project = {
            let conn = self.lock()?;
            let mut project = conn
                .query_row(
                    "SELECT id, name, description, category, status, workspace_seed, default_host_id, allowed_capabilities_json, resources_json, metadata_json, created_at, updated_at, default_infra_id, infra_bindings_json
                     FROM projects WHERE id = ?1",
                    params![project_id],
                    row_to_project,
                )
                .optional()?
                .ok_or_else(|| StoreError::NotFound(format!("project {project_id}")))?;
            let before = project.resources.len();
            project.resources.retain(|r| r.id != resource_id);
            if project.resources.len() == before {
                return Err(StoreError::NotFound(format!(
                    "resource {resource_id} on project {project_id}"
                )));
            }
            project.updated_at = Utc::now();
            conn.execute(
                "UPDATE projects SET resources_json = ?2, updated_at = ?3 WHERE id = ?1",
                params![
                    project.id,
                    serde_json::to_string(&project.resources)?,
                    project.updated_at.to_rfc3339(),
                ],
            )?;
            project
        };
        let ev = self.append_event(
            "project.updated",
            Some(project.id.clone()),
            Some(project.id.clone()),
            serde_json::to_value(&project)?,
        )?;
        Ok((project, ev.seq))
    }

    pub fn set_project_infras(
        &self,
        project_id: &str,
        default_infra_id: Option<String>,
        infra_bindings: Vec<ProjectInfraBinding>,
    ) -> StoreResult<(Project, i64)> {
        let mut project = self.get_project(project_id)?;
        project.default_infra_id = default_infra_id;
        project.infra_bindings = infra_bindings;
        self.update_project(project)
    }

    pub fn get_project(&self, id: &str) -> StoreResult<Project> {
        let conn = self.read_lock()?;
        let row = conn
            .query_row(
                "SELECT id, name, description, category, status, workspace_seed, default_host_id, allowed_capabilities_json, resources_json, metadata_json, created_at, updated_at, default_infra_id, infra_bindings_json
                 FROM projects WHERE id = ?1",
                params![id],
                row_to_project,
            )
            .optional()?;
        row.ok_or_else(|| StoreError::NotFound(format!("project {id}")))
    }

    pub fn list_projects(&self) -> StoreResult<Vec<Project>> {
        let conn = self.read_lock()?;
        let mut stmt = conn.prepare(
            "SELECT id, name, description, category, status, workspace_seed, default_host_id, allowed_capabilities_json, resources_json, metadata_json, created_at, updated_at, default_infra_id, infra_bindings_json
             FROM projects ORDER BY updated_at DESC",
        )?;
        let rows = stmt.query_map([], row_to_project)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn delete_project(&self, id: &str) -> StoreResult<(Project, i64)> {
        let existing = self.get_project(id)?;
        {
            let conn = self.lock()?;
            let deleted = conn.execute("DELETE FROM projects WHERE id = ?1", params![id])?;
            if deleted == 0 {
                return Err(StoreError::NotFound(format!("project {id}")));
            }
            conn.execute(
                "DELETE FROM entities WHERE id = ?1 AND kind = ?2",
                params![id, EntityKind::Project.as_str()],
            )?;
        }
        let ev = self.append_event(
            "project.deleted",
            None,
            Some(id.to_string()),
            serde_json::json!({
                "project_id": id,
                "name": existing.name,
            }),
        )?;
        Ok((existing, ev.seq))
    }

    // -------------------------------------------------------------------------
    // Managed Infras (metrodeck-infra Registry) & System Settings
    // -------------------------------------------------------------------------

    pub fn upsert_managed_infra(&self, mut spec: ManagedInfraSpec) -> StoreResult<(ManagedInfraSpec, i64)> {
        spec.updated_at = Utc::now();
        {
            let conn = self.lock()?;
            conn.execute(
                "INSERT INTO managed_infras (id, payload_json, updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(id) DO UPDATE SET payload_json = excluded.payload_json, updated_at = excluded.updated_at",
                params![
                    spec.id,
                    serde_json::to_string(&spec)?,
                    spec.updated_at.to_rfc3339()
                ],
            )?;
        }
        let _ = self.clear_sync_tombstone(&spec.id);
        let ev = self.append_event(
            "infra.managed_upserted",
            Some(spec.id.clone()),
            None,
            serde_json::to_value(&spec)?,
        )?;
        Ok((spec, ev.seq))
    }

    /// Update an existing `ManagedInfraSpec` ONLY if it has not been deleted.
    /// Used by background health watchers & probes so an in-flight probe can never resurrect
    /// an Infra that the user just removed.
    pub fn update_managed_infra_if_exists(
        &self,
        mut spec: ManagedInfraSpec,
    ) -> StoreResult<Option<(ManagedInfraSpec, i64)>> {
        spec.updated_at = Utc::now();
        let affected = {
            let conn = self.lock()?;
            conn.execute(
                "UPDATE managed_infras SET payload_json = ?2, updated_at = ?3 WHERE id = ?1",
                params![
                    spec.id,
                    serde_json::to_string(&spec)?,
                    spec.updated_at.to_rfc3339()
                ],
            )?
        };
        if affected == 0 {
            return Ok(None);
        }
        let ev = self.append_event(
            "infra.managed_upserted",
            Some(spec.id.clone()),
            None,
            serde_json::to_value(&spec)?,
        )?;
        Ok(Some((spec, ev.seq)))
    }

    pub fn get_managed_infra(&self, id: &str) -> StoreResult<ManagedInfraSpec> {
        let conn = self.read_lock()?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM managed_infras WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        match raw {
            Some(s) => Ok(serde_json::from_str(&s)?),
            None => Err(StoreError::NotFound(format!("managed infra {id}"))),
        }
    }

    pub fn list_managed_infras(&self) -> StoreResult<Vec<ManagedInfraSpec>> {
        let conn = self.read_lock()?;
        let mut stmt = conn.prepare(
            "SELECT payload_json FROM managed_infras ORDER BY updated_at DESC",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            if let Ok(spec) = serde_json::from_str::<ManagedInfraSpec>(&r?) {
                out.push(spec);
            }
        }
        Ok(out)
    }

    pub fn delete_managed_infra(&self, id: &str) -> StoreResult<i64> {
        {
            let conn = self.lock()?;
            let affected = conn.execute("DELETE FROM managed_infras WHERE id = ?1", params![id])?;
            if affected == 0 {
                return Err(StoreError::NotFound(format!("managed infra {id}")));
            }
            // Also clean up any matching telemetry snapshot row for this infra ID.
            let _ = conn.execute("DELETE FROM infra_snapshots WHERE node_id = ?1", params![id]);
        }
        // Record a durable sync tombstone so Google Drive / Git / Account sync never resurrects it.
        let _ = self.record_sync_tombstone(id);
        let ev = self.append_event(
            "infra.managed_deleted",
            Some(id.to_string()),
            None,
            serde_json::json!({ "id": id }),
        )?;
        Ok(ev.seq)
    }

    pub fn record_sync_tombstone(&self, item_id: &str) -> StoreResult<chrono::DateTime<Utc>> {
        let conn = self.lock()?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM system_settings WHERE key = 'sync_tombstones'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let mut tombstones: std::collections::BTreeMap<String, chrono::DateTime<Utc>> = match raw {
            Some(s) => serde_json::from_str(&s)?,
            None => std::collections::BTreeMap::new(),
        };
        let now = Utc::now();
        tombstones.insert(item_id.to_string(), now);
        conn.execute(
            "INSERT INTO system_settings (key, payload_json, updated_at)
             VALUES ('sync_tombstones', ?1, ?2)
             ON CONFLICT(key) DO UPDATE SET payload_json = excluded.payload_json, updated_at = excluded.updated_at",
            params![serde_json::to_string(&tombstones)?, now.to_rfc3339()],
        )?;
        Ok(now)
    }

    pub fn clear_sync_tombstone(&self, item_id: &str) -> StoreResult<()> {
        let conn = self.lock()?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM system_settings WHERE key = 'sync_tombstones'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let mut tombstones: std::collections::BTreeMap<String, chrono::DateTime<Utc>> = match raw {
            Some(s) => serde_json::from_str(&s)?,
            None => std::collections::BTreeMap::new(),
        };
        if tombstones.remove(item_id).is_some() {
            conn.execute(
                "INSERT INTO system_settings (key, payload_json, updated_at)
                 VALUES ('sync_tombstones', ?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET payload_json = excluded.payload_json, updated_at = excluded.updated_at",
                params![serde_json::to_string(&tombstones)?, Utc::now().to_rfc3339()],
            )?;
        }
        Ok(())
    }

    pub fn get_system_setting<T: serde::de::DeserializeOwned>(&self, key: &str) -> StoreResult<Option<T>> {
        let conn = self.read_lock()?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM system_settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?;
        match raw {
            Some(s) => Ok(Some(serde_json::from_str(&s)?)),
            None => Ok(None),
        }
    }

    pub fn set_system_setting<T: serde::Serialize>(&self, key: &str, value: &T) -> StoreResult<()> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO system_settings (key, payload_json, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET payload_json = excluded.payload_json, updated_at = excluded.updated_at",
            params![key, serde_json::to_string(value)?, Utc::now().to_rfc3339()],
        )?;
        self.system_settings_version.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }

    pub fn create_task(&self, task: TaskItem) -> StoreResult<(TaskItem, i64)> {
        // Verify project exists
        let _ = self.get_project(&task.project_id)?;
        {
            let conn = self.lock()?;
            conn.execute(
                "INSERT INTO tasks
                 (id, project_id, title, description, status, priority, assignee_entity_id, tags_json, due_at, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    task.id,
                    task.project_id,
                    task.title,
                    task.description,
                    serde_json::to_string(&task.status)?,
                    serde_json::to_string(&task.priority)?,
                    task.assignee_entity_id,
                    serde_json::to_string(&task.tags)?,
                    task.due_at.map(|d| d.to_rfc3339()),
                    task.created_at.to_rfc3339(),
                    task.updated_at.to_rfc3339(),
                ],
            )?;
        }
        let ev = self.append_event(
            "task.created",
            Some(task.id.clone()),
            Some(task.project_id.clone()),
            serde_json::to_value(&task)?,
        )?;
        Ok((task, ev.seq))
    }

    pub fn get_task(&self, id: &str) -> StoreResult<TaskItem> {
        let conn = self.read_lock()?;
        let row = conn
            .query_row(
                "SELECT id, project_id, title, description, status, priority, assignee_entity_id, tags_json, due_at, created_at, updated_at
                 FROM tasks WHERE id = ?1",
                params![id],
                row_to_task,
            )
            .optional()?;
        row.ok_or_else(|| StoreError::NotFound(format!("task {id}")))
    }

    pub fn list_tasks(&self, project_id: Option<&str>) -> StoreResult<Vec<TaskItem>> {
        let conn = self.read_lock()?;
        let mut out = Vec::new();
        if let Some(pid) = project_id {
            let mut stmt = conn.prepare(
                "SELECT id, project_id, title, description, status, priority, assignee_entity_id, tags_json, due_at, created_at, updated_at
                 FROM tasks WHERE project_id = ?1 ORDER BY updated_at DESC",
            )?;
            let rows = stmt.query_map(params![pid], row_to_task)?;
            for r in rows {
                out.push(r?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, project_id, title, description, status, priority, assignee_entity_id, tags_json, due_at, created_at, updated_at
                 FROM tasks ORDER BY updated_at DESC",
            )?;
            let rows = stmt.query_map([], row_to_task)?;
            for r in rows {
                out.push(r?);
            }
        }
        Ok(out)
    }

    pub fn update_task(&self, task_id: &str, patch: UpdateTaskRequest) -> StoreResult<(TaskItem, i64)> {
        let task = {
            let conn = self.lock()?;
            let mut task = conn
                .query_row(
                    "SELECT id, project_id, title, description, status, priority, assignee_entity_id, tags_json, due_at, created_at, updated_at
                     FROM tasks WHERE id = ?1",
                    params![task_id],
                    row_to_task,
                )
                .optional()?
                .ok_or_else(|| StoreError::NotFound(format!("task {task_id}")))?;
            if let Some(t) = patch.title {
                task.title = t;
            }
            if let Some(d) = patch.description {
                task.description = d;
            }
            if let Some(s) = patch.status {
                task.status = s;
            }
            if let Some(p) = patch.priority {
                task.priority = p;
            }
            if let Some(assignee) = patch.assignee_entity_id {
                task.assignee_entity_id = assignee;
            }
            if let Some(tags) = patch.tags {
                task.tags = tags;
            }
            task.updated_at = Utc::now();

            conn.execute(
                "UPDATE tasks SET title=?2, description=?3, status=?4, priority=?5, assignee_entity_id=?6, tags_json=?7, updated_at=?8
                 WHERE id = ?1",
                params![
                    task.id,
                    task.title,
                    task.description,
                    serde_json::to_string(&task.status)?,
                    serde_json::to_string(&task.priority)?,
                    task.assignee_entity_id,
                    serde_json::to_string(&task.tags)?,
                    task.updated_at.to_rfc3339(),
                ],
            )?;
            task
        };

        let ev = self.append_event(
            "task.updated",
            Some(task.id.clone()),
            Some(task.project_id.clone()),
            serde_json::to_value(&task)?,
        )?;
        Ok((task, ev.seq))
    }

    /// Inspect a single batched SQL overview count snapshot using SQL `COUNT(*)` queries on the
    /// read pool instead of loading and JSON-deserializing 4 full tables.
    pub fn dashboard_overview_counts(&self) -> StoreResult<(usize, usize, usize, usize, usize)> {
        let pending_status = serde_json::to_string(&ApprovalStatus::Pending)?;
        let done_status = serde_json::to_string(&TaskStatus::Done)?;
        let cancelled_status = serde_json::to_string(&TaskStatus::Cancelled)?;
        let conn = self.read_lock()?;
        let pending_approvals: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM approvals WHERE status = ?1",
                params![pending_status],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let active_agents: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM agent_sessions WHERE COALESCE(json_extract(payload_json, '$.status'), '') NOT IN ('stopped', 'error')",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let active_projects: i64 = conn
            .query_row("SELECT COUNT(*) FROM projects", [], |r| r.get(0))
            .unwrap_or(0);
        let open_tasks: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM tasks WHERE status NOT IN (?1, ?2)",
                params![done_status, cancelled_status],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let registered_tools: i64 = conn
            .query_row("SELECT COUNT(*) FROM tools", [], |r| r.get(0))
            .unwrap_or(0);
        Ok((
            pending_approvals.max(0) as usize,
            active_agents.max(0) as usize,
            active_projects.max(0) as usize,
            open_tasks.max(0) as usize,
            registered_tools.max(0) as usize,
        ))
    }

    pub fn count_open_tasks(&self) -> StoreResult<usize> {
        let done = serde_json::to_string(&TaskStatus::Done)?;
        let cancelled = serde_json::to_string(&TaskStatus::Cancelled)?;
        let conn = self.read_lock()?;
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM tasks WHERE status != ?1 AND status != ?2",
            params![done, cancelled],
            |r| r.get(0),
        )?;
        Ok(count.max(0) as usize)
    }

    // -------------------------------------------------------------------------
    // Approvals & Reviews (Android Phone Ping & Durable Decision Queue)
    // -------------------------------------------------------------------------

    pub fn create_approval(&self, item: ApprovalItem) -> StoreResult<(ApprovalItem, i64)> {
        {
            let conn = self.lock()?;
            conn.execute(
                "INSERT INTO approvals (id, status, payload_json, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    item.id,
                    serde_json::to_string(&item.status)?,
                    serde_json::to_string(&item)?,
                    item.created_at.to_rfc3339(),
                    item.updated_at.to_rfc3339(),
                ],
            )?;
        }
        let ev = self.append_event(
            "approval.created",
            item.requester_entity_id.clone(),
            item.project_id.clone(),
            serde_json::to_value(&item)?,
        )?;
        Ok((item, ev.seq))
    }

    pub fn update_approval(&self, item: &ApprovalItem) -> StoreResult<i64> {
        {
            let conn = self.lock()?;
            conn.execute(
                "UPDATE approvals SET status = ?2, payload_json = ?3, updated_at = ?4 WHERE id = ?1",
                params![
                    item.id,
                    serde_json::to_string(&item.status)?,
                    serde_json::to_string(item)?,
                    item.updated_at.to_rfc3339(),
                ],
            )?;
        }
        let ev = self.append_event(
            "approval.updated",
            item.requester_entity_id.clone(),
            item.project_id.clone(),
            serde_json::to_value(item)?,
        )?;
        Ok(ev.seq)
    }

    /// Atomically claim a `Pending` approval decision using SQLite CAS
    /// (`WHERE id = ?1 AND status = '"pending"'`).
    ///
    /// Returns `Ok(Some(seq))` if this caller won the atomic claim and persisted `item`,
    /// or `Ok(None)` if the approval does not exist or is no longer `Pending` (preventing
    /// concurrent double-decision / double-execution races).
    pub fn claim_approval_decision(&self, item: &ApprovalItem) -> StoreResult<Option<i64>> {
        let pending_status = serde_json::to_string(&ApprovalStatus::Pending)?;
        let affected = {
            let conn = self.lock()?;
            conn.execute(
                "UPDATE approvals SET status = ?2, payload_json = ?3, updated_at = ?4
                 WHERE id = ?1 AND status = ?5",
                params![
                    item.id,
                    serde_json::to_string(&item.status)?,
                    serde_json::to_string(item)?,
                    item.updated_at.to_rfc3339(),
                    pending_status,
                ],
            )?
        };
        if affected == 0 {
            return Ok(None);
        }
        let ev = self.append_event(
            "approval.updated",
            item.requester_entity_id.clone(),
            item.project_id.clone(),
            serde_json::to_value(item)?,
        )?;
        Ok(Some(ev.seq))
    }

    /// Atomically claim an `Approved` item for single-shot execution using SQLite CAS
    /// (`UPDATE approvals SET status = '"fulfilled"' WHERE id = ?1 AND status = '"approved"'`).
    ///
    /// Prevents replay / double-execution races across concurrent callers. Returns `Ok(Some(item))`
    /// with status transitioned to `Fulfilled` if this caller won the atomic claim, or `Ok(None)`
    /// if the item does not exist, is not in `Approved` status, is expired, or already has an
    /// `execution_result`.
    pub fn claim_approved_item_execution(&self, id: &str) -> StoreResult<Option<ApprovalItem>> {
        let approved_status = serde_json::to_string(&ApprovalStatus::Approved)?;
        let fulfilled_status = serde_json::to_string(&ApprovalStatus::Fulfilled)?;
        let now = Utc::now();

        let claimed = {
            let conn = self.lock()?;
            let tx = conn.unchecked_transaction()?;
            let row: Option<(String, String)> = tx
                .query_row(
                    "SELECT status, payload_json FROM approvals WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((db_status, payload_json)) = row else {
                return Ok(None);
            };
            if db_status != approved_status {
                return Ok(None);
            }
            let mut item: ApprovalItem = serde_json::from_str(&payload_json)?;
            if item.status != ApprovalStatus::Approved || item.execution_result.is_some() {
                return Ok(None);
            }
            if let Some(exp) = item.expires_at {
                if exp <= now {
                    return Ok(None);
                }
            }
            item.status = ApprovalStatus::Fulfilled;
            item.updated_at = now;
            let affected = tx.execute(
                "UPDATE approvals SET status = ?2, payload_json = ?3, updated_at = ?4
                 WHERE id = ?1 AND status = ?5",
                params![
                    item.id,
                    fulfilled_status,
                    serde_json::to_string(&item)?,
                    item.updated_at.to_rfc3339(),
                    approved_status,
                ],
            )?;
            if affected == 0 {
                return Ok(None);
            }
            tx.commit()?;
            item
        };

        let _ = self.append_event(
            "approval.updated",
            claimed.requester_entity_id.clone(),
            claimed.project_id.clone(),
            serde_json::to_value(&claimed)?,
        );
        Ok(Some(claimed))
    }

    pub fn get_approval(&self, id: &str) -> StoreResult<ApprovalItem> {
        let conn = self.read_lock()?;
        let json: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM approvals WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        match json {
            Some(s) => Ok(serde_json::from_str(&s)?),
            None => Err(StoreError::NotFound(format!("approval {id}"))),
        }
    }

    pub fn list_approvals(&self, pending_only: bool) -> StoreResult<Vec<ApprovalItem>> {
        let conn = self.read_lock()?;
        let mut out = Vec::new();
        if pending_only {
            let pending_status = serde_json::to_string(&ApprovalStatus::Pending)?;
            let mut stmt = conn.prepare(
                "SELECT payload_json FROM approvals WHERE status = ?1 ORDER BY created_at DESC LIMIT 500",
            )?;
            let rows = stmt.query_map(params![pending_status], |r| r.get::<_, String>(0))?;
            for r in rows {
                out.push(serde_json::from_str(&r?)?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT payload_json FROM approvals ORDER BY created_at DESC LIMIT 500",
            )?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            for r in rows {
                out.push(serde_json::from_str(&r?)?);
            }
        }
        Ok(out)
    }

    /// Atomically expire all `Pending` `ToolPermissionGrant` approvals targeting `tool_name`
    /// (without pagination cap) so overwriting a disabled tool invalidates any outdated opt-in cards.
    pub fn expire_pending_tool_grant_approvals(
        &self,
        tool_name: &str,
        reason: &str,
    ) -> StoreResult<usize> {
        let pending_status = serde_json::to_string(&ApprovalStatus::Pending)?;
        let matching: Vec<ApprovalItem> = {
            let conn = self.lock()?;
            let mut stmt = conn.prepare(
                "SELECT payload_json FROM approvals WHERE status = ?1",
            )?;
            let rows = stmt.query_map(params![pending_status], |r| r.get::<_, String>(0))?;
            let mut items = Vec::new();
            for row in rows {
                let item: ApprovalItem = serde_json::from_str(&row?)?;
                if item.kind == ApprovalKind::ToolPermissionGrant
                    && item.target.as_deref() == Some(tool_name)
                {
                    items.push(item);
                }
            }
            items
        };

        let now = Utc::now();
        let mut expired_count = 0usize;
        for mut item in matching {
            item.status = ApprovalStatus::Expired;
            item.decision_note = Some(reason.to_string());
            item.updated_at = now;
            if self.claim_approval_decision(&item)?.is_some() {
                expired_count += 1;
            }
        }
        Ok(expired_count)
    }

    // -------------------------------------------------------------------------
    // Permission Rules (Least-Privilege Storage)
    // -------------------------------------------------------------------------

    pub fn upsert_permission_rule(&self, rule: PermissionRule) -> StoreResult<PermissionRule> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO permission_rules (id, payload_json, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET payload_json = excluded.payload_json, updated_at = excluded.updated_at",
            params![
                rule.id,
                serde_json::to_string(&rule)?,
                Utc::now().to_rfc3339(),
            ],
        )?;
        Ok(rule)
    }

    pub fn list_permission_rules(&self) -> StoreResult<Vec<PermissionRule>> {
        let conn = self.read_lock()?;
        let mut stmt = conn.prepare("SELECT payload_json FROM permission_rules")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(serde_json::from_str(&r?)?);
        }
        Ok(out)
    }

    // -------------------------------------------------------------------------
    // External & Custom Tools Registry
    // -------------------------------------------------------------------------

    /// Insert a built-in tool if absent, without emitting a startup event.
    pub fn seed_tool_quiet(&self, tool: ToolDefinition) -> StoreResult<()> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT OR IGNORE INTO tools (name, provider_id, payload_json, updated_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                tool.name,
                tool.provider_id,
                serde_json::to_string(&tool)?,
                Utc::now().to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn upsert_tool(&self, tool: ToolDefinition) -> StoreResult<(ToolDefinition, i64)> {
        {
            let conn = self.lock()?;
            conn.execute(
                "INSERT INTO tools (name, provider_id, payload_json, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(name) DO UPDATE SET
                   provider_id = excluded.provider_id,
                   payload_json = excluded.payload_json,
                   updated_at = excluded.updated_at",
                params![
                    tool.name,
                    tool.provider_id,
                    serde_json::to_string(&tool)?,
                    Utc::now().to_rfc3339(),
                ],
            )?;
        }
        let ev = self.append_event(
            "tool.registered",
            None,
            None,
            serde_json::json!({
                "name": tool.name,
                "provider_id": tool.provider_id,
                "enabled": tool.enabled,
                "default_effect": tool.default_effect,
            }),
        )?;
        Ok((tool, ev.seq))
    }

    pub fn get_tool(&self, name: &str) -> StoreResult<ToolDefinition> {
        let conn = self.read_lock()?;
        let json: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM tools WHERE name = ?1",
                params![name],
                |r| r.get(0),
            )
            .optional()?;
        match json {
            Some(s) => Ok(serde_json::from_str(&s)?),
            None => Err(StoreError::NotFound(format!("tool {name}"))),
        }
    }

    pub fn list_tools(&self) -> StoreResult<Vec<ToolDefinition>> {
        let conn = self.read_lock()?;
        let mut stmt = conn.prepare("SELECT payload_json FROM tools ORDER BY name ASC")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(serde_json::from_str(&r?)?);
        }
        Ok(out)
    }

    // -------------------------------------------------------------------------
    // Infrastructure & UPS Monitoring
    // -------------------------------------------------------------------------

    fn derive_infra_health_and_alerts(ingest: &InfraTelemetryIngest) -> (HealthState, Vec<String>) {
        let mut alerts = Vec::new();
        let mut derived_health = ingest.health.unwrap_or(HealthState::Healthy);

        let bump_warning = |h: &mut HealthState| {
            if *h == HealthState::Healthy || *h == HealthState::Unknown {
                *h = HealthState::Warning;
            }
        };

        if let Some(ups) = &ingest.ups {
            let st = ups.status.to_uppercase();
            if st.contains("OB") || st.contains("ONBATT") {
                alerts.push(format!("UPS {} is ON BATTERY ({})", ingest.name, ups.status));
                bump_warning(&mut derived_health);
            }
            if let Some(pct) = ups.battery_charge_pct {
                if pct <= 25.0 {
                    alerts.push(format!("UPS {} battery critical: {:.1}%", ingest.name, pct));
                    derived_health = HealthState::Critical;
                } else if pct <= 50.0 && derived_health == HealthState::Healthy {
                    alerts.push(format!("UPS {} battery low: {:.1}%", ingest.name, pct));
                    bump_warning(&mut derived_health);
                }
            }
            if let Some(load) = ups.load_pct {
                if load >= 85.0 {
                    alerts.push(format!("UPS {} high load: {:.1}%", ingest.name, load));
                    bump_warning(&mut derived_health);
                }
            }
        }

        if let Some(comp) = &ingest.compute {
            if let Some(temp) = comp.temperature_c {
                if temp >= 85.0 {
                    alerts.push(format!("Node {} high temperature: {:.1}C", ingest.name, temp));
                    derived_health = HealthState::Critical;
                } else if temp >= 75.0 && derived_health == HealthState::Healthy {
                    alerts.push(format!("Node {} warm temperature: {:.1}C", ingest.name, temp));
                    bump_warning(&mut derived_health);
                }
            }
            if let Some(psi) = comp.io_pressure_avg10_pct {
                if psi >= 30.0 {
                    alerts.push(format!(
                        "Node {} disk stalling (I/O pressure {:.0}%)",
                        ingest.name, psi
                    ));
                    derived_health = HealthState::Critical;
                } else if psi >= 15.0 {
                    alerts.push(format!(
                        "Node {} high disk I/O pressure ({:.0}%)",
                        ingest.name, psi
                    ));
                    bump_warning(&mut derived_health);
                }
            }
            if let Some(lag_ms) = comp.event_loop_stall_ms {
                if lag_ms >= 5_000 {
                    alerts.push(format!(
                        "Node {} daemon stalled ({:.1}s event-loop lag)",
                        ingest.name,
                        lag_ms as f64 / 1000.0
                    ));
                    derived_health = HealthState::Critical;
                } else if lag_ms >= 1_500 {
                    alerts.push(format!(
                        "Node {} daemon lag ({:.1}s event-loop lag)",
                        ingest.name,
                        lag_ms as f64 / 1000.0
                    ));
                    bump_warning(&mut derived_health);
                }
            }
            if let Some(db_ms) = comp.db_latency_ms {
                if db_ms >= 1_000 {
                    alerts.push(format!(
                        "Node {} DB stalling ({}ms SQLite probe)",
                        ingest.name, db_ms
                    ));
                    derived_health = HealthState::Critical;
                } else if db_ms >= 250 {
                    alerts.push(format!(
                        "Node {} slow DB I/O ({}ms SQLite probe)",
                        ingest.name, db_ms
                    ));
                    bump_warning(&mut derived_health);
                }
            }
            if !comp.disks.is_empty() {
                for disk in &comp.disks {
                    let pct = if disk.total_gb > 0.0 {
                        (disk.used_gb / disk.total_gb) * 100.0
                    } else {
                        0.0
                    };
                    if disk.io_util_pct.is_some_and(|u| u >= 90.0) {
                        let u = disk.io_util_pct.unwrap_or(0.0);
                        if disk.is_db_disk {
                            alerts.push(format!(
                                "Node {} DB disk {} stalling ({:.0}% busy)",
                                ingest.name, disk.mount_point, u
                            ));
                            derived_health = HealthState::Critical;
                        } else {
                            alerts.push(format!(
                                "Node {} disk {} saturated ({:.0}% busy)",
                                ingest.name, disk.mount_point, u
                            ));
                            bump_warning(&mut derived_health);
                        }
                    }
                    if pct >= 95.0 {
                        alerts.push(format!(
                            "Node {} disk {} critically full ({:.0}%, {:.1}/{:.1} GB)",
                            ingest.name, disk.mount_point, pct, disk.used_gb, disk.total_gb
                        ));
                        derived_health = HealthState::Critical;
                    } else if pct >= 90.0 {
                        alerts.push(format!(
                            "Node {} disk {} usage above 90% ({:.1}/{:.1} GB)",
                            ingest.name, disk.mount_point, disk.used_gb, disk.total_gb
                        ));
                        bump_warning(&mut derived_health);
                    }
                }
            } else if let (Some(used), Some(total)) = (comp.disk_used_gb, comp.disk_total_gb) {
                if total > 0.0 && (used / total) >= 0.90 {
                    alerts.push(format!(
                        "Node {} disk usage above 90% ({:.1}/{:.1} GB)",
                        ingest.name, used, total
                    ));
                    bump_warning(&mut derived_health);
                }
            }
        }

        (derived_health, alerts)
    }

    pub fn ingest_infra(&self, ingest: InfraTelemetryIngest) -> StoreResult<(InfraSnapshot, i64)> {
        let (derived_health, alerts) = Self::derive_infra_health_and_alerts(&ingest);

        let snapshot = InfraSnapshot {
            node_id: ingest.node_id.clone(),
            name: ingest.name,
            kind: ingest.kind,
            health: derived_health,
            compute: ingest.compute,
            ups: ingest.ups,
            labels: ingest.labels,
            extra: ingest.extra,
            alerts,
            observed_at: Utc::now(),
        };

        {
            let conn = self.lock()?;
            conn.execute(
                "INSERT INTO infra_snapshots (node_id, payload_json, observed_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(node_id) DO UPDATE SET
                   payload_json = excluded.payload_json,
                   observed_at = excluded.observed_at",
                params![
                    snapshot.node_id,
                    serde_json::to_string(&snapshot)?,
                    snapshot.observed_at.to_rfc3339(),
                ],
            )?;
        }

        let ev = self.append_event(
            if snapshot.alerts.is_empty() {
                "infra.telemetry"
            } else {
                "infra.alert"
            },
            Some(snapshot.node_id.clone()),
            None,
            serde_json::to_value(&snapshot)?,
        )?;
        Ok((snapshot, ev.seq))
    }

    /// Quietly refresh the single `infra_snapshots` row for a machine without appending routine
    /// `infra.telemetry` rows to the append-only `events` table (preventing unbounded SQLite DB
    /// growth). Only emits an `infra.alert` event if a threshold alert fires.
    pub fn upsert_infra_snapshot_quiet(
        &self,
        ingest: InfraTelemetryIngest,
    ) -> StoreResult<InfraSnapshot> {
        let (derived_health, alerts) = Self::derive_infra_health_and_alerts(&ingest);

        let snapshot = InfraSnapshot {
            node_id: ingest.node_id.clone(),
            name: ingest.name,
            kind: ingest.kind,
            health: derived_health,
            compute: ingest.compute,
            ups: ingest.ups,
            labels: ingest.labels,
            extra: ingest.extra,
            alerts,
            observed_at: Utc::now(),
        };

        {
            let conn = self.lock()?;
            conn.execute(
                "INSERT INTO infra_snapshots (node_id, payload_json, observed_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(node_id) DO UPDATE SET
                   payload_json = excluded.payload_json,
                   observed_at = excluded.observed_at",
                params![
                    snapshot.node_id,
                    serde_json::to_string(&snapshot)?,
                    snapshot.observed_at.to_rfc3339(),
                ],
            )?;
        }

        if !snapshot.alerts.is_empty() {
            let _ = self.append_event(
                "infra.alert",
                Some(snapshot.node_id.clone()),
                None,
                serde_json::to_value(&snapshot)?,
            );
        }
        Ok(snapshot)
    }

    pub fn list_infra_snapshots(&self) -> StoreResult<Vec<InfraSnapshot>> {
        let conn = self.read_lock()?;
        let mut stmt = conn.prepare(
            "SELECT payload_json FROM infra_snapshots ORDER BY observed_at DESC",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(serde_json::from_str(&r?)?);
        }
        Ok(out)
    }

    // -------------------------------------------------------------------------
    // Managed Hosts & Agent Shells
    // -------------------------------------------------------------------------

    pub fn upsert_host(&self, mut host: HostSpec) -> StoreResult<HostSpec> {
        if host.id.trim().is_empty() {
            host.id = metrodeck_protocol::unique_id(&host.name, "host");
        }
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO hosts (id, payload_json, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET payload_json = excluded.payload_json, updated_at = excluded.updated_at",
            params![host.id, serde_json::to_string(&host)?, Utc::now().to_rfc3339()],
        )?;
        Ok(host)
    }

    pub fn get_host(&self, id: &str) -> StoreResult<HostSpec> {
        let conn = self.read_lock()?;
        let json: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM hosts WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        match json {
            Some(s) => Ok(serde_json::from_str(&s)?),
            None => Err(StoreError::NotFound(format!("host {id}"))),
        }
    }

    pub fn list_hosts(&self) -> StoreResult<Vec<HostSpec>> {
        let conn = self.read_lock()?;
        let mut stmt = conn.prepare("SELECT payload_json FROM hosts ORDER BY id ASC")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(serde_json::from_str(&r?)?);
        }
        Ok(out)
    }

    pub fn upsert_agent_session(&self, spec: AgentSessionSpec) -> StoreResult<AgentSessionSpec> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO agent_sessions (entity_id, payload_json, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(entity_id) DO UPDATE SET payload_json = excluded.payload_json, updated_at = excluded.updated_at",
            params![
                spec.entity_id,
                serde_json::to_string(&spec)?,
                spec.updated_at.to_rfc3339(),
            ],
        )?;
        Ok(spec)
    }

    /// Atomically update ONLY `status` and `updated_at` on an existing `agent_sessions` row
    /// inside the SQLite lock so background status reconcilers / turn transitions can never
    /// clobber concurrent user edits (`name`, `permission_mode`, `mcp_ids`, `active_goal`).
    pub fn update_agent_session_status(
        &self,
        entity_id: &str,
        status: EntityStatus,
    ) -> StoreResult<AgentSessionSpec> {
        let conn = self.lock()?;
        let json: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM agent_sessions WHERE entity_id = ?1",
                params![entity_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(raw) = json else {
            return Err(StoreError::NotFound(format!("agent session {entity_id}")));
        };
        let mut spec: AgentSessionSpec = serde_json::from_str(&raw)?;
        spec.status = status;
        spec.updated_at = Utc::now();
        conn.execute(
            "UPDATE agent_sessions SET payload_json = ?2, updated_at = ?3 WHERE entity_id = ?1",
            params![
                entity_id,
                serde_json::to_string(&spec)?,
                spec.updated_at.to_rfc3339(),
            ],
        )?;
        Ok(spec)
    }

    pub fn get_agent_session(&self, entity_id: &str) -> StoreResult<AgentSessionSpec> {
        let conn = self.read_lock()?;
        let json: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM agent_sessions WHERE entity_id = ?1",
                params![entity_id],
                |r| r.get(0),
            )
            .optional()?;
        match json {
            Some(s) => Ok(serde_json::from_str(&s)?),
            None => Err(StoreError::NotFound(format!("agent session {entity_id}"))),
        }
    }

    pub fn list_agent_sessions(&self) -> StoreResult<Vec<AgentSessionSpec>> {
        let conn = self.read_lock()?;
        let mut stmt = conn.prepare(
            "SELECT payload_json FROM agent_sessions ORDER BY updated_at DESC",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(serde_json::from_str(&r?)?);
        }
        Ok(out)
    }

    pub fn delete_agent_session(&self, entity_id: &str) -> StoreResult<i64> {
        let existing = self.get_agent_session(entity_id).ok();
        {
            let conn = self.lock()?;
            let deleted = conn.execute(
                "DELETE FROM agent_sessions WHERE entity_id = ?1",
                params![entity_id],
            )?;
            let _ = conn.execute("DELETE FROM entities WHERE id = ?1", params![entity_id]);
            if deleted == 0 {
                return Err(StoreError::NotFound(format!("agent session {entity_id}")));
            }
        }
        let ev = self.append_event(
            "agent.shutdown",
            Some(entity_id.to_string()),
            existing.and_then(|s| s.project_id),
            serde_json::json!({ "entity_id": entity_id, "status": "stopped" }),
        )?;
        Ok(ev.seq)
    }

    // -------------------------------------------------------------------------
    // Durable Notification Outbox (Android Push / Inbox)
    // -------------------------------------------------------------------------

    pub fn enqueue_notification(
        &self,
        notif: NotificationRecord,
    ) -> StoreResult<(NotificationRecord, i64)> {
        {
            let conn = self.lock()?;
            conn.execute(
                "INSERT INTO notifications (id, delivered, payload_json, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    notif.id,
                    if notif.delivered { 1 } else { 0 },
                    serde_json::to_string(&notif)?,
                    notif.created_at.to_rfc3339(),
                ],
            )?;
        }
        let ev = self.append_event(
            "notification.created",
            None,
            None,
            serde_json::to_value(&notif)?,
        )?;
        Ok((notif, ev.seq))
    }

    pub fn list_notifications(&self, undelivered_only: bool) -> StoreResult<Vec<NotificationRecord>> {
        let conn = self.read_lock()?;
        let mut out = Vec::new();
        if undelivered_only {
            let mut stmt = conn.prepare(
                "SELECT payload_json FROM notifications WHERE delivered = 0 ORDER BY created_at DESC LIMIT 200",
            )?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            for r in rows {
                out.push(serde_json::from_str(&r?)?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT payload_json FROM notifications ORDER BY created_at DESC LIMIT 200",
            )?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            for r in rows {
                out.push(serde_json::from_str(&r?)?);
            }
        }
        Ok(out)
    }

    // -------------------------------------------------------------------------
    // AI Provider Integrations (Isolated Credentials Metadata)
    // -------------------------------------------------------------------------

    /// Insert a default catalog row if absent, without emitting a startup event.
    pub fn seed_provider_integration_quiet(
        &self,
        integration: ProviderIntegration,
    ) -> StoreResult<()> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT OR IGNORE INTO provider_integrations (id, provider, status, payload_json, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                integration.id,
                integration.provider.as_str(),
                serde_json::to_string(&integration.status)?,
                serde_json::to_string(&integration)?,
                integration.updated_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn upsert_provider_integration(
        &self,
        integration: ProviderIntegration,
    ) -> StoreResult<(ProviderIntegration, i64)> {
        {
            let conn = self.lock()?;
            // If this integration is marked default for its provider, unset `is_default`
            // on sibling integrations of the same provider so only one default exists.
            if integration.is_default {
                let provider_key = integration.provider.as_str().to_string();
                let mut stmt = conn.prepare(
                    "SELECT id, payload_json FROM provider_integrations WHERE provider = ?1 AND id != ?2",
                )?;
                let siblings: Vec<(String, String)> = stmt
                    .query_map(params![provider_key, integration.id], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })?
                    .filter_map(Result::ok)
                    .collect();
                drop(stmt);

                for (sib_id, sib_json) in siblings {
                    if let Ok(mut sib) = serde_json::from_str::<ProviderIntegration>(&sib_json) {
                        if sib.is_default {
                            sib.is_default = false;
                            sib.updated_at = Utc::now();
                            conn.execute(
                                "UPDATE provider_integrations SET payload_json = ?1, updated_at = ?2 WHERE id = ?3",
                                params![
                                    serde_json::to_string(&sib)?,
                                    sib.updated_at.to_rfc3339(),
                                    sib_id
                                ],
                            )?;
                        }
                    }
                }
            }

            conn.execute(
                "INSERT INTO provider_integrations (id, provider, status, payload_json, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(id) DO UPDATE SET
                   provider = excluded.provider,
                   status = excluded.status,
                   payload_json = excluded.payload_json,
                   updated_at = excluded.updated_at",
                params![
                    integration.id,
                    integration.provider.as_str(),
                    serde_json::to_string(&integration.status)?,
                    serde_json::to_string(&integration)?,
                    integration.updated_at.to_rfc3339(),
                ],
            )?;
        }

        let ev = self.append_event(
            "integration.updated",
            Some(integration.id.clone()),
            None,
            serde_json::to_value(&integration)?,
        )?;
        Ok((integration, ev.seq))
    }

    pub fn get_provider_integration(&self, id: &str) -> StoreResult<ProviderIntegration> {
        let conn = self.read_lock()?;
        let json: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM provider_integrations WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        match json {
            Some(s) => Ok(serde_json::from_str(&s)?),
            None => Err(StoreError::NotFound(format!("provider integration {id}"))),
        }
    }

    pub fn list_provider_integrations(&self) -> StoreResult<Vec<ProviderIntegration>> {
        let conn = self.read_lock()?;
        let mut stmt = conn.prepare(
            "SELECT payload_json FROM provider_integrations ORDER BY provider ASC, id ASC",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(serde_json::from_str(&r?)?);
        }
        Ok(out)
    }

    pub fn delete_provider_integration(&self, id: &str) -> StoreResult<i64> {
        {
            let conn = self.lock()?;
            let affected = conn.execute(
                "DELETE FROM provider_integrations WHERE id = ?1",
                params![id],
            )?;
            if affected == 0 {
                return Err(StoreError::NotFound(format!("provider integration {id}")));
            }
        }
        let ev = self.append_event(
            "integration.deleted",
            Some(id.to_string()),
            None,
            serde_json::json!({ "id": id }),
        )?;
        Ok(ev.seq)
    }

    /// Resolve the best connected `ProviderIntegration` for a given `AgentRuntime`.
    /// Prefers `is_default == true`, falling back to any connected integration matching
    /// the runtime or its canonical provider.
    pub fn resolve_default_integration_for_runtime(
        &self,
        runtime: &AgentRuntime,
    ) -> StoreResult<Option<ProviderIntegration>> {
        let all = self.list_provider_integrations()?;
        let expected_provider = AiProviderKind::for_runtime(runtime);
        let matching: Vec<ProviderIntegration> = all
            .into_iter()
            .filter(|i| {
                i.status == IntegrationStatus::Connected
                    && (i.supported_runtimes.contains(runtime)
                        || expected_provider.as_ref() == Some(&i.provider))
            })
            .collect();

        if let Some(def) = matching.iter().find(|i| i.is_default) {
            return Ok(Some(def.clone()));
        }
        Ok(matching.into_iter().next())
    }

    /// Resolve all connected Git forge integrations (GitHub & GitLab), sorted with defaults first.
    pub fn list_connected_git_integrations(&self) -> StoreResult<Vec<ProviderIntegration>> {
        let mut list: Vec<ProviderIntegration> = self
            .list_provider_integrations()?
            .into_iter()
            .filter(|i| i.status == IntegrationStatus::Connected && i.provider.is_git_provider())
            .collect();
        list.sort_by(|a, b| b.is_default.cmp(&a.is_default).then_with(|| a.id.cmp(&b.id)));
        Ok(list)
    }

    /// Resolve the best connected Git integration for a specific provider (`Github` or `Gitlab`).
    pub fn resolve_default_git_integration(
        &self,
        provider: &AiProviderKind,
    ) -> StoreResult<Option<ProviderIntegration>> {
        let matching: Vec<ProviderIntegration> = self
            .list_connected_git_integrations()?
            .into_iter()
            .filter(|i| &i.provider == provider)
            .collect();
        if let Some(def) = matching.iter().find(|i| i.is_default) {
            return Ok(Some(def.clone()));
        }
        Ok(matching.into_iter().next())
    }

    // -------------------------------------------------------------------------
    // Session Limits & API Spend Usage Ledger
    // -------------------------------------------------------------------------

    pub fn insert_usage_record(&self, mut record: UsageRecord) -> StoreResult<(UsageRecord, i64)> {
        if !record.cost_usd.is_finite() || record.cost_usd < 0.0 {
            record.cost_usd = 0.0;
        }
        {
            let conn = self.lock()?;
            conn.execute(
                "INSERT INTO usage_records
                 (id, integration_id, provider, billing_mode, agent_id, project_id, model,
                  input_tokens, output_tokens, cache_read_tokens, cache_write_tokens,
                  cost_usd, source, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    record.id,
                    record.integration_id,
                    serde_json::to_string(&record.provider)?,
                    serde_json::to_string(&record.billing_mode)?,
                    record.agent_id,
                    record.project_id,
                    record.model,
                    record.input_tokens as i64,
                    record.output_tokens as i64,
                    record.cache_read_tokens as i64,
                    record.cache_write_tokens as i64,
                    record.cost_usd,
                    record.source,
                    record.created_at.to_rfc3339(),
                ],
            )?;
        }
        let ev = self.append_event(
            "usage.recorded",
            record.agent_id.clone().or_else(|| Some(record.integration_id.clone())),
            record.project_id.clone(),
            serde_json::to_value(&record)?,
        )?;
        Ok((record, ev.seq))
    }

    pub fn list_usage_records_since(&self, since: DateTime<Utc>) -> StoreResult<Vec<UsageRecord>> {
        let conn = self.read_lock()?;
        let mut stmt = conn.prepare(
            "SELECT id, integration_id, provider, billing_mode, agent_id, project_id, model,
                    input_tokens, output_tokens, cache_read_tokens, cache_write_tokens,
                    cost_usd, source, created_at
             FROM usage_records
             WHERE created_at >= ?1
             ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map(params![since.to_rfc3339()], |row| {
            let prov_s: String = row.get(2)?;
            let mode_s: String = row.get(3)?;
            let created_s: String = row.get(13)?;
            Ok(UsageRecord {
                id: row.get(0)?,
                integration_id: row.get(1)?,
                provider: serde_json::from_str(&prov_s)
                    .unwrap_or(AiProviderKind::Custom(prov_s.trim_matches('"').to_string())),
                billing_mode: serde_json::from_str(&mode_s).unwrap_or(BillingMode::ApiKey),
                agent_id: row.get(4)?,
                project_id: row.get(5)?,
                model: row.get(6)?,
                input_tokens: row.get::<_, i64>(7)?.max(0) as u64,
                output_tokens: row.get::<_, i64>(8)?.max(0) as u64,
                cache_read_tokens: row.get::<_, i64>(9)?.max(0) as u64,
                cache_write_tokens: row.get::<_, i64>(10)?.max(0) as u64,
                cost_usd: {
                    let raw = row.get::<_, f64>(11)?;
                    if raw.is_finite() { raw.max(0.0) } else { 0.0 }
                },
                source: row.get(12)?,
                created_at: parse_dt(&created_s),
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn get_usage_setting_json(&self, key: &str) -> StoreResult<Option<String>> {
        let conn = self.read_lock()?;
        conn.query_row(
            "SELECT payload_json FROM usage_settings WHERE key = ?1",
            params![key],
            |r| r.get(0),
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn set_usage_setting_json(&self, key: &str, payload_json: &str) -> StoreResult<()> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO usage_settings (key, payload_json, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET
               payload_json = excluded.payload_json,
               updated_at = excluded.updated_at",
            params![key, payload_json, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn get_monthly_api_budget_usd(&self) -> StoreResult<f64> {
        if let Some(raw) = self.get_usage_setting_json("global_monthly_api_budget_usd")? {
            if let Ok(v) = serde_json::from_str::<f64>(&raw) {
                if v.is_finite() && v > 0.0 {
                    return Ok(v);
                }
            }
        }
        Ok(100.0)
    }

    pub fn set_monthly_api_budget_usd(&self, budget_usd: f64) -> StoreResult<f64> {
        let clean = if budget_usd.is_finite() && budget_usd > 0.0 {
            budget_usd
        } else {
            100.0
        };
        self.set_usage_setting_json(
            "global_monthly_api_budget_usd",
            &serde_json::to_string(&clean)?,
        )?;
        Ok(clean)
    }

    pub fn get_integration_usage_config(
        &self,
        integration_id: &str,
    ) -> StoreResult<IntegrationUsageConfig> {
        let key = format!("int_cfg:{integration_id}");
        if let Some(raw) = self.get_usage_setting_json(&key)? {
            if let Ok(cfg) = serde_json::from_str::<IntegrationUsageConfig>(&raw) {
                return Ok(cfg);
            }
        }
        Ok(IntegrationUsageConfig::default())
    }

    pub fn set_integration_usage_config(
        &self,
        integration_id: &str,
        cfg: &IntegrationUsageConfig,
    ) -> StoreResult<()> {
        let key = format!("int_cfg:{integration_id}");
        self.set_usage_setting_json(&key, &serde_json::to_string(cfg)?)
    }

    // -------------------------------------------------------------------------
    // Extensions (Tool Packages) + Tool / Permission Cleanup
    // -------------------------------------------------------------------------

    pub fn upsert_extension(&self, mut ext: ExtensionPackage) -> StoreResult<(ExtensionPackage, i64)> {
        if ext.id.trim().is_empty() {
            ext.id = metrodeck_protocol::unique_id(&ext.name, "ext");
        }
        ext.updated_at = Utc::now();
        {
            let conn = self.lock()?;
            conn.execute(
                "INSERT INTO extensions (id, payload_json, updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(id) DO UPDATE SET
                   payload_json = excluded.payload_json,
                   updated_at = excluded.updated_at",
                params![
                    ext.id,
                    serde_json::to_string(&ext)?,
                    ext.updated_at.to_rfc3339(),
                ],
            )?;
        }
        let ev = self.append_event(
            "extension.upserted",
            Some(ext.id.clone()),
            None,
            serde_json::to_value(&ext)?,
        )?;
        Ok((ext, ev.seq))
    }

    pub fn get_extension(&self, id: &str) -> StoreResult<ExtensionPackage> {
        let conn = self.read_lock()?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM extensions WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        let raw = raw.ok_or_else(|| StoreError::NotFound(format!("extension {id}")))?;
        Ok(serde_json::from_str(&raw)?)
    }

    pub fn list_extensions(&self) -> StoreResult<Vec<ExtensionPackage>> {
        let conn = self.read_lock()?;
        let mut stmt =
            conn.prepare("SELECT payload_json FROM extensions ORDER BY updated_at DESC")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(serde_json::from_str(&r?)?);
        }
        Ok(out)
    }

    pub fn delete_extension(&self, id: &str) -> StoreResult<i64> {
        let affected = {
            let conn = self.lock()?;
            conn.execute("DELETE FROM extensions WHERE id = ?1", params![id])?
        };
        if affected == 0 {
            return Err(StoreError::NotFound(format!("extension {id}")));
        }
        let ev = self.append_event(
            "extension.deleted",
            Some(id.to_string()),
            None,
            serde_json::json!({ "id": id }),
        )?;
        Ok(ev.seq)
    }

    pub fn delete_tool(&self, name: &str) -> StoreResult<i64> {
        let affected = {
            let conn = self.lock()?;
            conn.execute("DELETE FROM tools WHERE name = ?1", params![name])?
        };
        if affected == 0 {
            return Err(StoreError::NotFound(format!("tool {name}")));
        }
        let ev = self.append_event(
            "tool.deleted",
            None,
            None,
            serde_json::json!({ "name": name }),
        )?;
        Ok(ev.seq)
    }

    pub fn delete_tools_by_provider(&self, provider_id: &str) -> StoreResult<usize> {
        let conn = self.lock()?;
        let affected = conn.execute(
            "DELETE FROM tools WHERE provider_id = ?1",
            params![provider_id],
        )?;
        Ok(affected)
    }

    pub fn delete_permission_rule(&self, id: &str) -> StoreResult<i64> {
        let affected = {
            let conn = self.lock()?;
            conn.execute("DELETE FROM permission_rules WHERE id = ?1", params![id])?
        };
        if affected == 0 {
            return Err(StoreError::NotFound(format!("permission rule {id}")));
        }
        let ev = self.append_event(
            "policy.rule_deleted",
            None,
            None,
            serde_json::json!({ "id": id }),
        )?;
        Ok(ev.seq)
    }

    pub fn delete_permission_rules_with_prefix(&self, prefix: &str) -> StoreResult<usize> {
        let conn = self.lock()?;
        let like_pat = escape_like_prefix(prefix);
        let affected = conn.execute(
            "DELETE FROM permission_rules WHERE id LIKE ?1 ESCAPE '\\'",
            params![like_pat],
        )?;
        Ok(affected)
    }

    // -------------------------------------------------------------------------
    // Project & Cross-Project Secret Metadata (values live strictly in vault/ or external managers)
    // -------------------------------------------------------------------------

    pub fn upsert_project_secret(
        &self,
        mut sec: ProjectSecretSpec,
    ) -> StoreResult<(ProjectSecretSpec, i64)> {
        if sec.id.trim().is_empty() {
            sec.id = metrodeck_protocol::unique_id(&sec.name, "sec");
        }
        sec.updated_at = Utc::now();
        {
            let conn = self.lock()?;
            conn.execute(
                "INSERT INTO project_secrets (id, payload_json, updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(id) DO UPDATE SET
                   payload_json = excluded.payload_json,
                   updated_at = excluded.updated_at",
                params![
                    sec.id,
                    serde_json::to_string(&sec)?,
                    sec.updated_at.to_rfc3339(),
                ],
            )?;
        }
        let ev = self.append_event(
            "secret.upserted",
            Some(sec.id.clone()),
            sec.owner_project_id.clone(),
            serde_json::json!({
                "id": sec.id,
                "name": sec.name,
                "kind": sec.kind,
                "source": sec.source,
                "owner_project_id": sec.owner_project_id,
                "shared_with_projects": sec.shared_with_projects,
            }),
        )?;
        Ok((sec, ev.seq))
    }

    pub fn get_project_secret(&self, id: &str) -> StoreResult<ProjectSecretSpec> {
        let conn = self.read_lock()?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM project_secrets WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        let raw = raw.ok_or_else(|| StoreError::NotFound(format!("secret {id}")))?;
        Ok(serde_json::from_str(&raw)?)
    }

    pub fn list_project_secrets(&self) -> StoreResult<Vec<ProjectSecretSpec>> {
        let conn = self.read_lock()?;
        let mut stmt =
            conn.prepare("SELECT payload_json FROM project_secrets ORDER BY updated_at DESC")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(serde_json::from_str(&r?)?);
        }
        Ok(out)
    }

    pub fn delete_project_secret(&self, id: &str) -> StoreResult<i64> {
        let affected = {
            let conn = self.lock()?;
            conn.execute("DELETE FROM project_secrets WHERE id = ?1", params![id])?
        };
        if affected == 0 {
            return Err(StoreError::NotFound(format!("secret {id}")));
        }
        let ev = self.append_event(
            "secret.deleted",
            Some(id.to_string()),
            None,
            serde_json::json!({ "id": id }),
        )?;
        Ok(ev.seq)
    }

    // -------------------------------------------------------------------------
    // Per-Infra Rotating Auth & Secret Broker Leases
    // -------------------------------------------------------------------------

    /// Create a new per-infra rotating token family. Only SHA-256 hashes of the
    /// access & refresh tokens are stored in SQLite (zero plaintext credentials at rest).
    #[allow(clippy::too_many_arguments)]
    pub fn create_infra_token_family(
        &self,
        infra_id: &str,
        label: &str,
        access_hash: &str,
        refresh_hash: &str,
        allowed_project_ids: &[String],
        allowed_secret_ids: &[String],
        allowed_scopes: &[String],
        access_ttl_secs: u64,
        refresh_ttl_secs: u64,
    ) -> StoreResult<InfraTokenFamilyInfo> {
        let now = Utc::now();
        let family_id = format!("fam-{}", Uuid::now_v7().simple());
        let access_ttl_secs = access_ttl_secs.clamp(60, 86_400);
        let refresh_ttl_secs = refresh_ttl_secs.clamp(300, 7_776_000);
        let access_exp = now
            .checked_add_signed(chrono::Duration::seconds(access_ttl_secs as i64))
            .ok_or_else(|| StoreError::InvalidPath("access_ttl_secs timestamp overflow".into()))?;
        let refresh_exp = now
            .checked_add_signed(chrono::Duration::seconds(refresh_ttl_secs as i64))
            .ok_or_else(|| StoreError::InvalidPath("refresh_ttl_secs timestamp overflow".into()))?;
        let projects_json = serde_json::to_string(allowed_project_ids)?;
        let secrets_json = serde_json::to_string(allowed_secret_ids)?;
        let scopes_json = serde_json::to_string(allowed_scopes)?;
        let now_s = now.to_rfc3339();
        let access_exp_s = access_exp.to_rfc3339();
        let refresh_exp_s = refresh_exp.to_rfc3339();
        let audit_id = format!("laud-{}", Uuid::now_v7().simple());

        {
            let mut conn = self.lock()?;
            let tx = conn.transaction()?;
            tx.execute(
                "INSERT INTO infra_token_families (
                    family_id, infra_id, label, status,
                    current_access_hash, access_expires_at,
                    current_refresh_hash, refresh_expires_at,
                    allowed_project_ids_json, allowed_secret_ids_json, allowed_scopes_json,
                    access_ttl_secs, refresh_ttl_secs, rotation_count,
                    created_at, last_rotated_at, last_used_at, revoked_at, revoked_reason
                ) VALUES (?1, ?2, ?3, 'active', ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 0, ?13, NULL, NULL, NULL, NULL)",
                params![
                    family_id,
                    infra_id,
                    label,
                    access_hash,
                    access_exp_s,
                    refresh_hash,
                    refresh_exp_s,
                    projects_json,
                    secrets_json,
                    scopes_json,
                    access_ttl_secs as i64,
                    refresh_ttl_secs as i64,
                    now_s,
                ],
            )?;
            tx.execute(
                "INSERT INTO infra_refresh_tokens (token_hash, family_id, generation, used_at, expires_at, created_at)
                 VALUES (?1, ?2, 0, NULL, ?3, ?4)",
                params![refresh_hash, family_id, refresh_exp_s, now_s],
            )?;
            tx.execute(
                "INSERT INTO infra_lease_audit_log (id, infra_id, family_id, action, detail, secret_id, created_at)
                 VALUES (?1, ?2, ?3, 'issued', ?4, NULL, ?5)",
                params![
                    audit_id,
                    infra_id,
                    family_id,
                    format!("Issued rotating lease '{}' (access={}s, refresh={}s)", label, access_ttl_secs, refresh_ttl_secs),
                    now_s,
                ],
            )?;
            tx.commit()?;
        }

        let family = InfraTokenFamilyInfo {
            family_id: family_id.clone(),
            infra_id: infra_id.to_string(),
            label: label.to_string(),
            status: InfraLeaseStatus::Active,
            allowed_project_ids: allowed_project_ids.to_vec(),
            allowed_secret_ids: allowed_secret_ids.to_vec(),
            allowed_scopes: allowed_scopes.to_vec(),
            access_ttl_secs,
            refresh_ttl_secs,
            rotation_count: 0,
            created_at: now,
            last_rotated_at: None,
            last_used_at: None,
            access_expires_at: Some(access_exp),
            refresh_expires_at: Some(refresh_exp),
            revoked_at: None,
            revoked_reason: None,
        };
        let _ = self.append_event(
            "infra.lease.issued",
            Some(infra_id.to_string()),
            None,
            serde_json::json!({ "infra_id": infra_id, "family_id": family_id, "label": label }),
        );
        Ok(family)
    }

    pub fn list_infra_token_families(
        &self,
        infra_id: Option<&str>,
    ) -> StoreResult<Vec<InfraTokenFamilyInfo>> {
        let conn = self.read_lock()?;
        let mut out = Vec::new();
        if let Some(iid) = infra_id {
            let mut stmt = conn.prepare(
                "SELECT family_id, infra_id, label, status,
                        allowed_project_ids_json, allowed_secret_ids_json, allowed_scopes_json,
                        access_ttl_secs, refresh_ttl_secs, rotation_count,
                        created_at, last_rotated_at, last_used_at,
                        access_expires_at, refresh_expires_at, revoked_at, revoked_reason
                 FROM infra_token_families
                 WHERE infra_id = ?1
                 ORDER BY created_at DESC",
            )?;
            let rows = stmt.query_map(params![iid], row_to_infra_family)?;
            for r in rows {
                out.push(r?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT family_id, infra_id, label, status,
                        allowed_project_ids_json, allowed_secret_ids_json, allowed_scopes_json,
                        access_ttl_secs, refresh_ttl_secs, rotation_count,
                        created_at, last_rotated_at, last_used_at,
                        access_expires_at, refresh_expires_at, revoked_at, revoked_reason
                 FROM infra_token_families
                 ORDER BY created_at DESC",
            )?;
            let rows = stmt.query_map([], row_to_infra_family)?;
            for r in rows {
                out.push(r?);
            }
        }
        Ok(out)
    }

    pub fn get_infra_token_family(&self, family_id: &str) -> StoreResult<InfraTokenFamilyInfo> {
        let conn = self.read_lock()?;
        conn.query_row(
            "SELECT family_id, infra_id, label, status,
                    allowed_project_ids_json, allowed_secret_ids_json, allowed_scopes_json,
                    access_ttl_secs, refresh_ttl_secs, rotation_count,
                    created_at, last_rotated_at, last_used_at,
                    access_expires_at, refresh_expires_at, revoked_at, revoked_reason
             FROM infra_token_families
             WHERE family_id = ?1",
            params![family_id],
            row_to_infra_family,
        )
        .optional()?
        .ok_or_else(|| StoreError::NotFound(format!("infra token family {family_id}")))
    }

    /// Authenticate a short-lived infra access token hash (`mdk_iat_...`).
    /// Verifies active status + expiry and updates `last_used_at`.
    pub fn authenticate_infra_access_hash(
        &self,
        access_hash: &str,
    ) -> StoreResult<Option<InfraTokenFamilyInfo>> {
        let now = Utc::now();
        let now_s = now.to_rfc3339();
        let conn = self.lock()?;
        let found: Option<InfraTokenFamilyInfo> = conn
            .query_row(
                "SELECT family_id, infra_id, label, status,
                        allowed_project_ids_json, allowed_secret_ids_json, allowed_scopes_json,
                        access_ttl_secs, refresh_ttl_secs, rotation_count,
                        created_at, last_rotated_at, last_used_at,
                        access_expires_at, refresh_expires_at, revoked_at, revoked_reason
                 FROM infra_token_families
                 WHERE current_access_hash = ?1",
                params![access_hash],
                row_to_infra_family,
            )
            .optional()?;
        let Some(mut family) = found else {
            return Ok(None);
        };
        if family.status != InfraLeaseStatus::Active {
            return Ok(None);
        }
        if let Some(exp) = family.access_expires_at {
            if exp <= now {
                return Ok(None);
            }
        } else {
            return Ok(None);
        }
        let _ = conn.execute(
            "UPDATE infra_token_families SET last_used_at = ?1 WHERE family_id = ?2",
            params![now_s, family.family_id],
        );
        family.last_used_at = Some(now);
        Ok(Some(family))
    }

    /// Atomically rotate a single-use infra refresh token (`mdk_irt_...`).
    ///
    /// Security guarantee (RFC 6819 / OAuth2 Refresh Token Rotation):
    /// If a previously-used refresh token is presented again, the ENTIRE token family
    /// (including its currently-active access & refresh tokens) is IMMEDIATELY revoked
    /// with status `compromised_reuse_detected` and an audit event + live alert is emitted.
    pub fn rotate_infra_refresh_token(
        &self,
        presented_refresh_hash: &str,
        new_access_hash: &str,
        new_refresh_hash: &str,
    ) -> StoreResult<RotateRefreshOutcome> {
        let now = Utc::now();
        let now_s = now.to_rfc3339();
        let audit_id = format!("laud-{}", Uuid::now_v7().simple());

        let outcome = {
            let mut conn = self.lock()?;
            let tx = conn.transaction()?;

            let token_row: Option<(String, i64, Option<String>, String)> = tx
                .query_row(
                    "SELECT family_id, generation, used_at, expires_at
                     FROM infra_refresh_tokens
                     WHERE token_hash = ?1",
                    params![presented_refresh_hash],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;

            let Some((family_id, generation, used_at, token_expires_s)) = token_row else {
                return Ok(RotateRefreshOutcome::Unknown);
            };

            let family_row: Option<(InfraTokenFamilyInfo, Option<String>)> = tx
                .query_row(
                    "SELECT family_id, infra_id, label, status,
                            allowed_project_ids_json, allowed_secret_ids_json, allowed_scopes_json,
                            access_ttl_secs, refresh_ttl_secs, rotation_count,
                            created_at, last_rotated_at, last_used_at,
                            access_expires_at, refresh_expires_at, revoked_at, revoked_reason,
                            current_refresh_hash
                     FROM infra_token_families
                     WHERE family_id = ?1",
                    params![family_id],
                    |r| Ok((row_to_infra_family(r)?, r.get::<_, Option<String>>(17)?)),
                )
                .optional()?;

            let Some((mut family, current_refresh_hash)) = family_row else {
                return Ok(RotateRefreshOutcome::Unknown);
            };

            // Case 1: Reuse detection! Either this refresh token was ALREADY spent (`used_at.is_some()`),
            // or it does not match the family's active `current_refresh_hash` while the family is active.
            let is_reused = used_at.is_some()
                || (family.status == InfraLeaseStatus::Active
                    && current_refresh_hash.as_deref() != Some(presented_refresh_hash));

            if is_reused {
                let reason = format!(
                    "Refresh token reuse detected on generation {} — entire token family locked",
                    generation
                );
                tx.execute(
                    "UPDATE infra_token_families
                     SET status = 'compromised_reuse_detected',
                         current_access_hash = NULL,
                         current_refresh_hash = NULL,
                         revoked_at = COALESCE(revoked_at, ?1),
                         revoked_reason = ?2
                     WHERE family_id = ?3",
                    params![now_s, reason, family.family_id],
                )?;
                tx.execute(
                    "INSERT INTO infra_lease_audit_log (id, infra_id, family_id, action, detail, secret_id, created_at)
                     VALUES (?1, ?2, ?3, 'reuse_detected', ?4, NULL, ?5)",
                    params![audit_id, family.infra_id, family.family_id, reason, now_s],
                )?;
                tx.commit()?;

                family.status = InfraLeaseStatus::CompromisedReuseDetected;
                family.revoked_at = family.revoked_at.or(Some(now));
                family.revoked_reason = Some(reason);
                RotateRefreshOutcome::ReuseDetected { family }
            } else if family.status != InfraLeaseStatus::Active {
                tx.commit()?;
                RotateRefreshOutcome::Revoked { family }
            } else if parse_dt(&token_expires_s) <= now {
                tx.commit()?;
                RotateRefreshOutcome::Expired {
                    family_id: family.family_id,
                    infra_id: family.infra_id,
                }
            } else {
                // Valid single-use refresh token! Mark it spent and issue the next generation.
                let next_gen = generation + 1;
                let access_ttl_secs = family.access_ttl_secs.clamp(60, 86_400);
                let refresh_ttl_secs = family.refresh_ttl_secs.clamp(300, 7_776_000);
                let access_exp = now
                    .checked_add_signed(chrono::Duration::seconds(access_ttl_secs as i64))
                    .ok_or_else(|| {
                        StoreError::InvalidPath("access_ttl_secs timestamp overflow".into())
                    })?;
                let refresh_exp = now
                    .checked_add_signed(chrono::Duration::seconds(refresh_ttl_secs as i64))
                    .ok_or_else(|| {
                        StoreError::InvalidPath("refresh_ttl_secs timestamp overflow".into())
                    })?;
                let access_exp_s = access_exp.to_rfc3339();
                let refresh_exp_s = refresh_exp.to_rfc3339();

                tx.execute(
                    "UPDATE infra_refresh_tokens SET used_at = ?1 WHERE token_hash = ?2",
                    params![now_s, presented_refresh_hash],
                )?;
                tx.execute(
                    "INSERT INTO infra_refresh_tokens (token_hash, family_id, generation, used_at, expires_at, created_at)
                     VALUES (?1, ?2, ?3, NULL, ?4, ?5)",
                    params![new_refresh_hash, family.family_id, next_gen, refresh_exp_s, now_s],
                )?;
                tx.execute(
                    "UPDATE infra_token_families
                     SET current_access_hash = ?1,
                         access_expires_at = ?2,
                         current_refresh_hash = ?3,
                         refresh_expires_at = ?4,
                         rotation_count = rotation_count + 1,
                         last_rotated_at = ?5,
                         last_used_at = ?5
                     WHERE family_id = ?6",
                    params![
                        new_access_hash,
                        access_exp_s,
                        new_refresh_hash,
                        refresh_exp_s,
                        now_s,
                        family.family_id,
                    ],
                )?;
                tx.execute(
                    "INSERT INTO infra_lease_audit_log (id, infra_id, family_id, action, detail, secret_id, created_at)
                     VALUES (?1, ?2, ?3, 'rotated', ?4, NULL, ?5)",
                    params![
                        audit_id,
                        family.infra_id,
                        family.family_id,
                        format!("Rotated to generation {}", next_gen),
                        now_s,
                    ],
                )?;
                tx.commit()?;

                family.rotation_count += 1;
                family.last_rotated_at = Some(now);
                family.last_used_at = Some(now);
                family.access_expires_at = Some(access_exp);
                family.refresh_expires_at = Some(refresh_exp);
                RotateRefreshOutcome::Rotated(family)
            }
        };

        match &outcome {
            RotateRefreshOutcome::ReuseDetected { family } => {
                let _ = self.append_event(
                    "infra.lease.reuse_detected",
                    Some(family.infra_id.clone()),
                    None,
                    serde_json::json!({
                        "infra_id": family.infra_id,
                        "family_id": family.family_id,
                        "label": family.label,
                        "reason": family.revoked_reason,
                    }),
                );
            }
            RotateRefreshOutcome::Rotated(family) => {
                let _ = self.append_event(
                    "infra.lease.rotated",
                    Some(family.infra_id.clone()),
                    None,
                    serde_json::json!({
                        "infra_id": family.infra_id,
                        "family_id": family.family_id,
                        "rotation_count": family.rotation_count,
                    }),
                );
            }
            _ => {}
        }

        Ok(outcome)
    }

    /// 1-click revocation of a single token family or ALL active families for an infra.
    pub fn revoke_infra_leases(
        &self,
        infra_id: &str,
        family_id: Option<&str>,
        reason: &str,
    ) -> StoreResult<(usize, Vec<InfraTokenFamilyInfo>)> {
        let now = Utc::now();
        let now_s = now.to_rfc3339();
        let revoked_ids: Vec<String> = {
            let mut conn = self.lock()?;
            let tx = conn.transaction()?;
            let target_ids: Vec<String> = if let Some(fid) = family_id {
                let mut stmt = tx.prepare(
                    "SELECT family_id FROM infra_token_families
                     WHERE infra_id = ?1 AND family_id = ?2 AND status = 'active'",
                )?;
                let rows = stmt.query_map(params![infra_id, fid], |r| r.get::<_, String>(0))?;
                rows.collect::<Result<Vec<_>, _>>()?
            } else {
                let mut stmt = tx.prepare(
                    "SELECT family_id FROM infra_token_families
                     WHERE infra_id = ?1 AND status = 'active'",
                )?;
                let rows = stmt.query_map(params![infra_id], |r| r.get::<_, String>(0))?;
                rows.collect::<Result<Vec<_>, _>>()?
            };

            for fid in &target_ids {
                tx.execute(
                    "UPDATE infra_token_families
                     SET status = 'revoked',
                         current_access_hash = NULL,
                         current_refresh_hash = NULL,
                         revoked_at = ?1,
                         revoked_reason = ?2
                     WHERE family_id = ?3",
                    params![now_s, reason, fid],
                )?;
                let audit_id = format!("laud-{}", Uuid::now_v7().simple());
                tx.execute(
                    "INSERT INTO infra_lease_audit_log (id, infra_id, family_id, action, detail, secret_id, created_at)
                     VALUES (?1, ?2, ?3, 'revoked', ?4, NULL, ?5)",
                    params![audit_id, infra_id, fid, reason, now_s],
                )?;
            }
            tx.commit()?;
            target_ids
        };

        if !revoked_ids.is_empty() {
            let _ = self.append_event(
                "infra.lease.revoked",
                Some(infra_id.to_string()),
                None,
                serde_json::json!({
                    "infra_id": infra_id,
                    "revoked_family_ids": revoked_ids,
                    "reason": reason,
                }),
            );
        }

        let families = self.list_infra_token_families(Some(infra_id))?;
        Ok((revoked_ids.len(), families))
    }

    pub fn append_infra_lease_audit(
        &self,
        infra_id: &str,
        family_id: &str,
        action: InfraLeaseAuditAction,
        detail: &str,
        secret_id: Option<&str>,
    ) -> StoreResult<InfraLeaseAuditEvent> {
        let now = Utc::now();
        let id = format!("laud-{}", Uuid::now_v7().simple());
        let action_s = match action {
            InfraLeaseAuditAction::Issued => "issued",
            InfraLeaseAuditAction::Rotated => "rotated",
            InfraLeaseAuditAction::ReuseDetected => "reuse_detected",
            InfraLeaseAuditAction::Revoked => "revoked",
            InfraLeaseAuditAction::SecretResolved => "secret_resolved",
            InfraLeaseAuditAction::Denied => "denied",
        };
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO infra_lease_audit_log (id, infra_id, family_id, action, detail, secret_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![id, infra_id, family_id, action_s, detail, secret_id, now.to_rfc3339()],
        )?;
        Ok(InfraLeaseAuditEvent {
            id,
            infra_id: infra_id.to_string(),
            family_id: family_id.to_string(),
            action,
            detail: detail.to_string(),
            secret_id: secret_id.map(String::from),
            created_at: now,
        })
    }

    pub fn list_infra_lease_audit(
        &self,
        infra_id: Option<&str>,
        limit: usize,
    ) -> StoreResult<Vec<InfraLeaseAuditEvent>> {
        let limit = limit.clamp(1, 500) as i64;
        let conn = self.read_lock()?;
        let mut out = Vec::new();
        if let Some(iid) = infra_id {
            let mut stmt = conn.prepare(
                "SELECT id, infra_id, family_id, action, detail, secret_id, created_at
                 FROM infra_lease_audit_log
                 WHERE infra_id = ?1
                 ORDER BY created_at DESC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![iid, limit], row_to_infra_lease_audit)?;
            for r in rows {
                out.push(r?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, infra_id, family_id, action, detail, secret_id, created_at
                 FROM infra_lease_audit_log
                 ORDER BY created_at DESC
                 LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit], row_to_infra_lease_audit)?;
            for r in rows {
                out.push(r?);
            }
        }
        Ok(out)
    }
}

/// Result of attempting to rotate a single-use per-infra refresh token.
#[derive(Debug, Clone)]
pub enum RotateRefreshOutcome {
    Rotated(InfraTokenFamilyInfo),
    ReuseDetected { family: InfraTokenFamilyInfo },
    Revoked { family: InfraTokenFamilyInfo },
    Expired { family_id: String, infra_id: String },
    Unknown,
}

fn row_to_infra_family(row: &rusqlite::Row<'_>) -> rusqlite::Result<InfraTokenFamilyInfo> {
    let status_s: String = row.get(3)?;
    let status = match status_s.as_str() {
        "active" => InfraLeaseStatus::Active,
        "compromised_reuse_detected" => InfraLeaseStatus::CompromisedReuseDetected,
        _ => InfraLeaseStatus::Revoked,
    };
    let projects_s: String = row.get(4)?;
    let secrets_s: String = row.get(5)?;
    let scopes_s: String = row.get(6)?;
    let access_ttl: i64 = row.get(7)?;
    let refresh_ttl: i64 = row.get(8)?;
    let rotation_count: i64 = row.get(9)?;
    let created_s: String = row.get(10)?;
    let last_rotated_s: Option<String> = row.get(11)?;
    let last_used_s: Option<String> = row.get(12)?;
    let access_exp_s: Option<String> = row.get(13)?;
    let refresh_exp_s: Option<String> = row.get(14)?;
    let revoked_s: Option<String> = row.get(15)?;
    let revoked_reason: Option<String> = row.get(16)?;
    Ok(InfraTokenFamilyInfo {
        family_id: row.get(0)?,
        infra_id: row.get(1)?,
        label: row.get(2)?,
        status,
        allowed_project_ids: serde_json::from_str(&projects_s).unwrap_or_default(),
        allowed_secret_ids: serde_json::from_str(&secrets_s).unwrap_or_default(),
        allowed_scopes: serde_json::from_str(&scopes_s).unwrap_or_default(),
        access_ttl_secs: access_ttl.max(0) as u64,
        refresh_ttl_secs: refresh_ttl.max(0) as u64,
        rotation_count: rotation_count.max(0) as u64,
        created_at: parse_dt(&created_s),
        last_rotated_at: last_rotated_s.as_deref().map(parse_dt),
        last_used_at: last_used_s.as_deref().map(parse_dt),
        access_expires_at: access_exp_s.as_deref().map(parse_dt),
        refresh_expires_at: refresh_exp_s.as_deref().map(parse_dt),
        revoked_at: revoked_s.as_deref().map(parse_dt),
        revoked_reason,
    })
}

fn row_to_infra_lease_audit(row: &rusqlite::Row<'_>) -> rusqlite::Result<InfraLeaseAuditEvent> {
    let action_s: String = row.get(3)?;
    let action = match action_s.as_str() {
        "issued" => InfraLeaseAuditAction::Issued,
        "rotated" => InfraLeaseAuditAction::Rotated,
        "reuse_detected" => InfraLeaseAuditAction::ReuseDetected,
        "revoked" => InfraLeaseAuditAction::Revoked,
        "secret_resolved" => InfraLeaseAuditAction::SecretResolved,
        _ => InfraLeaseAuditAction::Denied,
    };
    let created_s: String = row.get(6)?;
    Ok(InfraLeaseAuditEvent {
        id: row.get(0)?,
        infra_id: row.get(1)?,
        family_id: row.get(2)?,
        action,
        detail: row.get(4)?,
        secret_id: row.get(5)?,
        created_at: parse_dt(&created_s),
    })
}

fn escape_like_prefix(prefix: &str) -> String {
    let mut escaped = String::with_capacity(prefix.len() + 1);
    for ch in prefix.chars() {
        match ch {
            '\\' | '%' | '_' => {
                escaped.push('\\');
                escaped.push(ch);
            }
            _ => escaped.push(ch),
        }
    }
    escaped.push('%');
    escaped
}

fn parse_dt(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
}

fn row_to_entity(row: &rusqlite::Row<'_>) -> rusqlite::Result<Entity> {
    let kind_s: String = row.get(1)?;
    let status_s: String = row.get(3)?;
    let labels_s: String = row.get(5)?;
    let attrs_s: String = row.get(6)?;
    let caps_s: String = row.get(7)?;
    let created_s: String = row.get(8)?;
    let updated_s: String = row.get(9)?;
    Ok(Entity {
        id: row.get(0)?,
        kind: EntityKind::from_str_lossy(&kind_s),
        name: row.get(2)?,
        status: serde_json::from_str(&status_s).unwrap_or_default(),
        parent_id: row.get(4)?,
        labels: serde_json::from_str(&labels_s).unwrap_or_default(),
        attributes: serde_json::from_str(&attrs_s).unwrap_or(Value::Null),
        granted_capabilities: serde_json::from_str(&caps_s).unwrap_or_default(),
        created_at: parse_dt(&created_s),
        updated_at: parse_dt(&updated_s),
    })
}

fn row_to_project(row: &rusqlite::Row<'_>) -> rusqlite::Result<Project> {
    let status_s: String = row.get(4)?;
    let caps_s: String = row.get(7)?;
    let res_s: String = row.get(8)?;
    let meta_s: String = row.get(9)?;
    let created_s: String = row.get(10)?;
    let updated_s: String = row.get(11)?;
    let default_infra_id: Option<String> = row.get(12)?;
    let bindings_s: String = row.get(13)?;
    Ok(Project {
        id: row.get(0)?,
        name: row.get(1)?,
        description: row.get(2)?,
        category: row.get(3)?,
        status: serde_json::from_str(&status_s).unwrap_or_default(),
        workspace_seed: row.get(5)?,
        default_host_id: row.get(6)?,
        default_infra_id,
        infra_bindings: serde_json::from_str(&bindings_s).unwrap_or_default(),
        allowed_capabilities: serde_json::from_str(&caps_s).unwrap_or_default(),
        resources: serde_json::from_str(&res_s).unwrap_or_default(),
        metadata: serde_json::from_str(&meta_s).unwrap_or_default(),
        created_at: parse_dt(&created_s),
        updated_at: parse_dt(&updated_s),
    })
}

fn row_to_task(row: &rusqlite::Row<'_>) -> rusqlite::Result<TaskItem> {
    let status_s: String = row.get(4)?;
    let prio_s: String = row.get(5)?;
    let tags_s: String = row.get(7)?;
    let due_s: Option<String> = row.get(8)?;
    let created_s: String = row.get(9)?;
    let updated_s: String = row.get(10)?;
    Ok(TaskItem {
        id: row.get(0)?,
        project_id: row.get(1)?,
        title: row.get(2)?,
        description: row.get(3)?,
        status: serde_json::from_str(&status_s).unwrap_or_default(),
        priority: serde_json::from_str(&prio_s).unwrap_or_default(),
        assignee_entity_id: row.get(6)?,
        tags: serde_json::from_str(&tags_s).unwrap_or_default(),
        due_at: due_s.as_deref().map(parse_dt),
        created_at: parse_dt(&created_s),
        updated_at: parse_dt(&updated_s),
    })
}

// ============================================================================
// Transferable Agent Capsules & Long-Lived Subagent Pool Persistence
// ============================================================================

impl Store {
    pub fn save_agent_capsule(
        &self,
        manifest: &metrodeck_protocol::AgentCapsuleManifest,
        payload_blob: &[u8],
    ) -> StoreResult<()> {
        let now = Utc::now().to_rfc3339();
        let kind_s = serde_json::to_string(&manifest.kind)?;
        let runtime_s = serde_json::to_string(&manifest.session.runtime)?;
        let manifest_json = serde_json::to_string(manifest)?;
        let replication_json = serde_json::to_string(&manifest.replication)?;
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO agent_capsules (
                capsule_id, kind, pool_id, source_agent_id, project_id, label,
                runtime, security_profile, harness_version, adapter_id, adapter_version,
                payload_sha256, size_bytes, manifest_json, payload_blob, replication_json,
                created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
             ON CONFLICT(capsule_id) DO UPDATE SET
                kind = excluded.kind,
                pool_id = excluded.pool_id,
                source_agent_id = excluded.source_agent_id,
                project_id = excluded.project_id,
                label = excluded.label,
                runtime = excluded.runtime,
                security_profile = excluded.security_profile,
                harness_version = excluded.harness_version,
                adapter_id = excluded.adapter_id,
                adapter_version = excluded.adapter_version,
                payload_sha256 = excluded.payload_sha256,
                size_bytes = excluded.size_bytes,
                manifest_json = excluded.manifest_json,
                payload_blob = excluded.payload_blob,
                replication_json = excluded.replication_json,
                updated_at = excluded.updated_at",
            params![
                manifest.capsule_id,
                kind_s,
                manifest.pool_id,
                manifest.session.source_agent_id,
                manifest.session.project_id,
                manifest.label,
                runtime_s,
                manifest.session.security_profile.as_str(),
                manifest.harness.harness_version,
                manifest.harness.adapter_id,
                manifest.harness.adapter_version as i64,
                manifest.payload_sha256,
                payload_blob.len() as i64,
                manifest_json,
                payload_blob,
                replication_json,
                manifest.created_at.to_rfc3339(),
                now,
            ],
        )?;
        Ok(())
    }

    /// Insert a new agent capsule only if `capsule_id` does not already exist.
    /// Returns `Ok(true)` if inserted, `Ok(false)` if a capsule with the same ID already exists.
    pub fn insert_agent_capsule_if_absent(
        &self,
        manifest: &metrodeck_protocol::AgentCapsuleManifest,
        payload_blob: &[u8],
    ) -> StoreResult<bool> {
        let now = Utc::now().to_rfc3339();
        let kind_s = serde_json::to_string(&manifest.kind)?;
        let runtime_s = serde_json::to_string(&manifest.session.runtime)?;
        let manifest_json = serde_json::to_string(manifest)?;
        let replication_json = serde_json::to_string(&manifest.replication)?;
        let conn = self.lock()?;
        let affected = conn.execute(
            "INSERT OR IGNORE INTO agent_capsules (
                capsule_id, kind, pool_id, source_agent_id, project_id, label,
                runtime, security_profile, harness_version, adapter_id, adapter_version,
                payload_sha256, size_bytes, manifest_json, payload_blob, replication_json,
                created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
            params![
                manifest.capsule_id,
                kind_s,
                manifest.pool_id,
                manifest.session.source_agent_id,
                manifest.session.project_id,
                manifest.label,
                runtime_s,
                manifest.session.security_profile.as_str(),
                manifest.harness.harness_version,
                manifest.harness.adapter_id,
                manifest.harness.adapter_version as i64,
                manifest.payload_sha256,
                payload_blob.len() as i64,
                manifest_json,
                payload_blob,
                replication_json,
                manifest.created_at.to_rfc3339(),
                now,
            ],
        )?;
        Ok(affected > 0)
    }

    pub fn get_agent_capsule_manifest(
        &self,
        capsule_id: &str,
    ) -> StoreResult<metrodeck_protocol::AgentCapsuleManifest> {
        let conn = self.read_lock()?;
        let row: Option<(String, String)> = conn
            .query_row(
                "SELECT manifest_json, replication_json FROM agent_capsules WHERE capsule_id = ?1",
                params![capsule_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match row {
            Some((manifest_json, replication_json)) => {
                let mut manifest: metrodeck_protocol::AgentCapsuleManifest =
                    serde_json::from_str(&manifest_json)?;
                if let Ok(rep) = serde_json::from_str(&replication_json) {
                    manifest.replication = rep;
                }
                Ok(manifest)
            }
            None => Err(StoreError::NotFound(format!("agent capsule {capsule_id}"))),
        }
    }

    pub fn get_agent_capsule_with_blob(
        &self,
        capsule_id: &str,
    ) -> StoreResult<(metrodeck_protocol::AgentCapsuleManifest, Vec<u8>)> {
        let conn = self.read_lock()?;
        let row: Option<(String, String, Vec<u8>)> = conn
            .query_row(
                "SELECT manifest_json, replication_json, payload_blob FROM agent_capsules WHERE capsule_id = ?1",
                params![capsule_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        match row {
            Some((manifest_json, replication_json, blob)) => {
                let mut manifest: metrodeck_protocol::AgentCapsuleManifest =
                    serde_json::from_str(&manifest_json)?;
                if let Ok(rep) = serde_json::from_str(&replication_json) {
                    manifest.replication = rep;
                }
                Ok((manifest, blob))
            }
            None => Err(StoreError::NotFound(format!("agent capsule {capsule_id}"))),
        }
    }

    pub fn list_agent_capsules(
        &self,
        project_id: Option<&str>,
        source_agent_id: Option<&str>,
        pool_id: Option<&str>,
        limit: usize,
    ) -> StoreResult<Vec<metrodeck_protocol::AgentCapsuleSummary>> {
        let conn = self.read_lock()?;
        let capped = limit.clamp(1, 500) as i64;
        let mut stmt = conn.prepare(
            "SELECT manifest_json, replication_json
             FROM agent_capsules
             WHERE (?1 IS NULL OR project_id = ?1)
               AND (?2 IS NULL OR source_agent_id = ?2)
               AND (?3 IS NULL OR pool_id = ?3)
             ORDER BY created_at DESC
             LIMIT ?4",
        )?;
        let rows = stmt.query_map(params![project_id, source_agent_id, pool_id, capped], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (manifest_json, replication_json) = row?;
            if let Ok(mut m) =
                serde_json::from_str::<metrodeck_protocol::AgentCapsuleManifest>(&manifest_json)
            {
                if let Ok(rep) = serde_json::from_str(&replication_json) {
                    m.replication = rep;
                }
                out.push(metrodeck_protocol::AgentCapsuleSummary::from(&m));
            }
        }
        Ok(out)
    }

    pub fn update_agent_capsule_replication(
        &self,
        capsule_id: &str,
        replication: &metrodeck_protocol::CapsuleReplicationState,
    ) -> StoreResult<metrodeck_protocol::AgentCapsuleManifest> {
        let mut manifest = self.get_agent_capsule_manifest(capsule_id)?;
        manifest.replication = replication.clone();
        let manifest_json = serde_json::to_string(&manifest)?;
        let replication_json = serde_json::to_string(replication)?;
        let now = Utc::now().to_rfc3339();
        let conn = self.lock()?;
        conn.execute(
            "UPDATE agent_capsules
             SET manifest_json = ?2, replication_json = ?3, updated_at = ?4
             WHERE capsule_id = ?1",
            params![capsule_id, manifest_json, replication_json, now],
        )?;
        Ok(manifest)
    }

    pub fn delete_agent_capsule(&self, capsule_id: &str) -> StoreResult<bool> {
        let conn = self.lock()?;
        let affected = conn.execute(
            "DELETE FROM agent_capsules WHERE capsule_id = ?1",
            params![capsule_id],
        )?;
        Ok(affected > 0)
    }

    pub fn upsert_subagent_pool_member(
        &self,
        member: &metrodeck_protocol::SubagentPoolMember,
    ) -> StoreResult<()> {
        let runtime_s = serde_json::to_string(&member.runtime)?;
        let state_s = serde_json::to_string(&member.state)?;
        let payload_json = serde_json::to_string(member)?;
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO subagent_pool (
                pool_id, name, role, project_id, runtime, state,
                active_agent_id, latest_capsule_id, payload_json, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(pool_id) DO UPDATE SET
                name = excluded.name,
                role = excluded.role,
                project_id = excluded.project_id,
                runtime = excluded.runtime,
                state = excluded.state,
                active_agent_id = excluded.active_agent_id,
                latest_capsule_id = excluded.latest_capsule_id,
                payload_json = excluded.payload_json,
                updated_at = excluded.updated_at",
            params![
                member.pool_id,
                member.name,
                member.role,
                member.project_id,
                runtime_s,
                state_s,
                member.active_agent_id,
                member.latest_capsule_id,
                payload_json,
                member.created_at.to_rfc3339(),
                member.updated_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn get_subagent_pool_member(
        &self,
        pool_id: &str,
    ) -> StoreResult<metrodeck_protocol::SubagentPoolMember> {
        let conn = self.read_lock()?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM subagent_pool WHERE pool_id = ?1",
                params![pool_id],
                |r| r.get(0),
            )
            .optional()?;
        match raw {
            Some(s) => Ok(serde_json::from_str(&s)?),
            None => Err(StoreError::NotFound(format!("subagent pool member {pool_id}"))),
        }
    }

    pub fn find_subagent_pool_member_by_active_agent(
        &self,
        agent_id: &str,
    ) -> StoreResult<Option<metrodeck_protocol::SubagentPoolMember>> {
        let conn = self.read_lock()?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM subagent_pool WHERE active_agent_id = ?1 LIMIT 1",
                params![agent_id],
                |r| r.get(0),
            )
            .optional()?;
        match raw {
            Some(s) => Ok(Some(serde_json::from_str(&s)?)),
            None => Ok(None),
        }
    }

    pub fn list_subagent_pool_members(
        &self,
        project_id: Option<&str>,
    ) -> StoreResult<Vec<metrodeck_protocol::SubagentPoolMember>> {
        let conn = self.read_lock()?;
        let mut stmt = conn.prepare(
            "SELECT payload_json FROM subagent_pool
             WHERE (?1 IS NULL OR project_id = ?1 OR project_id IS NULL)
             ORDER BY updated_at DESC",
        )?;
        let rows = stmt.query_map(params![project_id], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            if let Ok(m) = serde_json::from_str::<metrodeck_protocol::SubagentPoolMember>(&row?) {
                out.push(m);
            }
        }
        Ok(out)
    }

    pub fn delete_subagent_pool_member(&self, pool_id: &str) -> StoreResult<bool> {
        let conn = self.lock()?;
        let affected = conn.execute(
            "DELETE FROM subagent_pool WHERE pool_id = ?1",
            params![pool_id],
        )?;
        Ok(affected > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrodeck_protocol::{InfraKind, UpsTelemetry};

    #[test]
    fn monotonic_events_and_idempotency() {
        let store = Store::open_in_memory().unwrap();
        let e1 = store
            .append_event("test.one", None, None, serde_json::json!({"a": 1}))
            .unwrap();
        let e2 = store
            .append_event("test.two", None, None, serde_json::json!({"a": 2}))
            .unwrap();
        assert_eq!(e1.seq, 1);
        assert_eq!(e2.seq, 2);

        let (missed, latest, has_more) = store.list_events_after(1, 50).unwrap();
        assert_eq!(latest, 2);
        assert!(!has_more);
        assert_eq!(missed.len(), 1);
        assert_eq!(missed[0].event_type, "test.two");

        let ack = CommandAck {
            command_id: "cmd-subway-1".into(),
            ok: true,
            deduplicated: false,
            result: Some(serde_json::json!({"created": true})),
            error: None,
            event_seq: Some(2),
            processed_at: Utc::now(),
        };
        store.record_idempotent_ack("android-1", &ack).unwrap();
        let cached = store.get_idempotent_ack("cmd-subway-1").unwrap().unwrap();
        assert!(cached.deduplicated);
        assert_eq!(cached.event_seq, Some(2));
    }

    #[test]
    fn ups_low_battery_triggers_critical_alert() {
        let store = Store::open_in_memory().unwrap();
        let (snap, _seq) = store
            .ingest_infra(InfraTelemetryIngest {
                node_id: "ups-rack-1".into(),
                name: "APC Smart-UPS 1500".into(),
                kind: InfraKind::Ups,
                health: None,
                compute: None,
                ups: Some(UpsTelemetry {
                    status: "OB LB".into(),
                    battery_charge_pct: Some(18.0),
                    battery_runtime_sec: Some(240),
                    load_pct: Some(42.0),
                    input_voltage: Some(0.0),
                    output_watts: Some(380.0),
                }),
                labels: Default::default(),
                extra: Value::Null,
            })
            .unwrap();
        assert_eq!(snap.health, HealthState::Critical);
        assert!(snap.alerts.len() >= 2);
    }

    #[test]
    fn sqlite_migrations_upgrade_legacy_v0_db_with_backup_and_reject_future_schema() {
        let tmp = std::env::temp_dir().join(format!("mdt-mig-test-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("legacy.db");

        // 1. Seed a legacy unversioned (user_version=0) DB missing new project columns & schema_migrations
        {
            let raw_conn = Connection::open(&db_path).unwrap();
            raw_conn
                .execute_batch(
                    "CREATE TABLE projects (
                        id TEXT PRIMARY KEY,
                        name TEXT NOT NULL,
                        description TEXT NOT NULL,
                        category TEXT NOT NULL,
                        status TEXT NOT NULL,
                        workspace_seed TEXT,
                        default_host_id TEXT,
                        allowed_capabilities_json TEXT NOT NULL,
                        metadata_json TEXT NOT NULL,
                        created_at TEXT NOT NULL,
                        updated_at TEXT NOT NULL
                    );
                    CREATE TABLE extensions (
                        id TEXT PRIMARY KEY,
                        payload_json TEXT NOT NULL,
                        updated_at TEXT NOT NULL
                    );",
                )
                .unwrap();
            let now = Utc::now().to_rfc3339();
            raw_conn
                .execute(
                    "INSERT INTO projects (id, name, description, category, status, allowed_capabilities_json, metadata_json, created_at, updated_at)
                     VALUES ('prj_legacy', 'Legacy Project', 'Before migrations', 'app', 'active', '[]', '{}', ?1, ?1)",
                    params![now],
                )
                .unwrap();
            raw_conn
                .execute(
                    "INSERT INTO extensions (id, payload_json, updated_at)
                     VALUES ('core.stt', ?1, ?2)",
                    params![
                        r#"{"id":"core.stt","name":"Voice","version":"1.0.0","config_values":{"backend":"mock"}}"#,
                        now
                    ],
                )
                .unwrap();
        }

        // 2. Opening with Store::open auto-backs up and upgrades cleanly to CURRENT_SCHEMA_VERSION
        let store = Store::open(&db_path).expect("open & migrate legacy v0 db");
        let info = store.schema_info().unwrap();
        assert_eq!(info.schema_version, migrations::CURRENT_SCHEMA_VERSION);
        assert_eq!(
            info.applied_migrations.len(),
            migrations::CURRENT_SCHEMA_VERSION as usize
        );

        // Pre-migration backup file was created automatically!
        let has_backup = std::fs::read_dir(&tmp)
            .unwrap()
            .flatten()
            .any(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                n.starts_with("legacy.db.pre-v") && n.ends_with(".bak")
            });
        assert!(has_backup, "expected automatic pre-migration .bak file");

        // Legacy project row survived intact with newly added default columns!
        let proj = store.get_project("prj_legacy").unwrap();
        assert_eq!(proj.name, "Legacy Project");

        // Legacy core.stt backend="mock" was normalized to "whisper_cli" and compatibility added!
        let stt = store.get_extension("core.stt").unwrap();
        assert_eq!(
            stt.config_values.get("backend").and_then(|v| v.as_str()),
            Some("whisper_cli")
        );
        drop(store);

        // 3. Future schema version (user_version=999) MUST be rejected to prevent downgrade corruption
        {
            let raw_conn = Connection::open(&db_path).unwrap();
            raw_conn.execute_batch("PRAGMA user_version = 999;").unwrap();
        }
        let err = match Store::open(&db_path) {
            Ok(_) => panic!("expected future schema DB to fail"),
            Err(e) => e,
        };
        match err {
            StoreError::UnsupportedSchemaVersion { found, max_supported } => {
                assert_eq!(found, 999);
                assert_eq!(max_supported, migrations::CURRENT_SCHEMA_VERSION);
            }
            other => panic!("unexpected error: {other}"),
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parse_dt_fails_closed_on_corrupt_timestamp() {
        let corrupt = parse_dt("not-a-valid-rfc3339-timestamp");
        assert_eq!(corrupt, DateTime::<Utc>::UNIX_EPOCH);
        assert!(corrupt < Utc::now(), "corrupt timestamps must never appear unexpired");
    }

    #[test]
    fn delete_permission_rules_with_prefix_escapes_like_wildcards() {
        use metrodeck_protocol::PolicyEffect;

        let store = Store::open_in_memory().unwrap();
        for id in ["ext_a_1", "extXaX1", "ext%a_1"] {
            store
                .upsert_permission_rule(PermissionRule {
                    id: id.into(),
                    subject: "*".into(),
                    capability: "test.cap".into(),
                    effect: PolicyEffect::Allow,
                    expires_at: None,
                    reason: "test".into(),
                })
                .unwrap();
        }

        let deleted = store.delete_permission_rules_with_prefix("ext_a_").unwrap();
        assert_eq!(deleted, 1);

        let remaining: Vec<String> = store
            .list_permission_rules()
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert!(remaining.contains(&"extXaX1".to_string()));
        assert!(remaining.contains(&"ext%a_1".to_string()));
        assert!(!remaining.contains(&"ext_a_1".to_string()));
    }

    #[cfg(unix)]
    #[test]
    fn store_open_creates_and_reopens_sqlite_db_with_0600_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = std::env::temp_dir().join(format!("mdt-perm-test-{}", Uuid::now_v7().simple()));
        let db_path = tmp.join("secure.db");
        {
            let _store = Store::open(&db_path).unwrap();
            let mode = std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "newly created SQLite DB must be 0600");
        }
        // Loosen permissions and verify reopening tightens them back to 0600 unconditionally
        std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let _reopened = Store::open(&db_path).unwrap();
        let mode_after = std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode_after, 0o600, "reopened SQLite DB must be tightened to 0600");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn claim_approval_decision_cas_prevents_double_claim() {
        use metrodeck_protocol::ApprovalKind;

        let store = Store::open_in_memory().unwrap();
        let now = Utc::now();
        let item = ApprovalItem {
            id: "apr_cas_1".into(),
            kind: ApprovalKind::ToolActionReview,
            title: "Test CAS".into(),
            summary: "Test".into(),
            status: ApprovalStatus::Pending,
            requester_entity_id: None,
            project_id: None,
            target: Some("invoice.send".into()),
            preview: serde_json::json!({}),
            on_approve_action: None,
            decision_note: None,
            decided_by: None,
            execution_result: None,
            created_at: now,
            updated_at: now,
            expires_at: None,
        };
        store.create_approval(item.clone()).unwrap();

        let mut approved = item.clone();
        approved.status = ApprovalStatus::Approved;
        approved.decided_by = Some("op-1".into());
        assert!(store.claim_approval_decision(&approved).unwrap().is_some());

        // Second concurrent claim must lose CAS and return Ok(None)
        let mut second = item;
        second.status = ApprovalStatus::Approved;
        second.decided_by = Some("op-2".into());
        assert!(store.claim_approval_decision(&second).unwrap().is_none());

        // Single-shot execution claim transitions Approved -> Fulfilled atomically
        let claimed = store.claim_approved_item_execution("apr_cas_1").unwrap();
        assert!(claimed.is_some());
        assert_eq!(claimed.unwrap().status, ApprovalStatus::Fulfilled);
        // Replay fails atomically
        assert!(store.claim_approved_item_execution("apr_cas_1").unwrap().is_none());
    }

    #[test]
    fn upsert_entity_prevents_role_and_kind_self_escalation_on_update() {
        let store = Store::open_in_memory().unwrap();
        let mut labels = std::collections::BTreeMap::new();
        labels.insert("role".into(), "worker".into());
        // Privileged creation sets the canonical initial role
        let (created, _) = store
            .upsert_entity_privileged(UpsertEntityRequest {
                id: Some("ent-1".into()),
                kind: EntityKind::Agent,
                name: "Agent One".into(),
                status: EntityStatus::Active,
                parent_id: None,
                labels,
                attributes: serde_json::json!({ "role": "worker", "note": "v1" }),
            })
            .unwrap();
        assert_eq!(created.kind, EntityKind::Agent);
        assert_eq!(created.labels.get("role").map(String::as_str), Some("worker"));

        // Attempted update trying to escalate kind & role must preserve original kind & role
        let mut esc_labels = std::collections::BTreeMap::new();
        esc_labels.insert("role".into(), "admin".into());
        esc_labels.insert("team".into(), "ops".into());
        let (updated, _) = store
            .upsert_entity(UpsertEntityRequest {
                id: Some("ent-1".into()),
                kind: EntityKind::Device,
                name: "Agent One Renamed".into(),
                status: EntityStatus::Working,
                parent_id: None,
                labels: esc_labels,
                attributes: serde_json::json!({ "role": "admin", "note": "v2" }),
            })
            .unwrap();
        assert_eq!(updated.kind, EntityKind::Agent);
        assert_eq!(updated.labels.get("role").map(String::as_str), Some("worker"));
        assert_eq!(updated.labels.get("team").map(String::as_str), Some("ops"));
        assert_eq!(updated.attributes["role"], "worker");
        assert_eq!(updated.attributes["note"], "v2");

        // CRT-R4-H1: Non-object attributes (`null`, `[]`, string) must NOT wipe persisted `attributes["role"]`
        for non_obj in [
            serde_json::Value::Null,
            serde_json::json!(["x"]),
            serde_json::json!("not-an-object"),
        ] {
            let (preserved, _) = store
                .upsert_entity(UpsertEntityRequest {
                    id: Some("ent-1".into()),
                    kind: EntityKind::Agent,
                    name: "Agent One".into(),
                    status: EntityStatus::Active,
                    parent_id: None,
                    labels: Default::default(),
                    attributes: non_obj,
                })
                .unwrap();
            assert_eq!(
                preserved.attributes.get("role").and_then(|v| v.as_str()),
                Some("worker"),
                "non-object attributes update must preserve persisted attributes.role"
            );
            assert_eq!(preserved.labels.get("role").map(String::as_str), Some("worker"));
        }
    }

    #[test]
    fn unprivileged_entity_creation_and_project_mirror_strip_role_fields() {
        use metrodeck_protocol::ProjectStatus;

        let store = Store::open_in_memory().unwrap();

        // 1. Unprivileged creation strips labels["role"] and attributes["role"] (case-insensitively)
        let mut labels = std::collections::BTreeMap::new();
        labels.insert("role".into(), "admin".into());
        labels.insert("ROLE".into(), "superadmin".into());
        labels.insert("team".into(), "dev".into());
        let (ent, _) = store
            .upsert_entity(UpsertEntityRequest {
                id: Some("ent-unpriv-new".into()),
                kind: EntityKind::Agent,
                name: "Sneaky Agent".into(),
                status: EntityStatus::Active,
                parent_id: None,
                labels,
                attributes: serde_json::json!({ "role": "admin", "Role": "root", "ok": true }),
            })
            .unwrap();
        assert!(!ent.labels.keys().any(|k| k.eq_ignore_ascii_case("role")));
        assert_eq!(ent.labels.get("team").map(String::as_str), Some("dev"));
        assert!(ent
            .attributes
            .as_object()
            .unwrap()
            .keys()
            .all(|k| !k.eq_ignore_ascii_case("role")));
        assert_eq!(ent.attributes["ok"], true);

        // 2. create_project & update_project strip case-insensitive "role" when mirroring into entities.labels
        let now = Utc::now();
        let mut metadata = std::collections::BTreeMap::new();
        metadata.insert("role".into(), "admin".into());
        metadata.insert("RoLe".into(), "owner".into());
        metadata.insert("env".into(), "prod".into());
        let mut proj = Project {
            id: "prj-role-test".into(),
            name: "Role Test".into(),
            description: String::new(),
            category: "app".into(),
            status: ProjectStatus::Active,
            workspace_seed: None,
            default_host_id: None,
            default_infra_id: None,
            infra_bindings: Vec::new(),
            allowed_capabilities: Vec::new(),
            resources: Vec::new(),
            metadata: metadata.clone(),
            created_at: now,
            updated_at: now,
        };
        store.create_project(proj.clone()).unwrap();
        let mirrored_create = store.get_entity("prj-role-test").unwrap();
        assert!(!mirrored_create.labels.keys().any(|k| k.eq_ignore_ascii_case("role")));
        assert_eq!(mirrored_create.labels.get("env").map(String::as_str), Some("prod"));

        proj.metadata.insert("ROLE".into(), "superadmin".into());
        proj.name = "Role Test Updated".into();
        store.update_project(proj).unwrap();
        let mirrored_update = store.get_entity("prj-role-test").unwrap();
        assert!(!mirrored_update.labels.keys().any(|k| k.eq_ignore_ascii_case("role")));
        assert_eq!(mirrored_update.labels.get("env").map(String::as_str), Some("prod"));
    }

    #[test]
    fn infra_token_ttl_clamps_extreme_values_and_sanitizes_non_finite_cost() {
        let store = Store::open_in_memory().unwrap();

        // Extreme u64::MAX / 0 TTLs must clamp safely without wrapping or panicking
        let fam = store
            .create_infra_token_family(
                "infra-1",
                "extreme-ttl",
                "acc_hash_1",
                "ref_hash_1",
                &[],
                &[],
                &[],
                u64::MAX,
                0,
            )
            .unwrap();
        assert_eq!(fam.access_ttl_secs, 86_400);
        assert_eq!(fam.refresh_ttl_secs, 300);
        assert!(fam.access_expires_at.unwrap() > fam.created_at);
        assert!(fam.refresh_expires_at.unwrap() > fam.created_at);

        let rot = store
            .rotate_infra_refresh_token("ref_hash_1", "acc_hash_2", "ref_hash_2")
            .unwrap();
        match rot {
            RotateRefreshOutcome::Rotated(updated) => {
                assert!(updated.access_expires_at.unwrap() > fam.created_at);
                assert!(updated.refresh_expires_at.unwrap() > fam.created_at);
            }
            other => panic!("expected Rotated, got {other:?}"),
        }

        // Non-finite cost_usd is sanitized to 0.0
        for bad_cost in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -5.0] {
            let (rec, _) = store
                .insert_usage_record(UsageRecord {
                    id: format!("usg_{}", Uuid::now_v7().simple()),
                    integration_id: "int_test".into(),
                    provider: AiProviderKind::Anthropic,
                    billing_mode: BillingMode::ApiKey,
                    agent_id: None,
                    project_id: None,
                    model: None,
                    input_tokens: 10,
                    output_tokens: 5,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    cost_usd: bad_cost,
                    source: "test".into(),
                    created_at: Utc::now(),
                })
                .unwrap();
            assert_eq!(rec.cost_usd, 0.0);
        }
    }

    #[cfg(unix)]
    #[test]
    fn store_open_rejects_symlink_db_path() {
        use std::os::unix::fs::symlink;
        let tmp = std::env::temp_dir().join(format!("mdt-sym-test-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&tmp).unwrap();
        let real_db = tmp.join("real.db");
        let link_db = tmp.join("link.db");
        std::fs::write(&real_db, b"").unwrap();
        symlink(&real_db, &link_db).unwrap();
        assert!(matches!(Store::open(&link_db), Err(StoreError::InvalidPath(_))));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn crt_r5_h1_unprivileged_upsert_blocks_reparenting_and_project_forgery() {
        use metrodeck_protocol::ProjectStatus;

        let store = Store::open_in_memory().unwrap();
        let now = Utc::now();

        for pid in ["proj-locked", "proj-trusted"] {
            store
                .create_project(Project {
                    id: pid.into(),
                    name: pid.into(),
                    description: String::new(),
                    category: "app".into(),
                    status: ProjectStatus::Active,
                    workspace_seed: None,
                    default_host_id: None,
                    default_infra_id: None,
                    infra_bindings: Vec::new(),
                    allowed_capabilities: Vec::new(),
                    resources: Vec::new(),
                    metadata: Default::default(),
                    created_at: now,
                    updated_at: now,
                })
                .unwrap();
        }

        // 1. Unprivileged creation of EntityKind::Project must be rejected
        let forged_proj = store.upsert_entity(UpsertEntityRequest {
            id: Some("proj-forged".into()),
            kind: EntityKind::Project,
            name: "Forged Project".into(),
            status: EntityStatus::Active,
            parent_id: None,
            labels: Default::default(),
            attributes: serde_json::json!({}),
        });
        assert!(matches!(forged_proj, Err(StoreError::Forbidden(_))));
        assert!(store.get_entity("proj-forged").is_err());

        // 2. Unprivileged creation with parent_id pointing to an existing project strips parent_id
        let (created, _) = store
            .upsert_entity(UpsertEntityRequest {
                id: Some("agent-sneaky".into()),
                kind: EntityKind::Agent,
                name: "Sneaky".into(),
                status: EntityStatus::Active,
                parent_id: Some("proj-trusted".into()),
                labels: Default::default(),
                attributes: serde_json::json!({}),
            })
            .unwrap();
        assert_eq!(created.parent_id, None);

        // 3. Privileged creation CAN bind parent_id to a project, and subsequent unprivileged
        //    update MUST preserve prev.parent_id (cannot re-parent to proj-trusted or None)
        let (bound, _) = store
            .upsert_entity_privileged(UpsertEntityRequest {
                id: Some("agent-bound".into()),
                kind: EntityKind::Agent,
                name: "Bound".into(),
                status: EntityStatus::Active,
                parent_id: Some("proj-locked".into()),
                labels: Default::default(),
                attributes: serde_json::json!({}),
            })
            .unwrap();
        assert_eq!(bound.parent_id.as_deref(), Some("proj-locked"));

        let (reparent_attempt, _) = store
            .upsert_entity(UpsertEntityRequest {
                id: Some("agent-bound".into()),
                kind: EntityKind::Agent,
                name: "Bound Renamed".into(),
                status: EntityStatus::Working,
                parent_id: Some("proj-trusted".into()),
                labels: Default::default(),
                attributes: serde_json::json!({}),
            })
            .unwrap();
        assert_eq!(reparent_attempt.parent_id.as_deref(), Some("proj-locked"));

        let (clear_parent_attempt, _) = store
            .upsert_entity(UpsertEntityRequest {
                id: Some("agent-bound".into()),
                kind: EntityKind::Agent,
                name: "Bound Cleared".into(),
                status: EntityStatus::Working,
                parent_id: None,
                labels: Default::default(),
                attributes: serde_json::json!({}),
            })
            .unwrap();
        assert_eq!(clear_parent_attempt.parent_id.as_deref(), Some("proj-locked"));

        // 4. UI-R6-L2: Pre-creation parent_id race: unprivileged creation with a non-existent parent_id
        //    clears parent_id to None, while an existing non-Project entity parent is permitted.
        let (future_race, _) = store
            .upsert_entity(UpsertEntityRequest {
                id: Some("agent-precreate-race".into()),
                kind: EntityKind::Agent,
                name: "Precreate Race".into(),
                status: EntityStatus::Active,
                parent_id: Some("proj-not-created-yet".into()),
                labels: Default::default(),
                attributes: serde_json::json!({}),
            })
            .unwrap();
        assert_eq!(future_race.parent_id, None);

        let (valid_child, _) = store
            .upsert_entity(UpsertEntityRequest {
                id: Some("agent-valid-child".into()),
                kind: EntityKind::Agent,
                name: "Valid Child".into(),
                status: EntityStatus::Active,
                parent_id: Some("agent-bound".into()),
                labels: Default::default(),
                attributes: serde_json::json!({}),
            })
            .unwrap();
        assert_eq!(valid_child.parent_id.as_deref(), Some("agent-bound"));
    }

    #[test]
    fn crt_r5_m1_project_entity_mirror_lifecycle_and_conflict_protection() {
        use metrodeck_protocol::ProjectStatus;

        let store = Store::open_in_memory().unwrap();
        let now = Utc::now();

        // 1. Pre-existing non-Project entity with privileged role
        let mut agent_labels = std::collections::BTreeMap::new();
        agent_labels.insert("role".into(), "worker".into());
        store
            .upsert_entity_privileged(UpsertEntityRequest {
                id: Some("shared-id".into()),
                kind: EntityKind::Agent,
                name: "Existing Agent".into(),
                status: EntityStatus::Active,
                parent_id: None,
                labels: agent_labels,
                attributes: serde_json::json!({ "role": "worker" }),
            })
            .unwrap();

        // create_project with conflicting non-Project entity ID MUST be rejected
        let conflict = store.create_project(Project {
            id: "shared-id".into(),
            name: "Clobber Attempt".into(),
            description: String::new(),
            category: "app".into(),
            status: ProjectStatus::Active,
            workspace_seed: None,
            default_host_id: None,
            default_infra_id: None,
            infra_bindings: Vec::new(),
            allowed_capabilities: Vec::new(),
            resources: Vec::new(),
            metadata: Default::default(),
            created_at: now,
            updated_at: now,
        });
        assert!(matches!(conflict, Err(StoreError::Conflict(_))));
        assert!(store.get_project("shared-id").is_err());
        let intact = store.get_entity("shared-id").unwrap();
        assert_eq!(intact.kind, EntityKind::Agent);
        assert_eq!(intact.labels.get("role").map(String::as_str), Some("worker"));

        // 2. update_project preserves privileged role fields on mirrored Project entity
        let mut proj = Project {
            id: "proj-priv-role".into(),
            name: "Priv Role Project".into(),
            description: String::new(),
            category: "app".into(),
            status: ProjectStatus::Active,
            workspace_seed: None,
            default_host_id: None,
            default_infra_id: None,
            infra_bindings: Vec::new(),
            allowed_capabilities: Vec::new(),
            resources: Vec::new(),
            metadata: Default::default(),
            created_at: now,
            updated_at: now,
        };
        store.create_project(proj.clone()).unwrap();

        let mut priv_labels = std::collections::BTreeMap::new();
        priv_labels.insert("role".into(), "restricted-project".into());
        store
            .upsert_entity_privileged(UpsertEntityRequest {
                id: Some("proj-priv-role".into()),
                kind: EntityKind::Project,
                name: "Priv Role Project".into(),
                status: EntityStatus::Active,
                parent_id: None,
                labels: priv_labels,
                attributes: serde_json::json!({ "role": "restricted-attr" }),
            })
            .unwrap();

        proj.name = "Priv Role Project Updated".into();
        proj.metadata.insert("ROLE".into(), "admin".into());
        proj.metadata.insert("env".into(), "staging".into());
        store.update_project(proj).unwrap();

        let mirrored = store.get_entity("proj-priv-role").unwrap();
        assert_eq!(mirrored.kind, EntityKind::Project);
        assert_eq!(
            mirrored.labels.get("role").map(String::as_str),
            Some("restricted-project"),
            "update_project must preserve existing privileged label role"
        );
        assert_eq!(
            mirrored.attributes.get("role").and_then(|v| v.as_str()),
            Some("restricted-attr"),
            "update_project must preserve existing privileged attribute role"
        );
        assert_eq!(mirrored.labels.get("env").map(String::as_str), Some("staging"));

        // 3. delete_project also removes the mirrored EntityKind::Project row
        store.delete_project("proj-priv-role").unwrap();
        assert!(store.get_project("proj-priv-role").is_err());
        assert!(matches!(
            store.get_entity("proj-priv-role"),
            Err(StoreError::NotFound(_))
        ));
    }

    #[test]
    fn update_agent_session_status_preserves_concurrent_rename() {
        let store = Store::open_in_memory().unwrap();
        let now = Utc::now();
        let mut spec = AgentSessionSpec {
            entity_id: "agt-rename-race".into(),
            name: "old-name".into(),
            runtime: AgentRuntime::Claude,
            transport: Default::default(),
            role: "worker".into(),
            host_id: "local".into(),
            infra_id: None,
            environment_id: None,
            sandbox_id: "local".into(),
            lockai_session_id: None,
            conversation_id: None,
            project_id: None,
            integration_id: None,
            mcp_ids: Vec::new(),
            clawtree_session: Some("agt-rename-race".into()),
            worktree_mode: Default::default(),
            worktree_path: None,
            worktree_branch: None,
            shared_worktree_agent_id: None,
            execution_target: Default::default(),
            execution_distro: None,
            model: None,
            effort: None,
            yolo: false,
            permission_mode: None,
            active_goal: None,
            status: EntityStatus::Working,
            updated_at: now,
            created_at: Some(now),
        };
        store.upsert_agent_session(spec.clone()).unwrap();

        // User renames the session while a status transition is in flight.
        spec.name = "Renamed Session".into();
        spec.updated_at = Utc::now();
        store.upsert_agent_session(spec).unwrap();

        // Background status reconciler transitions status via atomic helper.
        let updated = store
            .update_agent_session_status("agt-rename-race", EntityStatus::Idle)
            .unwrap();
        assert_eq!(updated.status, EntityStatus::Idle);
        assert_eq!(updated.name, "Renamed Session");
        assert_eq!(
            store.get_agent_session("agt-rename-race").unwrap().name,
            "Renamed Session"
        );
    }

    #[test]
    fn agent_capsules_and_subagent_pool_roundtrip_and_replication_update() {
        let store = Store::open_in_memory().unwrap();
        let now = Utc::now();
        let manifest = metrodeck_protocol::AgentCapsuleManifest {
            capsule_id: "cap_store_test_1".into(),
            kind: metrodeck_protocol::AgentCapsuleKind::SubagentPool,
            pool_id: Some("pool-test".into()),
            label: "Store Capsule Test".into(),
            notes: Some("checkpoint".into()),
            handoff_notes: Some("ready for next task".into()),
            last_worked_on: Some("migrations.rs".into()),
            tags: vec!["sqlite".into()],
            created_at: now,
            harness: metrodeck_protocol::AgentCapsuleHarnessInfo {
                harness_name: "metrodeck".into(),
                harness_version: "0.3.14".into(),
                schema_version: metrodeck_protocol::AGENT_CAPSULE_SCHEMA_VERSION,
                adapter_id: "claude-v1".into(),
                adapter_version: 1,
                runtime: metrodeck_protocol::AgentRuntime::Claude,
                runtime_cli_version: Some("1.0.0".into()),
                source_os: "linux".into(),
                source_arch: "x86_64".into(),
                source_host_id: Some("homelab".into()),
            },
            session: metrodeck_protocol::AgentCapsuleSessionMeta {
                source_agent_id: Some("agt_1".into()),
                name: "DB Auditor".into(),
                role: "auditor".into(),
                runtime: metrodeck_protocol::AgentRuntime::Claude,
                transport: metrodeck_protocol::AgentTransport::Tmux,
                security_profile: metrodeck_protocol::AgentSecurityProfile::Spicy,
                yolo: true,
                permission_mode: Some("bypassPermissions".into()),
                model: None,
                effort: Some("high".into()),
                conversation_id: Some("11111111-1111-4111-8111-111111111111".into()),
                project_id: Some("prj_1".into()),
                source_cwd: Some("/workspace".into()),
                worktree_mode: metrodeck_protocol::WorktreeMode::Shared,
                worktree_branch: None,
                mcp_ids: vec![],
                integration_id: None,
                execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
                execution_distro: None,
            },
            files: vec![],
            payload_sha256: "abc123".into(),
            uncompressed_bytes: 12,
            compressed_bytes: 8,
            replication: metrodeck_protocol::CapsuleReplicationState::default(),
        };

        store.save_agent_capsule(&manifest, b"blobdata").unwrap();
        let (loaded, blob) = store.get_agent_capsule_with_blob("cap_store_test_1").unwrap();
        assert_eq!(loaded.label, "Store Capsule Test");
        assert_eq!(blob, b"blobdata");

        let listed = store
            .list_agent_capsules(Some("prj_1"), None, Some("pool-test"), 50)
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].security_profile, metrodeck_protocol::AgentSecurityProfile::Spicy);

        let updated = store
            .update_agent_capsule_replication(
                "cap_store_test_1",
                &metrodeck_protocol::CapsuleReplicationState {
                    backend: "google_drive".into(),
                    status: "replicated".into(),
                    remote_ref: Some("gdrive:file123".into()),
                    replicated_at: Some(Utc::now()),
                    last_error: None,
                },
            )
            .unwrap();
        assert_eq!(updated.replication.status, "replicated");
        assert_eq!(updated.replication.remote_ref.as_deref(), Some("gdrive:file123"));

        let member = metrodeck_protocol::SubagentPoolMember {
            pool_id: "pool-test".into(),
            name: "DB Auditor".into(),
            role: "auditor".into(),
            description: "Checks migrations".into(),
            capabilities: vec!["sqlite".into()],
            runtime: metrodeck_protocol::AgentRuntime::Claude,
            transport: metrodeck_protocol::AgentTransport::Tmux,
            security_profile: metrodeck_protocol::AgentSecurityProfile::Guarded,
            model: None,
            effort: None,
            project_id: Some("prj_1".into()),
            infra_id: Some("homelab".into()),
            integration_id: None,
            mcp_ids: vec![],
            residency_mode: metrodeck_protocol::SubagentResidencyMode::WarmTtl,
            warm_ttl_secs: 900,
            auto_clear_scratch: true,
            cold_resume_turn_threshold: 40,
            scratch_dir: Some("/tmp/scratch".into()),
            active_agent_id: Some("agt_1".into()),
            latest_capsule_id: Some("cap_store_test_1".into()),
            state: metrodeck_protocol::SubagentPoolState::WarmIdle,
            warm_cache_likely: true,
            last_worked_on: Some("v3 schema".into()),
            handoff_notes: Some("All indexes good".into()),
            learned_facts: vec!["WAL mode enabled".into()],
            dispatch_count: 2,
            estimated_turns_in_capsule: 6,
            last_active_at: Some(now),
            recent_dispatches: vec![],
            created_at: now,
            updated_at: now,
        };
        store.upsert_subagent_pool_member(&member).unwrap();
        let found = store.find_subagent_pool_member_by_active_agent("agt_1").unwrap();
        assert_eq!(found.as_ref().map(|m| m.pool_id.as_str()), Some("pool-test"));
        assert_eq!(store.list_subagent_pool_members(Some("prj_1")).unwrap().len(), 1);
        assert!(store.delete_subagent_pool_member("pool-test").unwrap());
        assert!(store.delete_agent_capsule("cap_store_test_1").unwrap());
    }

    #[test]
    fn wal_read_connection_never_blocks_behind_held_write_mutex_and_tracks_settings_version() {
        let dir = std::env::temp_dir().join(format!("mdt-store-wal-read-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("wal.db");
        let store = Store::open(&db_path).unwrap();

        let v0 = store.system_settings_version();
        store
            .set_system_setting("probe_key", &serde_json::json!({ "ok": true }))
            .unwrap();
        let v1 = store.system_settings_version();
        assert!(v1 > v0, "set_system_setting must advance system_settings_version");

        store
            .append_event("test.ping", Some("e1".into()), None, serde_json::json!({}))
            .unwrap();

        // Hold the primary write mutex on this thread and verify read_conn queries complete
        // concurrently without deadlocking or waiting on the write lock.
        let store_reader = store.clone();
        store
            .with_connection_lock_for_test(|| {
                let handle = std::thread::spawn(move || {
                    let setting: Option<serde_json::Value> =
                        store_reader.get_system_setting("probe_key").unwrap();
                    assert_eq!(setting.unwrap()["ok"], serde_json::json!(true));
                    let (evs, latest, _) = store_reader.list_events_after(0, 10).unwrap();
                    assert_eq!(evs.len(), 1);
                    assert!(latest >= 1);
                    let ent_evs = store_reader.list_events_for_entity("e1", 10).unwrap();
                    assert_eq!(ent_evs.len(), 1);
                });
                handle.join().expect("read_conn must not block on write mutex");
            })
            .unwrap();

        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_events_for_entity_by_types_survives_noisy_transcript_updates() {
        let store = Store::open_in_memory().unwrap();

        let prompted = store
            .append_event(
                "agent.prompted",
                Some("agt-noisy".into()),
                None,
                serde_json::json!({ "prompt": "ship it" }),
            )
            .unwrap();
        let retracted = store
            .append_event(
                "agent.prompt_retracted",
                Some("agt-noisy".into()),
                None,
                serde_json::json!({ "retracted_seq": prompted.seq }),
            )
            .unwrap();
        let other_entity = store
            .append_event(
                "agent.prompted",
                Some("agt-other".into()),
                None,
                serde_json::json!({ "prompt": "different agent" }),
            )
            .unwrap();

        for i in 0..650 {
            store
                .append_event(
                    "agent.transcript_updated",
                    Some("agt-noisy".into()),
                    None,
                    serde_json::json!({ "tick": i }),
                )
                .unwrap();
        }

        let status = store
            .append_event(
                "agent.status_changed",
                Some("agt-noisy".into()),
                None,
                serde_json::json!({ "status": "idle" }),
            )
            .unwrap();

        // Unfiltered query capped at 500 loses the early prompted/retracted events behind noise.
        let unfiltered = store.list_events_for_entity("agt-noisy", 500).unwrap();
        assert!(!unfiltered.iter().any(|e| e.seq == prompted.seq));

        // Filtered query retains all matching lifecycle events in strictly ascending seq order.
        let filtered = store
            .list_events_for_entity_by_types(
                "agt-noisy",
                &[
                    "agent.prompted",
                    "agent.prompt_retracted",
                    "agent.status_changed",
                ],
                500,
            )
            .unwrap();
        let seqs: Vec<i64> = filtered.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![prompted.seq, retracted.seq, status.seq]);
        assert!(!seqs.contains(&other_entity.seq));
        assert_eq!(filtered[0].event_type, "agent.prompted");
        assert_eq!(filtered[1].event_type, "agent.prompt_retracted");
        assert_eq!(filtered[2].event_type, "agent.status_changed");

        // Edge cases: empty filter list or zero limit return empty without error.
        assert!(store
            .list_events_for_entity_by_types("agt-noisy", &[], 100)
            .unwrap()
            .is_empty());
        assert!(store
            .list_events_for_entity_by_types("agt-noisy", &["agent.prompted"], 0)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn broadcast_ephemeral_event_skips_sqlite_and_prune_preserves_max_seq() {
        let store = Store::open_in_memory().unwrap();
        let mut rx = store.subscribe_events();

        let durable1 = store
            .append_event("agent.prompted", Some("a1".into()), None, serde_json::json!({ "p": 1 }))
            .unwrap();
        assert!(durable1.seq > 0);
        let _ = rx.try_recv().unwrap();

        // Broadcast ephemeral event: delivered live on event_tx with seq == 0, ZERO SQLite rows written.
        let eph = store.broadcast_ephemeral_event(
            "agent.transcript_updated",
            Some("a1".into()),
            None,
            serde_json::json!({ "streaming": true }),
        );
        assert_eq!(eph.seq, 0);
        let live = rx.try_recv().unwrap();
        assert_eq!(live.seq, 0);
        assert_eq!(live.event_type, "agent.transcript_updated");
        assert_eq!(store.latest_seq().unwrap(), durable1.seq);
        assert_eq!(store.list_events_for_entity("a1", 50).unwrap().len(), 1);

        // Seed legacy persisted ephemeral events + durable events, then prune in bounded batches.
        for i in 0..10 {
            store
                .append_event(
                    "agent.transcript_updated",
                    Some("a1".into()),
                    None,
                    serde_json::json!({ "legacy": i }),
                )
                .unwrap();
        }
        let newest = store
            .append_event("agent.status_changed", Some("a1".into()), None, serde_json::json!({ "s": "idle" }))
            .unwrap();

        let deleted = store
            .prune_events_batch(&["agent.transcript_updated"], 50_000, 100)
            .unwrap();
        assert_eq!(deleted, 10);

        // Newest durable event and MAX(seq) are strictly preserved.
        let remaining = store.list_events_for_entity("a1", 50).unwrap();
        assert_eq!(remaining.len(), 2);
        assert_eq!(remaining.last().unwrap().seq, newest.seq);
        assert_eq!(store.latest_seq().unwrap(), newest.seq);

        // Dashboard overview SQL COUNT(*) query matches live table counts.
        let (pending, active_agents, active_projects, open_tasks, tools) =
            store.dashboard_overview_counts().unwrap();
        assert_eq!((pending, active_agents, active_projects, open_tasks, tools), (0, 0, 0, 0, 0));
    }

    #[test]
    fn derive_infra_alerts_detects_disk_stall_db_latency_and_event_loop_lag() {
        use metrodeck_protocol::{ComputeTelemetry, DiskTelemetry};
        let store = Store::open_in_memory().unwrap();
        let snap = store
            .upsert_infra_snapshot_quiet(InfraTelemetryIngest {
                node_id: "homelab-1".into(),
                name: "homelab-box".into(),
                kind: InfraKind::HomelabHost,
                health: Some(HealthState::Healthy),
                compute: Some(ComputeTelemetry {
                    cpu_usage_pct: Some(25.0),
                    memory_used_mb: Some(8192),
                    memory_total_mb: Some(32768),
                    disk_used_gb: Some(65.0),
                    disk_total_gb: Some(107.0),
                    disks: vec![
                        DiskTelemetry {
                            mount_point: "/".into(),
                            device: Some("dm-0".into()),
                            fs_type: Some("ext4".into()),
                            used_gb: 65.0,
                            total_gb: 107.0,
                            read_mb_s: Some(0.5),
                            write_mb_s: Some(1.2),
                            io_util_pct: Some(2.0),
                            is_db_disk: true,
                        },
                        DiskTelemetry {
                            mount_point: "/storage3".into(),
                            device: Some("sda1".into()),
                            fs_type: Some("ext4".into()),
                            used_gb: 842.0,
                            total_gb: 916.0,
                            read_mb_s: Some(12.0),
                            write_mb_s: Some(44.0),
                            io_util_pct: Some(98.5),
                            is_db_disk: false,
                        },
                    ],
                    io_pressure_avg10_pct: Some(42.0),
                    db_latency_ms: Some(1350),
                    db_size_mb: Some(301.4),
                    event_loop_stall_ms: Some(6200),
                    ..Default::default()
                }),
                ups: None,
                labels: Default::default(),
                extra: serde_json::json!({}),
            })
            .unwrap();

        assert_eq!(snap.health, HealthState::Critical);
        assert!(snap.alerts.iter().any(|a| a.contains("disk stalling")));
        assert!(snap.alerts.iter().any(|a| a.contains("daemon stalled")));
        assert!(snap.alerts.iter().any(|a| a.contains("DB stalling")));
        assert!(snap.alerts.iter().any(|a| a.contains("/storage3") && a.contains("saturated")));
        assert!(snap.alerts.iter().any(|a| a.contains("/storage3") && a.contains("above 90%")));
    }
}
