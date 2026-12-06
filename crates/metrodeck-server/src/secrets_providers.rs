//! First-class **1Password** and **HashiCorp Vault / OpenBao** external secret manager backends.
//!
//! Security boundary:
//! - Non-secret configuration (`connect_host`, `default_vault`, `address`, `namespace`, `kv_mount`,
//!   `path_prefix`, `auth_method`, `role_id`) is stored in SQLite system settings.
//! - Sensitive credentials (`OP_CONNECT_TOKEN`, `OP_SERVICE_ACCOUNT_TOKEN`, `VAULT_TOKEN`,
//!   AppRole `secret_id`) are stored strictly on host disk under `data/vault/{provider}/` with
//!   `0600` permissions and are NEVER returned over HTTP or synced in plaintext.
//! - Both providers support native pure-Rust HTTP APIs (1Password Connect Server & HashiCorp
//!   Vault / OpenBao KV v2/v1 REST APIs) with zero CLI dependency, plus seamless CLI fallback
//!   (`op` with managed `OP_SERVICE_ACCOUNT_TOKEN`, and `vault` / `bao`).

use std::path::PathBuf;
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::process::Command;

use crate::infra_registry::vault_root_dir;
use crate::secrets::{cli_available, run_vault_or_openbao_kv_get, slug_for_vault_key};
use crate::state::AppState;

type ApiResult<T> = Result<Json<T>, (StatusCode, Json<Value>)>;

fn api_err(code: StatusCode, msg: impl Into<String>) -> (StatusCode, Json<Value>) {
    (code, Json(json!({ "ok": false, "error": msg.into() })))
}

fn provider_vault_file(state: &AppState, provider: &str, name: &str) -> PathBuf {
    vault_root_dir(state).join(provider).join(name)
}

fn write_provider_secret(
    state: &AppState,
    provider: &str,
    name: &str,
    value: &str,
) -> Result<(), String> {
    let path = provider_vault_file(state, provider, name);
    crate::net_security::write_secret_file_atomic(&path, value.trim().as_bytes())
        .map_err(|e| format!("write {provider} vault secret failed: {e}"))
}

fn read_provider_secret(state: &AppState, provider: &str, name: &str) -> Option<String> {
    std::fs::read_to_string(provider_vault_file(state, provider, name))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn remove_provider_secret(state: &AppState, provider: &str, name: &str) {
    let _ = std::fs::remove_file(provider_vault_file(state, provider, name));
}

fn build_http_client(tls_skip_verify: bool) -> Result<reqwest::Client, String> {
    crate::net_security::build_lan_http_client(Duration::from_secs(15), tls_skip_verify)
}

fn validate_vault_path_segments(raw: &str, label: &str, allow_slashes: bool) -> Result<String, String> {
    let trimmed = raw.trim().trim_matches('/');
    if trimmed.is_empty() {
        return Err(format!("Vault {label} must not be empty"));
    }
    if trimmed.chars().any(|c| c.is_control() || matches!(c, '?' | '#' | '%' | '\\')) {
        return Err(format!(
            "Vault {label} '{trimmed}' contains disallowed control, query, or escape characters"
        ));
    }
    if !allow_slashes && trimmed.contains('/') {
        return Err(format!("Vault {label} '{trimmed}' must be a single path segment"));
    }
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(format!(
                "Vault {label} '{trimmed}' contains disallowed path traversal segment"
            ));
        }
    }
    Ok(trimmed.to_string())
}

// ============================================================================
// 1Password (Connect Server HTTP API + Service Account / Desktop `op` CLI)
// ============================================================================

const ONEPASSWORD_CONFIG_KEY: &str = "onepassword_integration_config";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OnePasswordConfig {
    /// `"service_account"` (`op` CLI + `OP_SERVICE_ACCOUNT_TOKEN`),
    /// `"connect"` (1Password Connect Server HTTP API, zero CLI required), or
    /// `"desktop_cli"` (`op` CLI desktop/biometric auth).
    #[serde(default = "default_op_mode")]
    pub mode: String,
    /// Base URL for 1Password Connect Server (e.g. `http://127.0.0.1:8080`).
    #[serde(default)]
    pub connect_host: String,
    /// Default vault name or UUID used when writing new secrets (default `"Private"`).
    #[serde(default = "default_op_vault")]
    pub default_vault: String,
    /// Optional 1Password account shorthand/URL for `desktop_cli` mode.
    #[serde(default)]
    pub account: String,
    #[serde(default)]
    pub tls_skip_verify: bool,
    #[serde(default)]
    pub updated_at: Option<String>,
}

fn default_op_mode() -> String {
    "service_account".to_string()
}

fn default_op_vault() -> String {
    "Private".to_string()
}

impl Default for OnePasswordConfig {
    fn default() -> Self {
        Self {
            mode: default_op_mode(),
            connect_host: String::new(),
            default_vault: default_op_vault(),
            account: String::new(),
            tls_skip_verify: false,
            updated_at: None,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct ConfigureOnePasswordRequest {
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub connect_host: Option<String>,
    #[serde(default)]
    pub default_vault: Option<String>,
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default)]
    pub tls_skip_verify: Option<bool>,
    /// `OP_SERVICE_ACCOUNT_TOKEN` (for `service_account` mode) or `OP_CONNECT_TOKEN` (for `connect` mode).
    #[serde(default)]
    pub token: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub struct TestVaultRefRequest {
    #[serde(default)]
    pub secret_ref: Option<String>,
}

pub fn load_onepassword_config(state: &AppState) -> OnePasswordConfig {
    state
        .store
        .get_system_setting::<OnePasswordConfig>(ONEPASSWORD_CONFIG_KEY)
        .ok()
        .flatten()
        .unwrap_or_default()
}

fn save_onepassword_config(state: &AppState, cfg: &OnePasswordConfig) -> Result<(), String> {
    state
        .store
        .set_system_setting(ONEPASSWORD_CONFIG_KEY, cfg)
        .map_err(|e| e.to_string())
}

fn read_op_token(state: Option<&AppState>, mode: &str) -> Option<String> {
    if let Some(st) = state {
        if let Some(tok) = read_provider_secret(st, "onepassword", "token.secret") {
            return Some(tok);
        }
    }
    let env_name = if mode == "connect" {
        "OP_CONNECT_TOKEN"
    } else {
        "OP_SERVICE_ACCOUNT_TOKEN"
    };
    std::env::var(env_name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn resolved_op_connect_host(state: Option<&AppState>) -> Option<String> {
    if let Some(st) = state {
        let cfg = load_onepassword_config(st);
        let h = cfg.connect_host.trim().trim_end_matches('/');
        if !h.is_empty() {
            return Some(h.to_string());
        }
    }
    std::env::var("OP_CONNECT_HOST")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
}

pub fn is_onepassword_ready(state: &AppState) -> bool {
    let cfg = load_onepassword_config(state);
    match cfg.mode.as_str() {
        "connect" => {
            resolved_op_connect_host(Some(state)).is_some()
                && read_op_token(Some(state), "connect").is_some()
        }
        "service_account" => {
            cli_available("op") && read_op_token(Some(state), "service_account").is_some()
        }
        "desktop_cli" => cli_available("op"),
        _ => false,
    }
}

async fn run_op_cli(state: Option<&AppState>, args: &[&str]) -> Result<String, String> {
    let mut cmd = Command::new("op");
    let cfg = state.map(load_onepassword_config).unwrap_or_default();
    if cfg.mode == "service_account" {
        if let Some(tok) = read_op_token(state, "service_account") {
            cmd.env("OP_SERVICE_ACCOUNT_TOKEN", tok);
        }
    } else if cfg.mode == "desktop_cli" && !cfg.account.trim().is_empty() {
        cmd.arg(format!("--account={}", cfg.account.trim()));
    }
    let output = tokio::time::timeout(Duration::from_secs(20), cmd.args(args).output())
        .await
        .map_err(|_| "1Password CLI (`op`) timed out after 20s".to_string())?
        .map_err(|e| format!("Failed to invoke 1Password CLI (`op`): {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("`op` exited with {}", output.status)
        } else {
            format!("`op` failed: {stderr}")
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn parse_op_uri(raw_ref: &str) -> Result<(String, String, Option<String>, String), String> {
    let stripped = raw_ref
        .trim()
        .strip_prefix("op://")
        .unwrap_or(raw_ref.trim());
    let parts: Vec<&str> = stripped
        .split('/')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    match parts.as_slice() {
        [vault, item, field] => Ok((
            (*vault).to_string(),
            (*item).to_string(),
            None,
            (*field).to_string(),
        )),
        [vault, item, section, field] => Ok((
            (*vault).to_string(),
            (*item).to_string(),
            Some((*section).to_string()),
            (*field).to_string(),
        )),
        _ => Err(
            "Invalid 1Password reference. Expected op://<vault>/<item>/<field> or op://<vault>/<item>/<section>/<field>"
                .into(),
        ),
    }
}

async fn op_connect_get_json(
    client: &reqwest::Client,
    host: &str,
    token: &str,
    path: &str,
) -> Result<Value, String> {
    let url = format!("{}{}", host.trim_end_matches('/'), path);
    let resp = client
        .get(&url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| format!("1Password Connect GET {path} failed: {e}"))?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("1Password Connect HTTP {status}: {text}"));
    }
    serde_json::from_str(&text)
        .map_err(|e| format!("1Password Connect invalid JSON on {path}: {e}"))
}

async fn op_connect_list_vaults(
    host: &str,
    token: &str,
    tls_skip_verify: bool,
) -> Result<Vec<Value>, String> {
    let client = build_http_client(tls_skip_verify)?;
    let val = op_connect_get_json(&client, host, token, "/v1/vaults").await?;
    val.as_array()
        .cloned()
        .ok_or_else(|| "1Password Connect /v1/vaults did not return an array".to_string())
}

async fn op_connect_find_vault_id(
    client: &reqwest::Client,
    host: &str,
    token: &str,
    vault_name_or_id: &str,
) -> Result<(String, String), String> {
    let val = op_connect_get_json(client, host, token, "/v1/vaults").await?;
    let vaults = val
        .as_array()
        .ok_or_else(|| "1Password Connect /v1/vaults returned invalid response".to_string())?;
    let needle = vault_name_or_id.trim();
    for v in vaults {
        let id = v.get("id").and_then(|x| x.as_str()).unwrap_or("");
        let name = v.get("name").and_then(|x| x.as_str()).unwrap_or("");
        if id == needle || name.eq_ignore_ascii_case(needle) {
            return Ok((id.to_string(), name.to_string()));
        }
    }
    Err(format!(
        "1Password vault '{needle}' not found on Connect server"
    ))
}

async fn op_connect_read_uri(
    host: &str,
    token: &str,
    tls_skip_verify: bool,
    raw_ref: &str,
) -> Result<String, String> {
    let (vault_ref, item_ref, section_ref, field_ref) = parse_op_uri(raw_ref)?;
    let client = build_http_client(tls_skip_verify)?;
    let (vault_id, _) = op_connect_find_vault_id(&client, host, token, &vault_ref).await?;

    let items_val =
        op_connect_get_json(&client, host, token, &format!("/v1/vaults/{vault_id}/items")).await?;
    let items = items_val
        .as_array()
        .ok_or_else(|| "1Password Connect items endpoint returned invalid response".to_string())?;
    let mut item_id = None;
    for it in items {
        let id = it.get("id").and_then(|x| x.as_str()).unwrap_or("");
        let title = it.get("title").and_then(|x| x.as_str()).unwrap_or("");
        if id == item_ref || title.eq_ignore_ascii_case(&item_ref) {
            item_id = Some(id.to_string());
            break;
        }
    }
    let item_id = item_id.ok_or_else(|| {
        format!("1Password item '{item_ref}' not found in vault '{vault_ref}'")
    })?;

    let full = op_connect_get_json(
        &client,
        host,
        token,
        &format!("/v1/vaults/{vault_id}/items/{item_id}"),
    )
    .await?;

    // Map section id -> label so section-qualified references match cleanly
    let mut section_labels = std::collections::HashMap::<String, String>::new();
    if let Some(sections) = full.get("sections").and_then(|x| x.as_array()) {
        for s in sections {
            if let (Some(id), Some(lbl)) = (
                s.get("id").and_then(|x| x.as_str()),
                s.get("label").and_then(|x| x.as_str()),
            ) {
                section_labels.insert(id.to_string(), lbl.to_string());
            }
        }
    }

    let fields = full
        .get("fields")
        .and_then(|x| x.as_array())
        .ok_or_else(|| format!("1Password item '{item_ref}' contains no fields"))?;

    let field_lower = field_ref.to_ascii_lowercase();
    for f in fields {
        if let Some(ref want_sec) = section_ref {
            let sec_id = f
                .get("section")
                .and_then(|s| s.get("id"))
                .and_then(|x| x.as_str())
                .unwrap_or("");
            let sec_lbl = section_labels
                .get(sec_id)
                .map(String::as_str)
                .unwrap_or("");
            if !sec_id.eq_ignore_ascii_case(want_sec) && !sec_lbl.eq_ignore_ascii_case(want_sec) {
                continue;
            }
        }
        let fid = f.get("id").and_then(|x| x.as_str()).unwrap_or("");
        let flabel = f.get("label").and_then(|x| x.as_str()).unwrap_or("");
        let fpurpose = f.get("purpose").and_then(|x| x.as_str()).unwrap_or("");
        let matches = fid.eq_ignore_ascii_case(&field_ref)
            || flabel.eq_ignore_ascii_case(&field_ref)
            || (field_lower == "notesplain" && fpurpose.eq_ignore_ascii_case("NOTES"))
            || (field_lower == "password" && fpurpose.eq_ignore_ascii_case("PASSWORD"))
            || (field_lower == "username" && fpurpose.eq_ignore_ascii_case("USERNAME"));
        if matches {
            let val = f
                .get("value")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if val.is_empty() {
                return Err(format!(
                    "1Password field '{field_ref}' on '{item_ref}' is empty"
                ));
            }
            return Ok(val);
        }
    }
    Err(format!(
        "1Password field '{field_ref}' not found on item '{item_ref}'"
    ))
}

async fn op_connect_write_secret(
    host: &str,
    token: &str,
    tls_skip_verify: bool,
    vault_name: &str,
    title: &str,
    value: &str,
) -> Result<String, String> {
    let client = build_http_client(tls_skip_verify)?;
    let (vault_id, resolved_vault_name) =
        op_connect_find_vault_id(&client, host, token, vault_name).await?;
    let url = format!("{}/v1/vaults/{vault_id}/items", host.trim_end_matches('/'));
    let body = json!({
        "title": title,
        "vault": { "id": vault_id },
        "category": "SECURE_NOTE",
        "fields": [
            {
                "id": "notesPlain",
                "type": "STRING",
                "purpose": "NOTES",
                "label": "notesPlain",
                "value": value
            }
        ]
    });
    let resp = client
        .post(&url)
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("1Password Connect item create failed: {e}"))?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("1Password Connect HTTP {status}: {text}"));
    }
    let created: Value = serde_json::from_str(&text)
        .map_err(|e| format!("1Password Connect invalid create JSON: {e}"))?;
    let item_id = created
        .get("id")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(title);
    let display_vault = if resolved_vault_name.is_empty() {
        vault_name
    } else {
        resolved_vault_name.as_str()
    };
    Ok(format!("op://{display_vault}/{item_id}/notesPlain"))
}

pub async fn resolve_onepassword_uri(
    state: Option<&AppState>,
    raw_ref: &str,
) -> Result<String, String> {
    let op_ref = if raw_ref.trim().starts_with("op://") {
        raw_ref.trim().to_string()
    } else {
        format!("op://{}", raw_ref.trim())
    };
    let cfg = state.map(load_onepassword_config).unwrap_or_default();
    if cfg.mode == "connect" {
        let host = resolved_op_connect_host(state)
            .ok_or_else(|| "1Password Connect host URL is not configured".to_string())?;
        let token = read_op_token(state, "connect")
            .ok_or_else(|| "1Password Connect token is not configured".to_string())?;
        return op_connect_read_uri(&host, &token, cfg.tls_skip_verify, &op_ref).await;
    }
    // Also support OP_CONNECT_HOST + OP_CONNECT_TOKEN env vars if op CLI isn't installed
    if !cli_available("op") {
        if let (Some(host), Some(token)) = (
            resolved_op_connect_host(state),
            read_op_token(state, "connect"),
        ) {
            return op_connect_read_uri(&host, &token, cfg.tls_skip_verify, &op_ref).await;
        }
    }
    run_op_cli(state, &["read", &op_ref]).await
}

pub async fn write_onepassword_secret(
    state: &AppState,
    clean_name: &str,
    value: &str,
    target_opt: Option<&str>,
) -> Result<String, String> {
    let cfg = load_onepassword_config(state);
    let vault_name = target_opt
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            let d = cfg.default_vault.trim();
            if d.is_empty() {
                "Private"
            } else {
                d
            }
        });

    if cfg.mode == "connect" {
        let host = resolved_op_connect_host(Some(state))
            .ok_or_else(|| "1Password Connect host URL is not configured".to_string())?;
        let token = read_op_token(Some(state), "connect")
            .ok_or_else(|| "1Password Connect token is not configured".to_string())?;
        return op_connect_write_secret(
            &host,
            &token,
            cfg.tls_skip_verify,
            vault_name,
            clean_name,
            value,
        )
        .await;
    }

    let field_arg = format!("notesPlain={value}");
    let title_arg = format!("--title={clean_name}");
    let vault_arg = format!("--vault={vault_name}");
    let raw = run_op_cli(
        Some(state),
        &[
            "item",
            "create",
            "--category=Secure Note",
            &title_arg,
            &vault_arg,
            &field_arg,
            "--format=json",
        ],
    )
    .await?;
    let title_or_id = serde_json::from_str::<Value>(&raw)
        .ok()
        .and_then(|v| v.get("id").and_then(|s| s.as_str()).map(String::from))
        .unwrap_or_else(|| clean_name.to_string());
    Ok(format!("op://{vault_name}/{title_or_id}/notesPlain"))
}

pub async fn list_onepassword_vaults(state: &AppState) -> Result<Vec<Value>, String> {
    let cfg = load_onepassword_config(state);
    if cfg.mode == "connect" {
        let host = resolved_op_connect_host(Some(state))
            .ok_or_else(|| "1Password Connect host URL is not configured".to_string())?;
        let token = read_op_token(Some(state), "connect")
            .ok_or_else(|| "1Password Connect token is not configured".to_string())?;
        let vaults = op_connect_list_vaults(&host, &token, cfg.tls_skip_verify).await?;
        return Ok(vaults
            .into_iter()
            .map(|v| {
                json!({
                    "id": v.get("id").and_then(|x| x.as_str()).unwrap_or(""),
                    "name": v.get("name").and_then(|x| x.as_str()).unwrap_or(""),
                    "items": v.get("items").and_then(|x| x.as_u64()).unwrap_or(0),
                })
            })
            .collect());
    }
    let raw = run_op_cli(Some(state), &["vault", "list", "--format=json"]).await?;
    let arr: Vec<Value> =
        serde_json::from_str(&raw).map_err(|e| format!("invalid `op vault list` JSON: {e}"))?;
    Ok(arr
        .into_iter()
        .map(|v| {
            json!({
                "id": v.get("id").and_then(|x| x.as_str()).unwrap_or(""),
                "name": v.get("name").and_then(|x| x.as_str()).unwrap_or(""),
            })
        })
        .collect())
}

pub async fn api_onepassword_status(State(state): State<AppState>) -> ApiResult<Value> {
    let cfg = load_onepassword_config(&state);
    let op_cli = cli_available("op");
    let has_token = read_op_token(Some(&state), &cfg.mode).is_some();
    let connected = is_onepassword_ready(&state);
    let detail = if connected {
        if cfg.mode == "connect" {
            format!("Connected via Connect Server ({})", cfg.connect_host)
        } else if cfg.mode == "service_account" {
            "Connected via Service Account (`op` CLI)".to_string()
        } else {
            "Ready via local `op` CLI".to_string()
        }
    } else if cfg.mode == "connect" {
        "Enter Connect Server URL and bearer token".to_string()
    } else if !op_cli {
        "Install `op` CLI or switch to Connect Server mode".to_string()
    } else {
        "Enter a 1Password Service Account token".to_string()
    };

    Ok(Json(json!({
        "ok": true,
        "connected": connected,
        "mode": cfg.mode,
        "connect_host": cfg.connect_host,
        "default_vault": cfg.default_vault,
        "account": cfg.account,
        "tls_skip_verify": cfg.tls_skip_verify,
        "op_cli_installed": op_cli,
        "has_token": has_token,
        "detail": detail,
        "updated_at": cfg.updated_at,
    })))
}

pub async fn api_onepassword_configure(
    State(state): State<AppState>,
    Json(req): Json<ConfigureOnePasswordRequest>,
) -> ApiResult<Value> {
    let mut cfg = load_onepassword_config(&state);
    let old_connect_host = cfg.connect_host.clone();
    if let Some(m) = req.mode.as_deref().map(str::trim) {
        if matches!(m, "connect" | "service_account" | "desktop_cli") {
            cfg.mode = m.to_string();
        } else {
            return Err(api_err(
                StatusCode::BAD_REQUEST,
                "mode must be 'connect', 'service_account', or 'desktop_cli'",
            ));
        }
    }
    if let Some(h) = req.connect_host {
        let trimmed = h.trim().trim_end_matches('/').to_string();
        if !trimmed.is_empty() {
            crate::extensions::validate_outbound_http_url(&trimmed, &[])
                .map_err(|e| api_err(StatusCode::BAD_REQUEST, format!("invalid connect_host: {e}")))?;
        }
        cfg.connect_host = trimmed;
    }
    if let Some(v) = req.default_vault {
        let trimmed = v.trim();
        cfg.default_vault = if trimmed.is_empty() {
            "Private".to_string()
        } else {
            trimmed.to_string()
        };
    }
    if let Some(a) = req.account {
        cfg.account = a.trim().to_string();
    }
    if let Some(skip) = req.tls_skip_verify {
        cfg.tls_skip_verify = skip;
    }
    let origin_changed = crate::net_security::endpoint_origin_changed(
        Some(&old_connect_host),
        Some(&cfg.connect_host),
    );
    let provided_tok = req.token.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if origin_changed && provided_tok.is_none() {
        remove_provider_secret(&state, "onepassword", "token.secret");
    }
    if let Some(tok) = provided_tok {
        write_provider_secret(&state, "onepassword", "token.secret", tok)
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    }
    cfg.updated_at = Some(Utc::now().to_rfc3339());
    save_onepassword_config(&state, &cfg)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    // Verify connectivity live when credentials are present
    let vaults = match list_onepassword_vaults(&state).await {
        Ok(v) => v,
        Err(e) => {
            return Err(api_err(
                StatusCode::BAD_GATEWAY,
                format!("1Password verification failed: {e}"),
            ));
        }
    };

    Ok(Json(json!({
        "ok": true,
        "connected": true,
        "mode": cfg.mode,
        "connect_host": cfg.connect_host,
        "default_vault": cfg.default_vault,
        "vault_count": vaults.len(),
        "vaults": vaults,
    })))
}

pub async fn api_onepassword_test(
    State(state): State<AppState>,
    Json(req): Json<TestVaultRefRequest>,
) -> ApiResult<Value> {
    if let Some(r) = req
        .secret_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match resolve_onepassword_uri(Some(&state), r).await {
            Ok(val) => {
                return Ok(Json(json!({
                    "ok": true,
                    "resolved": true,
                    "length": val.len(),
                    "detail": format!("Resolved secret ({} chars)", val.len()),
                })));
            }
            Err(e) => return Err(api_err(StatusCode::BAD_GATEWAY, e)),
        }
    }
    match list_onepassword_vaults(&state).await {
        Ok(vaults) => Ok(Json(json!({
            "ok": true,
            "connected": true,
            "vault_count": vaults.len(),
            "detail": format!("Verified ({} vault(s) reachable)", vaults.len()),
        }))),
        Err(e) => Err(api_err(StatusCode::BAD_GATEWAY, e)),
    }
}

pub async fn api_onepassword_disconnect(State(state): State<AppState>) -> ApiResult<Value> {
    remove_provider_secret(&state, "onepassword", "token.secret");
    let mut cfg = OnePasswordConfig::default();
    cfg.updated_at = Some(Utc::now().to_rfc3339());
    save_onepassword_config(&state, &cfg)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(json!({ "ok": true, "connected": false })))
}

pub async fn api_onepassword_list_vaults(State(state): State<AppState>) -> ApiResult<Value> {
    match list_onepassword_vaults(&state).await {
        Ok(vaults) => Ok(Json(json!({ "ok": true, "vaults": vaults }))),
        Err(e) => Err(api_err(StatusCode::BAD_GATEWAY, e)),
    }
}

// ============================================================================
// HashiCorp Vault / OpenBao (Pure-Rust KV v2 & v1 HTTP API + CLI Fallback)
// ============================================================================

const HASHICORP_VAULT_CONFIG_KEY: &str = "hashicorp_vault_integration_config";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HashiCorpVaultConfig {
    /// Vault or OpenBao server URL (e.g. `https://vault.example.com:8200`).
    #[serde(default)]
    pub address: String,
    /// Optional Vault Enterprise / HCP namespace (`X-Vault-Namespace`).
    #[serde(default)]
    pub namespace: String,
    /// KV secrets engine mount path (default `"secret"`).
    #[serde(default = "default_hv_mount")]
    pub kv_mount: String,
    /// KV engine version (`2` default, or `1`).
    #[serde(default = "default_hv_kv_version")]
    pub kv_version: u8,
    /// Default path prefix under the KV mount for new secrets (default `"metrodeck"`).
    #[serde(default = "default_hv_prefix")]
    pub path_prefix: String,
    /// `"token"` (static/periodic token) or `"approle"` (Role ID + Secret ID login).
    #[serde(default = "default_hv_auth_method")]
    pub auth_method: String,
    /// AppRole auth mount path (default `"approle"`).
    #[serde(default = "default_hv_approle_mount")]
    pub approle_mount: String,
    /// Non-secret AppRole Role ID (used when `auth_method == "approle"`).
    #[serde(default)]
    pub role_id: String,
    /// Allow self-signed TLS certs on homelab Vault / OpenBao servers.
    #[serde(default)]
    pub tls_skip_verify: bool,
    #[serde(default)]
    pub updated_at: Option<String>,
}

fn default_hv_mount() -> String {
    "secret".to_string()
}

fn default_hv_kv_version() -> u8 {
    2
}

fn default_hv_prefix() -> String {
    "metrodeck".to_string()
}

fn default_hv_auth_method() -> String {
    "token".to_string()
}

fn default_hv_approle_mount() -> String {
    "approle".to_string()
}

impl Default for HashiCorpVaultConfig {
    fn default() -> Self {
        Self {
            address: String::new(),
            namespace: String::new(),
            kv_mount: default_hv_mount(),
            kv_version: default_hv_kv_version(),
            path_prefix: default_hv_prefix(),
            auth_method: default_hv_auth_method(),
            approle_mount: default_hv_approle_mount(),
            role_id: String::new(),
            tls_skip_verify: false,
            updated_at: None,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct ConfigureHashiCorpVaultRequest {
    #[serde(default)]
    pub address: Option<String>,
    #[serde(default)]
    pub namespace: Option<String>,
    #[serde(default)]
    pub kv_mount: Option<String>,
    #[serde(default)]
    pub kv_version: Option<u8>,
    #[serde(default)]
    pub path_prefix: Option<String>,
    #[serde(default)]
    pub auth_method: Option<String>,
    #[serde(default)]
    pub approle_mount: Option<String>,
    #[serde(default)]
    pub role_id: Option<String>,
    #[serde(default)]
    pub tls_skip_verify: Option<bool>,
    /// Vault token (`token` mode) or AppRole `secret_id` (`approle` mode) — saved strictly `0600`.
    #[serde(default)]
    pub token: Option<String>,
    /// Alias for `token` when configuring AppRole.
    #[serde(default)]
    pub secret_id: Option<String>,
}

pub fn load_hashicorp_vault_config(state: &AppState) -> HashiCorpVaultConfig {
    state
        .store
        .get_system_setting::<HashiCorpVaultConfig>(HASHICORP_VAULT_CONFIG_KEY)
        .ok()
        .flatten()
        .unwrap_or_default()
}

fn save_hashicorp_vault_config(
    state: &AppState,
    cfg: &HashiCorpVaultConfig,
) -> Result<(), String> {
    state
        .store
        .set_system_setting(HASHICORP_VAULT_CONFIG_KEY, cfg)
        .map_err(|e| e.to_string())
}

fn resolved_hv_address(state: Option<&AppState>) -> Option<String> {
    if let Some(st) = state {
        let cfg = load_hashicorp_vault_config(st);
        let addr = cfg.address.trim().trim_end_matches('/');
        if !addr.is_empty() {
            return Some(addr.to_string());
        }
    }
    std::env::var("VAULT_ADDR")
        .or_else(|_| std::env::var("BAO_ADDR"))
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
}

fn resolved_hv_namespace(state: Option<&AppState>) -> Option<String> {
    if let Some(st) = state {
        let cfg = load_hashicorp_vault_config(st);
        let ns = cfg.namespace.trim();
        if !ns.is_empty() {
            return Some(ns.to_string());
        }
    }
    std::env::var("VAULT_NAMESPACE")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn resolved_hv_secret(state: Option<&AppState>) -> Option<String> {
    if let Some(st) = state {
        if let Some(tok) = read_provider_secret(st, "hashicorp-vault", "token.secret") {
            return Some(tok);
        }
    }
    std::env::var("VAULT_TOKEN")
        .or_else(|_| std::env::var("BAO_TOKEN"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn is_hashicorp_vault_ready(state: &AppState) -> bool {
    let cfg = load_hashicorp_vault_config(state);
    let has_http = resolved_hv_address(Some(state)).is_some()
        && resolved_hv_secret(Some(state)).is_some()
        && (cfg.auth_method != "approle" || !cfg.role_id.trim().is_empty());
    has_http || cli_available("vault") || cli_available("bao")
}

pub fn is_hashicorp_vault_http_configured(state: &AppState) -> bool {
    let cfg = load_hashicorp_vault_config(state);
    !cfg.address.trim().is_empty()
        && read_provider_secret(state, "hashicorp-vault", "token.secret").is_some()
        && (cfg.auth_method != "approle" || !cfg.role_id.trim().is_empty())
}

fn apply_hv_headers(
    mut req: reqwest::RequestBuilder,
    token: Option<&str>,
    namespace: Option<&str>,
) -> reqwest::RequestBuilder {
    if let Some(t) = token.map(str::trim).filter(|s| !s.is_empty()) {
        req = req.header("X-Vault-Token", t);
    }
    if let Some(ns) = namespace.map(str::trim).filter(|s| !s.is_empty()) {
        req = req.header("X-Vault-Namespace", ns);
    }
    req
}

async fn obtain_hv_client_token(
    client: &reqwest::Client,
    addr: &str,
    cfg: &HashiCorpVaultConfig,
    secret: &str,
    namespace: Option<&str>,
) -> Result<String, String> {
    if cfg.auth_method == "approle" {
        let mount = cfg.approle_mount.trim().trim_matches('/');
        let mount = if mount.is_empty() { "approle" } else { mount };
        let url = format!("{}/v1/auth/{mount}/login", addr.trim_end_matches('/'));
        let resp = apply_hv_headers(
            client.post(&url).json(&json!({
                "role_id": cfg.role_id.trim(),
                "secret_id": secret.trim(),
            })),
            None,
            namespace,
        )
        .send()
        .await
        .map_err(|e| format!("Vault AppRole login failed: {e}"))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format!("Vault AppRole login HTTP {status}: {text}"));
        }
        let body: Value = serde_json::from_str(&text)
            .map_err(|e| format!("Vault AppRole login invalid JSON: {e}"))?;
        return body
            .get("auth")
            .and_then(|a| a.get("client_token"))
            .and_then(|t| t.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from)
            .ok_or_else(|| "Vault AppRole login response missing auth.client_token".to_string());
    }
    Ok(secret.trim().to_string())
}

fn split_vault_mount_and_subpath(raw_path: &str, default_mount: &str) -> (String, String) {
    let cleaned = raw_path.trim().trim_matches('/');
    let mount = default_mount.trim().trim_matches('/');
    let mount = if mount.is_empty() { "secret" } else { mount };
    if let Some(rest) = cleaned.strip_prefix(&format!("{mount}/")) {
        return (mount.to_string(), rest.trim_matches('/').to_string());
    }
    if let Some((first, rest)) = cleaned.split_once('/') {
        return (first.to_string(), rest.trim_matches('/').to_string());
    }
    (mount.to_string(), cleaned.to_string())
}

async fn hv_http_read_field(
    client: &reqwest::Client,
    addr: &str,
    token: &str,
    namespace: Option<&str>,
    kv_version: u8,
    mount: &str,
    subpath: &str,
    field: &str,
) -> Result<String, String> {
    let mount = validate_vault_path_segments(mount, "mount", false)?;
    let subpath = validate_vault_path_segments(subpath, "subpath", true)?;
    let base = addr.trim_end_matches('/');
    if kv_version != 1 {
        let url_v2 = format!("{base}/v1/{mount}/data/{subpath}");
        let resp = apply_hv_headers(client.get(&url_v2), Some(token), namespace)
            .send()
            .await
            .map_err(|e| format!("Vault KV v2 GET failed: {e}"))?;
        if resp.status().is_success() {
            let body: Value = resp
                .json()
                .await
                .map_err(|e| format!("Vault KV v2 invalid JSON: {e}"))?;
            let val = body
                .get("data")
                .and_then(|d| d.get("data"))
                .and_then(|d| d.get(field))
                .and_then(|v| {
                    v.as_str()
                        .map(String::from)
                        .or_else(|| Some(v.to_string()))
                })
                .ok_or_else(|| {
                    format!("Field '{field}' not found at Vault path '{mount}/{subpath}'")
                })?;
            return Ok(val);
        }
        // If 404 on v2 endpoint, fall through to try KV v1 cleanly
        if resp.status() != StatusCode::NOT_FOUND {
            let st = resp.status();
            let txt = resp.text().await.unwrap_or_default();
            return Err(format!("Vault HTTP {st}: {txt}"));
        }
    }

    let url_v1 = format!("{base}/v1/{mount}/{subpath}");
    let resp = apply_hv_headers(client.get(&url_v1), Some(token), namespace)
        .send()
        .await
        .map_err(|e| format!("Vault KV v1 GET failed: {e}"))?;
    let st = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !st.is_success() {
        return Err(format!(
            "Vault secret '{mount}/{subpath}' HTTP {st}: {text}"
        ));
    }
    let body: Value =
        serde_json::from_str(&text).map_err(|e| format!("Vault KV v1 invalid JSON: {e}"))?;
    let val = body
        .get("data")
        .and_then(|d| d.get(field))
        .and_then(|v| {
            v.as_str()
                .map(String::from)
                .or_else(|| Some(v.to_string()))
        })
        .ok_or_else(|| format!("Field '{field}' not found at Vault path '{mount}/{subpath}'"))?;
    Ok(val)
}

async fn hv_http_write_field(
    client: &reqwest::Client,
    addr: &str,
    token: &str,
    namespace: Option<&str>,
    kv_version: u8,
    mount: &str,
    subpath: &str,
    field: &str,
    value: &str,
) -> Result<(), String> {
    let mount = validate_vault_path_segments(mount, "mount", false)?;
    let subpath = validate_vault_path_segments(subpath, "subpath", true)?;
    let base = addr.trim_end_matches('/');
    if kv_version != 1 {
        let url_v2 = format!("{base}/v1/{mount}/data/{subpath}");
        // Read-modify-write so sibling fields at the same KV v2 path are never clobbered.
        let mut data_map = Map::new();
        if let Ok(existing_resp) =
            apply_hv_headers(client.get(&url_v2), Some(token), namespace)
                .send()
                .await
        {
            if existing_resp.status().is_success() {
                if let Ok(existing_json) = existing_resp.json::<Value>().await {
                    if let Some(obj) = existing_json
                        .get("data")
                        .and_then(|d| d.get("data"))
                        .and_then(|d| d.as_object())
                    {
                        data_map = obj.clone();
                    }
                }
            }
        }
        data_map.insert(field.to_string(), Value::String(value.to_string()));
        let resp = apply_hv_headers(
            client.post(&url_v2).json(&json!({ "data": data_map })),
            Some(token),
            namespace,
        )
        .send()
        .await
        .map_err(|e| format!("Vault KV v2 write failed: {e}"))?;
        let st = resp.status();
        if !st.is_success() {
            let txt = resp.text().await.unwrap_or_default();
            return Err(format!("Vault KV v2 write HTTP {st}: {txt}"));
        }
        return Ok(());
    }

    let url_v1 = format!("{base}/v1/{mount}/{subpath}");
    let mut data_map = Map::new();
    if let Ok(existing_resp) =
        apply_hv_headers(client.get(&url_v1), Some(token), namespace)
            .send()
            .await
    {
        if existing_resp.status().is_success() {
            if let Ok(existing_json) = existing_resp.json::<Value>().await {
                if let Some(obj) = existing_json.get("data").and_then(|d| d.as_object()) {
                    data_map = obj.clone();
                }
            }
        }
    }
    data_map.insert(field.to_string(), Value::String(value.to_string()));
    let resp = apply_hv_headers(
        client.post(&url_v1).json(&Value::Object(data_map)),
        Some(token),
        namespace,
    )
    .send()
    .await
    .map_err(|e| format!("Vault KV v1 write failed: {e}"))?;
    let st = resp.status();
    if !st.is_success() {
        let txt = resp.text().await.unwrap_or_default();
        return Err(format!("Vault KV v1 write HTTP {st}: {txt}"));
    }
    Ok(())
}

pub async fn resolve_hashicorp_vault_uri(
    state: Option<&AppState>,
    raw_ref: &str,
) -> Result<String, String> {
    let stripped = raw_ref
        .trim()
        .strip_prefix("vault://")
        .unwrap_or(raw_ref.trim());
    let (path, field) = stripped.split_once('#').ok_or_else(|| {
        "HashiCorp Vault / OpenBao ref must include '#<field>' (e.g. vault://secret/metrodeck/api#value)"
            .to_string()
    })?;
    let path = path.trim();
    let field = field.trim();

    if let (Some(addr), Some(secret)) = (resolved_hv_address(state), resolved_hv_secret(state)) {
        let cfg = state.map(load_hashicorp_vault_config).unwrap_or_default();
        let ns = resolved_hv_namespace(state);
        let client = build_http_client(cfg.tls_skip_verify)?;
        let token =
            obtain_hv_client_token(&client, &addr, &cfg, &secret, ns.as_deref()).await?;
        let (mount, subpath) = split_vault_mount_and_subpath(path, &cfg.kv_mount);
        return hv_http_read_field(
            &client,
            &addr,
            &token,
            ns.as_deref(),
            cfg.kv_version,
            &mount,
            &subpath,
            field,
        )
        .await;
    }

    let field_arg = format!("-field={field}");
    run_vault_or_openbao_kv_get(&field_arg, path).await
}

pub async fn write_hashicorp_vault_secret(
    state: &AppState,
    clean_name: &str,
    value: &str,
    target_opt: Option<&str>,
) -> Result<String, String> {
    let cfg = load_hashicorp_vault_config(state);
    let mount = cfg.kv_mount.trim().trim_matches('/');
    let mount = if mount.is_empty() { "secret" } else { mount };
    let prefix = cfg.path_prefix.trim().trim_matches('/');
    let prefix = if prefix.is_empty() {
        "metrodeck"
    } else {
        prefix
    };
    let slug = slug_for_vault_key(clean_name).to_ascii_lowercase();

    let (full_path, field) = match target_opt
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_start_matches("vault://"))
    {
        Some(spec) if spec.contains('#') => {
            let (p, f) = spec.split_once('#').unwrap();
            (p.trim().trim_matches('/').to_string(), f.trim().to_string())
        }
        Some(spec) => {
            // Treat target without `#field` as a custom mount/prefix directory
            let base = spec.trim_matches('/');
            (format!("{base}/{slug}"), "value".to_string())
        }
        None => (format!("{mount}/{prefix}/{slug}"), "value".to_string()),
    };

    if let (Some(addr), Some(secret)) = (
        resolved_hv_address(Some(state)),
        resolved_hv_secret(Some(state)),
    ) {
        let ns = resolved_hv_namespace(Some(state));
        let client = build_http_client(cfg.tls_skip_verify)?;
        let token =
            obtain_hv_client_token(&client, &addr, &cfg, &secret, ns.as_deref()).await?;
        let (eff_mount, subpath) = split_vault_mount_and_subpath(&full_path, mount);
        hv_http_write_field(
            &client,
            &addr,
            &token,
            ns.as_deref(),
            cfg.kv_version,
            &eff_mount,
            &subpath,
            &field,
            value,
        )
        .await?;
        return Ok(format!("vault://{eff_mount}/{subpath}#{field}"));
    }

    // Fallback to `vault` / `bao` CLI — pass payload as JSON over stdin (`-`) to eliminate
    // argv secret leaks and Vault's `@file` local-file read syntax.
    let bin = if cli_available("vault") {
        "vault"
    } else if cli_available("bao") {
        "bao"
    } else {
        return Err(
            "HashiCorp Vault is not configured (set address & token, or install `vault`/`bao` CLI)"
                .into(),
        );
    };
    let mut payload_map = Map::new();
    payload_map.insert(field.clone(), Value::String(value.to_string()));
    let payload_bytes = serde_json::to_vec(&Value::Object(payload_map))
        .map_err(|e| format!("failed to serialize Vault payload: {e}"))?;
    let mut child = Command::new(bin)
        .args(["kv", "put", &full_path, "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to invoke `{bin}`: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        use tokio::io::AsyncWriteExt as _;
        stdin
            .write_all(&payload_bytes)
            .await
            .map_err(|e| format!("Failed writing secret JSON to `{bin}` stdin: {e}"))?;
        let _ = stdin.shutdown().await;
    }
    let output = tokio::time::timeout(Duration::from_secs(15), child.wait_with_output())
        .await
        .map_err(|_| format!("`{bin} kv put` timed out"))?
        .map_err(|e| format!("Failed waiting on `{bin}`: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(format!("`{bin} kv put` failed: {stderr}"));
    }
    Ok(format!("vault://{full_path}#{field}"))
}

async fn hv_verify_connection(state: &AppState) -> Result<Value, String> {
    let cfg = load_hashicorp_vault_config(state);
    let addr = resolved_hv_address(Some(state))
        .ok_or_else(|| "HashiCorp Vault address is not configured".to_string())?;
    let secret = resolved_hv_secret(Some(state))
        .ok_or_else(|| "HashiCorp Vault token / secret_id is not configured".to_string())?;
    let ns = resolved_hv_namespace(Some(state));
    let client = build_http_client(cfg.tls_skip_verify)?;
    let token = obtain_hv_client_token(&client, &addr, &cfg, &secret, ns.as_deref()).await?;

    let lookup_url = format!("{}/v1/auth/token/lookup-self", addr.trim_end_matches('/'));
    let resp = apply_hv_headers(client.get(&lookup_url), Some(&token), ns.as_deref())
        .send()
        .await
        .map_err(|e| format!("Vault token lookup failed: {e}"))?;
    let st = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !st.is_success() {
        return Err(format!("Vault auth check HTTP {st}: {text}"));
    }
    let body: Value =
        serde_json::from_str(&text).map_err(|e| format!("Vault lookup invalid JSON: {e}"))?;
    let data = body.get("data").cloned().unwrap_or(Value::Null);
    Ok(json!({
        "display_name": data.get("display_name").and_then(|x| x.as_str()).unwrap_or("token"),
        "policies": data.get("policies").cloned().unwrap_or(json!([])),
        "ttl": data.get("ttl").and_then(|x| x.as_u64()).unwrap_or(0),
    }))
}

pub async fn list_hashicorp_vault_secrets(state: &AppState) -> Result<Vec<Value>, String> {
    let cfg = load_hashicorp_vault_config(state);
    let addr = resolved_hv_address(Some(state))
        .ok_or_else(|| "HashiCorp Vault address is not configured".to_string())?;
    let secret = resolved_hv_secret(Some(state))
        .ok_or_else(|| "HashiCorp Vault token is not configured".to_string())?;
    let ns = resolved_hv_namespace(Some(state));
    let client = build_http_client(cfg.tls_skip_verify)?;
    let token = obtain_hv_client_token(&client, &addr, &cfg, &secret, ns.as_deref()).await?;

    let mount = cfg.kv_mount.trim().trim_matches('/');
    let mount = if mount.is_empty() { "secret" } else { mount };
    let prefix = cfg.path_prefix.trim().trim_matches('/');
    let url = if cfg.kv_version != 1 {
        if prefix.is_empty() {
            format!("{}/v1/{mount}/metadata?list=true", addr.trim_end_matches('/'))
        } else {
            format!(
                "{}/v1/{mount}/metadata/{prefix}?list=true",
                addr.trim_end_matches('/')
            )
        }
    } else if prefix.is_empty() {
        format!("{}/v1/{mount}?list=true", addr.trim_end_matches('/'))
    } else {
        format!(
            "{}/v1/{mount}/{prefix}?list=true",
            addr.trim_end_matches('/')
        )
    };

    let resp = apply_hv_headers(client.get(&url), Some(&token), ns.as_deref())
        .send()
        .await
        .map_err(|e| format!("Vault list failed: {e}"))?;
    if resp.status() == StatusCode::NOT_FOUND {
        return Ok(vec![]);
    }
    let st = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !st.is_success() {
        return Err(format!("Vault list HTTP {st}: {text}"));
    }
    let body: Value =
        serde_json::from_str(&text).map_err(|e| format!("Vault list invalid JSON: {e}"))?;
    let keys = body
        .get("data")
        .and_then(|d| d.get("keys"))
        .and_then(|k| k.as_array())
        .cloned()
        .unwrap_or_default();

    Ok(keys
        .into_iter()
        .filter_map(|k| k.as_str().map(String::from))
        .map(|k| {
            let full_path = if prefix.is_empty() {
                format!("{mount}/{k}")
            } else {
                format!("{mount}/{prefix}/{k}")
            };
            json!({
                "key": k,
                "path": full_path,
                "ref": format!("vault://{full_path}#value"),
            })
        })
        .collect())
}

pub async fn api_hashicorp_vault_status(State(state): State<AppState>) -> ApiResult<Value> {
    let cfg = load_hashicorp_vault_config(&state);
    let cli_ok = cli_available("vault") || cli_available("bao");
    let has_token = resolved_hv_secret(Some(&state)).is_some();
    let http_configured = is_hashicorp_vault_http_configured(&state);
    let connected = http_configured
        || (resolved_hv_address(Some(&state)).is_some() && has_token)
        || cli_ok;

    let detail = if http_configured {
        let ns_note = if cfg.namespace.is_empty() {
            String::new()
        } else {
            format!(" · ns {}", cfg.namespace)
        };
        format!(
            "HTTP API ({}) · KV v{} mount `{}`{}",
            cfg.address, cfg.kv_version, cfg.kv_mount, ns_note
        )
    } else if cli_ok {
        "Ready via local `vault`/`bao` CLI (or configure HTTP API)".to_string()
    } else {
        "Enter Vault / OpenBao server URL and token (no CLI required)".to_string()
    };

    Ok(Json(json!({
        "ok": true,
        "connected": http_configured,
        "cli_fallback_ready": cli_ok,
        "ready": connected,
        "address": cfg.address,
        "namespace": cfg.namespace,
        "kv_mount": cfg.kv_mount,
        "kv_version": cfg.kv_version,
        "path_prefix": cfg.path_prefix,
        "auth_method": cfg.auth_method,
        "approle_mount": cfg.approle_mount,
        "role_id": cfg.role_id,
        "tls_skip_verify": cfg.tls_skip_verify,
        "has_token": has_token,
        "detail": detail,
        "updated_at": cfg.updated_at,
    })))
}

pub async fn api_hashicorp_vault_configure(
    State(state): State<AppState>,
    Json(req): Json<ConfigureHashiCorpVaultRequest>,
) -> ApiResult<Value> {
    let mut cfg = load_hashicorp_vault_config(&state);
    let old_address = cfg.address.clone();
    if let Some(a) = req.address {
        cfg.address = a.trim().trim_end_matches('/').to_string();
    }
    if cfg.address.is_empty() {
        return Err(api_err(
            StatusCode::BAD_REQUEST,
            "Vault / OpenBao server address (e.g. https://vault.example.com:8200) is required",
        ));
    }
    crate::extensions::validate_outbound_http_url(&cfg.address, &[])
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, format!("invalid Vault address: {e}")))?;
    if let Some(ns) = req.namespace {
        cfg.namespace = ns.trim().to_string();
    }
    if let Some(m) = req.kv_mount {
        let trimmed = m.trim().trim_matches('/');
        if trimmed.is_empty() {
            cfg.kv_mount = "secret".to_string();
        } else {
            let valid = crate::net_security::validate_url_subpath("kv_mount", trimmed)
                .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
            cfg.kv_mount = valid.to_string();
        }
    }
    if let Some(v) = req.kv_version {
        cfg.kv_version = if v == 1 { 1 } else { 2 };
    }
    if let Some(p) = req.path_prefix {
        let trimmed = p.trim().trim_matches('/');
        if trimmed.is_empty() {
            cfg.path_prefix = String::new();
        } else {
            let valid = crate::net_security::validate_url_subpath("path_prefix", trimmed)
                .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
            cfg.path_prefix = valid.to_string();
        }
    }
    if let Some(m) = req.auth_method.as_deref().map(str::trim) {
        if matches!(m, "token" | "approle") {
            cfg.auth_method = m.to_string();
        } else {
            return Err(api_err(
                StatusCode::BAD_REQUEST,
                "auth_method must be 'token' or 'approle'",
            ));
        }
    }
    if let Some(am) = req.approle_mount {
        let trimmed = am.trim().trim_matches('/');
        if trimmed.is_empty() {
            cfg.approle_mount = "approle".to_string();
        } else {
            let valid = crate::net_security::validate_url_subpath("approle_mount", trimmed)
                .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
            cfg.approle_mount = valid.to_string();
        }
    }
    if let Some(rid) = req.role_id {
        cfg.role_id = rid.trim().to_string();
    }
    if let Some(skip) = req.tls_skip_verify {
        cfg.tls_skip_verify = skip;
    }

    let origin_changed = crate::net_security::endpoint_origin_changed(
        Some(&old_address),
        Some(&cfg.address),
    );
    let provided_secret = req
        .token
        .as_deref()
        .or(req.secret_id.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if origin_changed && provided_secret.is_none() {
        remove_provider_secret(&state, "hashicorp-vault", "token.secret");
    }
    if let Some(sec) = provided_secret {
        write_provider_secret(&state, "hashicorp-vault", "token.secret", sec)
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    }

    cfg.updated_at = Some(Utc::now().to_rfc3339());
    save_hashicorp_vault_config(&state, &cfg)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let info = match hv_verify_connection(&state).await {
        Ok(i) => i,
        Err(e) => {
            return Err(api_err(
                StatusCode::BAD_GATEWAY,
                format!("HashiCorp Vault verification failed: {e}"),
            ));
        }
    };

    Ok(Json(json!({
        "ok": true,
        "connected": true,
        "address": cfg.address,
        "namespace": cfg.namespace,
        "kv_mount": cfg.kv_mount,
        "kv_version": cfg.kv_version,
        "path_prefix": cfg.path_prefix,
        "auth_method": cfg.auth_method,
        "token_info": info,
    })))
}

pub async fn api_hashicorp_vault_test(
    State(state): State<AppState>,
    Json(req): Json<TestVaultRefRequest>,
) -> ApiResult<Value> {
    if let Some(r) = req
        .secret_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match resolve_hashicorp_vault_uri(Some(&state), r).await {
            Ok(val) => {
                return Ok(Json(json!({
                    "ok": true,
                    "resolved": true,
                    "length": val.len(),
                    "detail": format!("Resolved secret ({} chars)", val.len()),
                })));
            }
            Err(e) => return Err(api_err(StatusCode::BAD_GATEWAY, e)),
        }
    }
    match hv_verify_connection(&state).await {
        Ok(info) => Ok(Json(json!({
            "ok": true,
            "connected": true,
            "token_info": info,
            "detail": format!(
                "Verified ({})",
                info.get("display_name").and_then(|x| x.as_str()).unwrap_or("token")
            ),
        }))),
        Err(e) => Err(api_err(StatusCode::BAD_GATEWAY, e)),
    }
}

pub async fn api_hashicorp_vault_disconnect(State(state): State<AppState>) -> ApiResult<Value> {
    remove_provider_secret(&state, "hashicorp-vault", "token.secret");
    let mut cfg = HashiCorpVaultConfig::default();
    cfg.updated_at = Some(Utc::now().to_rfc3339());
    save_hashicorp_vault_config(&state, &cfg)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(json!({ "ok": true, "connected": false })))
}

pub async fn api_hashicorp_vault_list_secrets(State(state): State<AppState>) -> ApiResult<Value> {
    match list_hashicorp_vault_secrets(&state).await {
        Ok(secrets) => Ok(Json(json!({ "ok": true, "secrets": secrets }))),
        Err(e) => Err(api_err(StatusCode::BAD_GATEWAY, e)),
    }
}

#[cfg(test)]
mod round2_security_tests {
    use super::*;

    #[test]
    fn vault_path_segments_reject_traversal_and_query_injection() {
        assert_eq!(validate_vault_path_segments("secret", "mount", false).unwrap(), "secret");
        assert_eq!(
            validate_vault_path_segments("app/prod/db", "subpath", true).unwrap(),
            "app/prod/db"
        );
        assert!(validate_vault_path_segments("../sys", "mount", false).is_err());
        assert!(validate_vault_path_segments("a/b", "mount", false).is_err());
        assert!(validate_vault_path_segments("app/../sys/raw", "subpath", true).is_err());
        assert!(validate_vault_path_segments("app/db?list=true", "subpath", true).is_err());
        assert!(validate_vault_path_segments("app/db\nX-Inject: 1", "subpath", true).is_err());
    }
}
