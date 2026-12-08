//! External MCP Server Integrations — Host-Vaulted Configuration & Agent Access Control.
//!
//! Lets operators add external MCP servers (`stdio` or Streamable `http`) as a first-class
//! integration type with per-MCP agent access policies (`all_agents`, `selective_agents`,
//! `no_agents`), attach/detach MCPs directly from the Sessions tab, and grant MCP access
//! on demand when agents request it via `request_mcp_access` / `request_access(resource_kind="mcp")`.
//!
//! Security boundary:
//! - Non-secret configuration (`command`, `args`, `url`, non-secret `env`/`headers`, `access_policy`,
//!   `allowed_agent_ids`, and external secret refs like `bw://`, `op://`, `vault://`) is persisted
//!   in SQLite (`system_settings["mcp_integrations_v1"]`).
//! - Raw secret env/header values NEVER enter SQLite, REST responses, or portable sync; they live
//!   strictly in `<credentials_dir>/_mcp_vault/<id>.json` (0600) or in the user's external secret manager.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use chrono::Utc;
use metrodeck_protocol::{
    AgentSessionSpec, McpAccessPolicy, McpServerIntegration, McpTransportKind,
    UpdateMcpIntegrationRequest, UpsertMcpIntegrationRequest,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::state::AppState;

/// Reserved server keys owned by MetroDeck's built-in MCP bridge.
const RESERVED_SERVER_KEYS: &[&str] = &["metrodeck", "auto-entity", "auto_entity"];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct McpVaultSecrets {
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
}

/// Fully resolved external MCP server configuration ready for runtime injection into
/// Claude (`--mcp-config`), AGY (`mcp_config.json` / ACP `mcpServers`), or Codex (`config.toml`).
#[derive(Debug, Clone)]
pub struct ResolvedMcpServer {
    pub id: String,
    pub name: String,
    pub server_key: String,
    pub transport: McpTransportKind,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub url: Option<String>,
    pub env: BTreeMap<String, String>,
    pub headers: BTreeMap<String, String>,
}

fn safe_file_slug(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Sanitize a human name or explicit key into a canonical MCP `server_key` that cannot
/// shadow MetroDeck's built-in `"metrodeck"` server key.
pub fn sanitize_server_key(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
            prev_dash = false;
        } else if (ch == '-' || ch == ' ' || ch == '.' || ch == '/') && !out.is_empty() && !prev_dash
        {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches(['-', '_']).to_string();
    let base = if trimmed.is_empty() {
        "custom-mcp".to_string()
    } else {
        trimmed
    };
    if RESERVED_SERVER_KEYS.contains(&base.as_str()) {
        format!("ext-{base}")
    } else {
        base
    }
}

fn mcp_vault_path(state: &AppState, id: &str) -> PathBuf {
    state
        .config
        .credentials_dir
        .join("_mcp_vault")
        .join(format!("{}.json", safe_file_slug(id)))
}

fn read_mcp_vault(state: &AppState, id: &str) -> McpVaultSecrets {
    let path = mcp_vault_path(state, id);
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<McpVaultSecrets>(&raw).ok())
        .unwrap_or_default()
}

fn write_mcp_vault(state: &AppState, id: &str, secrets: &McpVaultSecrets) -> Result<(), String> {
    let path = mcp_vault_path(state, id);
    if secrets.env.is_empty() && secrets.headers.is_empty() {
        let _ = std::fs::remove_file(&path);
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create MCP vault dir {}: {e}", parent.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    let payload = serde_json::to_string_pretty(secrets)
        .map_err(|e| format!("serialize MCP vault secrets: {e}"))?;
    std::fs::write(&path, payload)
        .map_err(|e| format!("write MCP vault file {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn delete_mcp_vault(state: &AppState, id: &str) {
    let _ = std::fs::remove_file(mcp_vault_path(state, id));
}

fn hydrate_mcp_secret_keys(state: &AppState, item: &mut McpServerIntegration) {
    let vault = read_mcp_vault(state, &item.id);
    let mut env_keys: BTreeSet<String> = vault.env.keys().cloned().collect();
    for k in item.secret_env_refs.keys() {
        env_keys.insert(k.clone());
    }
    let mut header_keys: BTreeSet<String> = vault.headers.keys().cloned().collect();
    for k in item.secret_header_refs.keys() {
        header_keys.insert(k.clone());
    }
    item.configured_secret_env_keys = env_keys.into_iter().collect();
    item.configured_secret_header_keys = header_keys.into_iter().collect();
}

/// Evaluate whether `spec` currently has permission to use `mcp`.
pub fn agent_has_mcp_access(mcp: &McpServerIntegration, spec: &AgentSessionSpec) -> bool {
    if !mcp.enabled {
        return false;
    }
    match mcp.access_policy {
        McpAccessPolicy::AllAgents => true,
        McpAccessPolicy::NoAgents => false,
        McpAccessPolicy::SelectiveAgents => {
            mcp.allowed_agent_ids.iter().any(|id| id == &spec.entity_id)
                || spec.mcp_ids.iter().any(|id| id == &mcp.id)
        }
    }
}

/// List all configured MCP server integrations (sanitized with computed secret key indicators).
pub fn list_mcp_integrations(state: &AppState) -> Vec<McpServerIntegration> {
    let mut items = state.store.list_mcp_integrations().unwrap_or_default();
    for item in &mut items {
        hydrate_mcp_secret_keys(state, item);
    }
    items
}

/// Look up an MCP server integration by ID, canonical `server_key`, or case-insensitive name.
pub fn find_mcp_integration(state: &AppState, id_or_name: &str) -> Option<McpServerIntegration> {
    let needle = id_or_name.trim();
    if needle.is_empty() {
        return None;
    }
    let items = list_mcp_integrations(state);
    items
        .iter()
        .find(|m| m.id == needle)
        .or_else(|| items.iter().find(|m| m.server_key.eq_ignore_ascii_case(needle)))
        .or_else(|| items.iter().find(|m| m.name.eq_ignore_ascii_case(needle)))
        .cloned()
}

/// Resolve an external secret reference synchronously when called from sync config writers.
/// Handles `env://` inline and delegates `bw://`, `op://`, `vault://`, `infisical://` via tokio
/// runtime handle when available.
fn resolve_external_ref_sync(state: &AppState, raw_ref: &str) -> Option<String> {
    let trimmed = raw_ref.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(var_name) = trimmed.strip_prefix("env://") {
        return std::env::var(var_name.trim()).ok().filter(|v| !v.is_empty());
    }
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        let st = state.clone();
        let uri = trimmed.to_string();
        return tokio::task::block_in_place(|| {
            handle.block_on(async move {
                crate::secrets::resolve_external_ref_for_state(Some(&st), &uri)
                    .await
                    .ok()
            })
        });
    }
    None
}

/// Resolve all external MCP servers authorized for `spec`, merging host-vaulted secrets and
/// external secret manager references cleanly into `env` / `headers`.
pub fn resolve_session_mcps(
    state: &AppState,
    spec: &AgentSessionSpec,
) -> Vec<ResolvedMcpServer> {
    let items = state.store.list_mcp_integrations().unwrap_or_default();
    let mut out = Vec::new();
    for mcp in items {
        if !agent_has_mcp_access(&mcp, spec) {
            continue;
        }
        let vault = read_mcp_vault(state, &mcp.id);

        let mut env = mcp.env.clone();
        for (k, v) in &vault.env {
            if !k.trim().is_empty() && !v.is_empty() {
                env.insert(k.clone(), v.clone());
            }
        }
        for (k, uri) in &mcp.secret_env_refs {
            if let Some(val) = resolve_external_ref_sync(state, uri) {
                env.insert(k.clone(), val);
            }
        }

        let mut headers = mcp.headers.clone();
        for (k, v) in &vault.headers {
            if !k.trim().is_empty() && !v.is_empty() {
                headers.insert(k.clone(), v.clone());
            }
        }
        for (k, uri) in &mcp.secret_header_refs {
            if let Some(val) = resolve_external_ref_sync(state, uri) {
                headers.insert(k.clone(), val);
            }
        }

        out.push(ResolvedMcpServer {
            id: mcp.id,
            name: mcp.name,
            server_key: mcp.server_key,
            transport: mcp.transport,
            command: mcp.command,
            args: mcp.args,
            url: mcp.url,
            env,
            headers,
        });
    }
    out
}

/// Re-seed on-disk MCP configuration for a single local agent session (Claude `--mcp-config`,
/// AGY `mcp_config.json`, Codex `config.toml`) so access changes take effect cleanly.
pub fn reseed_agent_mcp_config(state: &AppState, spec: &AgentSessionSpec) {
    let env_map = state
        .integrations
        .resolve_local_exec_env(&spec.runtime, spec.integration_id.as_deref())
        .map(|(_, m)| m)
        .unwrap_or_default();
    let _ = crate::tmux::seed_session_mcp_config(state, spec, &env_map);
}

/// Re-seed on-disk MCP configurations for all local agent sessions currently stored in SQLite.
pub fn reseed_all_local_sessions(state: &AppState) {
    let sessions = state.store.list_agent_sessions().unwrap_or_default();
    for spec in &sessions {
        reseed_agent_mcp_config(state, spec);
    }
}

fn dedup_strings(list: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for raw in list {
        let s = raw.trim().to_string();
        if !s.is_empty() && seen.insert(s.clone()) {
            out.push(s);
        }
    }
    out
}

/// Create or update an external MCP server integration.
pub fn upsert_mcp_integration(
    state: &AppState,
    req: UpsertMcpIntegrationRequest,
) -> Result<(McpServerIntegration, i64), String> {
    let name = req.name.trim().to_string();
    if name.is_empty() {
        return Err("MCP integration name is required".into());
    }

    match req.transport {
        McpTransportKind::Stdio => {
            let cmd = req.command.as_deref().map(str::trim).unwrap_or("");
            if cmd.is_empty() {
                return Err("stdio MCP integration requires a non-empty command".into());
            }
        }
        McpTransportKind::Http => {
            let url = req.url.as_deref().map(str::trim).unwrap_or("");
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                return Err(
                    "http MCP integration requires a valid http:// or https:// endpoint URL".into(),
                );
            }
        }
    }

    let mut items = state.store.list_mcp_integrations().unwrap_or_default();
    let now = Utc::now();

    let existing_idx = req
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|id| items.iter().position(|m| m.id == id));

    let base_key = sanitize_server_key(
        req.server_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&name),
    );

    let id = existing_idx
        .map(|i| items[i].id.clone())
        .unwrap_or_else(|| {
            req.id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .unwrap_or_else(|| {
                    let short = &Uuid::now_v7().simple().to_string()[..8];
                    format!("mcp_{}_{}", safe_file_slug(&base_key), short)
                })
        });

    // Guarantee unique server_key across all configured MCPs
    let mut server_key = base_key.clone();
    let mut suffix = 2usize;
    while items
        .iter()
        .enumerate()
        .any(|(i, m)| Some(i) != existing_idx && m.server_key == server_key)
    {
        server_key = format!("{base_key}-{suffix}");
        suffix += 1;
    }

    // Update host-vault secrets without touching SQLite
    let mut vault = read_mcp_vault(state, &id);
    for k in &req.remove_secret_env_keys {
        vault.env.remove(k.trim());
    }
    for k in &req.remove_secret_header_keys {
        vault.headers.remove(k.trim());
    }
    for (k, v) in &req.secret_env {
        let key = k.trim();
        let val = v.trim();
        if !key.is_empty() && !val.is_empty() {
            vault.env.insert(key.to_string(), val.to_string());
        }
    }
    for (k, v) in &req.secret_headers {
        let key = k.trim();
        let val = v.trim();
        if !key.is_empty() && !val.is_empty() {
            vault.headers.insert(key.to_string(), val.to_string());
        }
    }
    write_mcp_vault(state, &id, &vault)?;

    let created_at = existing_idx.map(|i| items[i].created_at).unwrap_or(now);
    let prev_enabled = existing_idx.map(|i| items[i].enabled).unwrap_or(true);
    let enabled = req.enabled.unwrap_or(prev_enabled);

    let clean_env: BTreeMap<String, String> = req
        .env
        .into_iter()
        .filter_map(|(k, v)| {
            let kt = k.trim().to_string();
            if kt.is_empty() {
                None
            } else {
                Some((kt, v))
            }
        })
        .collect();
    let clean_headers: BTreeMap<String, String> = req
        .headers
        .into_iter()
        .filter_map(|(k, v)| {
            let kt = k.trim().to_string();
            if kt.is_empty() {
                None
            } else {
                Some((kt, v))
            }
        })
        .collect();
    let clean_secret_env_refs: BTreeMap<String, String> = req
        .secret_env_refs
        .into_iter()
        .filter_map(|(k, v)| {
            let kt = k.trim().to_string();
            let vt = v.trim().to_string();
            if kt.is_empty() || vt.is_empty() {
                None
            } else {
                Some((kt, vt))
            }
        })
        .collect();
    let clean_secret_header_refs: BTreeMap<String, String> = req
        .secret_header_refs
        .into_iter()
        .filter_map(|(k, v)| {
            let kt = k.trim().to_string();
            let vt = v.trim().to_string();
            if kt.is_empty() || vt.is_empty() {
                None
            } else {
                Some((kt, vt))
            }
        })
        .collect();

    let allowed_agent_ids = dedup_strings(req.allowed_agent_ids);

    let mut saved = McpServerIntegration {
        id: id.clone(),
        name,
        server_key,
        description: req.description.trim().to_string(),
        transport: req.transport,
        command: req
            .command
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        args: req
            .args
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        url: req
            .url
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        env: clean_env,
        headers: clean_headers,
        secret_env_refs: clean_secret_env_refs,
        secret_header_refs: clean_secret_header_refs,
        configured_secret_env_keys: Vec::new(),
        configured_secret_header_keys: Vec::new(),
        access_policy: req.access_policy,
        allowed_agent_ids: allowed_agent_ids.clone(),
        enabled,
        created_at,
        updated_at: now,
    };

    if let Some(idx) = existing_idx {
        items[idx] = saved.clone();
    } else {
        items.push(saved.clone());
    }
    state
        .store
        .save_mcp_integrations(&items)
        .map_err(|e| format!("persist MCP integrations: {e}"))?;

    // Sync `mcp_ids` on selective agent sessions so Sessions tab stays consistent
    if saved.access_policy == McpAccessPolicy::SelectiveAgents {
        let allowed_set: BTreeSet<&str> =
            saved.allowed_agent_ids.iter().map(String::as_str).collect();
        for mut spec in state.store.list_agent_sessions().unwrap_or_default() {
            let wants = allowed_set.contains(spec.entity_id.as_str());
            let has = spec.mcp_ids.iter().any(|x| x == &saved.id);
            if wants && !has {
                spec.mcp_ids.push(saved.id.clone());
                spec.updated_at = now;
                let _ = state.store.upsert_agent_session(spec);
            } else if !wants && has {
                spec.mcp_ids.retain(|x| x != &saved.id);
                spec.updated_at = now;
                let _ = state.store.upsert_agent_session(spec);
            }
        }
    }

    hydrate_mcp_secret_keys(state, &mut saved);
    reseed_all_local_sessions(state);
    crate::storage_sync::mark_storage_dirty("mcp_integration_upsert");

    let ev = state
        .store
        .append_event(
            "mcp_integration.upserted",
            Some(saved.id.clone()),
            None,
            json!({ "mcp": saved }),
        )
        .map_err(|e| e.to_string())?;

    Ok((saved, ev.seq))
}

/// Partially update an MCP server integration (access policy, allowed agents, enabled, name, description).
pub fn patch_mcp_integration(
    state: &AppState,
    id: &str,
    req: UpdateMcpIntegrationRequest,
) -> Result<(McpServerIntegration, i64), String> {
    let mut items = state.store.list_mcp_integrations().unwrap_or_default();
    let idx = items
        .iter()
        .position(|m| m.id == id)
        .ok_or_else(|| format!("MCP integration '{id}' not found"))?;

    let now = Utc::now();
    if let Some(name) = req.name {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            items[idx].name = trimmed.to_string();
        }
    }
    if let Some(sk) = req.server_key {
        let sanitized = sanitize_server_key(&sk);
        if !items
            .iter()
            .enumerate()
            .any(|(i, m)| i != idx && m.server_key == sanitized)
        {
            items[idx].server_key = sanitized;
        }
    }
    if let Some(desc) = req.description {
        items[idx].description = desc.trim().to_string();
    }
    if let Some(policy) = req.access_policy {
        items[idx].access_policy = policy;
    }
    if let Some(allowed) = req.allowed_agent_ids {
        items[idx].allowed_agent_ids = dedup_strings(allowed);
    }
    if let Some(enabled) = req.enabled {
        items[idx].enabled = enabled;
    }
    items[idx].updated_at = now;

    let mut updated = items[idx].clone();
    state
        .store
        .save_mcp_integrations(&items)
        .map_err(|e| format!("persist MCP integrations: {e}"))?;

    // Keep session `mcp_ids` in sync when selective list changed
    if updated.access_policy == McpAccessPolicy::SelectiveAgents {
        let allowed_set: BTreeSet<&str> = updated
            .allowed_agent_ids
            .iter()
            .map(String::as_str)
            .collect();
        for mut spec in state.store.list_agent_sessions().unwrap_or_default() {
            let wants = allowed_set.contains(spec.entity_id.as_str());
            let has = spec.mcp_ids.iter().any(|x| x == &updated.id);
            if wants && !has {
                spec.mcp_ids.push(updated.id.clone());
                spec.updated_at = now;
                let _ = state.store.upsert_agent_session(spec);
            } else if !wants && has {
                spec.mcp_ids.retain(|x| x != &updated.id);
                spec.updated_at = now;
                let _ = state.store.upsert_agent_session(spec);
            }
        }
    }

    hydrate_mcp_secret_keys(state, &mut updated);
    reseed_all_local_sessions(state);
    crate::storage_sync::mark_storage_dirty("mcp_integration_patch");

    let ev = state
        .store
        .append_event(
            "mcp_integration.updated",
            Some(updated.id.clone()),
            None,
            json!({ "mcp": updated }),
        )
        .map_err(|e| e.to_string())?;

    Ok((updated, ev.seq))
}

/// Delete an MCP server integration, scrub its host vault file, and remove from all sessions.
pub fn delete_mcp_integration(state: &AppState, id: &str) -> Result<i64, String> {
    let mut items = state.store.list_mcp_integrations().unwrap_or_default();
    let before = items.len();
    items.retain(|m| m.id != id);
    if items.len() == before {
        return Err(format!("MCP integration '{id}' not found"));
    }
    state
        .store
        .save_mcp_integrations(&items)
        .map_err(|e| format!("persist MCP integrations: {e}"))?;
    delete_mcp_vault(state, id);

    let now = Utc::now();
    for mut spec in state.store.list_agent_sessions().unwrap_or_default() {
        if spec.mcp_ids.iter().any(|x| x == id) {
            spec.mcp_ids.retain(|x| x != id);
            spec.updated_at = now;
            let _ = state.store.upsert_agent_session(spec);
        }
    }

    reseed_all_local_sessions(state);
    crate::storage_sync::mark_storage_dirty("mcp_integration_delete");

    let ev = state
        .store
        .append_event(
            "mcp_integration.deleted",
            Some(id.to_string()),
            None,
            json!({ "id": id }),
        )
        .map_err(|e| e.to_string())?;

    Ok(ev.seq)
}

/// Update the explicit MCP servers attached to an agent session (called from Sessions tab).
/// Synchronizes `allowed_agent_ids` on the MCP integrations and re-seeds the agent's MCP config.
pub fn set_agent_mcps(
    state: &AppState,
    agent_id: &str,
    mcp_ids: Vec<String>,
) -> Result<(AgentSessionSpec, i64), String> {
    let mut spec = state
        .store
        .get_agent_session(agent_id)
        .map_err(|e| e.to_string())?;

    let desired_ids = dedup_strings(mcp_ids);
    let desired_set: BTreeSet<&str> = desired_ids.iter().map(String::as_str).collect();
    let now = Utc::now();

    let mut items = state.store.list_mcp_integrations().unwrap_or_default();
    let mut mcps_changed = false;
    for mcp in &mut items {
        let selected = desired_set.contains(mcp.id.as_str());
        if selected {
            if mcp.access_policy == McpAccessPolicy::NoAgents {
                mcp.access_policy = McpAccessPolicy::SelectiveAgents;
                mcps_changed = true;
            }
            if mcp.access_policy == McpAccessPolicy::SelectiveAgents
                && !mcp.allowed_agent_ids.iter().any(|a| a == agent_id)
            {
                mcp.allowed_agent_ids.push(agent_id.to_string());
                mcp.updated_at = now;
                mcps_changed = true;
            }
            if !mcp.enabled {
                mcp.enabled = true;
                mcp.updated_at = now;
                mcps_changed = true;
            }
        } else if mcp.access_policy == McpAccessPolicy::SelectiveAgents
            && mcp.allowed_agent_ids.iter().any(|a| a == agent_id)
        {
            mcp.allowed_agent_ids.retain(|a| a != agent_id);
            mcp.updated_at = now;
            mcps_changed = true;
        }
    }
    if mcps_changed {
        let _ = state.store.save_mcp_integrations(&items);
        let _ = state.store.append_event(
            "mcp_integration.updated",
            Some(agent_id.to_string()),
            spec.project_id.clone(),
            json!({ "agent_id": agent_id, "mcp_ids": desired_ids }),
        );
    }

    spec.mcp_ids = desired_ids;
    spec.updated_at = now;
    state
        .store
        .upsert_agent_session(spec.clone())
        .map_err(|e| e.to_string())?;

    reseed_agent_mcp_config(state, &spec);
    crate::storage_sync::mark_storage_dirty("agent_mcps_updated");

    let ev = state
        .store
        .append_event(
            "agent.updated",
            Some(agent_id.to_string()),
            spec.project_id.clone(),
            json!({ "agent_id": agent_id, "agent": spec }),
        )
        .map_err(|e| e.to_string())?;

    Ok((spec, ev.seq))
}

/// Grant a single requesting agent access to a specific MCP integration (called when an operator
/// approves an agent's `request_mcp_access` / `request_access(resource_kind="mcp")` Inbox item).
pub fn grant_agent_mcp_access(
    state: &AppState,
    agent_id: &str,
    target: &str,
) -> Result<McpServerIntegration, String> {
    let needle = target.trim();
    if needle.is_empty() {
        return Err("MCP target cannot be empty".into());
    }

    let mut items = state.store.list_mcp_integrations().unwrap_or_default();
    let idx = items
        .iter()
        .position(|m| m.id == needle)
        .or_else(|| {
            items
                .iter()
                .position(|m| m.server_key.eq_ignore_ascii_case(needle))
        })
        .or_else(|| {
            items
                .iter()
                .position(|m| m.name.eq_ignore_ascii_case(needle))
        })
        .ok_or_else(|| format!("MCP integration '{needle}' not found"))?;

    let now = Utc::now();
    items[idx].enabled = true;
    if items[idx].access_policy == McpAccessPolicy::NoAgents {
        items[idx].access_policy = McpAccessPolicy::SelectiveAgents;
    }
    if items[idx].access_policy == McpAccessPolicy::SelectiveAgents
        && !items[idx].allowed_agent_ids.iter().any(|a| a == agent_id)
    {
        items[idx].allowed_agent_ids.push(agent_id.to_string());
    }
    items[idx].updated_at = now;
    let mut granted = items[idx].clone();

    state
        .store
        .save_mcp_integrations(&items)
        .map_err(|e| format!("persist MCP integrations: {e}"))?;

    if let Ok(mut spec) = state.store.get_agent_session(agent_id) {
        if !spec.mcp_ids.iter().any(|id| id == &granted.id) {
            spec.mcp_ids.push(granted.id.clone());
            spec.updated_at = now;
            let _ = state.store.upsert_agent_session(spec.clone());
            let _ = state.store.append_event(
                "agent.updated",
                Some(agent_id.to_string()),
                spec.project_id.clone(),
                json!({ "agent_id": agent_id, "agent": spec }),
            );
        }
        reseed_agent_mcp_config(state, &spec);
    }

    hydrate_mcp_secret_keys(state, &mut granted);
    let _ = state.store.append_event(
        "mcp_integration.updated",
        Some(granted.id.clone()),
        None,
        json!({ "mcp": granted, "granted_agent_id": agent_id }),
    );
    crate::storage_sync::mark_storage_dirty("mcp_access_granted");
    Ok(granted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppConfig;
    use metrodeck_protocol::{AgentRuntime, AgentTransport, EntityStatus, SessionExecutionTarget};
    use metrodeck_store::Store;

    fn test_state() -> (AppState, PathBuf) {
        let dir = std::env::temp_dir().join(format!("md-mcp-int-test-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut cfg = AppConfig::default();
        cfg.credentials_dir = dir.join("creds");
        cfg.workspaces_dir = dir.join("ws");
        let store = Store::open_in_memory().unwrap();
        (AppState::new(cfg, store), dir)
    }

    fn test_agent(id: &str) -> AgentSessionSpec {
        AgentSessionSpec {
            entity_id: id.into(),
            name: id.into(),
            runtime: AgentRuntime::Claude,
            transport: AgentTransport::Tmux,
            role: "worker".into(),
            host_id: "local-default".into(),
            infra_id: None,
            environment_id: None,
            sandbox_id: format!("sbx-{id}"),
            lockai_session_id: None,
            conversation_id: None,
            project_id: Some("proj-1".into()),
            integration_id: None,
            mcp_ids: Vec::new(),
            clawtree_session: Some(id.into()),
            worktree_mode: Default::default(),
            worktree_path: None,
            worktree_branch: None,
            shared_worktree_agent_id: None,
            execution_target: SessionExecutionTarget::Native,
            execution_distro: None,
            model: None,
            effort: None,
            yolo: false,
            permission_mode: None,
            active_goal: None,
            status: EntityStatus::Idle,
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn sanitize_server_key_protects_reserved_names() {
        assert_eq!(sanitize_server_key("Playwright Browser"), "playwright-browser");
        assert_eq!(sanitize_server_key("metrodeck"), "ext-metrodeck");
        assert_eq!(sanitize_server_key("auto-entity"), "ext-auto-entity");
    }

    #[test]
    fn access_policies_and_vault_secrets_isolate_properly() {
        let (state, dir) = test_state();
        let ag1 = test_agent("agt_one");
        let ag2 = test_agent("agt_two");
        state.store.upsert_agent_session(ag1.clone()).unwrap();
        state.store.upsert_agent_session(ag2.clone()).unwrap();

        let (all_mcp, _) = upsert_mcp_integration(
            &state,
            UpsertMcpIntegrationRequest {
                name: "Context7".into(),
                transport: McpTransportKind::Http,
                url: Some("https://mcp.context7.com/mcp".into()),
                secret_headers: BTreeMap::from([(
                    "Authorization".into(),
                    "Bearer super-secret-token".into(),
                )]),
                access_policy: McpAccessPolicy::AllAgents,
                ..Default::default()
            },
        )
        .unwrap();

        let (sel_mcp, _) = upsert_mcp_integration(
            &state,
            UpsertMcpIntegrationRequest {
                name: "Playwright".into(),
                transport: McpTransportKind::Stdio,
                command: Some("npx".into()),
                args: vec!["-y".into(), "@playwright/mcp@latest".into()],
                access_policy: McpAccessPolicy::SelectiveAgents,
                allowed_agent_ids: vec!["agt_one".into()],
                ..Default::default()
            },
        )
        .unwrap();

        let (none_mcp, _) = upsert_mcp_integration(
            &state,
            UpsertMcpIntegrationRequest {
                name: "Prod DB".into(),
                transport: McpTransportKind::Stdio,
                command: Some("uvx".into()),
                args: vec!["mcp-postgres".into()],
                secret_env: BTreeMap::from([("PGPASSWORD".into(), "top-secret-pw".into())]),
                access_policy: McpAccessPolicy::NoAgents,
                ..Default::default()
            },
        )
        .unwrap();

        // Sanitized API model never exposes raw secrets, only key indicators
        assert_eq!(all_mcp.configured_secret_header_keys, vec!["Authorization"]);
        assert!(all_mcp.headers.is_empty());
        assert_eq!(none_mcp.configured_secret_env_keys, vec!["PGPASSWORD"]);
        assert!(none_mcp.env.is_empty());

        // Agent 1 gets AllAgents + SelectiveAgents(agt_one), NOT NoAgents
        let r1 = resolve_session_mcps(&state, &state.store.get_agent_session("agt_one").unwrap());
        let k1: Vec<&str> = r1.iter().map(|m| m.server_key.as_str()).collect();
        assert_eq!(k1, vec!["context7", "playwright"]);
        assert_eq!(
            r1[0].headers.get("Authorization").map(String::as_str),
            Some("Bearer super-secret-token")
        );

        // Agent 2 gets ONLY AllAgents
        let r2 = resolve_session_mcps(&state, &state.store.get_agent_session("agt_two").unwrap());
        let k2: Vec<&str> = r2.iter().map(|m| m.server_key.as_str()).collect();
        assert_eq!(k2, vec!["context7"]);

        // Approving agent 2's MCP access request for Prod DB upgrades NoAgents -> SelectiveAgents & grants agt_two
        let granted = grant_agent_mcp_access(&state, "agt_two", "Prod DB").unwrap();
        assert_eq!(granted.access_policy, McpAccessPolicy::SelectiveAgents);
        assert!(granted.allowed_agent_ids.contains(&"agt_two".to_string()));
        let r2_after =
            resolve_session_mcps(&state, &state.store.get_agent_session("agt_two").unwrap());
        let k2_after: Vec<&str> = r2_after.iter().map(|m| m.server_key.as_str()).collect();
        assert_eq!(k2_after, vec!["context7", "prod-db"]);
        assert_eq!(
            r2_after[1].env.get("PGPASSWORD").map(String::as_str),
            Some("top-secret-pw")
        );

        // Sessions tab can detach Playwright from agt_one
        set_agent_mcps(&state, "agt_one", vec![]).unwrap();
        let r1_after =
            resolve_session_mcps(&state, &state.store.get_agent_session("agt_one").unwrap());
        let k1_after: Vec<&str> = r1_after.iter().map(|m| m.server_key.as_str()).collect();
        assert_eq!(k1_after, vec!["context7"]);

        // Delete removes vault secret file cleanly
        assert!(mcp_vault_path(&state, &none_mcp.id).exists());
        delete_mcp_integration(&state, &none_mcp.id).unwrap();
        assert!(!mcp_vault_path(&state, &none_mcp.id).exists());
        assert_eq!(list_mcp_integrations(&state).len(), 2);
        let _ = sel_mcp;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
