//! Versioned, transactional SQLite schema migrations with `PRAGMA user_version`,
//! a durable `schema_migrations` ledger, automatic pre-migration backups, and
//! future-schema downgrade protection.

use std::path::Path;

use chrono::Utc;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use crate::{StoreError, StoreResult};

/// Current SQLite schema version supported by this binary.
pub const CURRENT_SCHEMA_VERSION: u32 = 3;

/// Single applied migration record stored in `schema_migrations`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppliedMigration {
    pub version: u32,
    pub name: String,
    pub applied_at: String,
    pub app_version: String,
}

/// Summary of the SQLite database's schema version and applied migration history.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoreSchemaInfo {
    pub schema_version: u32,
    pub latest_version: u32,
    pub applied_migrations: Vec<AppliedMigration>,
}

struct MigrationStep {
    version: u32,
    name: &'static str,
    run: fn(&Connection) -> StoreResult<()>,
}

const MIGRATIONS: &[MigrationStep] = &[
    MigrationStep {
        version: 1,
        name: "baseline_control_plane_tables",
        run: migrate_v1_baseline,
    },
    MigrationStep {
        version: 2,
        name: "schema_ledger_and_json_normalization",
        run: migrate_v2_normalize_payloads,
    },
    MigrationStep {
        version: 3,
        name: "agent_capsules_and_subagent_pool",
        run: migrate_v3_agent_capsules_and_subagent_pool,
    },
];

/// Read SQLite's built-in `PRAGMA user_version`.
pub fn current_user_version(conn: &Connection) -> StoreResult<u32> {
    let v: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    Ok(v.max(0) as u32)
}

/// Create a safety backup copy of an on-disk SQLite file before running pending schema migrations.
/// Keeps at most the 3 most recent `.pre-v*.bak` backups alongside the database file.
pub fn backup_db_before_migration(db_path: &Path, from_version: u32, to_version: u32) {
    let Ok(sym_meta) = std::fs::symlink_metadata(db_path) else {
        return;
    };
    if sym_meta.file_type().is_symlink() || !sym_meta.is_file() || sym_meta.len() == 0 {
        return;
    }
    let Some(parent) = db_path.parent() else {
        return;
    };
    let Some(fname) = db_path.file_name().and_then(|s| s.to_str()) else {
        return;
    };
    let stamp = Utc::now().format("%Y%m%dT%H%M%SZ");
    let bak_name = format!("{fname}.pre-v{to_version}-from-v{from_version}-{stamp}.bak");
    let bak_path = parent.join(&bak_name);
    if let Ok(mut src) = std::fs::File::open(db_path) {
        let mut opts = std::fs::OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        if let Ok(mut dst) = opts.open(&bak_path) {
            let _ = std::io::copy(&mut src, &mut dst);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = dst.set_permissions(std::fs::Permissions::from_mode(0o600));
            }
        }
    }

    // Prune older pre-migration backups to keep disk usage tidy (retain newest 3).
    let prefix = format!("{fname}.pre-v");
    if let Ok(rd) = std::fs::read_dir(parent) {
        let mut backups: Vec<_> = rd
            .flatten()
            .filter(|e| {
                let n = e.file_name();
                let s = n.to_string_lossy();
                s.starts_with(&prefix) && s.ends_with(".bak")
            })
            .collect();
        if backups.len() > 3 {
            backups.sort_by_key(|e| {
                e.metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::SystemTime::UNIX_EPOCH)
            });
            let remove_count = backups.len().saturating_sub(3);
            for old in backups.into_iter().take(remove_count) {
                let _ = std::fs::remove_file(old.path());
            }
        }
    }
}

fn ensure_ledger_table(conn: &Connection) -> StoreResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version     INTEGER PRIMARY KEY,
            name        TEXT NOT NULL,
            applied_at  TEXT NOT NULL,
            app_version TEXT NOT NULL
        );",
    )?;
    Ok(())
}

fn table_has_column(conn: &Connection, table: &str, column: &str) -> StoreResult<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let col_name: String = row.get(1)?;
        if col_name.eq_ignore_ascii_case(column) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn add_column_if_missing(
    conn: &Connection,
    table: &str,
    column: &str,
    column_def: &str,
) -> StoreResult<()> {
    if !table_has_column(conn, table, column)? {
        conn.execute(
            &format!("ALTER TABLE {table} ADD COLUMN {column} {column_def}"),
            [],
        )?;
    }
    Ok(())
}

/// Run all pending schema migrations in strict version order inside transactions.
/// Rejects databases created by a newer incompatible schema version so an older
/// binary can never silently corrupt newer saved data.
pub fn run_migrations(conn: &Connection) -> StoreResult<()> {
    run_migrations_with_backup(conn, None)
}

/// Same as `run_migrations`, plus writes an automatic pre-migration backup snapshot
/// when `db_path` points to an existing on-disk SQLite file needing an upgrade.
pub fn run_migrations_with_backup(conn: &Connection, db_path: Option<&Path>) -> StoreResult<()> {
    let current = current_user_version(conn)?;
    if current > CURRENT_SCHEMA_VERSION {
        return Err(StoreError::UnsupportedSchemaVersion {
            found: current,
            max_supported: CURRENT_SCHEMA_VERSION,
        });
    }

    // If upgrading an existing on-disk database, take a safety snapshot first.
    if current < CURRENT_SCHEMA_VERSION {
        if let Some(path) = db_path {
            // Check whether DB already has user tables (skip backup for brand-new empty DB).
            let existing_tables: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            if existing_tables > 0 {
                // Flush WAL checkpoint so the copied main DB file is self-contained.
                let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
                backup_db_before_migration(path, current, CURRENT_SCHEMA_VERSION);
            }
        }
    }

    ensure_ledger_table(conn)?;

    for step in MIGRATIONS {
        if step.version <= current {
            continue;
        }
        let tx = conn.unchecked_transaction()?;
        (step.run)(&tx)?;
        tx.execute(
            "INSERT OR REPLACE INTO schema_migrations (version, name, applied_at, app_version)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                step.version as i64,
                step.name,
                Utc::now().to_rfc3339(),
                env!("CARGO_PKG_VERSION"),
            ],
        )?;
        tx.execute_batch(&format!("PRAGMA user_version = {};", step.version))?;
        tx.commit()?;
    }

    Ok(())
}

/// Inspect current schema version and applied migration history.
pub fn inspect_schema_info(conn: &Connection) -> StoreResult<StoreSchemaInfo> {
    let schema_version = current_user_version(conn)?;
    ensure_ledger_table(conn)?;
    let mut stmt = conn.prepare(
        "SELECT version, name, applied_at, app_version
         FROM schema_migrations
         ORDER BY version ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(AppliedMigration {
            version: r.get::<_, i64>(0)?.max(0) as u32,
            name: r.get(1)?,
            applied_at: r.get(2)?,
            app_version: r.get(3)?,
        })
    })?;
    let mut applied_migrations = Vec::new();
    for row in rows {
        applied_migrations.push(row?);
    }
    Ok(StoreSchemaInfo {
        schema_version,
        latest_version: CURRENT_SCHEMA_VERSION,
        applied_migrations,
    })
}

/// Baseline schema.
///
/// One convention to know before writing a query against it: **enum columns hold their JSON
/// encoding, quotes included.** `projects.status` is the string `"active"` — six characters, two
/// of them quotes — because it is written with `serde_json::to_string(&status)`, while a plain
/// `String` column like `projects.category` holds bare `contract`. The same applies to
/// `entities.status`, `tasks.status`, `tasks.priority` and `approvals.status`.
///
/// So `WHERE status = 'active'` matches nothing and reports no error. Every comparison in this
/// crate therefore binds `serde_json::to_string(&Enum)` rather than a literal, and any new one
/// must do the same. The alternative — storing bare values — would mean a migration rewriting
/// every such column, which buys little beyond readable ad-hoc queries.
fn migrate_v1_baseline(conn: &Connection) -> StoreResult<()> {
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS events (
            seq          INTEGER PRIMARY KEY AUTOINCREMENT,
            event_id     TEXT NOT NULL UNIQUE,
            event_type   TEXT NOT NULL,
            entity_id    TEXT,
            project_id   TEXT,
            payload_json TEXT NOT NULL,
            created_at   TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_events_entity ON events(entity_id);
        CREATE INDEX IF NOT EXISTS idx_events_project ON events(project_id);

        CREATE TABLE IF NOT EXISTS idempotency_keys (
            command_id   TEXT PRIMARY KEY,
            client_id    TEXT NOT NULL,
            ok           INTEGER NOT NULL,
            result_json  TEXT,
            error_text   TEXT,
            event_seq    INTEGER,
            processed_at TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS entities (
            id                        TEXT PRIMARY KEY,
            kind                      TEXT NOT NULL,
            name                      TEXT NOT NULL,
            status                    TEXT NOT NULL,
            parent_id                 TEXT,
            labels_json               TEXT NOT NULL,
            attributes_json           TEXT NOT NULL,
            granted_capabilities_json TEXT NOT NULL,
            created_at                TEXT NOT NULL,
            updated_at                TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_entities_kind ON entities(kind);

        CREATE TABLE IF NOT EXISTS projects (
            id                        TEXT PRIMARY KEY,
            name                      TEXT NOT NULL,
            description               TEXT NOT NULL,
            category                  TEXT NOT NULL,
            status                    TEXT NOT NULL,
            workspace_seed            TEXT,
            default_host_id           TEXT,
            allowed_capabilities_json TEXT NOT NULL,
            resources_json            TEXT NOT NULL DEFAULT '[]',
            metadata_json             TEXT NOT NULL,
            created_at                TEXT NOT NULL,
            updated_at                TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS tasks (
            id                 TEXT PRIMARY KEY,
            project_id         TEXT NOT NULL,
            title              TEXT NOT NULL,
            description        TEXT NOT NULL,
            status             TEXT NOT NULL,
            priority           TEXT NOT NULL,
            assignee_entity_id TEXT,
            tags_json          TEXT NOT NULL,
            due_at             TEXT,
            created_at         TEXT NOT NULL,
            updated_at         TEXT NOT NULL,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_tasks_project ON tasks(project_id);

        CREATE TABLE IF NOT EXISTS approvals (
            id           TEXT PRIMARY KEY,
            status       TEXT NOT NULL,
            payload_json TEXT NOT NULL,
            created_at   TEXT NOT NULL,
            updated_at   TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS permission_rules (
            id           TEXT PRIMARY KEY,
            payload_json TEXT NOT NULL,
            updated_at   TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS tools (
            name         TEXT PRIMARY KEY,
            provider_id  TEXT NOT NULL,
            payload_json TEXT NOT NULL,
            updated_at   TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS infra_snapshots (
            node_id      TEXT PRIMARY KEY,
            payload_json TEXT NOT NULL,
            observed_at  TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS hosts (
            id           TEXT PRIMARY KEY,
            payload_json TEXT NOT NULL,
            updated_at   TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS agent_sessions (
            entity_id    TEXT PRIMARY KEY,
            payload_json TEXT NOT NULL,
            updated_at   TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS notifications (
            id           TEXT PRIMARY KEY,
            delivered    INTEGER NOT NULL DEFAULT 0,
            payload_json TEXT NOT NULL,
            created_at   TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS provider_integrations (
            id           TEXT PRIMARY KEY,
            provider     TEXT NOT NULL,
            status       TEXT NOT NULL,
            payload_json TEXT NOT NULL,
            updated_at   TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_provider_integrations_provider ON provider_integrations(provider);

        CREATE TABLE IF NOT EXISTS usage_records (
            id                 TEXT PRIMARY KEY,
            integration_id     TEXT NOT NULL,
            provider           TEXT NOT NULL,
            billing_mode       TEXT NOT NULL,
            agent_id           TEXT,
            project_id         TEXT,
            model              TEXT,
            input_tokens       INTEGER NOT NULL DEFAULT 0,
            output_tokens      INTEGER NOT NULL DEFAULT 0,
            cache_read_tokens  INTEGER NOT NULL DEFAULT 0,
            cache_write_tokens INTEGER NOT NULL DEFAULT 0,
            cost_usd           REAL NOT NULL DEFAULT 0.0,
            source             TEXT NOT NULL DEFAULT 'turn',
            created_at         TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_usage_records_int_time ON usage_records(integration_id, created_at);
        CREATE INDEX IF NOT EXISTS idx_usage_records_time ON usage_records(created_at);

        CREATE TABLE IF NOT EXISTS usage_settings (
            key          TEXT PRIMARY KEY,
            payload_json TEXT NOT NULL,
            updated_at   TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS managed_infras (
            id           TEXT PRIMARY KEY,
            payload_json TEXT NOT NULL,
            updated_at   TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS system_settings (
            key          TEXT PRIMARY KEY,
            payload_json TEXT NOT NULL,
            updated_at   TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS agent_prompt_queue (
            id           TEXT PRIMARY KEY,
            agent_id     TEXT NOT NULL,
            position     INTEGER NOT NULL DEFAULT 0,
            payload_json TEXT NOT NULL,
            created_at   TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_agent_prompt_queue_agent ON agent_prompt_queue(agent_id, position, created_at);

        -- Which client command delivered which prompt, so the transcript can say whose message a
        -- given entry is instead of leaving clients to match on text. Persisted because a daemon
        -- restart in the seconds between sending a prompt and seeing it echoed would otherwise
        -- drop the answer and fall back to that guessing.
        CREATE TABLE IF NOT EXISTS agent_prompt_receipts (
            command_id   TEXT PRIMARY KEY,
            agent_id     TEXT NOT NULL,
            prompt_norm  TEXT NOT NULL,
            delivered_at TEXT NOT NULL,
            event_seq    INTEGER
        );
        CREATE INDEX IF NOT EXISTS idx_agent_prompt_receipts_agent ON agent_prompt_receipts(agent_id, delivered_at);

        CREATE TABLE IF NOT EXISTS extensions (
            id           TEXT PRIMARY KEY,
            payload_json TEXT NOT NULL,
            updated_at   TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS project_secrets (
            id           TEXT PRIMARY KEY,
            payload_json TEXT NOT NULL,
            updated_at   TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS infra_token_families (
            family_id                TEXT PRIMARY KEY,
            infra_id                 TEXT NOT NULL,
            label                    TEXT NOT NULL,
            status                   TEXT NOT NULL DEFAULT 'active',
            current_access_hash      TEXT,
            access_expires_at        TEXT,
            current_refresh_hash     TEXT,
            refresh_expires_at       TEXT,
            allowed_project_ids_json TEXT NOT NULL DEFAULT '[]',
            allowed_secret_ids_json  TEXT NOT NULL DEFAULT '[]',
            allowed_scopes_json      TEXT NOT NULL DEFAULT '[]',
            access_ttl_secs          INTEGER NOT NULL DEFAULT 900,
            refresh_ttl_secs         INTEGER NOT NULL DEFAULT 604800,
            rotation_count           INTEGER NOT NULL DEFAULT 0,
            created_at               TEXT NOT NULL,
            last_rotated_at          TEXT,
            last_used_at             TEXT,
            revoked_at               TEXT,
            revoked_reason           TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_infra_token_families_infra ON infra_token_families(infra_id, created_at DESC);
        CREATE INDEX IF NOT EXISTS idx_infra_token_families_access_hash ON infra_token_families(current_access_hash);

        CREATE TABLE IF NOT EXISTS infra_refresh_tokens (
            token_hash TEXT PRIMARY KEY,
            family_id  TEXT NOT NULL,
            generation INTEGER NOT NULL DEFAULT 0,
            used_at    TEXT,
            expires_at TEXT NOT NULL,
            created_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_infra_refresh_tokens_family ON infra_refresh_tokens(family_id);

        CREATE TABLE IF NOT EXISTS infra_lease_audit_log (
            id         TEXT PRIMARY KEY,
            infra_id   TEXT NOT NULL,
            family_id  TEXT NOT NULL,
            action     TEXT NOT NULL,
            detail     TEXT NOT NULL,
            secret_id  TEXT,
            created_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_infra_lease_audit_infra ON infra_lease_audit_log(infra_id, created_at DESC);
        CREATE INDEX IF NOT EXISTS idx_infra_lease_audit_time ON infra_lease_audit_log(created_at DESC);
        ",
    )?;

    // Safe additive columns for pre-v1 SQLite databases (inspected via PRAGMA table_info).
    add_column_if_missing(conn, "projects", "resources_json", "TEXT NOT NULL DEFAULT '[]'")?;
    add_column_if_missing(conn, "projects", "default_infra_id", "TEXT")?;
    // The `agent.prompted` event this receipt came from, so a prompt can be tied to its transcript
    // entry by identity instead of by matching its text.
    add_column_if_missing(conn, "agent_prompt_receipts", "event_seq", "INTEGER")?;
    add_column_if_missing(
        conn,
        "projects",
        "infra_bindings_json",
        "TEXT NOT NULL DEFAULT '[]'",
    )?;
    Ok(())
}

/// v2: Normalize legacy extension JSON blobs (e.g. migrate legacy `core.stt` `backend = "mock"`
/// to `"whisper_cli"` and ensure `compatibility` object exists) so persisted JSON stays uniform.
fn migrate_v2_normalize_payloads(conn: &Connection) -> StoreResult<()> {
    let mut updates: Vec<(String, String)> = Vec::new();
    {
        let mut stmt = conn.prepare("SELECT id, payload_json FROM extensions")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (id, raw) = row?;
            if let Ok(mut val) = serde_json::from_str::<serde_json::Value>(&raw) {
                let mut changed = false;
                if id == "core.stt" {
                    if val
                        .pointer("/config_values/backend")
                        .and_then(|v| v.as_str())
                        == Some("mock")
                    {
                        if let Some(cfg) =
                            val.get_mut("config_values").and_then(|v| v.as_object_mut())
                        {
                            cfg.insert("backend".into(), serde_json::json!("whisper_cli"));
                            changed = true;
                        }
                    }
                }
                if val.get("compatibility").is_none() {
                    if let Some(obj) = val.as_object_mut() {
                        obj.insert(
                            "compatibility".into(),
                            serde_json::json!({
                                "protocol_version": 1,
                                "uses_apis": []
                            }),
                        );
                        changed = true;
                    }
                }
                if changed {
                    if let Ok(encoded) = serde_json::to_string(&val) {
                        updates.push((id, encoded));
                    }
                }
            }
        }
    }
    let now = Utc::now().to_rfc3339();
    for (id, encoded) in updates {
        conn.execute(
            "UPDATE extensions SET payload_json = ?1, updated_at = ?2 WHERE id = ?3",
            params![encoded, now, id],
        )?;
    }
    Ok(())
}

/// v3: Durable tables for Transferable Agent Capsules (`agent_capsules`) and the Long-Lived
/// Subagent Pool (`subagent_pool`).
fn migrate_v3_agent_capsules_and_subagent_pool(conn: &Connection) -> StoreResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS agent_capsules (
            capsule_id       TEXT PRIMARY KEY,
            kind             TEXT NOT NULL DEFAULT 'agent',
            pool_id          TEXT,
            source_agent_id  TEXT,
            project_id       TEXT,
            label            TEXT NOT NULL,
            runtime          TEXT NOT NULL,
            security_profile TEXT NOT NULL DEFAULT 'guarded',
            harness_version  TEXT NOT NULL,
            adapter_id       TEXT NOT NULL,
            adapter_version  INTEGER NOT NULL DEFAULT 1,
            payload_sha256   TEXT NOT NULL,
            size_bytes       INTEGER NOT NULL DEFAULT 0,
            manifest_json    TEXT NOT NULL,
            payload_blob     BLOB NOT NULL,
            replication_json TEXT NOT NULL DEFAULT '{}',
            created_at       TEXT NOT NULL,
            updated_at       TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_agent_capsules_project
            ON agent_capsules(project_id, created_at DESC);
        CREATE INDEX IF NOT EXISTS idx_agent_capsules_source_agent
            ON agent_capsules(source_agent_id, created_at DESC);
        CREATE INDEX IF NOT EXISTS idx_agent_capsules_pool
            ON agent_capsules(pool_id, created_at DESC);

        CREATE TABLE IF NOT EXISTS subagent_pool (
            pool_id           TEXT PRIMARY KEY,
            name              TEXT NOT NULL,
            role              TEXT NOT NULL,
            project_id        TEXT,
            runtime           TEXT NOT NULL,
            state             TEXT NOT NULL DEFAULT 'dormant_capsule',
            active_agent_id   TEXT,
            latest_capsule_id TEXT,
            payload_json      TEXT NOT NULL,
            created_at        TEXT NOT NULL,
            updated_at        TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_subagent_pool_project
            ON subagent_pool(project_id, updated_at DESC);
        CREATE INDEX IF NOT EXISTS idx_subagent_pool_active_agent
            ON subagent_pool(active_agent_id);
        ",
    )?;
    Ok(())
}
