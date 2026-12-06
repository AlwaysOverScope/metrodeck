//! Local SQLite offline outbox for `metrodeck` CLI (same pattern used by Android/Tauri clients).
//!
//! Commands are persisted locally with a UUIDv7 `command_id` before attempting network delivery.
//! If the network drops mid-POST (ambiguous signal), the command stays in the outbox and is
//! safely retried on the next `metrodeck sync` without ever causing duplicate side effects.

use std::path::Path;

use metrodeck_protocol::{ClientCommand, CommandAction};
use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, Connection};
use uuid::Uuid;

pub struct LocalOutbox {
    conn: Connection,
}

impl LocalOutbox {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path_ref = path.as_ref();
        if let Ok(meta) = std::fs::symlink_metadata(path_ref) {
            if meta.file_type().is_symlink() {
                anyhow::bail!(
                    "refusing symlink CLI outbox database path '{}'",
                    path_ref.display()
                );
            }
        }
        for suffix in ["-wal", "-shm"] {
            let sidecar = std::path::PathBuf::from(format!("{}{suffix}", path_ref.display()));
            if let Ok(meta) = std::fs::symlink_metadata(&sidecar) {
                if meta.file_type().is_symlink() {
                    anyhow::bail!(
                        "refusing symlink CLI outbox sidecar '{}'",
                        sidecar.display()
                    );
                }
            }
        }
        if let Some(parent) = path_ref.parent() {
            if !parent.as_os_str().is_empty() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    if !parent.exists() {
                        let _ = std::fs::DirBuilder::new()
                            .recursive(true)
                            .mode(0o700)
                            .create(parent);
                    }
                }
                #[cfg(not(unix))]
                {
                    let _ = std::fs::create_dir_all(parent);
                }
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            if std::fs::symlink_metadata(path_ref).is_err() {
                let _ = std::fs::OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .mode(0o600)
                    .open(path_ref);
            } else {
                let _ = std::fs::set_permissions(path_ref, std::fs::Permissions::from_mode(0o600));
            }
        }
        let conn = Connection::open(path_ref)?;
        const OUTBOX_SCHEMA_VERSION: u32 = 1;
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA busy_timeout = 5000;")?;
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
        let cur_ver: u32 = conn
            .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap_or(0)
            .max(0) as u32;
        if cur_ver > OUTBOX_SCHEMA_VERSION {
            anyhow::bail!(
                "unsupported CLI outbox schema version v{cur_ver} (max supported: v{OUTBOX_SCHEMA_VERSION})"
            );
        }
        if cur_ver < 1 {
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS schema_migrations (
                     version INTEGER PRIMARY KEY,
                     name TEXT NOT NULL,
                     applied_at TEXT NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS outbox (
                     command_id TEXT PRIMARY KEY,
                     payload_json TEXT NOT NULL,
                     queued_at TEXT NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS sync_cursor (
                     id INTEGER PRIMARY KEY CHECK (id = 1),
                     last_seq INTEGER NOT NULL DEFAULT 0
                 );
                 INSERT OR IGNORE INTO sync_cursor (id, last_seq) VALUES (1, 0);
                 PRAGMA user_version = 1;",
            )?;
            let _ = conn.execute(
                "INSERT OR REPLACE INTO schema_migrations (version, name, applied_at)
                 VALUES (1, 'baseline_outbox', ?1)",
                params![Utc::now().to_rfc3339()],
            );
        }
        Ok(Self { conn })
    }

    pub fn enqueue(&self, client_id: &str, action: CommandAction) -> Result<ClientCommand> {
        let cmd = ClientCommand {
            command_id: Uuid::now_v7().to_string(),
            client_id: client_id.to_string(),
            queued_at: Utc::now(),
            action,
        };
        let payload = serde_json::to_string(&cmd)?;
        self.conn.execute(
            "INSERT INTO outbox (command_id, payload_json, queued_at) VALUES (?1, ?2, ?3)",
            params![cmd.command_id, payload, cmd.queued_at.to_rfc3339()],
        )?;
        Ok(cmd)
    }

    pub fn pending(&self) -> Result<Vec<ClientCommand>> {
        let mut stmt = self
            .conn
            .prepare("SELECT payload_json FROM outbox ORDER BY queued_at ASC")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(serde_json::from_str(&r?)?);
        }
        Ok(out)
    }

    pub fn remove_acked(&self, command_ids: &[String]) -> Result<()> {
        for id in command_ids {
            self.conn
                .execute("DELETE FROM outbox WHERE command_id = ?1", params![id])?;
        }
        Ok(())
    }

    pub fn last_seq(&self) -> Result<i64> {
        let seq: i64 =
            self.conn
                .query_row("SELECT last_seq FROM sync_cursor WHERE id = 1", [], |r| {
                    r.get(0)
                })?;
        Ok(seq)
    }

    pub fn set_last_seq(&self, seq: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE sync_cursor SET last_seq = ?1 WHERE id = 1",
            params![seq],
        )?;
        Ok(())
    }
}
