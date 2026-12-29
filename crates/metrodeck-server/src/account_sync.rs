//! Setup Sync Account, Linked Identities (Google / GitHub / GitLab / OIDC),
//! and Multi-Device Project Settings Sync (Desktop <-> Android).
//!
//! - Stores the secret-free `SetupSyncProfile` in `system_settings` (`setup_sync_profile`)
//!   and exports it cleanly in `portable/profile.json`.
//! - Stores any OAuth / OIDC tokens strictly in `data/vault/account-sync/<id>.json` (`0600`).
//! - Ready for the future Collab Stack: every profile has a stable `profile_id` and verified
//!   `linked_accounts[]` (`provider` + `subject` + `email`).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use metrodeck_protocol::{
    AiProviderKind, CompleteOnboardingRequest, LinkAccountRequest, LinkedIdentityAccount,
    PushSetupSyncRequest, SaveOAuthClientConfigRequest, SetupSyncBundle, SetupSyncProfile,
    StartOAuthLinkRequest, SyncIdentityProvider, SyncStorageMode, SyncedClientPreferences,
    SyncedDeviceRecord,
};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::Json;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::Utc;
use ring::digest;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::infra_registry::{detect_local_urls, get_local_infra_config, vault_root_dir};
use crate::state::AppState;

pub const PROFILE_SETTING_KEY: &str = "setup_sync_profile";
pub const OAUTH_CLIENT_CONFIG_KEY: &str = "oauth_client_config";

type ApiResult<T> = Result<Json<T>, (StatusCode, Json<Value>)>;

fn api_err(code: StatusCode, msg: impl Into<String>) -> (StatusCode, Json<Value>) {
    (code, Json(json!({ "ok": false, "error": msg.into() })))
}

/// Persisted public OAuth Client IDs (never contains client secrets — those live in `vault/oauth-clients.json`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OAuthClientPublicConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_broker_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub google_client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gitlab_client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oidc_client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oidc_issuer_url: Option<String>,
}

#[derive(Debug, Clone)]
struct PendingOAuthState {
    provider: SyncIdentityProvider,
    client_id: String,
    client_secret: Option<String>,
    broker_url: Option<String>,
    oidc_issuer_url: Option<String>,
    token_endpoint: String,
    userinfo_endpoint: Option<String>,
    code_verifier: String,
    redirect_uri: String,
    server_base_url: String,
    mobile_redirect_uri: Option<String>,
    created_at: chrono::DateTime<Utc>,
}

const PENDING_OAUTH_TTL_MINS: i64 = 15;

fn prune_stale_pending_oauth(map: &mut HashMap<String, PendingOAuthState>) {
    let cutoff = Utc::now() - chrono::Duration::minutes(PENDING_OAUTH_TTL_MINS);
    map.retain(|_, v| v.created_at >= cutoff);
}

#[derive(Debug, Clone, Default)]
struct OAuthTokenBundle {
    access_token: String,
    refresh_token: Option<String>,
    id_token: Option<String>,
    scope: Option<String>,
    expires_in: Option<u64>,
}

#[derive(Debug, Clone, Default)]
struct VerifiedOAuthIdentity {
    subject: Option<String>,
    email: Option<String>,
    display_name: Option<String>,
    avatar_url: Option<String>,
}

fn pending_oauth_map() -> &'static Mutex<HashMap<String, PendingOAuthState>> {
    static MAP: OnceLock<Mutex<HashMap<String, PendingOAuthState>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

// ============================================================================
// Vault Token Helpers (strictly local, NEVER in SQLite or portable/)
// ============================================================================

fn account_vault_path(state: &AppState, account_id: &str) -> PathBuf {
    let safe: String = account_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    vault_root_dir(state)
        .join("account-sync")
        .join(format!("{safe}.json"))
}

fn save_account_vault_bundle(
    state: &AppState,
    account_id: &str,
    bundle: &OAuthTokenBundle,
    issuer: Option<&str>,
) -> Result<(), String> {
    let path = account_vault_path(state, account_id);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("mkdir account vault: {e}"))?;
    }
    let body = serde_json::to_string_pretty(&json!({
        "access_token": bundle.access_token,
        "refresh_token": bundle.refresh_token,
        "id_token": bundle.id_token,
        "scope": bundle.scope,
        "expires_in": bundle.expires_in,
        "oidc_issuer_url": issuer,
        "saved_at": Utc::now().to_rfc3339(),
    }))
    .map_err(|e| e.to_string())?;
    crate::net_security::write_secret_file_atomic(&path, body.as_bytes())
        .map_err(|e| format!("write account vault: {e}"))?;
    // Explicit user sign-in / vault save clears any transient refresh failure cooldown.
    clear_google_refresh_failure_cooldown();
    Ok(())
}

fn oauth_client_secrets_path(state: &AppState) -> PathBuf {
    vault_root_dir(state).join("oauth-clients.json")
}

fn load_oauth_client_secrets(state: &AppState) -> HashMap<String, String> {
    std::fs::read_to_string(oauth_client_secrets_path(state))
        .ok()
        .and_then(|raw| serde_json::from_str::<HashMap<String, String>>(&raw).ok())
        .unwrap_or_default()
}

fn save_oauth_client_secret(
    state: &AppState,
    provider_key: &str,
    secret: &str,
) -> Result<(), String> {
    let mut map = load_oauth_client_secrets(state);
    map.insert(provider_key.to_string(), secret.to_string());
    let path = oauth_client_secrets_path(state);
    let body = serde_json::to_string_pretty(&map).map_err(|e| e.to_string())?;
    crate::net_security::write_secret_file_atomic(&path, body.as_bytes())
        .map_err(|e| format!("write oauth client secrets: {e}"))?;
    Ok(())
}

fn load_oauth_client_config(state: &AppState) -> OAuthClientPublicConfig {
    state
        .store
        .get_system_setting::<OAuthClientPublicConfig>(OAUTH_CLIENT_CONFIG_KEY)
        .ok()
        .flatten()
        .unwrap_or_default()
}

pub const DEFAULT_AUTH_BROKER_URL: &str = "https://auth.metrodeck.app";

fn resolve_auth_broker_url(state: &AppState) -> Option<String> {
    if let Some(u) = load_oauth_client_config(state)
        .auth_broker_url
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
    {
        return Some(u);
    }
    if let Ok(env_url) =
        std::env::var("METRODECK_AUTH_BROKER_URL").or_else(|_| std::env::var("AE_AUTH_BROKER_URL"))
    {
        let trimmed = env_url.trim().trim_end_matches('/').to_string();
        if trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("disabled") {
            return None;
        }
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            return Some(trimmed);
        }
    }
    Some(DEFAULT_AUTH_BROKER_URL.to_string())
}

fn invalidate_all_account_sync_vault_tokens(state: &AppState) -> usize {
    let mut removed = 0usize;
    let account_sync_dir = vault_root_dir(state).join("account-sync");
    if let Ok(entries) = std::fs::read_dir(&account_sync_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json")
                && std::fs::remove_file(&path).is_ok()
            {
                removed += 1;
            }
        }
    }
    let explicit_drive = vault_root_dir(state).join("google-drive.token");
    if explicit_drive.is_file() && std::fs::remove_file(&explicit_drive).is_ok() {
        removed += 1;
    }
    removed
}

fn persist_oauth_client_config(
    state: &AppState,
    provider: SyncIdentityProvider,
    client_id: &str,
    client_secret: Option<&str>,
    oidc_issuer_url: Option<&str>,
    auth_broker_url: Option<&str>,
) -> Result<OAuthClientPublicConfig, String> {
    let mut cfg = load_oauth_client_config(state);
    let old_broker = cfg.auth_broker_url.clone();
    let old_issuer = cfg.oidc_issuer_url.clone();
    if let Some(broker) = auth_broker_url {
        let trimmed = broker.trim().trim_end_matches('/').to_string();
        if !trimmed.is_empty() {
            let broker_is_loopback = is_loopback_url_host(&trimmed);
            validate_oauth_endpoint_url("auth_broker_url", &trimmed, broker_is_loopback)?;
        }
        cfg.auth_broker_url = if trimmed.is_empty() { None } else { Some(trimmed) };
    }
    let cid = client_id.trim().to_string();
    if !cid.is_empty() {
        match provider {
            SyncIdentityProvider::Google => cfg.google_client_id = Some(cid),
            SyncIdentityProvider::Github => cfg.github_client_id = Some(cid),
            SyncIdentityProvider::Gitlab => cfg.gitlab_client_id = Some(cid),
            SyncIdentityProvider::Oidc => {
                cfg.oidc_client_id = Some(cid);
                if let Some(iss) = oidc_issuer_url.map(str::trim).filter(|s| !s.is_empty()) {
                    let iss_is_loopback = is_loopback_url_host(iss);
                    validate_oauth_endpoint_url("oidc_issuer_url", iss, iss_is_loopback)?;
                    cfg.oidc_issuer_url = Some(iss.trim_end_matches('/').to_string());
                }
            }
            SyncIdentityProvider::Local => {
                return Err("local does not use OAuth".into());
            }
        }
    } else if cfg.auth_broker_url.is_none() {
        return Err("client_id or auth_broker_url is required".into());
    }
    let prev_effective_broker = old_broker
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_AUTH_BROKER_URL);
    let next_effective_broker = cfg
        .auth_broker_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_AUTH_BROKER_URL);
    let broker_changed = crate::net_security::endpoint_origin_changed(
        Some(prev_effective_broker),
        Some(next_effective_broker),
    );
    let issuer_changed = provider == SyncIdentityProvider::Oidc
        && crate::net_security::endpoint_origin_changed(
            old_issuer.as_deref(),
            cfg.oidc_issuer_url.as_deref(),
        );
    let provided_secret = client_secret.map(str::trim).filter(|s| !s.is_empty());
    if broker_changed || issuer_changed {
        let removed_tokens = invalidate_all_account_sync_vault_tokens(state);
        let _ = std::fs::remove_file(oauth_client_secrets_path(state));
        tracing::warn!(
            broker_changed,
            issuer_changed,
            removed_tokens,
            "OAuth broker or OIDC issuer origin changed; wiped vaulted account-sync tokens and oauth-clients.json"
        );
    }
    state
        .store
        .set_system_setting(OAUTH_CLIENT_CONFIG_KEY, &cfg)
        .map_err(|e| e.to_string())?;
    if let Some(sec) = provided_secret {
        save_oauth_client_secret(state, provider.as_str(), sec)?;
    }
    Ok(cfg)
}

fn resolve_provider_client_id(
    state: &AppState,
    provider: SyncIdentityProvider,
    override_id: Option<&str>,
) -> Option<String> {
    if let Some(id) = override_id.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(id.to_string());
    }
    let cfg = load_oauth_client_config(state);
    let from_cfg = match provider {
        SyncIdentityProvider::Google => cfg.google_client_id,
        SyncIdentityProvider::Github => cfg.github_client_id,
        SyncIdentityProvider::Gitlab => cfg.gitlab_client_id,
        SyncIdentityProvider::Oidc => cfg.oidc_client_id,
        SyncIdentityProvider::Local => None,
    };
    if let Some(id) = from_cfg.filter(|s| !s.trim().is_empty()) {
        return Some(id);
    }
    let env_key = match provider {
        SyncIdentityProvider::Google => "AE_GOOGLE_CLIENT_ID",
        SyncIdentityProvider::Github => "AE_GITHUB_CLIENT_ID",
        SyncIdentityProvider::Gitlab => "AE_GITLAB_CLIENT_ID",
        SyncIdentityProvider::Oidc => "AE_OIDC_CLIENT_ID",
        SyncIdentityProvider::Local => return None,
    };
    std::env::var(env_key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn resolve_provider_client_secret(
    state: &AppState,
    provider: SyncIdentityProvider,
    override_secret: Option<&str>,
) -> Option<String> {
    if let Some(s) = override_secret.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(s.to_string());
    }
    if let Some(s) = load_oauth_client_secrets(state)
        .get(provider.as_str())
        .map(|v| v.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return Some(s);
    }
    let env_key = match provider {
        SyncIdentityProvider::Google => "AE_GOOGLE_CLIENT_SECRET",
        SyncIdentityProvider::Github => "AE_GITHUB_CLIENT_SECRET",
        SyncIdentityProvider::Gitlab => "AE_GITLAB_CLIENT_SECRET",
        SyncIdentityProvider::Oidc => "AE_OIDC_CLIENT_SECRET",
        SyncIdentityProvider::Local => return None,
    };
    std::env::var(env_key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn resolve_oidc_issuer(state: &AppState, override_issuer: Option<&str>) -> Option<String> {
    if let Some(i) = override_issuer.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(i.trim_end_matches('/').to_string());
    }
    if let Some(i) = load_oauth_client_config(state)
        .oidc_issuer_url
        .filter(|s| !s.trim().is_empty())
    {
        return Some(i.trim_end_matches('/').to_string());
    }
    std::env::var("AE_OIDC_ISSUER_URL")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
}

fn generate_pkce_pair() -> Result<(String, String), String> {
    let rng = SystemRandom::new();
    let mut raw = [0u8; 32];
    rng.fill(&mut raw).map_err(|_| "PKCE RNG failure")?;
    let verifier = URL_SAFE_NO_PAD.encode(raw);
    let challenge_digest = digest::digest(&digest::SHA256, verifier.as_bytes());
    let challenge = URL_SAFE_NO_PAD.encode(challenge_digest.as_ref());
    Ok((verifier, challenge))
}

fn open_url_in_host_browser(url: &str) -> bool {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return false;
    }
    // WSL -> Windows default browser via PowerShell Start-Process
    if std::env::var_os("WSL_DISTRO_NAME").is_some()
        || std::path::Path::new("/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe")
            .exists()
    {
        let ps = "/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe";
        if std::process::Command::new(ps)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-InputFormat",
                "None",
                "-Command",
                "Start-Process -FilePath $env:AE_OPEN_URL",
            ])
            .env("WSLENV", "AE_OPEN_URL")
            .env("AE_OPEN_URL", url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .is_ok()
        {
            return true;
        }
    }
    // Linux desktop
    if std::path::Path::new("/usr/bin/xdg-open").exists()
        && (std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some())
    {
        if std::process::Command::new("/usr/bin/xdg-open")
            .arg(url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .is_ok()
        {
            return true;
        }
    }
    // macOS
    if std::path::Path::new("/usr/bin/open").exists() {
        if std::process::Command::new("/usr/bin/open")
            .arg(url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .is_ok()
        {
            return true;
        }
    }
    false
}

fn vault_token_expiry_state(val: &Value) -> (bool, bool, bool) {
    let has_refresh = val
        .get("refresh_token")
        .and_then(|s| s.as_str())
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    let Some(saved_at) = val
        .get("saved_at")
        .and_then(|s| s.as_str())
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
    else {
        return (has_refresh, false, false);
    };
    let expires = val
        .get("expires_in")
        .and_then(|n| n.as_i64())
        .filter(|&n| n > 0)
        .unwrap_or(3600);
    let safe_window = (expires - 600).max(300).min(expires);
    let age_secs = Utc::now()
        .signed_duration_since(saved_at.with_timezone(&Utc))
        .num_seconds();
    let is_expired = age_secs >= expires;
    let is_stale = age_secs >= safe_window;
    (has_refresh, is_stale, is_expired)
}

fn is_permanent_oauth_refresh_rejection(status: reqwest::StatusCode, err_body: &str) -> bool {
    if status != reqwest::StatusCode::BAD_REQUEST && status != reqwest::StatusCode::UNAUTHORIZED {
        return false;
    }
    let err_lc = err_body.to_ascii_lowercase();
    if err_lc.contains("invalid_grant")
        || err_lc.contains("unauthorized_client")
        || err_lc.contains("invalid_token")
        || err_lc.contains("token_expired")
        || err_lc.contains("revoked")
        || err_lc.contains("expired")
        || err_lc.contains("unauthorized")
        || err_lc.contains("refresh_failed")
        || err_lc.contains("deleted_client")
        || err_lc.contains("re-auth")
        || err_lc.contains("reauth")
        || err_lc.contains("re_auth")
    {
        return true;
    }
    if status == reqwest::StatusCode::UNAUTHORIZED {
        if err_body.trim().is_empty() {
            return true;
        }
        if let Ok(v) = serde_json::from_str::<Value>(err_body) {
            if v.get("ok").and_then(|b| b.as_bool()) == Some(false)
                || v.get("error").and_then(|s| s.as_str()).is_some()
            {
                return true;
            }
        }
    }
    false
}

fn has_account_vault_token(state: &AppState, account_id: &str) -> bool {
    let path = account_vault_path(state, account_id);
    if !path.is_file() {
        return false;
    }
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return !raw.trim().is_empty();
    };
    let has_access = val
        .get("access_token")
        .and_then(|s| s.as_str())
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    let (has_refresh, _is_stale, is_expired) = vault_token_expiry_state(&val);
    if has_refresh {
        return true;
    }
    if !has_access {
        return false;
    }
    !is_expired
}

fn has_stale_google_vault_token(state: &AppState, profile: &SetupSyncProfile) -> bool {
    for acct in &profile.linked_accounts {
        if acct.provider != SyncIdentityProvider::Google {
            continue;
        }
        let path = account_vault_path(state, &acct.id);
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let (_has_refresh, is_stale, is_expired) = vault_token_expiry_state(&val);
        if is_stale || is_expired {
            return true;
        }
    }
    false
}

fn maybe_spawn_stale_google_token_check(state: &AppState, profile: &SetupSyncProfile) {
    if !has_stale_google_vault_token(state, profile) {
        return;
    }
    static LAST_CHECK_EPOCH: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    let now = Utc::now().timestamp();
    let prev = LAST_CHECK_EPOCH.load(std::sync::atomic::Ordering::Acquire);
    if now - prev < 30 {
        return;
    }
    if LAST_CHECK_EPOCH
        .compare_exchange(
            prev,
            now,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Relaxed,
        )
        .is_err()
    {
        return;
    }
    let st = state.clone();
    tokio::spawn(async move {
        let _ = load_fresh_google_drive_token(&st, false).await;
    });
}

pub fn load_oidc_id_token(state: &AppState) -> Option<String> {
    let profile = get_or_init_profile(state);
    for acct in &profile.linked_accounts {
        if let Ok(raw) = std::fs::read_to_string(account_vault_path(state, &acct.id)) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                if let Some(tok) = v
                    .get("id_token")
                    .and_then(|s| s.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(tok.to_string());
                }
            }
        }
    }
    None
}

/// Clear expired/revoked Google OAuth vault token(s) without deleting linked accounts,
/// local projects, tasks, notes, or disabling Google Drive sync configuration.
/// Emits `account.session_expired` + `account.profile_updated` SSE events so connected UIs
/// immediately detect `has_vault_token == false` and prompt the user to sign in again.
pub fn invalidate_google_drive_vault_token(state: &AppState, reason: &str) -> bool {
    let mut cleared = false;
    let explicit = vault_root_dir(state).join("google-drive.token");
    if explicit.is_file() && std::fs::remove_file(&explicit).is_ok() {
        cleared = true;
    }
    let profile = get_or_init_profile(state);
    let mut invalidated_accounts = Vec::new();
    for acct in &profile.linked_accounts {
        if acct.provider != SyncIdentityProvider::Google {
            continue;
        }
        let vp = account_vault_path(state, &acct.id);
        if vp.is_file() {
            delete_account_vault_token(state, &acct.id);
            cleared = true;
            invalidated_accounts.push(acct.id.clone());
        }
    }
    if cleared {
        crate::storage_sync::record_google_drive_session_expired_status(state, reason);
        tracing::warn!(
            %reason,
            accounts = ?invalidated_accounts,
            "invalidated expired/revoked Google Drive vault token; prompting user to sign in again"
        );
        let _ = state.store.append_event(
            "account.session_expired",
            Some(profile.profile_id.clone()),
            None,
            json!({
                "provider": "google",
                "profile_id": profile.profile_id,
                "reason": reason,
                "account_ids": invalidated_accounts,
            }),
        );
        let _ = state.store.append_event(
            "account.profile_updated",
            Some(profile.profile_id.clone()),
            None,
            json!({
                "profile_id": profile.profile_id,
                "storage_mode": profile.storage_mode,
                "linked_accounts": profile.linked_accounts.len(),
                "sync_revision": profile.sync_revision,
                "session_expired": true,
            }),
        );
    }
    cleared
}

pub fn has_linked_google_account(state: &AppState) -> bool {
    let profile = get_or_init_profile(state);
    profile
        .linked_accounts
        .iter()
        .any(|a| a.provider == SyncIdentityProvider::Google)
}

const GOOGLE_REFRESH_FAILURE_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(30);

fn google_refresh_gate() -> &'static tokio::sync::Mutex<()> {
    static GATE: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    GATE.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn google_refresh_failure_cooldown() -> &'static Mutex<Option<std::time::Instant>> {
    static COOLDOWN: OnceLock<Mutex<Option<std::time::Instant>>> = OnceLock::new();
    COOLDOWN.get_or_init(|| Mutex::new(None))
}

fn clear_google_refresh_failure_cooldown() {
    if let Ok(mut guard) = google_refresh_failure_cooldown().lock() {
        *guard = None;
    }
}

fn record_google_refresh_failure() {
    if let Ok(mut guard) = google_refresh_failure_cooldown().lock() {
        *guard = Some(std::time::Instant::now());
    }
}

fn google_refresh_in_failure_cooldown() -> bool {
    google_refresh_failure_cooldown()
        .lock()
        .ok()
        .and_then(|g| *g)
        .is_some_and(|at| at.elapsed() < GOOGLE_REFRESH_FAILURE_COOLDOWN)
}

fn build_google_refresh_http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .connect_timeout(std::time::Duration::from_secs(2))
        .redirect(reqwest::redirect::Policy::none())
        .dns_resolver(std::sync::Arc::new(
            crate::net_security::SsrfBlockingResolver::remote(),
        ))
        .build()
        .map_err(|e| format!("google refresh http client build failed: {e}"))
}

fn vault_token_age_secs(val: &Value) -> Option<i64> {
    val.get("saved_at")
        .and_then(|s| s.as_str())
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|saved_at| {
            Utc::now()
                .signed_duration_since(saved_at.with_timezone(&Utc))
                .num_seconds()
        })
}

/// Returns a fresh Google Drive `access_token`, automatically refreshing via the vaulted
/// `refresh_token` if the token is older than 50 minutes or `force_refresh` is true!
pub async fn load_fresh_google_drive_token(state: &AppState, force_refresh: bool) -> Option<String> {
    // 1. Explicit manual google-drive.token override
    if !force_refresh {
        let explicit = vault_root_dir(state).join("google-drive.token");
        if let Ok(raw) = std::fs::read_to_string(&explicit) {
            let t = raw.trim().to_string();
            if !t.is_empty() {
                return Some(t);
            }
        }
    }

    // 2. Linked Google Setup Account Vault bundle (with automatic refresh_token renewal!)
    let profile = get_or_init_profile(state);
    let google_account_ids: Vec<String> = profile
        .linked_accounts
        .iter()
        .filter(|a| a.provider == SyncIdentityProvider::Google)
        .map(|a| a.id.clone())
        .collect();
    if google_account_ids.is_empty() {
        return None;
    }

    // Fast path without acquiring the network single-flight gate when a fresh vault token exists.
    if !force_refresh {
        for acct_id in &google_account_ids {
            let vault_path = account_vault_path(state, acct_id);
            let Ok(raw) = std::fs::read_to_string(&vault_path) else {
                continue;
            };
            let Ok(val) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            let existing_access = val
                .get("access_token")
                .and_then(|s| s.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let (_has_refresh, token_is_stale, token_is_expired) = vault_token_expiry_state(&val);
            if !token_is_stale && !token_is_expired && existing_access.is_some() {
                return existing_access;
            }
        }
    }

    // Process-wide single-flight gate: prevents concurrent requests from stampeding Google/broker
    // refresh endpoints when an OAuth token approaches expiry or returns 401.
    let _gate = google_refresh_gate().lock().await;

    for acct_id in &google_account_ids {
        let vault_path = account_vault_path(state, acct_id);
        let Ok(raw) = std::fs::read_to_string(&vault_path) else {
            continue;
        };
        let Ok(mut val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };

        let existing_access = val
            .get("access_token")
            .and_then(|s| s.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let refresh_token = val
            .get("refresh_token")
            .and_then(|s| s.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);

        let (_has_refresh, token_is_stale, token_is_expired) = vault_token_expiry_state(&val);
        // Double-check under single-flight gate: if another task just refreshed this token
        // within the last 5 seconds, reuse it immediately even for a forced refresh.
        if !token_is_stale && !token_is_expired && existing_access.is_some() {
            if !force_refresh || vault_token_age_secs(&val).is_some_and(|age| age < 5) {
                return existing_access;
            }
        }

        let is_stale = force_refresh || token_is_stale || token_is_expired;

        if is_stale {
            if let Some(ref_tok) = refresh_token.as_deref() {
                if !google_refresh_in_failure_cooldown() {
                    let mut transient_failure = true;
                    if let Ok(client) = build_google_refresh_http_client() {
                        let refresh_resp = if let Some(cid) =
                            resolve_provider_client_id(state, SyncIdentityProvider::Google, None)
                        {
                            let csec = resolve_provider_client_secret(
                                state,
                                SyncIdentityProvider::Google,
                                None,
                            );
                            let mut form: Vec<(&str, String)> = vec![
                                ("grant_type", "refresh_token".into()),
                                ("refresh_token", ref_tok.to_string()),
                                ("client_id", cid),
                            ];
                            if let Some(sec) = csec {
                                form.push(("client_secret", sec));
                            }
                            client
                                .post("https://oauth2.googleapis.com/token")
                                .header("Accept", "application/json")
                                .form(&form)
                                .send()
                                .await
                                .ok()
                        } else if let Some(broker) = resolve_auth_broker_url(state) {
                            if validate_oauth_endpoint_url("auth_broker_url", &broker, false).is_ok()
                            {
                                client
                                    .post(format!("{broker}/v1/oauth/google/refresh"))
                                    .json(&json!({ "refresh_token": ref_tok }))
                                    .send()
                                    .await
                                    .ok()
                            } else {
                                transient_failure = false;
                                None
                            }
                        } else {
                            transient_failure = false;
                            None
                        };

                        if let Some(resp) = refresh_resp {
                            let status = resp.status();
                            if status.is_success() {
                                if let Ok(bytes) = crate::net_security::read_bounded_response_bytes(
                                    resp,
                                    256 * 1024,
                                )
                                .await
                                {
                                    if let Ok(tok_val) = serde_json::from_slice::<Value>(&bytes) {
                                        if let Some(new_access) = tok_val
                                            .get("access_token")
                                            .and_then(|s| s.as_str())
                                            .map(str::trim)
                                            .filter(|s| !s.is_empty())
                                        {
                                            if let Some(obj) = val.as_object_mut() {
                                                obj.insert("access_token".into(), json!(new_access));
                                                obj.insert(
                                                    "saved_at".into(),
                                                    json!(Utc::now().to_rfc3339()),
                                                );
                                                if let Some(exp) = tok_val
                                                    .get("expires_in")
                                                    .and_then(|n| n.as_u64())
                                                {
                                                    obj.insert("expires_in".into(), json!(exp));
                                                }
                                                if let Some(id_t) = tok_val
                                                    .get("id_token")
                                                    .and_then(|s| s.as_str())
                                                {
                                                    obj.insert("id_token".into(), json!(id_t));
                                                }
                                                if let Some(new_ref) = tok_val
                                                    .get("refresh_token")
                                                    .and_then(|s| s.as_str())
                                                    .map(str::trim)
                                                    .filter(|s| !s.is_empty())
                                                {
                                                    obj.insert(
                                                        "refresh_token".into(),
                                                        json!(new_ref),
                                                    );
                                                }
                                            }
                                            if let Ok(updated) = serde_json::to_string_pretty(&val) {
                                                let _ =
                                                    crate::net_security::write_secret_file_atomic(
                                                        &vault_path,
                                                        updated.as_bytes(),
                                                    );
                                            }
                                            clear_google_refresh_failure_cooldown();
                                            return Some(new_access.to_string());
                                        }
                                    }
                                }
                            } else if status == reqwest::StatusCode::BAD_REQUEST
                                || status == reqwest::StatusCode::UNAUTHORIZED
                            {
                                let err_bytes = crate::net_security::read_bounded_response_bytes(
                                    resp,
                                    64 * 1024,
                                )
                                .await
                                .unwrap_or_default();
                                let err_body = String::from_utf8_lossy(&err_bytes);
                                if is_permanent_oauth_refresh_rejection(status, &err_body) {
                                    invalidate_google_drive_vault_token(
                                        state,
                                        "Google OAuth refresh token was revoked or expired",
                                    );
                                    return None;
                                }
                            }
                        }
                    }
                    if transient_failure {
                        record_google_refresh_failure();
                    }
                }
            } else if force_refresh || token_is_expired {
                // Access token expired (or was rejected with 401) and no refresh_token exists in the vault.
                invalidate_google_drive_vault_token(
                    state,
                    "Google Drive access token expired without a refresh token",
                );
                return None;
            }
        }

        if !force_refresh && !token_is_expired && existing_access.is_some() {
            return existing_access;
        }
        // When refresh failed due to a transient error on a non-forced call, still allow a
        // probe only if the token hasn't definitively expired yet; never replay an expired
        // token after a forced 401 refresh failure.
        if !force_refresh && existing_access.is_some() && refresh_token.is_some() {
            return existing_access;
        }
    }
    None
}

pub fn load_google_drive_token(state: &AppState) -> Option<String> {
    // 1. Check explicit google-drive vault token
    let explicit = vault_root_dir(state).join("google-drive.token");
    if let Ok(raw) = std::fs::read_to_string(&explicit) {
        let t = raw.trim().to_string();
        if !t.is_empty() {
            return Some(t);
        }
    }
    // 2. Fall back to the user's linked Google Setup Account Vault token (single sign-in!)
    let profile = get_or_init_profile(state);
    for acct in &profile.linked_accounts {
        if acct.provider == SyncIdentityProvider::Google {
            if let Ok(raw) = std::fs::read_to_string(account_vault_path(state, &acct.id)) {
                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                    if let Some(tok) = v
                        .get("access_token")
                        .and_then(|s| s.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        return Some(tok.to_string());
                    }
                }
            }
        }
    }
    None
}

pub fn build_sync_bundle_pub(state: &AppState) -> SetupSyncBundle {
    let profile = get_or_init_profile(state);
    build_sync_bundle(state, profile)
}

pub async fn build_sync_bundle_pub_async(state: &AppState) -> SetupSyncBundle {
    let profile = get_or_init_profile(state);
    build_sync_bundle_async(state, profile).await
}

fn delete_account_vault_token(state: &AppState, account_id: &str) {
    let _ = std::fs::remove_file(account_vault_path(state, account_id));
}

// ============================================================================
// Profile Persistence Helpers
// ============================================================================

pub fn get_or_init_profile(state: &AppState) -> SetupSyncProfile {
    if let Ok(Some(mut profile)) = state
        .store
        .get_system_setting::<SetupSyncProfile>(PROFILE_SETTING_KEY)
    {
        for acct in &mut profile.linked_accounts {
            acct.has_vault_token = has_account_vault_token(state, &acct.id);
        }
        return profile;
    }

    let now = Utc::now();
    let profile = SetupSyncProfile {
        profile_id: format!("prof_{}", Uuid::now_v7().simple()),
        onboarding_completed: false,
        storage_mode: SyncStorageMode::LocalOnly,
        display_name: "Personal Setup".into(),
        primary_email: None,
        cloud_provider: None,
        cloud_sync_endpoint: None,
        auto_sync_android: true,
        linked_accounts: Vec::new(),
        devices: Vec::new(),
        preferences: SyncedClientPreferences::default(),
        default_secret_vault: None,
        default_vault_target: None,
        collab_ready: true,
        sync_revision: 1,
        last_synced_at: None,
        updated_at: now,
    };
    let _ = state.store.set_system_setting(PROFILE_SETTING_KEY, &profile);
    profile
}

pub fn save_profile(state: &AppState, profile: &mut SetupSyncProfile) -> Result<(), String> {
    profile.updated_at = Utc::now();
    // Strip transient vault flag before writing to SQLite; recomputed on read.
    let mut to_store = profile.clone();
    for acct in &mut to_store.linked_accounts {
        acct.has_vault_token = false;
    }
    state
        .store
        .set_system_setting(PROFILE_SETTING_KEY, &to_store)
        .map_err(|e| e.to_string())?;
    let _ = state.store.append_event(
        "account.profile_updated",
        Some(profile.profile_id.clone()),
        None,
        json!({
            "profile_id": profile.profile_id,
            "storage_mode": profile.storage_mode,
            "linked_accounts": profile.linked_accounts.len(),
            "sync_revision": profile.sync_revision,
        }),
    );
    for acct in &mut profile.linked_accounts {
        acct.has_vault_token = has_account_vault_token(state, &acct.id);
    }
    Ok(())
}

fn upsert_linked_account_on_profile(
    state: &AppState,
    profile: &mut SetupSyncProfile,
    req: LinkAccountRequest,
) -> Result<LinkedIdentityAccount, String> {
    // If linking directly from an existing ProviderIntegration (e.g. connected GitHub/GitLab/Gemini)
    let mut email = req.email.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    let mut display_name = req
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let mut subject = req
        .subject
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);

    if let Some(int_id) = req.integration_id.as_deref().filter(|s| !s.trim().is_empty()) {
        if let Ok(integ) = state.store.get_provider_integration(int_id) {
            if display_name.is_none() {
                display_name = integ
                    .account_label
                    .clone()
                    .or_else(|| Some(integ.name.clone()));
            }
            if email.is_none() {
                if let Some(lbl) = integ.account_label.as_deref() {
                    if lbl.contains('@') {
                        email = Some(lbl.to_string());
                    }
                }
            }
            if subject.is_none() {
                subject = Some(format!("integration:{}", integ.id));
            }
        }
    }

    let final_display = display_name
        .or_else(|| email.clone())
        .unwrap_or_else(|| format!("{} Account", req.provider.as_str()));
    let final_subject = subject
        .or_else(|| email.clone())
        .unwrap_or_else(|| format!("{}:{}", req.provider.as_str(), Uuid::now_v7().simple()));

    // Deduplicate by (provider, subject) or (provider, email)
    let existing_idx = profile.linked_accounts.iter().position(|a| {
        a.provider == req.provider
            && (a.subject == final_subject
                || (email.is_some() && a.email.as_deref() == email.as_deref()))
    });

    let should_be_primary = req.make_primary || profile.linked_accounts.is_empty();
    if should_be_primary {
        for a in &mut profile.linked_accounts {
            a.is_primary = false;
        }
    }

    let acct_id = if let Some(idx) = existing_idx {
        profile.linked_accounts[idx].id.clone()
    } else {
        format!("acct_{}_{}", req.provider.as_str(), &crate::short_id::random_hex(10))
    };

    if let Some(tok) = req.access_token.as_deref().filter(|s| !s.trim().is_empty()) {
        // Preserve any previously vaulted refresh_token / id_token if the re-link request only
        // supplied an updated access_token, and persist the full OAuth bundle atomically (0600).
        let existing_vault = std::fs::read_to_string(account_vault_path(state, &acct_id))
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
        let merged_refresh = req
            .refresh_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .or_else(|| {
                existing_vault
                    .as_ref()
                    .and_then(|v| v.get("refresh_token"))
                    .and_then(|s| s.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
            });
        let merged_id = req
            .id_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .or_else(|| {
                existing_vault
                    .as_ref()
                    .and_then(|v| v.get("id_token"))
                    .and_then(|s| s.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
            });
        let bundle = OAuthTokenBundle {
            access_token: tok.trim().to_string(),
            refresh_token: merged_refresh,
            id_token: merged_id,
            scope: existing_vault
                .as_ref()
                .and_then(|v| v.get("scope"))
                .and_then(|s| s.as_str())
                .map(String::from),
            expires_in: req.expires_in.or_else(|| {
                existing_vault
                    .as_ref()
                    .and_then(|v| v.get("expires_in"))
                    .and_then(|n| n.as_u64())
            }),
        };
        save_account_vault_bundle(state, &acct_id, &bundle, req.oidc_issuer_url.as_deref())?;
    }

    let default_issuer = match req.provider {
        SyncIdentityProvider::Google => Some("https://accounts.google.com".to_string()),
        SyncIdentityProvider::Gitlab => Some("https://gitlab.com".to_string()),
        _ => None,
    };
    let resolved_issuer = req
        .oidc_issuer_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or(default_issuer);
    let resolved_client_id = match req.provider {
        SyncIdentityProvider::Google => std::env::var("AE_GOOGLE_CLIENT_ID").ok(),
        SyncIdentityProvider::Gitlab => std::env::var("AE_GITLAB_CLIENT_ID").ok(),
        SyncIdentityProvider::Oidc => std::env::var("AE_OIDC_CLIENT_ID").ok(),
        _ => None,
    }
    .filter(|s| !s.trim().is_empty());

    let linked = LinkedIdentityAccount {
        id: acct_id.clone(),
        provider: req.provider,
        email: email.clone(),
        display_name: final_display.clone(),
        avatar_url: req.avatar_url.clone(),
        subject: final_subject,
        is_primary: should_be_primary,
        integration_id: req.integration_id.clone(),
        oidc_issuer_url: resolved_issuer,
        oidc_client_id: resolved_client_id,
        has_vault_token: has_account_vault_token(state, &acct_id),
        linked_at: Utc::now(),
    };

    if let Some(idx) = existing_idx {
        profile.linked_accounts[idx] = linked.clone();
    } else {
        profile.linked_accounts.push(linked.clone());
    }

    if should_be_primary {
        profile.display_name = final_display;
        if email.is_some() {
            profile.primary_email = email;
        }
    }
    if profile.storage_mode == SyncStorageMode::LocalOnly {
        profile.storage_mode = SyncStorageMode::AccountSync;
    }
    profile.onboarding_completed = true;
    profile.sync_revision += 1;
    Ok(linked)
}

fn build_android_sync_uri(state: &AppState, profile: &SetupSyncProfile) -> String {
    let local_cfg = get_local_infra_config(state);
    let urls = detect_local_urls(&local_cfg.bind_addr);
    let primary_url = local_cfg
        .public_url
        .clone()
        .or_else(|| urls.get(1).cloned())
        .or_else(|| urls.first().cloned())
        .unwrap_or_else(|| format!("http://{}", state.config.bind_addr));
    let mut uri = format!(
        "metrodeck://pair?url={}&profile_id={}&name={}&auth_mode={}",
        urlencoding_minimal(&primary_url),
        urlencoding_minimal(&profile.profile_id),
        urlencoding_minimal(&profile.display_name),
        serde_json::to_value(local_cfg.auth_mode)
            .ok()
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_else(|| "disabled".into()),
    );
    if let Some(email) = profile.primary_email.as_deref() {
        uri.push_str("&email=");
        uri.push_str(&urlencoding_minimal(email));
    }
    uri
}

fn urlencoding_minimal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

pub(crate) fn collect_disk_notes_readonly(
    state: &AppState,
    projects: &[metrodeck_protocol::Project],
) -> (
    std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    std::collections::BTreeMap<String, std::collections::BTreeMap<String, chrono::DateTime<Utc>>>,
) {
    fn walk(
        base: &std::path::Path,
        dir: &std::path::Path,
        out: &mut std::collections::BTreeMap<String, String>,
        meta_out: &mut std::collections::BTreeMap<String, chrono::DateTime<Utc>>,
    ) {
        let Ok(dir_meta) = std::fs::symlink_metadata(dir) else {
            return;
        };
        if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.starts_with('.') {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                walk(base, &path, out, meta_out);
            } else if meta.is_file() {
                let low = name_str.to_lowercase();
                let max_bytes = if low.ends_with(".deck.json") {
                    1024 * 1024
                } else if low.ends_with(".board.json") || low.ends_with(".context") {
                    512 * 1024
                } else if low.ends_with(".md") || low.ends_with(".txt") {
                    256 * 1024
                } else {
                    0
                };
                if max_bytes > 0 {
                    if let Ok(text) = std::fs::read_to_string(&path) {
                        // Enforce secret-leak guard before adding any note/board to a cloud sync bundle.
                        if text.len() <= max_bytes
                            && crate::storage_sync::scan_for_secrets(&text).is_ok()
                        {
                            if let Ok(rel) = path.strip_prefix(base) {
                                let rel_key = rel.to_string_lossy().replace('\\', "/");
                                if crate::specflow::is_syncable_notes_rel_path(&rel_key) {
                                    out.insert(rel_key.clone(), text);
                                    if let Ok(mtime) = meta.modified() {
                                        meta_out.insert(rel_key, chrono::DateTime::<Utc>::from(mtime));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let mut by_project = std::collections::BTreeMap::new();
    let mut meta_by_project = std::collections::BTreeMap::new();

    let scan_dir_into = |notes_dir: &std::path::Path,
                         proj_notes: &mut std::collections::BTreeMap<String, String>,
                         proj_meta: &mut std::collections::BTreeMap<String, chrono::DateTime<Utc>>| {
        let Ok(root_meta) = std::fs::symlink_metadata(notes_dir) else {
            return;
        };
        if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
            return;
        }
        let mut dir_notes = std::collections::BTreeMap::new();
        let mut dir_meta = std::collections::BTreeMap::new();
        walk(notes_dir, notes_dir, &mut dir_notes, &mut dir_meta);
        // Explicitly include versioned SpecFlow state (`.specflow/state.json`) when secret-clean & non-symlink
        let sf_dir = notes_dir.join(".specflow");
        let sf_file = sf_dir.join("state.json");
        let sf_dir_ok = std::fs::symlink_metadata(&sf_dir)
            .map(|m| m.is_dir() && !m.file_type().is_symlink())
            .unwrap_or(false);
        let sf_file_meta = std::fs::symlink_metadata(&sf_file).ok();
        let sf_file_ok = sf_file_meta
            .as_ref()
            .map(|m| m.is_file() && !m.file_type().is_symlink())
            .unwrap_or(false);
        if sf_dir_ok && sf_file_ok {
            if let Ok(text) = std::fs::read_to_string(&sf_file) {
                if text.len() <= 512 * 1024
                    && crate::storage_sync::scan_for_secrets(&text).is_ok()
                {
                    dir_notes.insert(crate::specflow::SPECFLOW_STATE_REL_PATH.to_string(), text);
                    if let Some(Ok(mtime)) = sf_file_meta.map(|m| m.modified()) {
                        dir_meta.insert(
                            crate::specflow::SPECFLOW_STATE_REL_PATH.to_string(),
                            chrono::DateTime::<Utc>::from(mtime),
                        );
                    }
                }
            }
        }
        for (rel_key, text) in dir_notes {
            let incoming_ts = dir_meta.get(&rel_key).copied();
            let keep_incoming = match (proj_meta.get(&rel_key).copied(), incoming_ts) {
                (Some(cur_ts), Some(new_ts)) => new_ts > cur_ts,
                (None, _) => !proj_notes.contains_key(&rel_key),
                (Some(_), None) => false,
            };
            if keep_incoming {
                proj_notes.insert(rel_key.clone(), text);
                if let Some(ts) = incoming_ts {
                    proj_meta.insert(rel_key, ts);
                }
            }
        }
    };

    for proj in projects {
        let mut proj_notes = std::collections::BTreeMap::new();
        let mut proj_meta = std::collections::BTreeMap::new();
        // Scan BOTH the workspace `.metrodeck/notes/` dir (when present on this host) AND the
        // fallback `<data>/notes/<slug>/` dir so legacy notes from either location are never missed.
        let fallback_dir = crate::notes::notes_root_path(state, Some(&proj.id));
        scan_dir_into(&fallback_dir, &mut proj_notes, &mut proj_meta);
        if let Some(ws) = proj.workspace_seed.as_deref() {
            if crate::routes::api::validate_workspace_seed(state, ws).is_ok() {
                let ws_path = std::path::Path::new(ws);
                if ws_path.is_dir() {
                    if let Ok(canon_proj) = std::fs::canonicalize(ws_path) {
                        if let Ok(ws_notes) = crate::notes::validate_project_notes_root(&canon_proj)
                        {
                            if ws_notes.is_dir() && ws_notes != fallback_dir {
                                scan_dir_into(&ws_notes, &mut proj_notes, &mut proj_meta);
                            }
                        }
                    }
                }
            }
        }
        if !proj_notes.is_empty() {
            by_project.insert(proj.id.clone(), proj_notes);
            if !proj_meta.is_empty() {
                meta_by_project.insert(proj.id.clone(), proj_meta);
            }
        }
    }
    (by_project, meta_by_project)
}

fn assemble_sync_bundle(
    state: &AppState,
    profile: SetupSyncProfile,
    projects: Vec<metrodeck_protocol::Project>,
    tasks: Vec<metrodeck_protocol::TaskItem>,
    notes: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    note_meta: std::collections::BTreeMap<
        String,
        std::collections::BTreeMap<String, chrono::DateTime<Utc>>,
    >,
    note_tombstones: std::collections::BTreeMap<
        String,
        std::collections::BTreeMap<String, chrono::DateTime<Utc>>,
    >,
) -> SetupSyncBundle {
    let managed_infras = state
        .store
        .list_managed_infras()
        .unwrap_or_default()
        .into_iter()
        // Never export the machine-local `"local-pc"` alias into cloud/peer sync bundles —
        // each desktop publishes its own unique `host-<machine_id>` peer record instead so
        // Mac & PC never collide or hide each other in Direct Machines.
        .filter(|i| i.id != "local-pc")
        .map(|mut i| {
            i.has_credentials = false;
            i
        })
        .collect();
    let extensions = state
        .store
        .list_extensions()
        .unwrap_or_default()
        .into_iter()
        .map(|mut e| {
            for sf in &mut e.secret_fields {
                sf.is_set = false;
            }
            e
        })
        .collect();
    let secrets = state
        .store
        .list_project_secrets()
        .unwrap_or_default()
        .into_iter()
        .map(|mut s| {
            s.is_set = false;
            s
        })
        .collect();
    let integrations = state
        .store
        .list_provider_integrations()
        .unwrap_or_default()
        .into_iter()
        .map(|mut it| {
            it.status = metrodeck_protocol::IntegrationStatus::Disconnected;
            it.credential_hint = None;
            it.last_error = None;
            it
        })
        .collect();
    let tombstones = state
        .store
        .get_system_setting::<std::collections::BTreeMap<String, chrono::DateTime<Utc>>>(
            "sync_tombstones",
        )
        .ok()
        .flatten()
        .unwrap_or_default();
    SetupSyncBundle {
        schema_version: metrodeck_protocol::SETUP_BUNDLE_SCHEMA_VERSION,
        app_version: Some(env!("CARGO_PKG_VERSION").to_string()),
        profile,
        projects,
        managed_infras,
        extensions,
        tasks,
        notes,
        note_meta,
        note_tombstones,
        secrets,
        integrations,
        tombstones,
        exported_at: Utc::now(),
    }
}

pub(crate) async fn build_sync_bundle_async(
    state: &AppState,
    profile: SetupSyncProfile,
) -> SetupSyncBundle {
    let projects = state.store.list_projects().unwrap_or_default();
    let tasks = state.store.list_tasks(None).unwrap_or_default();
    let (notes, note_meta, note_tombstones) = if state.cloud_vault.is_cloud_notes_mode(state) {
        let (mut mem_notes, mut mem_meta, mem_tombs) = state.cloud_vault.export_snapshot().await;
        if mem_notes.is_empty()
            && mem_tombs.is_empty()
            && !state.cloud_vault.is_legacy_disk_migration_completed(state)
        {
            // One-time safe fallback: include legacy disk notes read-only if memory has not been
            // seeded yet and migration is not completed.
            let (disk_notes, disk_meta) = collect_disk_notes_readonly(state, &projects);
            mem_notes = disk_notes;
            mem_meta = disk_meta;
        }
        (mem_notes, mem_meta, mem_tombs)
    } else {
        let (disk_notes, disk_meta) = collect_disk_notes_readonly(state, &projects);
        let local_note_tombs = state
            .store
            .get_system_setting::<std::collections::BTreeMap<
                String,
                std::collections::BTreeMap<String, chrono::DateTime<Utc>>,
            >>("sync_note_tombstones")
            .ok()
            .flatten()
            .unwrap_or_default();
        (disk_notes, disk_meta, local_note_tombs)
    };
    assemble_sync_bundle(
        state,
        profile,
        projects,
        tasks,
        notes,
        note_meta,
        note_tombstones,
    )
}

pub(crate) fn build_sync_bundle(state: &AppState, profile: SetupSyncProfile) -> SetupSyncBundle {
    let projects = state.store.list_projects().unwrap_or_default();
    let tasks = state.store.list_tasks(None).unwrap_or_default();
    let (notes, note_meta, note_tombstones) = if state.cloud_vault.is_cloud_notes_mode(state) {
        match state.cloud_vault.try_export_snapshot() {
            Ok((mut mem_notes, mut mem_meta, mem_tombs)) => {
                if mem_notes.is_empty()
                    && mem_tombs.is_empty()
                    && !state.cloud_vault.is_legacy_disk_migration_completed(state)
                {
                    let (disk_notes, disk_meta) = collect_disk_notes_readonly(state, &projects);
                    mem_notes = disk_notes;
                    mem_meta = disk_meta;
                }
                (mem_notes, mem_meta, mem_tombs)
            }
            Err(err) => {
                tracing::warn!(%err, "sync build_sync_bundle encountered contended cloud vault snapshot");
                (
                    std::collections::BTreeMap::new(),
                    std::collections::BTreeMap::new(),
                    std::collections::BTreeMap::new(),
                )
            }
        }
    } else {
        let (disk_notes, disk_meta) = collect_disk_notes_readonly(state, &projects);
        let local_note_tombs = state
            .store
            .get_system_setting::<std::collections::BTreeMap<
                String,
                std::collections::BTreeMap<String, chrono::DateTime<Utc>>,
            >>("sync_note_tombstones")
            .ok()
            .flatten()
            .unwrap_or_default();
        (disk_notes, disk_meta, local_note_tombs)
    };
    assemble_sync_bundle(
        state,
        profile,
        projects,
        tasks,
        notes,
        note_meta,
        note_tombstones,
    )
}

/// Parse and forward-migrate a raw JSON `SetupSyncBundle` (from Google Drive `appDataFolder`,
/// a Homelab Peer, or an older Desktop/Android export) up to `SETUP_BUNDLE_SCHEMA_VERSION`.
///
/// - Legacy unversioned bundles default to `schema_version = 1` and are migrated in place to `v2`.
/// - Bundles created by a newer incompatible schema (`schema_version > SETUP_BUNDLE_SCHEMA_VERSION`)
///   are rejected cleanly so an older binary never silently drops newer fields.
pub fn migrate_setup_sync_bundle(mut raw: Value) -> Result<(SetupSyncBundle, u32), String> {
    let original_version = raw
        .get("schema_version")
        .and_then(|v| v.as_u64())
        .map(|v| v as u32)
        .unwrap_or(1);

    if original_version > metrodeck_protocol::SETUP_BUNDLE_SCHEMA_VERSION {
        return Err(format!(
            "unsupported sync bundle schema v{original_version} (this build supports up to v{}; please update MetroDeck before syncing)",
            metrodeck_protocol::SETUP_BUNDLE_SCHEMA_VERSION
        ));
    }

    if original_version < 2 {
        if let Some(obj) = raw.as_object_mut() {
            // v1 -> v2: promote legacy `project_secrets` alias to canonical `secrets`
            if !obj.contains_key("secrets") {
                if let Some(legacy_sec) = obj.remove("project_secrets") {
                    obj.insert("secrets".into(), legacy_sec);
                }
            }
            // v1 -> v2: normalize legacy extension fields (`core.stt` mock backend, missing compatibility)
            if let Some(exts) = obj.get_mut("extensions").and_then(|v| v.as_array_mut()) {
                for ext in exts {
                    let is_stt = ext.get("id").and_then(|v| v.as_str()) == Some("core.stt");
                    if is_stt
                        && ext
                            .pointer("/config_values/backend")
                            .and_then(|v| v.as_str())
                            == Some("mock")
                    {
                        if let Some(cfg) = ext
                            .get_mut("config_values")
                            .and_then(|v| v.as_object_mut())
                        {
                            cfg.insert("backend".into(), json!("whisper_cli"));
                        }
                    }
                    if ext.get("compatibility").is_none() {
                        if let Some(ext_obj) = ext.as_object_mut() {
                            ext_obj.insert(
                                "compatibility".into(),
                                json!({ "protocol_version": 1, "uses_apis": [] }),
                            );
                        }
                    }
                }
            }
            obj.insert(
                "schema_version".into(),
                json!(metrodeck_protocol::SETUP_BUNDLE_SCHEMA_VERSION),
            );
        }
    }

    let mut bundle: SetupSyncBundle = serde_json::from_value(raw)
        .map_err(|e| format!("invalid SetupSyncBundle (schema v{original_version}): {e}"))?;
    bundle.schema_version = metrodeck_protocol::SETUP_BUNDLE_SCHEMA_VERSION;
    Ok((bundle, original_version))
}

// ============================================================================
// HTTP REST API Handlers (`/api/v1/account/*`)
// ============================================================================

/// `GET /api/v1/account/profile` — Returns active Setup Sync Profile, linked accounts,
/// synced devices, OAuth availability, and linkable existing integrations.
pub async fn api_get_profile(State(state): State<AppState>) -> ApiResult<Value> {
    let profile = get_or_init_profile(&state);
    maybe_spawn_stale_google_token_check(&state, &profile);
    let linked_int_ids: std::collections::HashSet<String> = profile
        .linked_accounts
        .iter()
        .filter_map(|a| a.integration_id.clone())
        .collect();

    let linkable_integrations: Vec<Value> = state
        .store
        .list_provider_integrations()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| !linked_int_ids.contains(&i.id))
        .filter_map(|i| {
            let mapped = match i.provider {
                AiProviderKind::Gemini => Some("google"),
                AiProviderKind::Github => Some("github"),
                AiProviderKind::Gitlab => Some("gitlab"),
                _ => None,
            }?;
            Some(json!({
                "integration_id": i.id,
                "provider": mapped,
                "name": i.name,
                "account_label": i.account_label,
                "status": i.status,
            }))
        })
        .collect();

    let auth_broker_url = resolve_auth_broker_url(&state);
    let has_broker = auth_broker_url.is_some();
    let oauth_configured = json!({
        "google": has_broker || resolve_provider_client_id(&state, SyncIdentityProvider::Google, None).is_some(),
        "github": has_broker || resolve_provider_client_id(&state, SyncIdentityProvider::Github, None).is_some(),
        "gitlab": has_broker || resolve_provider_client_id(&state, SyncIdentityProvider::Gitlab, None).is_some(),
        "oidc": resolve_provider_client_id(&state, SyncIdentityProvider::Oidc, None).is_some()
            && resolve_oidc_issuer(&state, None).is_some(),
    });
    let oauth_client_ids = json!({
        "auth_broker_url": auth_broker_url,
        "google": resolve_provider_client_id(&state, SyncIdentityProvider::Google, None),
        "github": resolve_provider_client_id(&state, SyncIdentityProvider::Github, None),
        "gitlab": resolve_provider_client_id(&state, SyncIdentityProvider::Gitlab, None),
        "oidc": resolve_provider_client_id(&state, SyncIdentityProvider::Oidc, None),
        "oidc_issuer_url": resolve_oidc_issuer(&state, None),
    });
    let oauth_redirect_uri = format!(
        "http://{}/api/v1/account/oauth/callback",
        state.config.bind_addr
    );

    let android_sync_uri = build_android_sync_uri(&state, &profile);

    Ok(Json(json!({
        "ok": true,
        "profile": profile,
        "auth_broker_url": auth_broker_url,
        "oauth_configured": oauth_configured,
        "oauth_client_ids": oauth_client_ids,
        "oauth_redirect_uri": oauth_redirect_uri,
        "linkable_integrations": linkable_integrations,
        "android_sync_uri": android_sync_uri,
    })))
}

/// `PUT /api/v1/account/oauth/config` — Save OAuth Client ID (and optional Client Secret in host 0600 vault)
/// OR configure a stateless MetroDeck OAuth Broker URL (`https://auth.metrodeck.app`).
pub async fn api_save_oauth_client_config(
    State(state): State<AppState>,
    Json(req): Json<SaveOAuthClientConfigRequest>,
) -> ApiResult<Value> {
    let cfg = persist_oauth_client_config(
        &state,
        req.provider,
        &req.client_id,
        req.client_secret.as_deref(),
        req.oidc_issuer_url.as_deref(),
        req.auth_broker_url.as_deref(),
    )
    .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;

    Ok(Json(json!({
        "ok": true,
        "provider": req.provider.as_str(),
        "oauth_client_config": cfg,
        "oauth_redirect_uri": format!("http://{}/api/v1/account/oauth/callback", state.config.bind_addr),
    })))
}

/// `POST /api/v1/account/onboarding` — First-launch choice: Local Only vs Account Sync (Google/GitHub/GitLab/OIDC) vs Git/NAS.
pub async fn api_complete_onboarding(
    State(state): State<AppState>,
    Json(req): Json<CompleteOnboardingRequest>,
) -> ApiResult<Value> {
    let mut profile = get_or_init_profile(&state);
    profile.onboarding_completed = true;
    profile.storage_mode = req.storage_mode;
    if let Some(name) = req.display_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        profile.display_name = name.to_string();
    }
    if let Some(ep) = req.cloud_sync_endpoint {
        let trimmed = ep.trim().to_string();
        profile.cloud_sync_endpoint = if trimmed.is_empty() { None } else { Some(trimmed) };
    }
    if let Some(auto_android) = req.auto_sync_android {
        profile.auto_sync_android = auto_android;
    }

    if let Some(initial) = req.initial_account {
        upsert_linked_account_on_profile(&state, &mut profile, initial)
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    } else {
        profile.sync_revision += 1;
    }

    save_profile(&state, &mut profile).map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let android_sync_uri = build_android_sync_uri(&state, &profile);

    Ok(Json(json!({
        "ok": true,
        "profile": profile,
        "android_sync_uri": android_sync_uri,
    })))
}

/// `POST /api/v1/account/link` — Link Google, GitHub, GitLab, or OIDC account to the same Setup Profile.
pub async fn api_link_account(
    State(state): State<AppState>,
    Json(req): Json<LinkAccountRequest>,
) -> ApiResult<Value> {
    let has_fresh_token = req
        .access_token
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    let mut profile = get_or_init_profile(&state);
    let linked = upsert_linked_account_on_profile(&state, &mut profile, req)
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    save_profile(&state, &mut profile).map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    // Auto-enable secure OIDC-authenticated peer hosting & unique `host-<machine_id>` registration
    // so two standalone machines signed into the same account immediately see each other in
    // Direct Machines and auto-elect a shared WebSocket collab hub.
    let _ = crate::infra_registry::ensure_auto_local_hosting_for_account(&state);
    let google_drive_sync = if linked.provider == SyncIdentityProvider::Google && has_fresh_token {
        let em = linked.email.as_deref().or(profile.primary_email.as_deref());
        crate::storage_sync::auto_enable_google_drive_sync(&state, em).await
    } else {
        None
    };
    Ok(Json(json!({
        "ok": true,
        "account": linked,
        "profile": profile,
        "google_drive_sync": google_drive_sync,
    })))
}

/// `DELETE /api/v1/account/link/{id}` — Unlink a secondary (or primary) account from this Setup Profile.
pub async fn api_unlink_account(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Value> {
    let mut profile = get_or_init_profile(&state);
    let before = profile.linked_accounts.len();
    profile.linked_accounts.retain(|a| a.id != id);
    if profile.linked_accounts.len() == before {
        return Err(api_err(StatusCode::NOT_FOUND, format!("linked account '{id}' not found")));
    }
    delete_account_vault_token(&state, &id);

    // Promote first remaining account if primary was removed
    if !profile.linked_accounts.is_empty() && !profile.linked_accounts.iter().any(|a| a.is_primary)
    {
        profile.linked_accounts[0].is_primary = true;
        profile.display_name = profile.linked_accounts[0].display_name.clone();
        profile.primary_email = profile.linked_accounts[0].email.clone();
    } else if profile.linked_accounts.is_empty() {
        profile.primary_email = None;
    }
    profile.sync_revision += 1;
    save_profile(&state, &mut profile).map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if !profile
        .linked_accounts
        .iter()
        .any(|a| a.provider == SyncIdentityProvider::Google)
    {
        crate::storage_sync::disable_google_drive_sync_on_sign_out(&state);
    }
    Ok(Json(json!({
        "ok": true,
        "unlinked_id": id,
        "profile": profile,
    })))
}

/// `POST /api/v1/account/primary/{id}` — Set a linked account as primary identity for this setup.
pub async fn api_set_primary_account(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Value> {
    let mut profile = get_or_init_profile(&state);
    if !profile.linked_accounts.iter().any(|a| a.id == id) {
        return Err(api_err(StatusCode::NOT_FOUND, format!("linked account '{id}' not found")));
    }
    for acct in &mut profile.linked_accounts {
        acct.is_primary = acct.id == id;
        if acct.is_primary {
            profile.display_name = acct.display_name.clone();
            profile.primary_email = acct.email.clone();
        }
    }
    profile.sync_revision += 1;
    save_profile(&state, &mut profile).map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(json!({
        "ok": true,
        "profile": profile,
    })))
}

/// `POST /api/v1/account/sign-out` — Switch back to Local Only without deleting any local projects.
pub async fn api_sign_out(State(state): State<AppState>) -> ApiResult<Value> {
    let mut profile = get_or_init_profile(&state);
    for acct in &profile.linked_accounts {
        delete_account_vault_token(&state, &acct.id);
    }
    profile.linked_accounts.clear();
    profile.primary_email = None;
    profile.storage_mode = SyncStorageMode::LocalOnly;
    // Show the sign-in / local-mode picker again: without this a signed-out desktop kept
    // `onboarding_completed = true` and never offered sign-in again.
    profile.onboarding_completed = false;
    profile.sync_revision += 1;
    save_profile(&state, &mut profile).map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    crate::storage_sync::disable_google_drive_sync_on_sign_out(&state);
    // COL-R6-H4: Immediately terminate active realtime collab WebSocket sessions on sign-out.
    state.collab.kick_all();
    Ok(Json(json!({
        "ok": true,
        "profile": profile,
    })))
}

fn is_loopback_url_host(raw: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(raw.trim()) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let bare = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if bare == "localhost" || bare.ends_with(".localhost") {
        return true;
    }
    bare.parse::<std::net::IpAddr>().is_ok_and(|ip| match ip {
        std::net::IpAddr::V4(v4) => v4.is_loopback(),
        std::net::IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    })
}

/// Security (SRV-R5-H3 / SRV-R6-M2): Pre-validate OIDC/OAuth outbound URLs before passing them to
/// `reqwest` (since `hyper-util` skips custom DNS resolvers for literal IP URLs). Rejects
/// metadata/link-local IPs unconditionally, enforces `https://` for non-loopback endpoints, and
/// prevents non-loopback issuers from steering discovery to loopback hosts.
fn validate_oauth_endpoint_url(
    label: &str,
    raw: &str,
    allow_loopback: bool,
) -> Result<String, String> {
    let trimmed = raw.trim();
    let parsed = crate::extensions::validate_outbound_http_url(trimmed, &[])
        .map_err(|e| format!("invalid {label}: {e}"))?;
    if !allow_loopback {
        if parsed.scheme() != "https" {
            return Err(format!(
                "invalid {label}: https:// is required for non-loopback OAuth/OIDC endpoints"
            ));
        }
        if is_loopback_url_host(trimmed) {
            return Err(format!(
                "invalid {label}: loopback endpoint is not permitted for non-loopback issuer"
            ));
        }
    }
    Ok(trimmed.to_string())
}

fn build_oauth_http_client(
    timeout: std::time::Duration,
    allow_loopback: bool,
) -> Result<reqwest::Client, String> {
    if allow_loopback {
        crate::net_security::build_lan_http_client(timeout, false)
    } else {
        crate::net_security::build_remote_http_client(timeout)
    }
}

async fn discover_oidc_endpoints(
    issuer: &str,
) -> Result<(String, String, Option<String>), String> {
    let base = issuer.trim().trim_end_matches('/');
    let issuer_is_loopback = is_loopback_url_host(base);
    validate_oauth_endpoint_url("oidc_issuer_url", base, issuer_is_loopback)?;

    let well_known = format!("{base}/.well-known/openid-configuration");
    validate_oauth_endpoint_url("oidc_discovery_url", &well_known, issuer_is_loopback)?;

    if let Ok(client) = build_oauth_http_client(std::time::Duration::from_secs(6), issuer_is_loopback)
    {
        if let Ok(resp) = client.get(&well_known).send().await {
            if resp.status().is_success() {
                if let Ok(bytes) =
                    crate::net_security::read_bounded_response_bytes(resp, 256 * 1024).await
                {
                    if let Ok(doc) = serde_json::from_slice::<Value>(&bytes) {
                        let raw_auth_ep = doc
                            .get("authorization_endpoint")
                            .and_then(|v| v.as_str())
                            .map(String::from)
                            .unwrap_or_else(|| format!("{base}/authorize"));
                        let raw_tok_ep = doc
                            .get("token_endpoint")
                            .and_then(|v| v.as_str())
                            .map(String::from)
                            .unwrap_or_else(|| format!("{base}/oauth/token"));
                        let raw_ui_ep = doc
                            .get("userinfo_endpoint")
                            .and_then(|v| v.as_str())
                            .map(String::from);

                        let auth_ep = validate_oauth_endpoint_url(
                            "authorization_endpoint",
                            &raw_auth_ep,
                            issuer_is_loopback,
                        )?;
                        let tok_ep = validate_oauth_endpoint_url(
                            "token_endpoint",
                            &raw_tok_ep,
                            issuer_is_loopback,
                        )?;
                        let ui_ep = match raw_ui_ep {
                            Some(ref u) if !u.trim().is_empty() => Some(
                                validate_oauth_endpoint_url(
                                    "userinfo_endpoint",
                                    u,
                                    issuer_is_loopback,
                                )?,
                            ),
                            _ => None,
                        };
                        return Ok((auth_ep, tok_ep, ui_ep));
                    }
                }
            }
        }
    }

    let auth_ep = validate_oauth_endpoint_url(
        "authorization_endpoint",
        &format!("{base}/authorize"),
        issuer_is_loopback,
    )?;
    let tok_ep = validate_oauth_endpoint_url(
        "token_endpoint",
        &format!("{base}/oauth/token"),
        issuer_is_loopback,
    )?;
    let ui_ep = validate_oauth_endpoint_url(
        "userinfo_endpoint",
        &format!("{base}/userinfo"),
        issuer_is_loopback,
    )?;
    Ok((auth_ep, tok_ep, Some(ui_ep)))
}

fn pending_oauth_allows_loopback(pending: &PendingOAuthState) -> bool {
    if let Some(ref broker) = pending.broker_url {
        is_loopback_url_host(broker)
    } else {
        pending
            .oidc_issuer_url
            .as_deref()
            .is_some_and(is_loopback_url_host)
    }
}

async fn exchange_oauth_code_for_tokens(
    pending: &PendingOAuthState,
    code: &str,
) -> Result<OAuthTokenBundle, String> {
    let allow_loopback = pending_oauth_allows_loopback(pending);
    let client = build_oauth_http_client(std::time::Duration::from_secs(12), allow_loopback)
        .map_err(|e| format!("http client init: {e}"))?;

    let resp = if let Some(ref broker) = pending.broker_url {
        let exchange_url = format!("{broker}/v1/oauth/{}/exchange", pending.provider.as_str());
        validate_oauth_endpoint_url("auth_broker_exchange_url", &exchange_url, allow_loopback)
            .map_err(|e| format!("blocked auth broker exchange URL: {e}"))?;
        client
            .post(&exchange_url)
            .header("Accept", "application/json")
            .header("User-Agent", "metrodeck-daemon")
            .json(&json!({
                "code": code,
                "code_verifier": pending.code_verifier,
            }))
            .send()
            .await
            .map_err(|e| format!("auth broker exchange failed: {e}"))?
    } else {
        validate_oauth_endpoint_url("token_endpoint", &pending.token_endpoint, allow_loopback)
            .map_err(|e| format!("blocked token_endpoint URL: {e}"))?;
        let mut form: Vec<(&str, String)> = vec![
            ("grant_type", "authorization_code".into()),
            ("code", code.to_string()),
            ("redirect_uri", pending.redirect_uri.clone()),
            ("client_id", pending.client_id.clone()),
            ("code_verifier", pending.code_verifier.clone()),
        ];
        if let Some(ref secret) = pending.client_secret {
            if !secret.trim().is_empty() {
                form.push(("client_secret", secret.clone()));
            }
        }
        client
            .post(&pending.token_endpoint)
            .header("Accept", "application/json")
            .header("User-Agent", "metrodeck-daemon")
            .form(&form)
            .send()
            .await
            .map_err(|e| format!("token exchange request failed: {e}"))?
    };

    let status = resp.status();
    // Security (SRV-R5-H3): Enforce bounded response reading and truncate error snippets so
    // an upstream token endpoint can never OOM the daemon or reflect unbounded response bodies.
    let body_bytes = crate::net_security::read_bounded_response_bytes(resp, 256 * 1024)
        .await
        .map_err(|e| format!("token endpoint response rejected: {e}"))?;
    let body_text = String::from_utf8_lossy(&body_bytes);
    let body_snippet: String = body_text.trim().chars().take(256).collect();
    let val: Value = serde_json::from_slice(&body_bytes)
        .map_err(|_| format!("provider token endpoint returned HTTP {status}: {body_snippet}"))?;

    if !status.is_success() || val.get("error").is_some() {
        let err_code = val
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("token_exchange_failed");
        let err_desc: String = val
            .get("error_description")
            .and_then(|v| v.as_str())
            .unwrap_or(&body_snippet)
            .chars()
            .take(256)
            .collect();
        return Err(format!("{err_code}: {err_desc}"));
    }

    let access_token = val
        .get("access_token")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .ok_or_else(|| "provider token response did not include an access_token".to_string())?;

    Ok(OAuthTokenBundle {
        access_token,
        refresh_token: val
            .get("refresh_token")
            .and_then(|v| v.as_str())
            .map(String::from),
        id_token: val
            .get("id_token")
            .and_then(|v| v.as_str())
            .map(String::from),
        scope: val
            .get("scope")
            .and_then(|v| v.as_str())
            .map(String::from),
        expires_in: val.get("expires_in").and_then(|v| v.as_u64()),
    })
}

fn decode_jwt_payload_claims(jwt: &str) -> Option<Value> {
    let payload_b64 = jwt.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload_b64).ok()?;
    serde_json::from_slice::<Value>(&bytes).ok()
}

async fn fetch_verified_oauth_identity(
    pending: &PendingOAuthState,
    tokens: &OAuthTokenBundle,
) -> VerifiedOAuthIdentity {
    let mut id = VerifiedOAuthIdentity::default();

    // Seed from verified id_token JWT payload if present (Google / GitLab / OIDC)
    if let Some(ref id_tok) = tokens.id_token {
        if let Some(claims) = decode_jwt_payload_claims(id_tok) {
            id.subject = claims.get("sub").and_then(|v| v.as_str()).map(String::from);
            id.email = claims.get("email").and_then(|v| v.as_str()).map(String::from);
            id.display_name = claims.get("name").and_then(|v| v.as_str()).map(String::from);
            id.avatar_url = claims
                .get("picture")
                .and_then(|v| v.as_str())
                .map(String::from);
        }
    }

    let allow_loopback = pending_oauth_allows_loopback(pending);
    let Ok(client) = build_oauth_http_client(std::time::Duration::from_secs(10), allow_loopback)
    else {
        return id;
    };

    if let Some(ref ui_ep) = pending.userinfo_endpoint {
        if validate_oauth_endpoint_url("userinfo_endpoint", ui_ep, allow_loopback).is_ok() {
            if let Ok(resp) = client
                .get(ui_ep)
                .bearer_auth(&tokens.access_token)
                .header("Accept", "application/json")
                .header("User-Agent", "metrodeck-daemon")
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(bytes) =
                        crate::net_security::read_bounded_response_bytes(resp, 256 * 1024).await
                    {
                        if let Ok(val) = serde_json::from_slice::<Value>(&bytes) {
                            if let Some(sub) = val
                                .get("sub")
                                .and_then(|v| v.as_str())
                                .map(String::from)
                                .or_else(|| {
                                    val.get("id").and_then(|v| v.as_u64()).map(|n| n.to_string())
                                })
                                .or_else(|| val.get("id").and_then(|v| v.as_str()).map(String::from))
                            {
                                id.subject = Some(sub);
                            }
                            if let Some(em) = val
                                .get("email")
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                id.email = Some(em.to_string());
                            }
                            if let Some(name) = val
                                .get("name")
                                .and_then(|v| v.as_str())
                                .or_else(|| val.get("login").and_then(|v| v.as_str()))
                                .or_else(|| val.get("username").and_then(|v| v.as_str()))
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                id.display_name = Some(name.to_string());
                            }
                            if let Some(pic) = val
                                .get("picture")
                                .and_then(|v| v.as_str())
                                .or_else(|| val.get("avatar_url").and_then(|v| v.as_str()))
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                id.avatar_url = Some(pic.to_string());
                            }
                        }
                    }
                }
            }
        }
    }

    // GitHub private email fallback via `/user/emails`
    if pending.provider == SyncIdentityProvider::Github && id.email.is_none() {
        if let Ok(gh_client) =
            crate::net_security::build_remote_http_client(std::time::Duration::from_secs(10))
        {
            if let Ok(resp) = gh_client
                .get("https://api.github.com/user/emails")
                .bearer_auth(&tokens.access_token)
                .header("Accept", "application/json")
                .header("User-Agent", "metrodeck-daemon")
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(bytes) =
                        crate::net_security::read_bounded_response_bytes(resp, 256 * 1024).await
                    {
                        if let Ok(arr) = serde_json::from_slice::<Vec<Value>>(&bytes) {
                            if let Some(em) = arr
                                .iter()
                                .find(|e| e.get("primary").and_then(|b| b.as_bool()) == Some(true))
                                .or_else(|| arr.first())
                                .and_then(|e| e.get("email").and_then(|s| s.as_str()))
                            {
                                id.email = Some(em.to_string());
                            }
                        }
                    }
                }
            }
        }
    }

    id
}

/// `POST /api/v1/account/oauth/start` — Build a real browser OAuth2 + PKCE (S256) authorize URL for
/// Google, GitHub, GitLab, or custom OIDC, optionally saving Client ID/Secret & launching OS browser.
pub async fn api_start_oauth_link(
    State(state): State<AppState>,
    Json(req): Json<StartOAuthLinkRequest>,
) -> ApiResult<Value> {
    if req.provider == SyncIdentityProvider::Local {
        return Err(api_err(StatusCode::BAD_REQUEST, "local does not use OAuth"));
    }

    let base = req
        .redirect_base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_end_matches('/').to_string())
        .unwrap_or_else(|| format!("http://{}", state.config.bind_addr));
    let redirect_uri = format!("{base}/api/v1/account/oauth/callback");

    // Optionally persist Client ID (+ optional Client Secret in host 0600 vault) in 1 step!
    if req.save_client_config {
        if let Some(cid) = req.client_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            persist_oauth_client_config(
                &state,
                req.provider,
                cid,
                req.client_secret.as_deref(),
                req.oidc_issuer_url.as_deref(),
                None,
            )
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
        }
    }

    let client_id_opt = resolve_provider_client_id(&state, req.provider, req.client_id.as_deref());
    let client_secret =
        resolve_provider_client_secret(&state, req.provider, req.client_secret.as_deref());
    let broker_url_opt = if client_id_opt.is_none()
        && matches!(
            req.provider,
            SyncIdentityProvider::Google | SyncIdentityProvider::Github | SyncIdentityProvider::Gitlab
        ) {
        resolve_auth_broker_url(&state)
    } else {
        None
    };

    if client_id_opt.is_none() && broker_url_opt.is_none() {
        return Ok(Json(json!({
            "ok": true,
            "oauth_ready": false,
            "provider": req.provider.as_str(),
            "redirect_uri": redirect_uri,
            "message": format!(
                "Configure a {} OAuth Client ID (or set AE_AUTH_BROKER_URL) to launch real browser sign-in.",
                req.provider.as_str()
            ),
        })));
    }

    let client_id = client_id_opt.unwrap_or_else(|| "broker".to_string());
    let (code_verifier, code_challenge) =
        generate_pkce_pair().map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let state_nonce = format!("st_{}", Uuid::now_v7().simple());

    let (auth_url, token_endpoint, userinfo_endpoint, resolved_issuer) =
        if let Some(ref broker) = broker_url_opt {
            let broker_is_loopback = is_loopback_url_host(broker);
            validate_oauth_endpoint_url("auth_broker_url", broker, broker_is_loopback)
                .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
            let url = format!(
                "{broker}/v1/oauth/{}/start?redirect_to={}&code_challenge={}&state={}",
                req.provider.as_str(),
                urlencoding_minimal(&redirect_uri),
                urlencoding_minimal(&code_challenge),
                urlencoding_minimal(&state_nonce),
            );
            let (ui_ep, iss) = match req.provider {
                SyncIdentityProvider::Google => (
                    Some("https://openidconnect.googleapis.com/v1/userinfo".to_string()),
                    Some("https://accounts.google.com".to_string()),
                ),
                SyncIdentityProvider::Github => {
                    (Some("https://api.github.com/user".to_string()), None)
                }
                SyncIdentityProvider::Gitlab => (
                    Some("https://gitlab.com/api/v4/user".to_string()),
                    Some("https://gitlab.com".to_string()),
                ),
                _ => (None, None),
            };
            (
                url,
                format!("{broker}/v1/oauth/{}/exchange", req.provider.as_str()),
                ui_ep,
                iss,
            )
        } else {
            match req.provider {
                SyncIdentityProvider::Google => (
                    format!(
                        "https://accounts.google.com/o/oauth2/v2/auth?client_id={}&redirect_uri={}&response_type=code&scope=openid%20email%20profile%20https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fdrive.appdata&access_type=offline&prompt=consent&code_challenge={}&code_challenge_method=S256&state={}",
                        urlencoding_minimal(&client_id),
                        urlencoding_minimal(&redirect_uri),
                        urlencoding_minimal(&code_challenge),
                        urlencoding_minimal(&state_nonce)
                    ),
                    "https://oauth2.googleapis.com/token".to_string(),
                    Some("https://openidconnect.googleapis.com/v1/userinfo".to_string()),
                    Some("https://accounts.google.com".to_string()),
                ),
                SyncIdentityProvider::Github => (
                    format!(
                        "https://github.com/login/oauth/authorize?client_id={}&redirect_uri={}&scope=read:user%20user:email&code_challenge={}&code_challenge_method=S256&state={}",
                        urlencoding_minimal(&client_id),
                        urlencoding_minimal(&redirect_uri),
                        urlencoding_minimal(&code_challenge),
                        urlencoding_minimal(&state_nonce)
                    ),
                    "https://github.com/login/oauth/access_token".to_string(),
                    Some("https://api.github.com/user".to_string()),
                    None,
                ),
                SyncIdentityProvider::Gitlab => (
                    format!(
                        "https://gitlab.com/oauth/authorize?client_id={}&redirect_uri={}&response_type=code&scope=openid%20profile%20email&code_challenge={}&code_challenge_method=S256&state={}",
                        urlencoding_minimal(&client_id),
                        urlencoding_minimal(&redirect_uri),
                        urlencoding_minimal(&code_challenge),
                        urlencoding_minimal(&state_nonce)
                    ),
                    "https://gitlab.com/oauth/token".to_string(),
                    Some("https://gitlab.com/api/v4/user".to_string()),
                    Some("https://gitlab.com".to_string()),
                ),
                SyncIdentityProvider::Oidc => {
                    let issuer = resolve_oidc_issuer(&state, req.oidc_issuer_url.as_deref())
                        .ok_or_else(|| api_err(StatusCode::BAD_REQUEST, "OIDC Issuer URL is required"))?;
                    // Security (SRV-R5-H3): Always validate `oidc_issuer_url` (even when
                    // `save_client_config == false`) and all discovered OIDC endpoints!
                    let (auth_ep, tok_ep, ui_ep) = discover_oidc_endpoints(&issuer)
                        .await
                        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
                    let sep = if auth_ep.contains('?') { '&' } else { '?' };
                    let url = format!(
                        "{auth_ep}{sep}client_id={}&redirect_uri={}&response_type=code&scope=openid%20profile%20email&code_challenge={}&code_challenge_method=S256&state={}",
                        urlencoding_minimal(&client_id),
                        urlencoding_minimal(&redirect_uri),
                        urlencoding_minimal(&code_challenge),
                        urlencoding_minimal(&state_nonce)
                    );
                    (url, tok_ep, ui_ep, Some(issuer))
                }
                SyncIdentityProvider::Local => unreachable!(),
            }
        };

    let safe_mobile_redirect = req
        .mobile_redirect_uri
        .as_deref()
        .map(str::trim)
        .filter(|s| s.starts_with("metrodeck://"))
        .map(String::from);

    if let Ok(mut guard) = pending_oauth_map().lock() {
        prune_stale_pending_oauth(&mut guard);
        guard.insert(
            state_nonce.clone(),
            PendingOAuthState {
                provider: req.provider,
                client_id,
                client_secret,
                broker_url: broker_url_opt.clone(),
                oidc_issuer_url: resolved_issuer,
                token_endpoint,
                userinfo_endpoint,
                code_verifier,
                redirect_uri: redirect_uri.clone(),
                server_base_url: base.clone(),
                mobile_redirect_uri: safe_mobile_redirect.clone(),
                created_at: Utc::now(),
            },
        );
    }

    let browser_opened = if req.open_host_browser && safe_mobile_redirect.is_none() {
        open_url_in_host_browser(&auth_url)
    } else {
        false
    };

    Ok(Json(json!({
        "ok": true,
        "oauth_ready": true,
        "provider": req.provider.as_str(),
        "state": state_nonce,
        "auth_url": auth_url,
        "redirect_uri": redirect_uri,
        "mobile_redirect_uri": safe_mobile_redirect,
        "browser_opened": browser_opened,
    })))
}

#[derive(Debug, Deserialize)]
pub struct OAuthCallbackQuery {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
    pub error_description: Option<String>,
}

fn html_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

fn oauth_html_page(title: &str, subtitle: &str, ok: bool) -> Response {
    let color = if ok { "#34d399" } else { "#f87171" };
    let safe_title = html_escape(title);
    let safe_subtitle = html_escape(subtitle);
    let html = Html(format!(
        "<!doctype html><html><head><meta charset='utf-8'><title>{safe_title}</title></head><body style='margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;font-family:-apple-system,BlinkMacSystemFont,Segoe UI,sans-serif;background:#0b0d12;color:#e5e7eb'><div style='max-width:420px;padding:32px;border-radius:16px;background:#131720;border:1px solid #262c3a;text-align:center'><div style='width:12px;height:12px;border-radius:50%;background:{color};margin:0 auto 14px'></div><h2 style='margin:0 0 8px;font-size:18px'>{safe_title}</h2><p style='margin:0;color:#9ca3af;font-size:13.5px;line-height:1.5'>{safe_subtitle}</p></div></body></html>"
    ));
    (
        [
            (
                axum::http::header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'",
            ),
            (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (axum::http::header::CACHE_CONTROL, "no-store"),
            (axum::http::header::REFERRER_POLICY, "no-referrer"),
        ],
        html,
    )
        .into_response()
}

/// `GET /api/v1/account/oauth/callback` — Real OAuth2 + PKCE token exchange, verified UserInfo lookup,
/// host 0600 token vaulting, live SSE event emission, and mobile `metrodeck://auth/callback` redirect.
pub async fn api_oauth_callback(
    State(state): State<AppState>,
    Query(q): Query<OAuthCallbackQuery>,
) -> Response {
    let pending = q.state.as_deref().and_then(|st| {
        pending_oauth_map().lock().ok().and_then(|mut m| {
            prune_stale_pending_oauth(&mut m);
            m.remove(st)
        })
    });

    if let Some(err) = q.error {
        let detail = q
            .error_description
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(err);
        if let Some(ref p) = pending {
            let _ = state.store.append_event(
                "account.oauth_failed",
                None,
                None,
                json!({ "provider": p.provider.as_str(), "error": detail }),
            );
            if let Some(ref mobile_uri) = p.mobile_redirect_uri {
                let sep = if mobile_uri.contains('?') { '&' } else { '?' };
                let target = format!(
                    "{mobile_uri}{sep}status=error&provider={}&error={}",
                    urlencoding_minimal(p.provider.as_str()),
                    urlencoding_minimal(&detail)
                );
                return Redirect::to(&target).into_response();
            }
        }
        return oauth_html_page(
            "Sign-in cancelled",
            &format!("{detail}. You can close this tab and return to MetroDeck."),
            false,
        )
        .into_response();
    }

    let Some(pending) = pending else {
        return oauth_html_page(
            "Expired OAuth session",
            "This sign-in link has expired or was already used. Please try again in MetroDeck.",
            false,
        )
        .into_response();
    };

    let Some(code) = q.code.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return oauth_html_page(
            "Missing authorization code",
            "The OAuth provider did not return a code. Please try again in MetroDeck.",
            false,
        )
        .into_response();
    };

    // 1. Exchange authorization code + PKCE verifier for real OAuth tokens
    let tokens = match exchange_oauth_code_for_tokens(&pending, code).await {
        Ok(t) => t,
        Err(err) => {
            let _ = state.store.append_event(
                "account.oauth_failed",
                None,
                None,
                json!({ "provider": pending.provider.as_str(), "error": err }),
            );
            if let Some(ref mobile_uri) = pending.mobile_redirect_uri {
                let sep = if mobile_uri.contains('?') { '&' } else { '?' };
                let target = format!(
                    "{mobile_uri}{sep}status=error&provider={}&error={}",
                    urlencoding_minimal(pending.provider.as_str()),
                    urlencoding_minimal(&err)
                );
                return Redirect::to(&target).into_response();
            }
            return oauth_html_page(
                "Token exchange failed",
                &format!("{err}. Check your OAuth Client ID / Secret and Redirect URI ({}) in your provider console.", pending.redirect_uri),
                false,
            )
            .into_response();
        }
    };

    // 2. Fetch real verified user identity from provider userinfo endpoint / ID token
    let identity = fetch_verified_oauth_identity(&pending, &tokens).await;

    let mut profile = get_or_init_profile(&state);
    let is_first = profile.linked_accounts.is_empty();
    let linked = upsert_linked_account_on_profile(
        &state,
        &mut profile,
        LinkAccountRequest {
            provider: pending.provider,
            email: identity.email.clone(),
            display_name: identity
                .display_name
                .clone()
                .or_else(|| identity.email.clone())
                .or_else(|| Some(format!("{} User", pending.provider.as_str()))),
            subject: identity.subject.clone(),
            avatar_url: identity.avatar_url.clone(),
            integration_id: None,
            access_token: Some(tokens.access_token.clone()),
            refresh_token: tokens.refresh_token.clone(),
            id_token: tokens.id_token.clone(),
            expires_in: tokens.expires_in,
            oidc_issuer_url: pending.oidc_issuer_url.clone(),
            make_primary: is_first,
        },
    );

    if let Ok(ref acct) = linked {
        // Persist complete OAuth token bundle (access + refresh + id_token) strictly in local 0600 Vault
        let _ = save_account_vault_bundle(
            &state,
            &acct.id,
            &tokens,
            pending.oidc_issuer_url.as_deref(),
        );
    }

    let _ = save_profile(&state, &mut profile);

    // Automatically activate Google Drive `appDataFolder` sync on Google sign-in
    // (unless the user explicitly selected another external backend like Private Git / NAS / External DB).
    let google_drive_sync = if pending.provider == SyncIdentityProvider::Google {
        let em = identity
            .email
            .as_deref()
            .or(profile.primary_email.as_deref());
        crate::storage_sync::auto_enable_google_drive_sync(&state, em).await
    } else {
        None
    };

    let _ = state.store.append_event(
        "account.oauth_completed",
        None,
        None,
        json!({
            "provider": pending.provider.as_str(),
            "profile_id": profile.profile_id,
            "email": identity.email.as_deref().or(profile.primary_email.as_deref()),
            "display_name": identity.display_name.as_deref().unwrap_or(&profile.display_name),
            "google_drive_sync": google_drive_sync,
        }),
    );

    if let Some(ref mobile_uri) = pending.mobile_redirect_uri {
        let sep = if mobile_uri.contains('?') { '&' } else { '?' };
        let mut target = format!(
            "{mobile_uri}{sep}status=ok&provider={}&url={}&profile_id={}",
            urlencoding_minimal(pending.provider.as_str()),
            urlencoding_minimal(&pending.server_base_url),
            urlencoding_minimal(&profile.profile_id),
        );
        if let Some(em) = identity
            .email
            .as_deref()
            .or(profile.primary_email.as_deref())
            .filter(|s| !s.trim().is_empty())
        {
            target.push_str("&email=");
            target.push_str(&urlencoding_minimal(em));
        }
        if pending.provider == SyncIdentityProvider::Google {
            target.push_str("&google_access_token=");
            target.push_str(&urlencoding_minimal(&tokens.access_token));
        }
        if let Some(ref id_tok) = tokens.id_token {
            target.push_str("&oidc_id_token=");
            target.push_str(&urlencoding_minimal(id_tok));
        }
        return Redirect::to(&target).into_response();
    }

    let who = identity
        .email
        .as_deref()
        .or(identity.display_name.as_deref())
        .unwrap_or(pending.provider.as_str());

    oauth_html_page(
        "Signed in to MetroDeck",
        &format!("Authenticated as {who}. You can close this tab and return to MetroDeck."),
        true,
    )
    .into_response()
}

/// `GET /api/v1/account/sync-bundle` — Fetch secret-free setup snapshot (profile, preferences,
/// projects, secret-free infras & extensions) for Desktop & Android sync.
pub async fn api_get_sync_bundle(State(state): State<AppState>) -> ApiResult<Value> {
    let profile = get_or_init_profile(&state);
    let bundle = build_sync_bundle_async(&state, profile).await;
    Ok(Json(json!({
        "ok": true,
        "bundle": bundle,
    })))
}

fn is_loopback_bind_addr(bind_addr: &str) -> bool {
    let trimmed = bind_addr.trim();
    let host = trimmed
        .strip_prefix('[')
        .and_then(|s| s.split(']').next())
        .or_else(|| trimmed.rsplit_once(':').map(|(h, _)| h))
        .unwrap_or(trimmed)
        .trim();
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
}

fn is_loopback_http_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url.trim()) else {
        return true;
    };
    let Some(host) = parsed.host_str() else {
        return true;
    };
    let clean = host.trim_start_matches('[').trim_end_matches(']');
    clean.eq_ignore_ascii_case("localhost") || clean == "127.0.0.1" || clean == "::1"
}

/// Returns non-loopback daemon base URLs that peers on the same account can reach directly
/// for automatic standalone WebSocket collaboration hub election.
pub(crate) fn detect_advertisable_collab_endpoints(state: &AppState) -> Vec<String> {
    let local_cfg = get_local_infra_config(state);
    let peer_listener_urls = state.peer_listener.active_urls();
    let main_non_loopback = !is_loopback_bind_addr(&state.config.bind_addr);
    let has_public_url = local_cfg.enabled
        && local_cfg
            .public_url
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());

    let effective_bind_owned: String;
    let effective_bind: &str = if main_non_loopback {
        state.config.bind_addr.as_str()
    } else if !peer_listener_urls.is_empty() {
        let port = state
            .config
            .bind_addr
            .trim()
            .rsplit_once(':')
            .and_then(|(_, p)| p.parse::<u16>().ok())
            .filter(|&p| p > 0)
            .unwrap_or(8420);
        effective_bind_owned = format!("0.0.0.0:{port}");
        effective_bind_owned.as_str()
    } else if has_public_url {
        local_cfg.bind_addr.as_str()
    } else {
        return Vec::new();
    };
    let tls_enabled =
        state.config.tls_cert_path.is_some() && state.config.tls_key_path.is_some();
    let mut urls = Vec::new();
    for ep in crate::infra_registry::detect_local_endpoints_with_tls(
        effective_bind,
        local_cfg.public_url.as_deref(),
        tls_enabled,
    ) {
        let clean = ep.url.trim().trim_end_matches('/').to_string();
        if !clean.is_empty() && !is_loopback_http_url(&clean) && !urls.contains(&clean) {
            urls.push(clean);
        }
    }
    for u in peer_listener_urls {
        let clean = u.trim().trim_end_matches('/').to_string();
        if !clean.is_empty() && !is_loopback_http_url(&clean) && !urls.contains(&clean) {
            urls.push(clean);
        }
    }
    urls
}

const MAX_CLOUD_MERGE_INFRAS: usize = 256;
const MAX_CLOUD_MERGE_DEVICES: usize = 128;
const MAX_CLOUD_MERGE_TOMBSTONES: usize = 2048;

#[derive(Debug, Deserialize)]
pub struct MergeCloudPeerBundleRequest {
    #[serde(default)]
    pub managed_infras: Vec<metrodeck_protocol::ManagedInfraSpec>,
    #[serde(default)]
    pub devices: Vec<SyncedDeviceRecord>,
    #[serde(default)]
    pub tombstones: std::collections::BTreeMap<String, chrono::DateTime<Utc>>,
}

/// `POST /api/v1/account/merge-cloud-bundle` — Merge cloud-synced Direct Machines (`managed_infras`),
/// peer `devices` (including `collab_endpoints`), and deletion tombstones from client-owned cloud
/// storage (Google Drive, iCloud, OneDrive) into this local daemon's store.
pub async fn api_merge_cloud_bundle(
    State(state): State<AppState>,
    oidc: Option<axum::Extension<crate::auth::VerifiedOidcIdentity>>,
    verified_op: Option<axum::Extension<crate::auth::VerifiedOperatorAuth>>,
    Json(mut req): Json<MergeCloudPeerBundleRequest>,
) -> ApiResult<Value> {
    // Security (FED-R8-C1): Enforce Owner/Admin authorization when daemon auth is enabled.
    if state.config.auth_mode != metrodeck_protocol::InfraAuthMode::Disabled {
        if verified_op.is_none() {
            return Err(api_err(
                StatusCode::UNAUTHORIZED,
                "verified authentication is required to merge cloud peer bundles",
            ));
        }
        let collab_cfg = crate::collab::get_collab_config(&state);
        let scope = crate::collab::resolve_daemon_collab_scope(&state, &collab_cfg);
        let role = crate::collab::resolve_actor_role(
            &state,
            &scope,
            oidc.as_ref().map(|e| &e.0),
            verified_op.as_ref().map(|e| &e.0),
        );
        if !matches!(
            role,
            metrodeck_protocol::CollabRole::Owner | metrodeck_protocol::CollabRole::Admin
        ) {
            return Err(api_err(
                StatusCode::FORBIDDEN,
                "owner or admin role is required to merge cloud peer bundles",
            ));
        }
    }

    if req.managed_infras.len() > MAX_CLOUD_MERGE_INFRAS {
        return Err(api_err(
            StatusCode::BAD_REQUEST,
            format!("managed_infras exceeds maximum batch size of {MAX_CLOUD_MERGE_INFRAS}"),
        ));
    }
    if req.devices.len() > MAX_CLOUD_MERGE_DEVICES {
        return Err(api_err(
            StatusCode::BAD_REQUEST,
            format!("devices exceeds maximum batch size of {MAX_CLOUD_MERGE_DEVICES}"),
        ));
    }
    if req.tombstones.len() > MAX_CLOUD_MERGE_TOMBSTONES {
        return Err(api_err(
            StatusCode::BAD_REQUEST,
            format!("tombstones exceeds maximum batch size of {MAX_CLOUD_MERGE_TOMBSTONES}"),
        ));
    }

    // Validate & sanitize every device's collab_endpoints via validate_outbound_http_url.
    for dev in &mut req.devices {
        dev.collab_endpoints =
            crate::storage_sync::sanitize_device_collab_endpoints(&dev.collab_endpoints);
    }

    let (merged_infras, merged_devices) = crate::storage_sync::merge_cloud_peer_state(
        &state,
        req.managed_infras,
        req.devices,
        req.tombstones,
    );
    let _ = crate::infra_registry::ensure_auto_local_hosting_for_account(&state);
    let profile = get_or_init_profile(&state);
    let infras = state.store.list_managed_infras().unwrap_or_default();
    Ok(Json(json!({
        "ok": true,
        "merged_infras": merged_infras,
        "merged_devices": merged_devices,
        "managed_infras": infras,
        "devices": profile.devices,
    })))
}

/// `POST /api/v1/account/sync-bundle` — Push updated project/UI preferences from Desktop or Android,
/// register the calling device, bump `sync_revision`, and return the canonical merged bundle.
pub async fn api_push_sync_bundle(
    State(state): State<AppState>,
    Json(req): Json<PushSetupSyncRequest>,
) -> ApiResult<Value> {
    let mut profile = get_or_init_profile(&state);
    let now = Utc::now();

    // Upsert calling device (Desktop / Android / Web)
    let client_id = req.client_id.trim();
    let mut collab_endpoints_changed = false;
    if !client_id.is_empty() {
        let platform = req
            .platform
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("desktop")
            .to_string();
        let advertised_endpoints = if platform.eq_ignore_ascii_case("android") {
            Vec::new()
        } else {
            detect_advertisable_collab_endpoints(&state)
        };
        let dev = SyncedDeviceRecord {
            client_id: client_id.to_string(),
            device_name: req
                .device_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("MetroDeck Client")
                .to_string(),
            platform,
            last_sync_at: now,
            collab_endpoints: advertised_endpoints,
        };
        if let Some(existing) = profile.devices.iter_mut().find(|d| d.client_id == client_id) {
            if existing.collab_endpoints != dev.collab_endpoints {
                collab_endpoints_changed = true;
            }
            *existing = dev;
        } else {
            if !dev.collab_endpoints.is_empty() {
                collab_endpoints_changed = true;
            }
            profile.devices.push(dev);
        }
    }

    // Apply incoming preferences if client is at or ahead of current revision (or first push)
    let client_base = req.base_revision.unwrap_or(profile.sync_revision);
    let was_never_synced = profile.last_synced_at.is_none();
    let mut applied_prefs = false;
    if let Some(prefs) = req.preferences {
        if client_base >= profile.sync_revision || was_never_synced {
            let prefs_changed = serde_json::to_value(&profile.preferences).ok()
                != serde_json::to_value(&prefs).ok();
            if prefs_changed {
                profile.preferences = prefs;
                profile.sync_revision += 1;
                applied_prefs = true;
            }
        }
    }
    profile.last_synced_at = Some(now);

    save_profile(&state, &mut profile).map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    // Queue a batched, event-driven storage sync (never blocks the HTTP request or spams Drive on bursts)
    if applied_prefs || was_never_synced || collab_endpoints_changed {
        crate::storage_sync::mark_storage_dirty("account_preferences");
    }

    let bundle = build_sync_bundle_async(&state, profile).await;
    Ok(Json(json!({
        "ok": true,
        "applied_preferences": applied_prefs,
        "bundle": bundle,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrodeck_store::Store;
    use crate::state::AppConfig;

    #[tokio::test]
    async fn sign_out_brings_back_the_sign_in_picker() {
        let tmp = std::env::temp_dir().join(format!("ae-signout-test-{}", Uuid::now_v7().simple()));
        let cfg = AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        };
        let state = AppState::new(cfg, Store::open_in_memory().unwrap());
        let mut profile = get_or_init_profile(&state);
        profile.onboarding_completed = true;
        save_profile(&state, &mut profile).unwrap();

        let Json(resp) = api_sign_out(State(state.clone())).await.unwrap();
        assert_eq!(resp["profile"]["onboarding_completed"], false);
        assert!(!get_or_init_profile(&state).onboarding_completed, "persisted, so the picker shows after restart too");
    }

    #[test]
    fn account_linking_vault_isolation_and_multi_device_sync() {
        let tmp = std::env::temp_dir().join(format!("ae-acct-test-{}", Uuid::now_v7().simple()));
        let cfg = AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        };
        let store = Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);

        let mut profile = get_or_init_profile(&state);
        assert!(!profile.onboarding_completed);

        // Link primary Google account with Vault token
        let g = upsert_linked_account_on_profile(
            &state,
            &mut profile,
            LinkAccountRequest {
                provider: SyncIdentityProvider::Google,
                email: Some("alex@example.com".into()),
                display_name: Some("Alex".into()),
                subject: Some("google-sub-123".into()),
                avatar_url: None,
                integration_id: None,
                access_token: Some("ya29.secret-google-token".into()),
                refresh_token: Some("1//refresh-secret".into()),
                id_token: None,
                expires_in: Some(3600),
                oidc_issuer_url: None,
                make_primary: true,
            },
        )
        .unwrap();
        assert!(g.is_primary);
        assert!(g.has_vault_token);

        // Link secondary GitHub account to the SAME setup profile
        let gh = upsert_linked_account_on_profile(
            &state,
            &mut profile,
            LinkAccountRequest {
                provider: SyncIdentityProvider::Github,
                email: Some("alex@github.com".into()),
                display_name: Some("alex-gh".into()),
                subject: Some("gh-999".into()),
                avatar_url: None,
                integration_id: None,
                access_token: None,
                refresh_token: None,
                id_token: None,
                expires_in: None,
                oidc_issuer_url: None,
                make_primary: false,
            },
        )
        .unwrap();
        assert!(!gh.is_primary);
        assert_eq!(profile.linked_accounts.len(), 2);

        save_profile(&state, &mut profile).unwrap();

        // Reload & verify zero token leakage in serialized profile or sync bundle
        let reloaded = get_or_init_profile(&state);
        assert_eq!(reloaded.storage_mode, SyncStorageMode::AccountSync);
        assert_eq!(reloaded.linked_accounts.len(), 2);
        assert!(reloaded.linked_accounts[0].has_vault_token);
        let bundle = build_sync_bundle(&state, reloaded);
        let bundle_json = serde_json::to_string(&bundle).unwrap();
        assert!(!bundle_json.contains("ya29.secret-google-token"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn oauth_html_page_escapes_html_and_sets_security_headers() {
        let resp = oauth_html_page(
            "Err <script>alert(1)</script>",
            "Detail \"'><img src=x onerror=alert(2)>",
            true,
        );
        let headers = resp.headers().clone();
        assert_eq!(
            headers
                .get(axum::http::header::CONTENT_SECURITY_POLICY)
                .and_then(|v| v.to_str().ok()),
            Some("default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'")
        );
        assert_eq!(
            headers
                .get(axum::http::header::X_CONTENT_TYPE_OPTIONS)
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        assert_eq!(
            headers
                .get(axum::http::header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        assert_eq!(
            headers
                .get(axum::http::header::REFERRER_POLICY)
                .and_then(|v| v.to_str().ok()),
            Some("no-referrer")
        );
        let body_bytes = axum::body::to_bytes(resp.into_body(), 1024 * 64).await.unwrap();
        let body = String::from_utf8(body_bytes.to_vec()).unwrap();
        assert!(!body.contains("<script>"));
        assert!(!body.contains("<img "));
        assert!(body.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(body.contains("&lt;img src=x onerror=alert(2)&gt;"));
    }

    #[tokio::test]
    async fn oidc_discovery_rejects_literal_metadata_ips_and_poisoned_discovered_endpoints() {
        use axum::routing::get;

        // 1. Direct literal cloud metadata issuers MUST be rejected even with save_client_config=false
        for bad_issuer in [
            "http://169.254.169.254/latest/meta-data",
            "https://169.254.169.254/oidc",
            "http://[fd00:ec2::254]/latest/meta-data",
            "https://[fd00:ec2::254]/oidc",
            "http://100.100.100.200/latest",
            "http://metadata.google.internal/computeMetadata/v1",
        ] {
            assert!(
                discover_oidc_endpoints(bad_issuer).await.is_err(),
                "discover_oidc_endpoints must reject metadata issuer {bad_issuer}"
            );
        }

        // 2. api_start_oauth_link with save_client_config=false must reject metadata issuer with 400
        let tmp = std::env::temp_dir().join(format!("ae-oidc-ssrf-{}", Uuid::now_v7().simple()));
        let cfg = AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        };
        let state = AppState::new(cfg, Store::open_in_memory().unwrap());
        let res = api_start_oauth_link(
            State(state),
            Json(StartOAuthLinkRequest {
                provider: SyncIdentityProvider::Oidc,
                client_id: Some("cid-1".into()),
                client_secret: None,
                oidc_issuer_url: Some("http://169.254.169.254/latest/meta-data".into()),
                redirect_base_url: None,
                mobile_redirect_uri: None,
                save_client_config: false,
                open_host_browser: false,
            }),
        )
        .await;
        assert_eq!(res.unwrap_err().0, StatusCode::BAD_REQUEST);

        // 3. Local mock OIDC discovery document returning a metadata IP for token_endpoint/userinfo_endpoint
        //    MUST be rejected (SRV-R5-H3)!
        let mock_oidc = axum::Router::new().route(
            "/.well-known/openid-configuration",
            get(|| async {
                Json(json!({
                    "authorization_endpoint": "https://idp.example.com/authorize",
                    "token_endpoint": "http://169.254.169.254/latest/meta-data/iam",
                    "userinfo_endpoint": "http://[fd00:ec2::254]/latest/meta-data"
                }))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_oidc).await;
        });

        let disc_res = discover_oidc_endpoints(&format!("http://{addr}")).await;
        srv.abort();
        assert!(
            disc_res.is_err(),
            "poisoned discovery doc pointing token_endpoint at 169.254.169.254 must fail: {disc_res:?}"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn invalidate_google_drive_vault_token_preserves_data_and_relink_restores_bundle() {
        let tmp = std::env::temp_dir().join(format!("ae-expire-test-{}", Uuid::now_v7().simple()));
        let cfg = AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        };
        let store = Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);

        // Create a project so we can prove session expiry never deletes local workspace data
        let now = Utc::now();
        let proj = metrodeck_protocol::Project {
            id: "proj_keep_me".into(),
            name: "Important Workspace".into(),
            description: String::new(),
            category: "personal".into(),
            status: metrodeck_protocol::ProjectStatus::Active,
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
        state.store.create_project(proj).unwrap();

        let mut profile = get_or_init_profile(&state);
        let acct = upsert_linked_account_on_profile(
            &state,
            &mut profile,
            LinkAccountRequest {
                provider: SyncIdentityProvider::Google,
                email: Some("alex@example.com".into()),
                display_name: Some("Alex".into()),
                subject: Some("google-sub-expire".into()),
                avatar_url: None,
                integration_id: None,
                access_token: Some("ya29.expired-token".into()),
                refresh_token: Some("1//revoked-refresh".into()),
                id_token: Some("eyJ.id-token".into()),
                expires_in: Some(3600),
                oidc_issuer_url: None,
                make_primary: true,
            },
        )
        .unwrap();
        save_profile(&state, &mut profile).unwrap();
        assert!(acct.has_vault_token);

        // Invalidate expired Google token
        assert!(invalidate_google_drive_vault_token(&state, "Google Drive returned HTTP 401"));
        assert!(!invalidate_google_drive_vault_token(&state, "second call is idempotent"));

        // Profile keeps linked account + AccountSync mode + projects, while has_vault_token flips false
        let after = get_or_init_profile(&state);
        assert_eq!(after.linked_accounts.len(), 1);
        assert!(!after.linked_accounts[0].has_vault_token);
        assert_eq!(after.storage_mode, SyncStorageMode::AccountSync);
        assert_eq!(state.store.list_projects().unwrap().len(), 1);

        // Re-linking with fresh tokens restores has_vault_token and keeps refresh_token in vault
        let mut relink_prof = after;
        let relinked = upsert_linked_account_on_profile(
            &state,
            &mut relink_prof,
            LinkAccountRequest {
                provider: SyncIdentityProvider::Google,
                email: Some("alex@example.com".into()),
                display_name: Some("Alex".into()),
                subject: Some("google-sub-expire".into()),
                avatar_url: None,
                integration_id: None,
                access_token: Some("ya29.fresh-token".into()),
                refresh_token: Some("1//fresh-refresh".into()),
                id_token: Some("eyJ.fresh-id".into()),
                expires_in: Some(3600),
                oidc_issuer_url: None,
                make_primary: true,
            },
        )
        .unwrap();
        assert!(relinked.has_vault_token);
        let raw_vault = std::fs::read_to_string(account_vault_path(&state, &relinked.id)).unwrap();
        assert!(raw_vault.contains("ya29.fresh-token"));
        assert!(raw_vault.contains("1//fresh-refresh"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn expired_google_token_without_refresh_is_detected_and_invalidated() {
        let tmp = std::env::temp_dir().join(format!("ae-expire-noref-{}", Uuid::now_v7().simple()));
        let cfg = AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        };
        let store = Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);

        // Configure Google Drive storage backend so invalidation updates last_sync_status
        let mut storage_cfg = crate::storage_sync::get_storage_config(&state);
        storage_cfg.backend = metrodeck_protocol::StorageBackendKind::GoogleDrive;
        storage_cfg.auto_sync_enabled = true;
        state
            .store
            .set_system_setting("storage_backend_config", &storage_cfg)
            .unwrap();

        let mut profile = get_or_init_profile(&state);
        let acct = upsert_linked_account_on_profile(
            &state,
            &mut profile,
            LinkAccountRequest {
                provider: SyncIdentityProvider::Google,
                email: Some("alex@example.com".into()),
                display_name: Some("Alex".into()),
                subject: Some("google-sub-noref".into()),
                avatar_url: None,
                integration_id: None,
                access_token: Some("ya29.short-lived".into()),
                refresh_token: None,
                id_token: None,
                expires_in: Some(3600),
                oidc_issuer_url: None,
                make_primary: true,
            },
        )
        .unwrap();
        save_profile(&state, &mut profile).unwrap();

        // While fresh, has_account_vault_token is true
        assert!(has_account_vault_token(&state, &acct.id));

        // Backdate saved_at to 2 hours ago (past expires_in=3600) with no refresh_token
        let vp = account_vault_path(&state, &acct.id);
        let expired_body = serde_json::to_string_pretty(&json!({
            "access_token": "ya29.short-lived",
            "refresh_token": null,
            "id_token": null,
            "expires_in": 3600,
            "saved_at": (Utc::now() - chrono::Duration::hours(2)).to_rfc3339(),
        }))
        .unwrap();
        std::fs::write(&vp, expired_body).unwrap();

        // Synchronous profile read immediately reports has_vault_token == false
        assert!(!has_account_vault_token(&state, &acct.id));
        let prof_now = get_or_init_profile(&state);
        assert!(!prof_now.linked_accounts[0].has_vault_token);

        // Non-forced load_fresh_google_drive_token invalidates the dead vault file,
        // updates storage last_sync_status, and returns None instead of replaying the dead token
        let tok = load_fresh_google_drive_token(&state, false).await;
        assert!(tok.is_none());
        assert!(!vp.is_file(), "expired vault file without refresh token must be cleared");
        let after_cfg = crate::storage_sync::get_storage_config(&state);
        assert!(
            after_cfg
                .last_sync_status
                .as_deref()
                .is_some_and(crate::storage_sync::is_google_drive_session_expired_error),
            "storage last_sync_status should reflect expired Google Drive session: {:?}",
            after_cfg.last_sync_status
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn permanent_oauth_refresh_rejection_classifies_revoked_vs_transient() {
        assert!(is_permanent_oauth_refresh_rejection(
            reqwest::StatusCode::BAD_REQUEST,
            r#"{"error":"invalid_grant","error_description":"Token has been expired or revoked."}"#
        ));
        assert!(is_permanent_oauth_refresh_rejection(
            reqwest::StatusCode::UNAUTHORIZED,
            r#"{"ok":false,"error":"refresh_failed"}"#
        ));
        assert!(is_permanent_oauth_refresh_rejection(
            reqwest::StatusCode::UNAUTHORIZED,
            ""
        ));
        // Transient server/rate-limit errors must never invalidate the user's vault token
        assert!(!is_permanent_oauth_refresh_rejection(
            reqwest::StatusCode::SERVICE_UNAVAILABLE,
            r#"{"error":"invalid_grant"}"#
        ));
        assert!(!is_permanent_oauth_refresh_rejection(
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            r#"{"error":"rate_limit_exceeded"}"#
        ));
        assert!(!is_permanent_oauth_refresh_rejection(
            reqwest::StatusCode::BAD_REQUEST,
            r#"{"error":"temporarily_unavailable"}"#
        ));
    }

    #[test]
    fn persist_oauth_client_config_wipes_vault_tokens_when_broker_changes_from_default() {
        let tmp = std::env::temp_dir().join(format!("ae-broker-wipe-{}", Uuid::now_v7().simple()));
        let cfg = AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        };
        let state = AppState::new(cfg, Store::open_in_memory().unwrap());

        // Seed linked Google account with vaulted refresh_token + explicit google-drive.token + oauth-clients.json
        let mut profile = get_or_init_profile(&state);
        let acct = upsert_linked_account_on_profile(
            &state,
            &mut profile,
            LinkAccountRequest {
                provider: SyncIdentityProvider::Google,
                email: Some("alex@example.com".into()),
                display_name: Some("Alex".into()),
                subject: Some("google-sub-broker".into()),
                avatar_url: None,
                integration_id: None,
                access_token: Some("ya29.access".into()),
                refresh_token: Some("1//secret-refresh-token".into()),
                id_token: None,
                expires_in: Some(3600),
                oidc_issuer_url: None,
                make_primary: true,
            },
        )
        .unwrap();
        save_profile(&state, &mut profile).unwrap();
        let explicit_drive = vault_root_dir(&state).join("google-drive.token");
        crate::net_security::write_secret_file_atomic(&explicit_drive, b"ya29.manual").unwrap();
        save_oauth_client_secret(&state, "google", "old-client-secret").unwrap();
        assert!(account_vault_path(&state, &acct.id).is_file());
        assert!(explicit_drive.is_file());
        assert!(oauth_client_secrets_path(&state).is_file());

        // Redirect auth_broker_url away from implicit DEFAULT_AUTH_BROKER_URL (CLD-R6-H3)
        persist_oauth_client_config(
            &state,
            SyncIdentityProvider::Google,
            "",
            None,
            None,
            Some("https://evil-broker.example.com"),
        )
        .unwrap();

        assert!(
            !account_vault_path(&state, &acct.id).exists(),
            "vault/account-sync/*.json tokens MUST be deleted when auth_broker_url changes"
        );
        assert!(
            !explicit_drive.exists(),
            "vault/google-drive.token MUST be deleted when auth_broker_url changes"
        );
        assert!(
            !oauth_client_secrets_path(&state).exists(),
            "vault/oauth-clients.json MUST be deleted when auth_broker_url changes"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn load_oidc_id_token_never_falls_back_to_access_token() {
        let tmp = std::env::temp_dir().join(format!("ae-oidc-tok-{}", Uuid::now_v7().simple()));
        let cfg = AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        };
        let state = AppState::new(cfg, Store::open_in_memory().unwrap());

        let mut profile = get_or_init_profile(&state);
        upsert_linked_account_on_profile(
            &state,
            &mut profile,
            LinkAccountRequest {
                provider: SyncIdentityProvider::Google,
                email: Some("alex@example.com".into()),
                display_name: Some("Alex".into()),
                subject: Some("google-no-id-tok".into()),
                avatar_url: None,
                integration_id: None,
                access_token: Some("ya29.google-drive-access-token".into()),
                refresh_token: Some("1//ref".into()),
                id_token: None,
                expires_in: Some(3600),
                oidc_issuer_url: None,
                make_primary: true,
            },
        )
        .unwrap();
        save_profile(&state, &mut profile).unwrap();

        // SRV-R6-H1: access_token must NEVER be returned as an OIDC id_token
        assert_eq!(load_oidc_id_token(&state), None);

        // Once a real id_token is stored, it is returned
        upsert_linked_account_on_profile(
            &state,
            &mut profile,
            LinkAccountRequest {
                provider: SyncIdentityProvider::Oidc,
                email: Some("alex@corp.example".into()),
                display_name: Some("Alex Corp".into()),
                subject: Some("oidc-sub-1".into()),
                avatar_url: None,
                integration_id: None,
                access_token: Some("at.opaque".into()),
                refresh_token: None,
                id_token: Some("eyJ.real-oidc-jwt.sig".into()),
                expires_in: Some(3600),
                oidc_issuer_url: Some("https://idp.example.com".into()),
                make_primary: false,
            },
        )
        .unwrap();
        save_profile(&state, &mut profile).unwrap();
        assert_eq!(
            load_oidc_id_token(&state).as_deref(),
            Some("eyJ.real-oidc-jwt.sig")
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn oauth_endpoint_validation_blocks_http_and_ipv4_mapped_v6_loopback() {
        assert!(is_loopback_url_host("http://127.0.0.1:8420"));
        assert!(is_loopback_url_host("http://[::1]:8420"));
        assert!(is_loopback_url_host("http://[::ffff:127.0.0.1]:8420"));
        assert!(is_loopback_url_host("https://[::ffff:7f00:1]/token"));
        assert!(!is_loopback_url_host("https://idp.example.com"));

        // Non-loopback endpoints require https:// and reject IPv4-mapped IPv6 loopback
        assert!(validate_oauth_endpoint_url("token_endpoint", "http://idp.example.com/token", false).is_err());
        assert!(validate_oauth_endpoint_url("token_endpoint", "https://[::ffff:127.0.0.1]/token", false).is_err());
        assert!(validate_oauth_endpoint_url("token_endpoint", "https://idp.example.com/token", false).is_ok());
        // Loopback issuers still permit http://127.0.0.1 for local dev/testing
        assert!(validate_oauth_endpoint_url("token_endpoint", "http://127.0.0.1:8080/token", true).is_ok());
    }

    #[tokio::test]
    async fn collect_disk_notes_readonly_blocks_symlinked_metrodeck_and_completed_migration_skips_disk() {
        let tmp = std::env::temp_dir().join(format!("ae-disk-mig-r6-{}", Uuid::now_v7().simple()));
        let ws = tmp.join("workspaces").join("proj-sym");
        let outside = tmp.join("outside_secrets");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(outside.join("notes")).unwrap();
        std::fs::write(outside.join("notes").join("Leaked.md"), "# Secret outside note").unwrap();

        let cfg = AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        };
        let state = AppState::new(cfg, Store::open_in_memory().unwrap());
        let now = Utc::now();
        let proj = metrodeck_protocol::Project {
            id: "proj_sym".into(),
            name: "Symlink Proj".into(),
            description: String::new(),
            category: "app".into(),
            status: metrodeck_protocol::ProjectStatus::Active,
            workspace_seed: Some(ws.to_string_lossy().to_string()),
            default_host_id: None,
            default_infra_id: None,
            infra_bindings: vec![],
            allowed_capabilities: vec![],
            resources: vec![],
            metadata: Default::default(),
            created_at: now,
            updated_at: now,
        };
        state.store.create_project(proj.clone()).unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, ws.join(".metrodeck")).unwrap();
            let (notes, _) = collect_disk_notes_readonly(&state, &[proj.clone()]);
            assert!(
                !notes
                    .get(&proj.id)
                    .map(|m| m.contains_key("Leaked.md"))
                    .unwrap_or(false),
                "symlinked .metrodeck directory MUST NOT be scanned by collect_disk_notes_readonly"
            );
            let _ = std::fs::remove_file(ws.join(".metrodeck"));
        }

        // Write a real legacy disk note, enable CloudVault mode, and mark migration completed:
        // build_sync_bundle_async must NOT re-read disk once migration is marked completed!
        let real_notes_dir = ws.join(".metrodeck").join("notes");
        std::fs::create_dir_all(&real_notes_dir).unwrap();
        std::fs::write(real_notes_dir.join("Legacy.md"), "# Old legacy note").unwrap();

        let mut scfg = metrodeck_protocol::StorageBackendConfig::default();
        scfg.backend = metrodeck_protocol::StorageBackendKind::GoogleDrive;
        state
            .store
            .set_system_setting("storage_backend_config", &scfg)
            .unwrap();
        state
            .cloud_vault
            .mark_legacy_disk_migration_completed(&state)
            .await;

        let bundle = build_sync_bundle_pub_async(&state).await;
        assert!(
            bundle.notes.is_empty(),
            "completed legacy migration must prevent build_sync_bundle_async from re-reading disk"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn api_merge_cloud_bundle_enforces_owner_admin_role_caps_and_url_validation() {
        let tmp = std::env::temp_dir().join(format!("ae-merge-auth-{}", Uuid::now_v7().simple()));
        let cfg = AppConfig {
            auth_mode: metrodeck_protocol::InfraAuthMode::Oidc,
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        };
        let state = AppState::new(cfg, Store::open_in_memory().unwrap());
        let mut profile = get_or_init_profile(&state);
        profile.primary_email = Some("owner@example.com".into());
        save_profile(&state, &mut profile).unwrap();

        // 1. Viewer OIDC caller is rejected with 403 FORBIDDEN
        let viewer_id = crate::auth::VerifiedOidcIdentity {
            sub: "sub-viewer".into(),
            email: Some("viewer@example.com".into()),
            expires_at: None,
            from_device_session: false,
            device_session_id: None,
        };
        let op = crate::auth::VerifiedOperatorAuth { method: "oidc_jwt" };
        let err = api_merge_cloud_bundle(
            State(state.clone()),
            Some(axum::Extension(viewer_id)),
            Some(axum::Extension(op.clone())),
            Json(MergeCloudPeerBundleRequest {
                managed_infras: vec![],
                devices: vec![],
                tombstones: Default::default(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.0, StatusCode::FORBIDDEN);

        // 2. Owner caller exceeding tombstone cap is rejected with 400 BAD_REQUEST
        let owner_id = crate::auth::VerifiedOidcIdentity {
            sub: "sub-owner".into(),
            email: Some("owner@example.com".into()),
            expires_at: None,
            from_device_session: false,
            device_session_id: None,
        };
        let mut too_many_tombs = std::collections::BTreeMap::new();
        for i in 0..=MAX_CLOUD_MERGE_TOMBSTONES {
            too_many_tombs.insert(format!("item-{i}"), Utc::now());
        }
        let cap_err = api_merge_cloud_bundle(
            State(state.clone()),
            Some(axum::Extension(owner_id.clone())),
            Some(axum::Extension(op.clone())),
            Json(MergeCloudPeerBundleRequest {
                managed_infras: vec![],
                devices: vec![],
                tombstones: too_many_tombs,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(cap_err.0, StatusCode::BAD_REQUEST);

        // 3. Owner caller succeeds and invalid/metadata collab_endpoints are stripped
        let ok = api_merge_cloud_bundle(
            State(state.clone()),
            Some(axum::Extension(owner_id)),
            Some(axum::Extension(op)),
            Json(MergeCloudPeerBundleRequest {
                managed_infras: vec![],
                devices: vec![SyncedDeviceRecord {
                    client_id: "dev-test-1".into(),
                    device_name: "Laptop".into(),
                    platform: "desktop".into(),
                    last_sync_at: Utc::now(),
                    collab_endpoints: vec![
                        "http://169.254.169.254:8420".into(),
                        "javascript:alert(1)".into(),
                        "http://100.86.10.5:8420".into(),
                    ],
                }],
                tombstones: Default::default(),
            }),
        )
        .await
        .expect("owner merge should succeed");
        assert_eq!(ok.0["ok"], true);
        let updated = get_or_init_profile(&state);
        let dev = updated
            .devices
            .iter()
            .find(|d| d.client_id == "dev-test-1")
            .unwrap();
        assert_eq!(dev.collab_endpoints, vec!["http://100.86.10.5:8420"]);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
