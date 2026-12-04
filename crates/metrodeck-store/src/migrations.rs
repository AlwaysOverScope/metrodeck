use rusqlite::Connection;

use crate::StoreResult;

pub fn run_migrations(conn: &Connection) -> StoreResult<()> {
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
    // Idempotent additive migrations for existing SQLite databases.
    let _ = conn.execute(
        "ALTER TABLE projects ADD COLUMN resources_json TEXT NOT NULL DEFAULT '[]'",
        [],
    );
    let _ = conn.execute(
        "ALTER TABLE projects ADD COLUMN default_infra_id TEXT",
        [],
    );
    let _ = conn.execute(
        "ALTER TABLE projects ADD COLUMN infra_bindings_json TEXT NOT NULL DEFAULT '[]'",
        [],
    );
    Ok(())
}
