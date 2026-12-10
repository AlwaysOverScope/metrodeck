use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// A single billable line item on an invoice.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LineItem {
    pub description: String,
    #[serde(default = "default_qty")]
    pub quantity: f64,
    pub unit_price: f64,
}

fn default_qty() -> f64 {
    1.0
}

impl LineItem {
    pub fn line_total(&self) -> f64 {
        round_currency(self.quantity * self.unit_price)
    }
}

/// Lifecycle state of an invoice in the SQLite ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InvoiceStatus {
    Draft,
    /// Transient atomic claim state while an external webhook send is in flight
    /// (prevents concurrent double-send / double-billing races).
    Sending,
    Sent,
}

impl InvoiceStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Sending => "sending",
            Self::Sent => "sent",
        }
    }

    pub fn from_db(raw: &str) -> Result<Self> {
        match raw {
            "draft" => Ok(Self::Draft),
            "sending" => Ok(Self::Sending),
            "sent" => Ok(Self::Sent),
            other => bail!("unknown invoice status in ledger: {other}"),
        }
    }
}

/// Outcome error when attempting to atomically claim a draft invoice for sending.
#[derive(Debug)]
pub enum ClaimSendError {
    NotFound,
    AlreadySentOrSending,
    Other(anyhow::Error),
}

/// Persisted invoice record stored in the SQLite WAL ledger.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InvoiceRecord {
    pub draft_id: String,
    pub client: String,
    pub recipient_email: String,
    pub line_items: Vec<LineItem>,
    pub subtotal: f64,
    pub tax: f64,
    pub total: f64,
    pub currency: String,
    pub memo: String,
    pub status: InvoiceStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_by: Option<String>,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_at: Option<DateTime<Utc>>,
}

/// Thread-safe SQLite WAL ledger for invoice drafts and sent invoices.
#[derive(Clone)]
pub struct InvoiceLedger {
    conn: Arc<Mutex<Connection>>,
}

impl InvoiceLedger {
    /// Open or create a persistent SQLite WAL database at `path`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Ok(meta) = std::fs::symlink_metadata(path)
            && meta.file_type().is_symlink()
        {
            bail!("refusing symlink database path '{}'", path.display());
        }
        for suffix in ["-wal", "-shm"] {
            let sidecar = std::path::PathBuf::from(format!("{}{suffix}", path.display()));
            if let Ok(meta) = std::fs::symlink_metadata(&sidecar)
                && meta.file_type().is_symlink()
            {
                bail!("refusing symlink database sidecar '{}'", sidecar.display());
            }
        }
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create ledger directory {}", parent.display()))?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            if std::fs::symlink_metadata(path).is_err() {
                let _ = std::fs::OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .mode(0o600)
                    .open(path);
            }
        }
        let conn = Connection::open(path)
            .with_context(|| format!("open SQLite ledger at {}", path.display()))?;
        let ledger = Self::init(conn)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::Permissions::from_mode(0o600);
            if let Ok(meta) = std::fs::symlink_metadata(path)
                && !meta.file_type().is_symlink()
            {
                let _ = std::fs::set_permissions(path, mode.clone());
            }
            for suffix in ["-wal", "-shm"] {
                let sidecar = std::path::PathBuf::from(format!("{}{suffix}", path.display()));
                if let Ok(meta) = std::fs::symlink_metadata(&sidecar)
                    && !meta.file_type().is_symlink()
                {
                    let _ = std::fs::set_permissions(sidecar, mode.clone());
                }
            }
        }
        Ok(ledger)
    }

    /// Open an isolated in-memory SQLite database (useful for tests).
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("open in-memory SQLite ledger")?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self> {
        const INVOICE_SCHEMA_VERSION: u32 = 1;
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA foreign_keys = ON;
            PRAGMA busy_timeout = 5000;
            ",
        )
        .context("configure invoice ledger pragmas")?;

        let cur_ver: u32 = conn
            .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap_or(0)
            .max(0) as u32;
        if cur_ver > INVOICE_SCHEMA_VERSION {
            anyhow::bail!(
                "unsupported mdt-invoice schema version v{cur_ver} (max supported: v{INVOICE_SCHEMA_VERSION})"
            );
        }
        if cur_ver < 1 {
            conn.execute_batch(
                "
                CREATE TABLE IF NOT EXISTS schema_migrations (
                    version     INTEGER PRIMARY KEY,
                    name        TEXT NOT NULL,
                    applied_at  TEXT NOT NULL,
                    app_version TEXT NOT NULL
                );

                CREATE TABLE IF NOT EXISTS invoices (
                    draft_id        TEXT PRIMARY KEY,
                    client          TEXT NOT NULL,
                    recipient_email TEXT NOT NULL,
                    line_items_json TEXT NOT NULL,
                    subtotal        REAL NOT NULL,
                    tax             REAL NOT NULL,
                    total           REAL NOT NULL,
                    currency        TEXT NOT NULL,
                    memo            TEXT NOT NULL,
                    status          TEXT NOT NULL,
                    approved_by     TEXT,
                    created_at      TEXT NOT NULL,
                    sent_at         TEXT
                );

                CREATE INDEX IF NOT EXISTS idx_invoices_status_created
                    ON invoices (status, created_at DESC);

                PRAGMA user_version = 1;
                ",
            )
            .context("initialize invoice ledger schema")?;
            let _ = conn.execute(
                "INSERT OR REPLACE INTO schema_migrations (version, name, applied_at, app_version)
                 VALUES (1, 'baseline_invoices', ?1, ?2)",
                params![Utc::now().to_rfc3339(), env!("CARGO_PKG_VERSION")],
            );
        }

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Persist a newly drafted invoice.
    pub fn insert_draft(&self, record: &InvoiceRecord) -> Result<()> {
        let line_items_json =
            serde_json::to_string(&record.line_items).context("serialize line_items")?;
        let conn = self.conn.lock().expect("invoice ledger mutex poisoned");
        conn.execute(
            "INSERT INTO invoices (
                draft_id, client, recipient_email, line_items_json,
                subtotal, tax, total, currency, memo,
                status, approved_by, created_at, sent_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                record.draft_id,
                record.client,
                record.recipient_email,
                line_items_json,
                record.subtotal,
                record.tax,
                record.total,
                record.currency,
                record.memo,
                record.status.as_str(),
                record.approved_by,
                record.created_at.to_rfc3339(),
                record.sent_at.map(|ts| ts.to_rfc3339()),
            ],
        )
        .with_context(|| format!("insert invoice draft {}", record.draft_id))?;
        Ok(())
    }

    /// Fetch a single invoice by `draft_id`.
    pub fn get(&self, draft_id: &str) -> Result<Option<InvoiceRecord>> {
        let conn = self.conn.lock().expect("invoice ledger mutex poisoned");
        let row = conn
            .query_row(
                "SELECT draft_id, client, recipient_email, line_items_json,
                        subtotal, tax, total, currency, memo,
                        status, approved_by, created_at, sent_at
                 FROM invoices WHERE draft_id = ?1",
                params![draft_id],
                row_to_record,
            )
            .optional()
            .with_context(|| format!("query invoice {draft_id}"))?;
        Ok(row)
    }

    /// List invoices ordered newest-first, optionally filtered by status.
    pub fn list(&self, status: Option<InvoiceStatus>, limit: usize) -> Result<Vec<InvoiceRecord>> {
        let conn = self.conn.lock().expect("invoice ledger mutex poisoned");
        let limit_i64 = i64::try_from(limit.clamp(1, 500)).unwrap_or(100);
        let mut out = Vec::new();

        if let Some(st) = status {
            let mut stmt = conn.prepare(
                "SELECT draft_id, client, recipient_email, line_items_json,
                        subtotal, tax, total, currency, memo,
                        status, approved_by, created_at, sent_at
                 FROM invoices
                 WHERE status = ?1
                 ORDER BY created_at DESC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![st.as_str(), limit_i64], row_to_record)?;
            for item in rows {
                out.push(item?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT draft_id, client, recipient_email, line_items_json,
                        subtotal, tax, total, currency, memo,
                        status, approved_by, created_at, sent_at
                 FROM invoices
                 ORDER BY created_at DESC
                 LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit_i64], row_to_record)?;
            for item in rows {
                out.push(item?);
            }
        }

        Ok(out)
    }

    /// Atomically transition an invoice from `draft` -> `sending` using a SQLite CAS update.
    /// Guarantees that concurrent `invoice.send` calls cannot double-dispatch a billing webhook.
    pub fn claim_for_sending(&self, draft_id: &str) -> std::result::Result<InvoiceRecord, ClaimSendError> {
        let conn = self.conn.lock().expect("invoice ledger mutex poisoned");
        let affected = conn
            .execute(
                "UPDATE invoices SET status = 'sending' WHERE draft_id = ?1 AND status = 'draft'",
                params![draft_id],
            )
            .with_context(|| format!("claim invoice {draft_id} for sending"))
            .map_err(ClaimSendError::Other)?;

        if affected == 0 {
            let exists: Option<String> = conn
                .query_row(
                    "SELECT status FROM invoices WHERE draft_id = ?1",
                    params![draft_id],
                    |r| r.get(0),
                )
                .optional()
                .with_context(|| format!("check invoice {draft_id} status"))
                .map_err(ClaimSendError::Other)?;
            return match exists {
                None => Err(ClaimSendError::NotFound),
                Some(_) => Err(ClaimSendError::AlreadySentOrSending),
            };
        }

        let record = conn
            .query_row(
                "SELECT draft_id, client, recipient_email, line_items_json,
                        subtotal, tax, total, currency, memo,
                        status, approved_by, created_at, sent_at
                 FROM invoices WHERE draft_id = ?1",
                params![draft_id],
                row_to_record,
            )
            .with_context(|| format!("reload claimed invoice {draft_id}"))
            .map_err(ClaimSendError::Other)?;
        Ok(record)
    }

    /// Revert an in-flight `sending` claim back to `draft` when an external webhook dispatch fails.
    pub fn revert_sending_to_draft(&self, draft_id: &str) -> Result<()> {
        let conn = self.conn.lock().expect("invoice ledger mutex poisoned");
        conn.execute(
            "UPDATE invoices SET status = 'draft' WHERE draft_id = ?1 AND status = 'sending'",
            params![draft_id],
        )
        .with_context(|| format!("revert sending invoice {draft_id} to draft"))?;
        Ok(())
    }

    /// Finalize a claimed `sending` invoice as `sent`, applying any operator-edited `memo` or `recipient_email`.
    pub fn finalize_sent(
        &self,
        draft_id: &str,
        approved_by: Option<&str>,
        recipient_email_override: Option<&str>,
        memo_override: Option<&str>,
        sent_at: DateTime<Utc>,
    ) -> Result<InvoiceRecord> {
        self.transition_to_sent(
            draft_id,
            InvoiceStatus::Sending,
            approved_by,
            recipient_email_override,
            memo_override,
            sent_at,
        )
    }

    /// Mark an existing draft as `sent`, applying any operator-edited `memo` or `recipient_email`.
    pub fn mark_sent(
        &self,
        draft_id: &str,
        approved_by: Option<&str>,
        recipient_email_override: Option<&str>,
        memo_override: Option<&str>,
        sent_at: DateTime<Utc>,
    ) -> Result<InvoiceRecord> {
        self.transition_to_sent(
            draft_id,
            InvoiceStatus::Draft,
            approved_by,
            recipient_email_override,
            memo_override,
            sent_at,
        )
    }

    fn transition_to_sent(
        &self,
        draft_id: &str,
        expected_status: InvoiceStatus,
        approved_by: Option<&str>,
        recipient_email_override: Option<&str>,
        memo_override: Option<&str>,
        sent_at: DateTime<Utc>,
    ) -> Result<InvoiceRecord> {
        let conn = self.conn.lock().expect("invoice ledger mutex poisoned");
        let existing = conn
            .query_row(
                "SELECT draft_id, client, recipient_email, line_items_json,
                        subtotal, tax, total, currency, memo,
                        status, approved_by, created_at, sent_at
                 FROM invoices WHERE draft_id = ?1",
                params![draft_id],
                row_to_record,
            )
            .optional()
            .with_context(|| format!("lookup invoice {draft_id}"))?;

        let Some(mut rec) = existing else {
            bail!("invoice '{draft_id}' not found");
        };

        if rec.status != expected_status {
            bail!(
                "invoice '{draft_id}' is in status '{}' (expected '{}')",
                rec.status.as_str(),
                expected_status.as_str()
            );
        }

        if let Some(email) = recipient_email_override.filter(|s| !s.trim().is_empty()) {
            rec.recipient_email = email.trim().to_string();
        }
        if let Some(memo) = memo_override {
            rec.memo = memo.trim().to_string();
        }
        rec.status = InvoiceStatus::Sent;
        rec.approved_by = approved_by.map(|s| s.to_string());
        rec.sent_at = Some(sent_at);

        let affected = conn
            .execute(
                "UPDATE invoices
                 SET status = ?2,
                     recipient_email = ?3,
                     memo = ?4,
                     approved_by = ?5,
                     sent_at = ?6
                 WHERE draft_id = ?1 AND status = ?7",
                params![
                    rec.draft_id,
                    rec.status.as_str(),
                    rec.recipient_email,
                    rec.memo,
                    rec.approved_by,
                    sent_at.to_rfc3339(),
                    expected_status.as_str(),
                ],
            )
            .with_context(|| format!("mark invoice {draft_id} as sent"))?;
        if affected == 0 {
            bail!("invoice '{draft_id}' status changed concurrently");
        }

        Ok(rec)
    }
}

fn row_to_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<InvoiceRecord> {
    let draft_id: String = row.get(0)?;
    let client: String = row.get(1)?;
    let recipient_email: String = row.get(2)?;
    let line_items_json: String = row.get(3)?;
    let subtotal: f64 = row.get(4)?;
    let tax: f64 = row.get(5)?;
    let total: f64 = row.get(6)?;
    let currency: String = row.get(7)?;
    let memo: String = row.get(8)?;
    let status_str: String = row.get(9)?;
    let approved_by: Option<String> = row.get(10)?;
    let created_at_str: String = row.get(11)?;
    let sent_at_str: Option<String> = row.get(12)?;

    let line_items: Vec<LineItem> = serde_json::from_str(&line_items_json).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let status = InvoiceStatus::from_db(&status_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            9,
            rusqlite::types::Type::Text,
            e.into_boxed_dyn_error(),
        )
    })?;
    let created_at = DateTime::parse_from_rfc3339(&created_at_str)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(11, rusqlite::types::Type::Text, Box::new(e))
        })?;
    let sent_at = match sent_at_str {
        Some(raw) => Some(
            DateTime::parse_from_rfc3339(&raw)
                .map(|dt| dt.with_timezone(&Utc))
                .map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        12,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })?,
        ),
        None => None,
    };

    Ok(InvoiceRecord {
        draft_id,
        client,
        recipient_email,
        line_items,
        subtotal,
        tax,
        total,
        currency,
        memo,
        status,
        approved_by,
        created_at,
        sent_at,
    })
}

/// Round a floating-point monetary amount to 2 decimal places.
pub fn round_currency(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn open_rejects_symlink_db_and_sidecar_paths() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-invoice-sym-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let target = tmp.join("real.db");
        std::fs::write(&target, b"").unwrap();

        let sym_db = tmp.join("link.db");
        symlink(&target, &sym_db).unwrap();
        assert!(InvoiceLedger::open(&sym_db).is_err());

        let normal_db = tmp.join("normal.db");
        let sym_wal = tmp.join("normal.db-wal");
        symlink(&target, &sym_wal).unwrap();
        assert!(InvoiceLedger::open(&normal_db).is_err());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
