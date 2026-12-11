//! Project & Cross-Project Secrets Vault, External Secret Manager Resolvers
//! (`op://`, `bw://`, `vault://`, `infisical://`, `env://`), and Optional E2EE `vault.enc` Backup.
//!
//! Security boundary:
//! - Metadata (`ProjectSecretSpec`, including non-secret `external_ref` pointers and
//!   `shared_with_projects` grants) lives in SQLite and `portable/secrets/`.
//! - Raw secret values for `SecretSource::LocalVault` live strictly in `data/vault/project-secrets/`
//!   (`0600`) and are NEVER returned over HTTP or exported in plaintext.
//! - `HostBrokerOnly` & `SshAgentForward` secrets (e.g. VM SSH private keys) NEVER enter agent env.
//! - Optional E2EE backup (`vault.enc`) encrypts local Vault secrets client-side using
//!   PBKDF2-HMAC-SHA256 (210,000 rounds) + ChaCha20-Poly1305 AEAD (`ring`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use metrodeck_protocol::{
    CreateProjectSecretRequest, ExportEncryptedVaultRequest, ImportEncryptedVaultRequest,
    ProjectSecretSpec, SecretInjectionMode, SecretKind, SecretSource, SyncTier,
    UpdateProjectSecretRequest,
};
use metrodeck_vault::{
    merge_envelopes, EncryptedVaultArchive, EncryptedVaultEntry, FilesystemEnvelopeTransport,
    PassphraseArgon2Provider, PeerHttpEnvelopeTransport, VaultAuditEvent, VaultCryptoProvider,
    VaultSyncTransport,
};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::Json;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::process::Command;
use uuid::Uuid;

use crate::infra_registry::vault_root_dir;
use crate::state::AppState;
use crate::storage_sync::default_portable_dir;

type ApiResult<T> = Result<Json<T>, (StatusCode, Json<Value>)>;

fn api_err(code: StatusCode, msg: impl Into<String>) -> (StatusCode, Json<Value>) {
    (code, Json(json!({ "ok": false, "error": msg.into() })))
}

fn sanitize_seg(raw: &str) -> String {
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

fn project_secret_vault_path(state: &AppState, secret_id: &str) -> PathBuf {
    vault_root_dir(state)
        .join("project-secrets")
        .join(format!("{}.secret", sanitize_seg(secret_id)))
}

fn save_local_secret_value(state: &AppState, secret_id: &str, value: &str) -> Result<(), String> {
    let path = project_secret_vault_path(state, secret_id);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("mkdir secret vault failed: {e}"))?;
    }
    std::fs::write(&path, value).map_err(|e| format!("write secret vault failed: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn load_local_secret_value(state: &AppState, secret_id: &str) -> Option<String> {
    std::fs::read_to_string(project_secret_vault_path(state, secret_id))
        .ok()
        .filter(|s| !s.is_empty())
}

pub(crate) fn delete_local_secret_value(state: &AppState, secret_id: &str) {
    let _ = std::fs::remove_file(project_secret_vault_path(state, secret_id));
}

pub fn hydrate_secret_status(state: &AppState, mut spec: ProjectSecretSpec) -> ProjectSecretSpec {
    spec.is_set = match spec.source {
        SecretSource::LocalVault => load_local_secret_value(state, &spec.id).is_some(),
        SecretSource::Bitwarden => {
            let ext = spec.external_ref.as_deref().map(str::trim).unwrap_or("");
            if ext.is_empty() {
                false
            } else if ext.starts_with("bws://") {
                read_bws_token_env_or_vault(Some(state)).is_some()
            } else if ext.starts_with("bw://") {
                read_bw_session_env_or_vault(Some(state)).is_some()
            } else {
                read_bws_token_env_or_vault(Some(state)).is_some()
                    || read_bw_session_env_or_vault(Some(state)).is_some()
            }
        }
        _ => spec
            .external_ref
            .as_deref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false),
    };
    spec
}

pub fn is_secret_accessible_to_project(spec: &ProjectSecretSpec, project_id: &str) -> bool {
    spec.owner_project_id.is_none()
        || spec.owner_project_id.as_deref() == Some(project_id)
        || spec.shared_with_projects.iter().any(|p| p == project_id)
}

pub(crate) fn cli_available(bin: &str) -> bool {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if dir.join(bin).exists() {
                return true;
            }
        }
    }
    false
}

fn resolve_bw_binary(state: Option<&AppState>) -> Option<PathBuf> {
    let isolated = if let Some(st) = state {
        st.config
            .credentials_dir
            .join("bitwarden")
            .join("cli")
            .join("node_modules")
            .join(".bin")
            .join("bw")
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join("data")
            .join("credentials")
            .join("bitwarden")
            .join("cli")
            .join("node_modules")
            .join(".bin")
            .join("bw")
    };
    if isolated.is_file() {
        return Some(isolated);
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("bw");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn resolve_bws_binary(state: Option<&AppState>) -> Option<PathBuf> {
    let isolated = if let Some(st) = state {
        st.config
            .credentials_dir
            .join("bitwarden")
            .join("bin")
            .join("bws")
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join("data")
            .join("credentials")
            .join("bitwarden")
            .join("bin")
            .join("bws")
    };
    if isolated.is_file() {
        return Some(isolated);
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("bws");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

async fn ensure_bws_installed(state: &AppState) -> Result<PathBuf, String> {
    if let Some(existing) = resolve_bws_binary(Some(state)) {
        return Ok(existing);
    }
    let arch_triple = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        (os, arch) => {
            return Err(format!(
                "Automatic bws download is not mapped for {os}/{arch} — install bws manually from github.com/bitwarden/sdk-sm/releases"
            ));
        }
    };

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .user_agent("metrodeck")
        .dns_resolver(std::sync::Arc::new(
            crate::net_security::SsrfBlockingResolver::remote(),
        ))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 {
                return attempt.error("too many redirects");
            }
            if let Err(reason) =
                crate::extensions::validate_outbound_remote_http_url(attempt.url().as_str(), &[])
            {
                return attempt.error(format!("blocked unsafe redirect: {reason}"));
            }
            attempt.follow()
        }))
        .build()
        .map_err(|e| e.to_string())?;

    let releases: Vec<Value> = client
        .get("https://api.github.com/repos/bitwarden/sdk-sm/releases?per_page=15")
        .send()
        .await
        .map_err(|e| format!("Failed to query bitwarden/sdk-sm releases: {e}"))?
        .json()
        .await
        .map_err(|e| format!("Failed to parse GitHub releases JSON: {e}"))?;

    let mut download_url: Option<String> = None;
    for rel in releases {
        let tag = rel.get("tag_name").and_then(|v| v.as_str()).unwrap_or("");
        if !tag.starts_with("bws-") {
            continue;
        }
        if let Some(assets) = rel.get("assets").and_then(|a| a.as_array()) {
            for asset in assets {
                let name = asset.get("name").and_then(|v| v.as_str()).unwrap_or("");
                if name.contains(arch_triple) && name.ends_with(".zip") {
                    if let Some(url) = asset.get("browser_download_url").and_then(|v| v.as_str()) {
                        download_url = Some(url.to_string());
                        break;
                    }
                }
            }
        }
        if download_url.is_some() {
            break;
        }
    }

    let url = download_url.ok_or_else(|| {
        format!("Could not find a bws release asset for {arch_triple} on bitwarden/sdk-sm")
    })?;

    crate::extensions::validate_outbound_remote_http_url(&url, &[])
        .map_err(|e| format!("Blocked unsafe bws release URL: {e}"))?;
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Failed to download bws archive: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "Failed to download bws archive: HTTP {}",
            resp.status()
        ));
    }
    const MAX_BWS_ARCHIVE_BYTES: usize = 128 * 1024 * 1024;
    let bytes = crate::net_security::read_bounded_response_bytes(resp, MAX_BWS_ARCHIVE_BYTES)
        .await
        .map_err(|e| format!("Failed to read bws archive bytes: {e}"))?;

    let bin_dir = state.config.credentials_dir.join("bitwarden").join("bin");
    std::fs::create_dir_all(&bin_dir)
        .map_err(|e| format!("mkdir {} failed: {e}", bin_dir.display()))?;
    let tmp_extract = bin_dir.join(format!("bws-extract-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&tmp_extract)
        .map_err(|e| format!("mkdir {} failed: {e}", tmp_extract.display()))?;
    let zip_path = tmp_extract.join("bws-download.zip");
    std::fs::write(&zip_path, &bytes).map_err(|e| format!("write zip failed: {e}"))?;

    let extract_res = {
        let bytes_owned = bytes;
        let zp = zip_path.clone();
        let td = tmp_extract.clone();
        tokio::task::spawn_blocking(move || {
            crate::net_security::safe_extract_zip(&bytes_owned, &zp, &td, 128 * 1024 * 1024)
        })
        .await
        .map_err(|e| format!("bws extract task failed: {e}"))
        .and_then(|r| r)
    };
    let extracted_bin = tmp_extract.join("bws");
    let target_bin = bin_dir.join("bws");
    if extract_res.is_ok() && extracted_bin.is_file() {
        let _ = std::fs::rename(&extracted_bin, &target_bin)
            .or_else(|_| std::fs::copy(&extracted_bin, &target_bin).map(|_| ()));
    }
    let _ = std::fs::remove_dir_all(&tmp_extract);

    extract_res.map_err(|e| format!("Failed to safely extract `bws` archive: {e}"))?;
    if !target_bin.is_file() {
        return Err("Failed to extract `bws` binary from downloaded zip (install `unzip` or place `bws` in PATH)".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&target_bin, std::fs::Permissions::from_mode(0o755));
    }
    Ok(target_bin)
}

pub fn detect_external_secret_clis() -> Value {
    let bw_ok = resolve_bw_binary(None).is_some();
    let bws_ok = resolve_bws_binary(None).is_some();
    json!({
        "one_password": cli_available("op"),
        "bitwarden": bw_ok || bws_ok,
        "bitwarden_bw": bw_ok,
        "bitwarden_bws": bws_ok,
        "hashicorp_vault": cli_available("vault"),
        "infisical": cli_available("infisical"),
    })
}

// ============================================================================
// Bitwarden / Vaultwarden Integration Config & Vaulted Session/BWS Token
// ============================================================================

const BITWARDEN_CONFIG_KEY: &str = "bitwarden_integration_config";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BitwardenIntegrationConfig {
    /// `"vault"` (Bitwarden / Vaultwarden `bw` CLI -> `bw://`) or `"secrets_manager"` (`bws` CLI -> `bws://`)
    #[serde(default = "default_bw_mode")]
    pub mode: String,
    /// Server URL (defaults to `https://vault.bitwarden.com`; supports self-hosted Vaultwarden).
    #[serde(default = "default_bw_server_url")]
    pub server_url: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
}

fn default_bw_mode() -> String {
    "secrets_manager".to_string()
}

fn default_bw_server_url() -> String {
    "https://vault.bitwarden.com".to_string()
}

impl Default for BitwardenIntegrationConfig {
    fn default() -> Self {
        Self {
            mode: default_bw_mode(),
            server_url: default_bw_server_url(),
            email: None,
            updated_at: None,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct ConfigureBitwardenRequest {
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub server_url: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    /// Optional Bitwarden Personal API Key (`user.xxxx`) — saved strictly in local `0600` vault.
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub client_secret: Option<String>,
    /// Optional pre-unlocked `BW_SESSION` token — saved strictly in local `0600` vault.
    #[serde(default)]
    pub session_key: Option<String>,
    /// Optional Bitwarden Secrets Manager (`bws`) Machine Account Access Token — saved strictly in local `0600` vault.
    #[serde(default)]
    pub bws_access_token: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UnlockBitwardenRequest {
    #[serde(default)]
    pub master_password: Option<String>,
    #[serde(default)]
    pub session_key: Option<String>,
    /// Optional 6-digit TOTP authenticator code when signing in with email + password + 2FA.
    #[serde(default)]
    pub totp_code: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TestBitwardenRefRequest {
    pub secret_ref: String,
}

fn load_bitwarden_config(state: &AppState) -> BitwardenIntegrationConfig {
    state
        .store
        .get_system_setting::<BitwardenIntegrationConfig>(BITWARDEN_CONFIG_KEY)
        .ok()
        .flatten()
        .unwrap_or_default()
}

fn save_bitwarden_config(state: &AppState, cfg: &BitwardenIntegrationConfig) -> Result<(), String> {
    state
        .store
        .set_system_setting(BITWARDEN_CONFIG_KEY, cfg)
        .map_err(|e| e.to_string())
}

fn bw_appdata_dir(state: &AppState) -> PathBuf {
    let dir = state.config.credentials_dir.join("bitwarden");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn bw_vault_file(state: &AppState, name: &str) -> PathBuf {
    vault_root_dir(state).join("bitwarden").join(name)
}

fn write_bw_vault_secret(state: &AppState, name: &str, value: &str) -> Result<(), String> {
    let path = bw_vault_file(state, name);
    crate::net_security::write_secret_file_atomic(&path, value.trim().as_bytes())
        .map_err(|e| format!("write bitwarden vault failed: {e}"))
}

fn read_bw_vault_secret(state: &AppState, name: &str) -> Option<String> {
    std::fs::read_to_string(bw_vault_file(state, name))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn clear_bw_vault_secrets(state: &AppState) {
    let dir = vault_root_dir(state).join("bitwarden");
    for name in ["session.token", "client_id.token", "client_secret.token", "bws.token"] {
        let _ = std::fs::remove_file(dir.join(name));
    }
}

fn default_vault_dir_fallback() -> PathBuf {
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("data")
        .join("vault")
}

fn read_bw_session_env_or_vault(state: Option<&AppState>) -> Option<String> {
    if let Some(st) = state {
        if let Some(tok) = read_bw_vault_secret(st, "session.token") {
            return Some(tok);
        }
    } else if let Ok(tok) = std::fs::read_to_string(
        default_vault_dir_fallback()
            .join("bitwarden")
            .join("session.token"),
    ) {
        let t = tok.trim().to_string();
        if !t.is_empty() {
            return Some(t);
        }
    }
    std::env::var("BW_SESSION")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn read_bws_token_env_or_vault(state: Option<&AppState>) -> Option<String> {
    if let Some(st) = state {
        if let Some(tok) = read_bw_vault_secret(st, "bws.token") {
            return Some(tok);
        }
    } else if let Ok(tok) = std::fs::read_to_string(
        default_vault_dir_fallback()
            .join("bitwarden")
            .join("bws.token"),
    ) {
        let t = tok.trim().to_string();
        if !t.is_empty() {
            return Some(t);
        }
    }
    std::env::var("BWS_ACCESS_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn apply_bw_env(cmd: &mut Command, state: Option<&AppState>) {
    if let Some(st) = state {
        cmd.env("BITWARDENCLI_APPDATA_DIR", bw_appdata_dir(st));
    }
    if let Some(sess) = read_bw_session_env_or_vault(state) {
        cmd.env("BW_SESSION", sess);
    }
}

async fn run_bw_cli(
    state: Option<&AppState>,
    args: &[&str],
    extra_env: &[(&str, &str)],
) -> Result<String, String> {
    let bw_bin = resolve_bw_binary(state).ok_or_else(|| {
        "'bw' CLI is not installed yet — click 'Install Bitwarden CLI' in Integrations".to_string()
    })?;
    let mut cmd = Command::new(&bw_bin);
    cmd.args(args);
    apply_bw_env(&mut cmd, state);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let output = tokio::time::timeout(Duration::from_secs(20), cmd.output())
        .await
        .map_err(|_| "'bw' CLI timed out after 20s".to_string())?
        .map_err(|e| format!("failed to launch '{}': {e}", bw_bin.display()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let msg = if !stderr.is_empty() { stderr } else { stdout };
        return Err(format!("'bw' exited {}: {msg}", output.status));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .trim_end_matches(&['\r', '\n'][..])
        .to_string())
}

async fn run_bws_cli(state: Option<&AppState>, args: &[&str]) -> Result<String, String> {
    let token = read_bws_token_env_or_vault(state)
        .ok_or_else(|| "Bitwarden Secrets Manager access token is not configured (open Settings → Integrations → Bitwarden)".to_string())?;
    let bws_bin = resolve_bws_binary(state).ok_or_else(|| {
        "'bws' CLI is not installed yet — click Connect in Settings → Integrations → Bitwarden to install automatically".to_string()
    })?;
    let mut cmd = Command::new(&bws_bin);
    cmd.args(args);
    if let Some(st) = state {
        let cfg = load_bitwarden_config(st);
        let url = cfg.server_url.trim();
        if !url.is_empty() && url != default_bw_server_url() {
            cmd.env("BWS_SERVER_URL", url);
        }
    }
    cmd.env("BWS_ACCESS_TOKEN", token);
    cmd.env("NO_COLOR", "1");
    let output = tokio::time::timeout(Duration::from_secs(15), cmd.output())
        .await
        .map_err(|_| "'bws' CLI timed out after 15s".to_string())?
        .map_err(|e| format!("failed to launch '{}': {e}", bws_bin.display()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(format!("'bws' exited {}: {stderr}", output.status));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .trim_end_matches(&['\r', '\n'][..])
        .to_string())
}

async fn resolve_bitwarden_uri(state: Option<&AppState>, raw_ref: &str) -> Result<String, String> {
    let trimmed = raw_ref.trim();
    if let Some(stripped) = trimmed.strip_prefix("bws://") {
        let key_or_id = stripped.trim();
        if key_or_id.is_empty() {
            return Err("Bitwarden Secrets Manager ref must be bws://<SECRET_KEY_OR_UUID>".into());
        }
        // If it looks like a UUID, fetch directly with `bws secret get <uuid>`;
        // otherwise resolve by human-readable secret key name from `bws secret list`!
        let is_uuid = key_or_id.len() == 36
            && key_or_id.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
        if is_uuid {
            let raw_json = run_bws_cli(state, &["secret", "get", key_or_id, "--output", "json"]).await?;
            let parsed: Value = serde_json::from_str(&raw_json)
                .map_err(|e| format!("invalid bws JSON response: {e}"))?;
            let val = parsed
                .get("value")
                .and_then(|v| v.as_str())
                .map(String::from)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "bws returned an empty secret value".to_string())?;
            return Ok(val);
        }

        let list_json = run_bws_cli(state, &["secret", "list", "--output", "json"]).await?;
        let items: Vec<Value> = serde_json::from_str(&list_json)
            .map_err(|e| format!("invalid bws secret list JSON: {e}"))?;
        let matched = items
            .iter()
            .find(|item| {
                item.get("key")
                    .and_then(|v| v.as_str())
                    .map(|k| k.eq_ignore_ascii_case(key_or_id))
                    .unwrap_or(false)
            })
            .ok_or_else(|| format!("Secret key '{key_or_id}' not found in Bitwarden Secrets Manager"))?;
        let val = matched
            .get("value")
            .and_then(|v| v.as_str())
            .map(String::from)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("Secret '{key_or_id}' has an empty value"))?;
        return Ok(val);
    }

    let stripped = trimmed.strip_prefix("bw://").unwrap_or(trimmed);
    let (item, field) = stripped.split_once('#').unwrap_or((stripped, "password"));
    let subcmd = match field.trim().to_lowercase().as_str() {
        "notes" | "ssh_key" | "key" => "notes",
        "username" => "username",
        _ => "password",
    };
    let val = run_bw_cli(state, &["get", subcmd, item.trim()], &[]).await?;
    if val.is_empty() {
        return Err("'bw' returned an empty secret value".into());
    }
    Ok(val)
}

// ============================================================================
// Host-Side Secret Resolver (Local Vault + 1Password + Bitwarden + Vault + Infisical + Env)
// ============================================================================

/// Resolve any External Secret Manager URI directly by scheme:
/// - `op://Vault/Item/field` (1Password CLI)
/// - `bw://Item[#password|notes|username]` (Bitwarden / Vaultwarden CLI)
/// - `bws://<secret-uuid>` (Bitwarden Secrets Manager CLI)
/// - `vault://secret/path#field` (HashiCorp Vault CLI)
/// - `infisical://env/SECRET_NAME` (Infisical CLI)
/// - `env://VAR_NAME` (Host process env var)
pub async fn resolve_external_ref_string(raw_ref: &str) -> Result<String, String> {
    resolve_external_ref_for_state(None, raw_ref).await
}

pub async fn resolve_external_ref_for_state(
    state: Option<&AppState>,
    raw_ref: &str,
) -> Result<String, String> {
    let trimmed = raw_ref.trim();
    if trimmed.is_empty() {
        return Err("external secret reference URI is empty".into());
    }
    if trimmed.starts_with("op://") {
        return crate::secrets_providers::resolve_onepassword_uri(state, trimmed).await;
    }
    if trimmed.starts_with("bw://") || trimmed.starts_with("bws://") {
        return resolve_bitwarden_uri(state, trimmed).await;
    }
    if trimmed.starts_with("vault://") {
        return crate::secrets_providers::resolve_hashicorp_vault_uri(state, trimmed).await;
    }
    if let Some(stripped) = trimmed.strip_prefix("infisical://") {
        let (env_name, secret_name) = stripped.split_once('/').unwrap_or(("dev", stripped));
        let env_arg = format!("--env={}", env_name.trim());
        return run_secret_cli(
            "infisical",
            &["secrets", "get", secret_name.trim(), &env_arg, "--plain"],
        )
        .await;
    }
    if let Some(var_name) = trimmed.strip_prefix("env://") {
        let var_name = var_name.trim();
        return std::env::var(var_name)
            .map_err(|_| format!("Host environment variable '{var_name}' is not set"));
    }
    Err(format!(
        "Unsupported external secret ref '{trimmed}'. Expected op://, bw://, vault://, infisical://, or env://"
    ))
}

/// Resolve a secret strictly using this host's own configured vault backends
/// (without falling back to a remote parent Control Plane Hub).
pub async fn resolve_secret_value_local(
    state: &AppState,
    spec: &ProjectSecretSpec,
) -> Result<String, String> {
    match spec.source {
        SecretSource::LocalVault => load_local_secret_value(state, &spec.id)
            .ok_or_else(|| format!("Secret '{}' has no value stored in local Vault", spec.name)),
        SecretSource::HostEnv => {
            let raw_ref = spec
                .external_ref
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "external_ref (e.g. env://MY_SECRET) is required".to_string())?;
            let var_name = raw_ref.strip_prefix("env://").unwrap_or(raw_ref).trim();
            std::env::var(var_name)
                .map_err(|_| format!("Host environment variable '{var_name}' is not set"))
        }
        SecretSource::OnePassword => {
            let raw_ref = spec
                .external_ref
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "1Password reference (op://Vault/Item/field) is required".to_string())?;
            crate::secrets_providers::resolve_onepassword_uri(Some(state), raw_ref).await
        }
        SecretSource::Bitwarden => {
            let raw_ref = spec
                .external_ref
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Bitwarden reference (bw://item-name[#notes|password] or bws://<uuid>) is required".to_string())?;
            resolve_bitwarden_uri(Some(state), raw_ref).await
        }
        SecretSource::HashicorpVault => {
            let raw_ref = spec
                .external_ref
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "HashiCorp Vault / OpenBao reference (vault://secret/path#field) is required".to_string())?;
            crate::secrets_providers::resolve_hashicorp_vault_uri(Some(state), raw_ref).await
        }
        SecretSource::Infisical => {
            let raw_ref = spec
                .external_ref
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Infisical reference (infisical://prod/SECRET_NAME) is required".to_string())?;
            let stripped = raw_ref.strip_prefix("infisical://").unwrap_or(raw_ref);
            let (env_name, secret_name) = stripped
                .split_once('/')
                .unwrap_or(("dev", stripped));
            let env_arg = format!("--env={}", env_name.trim());
            run_secret_cli(
                "infisical",
                &["secrets", "get", secret_name.trim(), &env_arg, "--plain"],
            )
            .await
        }
    }
}

/// Resolve a secret value for local agents/SSH/tools.
/// Tries this host's local/configured vault backends first; on remote Stations enrolled with a
/// Control Plane Hub (`hub-lease.json`), automatically falls back to JIT hub brokering using
/// the station's short-lived RAM-only rotating access token (`mdk_iat_...`).
pub async fn resolve_secret_value(
    state: &AppState,
    spec: &ProjectSecretSpec,
) -> Result<String, String> {
    match resolve_secret_value_local(state, spec).await {
        Ok(val) => Ok(val),
        Err(local_err) => {
            if state.hub_lease.is_configured().await {
                match state
                    .hub_lease
                    .resolve_secret_from_hub(
                        Some(&spec.id),
                        Some(&spec.name),
                        spec.owner_project_id.as_deref(),
                    )
                    .await
                {
                    Ok(brokered) => Ok(brokered.value),
                    Err(hub_err) => Err(format!(
                        "{local_err} (hub broker fallback also failed: {hub_err})"
                    )),
                }
            } else {
                Err(local_err)
            }
        }
    }
}

pub(crate) async fn run_vault_or_openbao_kv_get(field_arg: &str, path: &str) -> Result<String, String> {
    let args = ["kv", "get", field_arg, path];
    match run_secret_cli("vault", &args).await {
        Ok(val) => Ok(val),
        Err(vault_err) => {
            // Automatically fall back to self-hosted OpenBao (`bao` CLI) if `vault` isn't installed
            if vault_err.contains("failed to run 'vault' CLI") {
                run_secret_cli("bao", &args).await.map_err(|bao_err| {
                    format!("Neither 'vault' nor OpenBao 'bao' CLI succeeded: {vault_err}; {bao_err}")
                })
            } else {
                Err(vault_err)
            }
        }
    }
}

async fn run_secret_cli(bin: &str, args: &[&str]) -> Result<String, String> {
    let output = tokio::time::timeout(
        Duration::from_secs(10),
        Command::new(bin).args(args).output(),
    )
    .await
    .map_err(|_| format!("'{bin}' timed out after 10s"))?
    .map_err(|e| format!("failed to run '{bin}' CLI (is it installed and unlocked?): {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(format!("'{bin}' exited {}: {stderr}", output.status));
    }
    let val = String::from_utf8_lossy(&output.stdout).trim_end_matches(&['\r', '\n'][..]).to_string();
    if val.is_empty() {
        return Err(format!("'{bin}' returned an empty secret value"));
    }
    Ok(val)
}

/// Resolve ONLY `ScopedAgentEnv` secrets accessible to `project_id` (owned OR cross-project shared)
/// that do not require interactive approval. `HostBrokerOnly` & `SshAgentForward` secrets (SSH keys)
/// are strictly excluded from agent env!
pub async fn resolve_scoped_agent_env_for_project(
    state: &AppState,
    project_id: &str,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    let secrets = state.store.list_project_secrets().unwrap_or_default();
    for spec in secrets {
        if spec.injection_mode != SecretInjectionMode::ScopedAgentEnv || spec.require_approval {
            continue;
        }
        if !is_secret_accessible_to_project(&spec, project_id) {
            continue;
        }
        let key = spec
            .env_var_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| {
                spec.name
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' })
                    .collect()
            });
        if let Ok(val) = resolve_secret_value(state, &spec).await {
            env.insert(key, val);
        }
    }
    env
}

/// Resolve a `HostBrokerOnly` or `SshAgentForward` SSH key secret accessible to `project_id`
/// (owned, cross-project shared, or Global Shared Vault) for host-side SSH brokering
/// (VM Terminals, 1-click SSH Infra install). Agents NEVER see these private keys!
pub async fn resolve_ssh_key_for_target(
    state: &AppState,
    project_id: Option<&str>,
    ssh_target: &str,
    explicit_secret_id: Option<&str>,
) -> Option<(String, String)> {
    let all = state.store.list_project_secrets().ok()?;
    let candidates: Vec<ProjectSecretSpec> = all
        .into_iter()
        .filter(|s| {
            s.kind == SecretKind::SshKey
                && matches!(
                    s.injection_mode,
                    SecretInjectionMode::HostBrokerOnly | SecretInjectionMode::SshAgentForward
                )
                && match project_id {
                    Some(pid) => is_secret_accessible_to_project(s, pid),
                    None => true,
                }
        })
        .collect();

    if candidates.is_empty() {
        return None;
    }

    let normalize_ssh_target = |raw: &str| -> (Option<String>, String) {
        let s = raw.trim().to_ascii_lowercase();
        let (user, host_port) = match s.rsplit_once('@') {
            Some((u, hp)) => {
                let clean_u = u.trim();
                (
                    (!clean_u.is_empty()).then(|| clean_u.to_string()),
                    hp.trim(),
                )
            }
            None => (None, s.as_str()),
        };
        let host = if let Some(rest) = host_port.strip_prefix('[') {
            rest.split(']').next().unwrap_or(host_port)
        } else {
            host_port.split(':').next().unwrap_or(host_port)
        };
        (user, host.to_string())
    };
    let (target_user, target_host) = normalize_ssh_target(ssh_target);

    let chosen = explicit_secret_id
        .and_then(|eid| candidates.iter().find(|c| c.id == eid))
        .or_else(|| {
            candidates.iter().find(|c| {
                c.ssh_host_hint.as_deref().is_some_and(|hint| {
                    let trimmed = hint.trim();
                    if trimmed.is_empty() || target_host.is_empty() {
                        return false;
                    }
                    let (hint_user, hint_host) = normalize_ssh_target(trimmed);
                    if hint_host.is_empty() || hint_host != target_host {
                        return false;
                    }
                    match hint_user {
                        Some(hu) => target_user.as_deref() == Some(hu.as_str()),
                        None => true,
                    }
                })
            })
        })
        .or_else(|| {
            // If exactly one SSH key is scoped to this project, use it automatically
            if candidates.len() == 1 && project_id.is_some() {
                candidates.first()
            } else {
                None
            }
        })?;

    let raw_key = resolve_secret_value(state, chosen).await.ok()?;
    Some((chosen.name.clone(), raw_key))
}

/// Write a resolved SSH private key into a strictly `0600` ephemeral file for `ssh -i`.
/// Caller is responsible for deleting this file when the SSH process finishes.
///
/// Prefers RAM-only `/dev/shm` on Linux (so private key bytes never touch persistent disk),
/// falling back to `std::env::temp_dir()` only when `/dev/shm` is unavailable (macOS/Windows/restricted containers).
pub fn ephemeral_ssh_dir(_state: &AppState) -> PathBuf {
    let user_tag = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "ae".to_string());
    let dir_name = format!("ae-ephemeral-ssh-{}", sanitize_seg(&user_tag));

    #[cfg(target_os = "linux")]
    let base_dir = {
        let shm = PathBuf::from("/dev/shm");
        if shm.is_dir() {
            let candidate = shm.join(&dir_name);
            if std::fs::create_dir_all(&candidate).is_ok() {
                Some(candidate)
            } else {
                None
            }
        } else {
            None
        }
    };
    #[cfg(not(target_os = "linux"))]
    let base_dir: Option<PathBuf> = None;

    let dir = base_dir.unwrap_or_else(|| std::env::temp_dir().join(&dir_name));
    let _ = std::fs::create_dir_all(&dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    dir
}

pub fn write_ephemeral_ssh_key(state: &AppState, raw_key: &str) -> Result<PathBuf, String> {
    let dir = ephemeral_ssh_dir(state);
    std::fs::create_dir_all(&dir).map_err(|e| format!("mkdir ephemeral ssh dir: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let path = dir.join(format!("key_{}.pem", Uuid::now_v7().simple()));
    let mut normalized = raw_key.replace("\r\n", "\n");
    if !normalized.ends_with('\n') {
        normalized.push('\n');
    }
    std::fs::write(&path, normalized.as_bytes()).map_err(|e| format!("write ephemeral key: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(path)
}

/// Write a strictly `0700` ephemeral `SSH_ASKPASS` script that prints `AE_SSH_ASKPASS_SECRET`
/// from process memory without ever writing the password/passphrase to disk or CLI args.
pub fn write_ephemeral_ssh_askpass(state: &AppState) -> Result<PathBuf, String> {
    let dir = ephemeral_ssh_dir(state);
    std::fs::create_dir_all(&dir).map_err(|e| format!("mkdir ephemeral ssh dir: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let path = dir.join(format!("askpass_{}.sh", Uuid::now_v7().simple()));
    let script = "#!/bin/sh\nprintf '%s\\n' \"${AE_SSH_ASKPASS_SECRET}\"\n";
    std::fs::write(&path, script.as_bytes())
        .map_err(|e| format!("write ephemeral askpass script: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700));
    }
    Ok(path)
}

/// Persist an SSH private key into MetroDeck's isolated `HostBrokerOnly` `0600` Vault
/// (accessible to host-brokered SSH/VM terminals and 1-click Infra installs, never to AI agents).
pub fn save_host_broker_ssh_key(
    state: &AppState,
    name: &str,
    ssh_target: &str,
    target_infra_id: Option<&str>,
    private_key_pem: &str,
) -> Result<ProjectSecretSpec, String> {
    let clean_name = if name.trim().is_empty() {
        format!("SSH Key ({ssh_target})")
    } else {
        name.trim().to_string()
    };
    let id = metrodeck_protocol::unique_id(&clean_name, "sec");
    let mut normalized = private_key_pem.replace("\r\n", "\n");
    if !normalized.ends_with('\n') {
        normalized.push('\n');
    }
    save_local_secret_value(state, &id, &normalized)?;
    let now = Utc::now();
    let spec = ProjectSecretSpec {
        id: id.clone(),
        name: clean_name,
        description: format!("Host-brokered SSH key linked for {ssh_target}"),
        kind: SecretKind::SshKey,
        source: SecretSource::LocalVault,
        external_ref: None,
        injection_mode: SecretInjectionMode::HostBrokerOnly,
        env_var_name: None,
        owner_project_id: None,
        shared_with_projects: Vec::new(),
        target_infra_id: target_infra_id.map(String::from),
        ssh_host_hint: Some(ssh_target.trim().to_string()),
        require_approval: false,
        org_id: None,
        is_set: true,
        created_at: now,
        updated_at: now,
    };
    state
        .store
        .upsert_project_secret(spec.clone())
        .map_err(|e| format!("save ssh key metadata failed: {e}"))?;
    Ok(spec)
}

pub(crate) fn slug_for_vault_key(raw: &str) -> String {
    let s: String = raw
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let trimmed = s.trim_matches('_');
    if trimmed.is_empty() {
        "metrodeck_key".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Write a secret (such as an SSH private key or API token) directly into an external secret
/// manager (Bitwarden Secrets Manager `bws`, Bitwarden/Vaultwarden `bw`, 1Password `op`,
/// HashiCorp Vault `vault`, or Infisical `infisical`) and return its canonical reference URI.
pub async fn save_secret_to_external_vault(
    state: &AppState,
    source: SecretSource,
    name: &str,
    value: &str,
    external_target: Option<&str>,
    note: Option<&str>,
) -> Result<String, String> {
    let clean_name = name.trim();
    if clean_name.is_empty() {
        return Err("Secret name is required".into());
    }
    if value.is_empty() {
        return Err("Secret value is required".into());
    }
    let target_opt = external_target
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match source {
        SecretSource::Bitwarden => {
            let cfg = load_bitwarden_config(state);
            let use_bws = cfg.mode == "secrets_manager"
                || (read_bws_token_env_or_vault(Some(state)).is_some()
                    && read_bw_session_env_or_vault(Some(state)).is_none());

            if use_bws {
                // Resolve project_id: explicit target OR first accessible BWS project
                let project_id = if let Some(pid) = target_opt {
                    pid.to_string()
                } else {
                    let raw = run_bws_cli(Some(state), &["project", "list", "--output", "json"]).await?;
                    let items: Vec<Value> = serde_json::from_str(&raw)
                        .map_err(|e| format!("invalid bws projects JSON: {e}"))?;
                    items
                        .first()
                        .and_then(|it| it.get("id").and_then(|v| v.as_str()))
                        .map(String::from)
                        .ok_or_else(|| {
                            "No Bitwarden Secrets Manager project accessible to this Machine Account. Grant Read & Write access on a project in Bitwarden.".to_string()
                        })?
                };
                // Upsert cleanly: if a secret with this exact key name already exists in Bitwarden SM,
                // edit it in place rather than creating duplicate entries on rotation or migration.
                if let Ok(list_raw) =
                    run_bws_cli(Some(state), &["secret", "list", "--output", "json"]).await
                {
                    if let Ok(items) = serde_json::from_str::<Vec<Value>>(&list_raw) {
                        if let Some(existing_id) = items.iter().find_map(|it| {
                            let k = it.get("key")?.as_str()?;
                            if k.eq_ignore_ascii_case(clean_name) {
                                it.get("id")?.as_str().map(String::from)
                            } else {
                                None
                            }
                        }) {
                            let val_flag = format!("--value={value}");
                            let note_flag = note
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(|n| format!("--note={n}"));
                            let mut edit_args: Vec<&str> = vec![
                                "secret",
                                "edit",
                                "--output",
                                "json",
                                "--color",
                                "no",
                                &val_flag,
                            ];
                            if let Some(ref nf) = note_flag {
                                edit_args.push(nf.as_str());
                            }
                            edit_args.push(&existing_id);
                            let _ = run_bws_cli(Some(state), &edit_args).await?;
                            return Ok(format!("bws://{clean_name}"));
                        }
                    }
                }

                // Put all flags BEFORE `--` so values starting with `-` (e.g. `-----BEGIN OPENSSH PRIVATE KEY-----`)
                // are always parsed as positional `<VALUE>` instead of CLI flags!
                let mut args: Vec<&str> = vec![
                    "secret",
                    "create",
                    "--output",
                    "json",
                    "--color",
                    "no",
                ];
                let note_clean = note.map(str::trim).filter(|s| !s.is_empty());
                if let Some(n) = note_clean {
                    args.push("--note");
                    args.push(n);
                }
                args.push("--");
                args.push(clean_name);
                args.push(value);
                args.push(&project_id);
                let raw = run_bws_cli(Some(state), &args).await.map_err(|e| {
                    if e.to_lowercase().contains("403") || e.to_lowercase().contains("permission") {
                        format!(
                            "Bitwarden permission denied: grant Read & Write access to your Machine Account on project {project_id} ({e})"
                        )
                    } else {
                        e
                    }
                })?;
                let _created: Value = serde_json::from_str(&raw)
                    .map_err(|e| format!("invalid bws secret create JSON: {e}"))?;
                Ok(format!("bws://{clean_name}"))
            } else {
                // Bitwarden / Vaultwarden personal vault (`bw` CLI) — create a Secure Note (type 2)
                let item_json = json!({
                    "type": 2,
                    "name": clean_name,
                    "notes": value,
                    "secureNote": { "type": 0 },
                });
                let encoded = B64.encode(item_json.to_string().as_bytes());
                let raw = run_bw_cli(Some(state), &["create", "item", &encoded], &[]).await?;
                let _ = run_bw_cli(Some(state), &["sync"], &[]).await;
                let item_ref = serde_json::from_str::<Value>(&raw)
                    .ok()
                    .and_then(|v| v.get("id").and_then(|s| s.as_str()).map(String::from))
                    .unwrap_or_else(|| clean_name.to_string());
                Ok(format!("bw://{item_ref}#notes"))
            }
        }
        SecretSource::OnePassword => {
            crate::secrets_providers::write_onepassword_secret(state, clean_name, value, target_opt)
                .await
        }
        SecretSource::HashicorpVault => {
            crate::secrets_providers::write_hashicorp_vault_secret(
                state, clean_name, value, target_opt,
            )
            .await
        }
        SecretSource::Infisical => {
            let default_key = slug_for_vault_key(clean_name).to_ascii_uppercase();
            let (env_name, secret_key) = match target_opt.map(|s| s.trim_start_matches("infisical://")) {
                Some(spec) => match spec.split_once('/') {
                    Some((e, k)) if !k.trim().is_empty() => (e.trim().to_string(), k.trim().to_string()),
                    _ => (spec.trim().to_string(), default_key),
                },
                None => ("prod".to_string(), default_key),
            };
            let pair = format!("{secret_key}={value}");
            let env_arg = format!("--env={env_name}");
            let _ = run_secret_cli("infisical", &["secrets", "set", &pair, &env_arg]).await?;
            Ok(format!("infisical://{env_name}/{secret_key}"))
        }
        SecretSource::LocalVault | SecretSource::HostEnv => Err(
            "External vault write requires bitwarden, one_password, hashicorp_vault, or infisical"
                .into(),
        ),
    }
}

/// Save a Host-Brokered SSH private key either into MetroDeck's local `0600` Vault OR directly
/// into an external secret manager (Bitwarden, 1Password, HashiCorp Vault, Infisical) and store
/// only the secret-free reference pointer locally.
pub async fn save_host_broker_ssh_key_to_vault(
    state: &AppState,
    destination: SecretSource,
    name: &str,
    ssh_target: &str,
    target_infra_id: Option<&str>,
    private_key_pem: &str,
    external_target: Option<&str>,
) -> Result<ProjectSecretSpec, String> {
    if destination == SecretSource::LocalVault {
        return save_host_broker_ssh_key(state, name, ssh_target, target_infra_id, private_key_pem);
    }

    let clean_name = if name.trim().is_empty() {
        format!("SSH Key ({ssh_target})")
    } else {
        name.trim().to_string()
    };
    let mut normalized = private_key_pem.replace("\r\n", "\n");
    if !normalized.ends_with('\n') {
        normalized.push('\n');
    }
    let note = format!("MetroDeck host-brokered SSH key for {ssh_target}");
    let ext_ref = save_secret_to_external_vault(
        state,
        destination,
        &clean_name,
        &normalized,
        external_target,
        Some(&note),
    )
    .await?;

    let id = metrodeck_protocol::unique_id(&clean_name, "sec");
    let now = Utc::now();
    let spec = ProjectSecretSpec {
        id,
        name: clean_name,
        description: note,
        kind: SecretKind::SshKey,
        source: destination,
        external_ref: Some(ext_ref),
        injection_mode: SecretInjectionMode::HostBrokerOnly,
        env_var_name: None,
        owner_project_id: None,
        shared_with_projects: Vec::new(),
        target_infra_id: target_infra_id.map(String::from),
        ssh_host_hint: Some(ssh_target.trim().to_string()),
        require_approval: false,
        org_id: None,
        is_set: true,
        created_at: now,
        updated_at: now,
    };
    state
        .store
        .upsert_project_secret(spec.clone())
        .map_err(|e| format!("save external ssh key metadata failed: {e}"))?;
    Ok(spec)
}

#[derive(Debug, Deserialize)]
pub struct PushExternalSecretRequest {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub kind: SecretKind,
    pub source: SecretSource,
    pub value: String,
    /// Optional vault destination hint (Bitwarden project_id, 1Password vault name, Vault `path#field`, or Infisical `env/KEY`).
    #[serde(default)]
    pub external_target: Option<String>,
    #[serde(default)]
    pub injection_mode: SecretInjectionMode,
    #[serde(default)]
    pub env_var_name: Option<String>,
    #[serde(default)]
    pub owner_project_id: Option<String>,
    #[serde(default)]
    pub target_infra_id: Option<String>,
    #[serde(default)]
    pub ssh_host_hint: Option<String>,
}

/// `POST /api/v1/secrets/push-external` — Write a secret/SSH key directly into Bitwarden,
/// 1Password, HashiCorp Vault, Infisical, or Local Vault and link it in MetroDeck.
pub async fn api_push_external_secret(
    State(state): State<AppState>,
    Json(req): Json<PushExternalSecretRequest>,
) -> ApiResult<Value> {
    let clean_name = req.name.trim();
    if clean_name.is_empty() {
        return Err(api_err(StatusCode::BAD_REQUEST, "Secret name is required"));
    }
    if req.value.is_empty() {
        return Err(api_err(StatusCode::BAD_REQUEST, "Secret value is required"));
    }

    let id = metrodeck_protocol::unique_id(clean_name, "sec");
    let now = Utc::now();
    let (source, external_ref) = if req.source == SecretSource::LocalVault {
        let mut normalized = req.value.replace("\r\n", "\n");
        if req.kind == SecretKind::SshKey && !normalized.ends_with('\n') {
            normalized.push('\n');
        }
        save_local_secret_value(&state, &id, &normalized)
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        (SecretSource::LocalVault, None)
    } else {
        let ext_ref = save_secret_to_external_vault(
            &state,
            req.source,
            clean_name,
            &req.value,
            req.external_target.as_deref(),
            req.description.as_deref(),
        )
        .await
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
        (req.source, Some(ext_ref))
    };

    let spec = ProjectSecretSpec {
        id,
        name: clean_name.to_string(),
        description: req.description.unwrap_or_default(),
        kind: req.kind,
        source,
        external_ref,
        injection_mode: req.injection_mode,
        env_var_name: req.env_var_name,
        owner_project_id: req.owner_project_id,
        shared_with_projects: Vec::new(),
        target_infra_id: req.target_infra_id,
        ssh_host_hint: req.ssh_host_hint,
        require_approval: false,
        org_id: None,
        is_set: true,
        created_at: now,
        updated_at: now,
    };
    let (saved, seq) = state
        .store
        .upsert_project_secret(spec)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(json!({
        "ok": true,
        "secret": hydrate_secret_status(&state, saved),
        "seq": seq,
    })))
}

// ============================================================================
// Pluggable E2EE Vault Backup, Per-Entry Envelopes & Unlock (`metrodeck-vault`)
// Argon2id + ChaCha20-Poly1305 (with seamless v1 PBKDF2-HMAC-SHA256 unlock)
// ============================================================================

fn collect_vault_files_recursive(
    root: &Path,
    cur: &Path,
    out: &mut BTreeMap<String, String>,
) {
    let Ok(entries) = std::fs::read_dir(cur) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == "vault.enc" || name_str == "vault-e2ee" {
            continue;
        }
        if path.is_dir() {
            collect_vault_files_recursive(root, &path, out);
        } else if path.is_file() {
            if let Ok(rel) = path.strip_prefix(root) {
                if let Ok(bytes) = std::fs::read(&path) {
                    out.insert(
                        rel.to_string_lossy().replace('\\', "/"),
                        B64.encode(bytes),
                    );
                }
            }
        }
    }
}

/// Targeted list of auth/credential files stored inside each isolated `credentials/<integration_id>/`
/// profile. Explicitly allowlisted so we never sweep `.npm`, `.local`, `plugins`, or `sessions`
/// caches into `vault.enc` and keep export/unlock sub-second!
/// Integration credential files that MAY travel inside the E2EE vault: user-owned API keys and
/// personal access tokens that MetroDeck stores itself.
///
/// CLI OAuth sessions (everything in [`CLI_OAUTH_SESSION_REL_PATHS`]) are deliberately excluded.
/// They are sessions a provider issued to one user's CLI on one machine; provider terms treat
/// them as personal, non-transferable credentials, and many providers rotate refresh tokens, so
/// a copied session can breach those terms, get the account flagged, and break the original
/// device's sign-in. Each device signs in on its own instead (the UI asks for this when it finds
/// accounts linked on another device; see `ui/src/utils/linkedAccounts.ts`).
const SYNCABLE_INTEGRATION_REL_PATHS: &[&str] = &["vault.json", "git/token"];

/// CLI OAuth session files. By default they are never exported to, or restored from, the E2EE
/// vault (see [`CliSessionSyncPolicy`] to opt back in, globally or per provider). Listed
/// explicitly so older archives that still contain them are recognised and skipped.
const CLI_OAUTH_SESSION_REL_PATHS: &[&str] = &[
    "claude/.credentials.json",
    "claude/.claude.json",
    "codex/auth.json",
    "gemini/oauth_creds.json",
    "gemini/google_accounts.json",
    "agy/oauth_creds.json",
    "agy/credentials.json",
    "gh/hosts.yml",
    "glab/config.yml",
    "home/.claude/.credentials.json",
    "home/.codex/auth.json",
    "home/.gemini/oauth_creds.json",
    "home/.gemini/google_accounts.json",
    "home/.config/gh/hosts.yml",
    "home/.config/glab-cli/config.yml",
];

/// System-setting key for [`CliSessionSyncPolicy`].
pub const CLI_SESSION_SYNC_SETTING_KEY: &str = "cli_session_sync_policy";

/// Whether CLI OAuth sessions travel inside the E2EE vault. Stored per device.
///
/// Default (`sync_cli_sessions: false`, no overrides) is per-device sign-in, for the
/// terms-of-service reasons on [`SYNCABLE_INTEGRATION_REL_PATHS`]. Setting
/// `sync_cli_sessions: true` restores the previous behaviour for every provider; `per_provider`
/// overrides the default for one provider (`anthropic`, `openai`, `gemini`, `github`, `gitlab`).
/// Both the exporting and the importing device must allow a provider for its session to move.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliSessionSyncPolicy {
    #[serde(default)]
    pub sync_cli_sessions: bool,
    #[serde(default)]
    pub per_provider: BTreeMap<String, bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

impl CliSessionSyncPolicy {
    pub fn allows(&self, provider: &str) -> bool {
        self.per_provider
            .get(provider)
            .copied()
            .unwrap_or(self.sync_cli_sessions)
    }
}

pub fn load_cli_session_sync_policy(state: &AppState) -> CliSessionSyncPolicy {
    state
        .store
        .get_system_setting::<CliSessionSyncPolicy>(CLI_SESSION_SYNC_SETTING_KEY)
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// Provider whose CLI session a credential file belongs to (`None` if it isn't a CLI session).
fn cli_session_provider(rel: &str) -> Option<&'static str> {
    if !CLI_OAUTH_SESSION_REL_PATHS.contains(&rel) {
        return None;
    }
    let r = rel.strip_prefix("home/").unwrap_or(rel);
    let r = r.strip_prefix(".config/").unwrap_or(r);
    let r = r.strip_prefix('.').unwrap_or(r);
    if r.starts_with("claude/") {
        Some("anthropic")
    } else if r.starts_with("codex/") {
        Some("openai")
    } else if r.starts_with("gemini/") || r.starts_with("agy/") {
        Some("gemini")
    } else if r.starts_with("gh/") {
        Some("github")
    } else if r.starts_with("glab/") || r.starts_with("glab-cli/") {
        Some("gitlab")
    } else {
        None
    }
}

/// True when an integration file (path relative to its profile dir) may travel in the vault.
fn is_syncable_integration_rel(rel: &str, policy: &CliSessionSyncPolicy) -> bool {
    SYNCABLE_INTEGRATION_REL_PATHS.contains(&rel)
        || cli_session_provider(rel).map(|p| policy.allows(p)).unwrap_or(false)
}

fn collect_integration_credentials_targeted(
    creds_root: &Path,
    policy: &CliSessionSyncPolicy,
    out: &mut BTreeMap<String, String>,
) {
    let Ok(entries) = std::fs::read_dir(creds_root) else {
        return;
    };
    for entry in entries.flatten() {
        let profile_dir = entry.path();
        if !profile_dir.is_dir() {
            continue;
        }
        let Some(id_name) = entry.file_name().to_str().map(String::from) else {
            continue;
        };
        if id_name.starts_with('_') || id_name.starts_with('.') {
            continue;
        }
        let candidates = SYNCABLE_INTEGRATION_REL_PATHS
            .iter()
            .chain(CLI_OAUTH_SESSION_REL_PATHS.iter())
            .filter(|rel| is_syncable_integration_rel(rel, policy));
        for rel in candidates {
            let full = profile_dir.join(rel);
            if !full.is_file() {
                continue;
            }
            if let Ok(meta) = std::fs::metadata(&full) {
                if meta.len() > 512 * 1024 {
                    continue;
                }
            }
            if let Ok(bytes) = std::fs::read(&full) {
                let key = format!("__credentials__/{id_name}/{rel}");
                out.insert(key, B64.encode(bytes));
            }
        }
    }
}

pub fn export_encrypted_vault(
    state: &AppState,
    passphrase: &str,
    copy_to_portable: bool,
) -> Result<(PathBuf, usize), String> {
    if passphrase.len() < 8 {
        return Err("Vault encryption passphrase must be at least 8 characters".into());
    }
    let vault_dir = vault_root_dir(state);
    let mut entries = BTreeMap::new();
    collect_vault_files_recursive(&vault_dir, &vault_dir, &mut entries);
    // Also encrypt user-owned integration keys (API keys, personal access tokens) so unlocking
    // E2EE envelopes on a new machine or remote Station restores them. CLI OAuth sessions are
    // excluded: each machine, including a remote Station, signs in on its own
    // (see SYNCABLE_INTEGRATION_REL_PATHS).
    let creds_dir = state.integrations.credentials_dir();
    if creds_dir.is_dir() {
        let policy = load_cli_session_sync_policy(state);
        collect_integration_credentials_targeted(creds_dir, &policy, &mut entries);
    }

    let storage_cfg = crate::storage_sync::get_storage_config(state);
    let org_id = storage_cfg.org_id.clone();
    let provider = PassphraseArgon2Provider::new(passphrase).map_err(|e| e.to_string())?;
    let now = Utc::now();

    // 1. Emit conflict-free per-entry Argon2id envelopes under `vault/vault-e2ee/`
    let mut sealed_entries: Vec<EncryptedVaultEntry> = Vec::with_capacity(entries.len());
    for (rel, b64_val) in &entries {
        if let Ok(raw_bytes) = B64.decode(b64_val) {
            let env = provider
                .seal_entry(rel, &raw_bytes, org_id.clone(), now)
                .map_err(|e| e.to_string())?;
            sealed_entries.push(env);
        }
    }
    let local_fs = FilesystemEnvelopeTransport::new(&vault_dir, storage_cfg.backend.tier());
    local_fs
        .write_merged_sync(&sealed_entries)
        .map_err(|e| format!("write vault-e2ee envelopes: {e}"))?;

    // 2. Also emit v2 Argon2id `vault.enc` snapshot archive for backward compatibility
    let plaintext = serde_json::to_vec(&entries).map_err(|e| e.to_string())?;
    let archive = provider
        .seal_archive(&plaintext, entries.len(), org_id.clone())
        .map_err(|e| e.to_string())?;
    let body = serde_json::to_string_pretty(&archive).map_err(|e| e.to_string())?;

    std::fs::create_dir_all(&vault_dir).map_err(|e| format!("mkdir vault dir: {e}"))?;
    let vault_enc_path = vault_dir.join("vault.enc");
    std::fs::write(&vault_enc_path, &body).map_err(|e| format!("write vault.enc: {e}"))?;

    if copy_to_portable {
        let pdir = default_portable_dir(state);
        let _ = std::fs::create_dir_all(&pdir);
        let _ = std::fs::write(pdir.join("vault.enc"), &body);
        let portable_fs = FilesystemEnvelopeTransport::new(&pdir, SyncTier::Tier2Hosted);
        let _ = portable_fs.write_merged_sync(&sealed_entries);
    }

    state.vault_plugins.emit_audit(&VaultAuditEvent {
        action: "vault.export_e2ee".into(),
        tier: storage_cfg.backend.tier(),
        org_id,
        entry_count: entries.len(),
        detail: format!("Encrypted {} vault entries (Argon2id + ChaCha20-Poly1305)", entries.len()),
        timestamp: now,
    });

    Ok((vault_enc_path, entries.len()))
}

/// `cred_rel` is `<integration-id>/<path>` (the part after `__credentials__/`). User-owned key
/// files may always be restored; CLI OAuth sessions only when this device's policy allows them.
fn is_syncable_credential_rel(cred_rel: &str, policy: &CliSessionSyncPolicy) -> bool {
    match cred_rel.split_once('/') {
        Some((id, rel)) => !id.is_empty() && is_syncable_integration_rel(rel, policy),
        None => false,
    }
}

fn resolve_safe_vault_entry_path(
    vault_dir: &Path,
    creds_dir: &Path,
    rel: &str,
) -> Result<(PathBuf, bool), String> {
    if rel.is_empty()
        || rel.contains('\0')
        || rel.contains('\\')
        || rel.starts_with('/')
        || rel.contains("..")
    {
        return Err(format!("unsafe vault entry path '{rel}'"));
    }
    // Reject Windows drive letters like `C:foo` or `C:/foo`
    if rel.as_bytes().get(1) == Some(&b':') || rel.contains(':') {
        return Err(format!("unsafe drive/colon in vault entry path '{rel}'"));
    }

    let (root, inner_rel, is_cred) = if let Some(cred_rel) = rel.strip_prefix("__credentials__/") {
        (creds_dir, cred_rel, true)
    } else {
        (vault_dir, rel, false)
    };
    if inner_rel.is_empty() || inner_rel.starts_with('/') {
        return Err(format!("empty or rooted vault entry path '{rel}'"));
    }

    let mut clean_rel = PathBuf::new();
    for comp in Path::new(inner_rel).components() {
        match comp {
            std::path::Component::Normal(seg) => clean_rel.push(seg),
            _ => return Err(format!("disallowed path component in vault entry '{rel}'")),
        }
    }
    if clean_rel.as_os_str().is_empty() {
        return Err(format!("empty normalized vault entry path '{rel}'"));
    }

    // Walk every existing prefix component to ensure no symlink escapes the vault/credentials root.
    let mut cur = root.to_path_buf();
    for comp in clean_rel.components() {
        cur.push(comp);
        if let Ok(meta) = std::fs::symlink_metadata(&cur) {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "refusing to traverse or delete symlink in vault path '{}'",
                    cur.display()
                ));
            }
        }
    }

    if let Ok(canon_root) = std::fs::canonicalize(root) {
        if cur.exists() {
            let canon_target = std::fs::canonicalize(&cur)
                .map_err(|e| format!("canonicalize vault target {}: {e}", cur.display()))?;
            if !canon_target.starts_with(&canon_root) || canon_target == canon_root {
                return Err(format!("vault path '{rel}' escapes root directory"));
            }
        } else if let Some(parent) = cur.parent() {
            if parent.exists() {
                let canon_parent = std::fs::canonicalize(parent)
                    .map_err(|e| format!("canonicalize vault parent {}: {e}", parent.display()))?;
                if !canon_parent.starts_with(&canon_root) {
                    return Err(format!("vault parent for '{rel}' escapes root directory"));
                }
            }
        }
    }

    Ok((cur, is_cred))
}

fn write_restored_vault_entry(
    vault_dir: &Path,
    creds_dir: &Path,
    rel: &str,
    bytes: &[u8],
    policy: &CliSessionSyncPolicy,
) -> Option<bool> {
    if let Some(cred_rel) = rel.strip_prefix("__credentials__/") {
        if !is_syncable_credential_rel(cred_rel, policy) {
            // A CLI OAuth session this device does not accept: never install it.
            return None;
        }
    }
    let (dst, is_cred) = resolve_safe_vault_entry_path(vault_dir, creds_dir, rel).ok()?;
    if let Some(parent) = dst.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if std::fs::write(&dst, bytes).is_ok() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o600));
        }
        return Some(is_cred);
    }
    None
}

pub fn import_encrypted_vault(
    state: &AppState,
    passphrase: &str,
    explicit_path: Option<&str>,
) -> Result<usize, String> {
    let provider = PassphraseArgon2Provider::new(passphrase).map_err(|e| e.to_string())?;
    let vault_dir = vault_root_dir(state);
    let pdir = default_portable_dir(state);
    let creds_dir = state.integrations.credentials_dir();
    let session_policy = load_cli_session_sync_policy(state);

    let mut restored = 0usize;
    let mut restored_integration_files = 0usize;

    // 1. If no explicit archive file override is given, unlock & merge v2 per-entry envelopes first!
    if explicit_path.map(str::trim).filter(|s| !s.is_empty()).is_none() {
        let local_envelopes = FilesystemEnvelopeTransport::new(&vault_dir, SyncTier::Tier1Local)
            .read_all_sync()
            .unwrap_or_default();
        let portable_envelopes = FilesystemEnvelopeTransport::new(&pdir, SyncTier::Tier2Hosted)
            .read_all_sync()
            .unwrap_or_default();
        let (merged, _) = merge_envelopes(&local_envelopes, &portable_envelopes);
        if !merged.is_empty() {
            for env in &merged {
                if env.deleted {
                    if env.ciphertext_b64.trim().is_empty() {
                        return Err(format!(
                            "tombstone missing authenticated AEAD payload for '{}'",
                            env.rel_path
                        ));
                    }
                    provider.open_entry(env).map_err(|e| {
                        format!(
                            "tombstone AEAD verification failed for '{}': {e}",
                            env.rel_path
                        )
                    })?;
                    if let Some(cred_rel) = env.rel_path.strip_prefix("__credentials__/") {
                        if !is_syncable_credential_rel(cred_rel, &session_policy) {
                            // Never let a synced tombstone sign this device out of a CLI session.
                            continue;
                        }
                    }
                    match resolve_safe_vault_entry_path(&vault_dir, creds_dir, &env.rel_path) {
                        Ok((target, _)) => {
                            if let Ok(meta) = std::fs::symlink_metadata(&target) {
                                if meta.file_type().is_file() {
                                    let _ = std::fs::remove_file(&target);
                                }
                            }
                        }
                        Err(reason) => {
                            tracing::warn!(
                                rel_path = %env.rel_path,
                                error = %reason,
                                "Skipping vault tombstone deletion for unsafe rel_path"
                            );
                        }
                    }
                    continue;
                }
                let pt = provider.open_entry(env).map_err(|e| e.to_string())?;
                if let Some(is_cred) =
                    write_restored_vault_entry(&vault_dir, creds_dir, &env.rel_path, &pt, &session_policy)
                {
                    restored += 1;
                    if is_cred {
                        restored_integration_files += 1;
                    }
                }
            }
            if restored_integration_files > 0 {
                state.integrations.reconcile_restored_vault_integrations();
            }
            let storage_cfg = crate::storage_sync::get_storage_config(state);
            state.vault_plugins.emit_audit(&VaultAuditEvent {
                action: "vault.import_e2ee".into(),
                tier: storage_cfg.backend.tier(),
                org_id: storage_cfg.org_id,
                entry_count: restored,
                detail: format!("Unlocked {restored} per-entry Argon2id envelope(s)"),
                timestamp: Utc::now(),
            });
            return Ok(restored);
        }
    }

    // 2. Fallback / explicit archive path: unlock v2 Argon2id or legacy v1 PBKDF2 `vault.enc`
    let src_path = explicit_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let in_portable = pdir.join("vault.enc");
            if in_portable.is_file() {
                in_portable
            } else {
                vault_dir.join("vault.enc")
            }
        });

    let raw = std::fs::read_to_string(&src_path)
        .map_err(|e| format!("could not read {}: {e}", src_path.display()))?;
    let archive: EncryptedVaultArchive =
        serde_json::from_str(&raw).map_err(|e| format!("invalid vault.enc envelope: {e}"))?;
    let plaintext = provider.open_archive(&archive).map_err(|e| e.to_string())?;

    let entries: BTreeMap<String, String> =
        serde_json::from_slice(&plaintext).map_err(|e| format!("invalid vault payload: {e}"))?;

    for (rel, b64_val) in entries {
        if let Ok(bytes) = B64.decode(&b64_val) {
            if let Some(is_cred) =
                write_restored_vault_entry(&vault_dir, creds_dir, &rel, &bytes, &session_policy)
            {
                restored += 1;
                if is_cred {
                    restored_integration_files += 1;
                }
            }
        }
    }
    if restored_integration_files > 0 {
        state.integrations.reconcile_restored_vault_integrations();
    }
    let storage_cfg = crate::storage_sync::get_storage_config(state);
    state.vault_plugins.emit_audit(&VaultAuditEvent {
        action: "vault.import_e2ee".into(),
        tier: storage_cfg.backend.tier(),
        org_id: storage_cfg.org_id,
        entry_count: restored,
        detail: format!("Unlocked vault.enc archive ({restored} entries)"),
        timestamp: Utc::now(),
    });
    Ok(restored)
}

/// Collect merged opaque E2EE envelopes from `vault/vault-e2ee/` and `portable/vault-e2ee/`.
pub fn load_merged_e2ee_envelopes(state: &AppState) -> Vec<EncryptedVaultEntry> {
    let local_fs = FilesystemEnvelopeTransport::new(vault_root_dir(state), SyncTier::Tier1Local);
    let portable_fs =
        FilesystemEnvelopeTransport::new(default_portable_dir(state), SyncTier::Tier2Hosted);
    let a = local_fs.read_all_sync().unwrap_or_default();
    let b = portable_fs.read_all_sync().unwrap_or_default();
    merge_envelopes(&a, &b).0
}

/// Bi-directionally merge opaque E2EE envelopes (and `vault.enc` snapshot) between this host's
/// vault and a Tier 2 target directory (Replicated Dir / NAS / Syncthing / opt-in Private Git).
pub fn sync_e2ee_envelopes_with_dir(
    state: &AppState,
    target_root: &Path,
) -> Result<(usize, usize), String> {
    let vault_dir = vault_root_dir(state);
    let pdir = default_portable_dir(state);
    let local_fs = FilesystemEnvelopeTransport::new(&vault_dir, SyncTier::Tier1Local);
    let portable_fs = FilesystemEnvelopeTransport::new(&pdir, SyncTier::Tier2Hosted);
    let remote_fs = FilesystemEnvelopeTransport::new(target_root, SyncTier::Tier2Hosted);

    let local_all = load_merged_e2ee_envelopes(state);
    let remote_all = remote_fs.read_all_sync().unwrap_or_default();
    let (merged, report) = merge_envelopes(&local_all, &remote_all);

    if !merged.is_empty() {
        local_fs
            .write_merged_sync(&merged)
            .map_err(|e| format!("write local vault-e2ee: {e}"))?;
        let _ = portable_fs.write_merged_sync(&merged);
        remote_fs
            .write_merged_sync(&merged)
            .map_err(|e| format!("write remote vault-e2ee: {e}"))?;
    }

    // Mirror v2 `vault.enc` archive if present on either side
    let local_arch = vault_dir.join("vault.enc");
    let remote_arch = target_root.join("vault.enc");
    if local_arch.is_file() && !remote_arch.is_file() {
        let _ = std::fs::copy(&local_arch, &remote_arch);
    } else if remote_arch.is_file() && !local_arch.is_file() {
        let _ = std::fs::create_dir_all(&vault_dir);
        let _ = std::fs::copy(&remote_arch, &local_arch);
        let _ = std::fs::create_dir_all(&pdir);
        let _ = std::fs::copy(&remote_arch, pdir.join("vault.enc"));
    }

    Ok((merged.len(), report.updated_from_remote))
}

/// Bi-directionally merge opaque E2EE envelopes directly with a Tier 2 Homelab Peer daemon.
pub async fn sync_e2ee_envelopes_with_peer(
    state: &AppState,
    peer_url: &str,
    bearer_token: Option<&str>,
) -> Result<(usize, usize), String> {
    let peer = PeerHttpEnvelopeTransport::new(peer_url, bearer_token.map(String::from))
        .map_err(|e| e.to_string())?;
    let local_all = load_merged_e2ee_envelopes(state);
    let remote_all = peer.list_envelopes().await.unwrap_or_default();
    let (merged, report) = merge_envelopes(&local_all, &remote_all);

    if !merged.is_empty() {
        let vault_dir = vault_root_dir(state);
        let pdir = default_portable_dir(state);
        let local_fs = FilesystemEnvelopeTransport::new(&vault_dir, SyncTier::Tier1Local);
        let portable_fs = FilesystemEnvelopeTransport::new(&pdir, SyncTier::Tier2Hosted);
        local_fs
            .write_merged_sync(&merged)
            .map_err(|e| format!("write local vault-e2ee: {e}"))?;
        let _ = portable_fs.write_merged_sync(&merged);
        let _ = peer.push_envelopes(&merged).await.map_err(|e| e.to_string())?;
    }
    Ok((merged.len(), report.updated_from_remote))
}

// ============================================================================
// HTTP REST API Handlers (`/api/v1/secrets*`)
// ============================================================================

#[derive(Debug, Deserialize)]
pub struct ListSecretsQuery {
    #[serde(default)]
    pub project_id: Option<String>,
}

/// `GET /api/v1/secrets` — List secret metadata (optionally filtered to secrets owned by or
/// cross-project-shared with `project_id`). Never returns raw secret values!
pub async fn api_list_secrets(
    State(state): State<AppState>,
    Query(q): Query<ListSecretsQuery>,
) -> ApiResult<Value> {
    let all = state
        .store
        .list_project_secrets()
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let filtered: Vec<ProjectSecretSpec> = all
        .into_iter()
        .filter(|s| match q.project_id.as_deref() {
            Some(pid) if !pid.trim().is_empty() => is_secret_accessible_to_project(s, pid),
            _ => true,
        })
        .map(|s| hydrate_secret_status(&state, s))
        .collect();

    let e2ee_envelopes = load_merged_e2ee_envelopes(&state);
    let vault_enc_exists = !e2ee_envelopes.is_empty()
        || vault_root_dir(&state).join("vault.enc").is_file()
        || default_portable_dir(&state).join("vault.enc").is_file();

    Ok(Json(json!({
        "ok": true,
        "secrets": filtered,
        "external_clis": detect_external_secret_clis(),
        "e2ee_vault_backup_present": vault_enc_exists,
        "e2ee_envelope_count": e2ee_envelopes.len(),
    })))
}

/// `POST /api/v1/secrets` — Create a Project Secret (Local Vault OR External Secret Manager ref).
pub async fn api_create_secret(
    State(state): State<AppState>,
    Json(req): Json<CreateProjectSecretRequest>,
) -> ApiResult<Value> {
    let name = req.name.trim().to_string();
    if name.is_empty() {
        return Err(api_err(StatusCode::BAD_REQUEST, "Secret name is required"));
    }
    if req.source != SecretSource::LocalVault
        && req
            .external_ref
            .as_deref()
            .map(|s| s.trim().is_empty())
            .unwrap_or(true)
    {
        return Err(api_err(
            StatusCode::BAD_REQUEST,
            "external_ref URI is required for external secret managers (e.g. op://..., bw://..., vault://..., env://...)",
        ));
    }

    let id = metrodeck_protocol::unique_id(&name, "sec");
    if req.source == SecretSource::LocalVault {
        if let Some(val) = req.value.as_deref().filter(|s| !s.is_empty()) {
            save_local_secret_value(&state, &id, val)
                .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        }
    }

    let now = Utc::now();
    let spec = ProjectSecretSpec {
        id: id.clone(),
        name,
        description: req.description.trim().to_string(),
        kind: req.kind,
        source: req.source,
        external_ref: req
            .external_ref
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        injection_mode: req.injection_mode,
        env_var_name: req
            .env_var_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        owner_project_id: req
            .owner_project_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        shared_with_projects: req.shared_with_projects,
        target_infra_id: req
            .target_infra_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        ssh_host_hint: req
            .ssh_host_hint
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        require_approval: req.require_approval,
        org_id: None,
        is_set: false,
        created_at: now,
        updated_at: now,
    };

    let (saved, seq) = state
        .store
        .upsert_project_secret(spec)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(json!({
        "ok": true,
        "secret": hydrate_secret_status(&state, saved),
        "seq": seq,
    })))
}

/// `PATCH /api/v1/secrets/{id}` — Rotate secret, update external ref, or grant/revoke cross-project access.
pub async fn api_update_secret(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<UpdateProjectSecretRequest>,
) -> ApiResult<Value> {
    let mut spec = state
        .store
        .get_project_secret(&id)
        .map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;

    if let Some(n) = req.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        spec.name = n.to_string();
    }
    if let Some(d) = req.description {
        spec.description = d.trim().to_string();
    }
    if let Some(k) = req.kind {
        spec.kind = k;
    }
    if let Some(s) = req.source {
        spec.source = s;
    }
    if let Some(er) = req.external_ref {
        let t = er.trim().to_string();
        spec.external_ref = if t.is_empty() { None } else { Some(t) };
    }
    if let Some(im) = req.injection_mode {
        spec.injection_mode = im;
    }
    if let Some(ev) = req.env_var_name {
        let t = ev.trim().to_string();
        spec.env_var_name = if t.is_empty() { None } else { Some(t) };
    }
    if let Some(shared) = req.shared_with_projects {
        spec.shared_with_projects = shared;
    }
    if let Some(infra) = req.target_infra_id {
        let t = infra.trim().to_string();
        spec.target_infra_id = if t.is_empty() { None } else { Some(t) };
    }
    if let Some(hint) = req.ssh_host_hint {
        let t = hint.trim().to_string();
        spec.ssh_host_hint = if t.is_empty() { None } else { Some(t) };
    }
    if let Some(ra) = req.require_approval {
        spec.require_approval = ra;
    }
    if let Some(val) = req.value.as_deref().filter(|s| !s.is_empty()) {
        save_local_secret_value(&state, &spec.id, val)
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    }

    let (saved, seq) = state
        .store
        .upsert_project_secret(spec)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(json!({
        "ok": true,
        "secret": hydrate_secret_status(&state, saved),
        "seq": seq,
    })))
}

/// `DELETE /api/v1/secrets/{id}` — Remove secret metadata and wipe its local Vault file.
pub async fn api_delete_secret(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Value> {
    let seq = state
        .store
        .delete_project_secret(&id)
        .map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;
    delete_local_secret_value(&state, &id);
    Ok(Json(json!({
        "ok": true,
        "deleted_id": id,
        "seq": seq,
    })))
}

/// `POST /api/v1/secrets/{id}/verify` — Test host-side resolution (Local Vault or 1Password/Bitwarden/Vault/Env)
/// WITHOUT ever returning the raw secret value over HTTP!
pub async fn api_verify_secret(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Value> {
    let spec = state
        .store
        .get_project_secret(&id)
        .map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;
    match resolve_secret_value(&state, &spec).await {
        Ok(val) => Ok(Json(json!({
            "ok": true,
            "id": spec.id,
            "source": spec.source,
            "resolved_bytes": val.len(),
            "message": format!("Resolved cleanly on host ({} bytes — value kept strictly private)", val.len()),
        }))),
        Err(msg) => Ok(Json(json!({
            "ok": false,
            "id": spec.id,
            "source": spec.source,
            "error": msg,
        }))),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct VerifyAllSecretsQuery {
    /// Optional backend family filter (`bitwarden`, `one_password`, `hashicorp_vault`,
    /// `infisical`, `host_env`, `local_vault`).
    #[serde(default)]
    pub backend: Option<String>,
}

/// `POST /api/v1/secrets/verify-all` — Resolve every Project Secret and vault-backed Integration
/// on this host and report which ones are inaccessible (values are never returned).
pub async fn api_verify_all_secrets(
    State(state): State<AppState>,
    Query(q): Query<VerifyAllSecretsQuery>,
) -> ApiResult<Value> {
    let filter = q.backend.as_deref().map(str::trim).filter(|s| !s.is_empty());
    Ok(Json(crate::secret_access::verify_secret_access(&state, filter).await))
}

/// `POST /api/v1/secrets/vault/export-e2ee` — Encrypt local Vault into per-entry Argon2id E2EE envelopes + `vault.enc`.
pub async fn api_export_e2ee_vault(
    State(state): State<AppState>,
    Json(req): Json<ExportEncryptedVaultRequest>,
) -> ApiResult<Value> {
    let (path, count) = export_encrypted_vault(&state, &req.passphrase, req.copy_to_portable)
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({
        "ok": true,
        "vault_enc_path": path,
        "encrypted_entries": count,
        "copied_to_portable": req.copy_to_portable,
        "kdf": "argon2id",
        "message": format!("Encrypted {count} Vault item(s) with Argon2id + ChaCha20-Poly1305 (per-entry E2EE envelopes + vault.enc)"),
    })))
}

/// `POST /api/v1/secrets/vault/import-e2ee` — Unlock & restore Argon2id per-entry envelopes or legacy `vault.enc`.
pub async fn api_import_e2ee_vault(
    State(state): State<AppState>,
    Json(req): Json<ImportEncryptedVaultRequest>,
) -> ApiResult<Value> {
    let restored = import_encrypted_vault(&state, &req.passphrase, req.path.as_deref())
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({
        "ok": true,
        "restored_entries": restored,
        "message": format!("Unlocked E2EE Vault and restored {restored} secret file(s) to local Vault"),
    })))
}

#[derive(Debug, Deserialize)]
pub struct PushE2eeEnvelopesRequest {
    #[serde(default)]
    pub envelopes: Vec<EncryptedVaultEntry>,
}

/// `GET /api/v1/secrets/vault/e2ee/envelopes` — Serve opaque E2EE ciphertext envelopes for Tier 2
/// Homelab Peer / Mobile sync (zero plaintext secrets ever leave the host).
pub async fn api_list_e2ee_envelopes(State(state): State<AppState>) -> ApiResult<Value> {
    let envelopes = load_merged_e2ee_envelopes(&state);
    Ok(Json(json!({
        "ok": true,
        "count": envelopes.len(),
        "envelopes": envelopes,
    })))
}

/// `POST /api/v1/secrets/vault/e2ee/envelopes` — Conflict-free LWW merge of opaque E2EE ciphertext
/// envelopes pushed from a peer MetroDeck daemon or Mobile device.
pub async fn api_push_e2ee_envelopes(
    State(state): State<AppState>,
    Json(req): Json<PushE2eeEnvelopesRequest>,
) -> ApiResult<Value> {
    let vault_dir = vault_root_dir(&state);
    let pdir = default_portable_dir(&state);
    let local_fs = FilesystemEnvelopeTransport::new(&vault_dir, SyncTier::Tier1Local);
    let portable_fs = FilesystemEnvelopeTransport::new(&pdir, SyncTier::Tier2Hosted);

    let existing = load_merged_e2ee_envelopes(&state);
    let (merged, report) = merge_envelopes(&existing, &req.envelopes);

    local_fs
        .write_merged_sync(&merged)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let _ = portable_fs.write_merged_sync(&merged);

    let storage_cfg = crate::storage_sync::get_storage_config(&state);
    state.vault_plugins.emit_audit(&VaultAuditEvent {
        action: "vault.peer_sync_e2ee".into(),
        tier: storage_cfg.backend.tier(),
        org_id: storage_cfg.org_id,
        entry_count: merged.len(),
        detail: format!("Merged {} incoming opaque E2EE envelope(s)", req.envelopes.len()),
        timestamp: Utc::now(),
    });

    Ok(Json(json!({
        "ok": true,
        "report": report,
        "count": merged.len(),
        "envelopes": merged,
    })))
}

/// `GET /api/v1/tiers/capabilities` — Unified 3-tier status across Data Sync, Secrets Vault,
/// and installed Tier 3 Enterprise expansion plugins.
pub async fn api_tiers_capabilities(State(state): State<AppState>) -> ApiResult<Value> {
    let storage_cfg = crate::storage_sync::get_storage_config(&state);
    let data_tier = storage_cfg.backend.tier();
    let e2ee_envelopes = load_merged_e2ee_envelopes(&state);
    let e2ee_present = !e2ee_envelopes.is_empty()
        || vault_root_dir(&state).join("vault.enc").is_file()
        || default_portable_dir(&state).join("vault.enc").is_file();
    let profile = crate::account_sync::get_or_init_profile(&state);
    let vault_tier = if state.vault_plugins.has_enterprise_plugins() {
        SyncTier::Tier3Enterprise
    } else if storage_cfg.include_e2ee_vault && data_tier != SyncTier::Tier1Local {
        SyncTier::Tier2Hosted
    } else if matches!(
        profile.default_secret_vault.as_deref(),
        Some("bitwarden" | "one_password" | "hashicorp_vault" | "infisical")
    ) {
        SyncTier::Tier2Hosted
    } else {
        SyncTier::Tier1Local
    };

    Ok(Json(json!({
        "ok": true,
        "data_sync_tier": data_tier,
        "vault_tier": vault_tier,
        "storage_backend": storage_cfg.backend,
        "include_e2ee_vault": storage_cfg.include_e2ee_vault,
        "peer_endpoint": storage_cfg.peer_endpoint,
        "e2ee_vault_present": e2ee_present,
        "e2ee_envelope_count": e2ee_envelopes.len(),
        "default_secret_vault": profile.default_secret_vault,
        "org_id": storage_cfg.org_id,
        "enterprise_plugins": state.vault_plugins.list_descriptors(),
        "tiers": {
            "tier1_local": {
                "label": "Tier 1 · Local-Only",
                "summary": "Local client connecting directly to your VMs & Stations. Data and secrets stay strictly on this host.",
                "storage_backends": ["local"],
                "vault_backends": ["local_vault", "host_env"],
            },
            "tier2_hosted": {
                "label": "Tier 2 · Hosted & Mobile Sync",
                "summary": "Self-hosted or cloud synced Data + E2EE Vault enabling Mobile & multi-device access anywhere.",
                "storage_backends": ["homelab_peer", "replicated_dir", "google_drive", "private_git"],
                "vault_backends": ["e2ee_envelopes", "bitwarden", "one_password", "hashicorp_vault", "infisical"],
            },
            "tier3_enterprise": {
                "label": "Tier 3 · Enterprise / Scale Plugin",
                "summary": "Pluggable Enterprise upgrade for multi-tenant Orgs, RBAC, SAML/SCIM, KMS/HSM, HA Postgres/S3, and SIEM audit streaming.",
                "storage_backends": ["external_db"],
                "plugins_loaded": state.vault_plugins.list_descriptors().len(),
            },
        },
    })))
}

async fn build_bitwarden_status_json(state: &AppState) -> Value {
    let cfg = load_bitwarden_config(state);
    let bw_installed = resolve_bw_binary(Some(state)).is_some();
    let bws_installed = resolve_bws_binary(Some(state)).is_some();
    let has_session = read_bw_session_env_or_vault(Some(state)).is_some();
    let has_api_key = read_bw_vault_secret(state, "client_id.token").is_some()
        && read_bw_vault_secret(state, "client_secret.token").is_some();
    let has_bws_token = read_bws_token_env_or_vault(Some(state)).is_some();

    let mut cli_status = "unauthenticated".to_string();
    let mut detected_email = cfg.email.clone();
    let mut detected_server = cfg.server_url.clone();
    let mut detail: Option<String> = None;
    let mut bws_secret_count: Option<usize> = None;

    if cfg.mode == "secrets_manager" && bws_installed && has_bws_token {
        match run_bws_cli(Some(state), &["secret", "list", "--output", "json"]).await {
            Ok(raw) => {
                if let Ok(arr) = serde_json::from_str::<Vec<Value>>(&raw) {
                    bws_secret_count = Some(arr.len());
                    cli_status = "unlocked".to_string();
                    if arr.is_empty() {
                        detail = Some(
                            "The access token works, but its machine account cannot see any secrets. \
                             In Bitwarden Secrets Manager, give this machine account access to the \
                             project(s) holding your secrets."
                                .to_string(),
                        );
                    }
                }
            }
            Err(e) => {
                detail = Some(e);
            }
        }
    } else if bw_installed {
        match run_bw_cli(Some(state), &["status"], &[]).await {
            Ok(out) => {
                if let Ok(v) = serde_json::from_str::<Value>(&out) {
                    if let Some(st) = v.get("status").and_then(|s| s.as_str()) {
                        cli_status = st.to_string();
                    }
                    if let Some(em) = v
                        .get("userEmail")
                        .and_then(|s| s.as_str())
                        .filter(|s| !s.is_empty())
                    {
                        detected_email = Some(em.to_string());
                    }
                    if let Some(srv) = v
                        .get("serverUrl")
                        .and_then(|s| s.as_str())
                        .filter(|s| !s.is_empty())
                    {
                        detected_server = srv.to_string();
                    }
                }
            }
            Err(e) => {
                detail = Some(e);
            }
        }
    }

    let unlocked = cli_status == "unlocked";
    let connected = if cfg.mode == "secrets_manager" {
        bws_installed && has_bws_token && bws_secret_count.is_some()
    } else {
        unlocked || (bw_installed && has_session && cli_status != "unauthenticated")
    };

    json!({
        "ok": true,
        "mode": cfg.mode,
        "server_url": detected_server,
        "email": detected_email,
        "bw_installed": bw_installed,
        "bws_installed": bws_installed,
        "has_api_key": has_api_key,
        "has_session": has_session,
        "has_bws_token": has_bws_token,
        "bws_secret_count": bws_secret_count,
        "cli_status": cli_status,
        "unlocked": unlocked,
        "connected": connected,
        "detail": detail,
        "updated_at": cfg.updated_at,
    })
}

/// `GET /api/v1/secrets/bitwarden/status` — Inspect live Bitwarden / Vaultwarden connection state.
pub async fn api_bitwarden_status(State(state): State<AppState>) -> ApiResult<Value> {
    Ok(Json(build_bitwarden_status_json(&state).await))
}

/// `POST /api/v1/secrets/bitwarden/configure` — Save server URL (Bitwarden cloud or self-hosted
/// Vaultwarden), mode (`vault` vs `secrets_manager`), and optional vaulted API key / session / BWS token.
pub async fn api_bitwarden_configure(
    State(state): State<AppState>,
    Json(req): Json<ConfigureBitwardenRequest>,
) -> ApiResult<Value> {
    let mut cfg = load_bitwarden_config(&state);
    let old_server_url = cfg.server_url.clone();
    if let Some(mode) = req.mode.as_deref().map(str::trim) {
        if mode == "vault" || mode == "secrets_manager" {
            cfg.mode = mode.to_string();
        }
    }
    if let Some(url) = req.server_url.as_deref().map(str::trim) {
        let next_url = if url.is_empty() {
            default_bw_server_url()
        } else {
            url.trim_end_matches('/').to_string()
        };
        crate::extensions::validate_outbound_http_url(&next_url, &[])
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, format!("invalid Bitwarden server_url: {e}")))?;
        cfg.server_url = next_url;
    }
    if let Some(em) = req.email.as_deref().map(str::trim) {
        cfg.email = if em.is_empty() {
            None
        } else {
            Some(em.to_string())
        };
    }
    // Security (SRV-R3-H1): Clear stored Bitwarden credentials whenever the server origin changes
    // unless explicitly re-submitted in this request.
    let origin_changed = crate::net_security::endpoint_origin_changed(
        Some(&old_server_url),
        Some(&cfg.server_url),
    );
    if origin_changed {
        let bw_dir = vault_root_dir(&state).join("bitwarden");
        for (file, resubmitted) in [
            ("client_id.token", req.client_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_some()),
            ("client_secret.token", req.client_secret.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_some()),
            ("session.token", req.session_key.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_some()),
            ("bws.token", req.bws_access_token.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_some()),
        ] {
            if !resubmitted {
                let _ = std::fs::remove_file(bw_dir.join(file));
            }
        }
    }
    cfg.updated_at = Some(Utc::now().to_rfc3339());
    save_bitwarden_config(&state, &cfg).map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    if let Some(cid) = req.client_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        write_bw_vault_secret(&state, "client_id.token", cid)
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    }
    if let Some(csec) = req
        .client_secret
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        write_bw_vault_secret(&state, "client_secret.token", csec)
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    }
    if let Some(sess) = req
        .session_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        write_bw_vault_secret(&state, "session.token", sess)
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    }
    if let Some(bws_tok) = req
        .bws_access_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        write_bw_vault_secret(&state, "bws.token", bws_tok)
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    }

    // Auto-install standalone `bws` binary seamlessly on first Secrets Manager connect!
    if cfg.mode == "secrets_manager" && read_bws_token_env_or_vault(Some(&state)).is_some() {
        ensure_bws_installed(&state)
            .await
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
        // Verify the access token immediately so invalid tokens surface right away
        run_bws_cli(Some(&state), &["secret", "list", "--output", "json"])
            .await
            .map_err(|e| {
                api_err(
                    StatusCode::BAD_REQUEST,
                    format!("Bitwarden Secrets Manager authentication failed: {e}"),
                )
            })?;
    }

    // Apply server URL to `bw` CLI when installed (non-fatal if already logged into same server)
    if cfg.mode == "vault" && resolve_bw_binary(Some(&state)).is_some() {
        let _ = run_bw_cli(Some(&state), &["config", "server", &cfg.server_url], &[]).await;
        // If API key was provided and CLI is unauthenticated, log in via API key automatically!
        if let (Some(cid), Some(csec)) = (
            read_bw_vault_secret(&state, "client_id.token"),
            read_bw_vault_secret(&state, "client_secret.token"),
        ) {
            let cur_status = run_bw_cli(Some(&state), &["status"], &[])
                .await
                .unwrap_or_default();
            if cur_status.contains("\"unauthenticated\"") || cur_status.is_empty() {
                let _ = run_bw_cli(
                    Some(&state),
                    &["login", "--apikey"],
                    &[("BW_CLIENTID", &cid), ("BW_CLIENTSECRET", &csec)],
                )
                .await;
            }
        }
    }

    state.integrations.reconcile_restored_vault_integrations();
    let mut status = build_bitwarden_status_json(&state).await;
    // Verify every stored Bitwarden reference right away, so a token or session that is valid
    // but lacks access to the secrets this workspace uses is reported at setup time.
    status["access_check"] =
        crate::secret_access::verify_secret_access(&state, Some("bitwarden")).await;
    Ok(Json(status))
}

/// `POST /api/v1/secrets/bitwarden/unlock` — Unlock Bitwarden vault and save ONLY `BW_SESSION`
/// in local `0600` vault. Master password is passed via env var and never persisted.
pub async fn api_bitwarden_unlock(
    State(state): State<AppState>,
    Json(req): Json<UnlockBitwardenRequest>,
) -> ApiResult<Value> {
    if let Some(sess) = req
        .session_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        write_bw_vault_secret(&state, "session.token", sess)
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        return Ok(Json(build_bitwarden_status_json(&state).await));
    }

    let password = req
        .master_password
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| api_err(StatusCode::BAD_REQUEST, "master_password or session_key is required"))?;

    if resolve_bw_binary(Some(&state)).is_none() {
        return Err(api_err(
            StatusCode::BAD_REQUEST,
            "'bw' CLI is not installed yet — click 'Install Bitwarden CLI' first",
        ));
    }

    let cfg = load_bitwarden_config(&state);
    // Ensure logged in via API key or email/password (+ optional TOTP) if unauthenticated
    let st_raw = run_bw_cli(Some(&state), &["status"], &[])
        .await
        .unwrap_or_default();
    if st_raw.contains("\"unauthenticated\"") || st_raw.is_empty() {
        let _ = run_bw_cli(Some(&state), &["config", "server", &cfg.server_url], &[]).await;
        if let (Some(cid), Some(csec)) = (
            read_bw_vault_secret(&state, "client_id.token"),
            read_bw_vault_secret(&state, "client_secret.token"),
        ) {
            run_bw_cli(
                Some(&state),
                &["login", "--apikey"],
                &[("BW_CLIENTID", &cid), ("BW_CLIENTSECRET", &csec)],
            )
            .await
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, format!("Bitwarden API key login failed: {e}")))?;
        } else if let Some(email) = cfg.email.as_deref().filter(|s| !s.is_empty()) {
            let totp = req.totp_code.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let mut login_args: Vec<&str> = vec!["login", email, "--passwordenv", "BW_MASTER_PW"];
            if let Some(code) = totp {
                login_args.extend(["--method", "0", "--code", code]);
            }
            login_args.push("--raw");
            let sess = run_bw_cli(
                Some(&state),
                &login_args,
                &[("BW_MASTER_PW", password)],
            )
            .await
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, format!("Sign-in failed (if you use 2FA, enter your 6-digit code or switch to Personal API Key): {e}")))?;
            if !sess.trim().is_empty() {
                write_bw_vault_secret(&state, "session.token", sess.trim())
                    .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
                let _ = run_bw_cli(Some(&state), &["sync"], &[]).await;
                state.integrations.reconcile_restored_vault_integrations();
                return Ok(Json(build_bitwarden_status_json(&state).await));
            }
        } else {
            return Err(api_err(
                StatusCode::BAD_REQUEST,
                "Enter your Email or Personal API Key first",
            ));
        }
    }

    let sess = run_bw_cli(
        Some(&state),
        &["unlock", "--passwordenv", "BW_MASTER_PW", "--raw"],
        &[("BW_MASTER_PW", password)],
    )
    .await
    .map_err(|e| api_err(StatusCode::BAD_REQUEST, format!("Bitwarden unlock failed: {e}")))?;

    if sess.trim().is_empty() {
        return Err(api_err(StatusCode::BAD_REQUEST, "Bitwarden unlock returned empty session key"));
    }

    write_bw_vault_secret(&state, "session.token", sess.trim())
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    // Sync vault items right after unlock
    let _ = run_bw_cli(Some(&state), &["sync"], &[]).await;

    Ok(Json(build_bitwarden_status_json(&state).await))
}

/// `POST /api/v1/secrets/bitwarden/disconnect` — Lock `bw` and wipe vaulted session / tokens.
pub async fn api_bitwarden_disconnect(State(state): State<AppState>) -> ApiResult<Value> {
    if resolve_bw_binary(Some(&state)).is_some() {
        let _ = run_bw_cli(Some(&state), &["lock"], &[]).await;
    }
    clear_bw_vault_secrets(&state);
    Ok(Json(build_bitwarden_status_json(&state).await))
}

/// `POST /api/v1/secrets/bitwarden/install-cli` — 1-click isolated installation of `@bitwarden/cli`
/// inside `data/credentials/bitwarden/cli` (no sudo, no global npm side effects).
pub async fn api_bitwarden_install_cli(State(state): State<AppState>) -> ApiResult<Value> {
    if resolve_bw_binary(Some(&state)).is_some() {
        return Ok(Json(build_bitwarden_status_json(&state).await));
    }
    if !cli_available("npm") {
        return Err(api_err(
            StatusCode::BAD_REQUEST,
            "npm is not available on this host. Install Node.js or download the official `bw` binary from bitwarden.com/help/cli",
        ));
    }
    let prefix_dir = state.config.credentials_dir.join("bitwarden").join("cli");
    std::fs::create_dir_all(&prefix_dir)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, format!("mkdir failed: {e}")))?;

    let output = tokio::time::timeout(
        Duration::from_secs(180),
        Command::new("npm")
            .args([
                "install",
                "--no-audit",
                "--no-fund",
                "--prefix",
                &prefix_dir.to_string_lossy(),
                "@bitwarden/cli",
            ])
            .output(),
    )
    .await
    .map_err(|_| api_err(StatusCode::GATEWAY_TIMEOUT, "Installing @bitwarden/cli timed out after 3m"))?
    .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, format!("failed to run npm: {e}")))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(api_err(
            StatusCode::BAD_REQUEST,
            format!("Failed to install @bitwarden/cli: {stderr}"),
        ));
    }

    Ok(Json(build_bitwarden_status_json(&state).await))
}

/// `POST /api/v1/secrets/bitwarden/install-bws` — 1-click download of official standalone `bws`
/// Rust binary from `bitwarden/sdk-sm` GitHub Releases into `data/credentials/bitwarden/bin/bws`.
pub async fn api_bitwarden_install_bws(State(state): State<AppState>) -> ApiResult<Value> {
    ensure_bws_installed(&state)
        .await
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(build_bitwarden_status_json(&state).await))
}

/// `GET /api/v1/secrets/bitwarden/secrets` — List secret KEYS & UUIDs accessible to the configured
/// Bitwarden Secrets Manager Machine Account (NEVER returns raw secret values!).
pub async fn api_bitwarden_list_bws_secrets(State(state): State<AppState>) -> ApiResult<Value> {
    let raw = run_bws_cli(Some(&state), &["secret", "list", "--output", "json"])
        .await
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    let items: Vec<Value> = serde_json::from_str(&raw)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, format!("invalid bws JSON: {e}")))?;
    let safe_items: Vec<Value> = items
        .into_iter()
        .map(|it| {
            let key = it.get("key").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let id = it.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let project_id = it.get("projectId").and_then(|v| v.as_str()).map(String::from);
            json!({
                "id": id,
                "key": key,
                "project_id": project_id,
                "ref_by_key": format!("bws://{key}"),
                "ref_by_id": format!("bws://{id}"),
            })
        })
        .collect();
    Ok(Json(json!({
        "ok": true,
        "secrets": safe_items,
    })))
}

#[derive(Debug, Deserialize)]
pub struct CreateBitwardenSecretRequest {
    pub key: String,
    pub value: String,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

/// `GET /api/v1/secrets/bitwarden/projects` — List Bitwarden Secrets Manager projects accessible
/// to the configured Machine Account.
pub async fn api_bitwarden_list_bws_projects(State(state): State<AppState>) -> ApiResult<Value> {
    let raw = run_bws_cli(Some(&state), &["project", "list", "--output", "json"])
        .await
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    let items: Vec<Value> = serde_json::from_str(&raw)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, format!("invalid bws projects JSON: {e}")))?;
    let projects: Vec<Value> = items
        .into_iter()
        .map(|it| {
            json!({
                "id": it.get("id").and_then(|v| v.as_str()).unwrap_or(""),
                "name": it.get("name").and_then(|v| v.as_str()).unwrap_or(""),
                "read": true,
                "write": true,
            })
        })
        .collect();
    Ok(Json(json!({
        "ok": true,
        "projects": projects,
    })))
}

/// `POST /api/v1/secrets/bitwarden/secrets` — Create a secret (SSH key, API token, env var, etc.)
/// directly inside Bitwarden Secrets Manager via `bws secret create`.
pub async fn api_bitwarden_create_bws_secret(
    State(state): State<AppState>,
    Json(req): Json<CreateBitwardenSecretRequest>,
) -> ApiResult<Value> {
    let key = req.key.trim();
    if key.is_empty() {
        return Err(api_err(StatusCode::BAD_REQUEST, "Secret key name is required"));
    }
    if req.value.is_empty() {
        return Err(api_err(StatusCode::BAD_REQUEST, "Secret value is required"));
    }
    let project_id = req
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| api_err(StatusCode::BAD_REQUEST, "Bitwarden project_id is required"))?;

    // Put all flags BEFORE `--` so values starting with `-` (e.g. `-----BEGIN OPENSSH PRIVATE KEY-----`)
    // are always parsed as positional `<VALUE>` instead of CLI flags!
    let mut args: Vec<&str> = vec!["secret", "create", "--output", "json", "--color", "no"];
    let note_clean = req.note.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if let Some(n) = note_clean {
        args.push("--note");
        args.push(n);
    }
    args.push("--");
    args.push(key);
    args.push(&req.value);
    args.push(project_id);

    let raw = run_bws_cli(Some(&state), &args).await.map_err(|e| {
        if e.to_lowercase().contains("403") || e.to_lowercase().contains("permission") {
            api_err(
                StatusCode::FORBIDDEN,
                format!("Permission denied: grant Read & Write access to this Machine Account on the Bitwarden project ({e})"),
            )
        } else {
            api_err(StatusCode::BAD_REQUEST, e)
        }
    })?;

    let created: Value = serde_json::from_str(&raw)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, format!("invalid bws JSON: {e}")))?;
    let id = created
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    Ok(Json(json!({
        "ok": true,
        "secret": {
            "id": id,
            "key": key,
            "project_id": project_id,
            "ref_by_key": format!("bws://{key}"),
            "ref_by_id": format!("bws://{id}"),
        },
    })))
}

/// `DELETE /api/v1/secrets/bitwarden/secrets/{id}` — Delete a secret from Bitwarden Secrets Manager.
pub async fn api_bitwarden_delete_bws_secret(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Value> {
    let sid = id.trim();
    if sid.is_empty() {
        return Err(api_err(StatusCode::BAD_REQUEST, "secret id is required"));
    }
    run_bws_cli(Some(&state), &["secret", "delete", sid])
        .await
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "ok": true, "deleted_id": sid })))
}

/// `POST /api/v1/secrets/bitwarden/test` — Test resolving a `bw://` or `bws://` URI on the host
/// without ever returning the raw secret value over HTTP!
pub async fn api_bitwarden_test(
    State(state): State<AppState>,
    Json(req): Json<TestBitwardenRefRequest>,
) -> ApiResult<Value> {
    let raw = req.secret_ref.trim();
    if !(raw.starts_with("bw://") || raw.starts_with("bws://")) {
        return Err(api_err(
            StatusCode::BAD_REQUEST,
            "Reference must start with bw:// or bws://",
        ));
    }
    match resolve_bitwarden_uri(Some(&state), raw).await {
        Ok(val) => Ok(Json(json!({
            "ok": true,
            "resolved_bytes": val.len(),
            "message": format!("Resolved cleanly ({} bytes — value kept private on host)", val.len()),
        }))),
        Err(err) => Ok(Json(json!({
            "ok": false,
            "error": err,
        }))),
    }
}

// ============================================================================
// Default Secret Vault Preference & One-Click Integration Secret Migration
// ============================================================================

pub fn parse_vault_source(vault: &str) -> Option<SecretSource> {
    match vault.trim().to_ascii_lowercase().as_str() {
        "bitwarden" | "bitwarden_sm" | "bws" | "bw" => Some(SecretSource::Bitwarden),
        "one_password" | "1password" | "op" => Some(SecretSource::OnePassword),
        "hashicorp_vault" | "vault" => Some(SecretSource::HashicorpVault),
        "infisical" => Some(SecretSource::Infisical),
        _ => None,
    }
}

pub fn normalize_vault_name(vault: &str) -> String {
    match vault.trim().to_ascii_lowercase().as_str() {
        "bitwarden" | "bitwarden_sm" | "bws" | "bw" => "bitwarden".into(),
        "one_password" | "1password" | "op" => "one_password".into(),
        "hashicorp_vault" | "vault" => "hashicorp_vault".into(),
        "infisical" => "infisical".into(),
        _ => "local_host".into(),
    }
}

fn is_bitwarden_ready(state: &AppState) -> bool {
    let cfg = load_bitwarden_config(state);
    if cfg.mode == "secrets_manager" {
        read_bws_token_env_or_vault(Some(state)).is_some()
    } else {
        read_bw_session_env_or_vault(Some(state)).is_some()
            || read_bws_token_env_or_vault(Some(state)).is_some()
    }
}

/// Return `(vault_name, optional_target)` from the synced `SetupSyncProfile`.
/// If unset explicitly, defaults to `"local_host"` (or `"bitwarden"` when Bitwarden is already configured).
pub fn get_default_secret_vault(state: &AppState) -> (String, Option<String>) {
    let profile = crate::account_sync::get_or_init_profile(state);
    if let Some(ref v) = profile.default_secret_vault {
        return (normalize_vault_name(v), profile.default_vault_target.clone());
    }
    if is_bitwarden_ready(state) {
        return ("bitwarden".into(), profile.default_vault_target.clone());
    }
    ("local_host".into(), None)
}

/// Return `Some((SecretSource, target))` when the user has explicitly selected an external
/// default secret vault AND that vault is currently ready on this host.
pub fn get_active_default_external_vault(
    state: &AppState,
) -> Option<(SecretSource, Option<String>)> {
    let profile = crate::account_sync::get_or_init_profile(state);
    let raw = profile.default_secret_vault.as_deref()?;
    let src = parse_vault_source(raw)?;
    let ready = match src {
        SecretSource::Bitwarden => is_bitwarden_ready(state),
        SecretSource::OnePassword => crate::secrets_providers::is_onepassword_ready(state),
        SecretSource::HashicorpVault => crate::secrets_providers::is_hashicorp_vault_ready(state),
        SecretSource::Infisical => cli_available("infisical"),
        _ => false,
    };
    if ready {
        Some((src, profile.default_vault_target))
    } else {
        None
    }
}

fn ref_matches_vault(uri: &str, vault_name: &str) -> bool {
    let l = uri.trim().to_ascii_lowercase();
    match vault_name {
        "bitwarden" => l.starts_with("bws://") || l.starts_with("bw://"),
        "one_password" => l.starts_with("op://"),
        "hashicorp_vault" => l.starts_with("vault://"),
        "infisical" => l.starts_with("infisical://"),
        _ => false,
    }
}

fn build_vault_audit_summary(state: &AppState, default_vault: &str) -> Value {
    let integrations = state
        .store
        .list_provider_integrations()
        .unwrap_or_default();
    let mut total_connected = 0usize;
    let mut in_default_vault = 0usize;
    let mut in_other_vault = 0usize;
    let mut in_local_disk = 0usize;
    let mut oauth_cli = 0usize;

    for intg in &integrations {
        if intg.status != metrodeck_protocol::IntegrationStatus::Connected {
            continue;
        }
        total_connected += 1;
        if intg.auth_method == metrodeck_protocol::IntegrationAuthMethod::CliOAuth {
            oauth_cli += 1;
            continue;
        }
        if let Some(ext) = intg
            .metadata
            .get("external_secret_ref")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            if default_vault != "local_host" && ref_matches_vault(ext, default_vault) {
                in_default_vault += 1;
            } else {
                in_other_vault += 1;
            }
        } else if state
            .integrations
            .credentials_dir()
            .join(&intg.id)
            .join("vault.json")
            .is_file()
        {
            in_local_disk += 1;
        } else {
            oauth_cli += 1;
        }
    }

    let project_secrets = state.store.list_project_secrets().unwrap_or_default();
    let local_project_secrets = project_secrets
        .iter()
        .filter(|s| s.source == SecretSource::LocalVault && project_secret_vault_path(state, &s.id).is_file())
        .count();

    let migratable_count = if default_vault == "local_host" {
        0
    } else {
        in_local_disk + in_other_vault + local_project_secrets
    };

    json!({
        "total_connected": total_connected,
        "in_default_vault": in_default_vault,
        "in_other_vault": in_other_vault,
        "in_local_disk": in_local_disk,
        "oauth_cli": oauth_cli,
        "local_project_secrets": local_project_secrets,
        "migratable_count": migratable_count,
        "split_brained": default_vault != "local_host" && (in_local_disk > 0 || in_other_vault > 0 || local_project_secrets > 0),
    })
}

/// `GET /api/v1/secrets/default-vault` — Get the synced default secret vault preference and
/// live audit of how many integration/project secrets are in the default vault vs local disk.
/// `GET /api/v1/secrets/session-sync-policy` — whether CLI OAuth sessions travel in the E2EE
/// vault on this device (default: no, each device signs in on its own).
pub async fn api_get_cli_session_sync_policy(State(state): State<AppState>) -> ApiResult<Value> {
    Ok(Json(json!({ "ok": true, "policy": load_cli_session_sync_policy(&state) })))
}

/// `PUT /api/v1/secrets/session-sync-policy` — opt back in to syncing CLI OAuth sessions,
/// globally (`sync_cli_sessions`) or per provider (`per_provider`). Send `{}` to reset to the
/// per-device default.
pub async fn api_set_cli_session_sync_policy(
    State(state): State<AppState>,
    Json(mut policy): Json<CliSessionSyncPolicy>,
) -> ApiResult<Value> {
    const KNOWN: &[&str] = &["anthropic", "openai", "gemini", "github", "gitlab"];
    if let Some(bad) = policy.per_provider.keys().find(|k| !KNOWN.contains(&k.as_str())) {
        return Err(api_err(
            StatusCode::BAD_REQUEST,
            format!("unknown provider '{bad}' (expected one of: {})", KNOWN.join(", ")),
        ));
    }
    policy.updated_at = Some(Utc::now().to_rfc3339());
    state
        .store
        .set_system_setting(CLI_SESSION_SYNC_SETTING_KEY, &policy)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "ok": true, "policy": policy })))
}

pub async fn api_get_default_vault(State(state): State<AppState>) -> ApiResult<Value> {
    let profile = crate::account_sync::get_or_init_profile(&state);
    let (effective_vault, target) = get_default_secret_vault(&state);
    let bw_cfg = load_bitwarden_config(&state);
    let bw_ready = is_bitwarden_ready(&state);
    let op_cfg = crate::secrets_providers::load_onepassword_config(&state);
    let op_ready = crate::secrets_providers::is_onepassword_ready(&state);
    let hv_cfg = crate::secrets_providers::load_hashicorp_vault_config(&state);
    let hv_ready = crate::secrets_providers::is_hashicorp_vault_ready(&state);
    let hv_http = crate::secrets_providers::is_hashicorp_vault_http_configured(&state);
    let clis = detect_external_secret_clis();
    let summary = build_vault_audit_summary(&state, &effective_vault);

    Ok(Json(json!({
        "ok": true,
        "default_secret_vault": effective_vault,
        "explicit_default_vault": profile.default_secret_vault,
        "default_vault_target": target,
        "bitwarden_connected": bw_ready,
        "bitwarden_mode": bw_cfg.mode,
        "onepassword_connected": op_ready,
        "onepassword_mode": op_cfg.mode,
        "hashicorp_vault_connected": hv_http || hv_ready,
        "hashicorp_vault_http_connected": hv_http,
        "hashicorp_vault_address": hv_cfg.address,
        "external_clis": clis,
        "summary": summary,
    })))
}

#[derive(Debug, Deserialize)]
pub struct SetDefaultVaultRequest {
    pub default_secret_vault: String,
    #[serde(default)]
    pub default_vault_target: Option<String>,
}

/// `PUT /api/v1/secrets/default-vault` — Save the default secret vault preference into the
/// synced `SetupSyncProfile` so all devices & new integrations use the same vault.
pub async fn api_set_default_vault(
    State(state): State<AppState>,
    Json(req): Json<SetDefaultVaultRequest>,
) -> ApiResult<Value> {
    let normalized = normalize_vault_name(&req.default_secret_vault);
    let target = req
        .default_vault_target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);

    let mut profile = crate::account_sync::get_or_init_profile(&state);
    profile.default_secret_vault = Some(normalized.clone());
    profile.default_vault_target = target.clone();
    profile.sync_revision = profile.sync_revision.saturating_add(1);
    crate::account_sync::save_profile(&state, &mut profile)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    crate::storage_sync::mark_storage_dirty("default_vault.updated");

    let summary = build_vault_audit_summary(&state, &normalized);
    Ok(Json(json!({
        "ok": true,
        "default_secret_vault": normalized,
        "default_vault_target": target,
        "bitwarden_connected": is_bitwarden_ready(&state),
        "onepassword_connected": crate::secrets_providers::is_onepassword_ready(&state),
        "hashicorp_vault_connected": crate::secrets_providers::is_hashicorp_vault_ready(&state),
        "summary": summary,
    })))
}

#[derive(Debug, Deserialize, Default)]
pub struct MigrateIntegrationsVaultRequest {
    #[serde(default)]
    pub target_vault: Option<String>,
    #[serde(default)]
    pub target_project_id: Option<String>,
    #[serde(default)]
    pub force_resync: bool,
    #[serde(default = "default_true_flag")]
    pub include_project_secrets: bool,
}

fn default_true_flag() -> bool {
    true
}

/// `POST /api/v1/secrets/migrate-integrations` — One-click migration of all integration secrets
/// (and optionally local project secrets) into the user's chosen default external vault
/// (e.g. Bitwarden), scrubbing local plaintext `vault.json` / `git/token` files and syncing
/// the resulting secret-free `bws://` / `bw://` / `op://` pointers across machines!
pub async fn api_migrate_integrations_to_vault(
    State(state): State<AppState>,
    Json(req): Json<MigrateIntegrationsVaultRequest>,
) -> ApiResult<Value> {
    let (default_vault, default_target) = get_default_secret_vault(&state);
    let target_vault = req
        .target_vault
        .as_deref()
        .map(normalize_vault_name)
        .unwrap_or(default_vault);
    let target_source = parse_vault_source(&target_vault).ok_or_else(|| {
        api_err(
            StatusCode::BAD_REQUEST,
            "Select an external vault (Bitwarden, 1Password, HashiCorp Vault, or Infisical) before migrating secrets.",
        )
    })?;
    let target_container = req
        .target_project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or(default_target);

    if target_source == SecretSource::Bitwarden && !is_bitwarden_ready(&state) {
        return Err(api_err(
            StatusCode::BAD_REQUEST,
            "Bitwarden is not connected yet. Connect Bitwarden under Configuration → Integrations first.",
        ));
    }

    let integrations = state
        .store
        .list_provider_integrations()
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let mut migrated_integrations: Vec<Value> = Vec::new();
    let mut already_in_vault: Vec<String> = Vec::new();
    let mut skipped_oauth: Vec<String> = Vec::new();
    let mut errors: Vec<Value> = Vec::new();

    for mut intg in integrations {
        if intg.status != metrodeck_protocol::IntegrationStatus::Connected {
            continue;
        }
        // CLI OAuth sign-ins (Claude Code, Codex, Gemini/AGY, gh, glab) are sessions issued to one
        // user's CLI on one machine. Provider terms treat them as personal, non-transferable
        // credentials, and many providers rotate refresh tokens, so a shared copy would break the
        // other device's session. They are never copied into a shared vault; each device signs in
        // on its own (the UI asks for this when it finds accounts linked on another device).
        if intg.auth_method == metrodeck_protocol::IntegrationAuthMethod::CliOAuth {
            skipped_oauth.push(intg.name.clone());
            continue;
        }
        let existing_ref = intg
            .metadata
            .get("external_secret_ref")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        if let Some(ref uri) = existing_ref {
            if ref_matches_vault(uri, &target_vault) && !req.force_resync {
                already_in_vault.push(intg.name.clone());
                continue;
            }
        }

        let secret_opt = match state
            .integrations
            .resolve_secret_async(Some(&state), &intg.id, false)
            .await
        {
            Ok(s) => s,
            Err(e) => {
                errors.push(json!({ "id": intg.id, "name": intg.name, "error": e }));
                continue;
            }
        };

        let Some(secret_val) = secret_opt.filter(|s| !s.trim().is_empty()) else {
            skipped_oauth.push(intg.name.clone());
            continue;
        };

        let key_name = crate::integrations::canonical_integration_vault_key(&intg);
        let note = format!("MetroDeck {} ({})", intg.name, intg.id);
        match save_secret_to_external_vault(
            &state,
            target_source.clone(),
            &key_name,
            &secret_val,
            target_container.as_deref(),
            Some(&note),
        )
        .await
        {
            Ok(new_uri) => {
                let profile_root = state.integrations.credentials_dir().join(&intg.id);
                let _ = std::fs::remove_file(profile_root.join("vault.json"));
                let _ = std::fs::remove_file(profile_root.join("git").join("token"));
                state
                    .integrations
                    .cache_memory_secret(&intg.id, secret_val);
                intg.metadata
                    .insert("external_secret_ref".into(), new_uri.clone());
                intg.metadata
                    .insert("storage_mode".into(), "memory_only".into());
                intg.updated_at = Utc::now();
                let _ = state.store.upsert_provider_integration(intg.clone());
                migrated_integrations.push(json!({
                    "id": intg.id,
                    "name": intg.name,
                    "provider": intg.provider.as_str(),
                    "external_secret_ref": new_uri,
                }));
            }
            Err(e) => {
                errors.push(json!({ "id": intg.id, "name": intg.name, "error": e }));
            }
        }
    }

    let mut migrated_project_secrets: Vec<Value> = Vec::new();
    if req.include_project_secrets {
        let proj_secrets = state.store.list_project_secrets().unwrap_or_default();
        for mut sec in proj_secrets {
            let local_path = project_secret_vault_path(&state, &sec.id);
            if sec.source != SecretSource::LocalVault || !local_path.is_file() {
                continue;
            }
            let Ok(val) = std::fs::read_to_string(&local_path) else {
                continue;
            };
            let trimmed = val.trim_end_matches(&['\r', '\n'][..]);
            if trimmed.is_empty() {
                continue;
            }
            let key_name = slug_for_vault_key(&sec.name);
            let note = if sec.description.trim().is_empty() {
                format!("MetroDeck secret {}", sec.name)
            } else {
                sec.description.clone()
            };
            match save_secret_to_external_vault(
                &state,
                target_source.clone(),
                &key_name,
                trimmed,
                target_container.as_deref(),
                Some(&note),
            )
            .await
            {
                Ok(new_uri) => {
                    let _ = std::fs::remove_file(&local_path);
                    sec.source = target_source.clone();
                    sec.external_ref = Some(new_uri.clone());
                    sec.is_set = true;
                    sec.updated_at = Utc::now();
                    let _ = state.store.upsert_project_secret(sec.clone());
                    migrated_project_secrets.push(json!({
                        "id": sec.id,
                        "name": sec.name,
                        "external_ref": new_uri,
                    }));
                }
                Err(e) => {
                    errors.push(json!({ "id": sec.id, "name": sec.name, "error": e }));
                }
            }
        }
    }

    // Persist chosen default vault & trigger cross-machine sync of the updated pointers
    let mut profile = crate::account_sync::get_or_init_profile(&state);
    profile.default_secret_vault = Some(target_vault.clone());
    if target_container.is_some() {
        profile.default_vault_target = target_container;
    }
    profile.sync_revision = profile.sync_revision.saturating_add(1);
    let _ = crate::account_sync::save_profile(&state, &mut profile);
    state.integrations.reconcile_restored_vault_integrations();
    crate::storage_sync::mark_storage_dirty("vault.migrated_all");

    let summary = build_vault_audit_summary(&state, &target_vault);
    Ok(Json(json!({
        "ok": errors.is_empty(),
        "target_vault": target_vault,
        "migrated_integrations": migrated_integrations,
        "migrated_project_secrets": migrated_project_secrets,
        "already_in_vault": already_in_vault,
        "skipped_oauth": skipped_oauth,
        "errors": errors,
        "summary": summary,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrodeck_protocol::SecretKind;
    use metrodeck_store::Store;
    use crate::state::AppConfig;
    use uuid::Uuid;

    #[tokio::test]
    async fn cross_project_secrets_external_env_and_e2ee_vault_roundtrip() {
        let tmp = std::env::temp_dir().join(format!("ae-sec-test-{}", Uuid::now_v7().simple()));
        let cfg = AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        };
        let store = Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);

        // 1. Local Vault SSH key (HostBrokerOnly) owned by prj-b and shared with prj-a
        let ssh_spec = ProjectSecretSpec {
            id: "sec-vm-ssh".into(),
            name: "PROD_VM_SSH_KEY".into(),
            description: "SSH key for Prod VM".into(),
            kind: SecretKind::SshKey,
            source: SecretSource::LocalVault,
            external_ref: None,
            injection_mode: SecretInjectionMode::HostBrokerOnly,
            env_var_name: None,
            owner_project_id: Some("prj-b".into()),
            shared_with_projects: vec!["prj-a".into()],
            target_infra_id: None,
            ssh_host_hint: Some("ubuntu@10.0.0.50".into()),
            require_approval: true,
            org_id: None,
            is_set: false,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        save_local_secret_value(&state, &ssh_spec.id, "-----BEGIN OPENSSH PRIVATE KEY-----\nTESTKEY").unwrap();
        state.store.upsert_project_secret(ssh_spec.clone()).unwrap();

        // 2. ScopedAgentEnv token owned by prj-b and shared with prj-a
        let tok_spec = ProjectSecretSpec {
            id: "sec-deploy-tok".into(),
            name: "DEPLOY_TOKEN".into(),
            description: "Shared cross-project API token".into(),
            kind: SecretKind::ApiToken,
            source: SecretSource::LocalVault,
            external_ref: None,
            injection_mode: SecretInjectionMode::ScopedAgentEnv,
            env_var_name: Some("DEPLOY_TOKEN".into()),
            owner_project_id: Some("prj-b".into()),
            shared_with_projects: vec!["prj-a".into()],
            target_infra_id: None,
            ssh_host_hint: None,
            require_approval: false,
            org_id: None,
            is_set: false,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        save_local_secret_value(&state, &tok_spec.id, "tok_cross_project_999").unwrap();
        state.store.upsert_project_secret(tok_spec).unwrap();

        // Cross-project check: prj-a gets DEPLOY_TOKEN in env, NEVER the HostBrokerOnly SSH key!
        assert!(is_secret_accessible_to_project(&ssh_spec, "prj-a"));
        assert!(!is_secret_accessible_to_project(&ssh_spec, "prj-c"));
        let env_a = resolve_scoped_agent_env_for_project(&state, "prj-a").await;
        assert_eq!(env_a.get("DEPLOY_TOKEN").map(String::as_str), Some("tok_cross_project_999"));
        assert!(!env_a.contains_key("PROD_VM_SSH_KEY"));
        let env_c = resolve_scoped_agent_env_for_project(&state, "prj-c").await;
        assert!(env_c.is_empty());

        // 3. Optional E2EE vault.enc export -> wipe local secrets -> wrong passphrase fails -> right passphrase restores!
        let (enc_path, count) = export_encrypted_vault(&state, "correct-horse-battery", true).unwrap();
        assert!(enc_path.is_file());
        assert_eq!(count, 2);
        let enc_raw = std::fs::read_to_string(&enc_path).unwrap();
        assert!(!enc_raw.contains("TESTKEY"));
        assert!(!enc_raw.contains("tok_cross_project_999"));

        delete_local_secret_value(&state, "sec-vm-ssh");
        assert!(load_local_secret_value(&state, "sec-vm-ssh").is_none());

        assert!(import_encrypted_vault(&state, "wrong-passphrase", None).is_err());
        let restored = import_encrypted_vault(&state, "correct-horse-battery", None).unwrap();
        assert_eq!(restored, 2);
        assert!(load_local_secret_value(&state, "sec-vm-ssh").unwrap().contains("TESTKEY"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn e2ee_vault_never_carries_cli_oauth_sessions() {
        let default_policy = CliSessionSyncPolicy::default();
        for rel in CLI_OAUTH_SESSION_REL_PATHS {
            assert!(
                !SYNCABLE_INTEGRATION_REL_PATHS.contains(rel),
                "{rel} is a CLI OAuth session and must not be exported by default"
            );
            assert!(cli_session_provider(rel).is_some(), "{rel} must map to a provider");
            assert!(
                !is_syncable_credential_rel(&format!("int_x/{rel}"), &default_policy),
                "{rel} must not be restored by default"
            );
        }
    }

    #[test]
    fn e2ee_vault_still_carries_user_owned_keys() {
        let p = CliSessionSyncPolicy::default();
        assert!(is_syncable_credential_rel("int_openai/vault.json", &p));
        assert!(is_syncable_credential_rel("int_github_1/git/token", &p));
        assert!(!is_syncable_credential_rel("vault.json", &p));
        assert!(!is_syncable_credential_rel("/vault.json", &p));
    }

    #[test]
    fn restore_skips_cli_oauth_files_from_older_archives() {
        let tmp = std::env::temp_dir().join(format!("mdt-e2ee-oauth-{}", uuid::Uuid::new_v4()));
        let vault = tmp.join("vault");
        let creds = tmp.join("credentials");
        let written = write_restored_vault_entry(
            &vault,
            &creds,
            "__credentials__/int_anthropic_1/claude/.credentials.json",
            b"{}",
            &CliSessionSyncPolicy::default(),
        );
        assert!(written.is_none());
        assert!(!creds.join("int_anthropic_1/claude/.credentials.json").exists());

        let written = write_restored_vault_entry(
            &vault,
            &creds,
            "__credentials__/int_openai/vault.json",
            b"{}",
            &CliSessionSyncPolicy::default(),
        );
        assert_eq!(written, Some(true));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn session_sync_policy_can_be_reverted_globally_or_per_provider() {
        let all = CliSessionSyncPolicy { sync_cli_sessions: true, ..Default::default() };
        for rel in CLI_OAUTH_SESSION_REL_PATHS {
            assert!(is_syncable_credential_rel(&format!("int_x/{rel}"), &all), "{rel}");
        }

        let mut only_github = CliSessionSyncPolicy::default();
        only_github.per_provider.insert("github".into(), true);
        assert!(is_syncable_credential_rel("int_gh/gh/hosts.yml", &only_github));
        assert!(is_syncable_credential_rel("int_gh/home/.config/gh/hosts.yml", &only_github));
        assert!(!is_syncable_credential_rel("int_c/claude/.credentials.json", &only_github));

        let mut all_but_claude = all.clone();
        all_but_claude.per_provider.insert("anthropic".into(), false);
        assert!(!is_syncable_credential_rel("int_c/home/.claude/.credentials.json", &all_but_claude));
        assert!(is_syncable_credential_rel("int_o/codex/auth.json", &all_but_claude));
    }

    #[test]
    fn cli_session_files_map_to_their_provider() {
        assert_eq!(cli_session_provider("claude/.claude.json"), Some("anthropic"));
        assert_eq!(cli_session_provider("home/.codex/auth.json"), Some("openai"));
        assert_eq!(cli_session_provider("agy/credentials.json"), Some("gemini"));
        assert_eq!(cli_session_provider("home/.gemini/oauth_creds.json"), Some("gemini"));
        assert_eq!(cli_session_provider("home/.config/glab-cli/config.yml"), Some("gitlab"));
        assert_eq!(cli_session_provider("vault.json"), None);
    }

    #[test]
    fn vault_tombstone_path_validator_blocks_traversal_and_symlinks() {
        let tmp = std::env::temp_dir().join(format!("ae-vault-path-sec-{}", Uuid::now_v7()));
        let vault_dir = tmp.join("vault");
        let creds_dir = tmp.join("creds");
        let outside = tmp.join("outside.txt");
        std::fs::create_dir_all(&vault_dir).unwrap();
        std::fs::create_dir_all(&creds_dir).unwrap();
        std::fs::write(&outside, "do-not-delete").unwrap();

        assert!(resolve_safe_vault_entry_path(&vault_dir, &creds_dir, "../outside.txt").is_err());
        assert!(resolve_safe_vault_entry_path(&vault_dir, &creds_dir, "/etc/passwd").is_err());
        assert!(resolve_safe_vault_entry_path(&vault_dir, &creds_dir, "a\\b").is_err());
        assert!(resolve_safe_vault_entry_path(&vault_dir, &creds_dir, "C:secret.json").is_err());
        assert!(resolve_safe_vault_entry_path(&vault_dir, &creds_dir, "").is_err());
        assert!(resolve_safe_vault_entry_path(&vault_dir, &creds_dir, "__credentials__/../outside.txt").is_err());

        #[cfg(unix)]
        {
            let link_path = vault_dir.join("escape.json");
            std::os::unix::fs::symlink(&outside, &link_path).unwrap();
            assert!(resolve_safe_vault_entry_path(&vault_dir, &creds_dir, "escape.json").is_err());
        }

        assert!(resolve_safe_vault_entry_path(&vault_dir, &creds_dir, "api-keys/demo.json").is_ok());
        assert!(resolve_safe_vault_entry_path(&vault_dir, &creds_dir, "__credentials__/intg-1/vault.json").is_ok());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn ssh_host_hint_requires_exact_host_match_and_empty_tombstone_fails_aead() {
        let tmp = std::env::temp_dir().join(format!("ae-sec-r2-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&tmp).unwrap();
        let cfg = crate::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..crate::AppConfig::default()
        };
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);

        // Seed two SSH keys so single-key fallback doesn't trigger
        let now = Utc::now();
        for (id, name, hint) in [
            ("sec_ssh_1", "PROD_KEY", "prod.example.com"),
            ("sec_ssh_2", "STAGE_KEY", "deploy@stage.example.com"),
        ] {
            state
                .store
                .upsert_project_secret(ProjectSecretSpec {
                    id: id.into(),
                    name: name.into(),
                    description: String::new(),
                    kind: SecretKind::SshKey,
                    source: SecretSource::LocalVault,
                    external_ref: None,
                    injection_mode: SecretInjectionMode::HostBrokerOnly,
                    env_var_name: None,
                    owner_project_id: Some("proj_1".into()),
                    shared_with_projects: vec![],
                    target_infra_id: None,
                    ssh_host_hint: Some(hint.into()),
                    require_approval: true,
                    org_id: None,
                    is_set: true,
                    created_at: now,
                    updated_at: now,
                })
                .unwrap();
            save_local_secret_value(&state, id, "-----BEGIN OPENSSH PRIVATE KEY-----\ntest\n").unwrap();
        }

        // Exact host match works; substring spoofing fails
        assert_eq!(
            resolve_ssh_key_for_target(&state, Some("proj_1"), "ubuntu@prod.example.com:22", None)
                .await
                .map(|(n, _)| n),
            Some("PROD_KEY".into())
        );
        assert!(
            resolve_ssh_key_for_target(&state, Some("proj_1"), "ubuntu@evil-prod.example.com", None)
                .await
                .is_none()
        );
        assert!(
            resolve_ssh_key_for_target(&state, Some("proj_1"), "root@stage.example.com", None)
                .await
                .is_none()
        );
        assert_eq!(
            resolve_ssh_key_for_target(&state, Some("proj_1"), "deploy@stage.example.com:2222", None)
                .await
                .map(|(n, _)| n),
            Some("STAGE_KEY".into())
        );

        // SRV-R2-C6: Empty ciphertext_b64 tombstone must fail closed (never delete local file)
        let vault_dir = crate::infra_registry::vault_root_dir(&state);
        let victim = vault_dir.join("project-secrets").join("victim.secret");
        std::fs::create_dir_all(victim.parent().unwrap()).unwrap();
        std::fs::write(&victim, "keep-me").unwrap();

        let pdir = default_portable_dir(&state);
        let forged_tomb = EncryptedVaultEntry {
            version: 3,
            entry_id: metrodeck_vault::entry_id_for_rel_path("project-secrets/victim.secret"),
            rel_path: "project-secrets/victim.secret".into(),
            org_id: None,
            updated_at: Utc::now(),
            deleted: true,
            kdf: "argon2id".into(),
            kdf_params: None,
            cipher: "chacha20-poly1305".into(),
            salt_b64: String::new(),
            nonce_b64: String::new(),
            ciphertext_b64: String::new(),
        };
        let transport = FilesystemEnvelopeTransport::new(&pdir, SyncTier::Tier2Hosted);
        assert!(
            transport.write_merged_sync(&[forged_tomb.clone()]).is_err(),
            "transport must reject structurally invalid empty tombstone on write"
        );
        // Also simulate direct on-disk tampering in the synced folder and ensure import fails closed
        let e2ee_dir = transport.envelopes_dir();
        std::fs::create_dir_all(e2ee_dir).unwrap();
        let tomb_path = e2ee_dir.join(format!("{}.enc", forged_tomb.entry_id));
        std::fs::write(&tomb_path, serde_json::to_vec(&forged_tomb).unwrap()).unwrap();

        assert!(
            import_encrypted_vault(&state, "correct horse battery staple", None).is_err(),
            "empty forged tombstone must fail closed"
        );
        assert!(victim.exists(), "forged empty tombstone must not delete local secret file");

        // Structurally valid but unauthenticated forged tombstone must fail AEAD verification
        let forged_aead_tomb = EncryptedVaultEntry {
            salt_b64: "AAAAAAAAAAAAAAAAAAAAAA==".into(),
            nonce_b64: "AAAAAAAAAAAAAAAA".into(),
            ciphertext_b64: "AAAAAAAAAAAAAAAAAAAAAA==".into(),
            ..forged_tomb
        };
        std::fs::write(&tomb_path, serde_json::to_vec(&forged_aead_tomb).unwrap()).unwrap();
        let unlock_err = import_encrypted_vault(&state, "correct horse battery staple", None)
            .unwrap_err();
        assert!(
            unlock_err.contains("tombstone AEAD verification failed")
                || unlock_err.contains("tombstone missing authenticated AEAD payload"),
            "unexpected error: {unlock_err}"
        );
        assert!(victim.exists(), "forged AEAD tombstone must not delete local secret file");

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
