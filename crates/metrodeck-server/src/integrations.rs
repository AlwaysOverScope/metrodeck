//! Isolated AI Provider Integration & Interactive Login Manager.
//!
//! Enforces strict credential isolation:
//! - NEVER reads or inherits the host OS user's personal `~/.claude`, `~/.gemini`, `~/.codex`,
//!   or ambient shell variables (`ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, `OPENAI_API_KEY`).
//! - Runs every interactive login command (`claude auth login`, `codex login --device-auth`, `agy`)
//!   inside a real PTY with a scrubbed environment rooted at `<credentials_dir>/<integration_id>/`.
//! - Captures the exact unbroken OAuth browser URL via an isolated `BROWSER` / `xdg-open` shim
//!   AND opens the user's host browser automatically when a desktop/WSL session is present.
//! - Generates a `SessionCredentialBundle` (read-only sandbox mounts + env vars) so `agy`,
//!   `claude`, and `codex` sessions spawned in `lock-ai` or locally use ONLY these credentials.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use metrodeck_protocol::{
    AgentRuntime, AiProviderKind, IntegrationAuthMethod, IntegrationStatus, LoginFlowStatus,
    ProviderIntegration, ProviderLoginSession, SetProviderCredentialsRequest,
    StartProviderLoginRequest, UpsertProviderIntegrationRequest,
};
use metrodeck_store::Store;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use chrono::Utc;
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use tokio::sync::mpsc;
use uuid::Uuid;

/// How long external-vault-backed integration secrets (`bws://`, `bw://`, `op://`, etc.)
/// stay cached in daemon RAM before being lazily re-fetched from the user's secret manager.
const EXTERNAL_SECRET_CACHE_TTL: Duration = Duration::from_secs(300);

/// Read-only host -> sandbox mount passed to `lock-ai` `CreateSandboxRequest`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SandboxReadOnlyMount {
    pub source: String,
    pub target: String,
}

/// Isolated credential injection bundle wired into a `lock-ai` sandbox & agent session.
#[derive(Debug, Clone, Default)]
pub struct SessionCredentialBundle {
    pub integration_id: String,
    pub provider: String,
    pub read_only_mounts: Vec<SandboxReadOnlyMount>,
    pub env: BTreeMap<String, String>,
}

/// Isolated Git / Forge (GitHub & GitLab) credential injection bundle.
///
/// Wires `GH_TOKEN`/`GITHUB_TOKEN`/`GH_CONFIG_DIR`, `GITLAB_TOKEN`/`GITLAB_HOST`/`GLAB_CONFIG_DIR`,
/// and a strictly isolated `GIT_CONFIG_COUNT` + `credential.helper` script so agents and host-side
/// git operations can `clone`, `fetch`, `pull`, and `push` without touching host `~/.git-credentials`
/// or embedding raw tokens in `.git/config`.
#[derive(Debug, Clone, Default)]
pub struct GitCredentialBundle {
    pub integration_ids: Vec<String>,
    pub read_only_mounts: Vec<SandboxReadOnlyMount>,
    pub env: BTreeMap<String, String>,
    pub primary_author_name: Option<String>,
    pub primary_author_email: Option<String>,
    pub helper_host_path: Option<PathBuf>,
}

/// On-disk vault file stored strictly inside `<profile_dir>/vault.json` (chmod 0600 on Unix).
/// Never serialized into SQLite, events, or HTTP responses.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredVaultSecret {
    secret: String,
    #[serde(default)]
    updated_at: Option<String>,
}

struct ActiveLoginHandle {
    state: ProviderLoginSession,
    stdin_tx: Option<mpsc::UnboundedSender<String>>,
    cancel_tx: Option<tokio::sync::oneshot::Sender<()>>,
}

/// Manages isolated provider credential profiles and live interactive login flows.
#[derive(Clone)]
pub struct IntegrationManager {
    store: Store,
    credentials_dir: PathBuf,
    daemon_url: String,
    active_logins: Arc<Mutex<HashMap<String, ActiveLoginHandle>>>,
    /// RAM-only TTL cache for external-vault-backed integration secrets (`bws://`, `bw://`, `op://`).
    /// Never written to disk — ensures zero plaintext at rest for vault-referenced credentials.
    memory_secrets: Arc<Mutex<HashMap<String, (Instant, String)>>>,
    /// Persistent per-daemon HMAC signing key authenticating `POST /api/v1/internal/git-credential`
    /// calls from `git-credential-ae` (persisted `0600` in `credentials_dir/.git_broker_key` so
    /// surviving detached tmux/ACP agent sessions keep valid Git broker tokens across daemon restarts).
    git_broker_token: String,
}

fn load_or_create_git_broker_token(abs_credentials_dir: &Path) -> String {
    let key_path = abs_credentials_dir.join(".git_broker_key");
    if let Ok(meta) = std::fs::symlink_metadata(&key_path) {
        if meta.file_type().is_file() {
            if let Ok(raw) = std::fs::read_to_string(&key_path) {
                let trimmed = raw.trim();
                if trimmed.len() >= 32
                    && trimmed.len() <= 256
                    && trimmed
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
                {
                    return trimmed.to_string();
                }
            }
        }
    }

    let token = {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
        use ring::rand::{SecureRandom, SystemRandom};
        let mut bytes = [0u8; 32];
        if SystemRandom::new().fill(&mut bytes).is_ok() {
            URL_SAFE_NO_PAD.encode(bytes)
        } else {
            format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
        }
    };
    let _ = crate::net_security::write_secret_file_atomic(&key_path, token.as_bytes());
    token
}

/// macOS CLIs (Claude Code, gh) save logins in the user's login Keychain, which macOS finds via
/// `$HOME/Library/Keychains`. Under the isolated `HOME` it can't, and logins fail with "A default
/// keychain could not be found". Link only that folder back to the real one. Profiles stay
/// separate: Claude Code names its Keychain entry after `CLAUDE_CONFIG_DIR`, which stays isolated.
#[cfg(target_os = "macos")]
fn link_macos_keychains(isolated_home: &Path, host_home: &Path) {
    let real = host_home.join("Library").join("Keychains");
    if !real.is_dir() {
        return;
    }
    let lib = isolated_home.join("Library");
    let link = lib.join("Keychains");
    if std::fs::read_link(&link).is_ok_and(|t| t == real) {
        return;
    }
    if std::fs::symlink_metadata(&link).is_ok() {
        // Never replace a real directory; only repair a stale link.
        if std::fs::read_link(&link).is_err() {
            return;
        }
        let _ = std::fs::remove_file(&link);
    }
    let _ = std::fs::create_dir_all(&lib);
    let _ = std::os::unix::fs::symlink(&real, &link);
}

impl IntegrationManager {
    pub fn new(store: Store, credentials_dir: PathBuf) -> Self {
        let abs_dir = if credentials_dir.is_absolute() {
            credentials_dir
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(&credentials_dir))
                .unwrap_or(credentials_dir)
        };
        let _ = ensure_private_dir(&abs_dir);
        let broker_token = load_or_create_git_broker_token(&abs_dir);

        let mgr = Self {
            store,
            credentials_dir: abs_dir,
            daemon_url: "http://127.0.0.1:8420".into(),
            active_logins: Arc::new(Mutex::new(HashMap::new())),
            memory_secrets: Arc::new(Mutex::new(HashMap::new())),
            git_broker_token: broker_token,
        };
        mgr.seed_default_catalog_if_empty();
        mgr.reconcile_restored_vault_integrations();
        mgr
    }

    pub fn with_daemon_url(mut self, url: String) -> Self {
        let trimmed = url.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            self.daemon_url = trimmed.to_string();
        }
        self
    }

    pub fn git_broker_token(&self) -> &str {
        &self.git_broker_token
    }

    /// Mint an HMAC-SHA256 scoped Git credential broker token restricting an agent session
    /// to ONLY the specific `integration_ids` linked to its project/session.
    pub fn sign_scoped_git_broker_token(&self, allowed_integration_ids: &[String]) -> String {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
        let payload = serde_json::to_vec(&serde_json::json!({
            "ids": allowed_integration_ids,
        }))
        .unwrap_or_default();
        let payload_b64 = URL_SAFE_NO_PAD.encode(payload);
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, self.git_broker_token.as_bytes());
        let sig = ring::hmac::sign(&key, payload_b64.as_bytes());
        let sig_b64 = URL_SAFE_NO_PAD.encode(sig.as_ref());
        format!("v1.{payload_b64}.{sig_b64}")
    }

    /// Verify a Git credential broker token and check whether it authorizes `integration_id`.
    /// Returns `Ok(())` if authorized, `Err((StatusCode, String))` otherwise.
    pub fn verify_git_broker_token(
        &self,
        provided: &str,
        requested_integration_id: &str,
    ) -> Result<(), (StatusCode, String)> {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
        let trimmed = provided.trim();
        if trimmed.is_empty() {
            return Err((StatusCode::UNAUTHORIZED, "missing broker token".into()));
        }
        if let Some(rest) = trimmed.strip_prefix("v1.") {
            let Some((payload_b64, sig_b64)) = rest.split_once('.') else {
                return Err((StatusCode::UNAUTHORIZED, "invalid scoped broker token".into()));
            };
            let sig_bytes = URL_SAFE_NO_PAD
                .decode(sig_b64)
                .map_err(|_| (StatusCode::UNAUTHORIZED, "invalid broker signature".into()))?;
            let key =
                ring::hmac::Key::new(ring::hmac::HMAC_SHA256, self.git_broker_token.as_bytes());
            ring::hmac::verify(&key, payload_b64.as_bytes(), &sig_bytes)
                .map_err(|_| (StatusCode::UNAUTHORIZED, "invalid broker token".into()))?;
            let payload_bytes = URL_SAFE_NO_PAD
                .decode(payload_b64)
                .map_err(|_| (StatusCode::UNAUTHORIZED, "invalid broker payload".into()))?;
            let claims: serde_json::Value = serde_json::from_slice(&payload_bytes)
                .map_err(|_| (StatusCode::UNAUTHORIZED, "invalid broker claims".into()))?;
            let allowed = claims
                .get("ids")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str())
                        .any(|id| id == requested_integration_id)
                })
                .unwrap_or(false);
            if !allowed {
                return Err((
                    StatusCode::FORBIDDEN,
                    format!(
                        "broker token is not scoped to integration '{requested_integration_id}'"
                    ),
                ));
            }
            return Ok(());
        }
        if constant_time_eq(trimmed.as_bytes(), self.git_broker_token.as_bytes()) {
            return Ok(());
        }
        Err((StatusCode::UNAUTHORIZED, "invalid broker token".into()))
    }

    pub fn cache_memory_secret(&self, id: &str, secret: String) {
        if let Ok(mut guard) = self.memory_secrets.lock() {
            guard.insert(id.to_string(), (Instant::now(), secret));
        }
    }

    pub fn invalidate_memory_secret(&self, id: &str) {
        if let Ok(mut guard) = self.memory_secrets.lock() {
            guard.remove(id);
        }
    }

    fn get_cached_memory_secret(&self, id: &str, allow_stale: bool) -> Option<String> {
        let guard = self.memory_secrets.lock().ok()?;
        let (at, secret) = guard.get(id)?;
        if allow_stale || at.elapsed() < EXTERNAL_SECRET_CACHE_TTL {
            Some(secret.clone())
        } else {
            None
        }
    }

    fn read_secret_for_integration(
        &self,
        integration: &ProviderIntegration,
        profile_root: &Path,
    ) -> Option<String> {
        if integration.metadata.contains_key("external_secret_ref") {
            self.get_cached_memory_secret(&integration.id, true)
        } else {
            self.get_cached_memory_secret(&integration.id, true)
                .or_else(|| read_vault_secret(profile_root).map(|v| v.secret))
        }
    }

    /// Resolve an integration's secret asynchronously:
    /// - For external-vault-backed integrations (`bws://`, `bw://`, `op://`, etc.), checks the
    ///   RAM TTL cache first and otherwise fetches JIT from the external secret manager without
    ///   ever writing plaintext to disk.
    /// - For local host vault integrations, reads `<profile>/vault.json`.
    pub async fn resolve_secret_async(
        &self,
        state: Option<&crate::state::AppState>,
        id: &str,
        force_refresh: bool,
    ) -> Result<Option<String>, String> {
        let integration = self.get(id)?;
        if let Some(ext_ref) = integration.metadata.get("external_secret_ref").cloned() {
            if !force_refresh {
                if let Some(cached) = self.get_cached_memory_secret(id, false) {
                    return Ok(Some(cached));
                }
            }
            let fresh = crate::secrets::resolve_external_ref_for_state(state, &ext_ref).await?;
            self.cache_memory_secret(id, fresh.clone());
            return Ok(Some(fresh));
        }
        let profile_root = self.profile_dir(id);
        Ok(read_vault_secret(&profile_root).map(|v| v.secret))
    }

    /// Pre-warm RAM cache for any external-vault-backed integration matching `runtime` / `requested_id`
    /// before synchronous env assembly (`tmux`, local turn, sandbox launch).
    pub async fn warm_runtime_secret(
        &self,
        state: &crate::state::AppState,
        runtime: &AgentRuntime,
        requested_integration_id: Option<&str>,
    ) {
        let target = if let Some(id) = requested_integration_id.filter(|s| !s.trim().is_empty()) {
            self.get(id).ok()
        } else {
            self.store
                .resolve_default_integration_for_runtime(runtime)
                .ok()
                .flatten()
        };
        if let Some(intg) = target {
            if intg.auth_method == IntegrationAuthMethod::ApiKey
                && intg.metadata.contains_key("external_secret_ref")
            {
                let _ = self.resolve_secret_async(Some(state), &intg.id, false).await;
            }
        }
    }

    /// Pre-warm RAM cache for connected external-vault-backed GitHub/GitLab integrations.
    pub async fn warm_git_secrets(
        &self,
        state: &crate::state::AppState,
        preferred_integration_id: Option<&str>,
    ) {
        if let Some(pref) = preferred_integration_id.filter(|s| !s.trim().is_empty()) {
            if let Ok(intg) = self.get(pref) {
                if intg.metadata.contains_key("external_secret_ref") {
                    let _ = self.resolve_secret_async(Some(state), &intg.id, false).await;
                }
            }
        }
        if let Ok(list) = self.store.list_provider_integrations() {
            for intg in list {
                if intg.status == IntegrationStatus::Connected
                    && intg.provider.is_git_provider()
                    && intg.metadata.contains_key("external_secret_ref")
                {
                    let _ = self.resolve_secret_async(Some(state), &intg.id, false).await;
                }
            }
        }
    }

    pub fn credentials_dir(&self) -> &Path {
        &self.credentials_dir
    }

    fn seed_default_catalog_if_empty(&self) {
        let existing = match self.store.list_provider_integrations() {
            Ok(list) => list,
            Err(_) => return,
        };
        let now = Utc::now();
        let defaults = vec![
            ProviderIntegration {
                id: "int_anthropic".into(),
                name: "Claude Code".into(),
                provider: AiProviderKind::Anthropic,
                auth_method: IntegrationAuthMethod::CliOAuth,
                status: IntegrationStatus::Disconnected,
                is_default: true,
                account_label: None,
                credential_hint: None,
                cli_binary: Some("claude".into()),
                default_model: None,
                isolate_from_host_user: true,
                supported_runtimes: vec![AgentRuntime::Claude],
                last_verified_at: None,
                last_error: None,
                metadata: BTreeMap::from([("login_command".into(), "claude auth login".into())]),
                created_at: now,
                updated_at: now,
            },
            ProviderIntegration {
                id: "int_gemini".into(),
                name: "Gemini Antigravity".into(),
                provider: AiProviderKind::Gemini,
                auth_method: IntegrationAuthMethod::CliOAuth,
                status: IntegrationStatus::Disconnected,
                is_default: true,
                account_label: None,
                credential_hint: None,
                cli_binary: Some("agy".into()),
                default_model: None,
                isolate_from_host_user: true,
                supported_runtimes: vec![AgentRuntime::Agy],
                last_verified_at: None,
                last_error: None,
                metadata: BTreeMap::from([("login_command".into(), "agy".into())]),
                created_at: now,
                updated_at: now,
            },
            ProviderIntegration {
                id: "int_openai".into(),
                name: "OpenAI Codex".into(),
                provider: AiProviderKind::OpenAi,
                auth_method: IntegrationAuthMethod::CliOAuth,
                status: IntegrationStatus::Disconnected,
                is_default: true,
                account_label: None,
                credential_hint: None,
                cli_binary: Some("codex".into()),
                default_model: None,
                isolate_from_host_user: true,
                supported_runtimes: vec![AgentRuntime::Codex],
                last_verified_at: None,
                last_error: None,
                metadata: BTreeMap::from([(
                    "login_command".into(),
                    "codex login --device-auth".into(),
                )]),
                created_at: now,
                updated_at: now,
            },
            ProviderIntegration {
                id: "int_github".into(),
                name: "GitHub".into(),
                provider: AiProviderKind::Github,
                auth_method: IntegrationAuthMethod::CliOAuth,
                status: IntegrationStatus::Disconnected,
                is_default: true,
                account_label: None,
                credential_hint: None,
                cli_binary: Some("gh".into()),
                default_model: None,
                isolate_from_host_user: true,
                supported_runtimes: Vec::new(),
                last_verified_at: None,
                last_error: None,
                metadata: BTreeMap::from([
                    ("hostname".into(), "github.com".into()),
                    ("login_command".into(), "gh auth login --web".into()),
                ]),
                created_at: now,
                updated_at: now,
            },
            ProviderIntegration {
                id: "int_gitlab".into(),
                name: "GitLab".into(),
                provider: AiProviderKind::Gitlab,
                auth_method: IntegrationAuthMethod::CliOAuth,
                status: IntegrationStatus::Disconnected,
                is_default: true,
                account_label: None,
                credential_hint: None,
                cli_binary: Some("glab".into()),
                default_model: None,
                isolate_from_host_user: true,
                supported_runtimes: Vec::new(),
                last_verified_at: None,
                last_error: None,
                metadata: BTreeMap::from([
                    ("hostname".into(), "gitlab.com".into()),
                    ("login_command".into(), "glab auth login --web".into()),
                ]),
                created_at: now,
                updated_at: now,
            },
        ];

        // Seed any builtin provider that has no integration row yet (so existing DBs
        // automatically receive newly added builtin providers like GitHub & GitLab).
        for item in defaults {
            let has_provider = existing
                .iter()
                .any(|e| e.provider == item.provider || e.id == item.id);
            if !has_provider {
                let _ = self.store.seed_provider_integration_quiet(item);
            }
        }
    }

    pub fn profile_dir(&self, integration_id: &str) -> PathBuf {
        let safe = sanitize_id(integration_id);
        self.credentials_dir.join(safe)
    }

    /// Compute the isolated profile path env vars (`HOME`, `CLAUDE_CONFIG_DIR`, `CODEX_HOME`,
    /// `GEMINI_CLI_HOME`, `AGY_HOME`, etc.) purely in memory with zero filesystem syscalls.
    /// Use on read-only hot paths (e.g. `GET /transcript`, JSONL turn-state probes) instead of
    /// `ensure_profile_layout` + `resolve_local_exec_env`.
    pub fn profile_env_readonly(&self, integration_id: &str) -> BTreeMap<String, String> {
        let profile_root = self.profile_dir(integration_id);
        let mut env = BTreeMap::new();
        env.insert(
            "HOME".into(),
            profile_root.join("home").to_string_lossy().into_owned(),
        );
        env.insert(
            "XDG_CONFIG_HOME".into(),
            profile_root.join("config").to_string_lossy().into_owned(),
        );
        env.insert(
            "XDG_DATA_HOME".into(),
            profile_root.join("data").to_string_lossy().into_owned(),
        );
        env.insert(
            "XDG_CACHE_HOME".into(),
            profile_root.join("cache").to_string_lossy().into_owned(),
        );
        env.insert(
            "CLAUDE_CONFIG_DIR".into(),
            profile_root.join("claude").to_string_lossy().into_owned(),
        );
        env.insert(
            "CODEX_HOME".into(),
            profile_root.join("codex").to_string_lossy().into_owned(),
        );
        env.insert(
            "GEMINI_CLI_HOME".into(),
            profile_root.join("gemini").to_string_lossy().into_owned(),
        );
        env.insert(
            "AGY_HOME".into(),
            profile_root.join("agy").to_string_lossy().into_owned(),
        );
        env.insert(
            "GH_CONFIG_DIR".into(),
            profile_root.join("gh").to_string_lossy().into_owned(),
        );
        env.insert(
            "GLAB_CONFIG_DIR".into(),
            profile_root.join("glab").to_string_lossy().into_owned(),
        );
        env
    }

    /// Read-only counterpart to `resolve_local_exec_env` for transcript / JSONL lookup paths.
    /// Resolves the target integration and computes isolated profile paths purely in memory
    /// without invoking `ensure_profile_layout`'s directory creation or symlink checks.
    pub fn resolve_local_exec_env_readonly(
        &self,
        runtime: &AgentRuntime,
        requested_integration_id: Option<&str>,
    ) -> Result<(String, BTreeMap<String, String>), String> {
        let integration = if let Some(id) = requested_integration_id.filter(|s| !s.trim().is_empty())
        {
            let item = self.get(id)?;
            if item.status != IntegrationStatus::Connected {
                return Err(format!(
                    "Integration '{}' is not signed in. Log in under Configuration → Integrations.",
                    item.name
                ));
            }
            item
        } else {
            self.store
                .resolve_default_integration_for_runtime(runtime)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| {
                    format!(
                        "No signed-in provider for `{}`. Log in under Configuration → Integrations.",
                        runtime.default_command()
                    )
                })?
        };
        let env = self.profile_env_readonly(&integration.id);
        Ok((integration.id, env))
    }

    /// Create (and harden) an integration's private profile tree, returning its root.
    ///
    /// `pub(crate)` so commit signing can place a key beside the account's own gitconfig using
    /// the same guarded directory creation as the credential bundle.
    pub(crate) fn ensure_profile_layout(&self, integration_id: &str) -> Result<PathBuf, String> {
        let root = self.profile_dir(integration_id);
        for sub in [
            "",
            "home",
            "config",
            "data",
            "cache",
            "claude",
            "codex",
            "gemini",
            "agy",
            "gh",
            "glab",
            "git",
            "bin",
        ] {
            let p = if sub.is_empty() {
                root.clone()
            } else {
                root.join(sub)
            };
            ensure_private_dir_under(&self.credentials_dir, &p)
                .map_err(|e| format!("create isolated profile dir {}: {e}", p.display()))?;
        }
        Ok(root)
    }

    /// Create an executable browser-capture & auto-open shim inside `<profile_root>/bin/`.
    ///
    /// When `claude auth login`, `agy`, or `codex login` opens an OAuth URL via `$BROWSER`
    /// or `xdg-open`, this shim:
    /// 1. Writes the exact unbroken URL to `<profile_root>/auth_url.txt` so the UI displays a
    ///    1-click browser link immediately.
    /// 2. Launches the real host browser (Windows host browser on WSL, `xdg-open` on Linux,
    ///    or `open` on macOS) without leaking any host credentials.
    fn install_browser_hook(
        &self,
        profile_root: &Path,
        open_host_browser: bool,
    ) -> Result<(PathBuf, PathBuf), String> {
        self.write_browser_hook(profile_root, true, open_host_browser)
    }

    fn write_browser_hook(
        &self,
        profile_root: &Path,
        reset_url_file: bool,
        open_host_browser: bool,
    ) -> Result<(PathBuf, PathBuf), String> {
        let bin_dir = profile_root.join("bin");
        let _ = std::fs::create_dir_all(&bin_dir);
        let url_file = profile_root.join("auth_url.txt");
        if reset_url_file {
            let _ = std::fs::remove_file(&url_file);
        }

        #[cfg(windows)]
        {
            let hook_path = bin_dir.join("ae-browser.cmd");
            let script = render_windows_browser_hook_script(&url_file, open_host_browser);
            std::fs::write(&hook_path, script)
                .map_err(|e| format!("write browser hook {}: {e}", hook_path.display()))?;
            return Ok((hook_path, url_file));
        }

        #[cfg(not(windows))]
        {
            write_posix_browser_hook(&bin_dir, &url_file, open_host_browser)
        }
    }

    /// Build a strictly scrubbed environment for running provider CLI login/status/logout
    /// subprocesses so host OS user credentials are NEVER inherited or touched.
    fn build_isolated_cli_env(
        &self,
        profile_root: &Path,
        browser_hook: Option<&Path>,
    ) -> BTreeMap<String, String> {
        let mut env = BTreeMap::new();
        let host_home = host_home_dir();
        let host_appdata = std::env::var("APPDATA")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        let host_local_appdata = std::env::var("LOCALAPPDATA")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);

        let mut prepend_dirs: Vec<PathBuf> = Vec::new();
        if browser_hook.is_some() {
            prepend_dirs.push(profile_root.join("bin"));
        }
        let base_path = std::env::var("PATH").unwrap_or_else(|_| {
            if cfg!(windows) {
                String::new()
            } else {
                "/usr/local/bin:/usr/bin:/bin".into()
            }
        });
        let extra_user_dirs = collect_user_cli_dirs(
            host_home.as_deref(),
            host_appdata.as_deref(),
            host_local_appdata.as_deref(),
        );
        let effective_path =
            build_effective_path_env(&prepend_dirs, &base_path, &extra_user_dirs);

        env.insert("PATH".into(), effective_path);
        env.insert("TERM".into(), "xterm-256color".into());
        env.insert("LANG".into(), "C.UTF-8".into());

        // On Windows, `cmd.env_clear()` removes OS runtime essentials (`SYSTEMROOT`, `COMSPEC`,
        // `PATHEXT`, `TEMP`, etc.) that executables, Winsock DNS, and `.cmd` shims require.
        // Forward only safe OS/system variables while keeping `HOME`/`USERPROFILE`/`APPDATA`
        // strictly isolated inside `profile_root`.
        #[cfg(windows)]
        {
            for win_sys_key in [
                "SYSTEMROOT",
                "WINDIR",
                "COMSPEC",
                "PATHEXT",
                "SystemDrive",
                "OS",
                "NUMBER_OF_PROCESSORS",
                "PROCESSOR_ARCHITECTURE",
                "TEMP",
                "TMP",
                "ProgramFiles",
                "ProgramFiles(x86)",
                "CommonProgramFiles",
            ] {
                if let Ok(v) = std::env::var(win_sys_key) {
                    if !v.is_empty() {
                        env.insert(win_sys_key.into(), v);
                    }
                }
            }
            let iso_home = profile_root.join("home");
            let iso_roaming = profile_root.join("appdata").join("roaming");
            let iso_local = profile_root.join("appdata").join("local");
            let _ = std::fs::create_dir_all(&iso_roaming);
            let _ = std::fs::create_dir_all(&iso_local);
            env.insert("USERPROFILE".into(), iso_home.to_string_lossy().into_owned());
            env.insert("APPDATA".into(), iso_roaming.to_string_lossy().into_owned());
            env.insert(
                "LOCALAPPDATA".into(),
                iso_local.to_string_lossy().into_owned(),
            );
        }

        // Preserve host Rust toolchain homes so `cargo` / `rustc` / `rustup` keep working
        // inside isolated agent sessions even though HOME is overridden below.
        if let Some(v) = std::env::var("CARGO_HOME").ok().filter(|s| !s.trim().is_empty()) {
            env.insert("CARGO_HOME".into(), v);
        } else if let Some(ref hh) = host_home {
            let cargo_dir = hh.join(".cargo");
            if cargo_dir.is_dir() {
                env.insert("CARGO_HOME".into(), cargo_dir.to_string_lossy().into_owned());
            }
        }
        if let Some(v) = std::env::var("RUSTUP_HOME").ok().filter(|s| !s.trim().is_empty()) {
            env.insert("RUSTUP_HOME".into(), v);
        } else if let Some(ref hh) = host_home {
            let rustup_dir = hh.join(".rustup");
            if rustup_dir.is_dir() {
                env.insert(
                    "RUSTUP_HOME".into(),
                    rustup_dir.to_string_lossy().into_owned(),
                );
            }
        }

        // Forward ONLY safe desktop/display session pointers for browser launching (zero credentials).
        if let Some(hook) = browser_hook {
            let hook_str = hook.to_string_lossy().into_owned();
            env.insert("BROWSER".into(), hook_str.clone());
            env.insert("GH_BROWSER".into(), hook_str);
            for display_key in [
                "DISPLAY",
                "WAYLAND_DISPLAY",
                "XDG_RUNTIME_DIR",
                "DBUS_SESSION_BUS_ADDRESS",
                "WSL_DISTRO_NAME",
                "WSL_INTEROP",
            ] {
                if let Ok(v) = std::env::var(display_key) {
                    if !v.is_empty() {
                        env.insert(display_key.into(), v);
                    }
                }
            }
        }

        // Strict isolated profile paths — NEVER the host user's $HOME or ~/.claude / ~/.gemini / ~/.codex!
        env.insert(
            "HOME".into(),
            profile_root.join("home").to_string_lossy().into_owned(),
        );
        #[cfg(target_os = "macos")]
        if let Some(ref hh) = host_home {
            link_macos_keychains(&profile_root.join("home"), hh);
        }
        env.insert(
            "XDG_CONFIG_HOME".into(),
            profile_root.join("config").to_string_lossy().into_owned(),
        );
        env.insert(
            "XDG_DATA_HOME".into(),
            profile_root.join("data").to_string_lossy().into_owned(),
        );
        env.insert(
            "XDG_CACHE_HOME".into(),
            profile_root.join("cache").to_string_lossy().into_owned(),
        );
        env.insert(
            "CLAUDE_CONFIG_DIR".into(),
            profile_root.join("claude").to_string_lossy().into_owned(),
        );
        env.insert(
            "CODEX_HOME".into(),
            profile_root.join("codex").to_string_lossy().into_owned(),
        );
        env.insert(
            "GEMINI_CLI_HOME".into(),
            profile_root.join("gemini").to_string_lossy().into_owned(),
        );
        env.insert(
            "AGY_HOME".into(),
            profile_root.join("agy").to_string_lossy().into_owned(),
        );
        env.insert(
            "GH_CONFIG_DIR".into(),
            profile_root.join("gh").to_string_lossy().into_owned(),
        );
        env.insert(
            "GLAB_CONFIG_DIR".into(),
            profile_root.join("glab").to_string_lossy().into_owned(),
        );
        env.insert("GIT_CONFIG_NOSYSTEM".into(), "1".into());
        env.insert(
            "GIT_CONFIG_GLOBAL".into(),
            profile_root
                .join("git")
                .join("gitconfig")
                .to_string_lossy()
                .into_owned(),
        );
        env
    }

    pub fn isolated_cli_env_for(&self, id: &str) -> Result<BTreeMap<String, String>, String> {
        let profile_root = self.ensure_profile_layout(id)?;
        Ok(self.build_isolated_cli_env(&profile_root, None))
    }

    pub fn read_secret(&self, id: &str) -> Option<String> {
        if let Some(mem) = self.get_cached_memory_secret(id, true) {
            return Some(mem);
        }
        let profile_root = self.profile_dir(id);
        read_vault_secret(&profile_root).map(|v| v.secret)
    }

    pub async fn read_secret_async(
        &self,
        state: &crate::state::AppState,
        id: &str,
    ) -> Result<Option<String>, String> {
        self.resolve_secret_async(Some(state), id, false).await
    }

    pub fn list(&self) -> Result<Vec<ProviderIntegration>, String> {
        let items = self
            .store
            .list_provider_integrations()
            .map_err(|e| e.to_string())?;
        Ok(items
            .into_iter()
            .map(|intg| self.annotate_oauth_expiry_status(intg))
            .collect())
    }

    pub fn get(&self, id: &str) -> Result<ProviderIntegration, String> {
        let intg = self
            .store
            .get_provider_integration(id)
            .map_err(|e| e.to_string())?;
        Ok(self.annotate_oauth_expiry_status(intg))
    }

    fn annotate_oauth_expiry_status(&self, mut intg: ProviderIntegration) -> ProviderIntegration {
        if intg.status != IntegrationStatus::Connected
            || intg.auth_method != IntegrationAuthMethod::CliOAuth
        {
            return intg;
        }
        let profile_root = self.profile_dir(&intg.id);
        // Never flag as expired if an API key / Vault secret is saved for this profile.
        if read_vault_secret(&profile_root).is_some()
            || intg.metadata.contains_key("external_secret_ref")
        {
            return intg;
        }
        if let Some(reason) = inspect_oauth_login_expiry(&intg.provider, &profile_root) {
            intg.status = IntegrationStatus::Expired;
            intg.metadata.insert("auth_expired".into(), "true".into());
            if intg.last_error.as_deref().map(str::trim).unwrap_or("").is_empty() {
                intg.last_error = Some(reason);
            }
        }
        intg
    }

    pub fn upsert(
        &self,
        req: UpsertProviderIntegrationRequest,
    ) -> Result<(ProviderIntegration, i64), String> {
        let now = Utc::now();
        let existing = req
            .id
            .as_deref()
            .and_then(|id| self.store.get_provider_integration(id).ok());

        let id = req.id.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| {
            format!(
                "int_{}_{}",
                req.provider.as_str(),
                &crate::short_id::random_hex(8)
            )
        });

        let supported_runtimes = if req.supported_runtimes.is_empty() {
            req.provider.default_runtimes()
        } else {
            req.supported_runtimes
        };

        let cli_binary = req.cli_binary.or_else(|| {
            existing
                .as_ref()
                .and_then(|e| e.cli_binary.clone())
                .or_else(|| req.provider.default_cli_binary().map(String::from))
        });
        let cli_binary = match cli_binary {
            Some(ref raw_bin) if !raw_bin.trim().is_empty() => {
                Some(validate_provider_cli_binary(&req.provider, raw_bin)?)
            }
            other => other,
        };

        let mut metadata = req.metadata;
        if let Some(raw_host) = metadata
            .get("hostname")
            .cloned()
            .filter(|s| !s.trim().is_empty())
        {
            let validated_host = validate_forge_hostname(&raw_host)?;
            metadata.insert("hostname".into(), validated_host);
        }
        if let Some(raw_email) = metadata.get("git_user_email").cloned() {
            if raw_email.is_empty() {
                metadata.remove("git_user_email");
            } else {
                // Security (APP-R7-M1): reject whitespace/CR/LF/quotes/commas/control chars in git_user_email.
                crate::git_signing::validate_git_user_email(&raw_email)?;
            }
        }
        if let Some(default_host) = req.provider.default_hostname() {
            metadata
                .entry("hostname".into())
                .or_insert_with(|| {
                    existing
                        .as_ref()
                        .and_then(|e| e.metadata.get("hostname").cloned())
                        .unwrap_or_else(|| default_host.to_string())
                });
        }

        // Security (SRV-R4-C5): Clear stored provider secrets whenever an existing integration's
        // `hostname` or `api_base_url` origin changes so tokens are never replayed to a new host.
        let endpoint_changed = existing.as_ref().is_some_and(|prev| {
            let old_host = prev
                .metadata
                .get("hostname")
                .map(|s| normalize_hostname(s))
                .filter(|s| !s.is_empty());
            let new_host = metadata
                .get("hostname")
                .map(|s| normalize_hostname(s))
                .filter(|s| !s.is_empty());
            let host_changed = old_host.is_some() && old_host != new_host;
            let base_url_changed = crate::net_security::endpoint_origin_changed(
                prev.metadata.get("api_base_url").map(String::as_str),
                metadata.get("api_base_url").map(String::as_str),
            );
            host_changed || base_url_changed
        });
        if endpoint_changed {
            self.invalidate_memory_secret(&id);
            let root = self.profile_dir(&id);
            let _ = std::fs::remove_file(root.join("vault.json"));
            let _ = std::fs::remove_file(root.join("git").join("token"));
            metadata.remove("external_secret_ref");
            metadata.remove("storage_mode");
        }

        let integration = ProviderIntegration {
            id: id.clone(),
            name: if req.name.trim().is_empty() {
                req.provider.display_name().to_string()
            } else {
                req.name.trim().to_string()
            },
            provider: req.provider,
            auth_method: req.auth_method,
            status: if endpoint_changed {
                IntegrationStatus::Disconnected
            } else {
                existing
                    .as_ref()
                    .map(|e| e.status)
                    .unwrap_or(IntegrationStatus::Disconnected)
            },
            is_default: req.is_default,
            account_label: existing.as_ref().and_then(|e| e.account_label.clone()),
            credential_hint: if endpoint_changed {
                None
            } else {
                existing.as_ref().and_then(|e| e.credential_hint.clone())
            },
            cli_binary,
            default_model: req
                .default_model
                .or_else(|| existing.as_ref().and_then(|e| e.default_model.clone())),
            isolate_from_host_user: true,
            supported_runtimes,
            last_verified_at: if endpoint_changed {
                None
            } else {
                existing.as_ref().and_then(|e| e.last_verified_at)
            },
            last_error: existing.as_ref().and_then(|e| e.last_error.clone()),
            metadata,
            created_at: existing.as_ref().map(|e| e.created_at).unwrap_or(now),
            updated_at: now,
        };

        self.ensure_profile_layout(&id)?;
        let saved = self
            .store
            .upsert_provider_integration(integration)
            .map_err(|e| e.to_string())?;
        crate::storage_sync::mark_storage_dirty("integration.credentials_updated");
        Ok(saved)
    }

    pub fn delete(&self, id: &str) -> Result<i64, String> {
        let _ = self.cancel_login(id);
        let removed = self.get(id).ok();
        let dir = self.profile_dir(id);
        if dir.exists() {
            let _ = std::fs::remove_dir_all(&dir);
        }
        let seq = self
            .store
            .delete_provider_integration(id)
            .map_err(|e| e.to_string())?;

        // If the deleted account was default, promote another connected sibling account.
        if let Some(prev) = removed {
            if prev.is_default {
                if let Ok(list) = self.store.list_provider_integrations() {
                    if let Some(mut next) = list
                        .into_iter()
                        .find(|i| i.provider == prev.provider && i.status == IntegrationStatus::Connected)
                    {
                        next.is_default = true;
                        next.updated_at = Utc::now();
                        let _ = self.store.upsert_provider_integration(next);
                    }
                }
            }
        }
        Ok(seq)
    }

    pub async fn set_credentials(
        &self,
        id: &str,
        req: SetProviderCredentialsRequest,
    ) -> Result<(ProviderIntegration, i64), String> {
        self.set_credentials_with_state(None, id, req).await
    }

    pub async fn set_credentials_with_state(
        &self,
        state: Option<&crate::state::AppState>,
        id: &str,
        req: SetProviderCredentialsRequest,
    ) -> Result<(ProviderIntegration, i64), String> {
        let mut integration = self.get(id)?;
        let mut external_ref = req
            .external_secret_ref
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);

        let resolved_secret: String = if let Some(ref ext_uri) = external_ref {
            crate::secrets::resolve_external_ref_for_state(state, ext_uri).await?
        } else {
            let trimmed = req.secret.trim();
            if trimmed.is_empty() {
                return Err("credential secret or external_secret_ref must be provided".into());
            }
            // If no explicit external_ref was passed and the user configured a Default External Vault
            // (e.g. Bitwarden in Account & Sync) that is connected on this host, automatically store
            // the credential in that vault (zero plaintext on local disk!) and record its synced URI.
            if let Some(app_state) = state {
                if let Some((source, target)) =
                    crate::secrets::get_active_default_external_vault(app_state)
                {
                    let key_name = canonical_integration_vault_key(&integration);
                    let note = format!("MetroDeck {} ({})", integration.name, integration.id);
                    if let Ok(uri) = crate::secrets::save_secret_to_external_vault(
                        app_state,
                        source,
                        &key_name,
                        trimmed,
                        target.as_deref(),
                        Some(&note),
                    )
                    .await
                    {
                        external_ref = Some(uri);
                    }
                }
            }
            trimmed.to_string()
        };
        let secret = resolved_secret.as_str();

        let root = self.ensure_profile_layout(id)?;
        let is_external_ref = external_ref.is_some();
        if let Some(ext_uri) = external_ref {
            integration
                .metadata
                .insert("external_secret_ref".into(), ext_uri);
            integration
                .metadata
                .insert("storage_mode".into(), "memory_only".into());
        } else {
            integration.metadata.remove("external_secret_ref");
            integration.metadata.remove("storage_mode");
        }
        integration.metadata.remove("auth_expired");

        // Update optional Git forge host and commit author overrides before probing.
        if let Some(raw_host) = req
            .hostname
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let host = validate_forge_hostname(raw_host)?;
            integration.metadata.insert("hostname".into(), host);
        } else if let Some(def_host) = integration.provider.default_hostname() {
            integration
                .metadata
                .entry("hostname".into())
                .or_insert_with(|| def_host.to_string());
        }
        if let Some(name) = req
            .git_user_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            integration
                .metadata
                .insert("git_user_name".into(), name.to_string());
        }
        if let Some(raw_email) = req.git_user_email.as_deref() {
            if !raw_email.is_empty() {
                // Security (APP-R7-M1): validate git_user_email strictly before saving.
                let validated = crate::git_signing::validate_git_user_email(raw_email)?;
                integration
                    .metadata
                    .insert("git_user_email".into(), validated);
            }
        }

        // For GitHub & GitLab PATs, validate against the forge REST API when reachable.
        // Reject explicit 401/403 authentication failures immediately; allow offline save
        // if the network is unreachable so airgapped/homelab setups still function.
        let mut discovered_label: Option<String> = None;
        if integration.provider.is_git_provider() {
            match probe_git_token(&integration, secret).await {
                GitTokenProbe::Valid(info) => {
                    integration.metadata.remove("unverified_offline");
                    if let Some(u) = info.username {
                        integration.metadata.insert("git_username".into(), u.clone());
                        discovered_label = Some(match &info.name {
                            Some(n) if !n.is_empty() && n != &u => format!("@{u} ({n})"),
                            _ => format!("@{u}"),
                        });
                    }
                    if let Some(n) = info.name {
                        integration
                            .metadata
                            .entry("git_user_name".into())
                            .or_insert(n);
                    }
                    if let Some(e) = info.email {
                        if let Ok(valid_email) = crate::git_signing::validate_git_user_email(&e) {
                            integration
                                .metadata
                                .entry("git_user_email".into())
                                .or_insert(valid_email);
                        }
                    }
                }
                GitTokenProbe::Rejected(msg) => {
                    return Err(msg);
                }
                GitTokenProbe::Unreachable => {
                    integration
                        .metadata
                        .insert("unverified_offline".into(), "true".into());
                }
            }
        }

        let vault_path = root.join("vault.json");
        let token_path = root.join("git").join("token");
        if is_external_ref {
            // Hardened zero-disk mode: external-vault-backed credentials (`bws://`, `bw://`, `op://`, etc.)
            // live strictly in daemon RAM (TTL cache) and are NEVER written as plaintext on disk.
            let _ = std::fs::remove_file(&vault_path);
            let _ = std::fs::remove_file(&token_path);
            self.cache_memory_secret(&integration.id, secret.to_string());
        } else {
            self.invalidate_memory_secret(&integration.id);
            let vault = StoredVaultSecret {
                secret: secret.to_string(),
                updated_at: Some(Utc::now().to_rfc3339()),
            };
            let bytes = serde_json::to_vec_pretty(&vault).map_err(|e| e.to_string())?;
            write_private_file(&vault_path, &bytes)
                .map_err(|e| format!("persist isolated vault secret: {e}"))?;

            if integration.provider.is_git_provider() {
                // Write single-line token file (0600) read by our isolated git credential helper.
                write_private_file(&token_path, secret.as_bytes())
                    .map_err(|e| format!("persist isolated git token: {e}"))?;
            }
        }

        integration.auth_method = IntegrationAuthMethod::ApiKey;
        integration.status = IntegrationStatus::Connected;
        integration.credential_hint = Some(mask_secret(secret));
        if let Some(label) = req.account_label.filter(|s| !s.trim().is_empty()) {
            integration.account_label = Some(label.trim().to_string());
        } else if let Some(label) = discovered_label {
            integration.account_label = Some(label);
        } else if integration.account_label.is_none() {
            integration.account_label = Some(if integration.provider.is_git_provider() {
                "Personal Access Token".into()
            } else {
                "API Key".into()
            });
        }
        if let Some(model) = req.default_model.filter(|s| !s.trim().is_empty()) {
            integration.default_model = Some(model.trim().to_string());
        }
        integration.last_verified_at = Some(Utc::now());
        integration.last_error = None;
        integration.updated_at = Utc::now();

        let saved = self
            .store
            .upsert_provider_integration(integration)
            .map_err(|e| e.to_string())?;
        crate::storage_sync::mark_storage_dirty("integration.credentials_updated");
        Ok(saved)
    }

    /// Launch an interactive provider login flow inside a real PTY with strictly isolated
    /// credentials, browser-URL capture, and automatic host browser opening.
    pub async fn start_login(
        &self,
        id: &str,
        req: StartProviderLoginRequest,
    ) -> Result<ProviderLoginSession, String> {
        let mut integration = self.get(id)?;
        let profile_root = self.ensure_profile_layout(id)?;

        // Scrub any stale API key / external secret ref when starting an OAuth login flow
        // so an old API key never hijacks the OAuth profile.
        let _ = std::fs::remove_file(profile_root.join("vault.json"));
        let _ = std::fs::remove_file(profile_root.join("git").join("token"));
        self.invalidate_memory_secret(id);
        integration.metadata.remove("external_secret_ref");
        integration.metadata.remove("storage_mode");

        if let Some(raw_host) = req
            .hostname
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let host = validate_forge_hostname(raw_host)?;
            integration.metadata.insert("hostname".into(), host);
        } else if let Some(def_host) = integration.provider.default_hostname() {
            integration
                .metadata
                .entry("hostname".into())
                .or_insert_with(|| def_host.to_string());
        }

        let _ = self.cancel_login(id);

        let remote_client = req.remote_client;
        let (hook_path, url_file) = self.install_browser_hook(&profile_root, !remote_client)?;
        let cmd_argv = build_login_command(&integration, &req)?;
        let iso_env = self.build_isolated_cli_env(&profile_root, Some(&hook_path));

        let pty_system = native_pty_system();
        // Use a wide PTY (1024 cols) so ~380-character OAuth URLs (e.g. Claude `authorize?...`)
        // never hard-wrap across multiple lines and truncate `client_id`/`state`/`code_challenge`.
        let pair = pty_system
            .openpty(PtySize {
                rows: 36,
                cols: 1024,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| format!("open login PTY: {e}"))?;

        let resolved_bin = resolve_binary_in_path(&cmd_argv[0], iso_env.get("PATH").map(|s| s.as_str()));

        let cmd = if let Some(ref bin_path) = resolved_bin {
            let mut c = build_pty_command(bin_path, &cmd_argv[1..]);
            c.cwd(&profile_root);
            c.env_clear();
            for (k, v) in &iso_env {
                c.env(k, v);
            }
            c
        } else {
            #[cfg(windows)]
            {
                // On Windows, if a CLI (such as `agy`) is installed inside WSL rather than native
                // Windows, run the isolated login inside the default WSL distro targeting the exact
                // same `<profile_root>` (translated via `/mnt/<drive>/...`) so credentials are
                // immediately usable by WSL sessions without leaving MetroDeck's isolated vault.
                let env_caps = crate::interop::detect_environment_capabilities();
                let wsl_distro = env_caps.wsl_distros.first().cloned();
                let in_wsl = env_caps
                    .wsl_clis
                    .get(&cmd_argv[0])
                    .and_then(|v| v.as_deref())
                    .is_some();
                if env_caps.wsl_available && in_wsl {
                    let bin_dir = profile_root.join("bin");
                    let _ = std::fs::create_dir_all(&bin_dir);
                    let wsl_url_file = crate::interop::windows_to_wsl_path(&url_file.to_string_lossy());
                    let (posix_hook, _) =
                        write_posix_browser_hook_with_url_path(&bin_dir, &url_file, &wsl_url_file, !remote_client)?;
                    let wsl_hook = crate::interop::windows_to_wsl_path(&posix_hook.to_string_lossy());
                    let wsl_bin_dir = crate::interop::windows_to_wsl_path(&bin_dir.to_string_lossy());
                    let wsl_profile = crate::interop::windows_to_wsl_path(&profile_root.to_string_lossy());
                    let mut exports = vec![
                        format!(
                            "export PATH={}:$HOME/.local/bin:$HOME/.npm-global/bin:$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin:$PATH",
                            crate::infra_registry::shell_single_quote(&wsl_bin_dir)?
                        ),
                        format!(
                            "export BROWSER={}",
                            crate::infra_registry::shell_single_quote(&wsl_hook)?
                        ),
                        format!(
                            "export GH_BROWSER={}",
                            crate::infra_registry::shell_single_quote(&wsl_hook)?
                        ),
                    ];
                    for (k, v) in &iso_env {
                        if matches!(
                            k.as_str(),
                            "HOME"
                                | "XDG_CONFIG_HOME"
                                | "XDG_DATA_HOME"
                                | "XDG_CACHE_HOME"
                                | "CLAUDE_CONFIG_DIR"
                                | "CODEX_HOME"
                                | "GEMINI_CLI_HOME"
                                | "AGY_HOME"
                                | "GH_CONFIG_DIR"
                                | "GLAB_CONFIG_DIR"
                                | "GIT_CONFIG_GLOBAL"
                        ) {
                            let wv = crate::interop::windows_to_wsl_path(v);
                            exports.push(format!(
                                "export {k}={}",
                                crate::infra_registry::shell_single_quote(&wv)?
                            ));
                        }
                    }
                    let quoted_cmd: Vec<String> = cmd_argv
                        .iter()
                        .map(|a| crate::infra_registry::shell_single_quote(a))
                        .collect::<Result<Vec<_>, _>>()?;
                    let full_script = format!(
                        "chmod +x {} 2>/dev/null || true; {}; cd {}; exec {}",
                        crate::infra_registry::shell_single_quote(&wsl_hook)?,
                        exports.join("; "),
                        crate::infra_registry::shell_single_quote(&wsl_profile)?,
                        quoted_cmd.join(" "),
                    );
                    let wsl_bin = crate::interop::resolve_wsl_exe()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "wsl.exe".to_string());
                    let mut c = CommandBuilder::new(wsl_bin);
                    if let Some(d) = wsl_distro {
                        c.arg("-d");
                        c.arg(d);
                    }
                    c.arg("--exec");
                    c.arg("sh");
                    c.arg("-lc");
                    c.arg(full_script);
                    c
                } else {
                    return Err(format!(
                        "CLI binary `{}` not found on Windows PATH or WSL. Install it or set a custom binary path.",
                        cmd_argv[0]
                    ));
                }
            }
            #[cfg(not(windows))]
            {
                return Err(format!(
                    "CLI binary `{}` not found on PATH. Install it or set a custom binary path.",
                    cmd_argv[0]
                ));
            }
        };

        let mut child = match pair.slave.spawn_command(cmd) {
            Ok(c) => c,
            Err(e) => {
                let msg = format!("failed to launch `{}`: {e}", cmd_argv.join(" "));
                integration.status = IntegrationStatus::Error;
                integration.last_error = Some(msg.clone());
                integration.updated_at = Utc::now();
                let _ = self.store.upsert_provider_integration(integration);
                return Err(msg);
            }
        };
        drop(pair.slave);

        let mut pty_reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| format!("clone login PTY reader: {e}"))?;
        let mut pty_writer = pair
            .master
            .take_writer()
            .map_err(|e| format!("take login PTY writer: {e}"))?;
        let _master = pair.master;

        let session_id = format!("lgn_{}", &crate::short_id::random_hex(12));
        let initial_state = ProviderLoginSession {
            session_id: session_id.clone(),
            integration_id: id.to_string(),
            provider: integration.provider.clone(),
            status: LoginFlowStatus::AwaitingUser,
            command: cmd_argv.clone(),
            auth_url: None,
            user_code: None,
            output_lines: vec![format!("Running `{}`…", cmd_argv.join(" "))],
            started_at: Utc::now(),
            finished_at: None,
            error: None,
        };

        integration.auth_method = IntegrationAuthMethod::CliOAuth;
        integration.status = IntegrationStatus::LoggingIn;
        integration.last_error = None;
        integration.updated_at = Utc::now();
        let _ = self.store.upsert_provider_integration(integration.clone());

        let (stdin_tx, mut stdin_rx) = mpsc::unbounded_channel::<String>();
        let (cancel_tx, mut cancel_rx) = tokio::sync::oneshot::channel::<()>();
        let (exit_tx, exit_rx) = tokio::sync::oneshot::channel::<Result<bool, String>>();

        {
            let mut guard = self
                .active_logins
                .lock()
                .map_err(|_| "login state lock poisoned".to_string())?;
            guard.insert(
                id.to_string(),
                ActiveLoginHandle {
                    state: initial_state.clone(),
                    stdin_tx: Some(stdin_tx.clone()),
                    cancel_tx: Some(cancel_tx),
                },
            );
        }

        // PTY writer thread (delivers pasted OAuth codes, raw terminal responses like CSI 6n, & Enter keystrokes).
        let writer_handle = tokio::spawn(async move {
            while let Some(line) = stdin_rx.recv().await {
                let payload = if line.starts_with("\x1b[")
                    || line.ends_with('\r')
                    || line.ends_with('\n')
                {
                    line
                } else {
                    format!("{line}\r")
                };
                if pty_writer.write_all(payload.as_bytes()).is_err() {
                    break;
                }
                let _ = pty_writer.flush();
            }
        });

        // PTY reader thread (streams live chunks, answers CSI 6n DSR queries, auto-advances prompts, captures URLs/codes).
        let mgr_read = self.clone();
        let id_read = id.to_string();
        let sess_read = session_id.clone();
        let provider_read = integration.provider.clone();
        let mode_read = req.mode.clone();
        let stdin_auto = stdin_tx.clone();
        let hook_for_browser = hook_path.clone();
        let env_for_browser = iso_env.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            let mut acc = String::new();
            let mut auto_selected_agy = false;
            let mut auto_answered_gh_git = false;
            let mut auto_pressed_gh_enter = false;
            let mut opened_device_url = false;
            loop {
                match pty_reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let chunk = String::from_utf8_lossy(&buf[..n]).to_string();

                        // Respond immediately to ANSI Device Status Report (`CSI 6 n` cursor position query)
                        // used by Go's `survey` library inside `gh auth login`, otherwise it blocks forever!
                        if chunk.contains("\x1b[6n") {
                            let _ = stdin_auto.send("\x1b[1;1R".to_string());
                        }

                        let clean_chunk = strip_ansi(&chunk);
                        acc.push_str(&clean_chunk);
                        let acc_lower = acc.to_lowercase();

                        // For AGY: automatically select "1. Google OAuth" (or "2. Cloud Project")
                        // so the browser opens immediately without an extra manual TUI keypress!
                        if provider_read == AiProviderKind::Gemini
                            && !auto_selected_agy
                            && acc.contains("Select login method")
                        {
                            auto_selected_agy = true;
                            std::thread::sleep(std::time::Duration::from_millis(250));
                            let seq = if mode_read.as_deref() == Some("cloud_project") {
                                "\x1b[B\r"
                            } else {
                                "\r"
                            };
                            let _ = stdin_auto.send(seq.to_string());
                        }

                        // For GitHub CLI (`gh auth login --web`):
                        // 1) Auto-confirm "Authenticate Git with your GitHub credentials? (Y/n)"
                        if provider_read == AiProviderKind::Github
                            && !auto_answered_gh_git
                            && acc_lower.contains("authenticate git with your github credentials")
                        {
                            auto_answered_gh_git = true;
                            std::thread::sleep(std::time::Duration::from_millis(180));
                            let _ = stdin_auto.send("y\r".to_string());
                        }

                        // 2) Auto-press Enter when prompted to open the browser so `ae-browser`
                        //    captures the URL and opens the host browser immediately!
                        if provider_read == AiProviderKind::Github
                            && !auto_pressed_gh_enter
                            && acc_lower.contains("press enter to open")
                        {
                            auto_pressed_gh_enter = true;
                            std::thread::sleep(std::time::Duration::from_millis(180));
                            let _ = stdin_auto.send("\r\n".to_string());
                        }

                        // Record non-empty lines and extract URLs / device codes.
                        for raw_line in clean_chunk.split('\n') {
                            let line = raw_line.trim();
                            if !line.is_empty() {
                                if !remote_client && !opened_device_url {
                                    if let Some(u) = extract_https_url(line) {
                                        if u.contains("auth.openai.com/codex/device")
                                            || u.contains("github.com/login/device")
                                            || u.contains("/login/device")
                                            || u.contains("/oauth/device")
                                        {
                                            opened_device_url = true;
                                            let _ = spawn_host_browser_open(
                                                &hook_for_browser,
                                                &u,
                                                &env_for_browser,
                                            );
                                        }
                                    }
                                }
                                mgr_read.record_login_output(&id_read, &sess_read, line.to_string());
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
        });

        // Process waiter thread.
        let mut child_killer = child.clone_killer();
        std::thread::spawn(move || {
            let res = match child.wait() {
                Ok(st) => Ok(st.success()),
                Err(e) => Err(format!("login process error: {e}")),
            };
            let _ = exit_tx.send(res);
        });

        // Coordinator task: polls captured `auth_url.txt`, checks for AGY auth completion, handles exit/cancel.
        let mgr_wait = self.clone();
        let id_wait = id.to_string();
        let sess_wait = session_id.clone();
        let provider_wait = integration.provider.clone();
        let profile_wait = profile_root.clone();
        tokio::spawn(async move {
            let _keep_master = _master;
            let mut exit_rx = exit_rx;
            let mut tick = tokio::time::interval(std::time::Duration::from_millis(300));
            let mut url_recorded = false;

            let outcome: Result<(), (String, bool)> = loop {
                tokio::select! {
                    _ = &mut cancel_rx => {
                        let _ = child_killer.kill();
                        break Err(("cancelled".to_string(), true));
                    }
                    res = &mut exit_rx => {
                        match res {
                            Ok(Ok(true)) => break Ok(()),
                            Ok(Ok(false)) => break Err(("login command exited unsuccessfully".to_string(), false)),
                            Ok(Err(e)) => break Err((e, false)),
                            Err(_) => break Err(("login process terminated unexpectedly".to_string(), false)),
                        }
                    }
                    _ = tick.tick() => {
                        // Pick up exact unbroken OAuth URL captured by `ae-browser` shim!
                        if !url_recorded {
                            if let Ok(raw_url) = std::fs::read_to_string(&url_file) {
                                let clean_url = raw_url.trim().to_string();
                                if clean_url.starts_with("http://") || clean_url.starts_with("https://") {
                                    url_recorded = true;
                                    mgr_wait.set_login_auth_url(&id_wait, &sess_wait, clean_url);
                                }
                            }
                        }

                        // For `agy`: after OAuth completes, `agy` writes credentials into
                        // `<profile>/home/.gemini/` and enters its interactive chat loop rather
                        // than exiting on its own. Detect saved auth and finish cleanly!
                        if provider_wait == AiProviderKind::Gemini
                            && url_recorded
                            && has_agy_saved_credentials(&profile_wait)
                        {
                            let _ = child_killer.kill();
                            break Ok(());
                        }
                    }
                }
            };

            writer_handle.abort();

            match outcome {
                Ok(()) => {
                    mgr_wait.finish_login_success(&id_wait, &sess_wait).await;
                }
                Err((msg, cancelled)) => {
                    mgr_wait.finish_login_failure(&id_wait, &sess_wait, msg, cancelled);
                }
            }
        });

        Ok(initial_state)
    }

    pub fn get_login_session(&self, id: &str) -> Option<ProviderLoginSession> {
        let guard = self.active_logins.lock().ok()?;
        guard.get(id).map(|h| h.state.clone())
    }

    /// Re-open the active login session's OAuth/device URL in the host OS browser.
    /// Guarantees 1-click browser opening even inside Tauri WebView where `<a target="_blank">` is blocked.
    pub fn open_login_browser(&self, id: &str) -> Result<String, String> {
        let url = self
            .get_login_session(id)
            .and_then(|s| s.auth_url)
            .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
            .ok_or_else(|| format!("no login URL available yet for integration '{id}'"))?;

        let profile_root = self.ensure_profile_layout(id)?;
        let (hook_path, _) = self.write_browser_hook(&profile_root, false, true)?;
        let iso_env = self.build_isolated_cli_env(&profile_root, Some(&hook_path));
        spawn_host_browser_open(&hook_path, &url, &iso_env)?;
        Ok(url)
    }

    pub fn send_login_input(&self, id: &str, input: String) -> Result<(), String> {
        let daemon_port = reqwest::Url::parse(&self.daemon_url)
            .ok()
            .and_then(|u| u.port_or_known_default())
            .unwrap_or(8420);
        let trimmed = input.trim();
        let relay_target = {
            let guard = self
                .active_logins
                .lock()
                .map_err(|_| "login state lock poisoned".to_string())?;
            let handle = guard
                .get(id)
                .ok_or_else(|| format!("no active login session for integration '{id}'"))?;
            handle
                .state
                .auth_url
                .as_deref()
                .and_then(|u| extract_loopback_callback_target_with_daemon_port(u, daemon_port))
                .and_then(|(port, path)| parse_matching_loopback_callback(trimmed, port, &path))
        };

        if let Some((port, local_url)) = relay_target {
            let logins = self.active_logins.clone();
            let id_owned = id.to_string();
            tokio::spawn(async move {
                let msg = match reqwest::Client::builder()
                    .no_proxy()
                    .connect_timeout(std::time::Duration::from_secs(2))
                    .timeout(std::time::Duration::from_secs(10))
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                {
                    Ok(client) => match client.get(&local_url).send().await {
                        Ok(resp) => {
                            let code = resp.status().as_u16();
                            format!("Relayed OAuth callback to localhost:{port} (HTTP {code})")
                        }
                        Err(e_v4) => {
                            // Fall back to IPv6 loopback `[::1]` in case the CLI bound IPv6-only localhost.
                            let v6_url = local_url.replacen("http://127.0.0.1:", "http://[::1]:", 1);
                            match client.get(&v6_url).send().await {
                                Ok(resp) => {
                                    let code = resp.status().as_u16();
                                    format!("Relayed OAuth callback to [::1]:{port} (HTTP {code})")
                                }
                                Err(_) => {
                                    format!("Failed to relay OAuth callback to localhost:{port}: {e_v4}")
                                }
                            }
                        }
                    },
                    Err(e) => format!("Failed to build callback relay HTTP client: {e}"),
                };
                if let Ok(mut guard) = logins.lock() {
                    if let Some(handle) = guard.get_mut(&id_owned) {
                        handle.state.output_lines.push(msg);
                    }
                }
            });
            return Ok(());
        }

        let guard = self
            .active_logins
            .lock()
            .map_err(|_| "login state lock poisoned".to_string())?;
        let handle = guard
            .get(id)
            .ok_or_else(|| format!("no active login session for integration '{id}'"))?;
        let tx = handle
            .stdin_tx
            .as_ref()
            .ok_or_else(|| "login session is no longer accepting input".to_string())?;
        tx.send(input)
            .map_err(|_| "failed to deliver input to login process".to_string())
    }

    pub fn cancel_login(&self, id: &str) -> Result<(), String> {
        let mut guard = self
            .active_logins
            .lock()
            .map_err(|_| "login state lock poisoned".to_string())?;
        if let Some(handle) = guard.get_mut(id) {
            if let Some(tx) = handle.cancel_tx.take() {
                let _ = tx.send(());
            }
            handle.stdin_tx = None;
            if matches!(
                handle.state.status,
                LoginFlowStatus::Starting | LoginFlowStatus::AwaitingUser
            ) {
                handle.state.status = LoginFlowStatus::Cancelled;
                handle.state.finished_at = Some(Utc::now());
            }
        }
        Ok(())
    }

    pub async fn verify(&self, id: &str) -> Result<(ProviderIntegration, i64), String> {
        self.verify_with_state(None, id).await
    }

    pub async fn verify_with_state(
        &self,
        state: Option<&crate::state::AppState>,
        id: &str,
    ) -> Result<(ProviderIntegration, i64), String> {
        let mut integration = self.get(id)?;
        let was_connected = integration.status == IntegrationStatus::Connected;
        let profile_root = self.ensure_profile_layout(id)?;

        // Only resolve API-key vault / External Secret Manager credentials when this integration
        // uses `IntegrationAuthMethod::ApiKey`. OAuth integrations must always verify live OAuth
        // credentials via `probe_isolated_cli_auth` rather than short-circuiting on stale keys.
        if integration.auth_method == IntegrationAuthMethod::ApiKey {
            // If backed by an External Secret Manager URI (op://, bw://, bws://, vault://, infisical://, env://),
            // re-resolve live into daemon RAM (zero plaintext written to disk!) so rotated secrets propagate automatically.
            let mut resolved_external_secret: Option<String> = None;
            if let Some(ext_ref) = integration.metadata.get("external_secret_ref").cloned() {
                match crate::secrets::resolve_external_ref_for_state(state, &ext_ref).await {
                    Ok(fresh_secret) => {
                        let _ = std::fs::remove_file(profile_root.join("vault.json"));
                        let _ = std::fs::remove_file(profile_root.join("git").join("token"));
                        self.cache_memory_secret(&integration.id, fresh_secret.clone());
                        integration
                            .metadata
                            .insert("storage_mode".into(), "memory_only".into());
                        resolved_external_secret = Some(fresh_secret);
                    }
                    Err(err) => {
                        self.invalidate_memory_secret(&integration.id);
                        integration.status = IntegrationStatus::Expired;
                        integration.metadata.insert("auth_expired".into(), "true".into());
                        integration.last_error = Some(format!("External secret ref failed: {err}"));
                        integration.last_verified_at = Some(Utc::now());
                        integration.updated_at = Utc::now();
                        let saved = self
                            .store
                            .upsert_provider_integration(integration.clone())
                            .map_err(|e| e.to_string())?;
                        let _ = self.store.append_event(
                            "integration.auth_expired",
                            Some(integration.id.clone()),
                            None,
                            serde_json::json!({
                                "integration_id": integration.id,
                                "name": integration.name,
                                "provider": integration.provider.as_str(),
                                "reason": integration.last_error,
                            }),
                        );
                        return Ok(saved);
                    }
                }
            }

            let active_secret: Option<String> = resolved_external_secret
                .or_else(|| read_vault_secret(&profile_root).map(|v| v.secret));

            if let Some(secret_val) = active_secret {
                let mut expired_reason: Option<String> = None;
                if integration.provider.is_git_provider() {
                    match probe_git_token(&integration, &secret_val).await {
                        GitTokenProbe::Valid(info) => {
                            integration.metadata.remove("unverified_offline");
                            integration.metadata.remove("auth_expired");
                            if let Some(u) = info.username {
                                integration.metadata.insert("git_username".into(), u.clone());
                                if integration.account_label.is_none()
                                    || integration.account_label.as_deref()
                                        == Some("Personal Access Token")
                                {
                                    integration.account_label = Some(match &info.name {
                                        Some(n) if !n.is_empty() && n != &u => format!("@{u} ({n})"),
                                        _ => format!("@{u}"),
                                    });
                                }
                            }
                            if let Some(n) = info.name {
                                integration
                                    .metadata
                                    .entry("git_user_name".into())
                                    .or_insert(n);
                            }
                            if let Some(e) = info.email {
                                if let Ok(valid_email) =
                                    crate::git_signing::validate_git_user_email(&e)
                                {
                                    integration
                                        .metadata
                                        .entry("git_user_email".into())
                                        .or_insert(valid_email);
                                }
                            }
                            integration.status = IntegrationStatus::Connected;
                            integration.last_error = None;
                        }
                        GitTokenProbe::Rejected(msg) => {
                            integration.status = IntegrationStatus::Expired;
                            integration.metadata.insert("auth_expired".into(), "true".into());
                            integration.last_error = Some(msg.clone());
                            expired_reason = Some(msg);
                        }
                        GitTokenProbe::Unreachable => {
                            integration.status = IntegrationStatus::Connected;
                            integration.last_error = None;
                        }
                    }
                } else {
                    integration.metadata.remove("auth_expired");
                    integration.status = IntegrationStatus::Connected;
                    integration.last_error = None;
                }
                integration.credential_hint = Some(mask_secret(&secret_val));
                integration.last_verified_at = Some(Utc::now());
                integration.updated_at = Utc::now();
                let saved = self
                    .store
                    .upsert_provider_integration(integration.clone())
                    .map_err(|e| e.to_string())?;
                if let Some(reason) = expired_reason {
                    let _ = self.store.append_event(
                        "integration.auth_expired",
                        Some(integration.id.clone()),
                        None,
                        serde_json::json!({
                            "integration_id": integration.id,
                            "name": integration.name,
                            "provider": integration.provider.as_str(),
                            "reason": reason,
                        }),
                    );
                }
                return Ok(saved);
            }
        }

        let iso_env = self.build_isolated_cli_env(&profile_root, None);
        let probe = probe_isolated_cli_auth(&integration, &profile_root, &iso_env).await;
        let mut emit_expired: Option<String> = None;

        match probe {
            Ok(CliAuthProbe {
                logged_in: true,
                label,
                hint,
                extra_metadata,
            }) => {
                integration.status = IntegrationStatus::Connected;
                integration.metadata.remove("auth_expired");
                if label.is_some() {
                    integration.account_label = label;
                }
                for (k, v) in extra_metadata {
                    integration.metadata.insert(k, v);
                }
                integration.credential_hint = hint.or_else(|| Some("OAuth".into()));
                integration.last_verified_at = Some(Utc::now());
                integration.last_error = None;
            }
            Ok(CliAuthProbe {
                logged_in: false, ..
            }) => {
                if was_connected {
                    integration.status = IntegrationStatus::Expired;
                    integration.metadata.insert("auth_expired".into(), "true".into());
                    let msg = "Provider login session expired — sign in again to reconnect.".to_string();
                    integration.last_error = Some(msg.clone());
                    emit_expired = Some(msg);
                } else {
                    integration.status = IntegrationStatus::Disconnected;
                    integration.last_error = None;
                }
                integration.credential_hint = None;
                integration.last_verified_at = Some(Utc::now());
            }
            Err(e) => {
                integration.status = IntegrationStatus::Error;
                if e.to_lowercase().contains("expired")
                    || e.to_lowercase().contains("401")
                    || e.to_lowercase().contains("unauthorized")
                {
                    integration.metadata.insert("auth_expired".into(), "true".into());
                    emit_expired = Some(e.clone());
                }
                integration.last_error = Some(e);
            }
        }
        integration.updated_at = Utc::now();
        let saved = self
            .store
            .upsert_provider_integration(integration.clone())
            .map_err(|e| e.to_string())?;
        if let Some(reason) = emit_expired {
            let _ = self.store.append_event(
                "integration.auth_expired",
                Some(integration.id.clone()),
                None,
                serde_json::json!({
                    "integration_id": integration.id,
                    "name": integration.name,
                    "provider": integration.provider.as_str(),
                    "reason": reason,
                }),
            );
        }
        Ok(saved)
    }

    /// Reconcile integrations after unlocking `vault.enc` or restoring `portable/integrations/`.
    /// Any integration whose isolated `credentials/<id>/` directory now holds a restored `vault.json`
    /// or CLI OAuth session file is automatically marked `Connected`.
    pub fn reconcile_restored_vault_integrations(&self) {
        let Ok(list) = self.store.list_provider_integrations() else {
            return;
        };
        for mut intg in list {
            let root = self.profile_dir(&intg.id);
            let has_vault = read_vault_secret(&root);
            let has_oauth = has_agy_saved_credentials(&root)
                || root.join("claude").join(".credentials.json").is_file()
                || root.join("codex").join("auth.json").is_file()
                || root.join("gemini").join("oauth_creds.json").is_file()
                || root.join("gh").join("hosts.yml").is_file()
                || root.join("glab").join("config.yml").is_file()
                || root.join("home").join(".claude").join(".credentials.json").is_file()
                || root.join("home").join(".codex").join("auth.json").is_file()
                || root.join("home").join(".config").join("gh").join("hosts.yml").is_file()
                || root.join("home").join(".config").join("glab-cli").join("config.yml").is_file();

            if intg.auth_method == IntegrationAuthMethod::CliOAuth {
                // OAuth profiles must reconcile strictly against OAuth credential artifacts and
                // never short-circuit on stale API keys or external_secret_ref entries.
                if has_oauth {
                    let inferred_label = if intg.account_label.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_none() {
                        infer_account_label_from_profile_dir(&intg.provider, &root)
                    } else {
                        None
                    };
                    let stale_hint = intg.credential_hint.as_deref() == Some("OAuth (Vault Restored)");
                    let needs_update = intg.status != IntegrationStatus::Connected
                        || inferred_label.is_some()
                        || stale_hint;
                    if needs_update {
                        intg.status = IntegrationStatus::Connected;
                        if let Some(label) = inferred_label {
                            intg.account_label = Some(label);
                        }
                        if intg.credential_hint.is_none() || stale_hint {
                            intg.credential_hint = Some("OAuth".into());
                        }
                        intg.metadata.remove("auth_expired");
                        intg.last_error = None;
                        intg.updated_at = Utc::now();
                        let _ = self.store.upsert_provider_integration(intg);
                    }
                }
                continue;
            }

            let ext_ref = intg
                .metadata
                .get("external_secret_ref")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());

            if let Some(ref uri) = ext_ref {
                // External-vault-backed integration (`bws://`, `bw://`, `op://`, etc.):
                // always scrub any stale local plaintext files and mark Connected so cross-machine
                // synced accounts work immediately without requiring local `vault.json`.
                let _ = std::fs::remove_file(root.join("vault.json"));
                let _ = std::fs::remove_file(root.join("git").join("token"));
                let needs_update = intg.status != IntegrationStatus::Connected
                    || intg.metadata.get("storage_mode").map(|s| s.as_str()) != Some("memory_only");
                if needs_update {
                    intg.status = IntegrationStatus::Connected;
                    intg.metadata
                        .insert("storage_mode".into(), "memory_only".into());
                    if intg.credential_hint.is_none() {
                        intg.credential_hint = Some(format!("Vault ({uri})"));
                    }
                    intg.metadata.remove("auth_expired");
                    intg.last_error = None;
                    intg.updated_at = Utc::now();
                    let _ = self.store.upsert_provider_integration(intg);
                }
            } else if let Some(v) = has_vault {
                if intg.provider.is_git_provider() {
                    let _ = self.ensure_profile_layout(&intg.id);
                    let _ = write_private_file(&root.join("git").join("token"), v.secret.as_bytes());
                }
                intg.status = IntegrationStatus::Connected;
                intg.credential_hint = Some(mask_secret(&v.secret));
                intg.metadata.remove("auth_expired");
                intg.last_error = None;
                intg.updated_at = Utc::now();
                let _ = self.store.upsert_provider_integration(intg);
            } else if has_oauth {
                let inferred_label = if intg.account_label.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_none() {
                    infer_account_label_from_profile_dir(&intg.provider, &root)
                } else {
                    None
                };
                let stale_hint = intg.credential_hint.as_deref() == Some("OAuth (Vault Restored)");
                if intg.status != IntegrationStatus::Connected || inferred_label.is_some() || stale_hint {
                    intg.status = IntegrationStatus::Connected;
                    if let Some(label) = inferred_label {
                        intg.account_label = Some(label);
                    }
                    if intg.credential_hint.is_none() || stale_hint {
                        intg.credential_hint = Some("OAuth".into());
                    }
                    intg.metadata.remove("auth_expired");
                    intg.last_error = None;
                    intg.updated_at = Utc::now();
                    let _ = self.store.upsert_provider_integration(intg);
                }
            }
        }
    }

    pub async fn logout(&self, id: &str) -> Result<(ProviderIntegration, i64), String> {
        let _ = self.cancel_login(id);
        self.invalidate_memory_secret(id);
        let mut integration = self.get(id)?;
        let profile_root = self.profile_dir(id);

        if profile_root.exists() {
            let iso_env = self.build_isolated_cli_env(&profile_root, None);
            run_isolated_cli_logout(&integration, &profile_root, &iso_env).await;
            // Remove ONLY auth credential files — NEVER wipe `claude/projects/*.jsonl`,
            // AGY `brain/`/`conversations/`, or Codex `sessions/` transcripts!
            remove_auth_files_preserving_transcripts(&profile_root);
        }
        let _ = self.ensure_profile_layout(id);

        integration.status = IntegrationStatus::Disconnected;
        integration.account_label = None;
        integration.credential_hint = None;
        integration.metadata.remove("external_secret_ref");
        integration.metadata.remove("storage_mode");
        integration.last_verified_at = Some(Utc::now());
        integration.last_error = None;
        integration.updated_at = Utc::now();

        let saved = self
            .store
            .upsert_provider_integration(integration)
            .map_err(|e| e.to_string())?;
        crate::storage_sync::mark_storage_dirty("integration.credentials_updated");
        Ok(saved)
    }

    pub fn resolve_session_credentials(
        &self,
        runtime: &AgentRuntime,
        requested_integration_id: Option<&str>,
    ) -> Result<Option<SessionCredentialBundle>, String> {
        let integration = if let Some(id) = requested_integration_id.filter(|s| !s.trim().is_empty())
        {
            let item = self.get(id)?;
            if item.status != IntegrationStatus::Connected {
                return Err(format!(
                    "integration '{}' ({}) is {:?}; log in under Configuration -> Integrations first",
                    item.name, item.id, item.status
                ));
            }
            item
        } else {
            match self
                .store
                .resolve_default_integration_for_runtime(runtime)
                .map_err(|e| e.to_string())?
            {
                Some(item) => item,
                None => return Ok(None),
            }
        };

        let profile_root = self.ensure_profile_layout(&integration.id)?;
        let safe_id = sanitize_id(&integration.id);
        let sandbox_cred_root = format!("/etc/metrodeck/creds/{safe_id}");

        let mut env = BTreeMap::new();
        env.insert("METRODECK_INTEGRATION_ID".into(), integration.id.clone());
        env.insert(
            "METRODECK_PROVIDER".into(),
            integration.provider.as_str().to_string(),
        );
        env.insert(
            "XDG_CONFIG_HOME".into(),
            format!("{sandbox_cred_root}/config"),
        );

        let vault_secret = if integration.auth_method == IntegrationAuthMethod::ApiKey {
            self.read_secret_for_integration(&integration, &profile_root)
        } else {
            None
        };

        match &integration.provider {
            AiProviderKind::Anthropic => {
                env.insert(
                    "CLAUDE_CONFIG_DIR".into(),
                    format!("{sandbox_cred_root}/claude"),
                );
                if let Some(secret) = vault_secret {
                    env.insert("ANTHROPIC_API_KEY".into(), secret);
                }
                if let Some(model) = &integration.default_model {
                    env.insert("ANTHROPIC_MODEL".into(), model.clone());
                }
            }
            AiProviderKind::Gemini => {
                env.insert("AGY_HOME".into(), format!("{sandbox_cred_root}/agy"));
                env.insert(
                    "GEMINI_CLI_HOME".into(),
                    format!("{sandbox_cred_root}/gemini"),
                );
                if let Some(secret) = vault_secret {
                    env.insert("GEMINI_API_KEY".into(), secret.clone());
                    env.insert("GOOGLE_API_KEY".into(), secret);
                }
                if let Some(model) = &integration.default_model {
                    env.insert("GEMINI_MODEL".into(), model.clone());
                }
            }
            AiProviderKind::OpenAi => {
                env.insert("CODEX_HOME".into(), format!("{sandbox_cred_root}/codex"));
                if let Some(secret) = vault_secret {
                    env.insert("OPENAI_API_KEY".into(), secret);
                }
                if let Some(model) = &integration.default_model {
                    env.insert("OPENAI_MODEL".into(), model.clone());
                }
            }
            AiProviderKind::Github => {
                env.insert("GH_CONFIG_DIR".into(), format!("{sandbox_cred_root}/gh"));
                if let Some(secret) = vault_secret {
                    env.insert("GH_TOKEN".into(), secret.clone());
                    env.insert("GITHUB_TOKEN".into(), secret);
                }
            }
            AiProviderKind::Gitlab => {
                env.insert(
                    "GLAB_CONFIG_DIR".into(),
                    format!("{sandbox_cred_root}/glab"),
                );
                if let Some(host) = integration.metadata.get("hostname") {
                    env.insert("GITLAB_HOST".into(), host.clone());
                }
                if let Some(secret) = vault_secret {
                    env.insert("GITLAB_TOKEN".into(), secret.clone());
                    env.insert("GITLAB_ACCESS_TOKEN".into(), secret);
                }
            }
            AiProviderKind::Custom(custom_name) => {
                env.insert(
                    "METRODECK_CUSTOM_CRED_DIR".into(),
                    sandbox_cred_root.clone(),
                );
                if let Some(secret) = vault_secret {
                    let env_name = integration
                        .metadata
                        .get("api_key_env")
                        .cloned()
                        .unwrap_or_else(|| {
                            format!(
                                "{}_API_KEY",
                                custom_name
                                    .chars()
                                    .map(|c| if c.is_ascii_alphanumeric() {
                                        c.to_ascii_uppercase()
                                    } else {
                                        '_'
                                    })
                                    .collect::<String>()
                            )
                        });
                    env.insert(env_name, secret);
                }
            }
        }

        Ok(Some(SessionCredentialBundle {
            integration_id: integration.id,
            provider: integration.provider.as_str().to_string(),
            read_only_mounts: vec![SandboxReadOnlyMount {
                source: profile_root.to_string_lossy().into_owned(),
                target: sandbox_cred_root,
            }],
            env,
        }))
    }

    pub fn resolve_local_exec_env_for_target(
        &self,
        runtime: &AgentRuntime,
        requested_integration_id: Option<&str>,
        execution_target: metrodeck_protocol::SessionExecutionTarget,
    ) -> Result<(String, BTreeMap<String, String>), String> {
        match self.resolve_local_exec_env(runtime, requested_integration_id) {
            Ok(res) => Ok(res),
            Err(err) => {
                let explicit_id = requested_integration_id
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if explicit_id.is_none()
                    && crate::interop::has_host_cli_auth_for_target(runtime, execution_target)
                {
                    let mut env = BTreeMap::new();
                    if crate::privacy::provider_telemetry_disabled() {
                        env.extend(crate::privacy::provider_telemetry_opt_out_env(runtime));
                    }
                    let provider_name = match runtime {
                        AgentRuntime::Claude => "anthropic",
                        AgentRuntime::Agy => "gemini",
                        AgentRuntime::Codex => "openai",
                        AgentRuntime::Custom(c) => c.as_str(),
                    };
                    env.insert("METRODECK_PROVIDER".into(), provider_name.to_string());
                    Ok(("host-native".into(), env))
                } else {
                    Err(err)
                }
            }
        }
    }

    pub fn resolve_local_exec_env(
        &self,
        runtime: &AgentRuntime,
        requested_integration_id: Option<&str>,
    ) -> Result<(String, BTreeMap<String, String>), String> {
        let integration = if let Some(id) = requested_integration_id.filter(|s| !s.trim().is_empty())
        {
            let item = self.get(id)?;
            if item.status != IntegrationStatus::Connected {
                return Err(format!(
                    "Integration '{}' is not signed in. Log in under Configuration → Integrations.",
                    item.name
                ));
            }
            item
        } else {
            self.store
                .resolve_default_integration_for_runtime(runtime)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| {
                    format!(
                        "No signed-in provider for `{}`. Log in under Configuration → Integrations.",
                        runtime.default_command()
                    )
                })?
        };

        let profile_root = self.ensure_profile_layout(&integration.id)?;
        let mut env = self.build_isolated_cli_env(&profile_root, None);
        // Applied before the provider block below, so anything a specific integration needs to set
        // deliberately still wins over the blanket opt-out.
        if crate::privacy::provider_telemetry_disabled() {
            env.extend(crate::privacy::provider_telemetry_opt_out_env(runtime));
        }
        env.insert("METRODECK_INTEGRATION_ID".into(), integration.id.clone());
        env.insert(
            "METRODECK_PROVIDER".into(),
            integration.provider.as_str().to_string(),
        );

        let vault_secret = if integration.auth_method == IntegrationAuthMethod::ApiKey {
            self.read_secret_for_integration(&integration, &profile_root)
        } else {
            None
        };
        match &integration.provider {
            AiProviderKind::Anthropic => {
                if let Some(secret) = vault_secret {
                    env.insert("ANTHROPIC_API_KEY".into(), secret);
                }
                if let Some(model) = &integration.default_model {
                    env.insert("ANTHROPIC_MODEL".into(), model.clone());
                }
            }
            AiProviderKind::Gemini => {
                if let Some(secret) = vault_secret {
                    env.insert("GEMINI_API_KEY".into(), secret.clone());
                    env.insert("GOOGLE_API_KEY".into(), secret);
                }
                if let Some(model) = &integration.default_model {
                    env.insert("GEMINI_MODEL".into(), model.clone());
                }
            }
            AiProviderKind::OpenAi => {
                if let Some(secret) = vault_secret {
                    env.insert("OPENAI_API_KEY".into(), secret);
                }
                if let Some(model) = &integration.default_model {
                    env.insert("OPENAI_MODEL".into(), model.clone());
                }
            }
            AiProviderKind::Github => {
                if let Some(secret) = vault_secret {
                    env.insert("GH_TOKEN".into(), secret.clone());
                    env.insert("GITHUB_TOKEN".into(), secret);
                }
            }
            AiProviderKind::Gitlab => {
                if let Some(host) = integration.metadata.get("hostname") {
                    env.insert("GITLAB_HOST".into(), host.clone());
                }
                if let Some(secret) = vault_secret {
                    env.insert("GITLAB_TOKEN".into(), secret.clone());
                    env.insert("GITLAB_ACCESS_TOKEN".into(), secret);
                }
            }
            AiProviderKind::Custom(custom_name) => {
                if let Some(secret) = vault_secret {
                    let env_name = integration
                        .metadata
                        .get("api_key_env")
                        .cloned()
                        .unwrap_or_else(|| {
                            format!(
                                "{}_API_KEY",
                                custom_name
                                    .chars()
                                    .map(|c| if c.is_ascii_alphanumeric() {
                                        c.to_ascii_uppercase()
                                    } else {
                                        '_'
                                    })
                                    .collect::<String>()
                            )
                        });
                    env.insert(env_name, secret);
                }
            }
        }

        Ok((integration.id, env))
    }

    /// Build an isolated Git & Forge (GitHub / GitLab) credential bundle for agent sessions
    /// (`tmux`, local CLI turns, `lock-ai` sandboxes) and host-side `git` operations.
    ///
    /// Never leaks raw tokens into `.git/config` and never touches the host user's `~/.git-credentials`.
    /// Uses `GIT_CONFIG_COUNT` + an isolated host-routing `credential.helper` script so agents can
    /// seamlessly `fetch`, `pull`, `push`, and `clone` from connected GitHub and GitLab accounts.
    pub fn resolve_git_credentials(
        &self,
        preferred_integration_id: Option<&str>,
        for_sandbox: bool,
    ) -> Result<Option<GitCredentialBundle>, String> {
        let mut connected = self
            .store
            .list_connected_git_integrations()
            .map_err(|e| e.to_string())?;

        let scoped_preferred_id: Option<String> =
            if let Some(req_id) = preferred_integration_id.filter(|s| !s.trim().is_empty()) {
                let item = self.get(req_id)?;
                if !item.provider.is_git_provider() {
                    return Err(format!(
                        "integration '{}' ({}) is not a GitHub or GitLab integration",
                        item.name, item.id
                    ));
                }
                if item.status != IntegrationStatus::Connected {
                    return Err(format!(
                        "Git integration '{}' ({}) is {:?}; connect it under Configuration -> Integrations first",
                        item.name, item.id, item.status
                    ));
                }
                let item_id = item.id.clone();
                // Security (SRV-R4-H4 & SRV-R5-L1): Scope BOTH host-side and sandbox bundles
                // strictly to the project's preferred integration so other forges' credentials
                // (`git/token`, `GH_TOKEN`, `GITLAB_TOKEN`, profile dirs) are never mounted into
                // the sandbox or exposed to unrelated projects.
                connected = vec![item];
                Some(item_id)
            } else {
                None
            };

        if connected.is_empty() {
            return Ok(None);
        }

        // Deduplicate by hostname (preferred/default integration wins per host).
        let mut by_host: Vec<(String, ProviderIntegration)> = Vec::new();
        let mut seen_hosts = std::collections::HashSet::new();
        for intg in &connected {
            let host = integration_hostname(intg);
            if seen_hosts.insert(host.clone()) {
                by_host.push((host, intg.clone()));
            }
        }

        let bundle_key = if let Some(pref) =
            preferred_integration_id.filter(|s| !s.trim().is_empty())
        {
            format!(
                "{}_{}",
                if for_sandbox { "sbx" } else { "host" },
                sanitize_id(pref)
            )
        } else if for_sandbox {
            "sbx_default".to_string()
        } else {
            "host_default".to_string()
        };

        let bundle_dir = self.credentials_dir.join("_git_bundles").join(&bundle_key);
        ensure_private_dir_under(&self.credentials_dir, &bundle_dir)
            .map_err(|e| format!("create git bundle dir {}: {e}", bundle_dir.display()))?;

        let helper_host_path = bundle_dir.join("git-credential-ae");
        let helper_effective_path = if for_sandbox {
            format!("/etc/metrodeck/git-bundle/{bundle_key}/git-credential-ae")
        } else {
            helper_host_path.to_string_lossy().into_owned()
        };

        let mut env = BTreeMap::new();
        let mut mounts = Vec::new();
        let mut integration_ids = Vec::new();
        let mut primary_author_name: Option<String> = None;
        let mut primary_author_email: Option<String> = None;
        let mut set_github_env = false;
        let mut set_gitlab_env = false;

        if for_sandbox {
            mounts.push(SandboxReadOnlyMount {
                source: bundle_dir.to_string_lossy().into_owned(),
                target: format!("/etc/metrodeck/git-bundle/{bundle_key}"),
            });
        }

        // Build POSIX shell credential helper that dispatches strictly by requested host.
        let mut script = String::from(
            "#!/bin/sh\n\
             # MetroDeck isolated Git credential helper (never touches host ~/.git-credentials)\n\
             [ \"$1\" = \"get\" ] || exit 0\n\
             HOST=\"\"\n\
             PROTO=\"\"\n\
             while IFS= read -r line; do\n\
               [ -z \"$line\" ] && break\n\
               case \"$line\" in\n\
                 host=*) HOST=\"${line#host=}\" ;;\n\
                 protocol=*) PROTO=\"${line#protocol=}\" ;;\n\
               esac\n\
             done\n\
             HOST_LC=$(printf '%s' \"$HOST\" | tr '[:upper:]' '[:lower:]')\n\
             HOST_JSON=$(printf '%s' \"$HOST_LC\" | sed 's/:.*$//' | tr -cd 'a-z0-9.-')\n\
             case \"$HOST_LC\" in\n",
        );

        for (host, intg) in &by_host {
            validate_git_credential_host(host)?;
            let profile_root = self.ensure_profile_layout(&intg.id)?;
            let safe_id = sanitize_id(&intg.id);
            let effective_profile_root = if for_sandbox {
                let target = format!("/etc/metrodeck/creds/{safe_id}");
                mounts.push(SandboxReadOnlyMount {
                    source: profile_root.to_string_lossy().into_owned(),
                    target: target.clone(),
                });
                target
            } else {
                profile_root.to_string_lossy().into_owned()
            };

            integration_ids.push(intg.id.clone());

            if primary_author_name.is_none() {
                primary_author_name = intg
                    .metadata
                    .get("git_user_name")
                    .or_else(|| intg.metadata.get("git_username"))
                    .cloned();
            }
            if primary_author_email.is_none() {
                primary_author_email = intg.metadata.get("git_user_email").cloned();
            }

            let is_external_ref = intg.metadata.contains_key("external_secret_ref");
            let vault_secret = self.read_secret_for_integration(intg, &profile_root);

            // Only write a local `git/token` file for local-vault integrations;
            // external-vault integrations (`bws://`, `bw://`, `op://`) stay strictly zero-disk
            // and fetch credentials JIT via `POST /api/v1/internal/git-credential`.
            if is_external_ref {
                let _ = std::fs::remove_file(profile_root.join("git").join("token"));
            } else if let Some(ref secret) = vault_secret {
                let token_path = profile_root.join("git").join("token");
                if !token_path.exists() {
                    let _ = write_private_file(&token_path, secret.as_bytes());
                }
            }

            let broker_intg_id: String = intg
                .id
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                .collect();

            match intg.provider {
                AiProviderKind::Github => {
                    if !set_github_env {
                        set_github_env = true;
                        env.insert("GH_CONFIG_DIR".into(), format!("{effective_profile_root}/gh"));
                        if let Some(ref secret) = vault_secret {
                            env.insert("GH_TOKEN".into(), secret.clone());
                            env.insert("GITHUB_TOKEN".into(), secret.clone());
                        }
                    }
                    if is_external_ref && !for_sandbox {
                        script.push_str(&format!(
                            "  {host}|{host}:*)\n\
                             \x20\x20\x20\x20if [ -n \"${{AE_DAEMON_URL:-}}\" ] && [ -n \"${{AE_GIT_BROKER_TOKEN:-}}\" ]; then\n\
                             \x20\x20\x20\x20\x20\x20curl -fsS -m 15 -X POST \\\n\
                             \x20\x20\x20\x20\x20\x20\x20\x20-H \"Content-Type: application/json\" \\\n\
                             \x20\x20\x20\x20\x20\x20\x20\x20-H \"X-AE-Broker-Token: $AE_GIT_BROKER_TOKEN\" \\\n\
                             \x20\x20\x20\x20\x20\x20\x20\x20-d \"{{\\\"integration_id\\\":\\\"{broker_intg_id}\\\",\\\"host\\\":\\\"$HOST_JSON\\\"}}\" \\\n\
                             \x20\x20\x20\x20\x20\x20\x20\x20\"$AE_DAEMON_URL/api/v1/internal/git-credential\"\n\
                             \x20\x20\x20\x20\x20\x20exit $?\n\
                             \x20\x20\x20\x20fi\n\
                             \x20\x20\x20\x20;;\n"
                        ));
                    } else if vault_secret.is_some() {
                        let tok_file = format!("{effective_profile_root}/git/token");
                        let tok_file_q = shell_single_quote_strict(&tok_file)?;
                        script.push_str(&format!(
                            "  {host}|{host}:*)\n\
                             \x20\x20\x20\x20if [ -r {tok_file_q} ]; then\n\
                             \x20\x20\x20\x20\x20\x20TOK=$(cat {tok_file_q})\n\
                             \x20\x20\x20\x20\x20\x20printf 'username=x-access-token\\npassword=%s\\n' \"$TOK\"\n\
                             \x20\x20\x20\x20\x20\x20exit 0\n\
                             \x20\x20\x20\x20fi\n\
                             \x20\x20\x20\x20;;\n"
                        ));
                    } else {
                        let gh_dir = format!("{effective_profile_root}/gh");
                        let gh_dir_q = shell_single_quote_strict(&gh_dir)?;
                        let gh_bin = validate_cli_binary(intg.cli_binary.as_deref().unwrap_or("gh"))?;
                        let gh_bin_q = shell_single_quote_strict(gh_bin)?;
                        script.push_str(&format!(
                            "  {host}|{host}:*)\n\
                             \x20\x20\x20\x20printf 'protocol=%s\\nhost=%s\\n\\n' \"${{PROTO:-https}}\" \"$HOST\" | GH_CONFIG_DIR={gh_dir_q} {gh_bin_q} auth git-credential get\n\
                             \x20\x20\x20\x20exit $?\n\
                             \x20\x20\x20\x20;;\n"
                        ));
                    }
                }
                AiProviderKind::Gitlab => {
                    if !set_gitlab_env {
                        set_gitlab_env = true;
                        env.insert(
                            "GLAB_CONFIG_DIR".into(),
                            format!("{effective_profile_root}/glab"),
                        );
                        env.insert("GITLAB_HOST".into(), host.clone());
                        if let Some(ref secret) = vault_secret {
                            env.insert("GITLAB_TOKEN".into(), secret.clone());
                            env.insert("GITLAB_ACCESS_TOKEN".into(), secret.clone());
                        }
                    }
                    if is_external_ref && !for_sandbox {
                        script.push_str(&format!(
                            "  {host}|{host}:*)\n\
                             \x20\x20\x20\x20if [ -n \"${{AE_DAEMON_URL:-}}\" ] && [ -n \"${{AE_GIT_BROKER_TOKEN:-}}\" ]; then\n\
                             \x20\x20\x20\x20\x20\x20curl -fsS -m 15 -X POST \\\n\
                             \x20\x20\x20\x20\x20\x20\x20\x20-H \"Content-Type: application/json\" \\\n\
                             \x20\x20\x20\x20\x20\x20\x20\x20-H \"X-AE-Broker-Token: $AE_GIT_BROKER_TOKEN\" \\\n\
                             \x20\x20\x20\x20\x20\x20\x20\x20-d \"{{\\\"integration_id\\\":\\\"{broker_intg_id}\\\",\\\"host\\\":\\\"$HOST_JSON\\\"}}\" \\\n\
                             \x20\x20\x20\x20\x20\x20\x20\x20\"$AE_DAEMON_URL/api/v1/internal/git-credential\"\n\
                             \x20\x20\x20\x20\x20\x20exit $?\n\
                             \x20\x20\x20\x20fi\n\
                             \x20\x20\x20\x20;;\n"
                        ));
                    } else if vault_secret.is_some() {
                        let tok_file = format!("{effective_profile_root}/git/token");
                        let tok_file_q = shell_single_quote_strict(&tok_file)?;
                        script.push_str(&format!(
                            "  {host}|{host}:*)\n\
                             \x20\x20\x20\x20if [ -r {tok_file_q} ]; then\n\
                             \x20\x20\x20\x20\x20\x20TOK=$(cat {tok_file_q})\n\
                             \x20\x20\x20\x20\x20\x20printf 'username=oauth2\\npassword=%s\\n' \"$TOK\"\n\
                             \x20\x20\x20\x20\x20\x20exit 0\n\
                             \x20\x20\x20\x20fi\n\
                             \x20\x20\x20\x20;;\n"
                        ));
                    } else {
                        let glab_dir = format!("{effective_profile_root}/glab");
                        let glab_dir_q = shell_single_quote_strict(&glab_dir)?;
                        let glab_bin = validate_cli_binary(intg.cli_binary.as_deref().unwrap_or("glab"))?;
                        let glab_bin_q = shell_single_quote_strict(glab_bin)?;
                        script.push_str(&format!(
                            "  {host}|{host}:*)\n\
                             \x20\x20\x20\x20printf 'protocol=%s\\nhost=%s\\n\\n' \"${{PROTO:-https}}\" \"$HOST\" | GLAB_CONFIG_DIR={glab_dir_q} {glab_bin_q} auth git-credential get\n\
                             \x20\x20\x20\x20exit $?\n\
                             \x20\x20\x20\x20;;\n"
                        ));
                    }
                }
                _ => {}
            }
        }

        script.push_str("esac\nexit 0\n");

        std::fs::write(&helper_host_path, script).map_err(|e| {
            format!(
                "write isolated git credential helper {}: {e}",
                helper_host_path.display()
            )
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(
                &helper_host_path,
                std::fs::Permissions::from_mode(0o700),
            );
        }

        // Wire Git via GIT_CONFIG_COUNT so it takes precedence cleanly and resets any host helpers.
        // Include safe.directory=* so shared-host/mixed-ownership workspaces never hit dubious ownership errors.
        let mut git_cfg_pairs: Vec<(String, String)> = vec![
            ("credential.helper".into(), String::new()),
            (
                "credential.helper".into(),
                format!("!{helper_effective_path}"),
            ),
            ("safe.directory".into(), "*".into()),
        ];
        if let Some(ref name) = primary_author_name {
            git_cfg_pairs.push(("user.name".into(), name.clone()));
            env.insert("GIT_AUTHOR_NAME".into(), name.clone());
            env.insert("GIT_COMMITTER_NAME".into(), name.clone());
        }
        if let Some(ref email) = primary_author_email {
            git_cfg_pairs.push(("user.email".into(), email.clone()));
            env.insert("GIT_AUTHOR_EMAIL".into(), email.clone());
            env.insert("GIT_COMMITTER_EMAIL".into(), email.clone());
        }

        env.insert("GIT_CONFIG_COUNT".into(), git_cfg_pairs.len().to_string());
        for (idx, (k, v)) in git_cfg_pairs.into_iter().enumerate() {
            env.insert(format!("GIT_CONFIG_KEY_{idx}"), k);
            env.insert(format!("GIT_CONFIG_VALUE_{idx}"), v);
        }
        env.insert("GIT_TERMINAL_PROMPT".into(), "0".into());
        env.insert("GIT_CONFIG_NOSYSTEM".into(), "1".into());
        env.insert("AE_DAEMON_URL".into(), self.daemon_url.clone());
        let broker_scope_ids: Vec<String> = if let Some(ref pref_id) = scoped_preferred_id {
            vec![pref_id.clone()]
        } else {
            integration_ids.clone()
        };
        env.insert(
            "AE_GIT_BROKER_TOKEN".into(),
            self.sign_scoped_git_broker_token(&broker_scope_ids),
        );
        env.insert(
            "METRODECK_GIT_INTEGRATIONS".into(),
            integration_ids.join(","),
        );

        Ok(Some(GitCredentialBundle {
            integration_ids,
            read_only_mounts: mounts,
            env,
            primary_author_name,
            primary_author_email,
            helper_host_path: Some(helper_host_path),
        }))
    }

    fn set_login_auth_url(&self, integration_id: &str, session_id: &str, url: String) {
        if let Ok(mut guard) = self.active_logins.lock() {
            if let Some(handle) = guard.get_mut(integration_id) {
                if handle.state.session_id == session_id {
                    handle.state.auth_url = Some(url);
                }
            }
        }
    }

    fn record_login_output(&self, integration_id: &str, session_id: &str, raw_line: String) {
        let clean = strip_ansi(&raw_line).trim_end().to_string();
        if clean.is_empty() {
            return;
        }
        let maybe_url = extract_https_url(&clean);
        let maybe_code = extract_device_code(&clean);

        if let Ok(mut guard) = self.active_logins.lock() {
            if let Some(handle) = guard.get_mut(integration_id) {
                if handle.state.session_id != session_id {
                    return;
                }
                if let Some(u) = maybe_url {
                    if should_replace_login_auth_url(handle.state.auth_url.as_deref(), &u) {
                        handle.state.auth_url = Some(u);
                    }
                }
                if handle.state.user_code.is_none() {
                    if let Some(c) = maybe_code {
                        handle.state.user_code = Some(c);
                    }
                }
                handle.state.output_lines.push(clean);
                if handle.state.output_lines.len() > 120 {
                    let drop_n = handle.state.output_lines.len() - 120;
                    handle.state.output_lines.drain(0..drop_n);
                }
            }
        }
    }

    async fn finish_login_success(&self, integration_id: &str, session_id: &str) {
        let mut integration = match self.get(integration_id) {
            Ok(i) => i,
            Err(_) => return,
        };
        let profile_root = self.profile_dir(integration_id);
        // Scrub any stale API key / external secret ref when completing OAuth login so an old
        // API key never hijacks the newly authenticated OAuth session.
        let _ = std::fs::remove_file(profile_root.join("vault.json"));
        let _ = std::fs::remove_file(profile_root.join("git").join("token"));
        self.invalidate_memory_secret(integration_id);
        integration.auth_method = IntegrationAuthMethod::CliOAuth;
        integration.metadata.remove("external_secret_ref");
        integration.metadata.remove("storage_mode");
        let iso_env = self.build_isolated_cli_env(&profile_root, None);

        let (label, hint, extra_meta) =
            match probe_isolated_cli_auth(&integration, &profile_root, &iso_env).await {
                Ok(CliAuthProbe {
                    logged_in: true,
                    label,
                    hint,
                    extra_metadata,
                }) => (label, hint, extra_metadata),
                _ => (None, Some("OAuth".into()), BTreeMap::new()),
            };

        integration.status = IntegrationStatus::Connected;
        if label.is_some() {
            integration.account_label = label;
        } else if integration.account_label.is_none() {
            integration.account_label = Some("Signed in".into());
        }
        for (k, v) in extra_meta {
            integration.metadata.insert(k, v);
        }
        integration.credential_hint = hint.or_else(|| Some("OAuth".into()));
        integration.last_verified_at = Some(Utc::now());
        integration.last_error = None;
        integration.updated_at = Utc::now();
        let _ = self.store.upsert_provider_integration(integration);

        if let Ok(mut guard) = self.active_logins.lock() {
            if let Some(handle) = guard.get_mut(integration_id) {
                if handle.state.session_id == session_id {
                    handle.state.status = LoginFlowStatus::Succeeded;
                    handle.state.finished_at = Some(Utc::now());
                    handle.stdin_tx = None;
                    handle.cancel_tx = None;
                    handle.state.output_lines.push("Signed in.".into());
                }
            }
        }
    }

    fn finish_login_failure(
        &self,
        integration_id: &str,
        session_id: &str,
        msg: String,
        cancelled: bool,
    ) {
        if let Ok(mut integration) = self.get(integration_id) {
            integration.status = if cancelled {
                IntegrationStatus::Disconnected
            } else {
                IntegrationStatus::Error
            };
            integration.last_error = if cancelled { None } else { Some(msg.clone()) };
            integration.updated_at = Utc::now();
            let _ = self.store.upsert_provider_integration(integration);
        }

        if let Ok(mut guard) = self.active_logins.lock() {
            if let Some(handle) = guard.get_mut(integration_id) {
                if handle.state.session_id == session_id {
                    handle.state.status = if cancelled {
                        LoginFlowStatus::Cancelled
                    } else {
                        LoginFlowStatus::Failed
                    };
                    handle.state.finished_at = Some(Utc::now());
                    handle.state.error = if cancelled { None } else { Some(msg.clone()) };
                    handle.stdin_tx = None;
                    handle.cancel_tx = None;
                    handle.state.output_lines.push(format!("Ended: {msg}"));
                }
            }
        }
    }
}

fn host_home_dir() -> Option<PathBuf> {
    if let Ok(h) = std::env::var("HOME") {
        if !h.trim().is_empty() {
            return Some(PathBuf::from(h));
        }
    }
    if let Ok(h) = std::env::var("USERPROFILE") {
        if !h.trim().is_empty() {
            return Some(PathBuf::from(h));
        }
    }
    if let (Ok(drive), Ok(path)) = (std::env::var("HOMEDRIVE"), std::env::var("HOMEPATH")) {
        let combined = format!("{drive}{path}");
        if !combined.trim().is_empty() {
            return Some(PathBuf::from(combined));
        }
    }
    None
}

fn collect_user_cli_dirs(
    host_home: Option<&Path>,
    appdata: Option<&Path>,
    local_appdata: Option<&Path>,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(hh) = host_home {
        for rel in [
            ".local/bin",
            ".claude/local",
            ".cargo/bin",
            ".bun/bin",
            "scoop/shims",
        ] {
            let candidate = hh.join(rel);
            if candidate.is_dir() {
                out.push(candidate);
            }
        }
    }
    if let Some(ad) = appdata {
        let npm = ad.join("npm");
        if npm.is_dir() {
            out.push(npm);
        }
    }
    if let Some(lad) = local_appdata {
        for rel in ["Microsoft/WinGet/Links", "Programs"] {
            let candidate = lad.join(rel);
            if candidate.is_dir() {
                out.push(candidate);
            }
        }
    }
    out
}

pub(crate) fn prepend_dir_to_path_env(dir: &Path, cur_path: &str) -> String {
    build_effective_path_env(&[dir.to_path_buf()], cur_path, &[])
}

fn build_effective_path_env(
    prepend_dirs: &[PathBuf],
    base_path: &str,
    append_dirs: &[PathBuf],
) -> String {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if p.as_os_str().is_empty() {
            return;
        }
        let already = dirs.iter().any(|existing| {
            if cfg!(windows) {
                existing
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&p.to_string_lossy())
            } else {
                existing == &p
            }
        });
        if !already {
            dirs.push(p);
        }
    };
    for p in prepend_dirs {
        push_unique(p.clone());
    }
    for p in std::env::split_paths(base_path) {
        push_unique(p);
    }
    for p in append_dirs {
        push_unique(p.clone());
    }
    std::env::join_paths(&dirs)
        .map(|os| os.to_string_lossy().into_owned())
        .unwrap_or_else(|_| {
            let sep = if cfg!(windows) { ";" } else { ":" };
            dirs.iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(sep)
        })
}

fn candidate_executable_names(bin: &str, is_windows: bool) -> Vec<String> {
    if !is_windows {
        return vec![bin.to_string()];
    }
    let lower = bin.to_ascii_lowercase();
    if lower.ends_with(".exe")
        || lower.ends_with(".cmd")
        || lower.ends_with(".bat")
        || lower.ends_with(".com")
    {
        return vec![bin.to_string()];
    }
    vec![
        format!("{bin}.exe"),
        format!("{bin}.cmd"),
        format!("{bin}.bat"),
        format!("{bin}.com"),
        bin.to_string(),
    ]
}

fn find_executable_in_dir(dir: &Path, bin: &str, is_windows: bool) -> Option<PathBuf> {
    for name in candidate_executable_names(bin, is_windows) {
        let full = dir.join(&name);
        if full.is_file() {
            return Some(full);
        }
    }
    None
}

fn resolve_binary_in_dirs(
    bin: &str,
    search_dirs: &[PathBuf],
    is_windows: bool,
) -> Option<PathBuf> {
    let candidate = Path::new(bin);
    if candidate.is_absolute() || bin.contains('/') || bin.contains('\\') {
        if candidate.is_file() {
            return Some(candidate.to_path_buf());
        }
        if is_windows {
            if let (Some(parent), Some(stem)) =
                (candidate.parent(), candidate.file_name().and_then(|s| s.to_str()))
            {
                return find_executable_in_dir(parent, stem, true);
            }
        }
        return None;
    }
    for dir in search_dirs {
        if let Some(found) = find_executable_in_dir(dir, bin, is_windows) {
            return Some(found);
        }
    }
    None
}

pub(crate) fn resolve_binary_in_path(bin: &str, path_env: Option<&str>) -> Option<PathBuf> {
    let search = path_env
        .map(String::from)
        .or_else(|| std::env::var("PATH").ok())
        .unwrap_or_else(|| {
            if cfg!(windows) {
                String::new()
            } else {
                "/usr/local/bin:/usr/bin:/bin".into()
            }
        });
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&search).collect();
    let host_home = host_home_dir();
    let appdata = std::env::var("APPDATA")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    let local_appdata = std::env::var("LOCALAPPDATA")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    dirs.extend(collect_user_cli_dirs(
        host_home.as_deref(),
        appdata.as_deref(),
        local_appdata.as_deref(),
    ));
    resolve_binary_in_dirs(bin, &dirs, cfg!(windows))
}

#[cfg(windows)]
fn is_windows_batch_script(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

fn build_pty_command(resolved_bin: &Path, args: &[String]) -> CommandBuilder {
    #[cfg(windows)]
    if is_windows_batch_script(resolved_bin) {
        let comspec = std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_string());
        let mut cmd = CommandBuilder::new(comspec);
        cmd.arg("/C");
        cmd.arg(resolved_bin);
        for arg in args {
            cmd.arg(arg);
        }
        return cmd;
    }
    let mut cmd = CommandBuilder::new(resolved_bin);
    for arg in args {
        cmd.arg(arg);
    }
    cmd
}

fn build_tokio_cli_command(
    bin: &str,
    iso_env: &BTreeMap<String, String>,
) -> Command {
    let resolved = resolve_binary_in_path(bin, iso_env.get("PATH").map(String::as_str))
        .unwrap_or_else(|| PathBuf::from(bin));
    #[cfg(windows)]
    if is_windows_batch_script(&resolved) {
        let comspec = iso_env
            .get("COMSPEC")
            .cloned()
            .or_else(|| std::env::var("COMSPEC").ok())
            .unwrap_or_else(|| "cmd.exe".to_string());
        let mut cmd = Command::new(comspec);
        cmd.arg("/C").arg(&resolved);
        return cmd;
    }
    Command::new(resolved)
}

pub(crate) fn validate_provider_cli_binary(
    provider: &AiProviderKind,
    raw: &str,
) -> Result<String, String> {
    let trimmed = validate_cli_binary(raw)?;
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains("..") {
        return Err(format!(
            "disallowed cli_binary '{trimmed}': path separators are not permitted (use bare binary name from PATH)"
        ));
    }
    let base = trimmed.to_ascii_lowercase();
    let base_stem = base
        .strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".cmd"))
        .or_else(|| base.strip_suffix(".bat"))
        .unwrap_or(&base);
    let allowed: &[&str] = match provider {
        AiProviderKind::Anthropic => &["claude"],
        AiProviderKind::OpenAi => &["codex"],
        AiProviderKind::Gemini => &["agy", "gemini"],
        AiProviderKind::Github => &["gh"],
        AiProviderKind::Gitlab => &["glab"],
        AiProviderKind::Custom(_) => &[
            "gh",
            "glab",
            "claude",
            "codex",
            "gemini",
            "agy",
            "bws",
            "op",
            "infisical",
            "vault",
            "bao",
        ],
    };
    if !allowed.contains(&base_stem) {
        return Err(format!(
            "disallowed cli_binary '{trimmed}' for provider '{}'",
            provider.display_name()
        ));
    }
    Ok(trimmed.to_string())
}

fn build_login_command(
    integration: &ProviderIntegration,
    req: &StartProviderLoginRequest,
) -> Result<Vec<String>, String> {
    match &integration.provider {
        AiProviderKind::Anthropic => {
            let bin = validate_provider_cli_binary(
                &integration.provider,
                integration.cli_binary.as_deref().unwrap_or("claude"),
            )?;
            let mut argv = vec![bin, "auth".into(), "login".into()];
            match req.mode.as_deref() {
                Some("console") => argv.push("--console".into()),
                Some("sso") => argv.push("--sso".into()),
                _ => argv.push("--claudeai".into()),
            }
            if let Some(raw_email) = req.email.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let safe_email = validate_login_email(raw_email)?;
                argv.push("--email".into());
                argv.push(safe_email);
            }
            Ok(argv)
        }
        AiProviderKind::OpenAi => {
            let bin = validate_provider_cli_binary(
                &integration.provider,
                integration.cli_binary.as_deref().unwrap_or("codex"),
            )?;
            let mut argv = vec![bin, "login".into()];
            if req.mode.as_deref() != Some("browser") {
                argv.push("--device-auth".into());
            }
            Ok(argv)
        }
        AiProviderKind::Gemini => {
            let bin = validate_provider_cli_binary(
                &integration.provider,
                integration.cli_binary.as_deref().unwrap_or("agy"),
            )?;
            if bin.to_ascii_lowercase().ends_with("gemini") {
                Ok(vec![bin, "auth".into(), "login".into()])
            } else {
                Ok(vec![bin])
            }
        }
        AiProviderKind::Github => {
            let bin = validate_provider_cli_binary(
                &integration.provider,
                integration.cli_binary.as_deref().unwrap_or("gh"),
            )?;
            let raw_host = req
                .hostname
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .unwrap_or_else(|| integration_hostname(integration));
            let host = validate_forge_hostname(&raw_host)?;
            let proto = if req.mode.as_deref() == Some("ssh") {
                "ssh"
            } else {
                "https"
            };
            Ok(vec![
                bin,
                "auth".into(),
                "login".into(),
                "--web".into(),
                "--hostname".into(),
                host,
                "--git-protocol".into(),
                proto.into(),
                "--insecure-storage".into(),
                "--skip-ssh-key".into(),
            ])
        }
        AiProviderKind::Gitlab => {
            let bin = validate_provider_cli_binary(
                &integration.provider,
                integration.cli_binary.as_deref().unwrap_or("glab"),
            )?;
            let raw_host = req
                .hostname
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .unwrap_or_else(|| integration_hostname(integration));
            let host = validate_forge_hostname(&raw_host)?;
            let mut argv = vec![
                bin,
                "auth".into(),
                "login".into(),
                "--hostname".into(),
                host.clone(),
                "--git-protocol".into(),
                "https".into(),
                "--api-protocol".into(),
                "https".into(),
                "--insecure-storage".into(),
                "--setup-git-credential-helper".into(),
                "--container-registry-domains".into(),
                format!("registry.{host}"),
            ];
            if req.mode.as_deref() == Some("device_auth") {
                argv.push("--device".into());
            } else {
                argv.push("--web".into());
            }
            Ok(argv)
        }
        AiProviderKind::Custom(name) => {
            let raw_bin = integration.cli_binary.as_deref().ok_or_else(|| {
                format!("custom provider '{name}' has no cli_binary; set one or use an API key")
            })?;
            let bin = validate_provider_cli_binary(&integration.provider, raw_bin)?;
            Ok(vec![bin, "login".into()])
        }
    }
}

struct CliAuthProbe {
    logged_in: bool,
    label: Option<String>,
    hint: Option<String>,
    extra_metadata: BTreeMap<String, String>,
}

struct GitTokenInfo {
    username: Option<String>,
    name: Option<String>,
    email: Option<String>,
}

enum GitTokenProbe {
    Valid(GitTokenInfo),
    Rejected(String),
    Unreachable,
}

pub(crate) fn normalize_hostname(raw: &str) -> String {
    raw.trim()
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .split('/')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// Security (RUN-R7-H2): Strictly validate a forge `hostname` before storing or passing to
/// `gh`/`glab` CLI flags (`--hostname`). Blocks leading `-` (CLI flag injection), whitespace,
/// control characters, and Windows `cmd.exe` / shell metacharacters (`&|<>^%!"'`;$()\`).
pub(crate) fn validate_forge_hostname(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("hostname cannot be empty".into());
    }
    if trimmed.chars().any(|c| {
        c.is_control()
            || c.is_whitespace()
            || matches!(
                c,
                '&' | '|' | '<' | '>' | '^' | '%' | '!' | '"' | '\'' | '`' | ';' | '$' | '(' | ')' | '\\'
            )
    }) {
        return Err(format!(
            "invalid hostname '{trimmed}': contains disallowed shell/control characters"
        ));
    }
    let norm = normalize_hostname(trimmed);
    if norm.is_empty() || norm.len() > 253 {
        return Err(format!("invalid hostname '{norm}'"));
    }
    if norm.starts_with('-') || norm.ends_with('-') || norm.starts_with('.') || norm.ends_with('.') {
        return Err(format!("invalid hostname '{norm}'"));
    }
    let (host_part, port_part) = match norm.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => (h, Some(p)),
        _ => (norm.as_str(), None),
    };
    if let Some(p) = port_part {
        let port_num: u16 = p
            .parse()
            .map_err(|_| format!("invalid hostname port '{p}' in '{norm}'"))?;
        if port_num == 0 {
            return Err(format!("invalid hostname port '0' in '{norm}'"));
        }
    }
    if host_part.is_empty()
        || host_part.starts_with('-')
        || host_part.ends_with('-')
        || host_part.starts_with('.')
        || host_part.ends_with('.')
        || !host_part
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
    {
        return Err(format!(
            "invalid hostname '{norm}': only ASCII letters, digits, '.', '-', and optional ':port' are allowed"
        ));
    }
    for label in host_part.split('.') {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
        {
            return Err(format!("invalid DNS label in hostname '{norm}'"));
        }
    }
    Ok(norm)
}

/// Security (RUN-R7-H2): Strictly validate an optional login `--email` argument before passing
/// to CLI login subprocesses (prevents BatBadBut `cmd.exe` injection and CLI option injection).
fn validate_login_email(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 254 || trimmed.starts_with('-') {
        return Err("invalid login email address".into());
    }
    if trimmed.chars().any(|c| {
        c.is_control()
            || c.is_whitespace()
            || matches!(
                c,
                '&' | '|' | '<' | '>' | '^' | '%' | '!' | '"' | '\'' | '`' | ';' | '$' | '(' | ')' | '\\' | '/'
            )
    }) {
        return Err("login email contains disallowed characters".into());
    }
    let Some((local, domain)) = trimmed.split_once('@') else {
        return Err("login email must contain '@'".into());
    };
    if local.is_empty() || domain.is_empty() || domain.contains('@') {
        return Err("invalid login email format".into());
    }
    validate_forge_hostname(domain)?;
    Ok(trimmed.to_string())
}

/// Security (RUN-R7-H3): Enforce strict `^https?://` scheme validation on OAuth browser URLs
/// before passing them to OS browser openers (`Start-Process`, `xdg-open`, `open`, `rundll32`).
fn validate_oauth_browser_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 4096 {
        return Err("OAuth browser URL is empty or too long".into());
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("OAuth browser URL contains disallowed whitespace or control characters".into());
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|e| format!("invalid OAuth browser URL: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!(
            "refusing non-HTTP(S) browser URL scheme '{}'",
            parsed.scheme()
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("embedded credentials are not permitted in OAuth browser URLs".into());
    }
    if parsed.host_str().map(|h| h.is_empty()).unwrap_or(true) {
        return Err("OAuth browser URL must include a host".into());
    }
    Ok(trimmed.to_string())
}

pub(crate) fn integration_hostname(integration: &ProviderIntegration) -> String {
    integration
        .metadata
        .get("hostname")
        .map(|s| normalize_hostname(s))
        .filter(|s| !s.is_empty())
        .or_else(|| integration.provider.default_hostname().map(String::from))
        .unwrap_or_else(|| "github.com".into())
}

/// Validate a Forge `api_base_url`: requires `https://` for non-loopback hosts,
/// permits `http://` only for loopback (`127.0.0.1` / `localhost` / `[::1]`), rejects embedded
/// credentials, and blocks cloud metadata / link-local IP addresses.
pub(crate) fn validate_forge_api_base_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|e| format!("invalid forge api_base_url '{trimmed}': {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("forge api_base_url must use https:// (or http:// on loopback)".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("forge api_base_url must not contain embedded credentials".into());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "forge api_base_url must include a host".to_string())?;
    let bare = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    let is_loopback = bare == "localhost"
        || bare.ends_with(".localhost")
        || bare
            .parse::<std::net::IpAddr>()
            .map(|ip| match ip {
                std::net::IpAddr::V4(v4) => v4.is_loopback(),
                std::net::IpAddr::V6(v6) => {
                    v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
                }
            })
            .unwrap_or(false);
    if parsed.scheme() == "http" && !is_loopback {
        return Err(format!(
            "forge api_base_url '{trimmed}' must use https:// for non-loopback hosts"
        ));
    }
    // Enforce metadata / link-local / NAT64 / unspecified IP blocks.
    crate::extensions::validate_outbound_http_url(trimmed, &[])?;
    Ok(trimmed.to_string())
}

pub(crate) fn git_api_base_url(integration: &ProviderIntegration) -> String {
    if let Some(explicit) = integration
        .metadata
        .get("api_base_url")
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
    {
        if let Ok(validated) = validate_forge_api_base_url(&explicit) {
            return validated;
        }
    }
    let host = integration_hostname(integration);
    match integration.provider {
        AiProviderKind::Github => {
            if host == "github.com" {
                "https://api.github.com".into()
            } else {
                format!("https://{host}/api/v3")
            }
        }
        AiProviderKind::Gitlab => format!("https://{host}/api/v4"),
        _ => format!("https://{host}"),
    }
}

async fn probe_git_token(integration: &ProviderIntegration, secret: &str) -> GitTokenProbe {
    let Ok(client) =
        crate::net_security::build_lan_http_client(std::time::Duration::from_secs(5), false)
    else {
        return GitTokenProbe::Unreachable;
    };

    if let Some(explicit) = integration
        .metadata
        .get("api_base_url")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        if validate_forge_api_base_url(explicit).is_err() {
            return GitTokenProbe::Unreachable;
        }
    }
    let api_base = git_api_base_url(integration);
    let (url, req) = match integration.provider {
        AiProviderKind::Github => {
            let url = format!("{api_base}/user");
            let r = client
                .get(&url)
                .header("Authorization", format!("Bearer {secret}"))
                .header("User-Agent", "metrodeck")
                .header("Accept", "application/vnd.github+json");
            (url, r)
        }
        AiProviderKind::Gitlab => {
            let url = format!("{api_base}/user");
            let r = client
                .get(&url)
                .header("PRIVATE-TOKEN", secret)
                .header("User-Agent", "metrodeck")
                .header("Accept", "application/json");
            (url, r)
        }
        _ => return GitTokenProbe::Unreachable,
    };

    let resp = match req.send().await {
        Ok(r) => r,
        Err(_) => return GitTokenProbe::Unreachable,
    };

    let status = resp.status();
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return GitTokenProbe::Rejected(format!(
            "{} rejected the token at {url} (HTTP {})",
            integration.provider.display_name(),
            status.as_u16()
        ));
    }
    if !status.is_success() {
        return GitTokenProbe::Unreachable;
    }

    let body: serde_json::Value = match resp.json().await {
        Ok(v) => v,
        Err(_) => {
            return GitTokenProbe::Valid(GitTokenInfo {
                username: None,
                name: None,
                email: None,
            })
        }
    };

    let username = body
        .get("login")
        .or_else(|| body.get("username"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let name = body
        .get("name")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let email = body
        .get("email")
        .or_else(|| body.get("public_email"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    GitTokenProbe::Valid(GitTokenInfo {
        username,
        name,
        email,
    })
}

fn remove_auth_files_preserving_transcripts(profile_root: &Path) {
    let explicit_files = [
        profile_root.join("vault.json"),
        profile_root.join("auth_url.txt"),
        profile_root.join("git").join("token"),
        profile_root.join("claude").join(".credentials.json"),
        profile_root.join("home").join(".claude").join(".credentials.json"),
        profile_root.join("codex").join("auth.json"),
        profile_root.join("home").join(".codex").join("auth.json"),
        profile_root.join("gemini").join("oauth_creds.json"),
        profile_root.join("home").join(".gemini").join("oauth_creds.json"),
        profile_root.join("home").join(".gemini").join("google_accounts.json"),
        profile_root
            .join("home")
            .join(".gemini")
            .join("antigravity-cli")
            .join("oauth_creds.json"),
        profile_root.join("gh").join("hosts.yml"),
        profile_root.join("home").join(".config").join("gh").join("hosts.yml"),
        profile_root.join("glab").join("config.yml"),
        profile_root
            .join("home")
            .join(".config")
            .join("glab-cli")
            .join("config.yml"),
    ];
    for f in explicit_files {
        let _ = std::fs::remove_file(f);
    }
    // Remove any remaining OAuth/token/credential files inside AGY/Gemini subdirs without touching
    // conversation transcripts (`brain`, `conversations`, `projects`, `sessions`, `annotations`).
    for dir in [
        profile_root.join("agy"),
        profile_root.join("gemini"),
        profile_root.join("home").join(".gemini"),
    ] {
        remove_auth_artifacts_in_dir(&dir);
    }
}

fn remove_auth_artifacts_in_dir(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if p.is_dir() {
            if matches!(
                name.as_str(),
                "brain" | "conversations" | "projects" | "sessions" | "annotations" | "logs"
            ) {
                continue;
            }
            remove_auth_artifacts_in_dir(&p);
        } else if p.is_file()
            && (name.contains("oauth")
                || name.contains("cred")
                || name.contains("token")
                || name.contains("auth"))
        {
            let _ = std::fs::remove_file(&p);
        }
    }
}

fn infer_account_label_from_profile_dir(
    provider: &AiProviderKind,
    profile_root: &Path,
) -> Option<String> {
    match provider {
        AiProviderKind::Anthropic => {
            for candidate in [
                profile_root.join("claude").join(".claude.json"),
                profile_root.join("home").join(".claude.json"),
            ] {
                let Ok(raw) = std::fs::read_to_string(&candidate) else {
                    continue;
                };
                let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw) else {
                    continue;
                };
                let Some(acct) = json.get("oauthAccount") else {
                    continue;
                };
                let email = acct
                    .get("emailAddress")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let org = acct
                    .get("organizationName")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                match (email, org) {
                    (Some(e), Some(o)) => return Some(format!("{e} ({o})")),
                    (Some(e), None) => return Some(e.to_string()),
                    _ => {}
                }
            }
            None
        }
        AiProviderKind::Github => {
            for candidate in [
                profile_root.join("gh").join("hosts.yml"),
                profile_root.join("home").join(".config").join("gh").join("hosts.yml"),
            ] {
                if let Some(user) = extract_yaml_user_field(&candidate) {
                    return Some(format!("@{user}"));
                }
            }
            None
        }
        AiProviderKind::Gitlab => {
            for candidate in [
                profile_root.join("glab").join("config.yml"),
                profile_root
                    .join("home")
                    .join(".config")
                    .join("glab-cli")
                    .join("config.yml"),
            ] {
                if let Some(user) = extract_yaml_user_field(&candidate) {
                    return Some(format!("@{user}"));
                }
            }
            None
        }
        AiProviderKind::Gemini => {
            for candidate in [
                profile_root
                    .join("home")
                    .join(".gemini")
                    .join("antigravity-cli")
                    .join("antigravity-oauth-token"),
                profile_root.join("agy").join("antigravity-oauth-token"),
                profile_root.join("home").join(".gemini").join("google_accounts.json"),
                profile_root.join("gemini").join("google_accounts.json"),
            ] {
                let Ok(raw) = std::fs::read_to_string(&candidate) else {
                    continue;
                };
                let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw) else {
                    continue;
                };
                if let Some(email) = json
                    .get("id_token_email")
                    .and_then(|v| v.as_str())
                    .or_else(|| json.get("email").and_then(|v| v.as_str()))
                    .or_else(|| json.get("active").and_then(|v| v.as_str()))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(email.to_string());
                }
            }
            None
        }
        AiProviderKind::OpenAi => {
            for candidate in [
                profile_root.join("codex").join("auth.json"),
                profile_root.join("home").join(".codex").join("auth.json"),
            ] {
                let Ok(raw) = std::fs::read_to_string(&candidate) else {
                    continue;
                };
                let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw) else {
                    continue;
                };
                let email = json
                    .get("email")
                    .and_then(|v| v.as_str())
                    .or_else(|| json.pointer("/user/email").and_then(|v| v.as_str()))
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(e) = email {
                    return Some(e.to_string());
                }
            }
            None
        }
        _ => None,
    }
}

fn extract_yaml_user_field(path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("user:") {
            let val = rest.trim().trim_matches('"').trim_matches('\'').trim();
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

fn has_agy_saved_credentials(profile_root: &Path) -> bool {
    let gemini_dir = profile_root.join("home").join(".gemini");
    has_auth_artifact(&gemini_dir)
        || has_auth_artifact(&profile_root.join("agy"))
        || has_auth_artifact(&profile_root.join("gemini"))
}

fn has_auth_artifact(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() {
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_lowercase();
            if name.contains("oauth")
                || name.contains("cred")
                || name.contains("token")
                || name.contains("auth")
            {
                return true;
            }
        } else if p.is_dir() && has_auth_artifact(&p) {
            return true;
        }
    }
    false
}

async fn probe_isolated_cli_auth(
    integration: &ProviderIntegration,
    profile_root: &Path,
    iso_env: &BTreeMap<String, String>,
) -> Result<CliAuthProbe, String> {
    match &integration.provider {
        AiProviderKind::Anthropic => {
            let bin = validate_provider_cli_binary(
                &integration.provider,
                integration.cli_binary.as_deref().unwrap_or("claude"),
            )?;
            let out = build_tokio_cli_command(&bin, iso_env)
                .args(["auth", "status", "--json"])
                .env_clear()
                .envs(iso_env)
                .current_dir(profile_root)
                .output()
                .await
                .map_err(|e| format!("run `{bin} auth status --json`: {e}"))?;
            let text = String::from_utf8_lossy(&out.stdout);
            if let Some(json_slice) = extract_json_object(&text) {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(json_slice) {
                    let logged_in = v.get("loggedIn").and_then(|b| b.as_bool()).unwrap_or(false);
                    let email = v.get("email").and_then(|s| s.as_str()).map(String::from);
                    let org = v.get("orgName").and_then(|s| s.as_str()).map(String::from);
                    let auth_method = v
                        .get("authMethod")
                        .and_then(|s| s.as_str())
                        .map(|m| format!("OAuth ({m})"));
                    let label = match (email, org) {
                        (Some(e), Some(o)) if !o.is_empty() => Some(format!("{e} ({o})")),
                        (Some(e), _) => Some(e),
                        (None, Some(o)) => Some(o),
                        _ => None,
                    };
                    return Ok(CliAuthProbe {
                        logged_in,
                        label,
                        hint: auth_method,
                        extra_metadata: BTreeMap::new(),
                    });
                }
            }
            Ok(CliAuthProbe {
                logged_in: out.status.success(),
                label: None,
                hint: Some("OAuth".into()),
                extra_metadata: BTreeMap::new(),
            })
        }
        AiProviderKind::OpenAi => {
            let bin = validate_provider_cli_binary(
                &integration.provider,
                integration.cli_binary.as_deref().unwrap_or("codex"),
            )?;
            let out = build_tokio_cli_command(&bin, iso_env)
                .args(["login", "status"])
                .env_clear()
                .envs(iso_env)
                .current_dir(profile_root)
                .output()
                .await
                .map_err(|e| format!("run `{bin} login status`: {e}"))?;
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            let logged_in = out.status.success()
                && !combined.to_lowercase().contains("not logged in");
            let label = combined
                .lines()
                .find(|l| l.to_lowercase().contains("logged in"))
                .map(|l| l.trim().to_string());
            Ok(CliAuthProbe {
                logged_in,
                label,
                hint: Some("OAuth".into()),
                extra_metadata: BTreeMap::new(),
            })
        }
        AiProviderKind::Github => {
            let bin = validate_provider_cli_binary(
                &integration.provider,
                integration.cli_binary.as_deref().unwrap_or("gh"),
            )?;
            let host = validate_forge_hostname(&integration_hostname(integration))?;
            let out = build_tokio_cli_command(&bin, iso_env)
                .args(["auth", "status", "--hostname", &host])
                .env_clear()
                .envs(iso_env)
                .current_dir(profile_root)
                .output()
                .await
                .map_err(|e| format!("run `{bin} auth status`: {e}"))?;
            let logged_in = out.status.success();
            let mut extra = BTreeMap::new();
            let mut label = None;
            if logged_in {
                if let Ok(user_out) = build_tokio_cli_command(&bin, iso_env)
                    .args(["api", "--hostname", &host, "user"])
                    .env_clear()
                    .envs(iso_env)
                    .current_dir(profile_root)
                    .output()
                    .await
                {
                    if user_out.status.success() {
                        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&user_out.stdout)
                        {
                            let login = v
                                .get("login")
                                .and_then(|s| s.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(String::from);
                            let name = v
                                .get("name")
                                .and_then(|s| s.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(String::from);
                            let email = v
                                .get("email")
                                .and_then(|s| s.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(String::from);
                            if let Some(ref u) = login {
                                extra.insert("git_username".into(), u.clone());
                                label = Some(match &name {
                                    Some(n) if n != u => format!("@{u} ({n})"),
                                    _ => format!("@{u}"),
                                });
                            }
                            if let Some(n) = name {
                                extra.insert("git_user_name".into(), n);
                            }
                            if let Some(e) = email {
                                if let Ok(valid_email) =
                                    crate::git_signing::validate_git_user_email(&e)
                                {
                                    extra.insert("git_user_email".into(), valid_email);
                                }
                            }
                        }
                    }
                }
            }
            Ok(CliAuthProbe {
                logged_in,
                label: label.or_else(|| if logged_in { Some(host.clone()) } else { None }),
                hint: if logged_in {
                    Some(format!("gh OAuth ({host})"))
                } else {
                    None
                },
                extra_metadata: extra,
            })
        }
        AiProviderKind::Gitlab => {
            let bin = validate_provider_cli_binary(
                &integration.provider,
                integration.cli_binary.as_deref().unwrap_or("glab"),
            )?;
            let host = validate_forge_hostname(&integration_hostname(integration))?;
            let out = build_tokio_cli_command(&bin, iso_env)
                .args(["auth", "status", "--hostname", &host])
                .env_clear()
                .envs(iso_env)
                .current_dir(profile_root)
                .output()
                .await
                .map_err(|e| format!("run `{bin} auth status`: {e}"))?;
            let logged_in = out.status.success();
            let mut extra = BTreeMap::new();
            let mut label = None;
            if logged_in {
                if let Ok(user_out) = build_tokio_cli_command(&bin, iso_env)
                    .args(["api", "--hostname", &host, "user"])
                    .env_clear()
                    .envs(iso_env)
                    .current_dir(profile_root)
                    .output()
                    .await
                {
                    if user_out.status.success() {
                        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&user_out.stdout)
                        {
                            let username = v
                                .get("username")
                                .and_then(|s| s.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(String::from);
                            let name = v
                                .get("name")
                                .and_then(|s| s.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(String::from);
                            let email = v
                                .get("email")
                                .or_else(|| v.get("public_email"))
                                .and_then(|s| s.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(String::from);
                            if let Some(ref u) = username {
                                extra.insert("git_username".into(), u.clone());
                                label = Some(match &name {
                                    Some(n) if n != u => format!("@{u} ({n})"),
                                    _ => format!("@{u}"),
                                });
                            }
                            if let Some(n) = name {
                                extra.insert("git_user_name".into(), n);
                            }
                            if let Some(e) = email {
                                if let Ok(valid_email) =
                                    crate::git_signing::validate_git_user_email(&e)
                                {
                                    extra.insert("git_user_email".into(), valid_email);
                                }
                            }
                        }
                    }
                }
            }
            Ok(CliAuthProbe {
                logged_in,
                label: label.or_else(|| if logged_in { Some(host.clone()) } else { None }),
                hint: if logged_in {
                    Some(format!("glab OAuth ({host})"))
                } else {
                    None
                },
                extra_metadata: extra,
            })
        }
        AiProviderKind::Gemini | AiProviderKind::Custom(_) => {
            let has_files = has_agy_saved_credentials(profile_root)
                || dir_has_any_file(&profile_root.join("agy"))
                || dir_has_any_file(&profile_root.join("gemini"))
                || dir_has_any_file(&profile_root.join("home").join(".gemini"));
            let email = if has_files {
                find_email_in_dir(&profile_root.join("home").join(".gemini"))
                    .or_else(|| find_email_in_dir(&profile_root.join("agy")))
                    .or_else(|| find_email_in_dir(&profile_root.join("gemini")))
            } else {
                None
            };
            Ok(CliAuthProbe {
                logged_in: has_files,
                label: email.or_else(|| {
                    if has_files {
                        Some("Google Account".into())
                    } else {
                        None
                    }
                }),
                hint: if has_files {
                    Some("OAuth".into())
                } else {
                    None
                },
                extra_metadata: BTreeMap::new(),
            })
        }
    }
}

async fn run_isolated_cli_logout(
    integration: &ProviderIntegration,
    profile_root: &Path,
    iso_env: &BTreeMap<String, String>,
) {
    let argv: Option<Vec<String>> = match &integration.provider {
        AiProviderKind::Anthropic => validate_provider_cli_binary(
            &integration.provider,
            integration.cli_binary.as_deref().unwrap_or("claude"),
        )
        .ok()
        .map(|bin| vec![bin, "auth".into(), "logout".into()]),
        AiProviderKind::OpenAi => validate_provider_cli_binary(
            &integration.provider,
            integration.cli_binary.as_deref().unwrap_or("codex"),
        )
        .ok()
        .map(|bin| vec![bin, "logout".into()]),
        AiProviderKind::Github => validate_provider_cli_binary(
            &integration.provider,
            integration.cli_binary.as_deref().unwrap_or("gh"),
        )
        .ok()
        .and_then(|bin| {
            let host = validate_forge_hostname(&integration_hostname(integration)).ok()?;
            Some(vec![
                bin,
                "auth".into(),
                "logout".into(),
                "--hostname".into(),
                host,
            ])
        }),
        AiProviderKind::Gitlab => validate_provider_cli_binary(
            &integration.provider,
            integration.cli_binary.as_deref().unwrap_or("glab"),
        )
        .ok()
        .and_then(|bin| {
            let host = validate_forge_hostname(&integration_hostname(integration)).ok()?;
            Some(vec![
                bin,
                "auth".into(),
                "logout".into(),
                "--hostname".into(),
                host,
            ])
        }),
        _ => None,
    };

    if let Some(parts) = argv {
        let _ = build_tokio_cli_command(&parts[0], iso_env)
            .args(&parts[1..])
            .env_clear()
            .envs(iso_env)
            .current_dir(profile_root)
            .output()
            .await;
    }
}

fn read_vault_secret(profile_root: &Path) -> Option<StoredVaultSecret> {
    let raw = std::fs::read_to_string(profile_root.join("vault.json")).ok()?;
    serde_json::from_str(&raw).ok()
}

fn mask_secret(secret: &str) -> String {
    let chars: Vec<char> = secret.chars().collect();
    if chars.len() <= 8 {
        return "••••••••".into();
    }
    let prefix: String = chars[..4].iter().collect();
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    format!("{prefix}•••{suffix}")
}

fn sanitize_id(id: &str) -> String {
    let clean: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if clean.is_empty() {
        "default".into()
    } else {
        clean
    }
}

fn ensure_private_dir(path: &Path) -> std::io::Result<()> {
    // Security (OPS-07): Tighten permissions (0700) on every newly created intermediate
    // parent directory as well as the leaf directory.
    let mut missing = Vec::new();
    let mut cur = path;
    while !cur.exists() {
        missing.push(cur.to_path_buf());
        match cur.parent() {
            Some(p) if !p.as_os_str().is_empty() => cur = p,
            _ => break,
        }
    }
    missing.reverse();
    for dir in &missing {
        std::fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
    }
    if missing.is_empty() {
        std::fs::create_dir_all(path)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// Ensure `path` and every intermediate parent directory from `root` down to `path`
/// exist and carry mode `0700` (including pre-existing intermediate dirs like `_git_bundles`).
fn ensure_private_dir_under(root: &Path, path: &Path) -> std::io::Result<()> {
    ensure_private_dir(root)?;
    ensure_private_dir(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(rel) = path.strip_prefix(root) {
            let mut cur = root.to_path_buf();
            let _ = std::fs::set_permissions(&cur, std::fs::Permissions::from_mode(0o700));
            for comp in rel.components() {
                if let std::path::Component::Normal(part) = comp {
                    cur.push(part);
                    let _ = std::fs::set_permissions(&cur, std::fs::Permissions::from_mode(0o700));
                }
            }
        }
    }
    Ok(())
}

fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn dir_has_any_file(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() {
            return true;
        }
        if p.is_dir() && dir_has_any_file(&p) {
            return true;
        }
    }
    false
}

fn find_email_in_dir(dir: &Path) -> Option<String> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(found) = find_email_in_dir(&p) {
                return Some(found);
            }
        } else if p.is_file() {
            if let Ok(raw) = std::fs::read_to_string(&p) {
                if raw.len() <= 65_536 {
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                        if let Some(email) = find_email_in_json(&val) {
                            return Some(email);
                        }
                    }
                }
            }
        }
    }
    None
}

fn find_email_in_json(val: &serde_json::Value) -> Option<String> {
    match val {
        serde_json::Value::Object(map) => {
            for (k, v) in map {
                if k.to_lowercase().contains("email") {
                    if let Some(s) = v.as_str() {
                        if s.contains('@') {
                            return Some(s.to_string());
                        }
                    }
                }
                if let Some(found) = find_email_in_json(v) {
                    return Some(found);
                }
            }
            None
        }
        serde_json::Value::Array(arr) => {
            for item in arr {
                if let Some(found) = find_email_in_json(item) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

fn extract_json_object(s: &str) -> Option<&str> {
    let start = s.find('{')?;
    let end = s.rfind('}')?;
    if end >= start {
        Some(&s[start..=end])
    } else {
        None
    }
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                let _ = chars.next();
                for ch in chars.by_ref() {
                    if ('@'..='~').contains(&ch) {
                        break;
                    }
                }
            }
        } else if c != '\r' {
            out.push(c);
        }
    }
    out
}

fn extract_https_url(line: &str) -> Option<String> {
    for token in line.split_whitespace() {
        let trimmed = token.trim_matches(|c: char| {
            matches!(c, '(' | ')' | '<' | '>' | '"' | '\'' | ',' | '.')
        });
        if trimmed.starts_with("https://")
            || trimmed.starts_with("http://localhost")
            || trimmed.starts_with("http://127.0.0.1")
        {
            return Some(trimmed.to_string());
        }
    }
    None
}

fn extract_device_code(line: &str) -> Option<String> {
    // Handle explicit "one-time code: X5P53YR5" (e.g. GitLab --device & GitHub --web)
    let lower = line.to_ascii_lowercase();
    if let Some(pos) = lower.find("one-time code:") {
        let rest = line[pos + "one-time code:".len()..].trim();
        if let Some(tok) = rest.split_whitespace().next() {
            let t = tok.trim_matches(|c: char| {
                matches!(c, '(' | ')' | '[' | ']' | '"' | '\'' | ',' | '.' | ':')
            });
            if (6..=12).contains(&t.len())
                && t.chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '-')
            {
                return Some(t.to_string());
            }
        }
    }

    for token in line.split_whitespace() {
        let t = token.trim_matches(|c: char| {
            matches!(c, '(' | ')' | '[' | ']' | '"' | '\'' | ',' | '.' | ':')
        });
        if let Some((left, right)) = t.split_once('-') {
            if (3..=5).contains(&left.len())
                && (3..=5).contains(&right.len())
                && left
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
                && right
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            {
                return Some(t.to_string());
            }
        }
    }
    None
}

/// Derive a clean, deterministic external secret vault key name for a provider integration
/// (e.g., `AE_GITHUB_PAT`, `AE_ANTHROPIC_API_KEY`, or `AE_GITHUB_INT_GITHUB_ABCD_PAT` for extra slots).
pub fn canonical_integration_vault_key(integration: &ProviderIntegration) -> String {
    let prov = integration.provider.as_str().to_ascii_uppercase();
    let suffix = if integration.provider.is_git_provider() {
        "PAT"
    } else {
        "API_KEY"
    };
    let is_builtin = matches!(
        integration.id.as_str(),
        "int_github" | "int_gitlab" | "int_anthropic" | "int_gemini" | "int_openai"
    );
    if is_builtin {
        format!("AE_{prov}_{suffix}")
    } else {
        let slug: String = integration
            .account_label
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&integration.id)
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_uppercase()
                } else {
                    '_'
                }
            })
            .collect();
        let trimmed = slug.trim_matches('_');
        let short: String = trimmed.chars().take(24).collect();
        if short.is_empty() {
            format!("AE_{prov}_{suffix}")
        } else {
            format!("AE_{prov}_{short}_{suffix}")
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct InternalGitCredentialRequest {
    pub integration_id: String,
    pub host: String,
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// `POST /api/v1/internal/git-credential` — JIT Git credential broker for zero-disk
/// external-vault integrations (`bws://`, `bw://`, `op://`, `vault://`, `infisical://`).
///
/// Authenticated strictly by the daemon's per-boot in-memory `X-AE-Broker-Token` and
/// scoped to the integration's configured forge hostname so rogue hosts never receive tokens.
pub async fn api_internal_git_credential(
    State(state): State<crate::state::AppState>,
    headers: HeaderMap,
    Json(req): Json<InternalGitCredentialRequest>,
) -> Result<String, (StatusCode, String)> {
    let provided = headers
        .get("x-ae-broker-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    state
        .integrations
        .verify_git_broker_token(provided, &req.integration_id)?;

    let integration = state
        .integrations
        .get(&req.integration_id)
        .map_err(|e| (StatusCode::NOT_FOUND, e))?;
    if !integration.provider.is_git_provider() || integration.status != IntegrationStatus::Connected
    {
        return Err((
            StatusCode::FORBIDDEN,
            "integration is not a connected Git provider".into(),
        ));
    }

    let expected_host = integration
        .metadata
        .get("hostname")
        .map(|h| normalize_hostname(h))
        .filter(|h| !h.is_empty())
        .or_else(|| integration.provider.default_hostname().map(String::from))
        .unwrap_or_default();
    let requested_host = normalize_hostname(&req.host);
    let requested_bare = requested_host.split(':').next().unwrap_or("");
    let expected_bare = expected_host.split(':').next().unwrap_or("");
    if expected_bare.is_empty() || requested_bare != expected_bare {
        return Err((
            StatusCode::FORBIDDEN,
            format!("host '{requested_host}' does not match integration host '{expected_host}'"),
        ));
    }

    let secret = state
        .integrations
        .resolve_secret_async(Some(&state), &integration.id, false)
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, format!("vault lookup failed: {e}")))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "no token available".into()))?;

    let username = match integration.provider {
        AiProviderKind::Gitlab => "oauth2",
        _ => "x-access-token",
    };
    Ok(format!("username={username}\npassword={secret}\n"))
}

fn jwt_exp_unix_secs(token: &str) -> Option<i64> {
    use base64::Engine as _;
    let payload_b64 = token.split('.').nth(1)?;
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload_b64)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(payload_b64))
        .ok()?;
    let val: serde_json::Value = serde_json::from_slice(&decoded).ok()?;
    val.get("exp").and_then(|v| v.as_i64())
}

/// Inspect saved isolated OAuth credential files on disk and return an expiry/revocation reason
/// when the account's login is definitively expired or signed out.
pub(crate) fn inspect_oauth_login_expiry(
    provider: &AiProviderKind,
    profile_root: &Path,
) -> Option<String> {
    if !profile_root.is_dir() {
        return None;
    }
    let now_ms = Utc::now().timestamp_millis();
    let now_secs = Utc::now().timestamp();

    match provider {
        AiProviderKind::Anthropic => {
            let candidates = [
                profile_root.join("claude").join(".credentials.json"),
                profile_root.join("home").join(".claude").join(".credentials.json"),
            ];
            let Some(path) = candidates.into_iter().find(|p| p.is_file()) else {
                // On Windows and macOS, Claude Code can store OAuth sessions in OS Credential
                // Manager / Keychain rather than `.credentials.json`, so an absent file is not
                // definitive proof of sign-out once `claude auth status --json` succeeded.
                #[cfg(any(target_os = "windows", target_os = "macos"))]
                {
                    return None;
                }
                #[cfg(not(any(target_os = "windows", target_os = "macos")))]
                {
                    return Some("OAuth credentials missing — sign in again".into());
                }
            };
            let raw = std::fs::read_to_string(&path).ok()?;
            let doc: serde_json::Value = serde_json::from_str(&raw).ok()?;
            let Some(oauth) = doc.get("claudeAiOauth") else {
                return Some("OAuth session missing — sign in again".into());
            };
            let access = oauth
                .get("accessToken")
                .and_then(|s| s.as_str())
                .map(str::trim)
                .unwrap_or("");
            let refresh = oauth
                .get("refreshToken")
                .and_then(|s| s.as_str())
                .map(str::trim)
                .unwrap_or("");
            let expires_at = oauth.get("expiresAt").and_then(|v| v.as_i64()).unwrap_or(0);
            let refresh_expires_at = oauth
                .get("refreshTokenExpiresAt")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);

            if access.is_empty() && refresh.is_empty() {
                return Some("OAuth login signed out or revoked — sign in again".into());
            }
            if refresh_expires_at > 0 && refresh_expires_at <= now_ms {
                return Some("OAuth refresh token expired — sign in again".into());
            }
            if expires_at > 0 && expires_at <= now_ms && refresh.is_empty() {
                return Some("OAuth access token expired — sign in again".into());
            }
            if access.is_empty() && expires_at == 0 {
                return Some("OAuth session expired — sign in again".into());
            }
            None
        }
        AiProviderKind::Gemini => {
            let candidates = [
                profile_root
                    .join("home")
                    .join(".gemini")
                    .join("antigravity-cli")
                    .join("antigravity-oauth-token"),
                profile_root.join("agy").join("antigravity-oauth-token"),
                profile_root.join("gemini").join("antigravity-oauth-token"),
                profile_root.join("gemini").join("oauth_creds.json"),
            ];
            let Some(path) = candidates.into_iter().find(|p| p.is_file()) else {
                return Some("OAuth credentials missing — sign in again".into());
            };
            let raw = std::fs::read_to_string(&path).ok()?;
            let doc: serde_json::Value = serde_json::from_str(&raw).ok()?;
            let tok = doc.get("token").unwrap_or(&doc);
            let access = tok
                .get("access_token")
                .and_then(|s| s.as_str())
                .map(str::trim)
                .unwrap_or("");
            let refresh = tok
                .get("refresh_token")
                .and_then(|s| s.as_str())
                .map(str::trim)
                .unwrap_or("");
            if access.is_empty() && refresh.is_empty() {
                return Some("OAuth login signed out — sign in again".into());
            }
            let expired_access = tok
                .get("expiry")
                .and_then(|s| s.as_str())
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.timestamp() <= now_secs)
                .or_else(|| {
                    tok.get("expiry_date")
                        .and_then(|v| v.as_i64())
                        .map(|ms| ms > 0 && ms <= now_ms)
                })
                .unwrap_or(false);
            if expired_access && refresh.is_empty() {
                return Some("OAuth token expired — sign in again".into());
            }
            None
        }
        AiProviderKind::OpenAi => {
            let candidates = [
                profile_root.join("codex").join("auth.json"),
                profile_root.join("home").join(".codex").join("auth.json"),
            ];
            let Some(path) = candidates.into_iter().find(|p| p.is_file()) else {
                return Some("Codex login missing — sign in again".into());
            };
            let raw = std::fs::read_to_string(&path).ok()?;
            let doc: serde_json::Value = serde_json::from_str(&raw).ok()?;
            let api_key = doc
                .get("OPENAI_API_KEY")
                .and_then(|s| s.as_str())
                .map(str::trim)
                .unwrap_or("");
            if !api_key.is_empty() {
                return None;
            }
            let tokens = doc.get("tokens").unwrap_or(&doc);
            let access = tokens
                .get("access_token")
                .and_then(|s| s.as_str())
                .map(str::trim)
                .unwrap_or("");
            let refresh = tokens
                .get("refresh_token")
                .and_then(|s| s.as_str())
                .map(str::trim)
                .unwrap_or("");
            if access.is_empty() && refresh.is_empty() {
                return Some("Codex login signed out — sign in again".into());
            }
            if refresh.is_empty() {
                if let Some(exp) = jwt_exp_unix_secs(access) {
                    if exp <= now_secs {
                        return Some("Codex OAuth token expired — sign in again".into());
                    }
                }
            }
            None
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn windows_cli_resolution_finds_exe_and_cmd_in_user_toolchain_dirs() {
        let tmp = std::env::temp_dir().join(format!(
            "md-win-cli-resolve-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let user_home = tmp.join("user");
        let local_bin = user_home.join(".local").join("bin");
        let appdata = tmp.join("appdata");
        let npm_bin = appdata.join("npm");
        let local_appdata = tmp.join("localappdata");
        let winget_links = local_appdata.join("Microsoft").join("WinGet").join("Links");
        std::fs::create_dir_all(&local_bin).unwrap();
        std::fs::create_dir_all(&npm_bin).unwrap();
        std::fs::create_dir_all(&winget_links).unwrap();

        let claude_exe = local_bin.join("claude.exe");
        let codex_cmd = npm_bin.join("codex.cmd");
        let gh_exe = winget_links.join("gh.exe");
        std::fs::write(&claude_exe, b"stub").unwrap();
        std::fs::write(&codex_cmd, b"@echo off\r\n").unwrap();
        std::fs::write(&gh_exe, b"stub").unwrap();

        let dirs = super::collect_user_cli_dirs(
            Some(&user_home),
            Some(&appdata),
            Some(&local_appdata),
        );
        assert_eq!(
            super::resolve_binary_in_dirs("claude", &dirs, true),
            Some(claude_exe)
        );
        assert_eq!(
            super::resolve_binary_in_dirs("codex", &dirs, true),
            Some(codex_cmd)
        );
        assert_eq!(
            super::resolve_binary_in_dirs("gh", &dirs, true),
            Some(gh_exe)
        );
        // Unix mode must require exact filename (no `.exe` match).
        assert_eq!(super::resolve_binary_in_dirs("claude", &dirs, false), None);

        // Prepending a shim dir preserves platform PATH semantics without duplicates.
        let shim_dir = tmp.join("shim");
        let combined = super::prepend_dir_to_path_env(&shim_dir, &local_bin.to_string_lossy());
        let parsed: Vec<std::path::PathBuf> = std::env::split_paths(&combined).collect();
        assert_eq!(parsed, vec![shim_dir.clone(), local_bin.clone()]);
        let deduped = super::prepend_dir_to_path_env(&shim_dir, &combined);
        let parsed2: Vec<std::path::PathBuf> = std::env::split_paths(&deduped).collect();
        assert_eq!(parsed2, vec![shim_dir, local_bin]);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Claude Code on macOS saves its login in the Keychain. Under the isolated HOME macOS must
    /// still find the user's login keychain, or `claude auth login` fails with
    /// "A default keychain could not be found".
    #[cfg(target_os = "macos")]
    #[test]
    fn isolated_cli_home_still_resolves_the_macos_login_keychain() {
        let real_home = std::path::PathBuf::from(std::env::var("HOME").unwrap());
        if !real_home.join("Library/Keychains").is_dir() {
            return; // CI user without a keychain folder
        }
        let iso = std::env::temp_dir().join(format!("md-keychain-{}", uuid::Uuid::now_v7().simple()));
        let home = iso.join("home");
        std::fs::create_dir_all(&home).unwrap();
        super::link_macos_keychains(&home, &real_home);
        super::link_macos_keychains(&home, &real_home); // idempotent
        assert_eq!(
            std::fs::read_link(home.join("Library/Keychains")).unwrap(),
            real_home.join("Library/Keychains")
        );
        let has_default = std::process::Command::new("/usr/bin/security")
            .arg("default-keychain")
            .env_clear()
            .env("HOME", &home)
            .env("PATH", "/usr/bin:/bin")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        let real_has_default = std::process::Command::new("/usr/bin/security")
            .arg("default-keychain")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if real_has_default {
            assert!(has_default, "isolated HOME must resolve the login keychain");
        }
        // A real directory there is never replaced.
        let home2 = iso.join("home2");
        std::fs::create_dir_all(home2.join("Library/Keychains")).unwrap();
        super::link_macos_keychains(&home2, &real_home);
        assert!(std::fs::read_link(home2.join("Library/Keychains")).is_err());
        let _ = std::fs::remove_dir_all(&iso);
    }

    use super::*;

    #[test]
    fn extracts_oauth_urls_and_device_codes() {
        let line =
            "Please open https://claude.ai/oauth/authorize?code=123 and enter code ABCD-1234.";
        assert_eq!(
            extract_https_url(line).as_deref(),
            Some("https://claude.ai/oauth/authorize?code=123")
        );
        assert_eq!(extract_device_code(line).as_deref(), Some("ABCD-1234"));
    }

    #[test]
    fn masks_secret_without_leaking_middle() {
        assert_eq!(mask_secret("sk-ant-api03-secretvalue-9f2a"), "sk-a•••9f2a");
        assert_eq!(mask_secret("short"), "••••••••");
    }

    #[test]
    fn infers_account_labels_from_restored_oauth_profile_files() {
        let dir = std::env::temp_dir().join(format!("ae-intg-label-{}", Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("claude")).unwrap();
        std::fs::create_dir_all(dir.join("gh")).unwrap();
        std::fs::create_dir_all(dir.join("home").join(".gemini").join("antigravity-cli")).unwrap();
        std::fs::write(
            dir.join("claude").join(".claude.json"),
            r#"{"oauthAccount":{"emailAddress":"alice@example.com","organizationName":"alice@example.com's Organization"}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("gh").join("hosts.yml"),
            "github.com:\n    user: octocat\n    git_protocol: https\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("home")
                .join(".gemini")
                .join("antigravity-cli")
                .join("antigravity-oauth-token"),
            r#"{"auth_method":"oauth","id_token_email":"alice@example.com"}"#,
        )
        .unwrap();

        assert_eq!(
            infer_account_label_from_profile_dir(&AiProviderKind::Anthropic, &dir).as_deref(),
            Some("alice@example.com (alice@example.com's Organization)")
        );
        assert_eq!(
            infer_account_label_from_profile_dir(&AiProviderKind::Github, &dir).as_deref(),
            Some("@octocat")
        );
        assert_eq!(
            infer_account_label_from_profile_dir(&AiProviderKind::Gemini, &dir).as_deref(),
            Some("alice@example.com")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_expired_and_revoked_claude_oauth_credentials() {
        let dir = std::env::temp_dir().join(format!("ae-intg-exp-{}", Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("claude")).unwrap();

        // Revoked / cleared tokens (accessToken="", refreshToken="", expiresAt=0)
        std::fs::write(
            dir.join("claude").join(".credentials.json"),
            r#"{"claudeAiOauth":{"accessToken":"","refreshToken":"","expiresAt":0}}"#,
        )
        .unwrap();
        assert!(inspect_oauth_login_expiry(&AiProviderKind::Anthropic, &dir).is_some());

        // Valid future tokens
        let future_ms = (Utc::now() + chrono::Duration::hours(4)).timestamp_millis();
        std::fs::write(
            dir.join("claude").join(".credentials.json"),
            format!(
                r#"{{"claudeAiOauth":{{"accessToken":"tok-abc","refreshToken":"ref-xyz","expiresAt":{future_ms}}}}}"#
            ),
        )
        .unwrap();
        assert!(inspect_oauth_login_expiry(&AiProviderKind::Anthropic, &dir).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn loopback_callback_relay_validates_port_and_blocks_ssrf() {
        let auth_url = "https://claude.ai/oauth/authorize?client_id=abc&redirect_uri=http%3A%2F%2Flocalhost%3A40011%2Fcallback&state=st1";
        let target = extract_loopback_callback_target(auth_url).expect("should parse redirect_uri");
        assert_eq!(target, (40011, "/callback".to_string()));

        // Matching localhost callback is accepted and normalized to 127.0.0.1
        let ok = parse_matching_loopback_callback(
            "http://localhost:40011/callback?code=xyz&state=st1",
            target.0,
            &target.1,
        );
        assert_eq!(
            ok,
            Some((40011, "http://127.0.0.1:40011/callback?code=xyz&state=st1".to_string()))
        );

        // Wrong port rejected
        assert!(parse_matching_loopback_callback(
            "http://localhost:8420/callback?code=xyz",
            target.0,
            &target.1,
        )
        .is_none());

        // Non-loopback host SSRF rejected
        assert!(parse_matching_loopback_callback(
            "http://169.254.169.254:40011/callback?code=xyz",
            target.0,
            &target.1,
        )
        .is_none());
    }

    #[tokio::test]
    async fn send_login_input_relays_oauth_callback_to_real_ipv4_listener() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let store = Store::open_in_memory().unwrap();
        let dir = std::env::temp_dir().join(format!("ae-oauth-v4-{}", Uuid::new_v4()));
        let mgr = IntegrationManager::new(store, dir.clone());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let (req_tx, req_rx) = tokio::sync::oneshot::channel::<String>();
        let server_task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let _ = req_tx.send(req);
            let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK";
            stream.write_all(resp.as_bytes()).await.unwrap();
            let _ = stream.shutdown().await;
        });

        let (stdin_tx, mut stdin_rx) = mpsc::unbounded_channel();
        {
            let mut guard = mgr.active_logins.lock().unwrap();
            guard.insert(
                "intg-claude-v4".to_string(),
                ActiveLoginHandle {
                    state: ProviderLoginSession {
                        session_id: "sess-v4".to_string(),
                        integration_id: "intg-claude-v4".to_string(),
                        provider: AiProviderKind::Anthropic,
                        status: LoginFlowStatus::AwaitingUser,
                        command: vec!["claude".to_string(), "auth".to_string(), "login".to_string()],
                        auth_url: Some(format!(
                            "https://claude.ai/oauth/authorize?client_id=test&redirect_uri=http%3A%2F%2Flocalhost%3A{port}%2Fcallback&state=st1"
                        )),
                        user_code: None,
                        output_lines: vec![],
                        started_at: Utc::now(),
                        finished_at: None,
                        error: None,
                    },
                    stdin_tx: Some(stdin_tx),
                    cancel_tx: None,
                },
            );
        }

        mgr.send_login_input(
            "intg-claude-v4",
            format!("http://localhost:{port}/callback?code=CLAUDE_V4&state=st1"),
        )
        .expect("loopback relay should succeed");

        let received = tokio::time::timeout(std::time::Duration::from_secs(5), req_rx)
            .await
            .expect("listener should receive relayed HTTP callback")
            .unwrap();
        assert!(
            received.starts_with("GET /callback?code=CLAUDE_V4&state=st1 HTTP/"),
            "unexpected relayed request: {received}"
        );
        server_task.await.unwrap();

        // Wait briefly for the spawned relay task to record output_lines.
        let mut logged = false;
        for _ in 0..40 {
            let lines = mgr
                .active_logins
                .lock()
                .unwrap()
                .get("intg-claude-v4")
                .unwrap()
                .state
                .output_lines
                .clone();
            if lines
                .iter()
                .any(|l| l.contains(&format!("Relayed OAuth callback to localhost:{port} (HTTP 200)")))
            {
                logged = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(logged, "expected relay success line in session output_lines");

        // Non-matching plain input (e.g. paste code) should still go to stdin, not relay.
        mgr.send_login_input("intg-claude-v4", "manual-code-999\n".to_string())
            .unwrap();
        assert_eq!(stdin_rx.try_recv().unwrap(), "manual-code-999\n");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn send_login_input_falls_back_to_ipv6_loopback_listener() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (listener, port) = {
            let mut chosen = None;
            for _ in 0..16 {
                let l = match tokio::net::TcpListener::bind("[::1]:0").await {
                    Ok(l) => l,
                    Err(_) => return, // Skip cleanly on environments without IPv6 loopback
                };
                let p = l.local_addr().unwrap().port();
                // Ensure no parallel test happens to hold 127.0.0.1:p so IPv4->IPv6 fallback is deterministic.
                if let Ok(v4_probe) = std::net::TcpListener::bind(("127.0.0.1", p)) {
                    drop(v4_probe);
                    chosen = Some((l, p));
                    break;
                }
            }
            match chosen {
                Some(pair) => pair,
                None => return,
            }
        };

        let store = Store::open_in_memory().unwrap();
        let dir = std::env::temp_dir().join(format!("ae-oauth-v6-{}", Uuid::new_v4()));
        let mgr = IntegrationManager::new(store, dir.clone());

        let (req_tx, req_rx) = tokio::sync::oneshot::channel::<String>();
        let server_task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let _ = req_tx.send(req);
            let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK";
            stream.write_all(resp.as_bytes()).await.unwrap();
            let _ = stream.shutdown().await;
        });

        {
            let mut guard = mgr.active_logins.lock().unwrap();
            guard.insert(
                "intg-claude-v6".to_string(),
                ActiveLoginHandle {
                    state: ProviderLoginSession {
                        session_id: "sess-v6".to_string(),
                        integration_id: "intg-claude-v6".to_string(),
                        provider: AiProviderKind::Anthropic,
                        status: LoginFlowStatus::AwaitingUser,
                        command: vec!["claude".to_string(), "auth".to_string(), "login".to_string()],
                        auth_url: Some(format!(
                            "https://claude.ai/oauth/authorize?client_id=test&redirect_uri=http%3A%2F%2Flocalhost%3A{port}%2Fcallback&state=st2"
                        )),
                        user_code: None,
                        output_lines: vec![],
                        started_at: Utc::now(),
                        finished_at: None,
                        error: None,
                    },
                    stdin_tx: None,
                    cancel_tx: None,
                },
            );
        }

        mgr.send_login_input(
            "intg-claude-v6",
            format!("http://localhost:{port}/callback?code=CLAUDE_V6&state=st2"),
        )
        .expect("loopback IPv6 fallback relay should succeed");

        let received = tokio::time::timeout(std::time::Duration::from_secs(5), req_rx)
            .await
            .expect("IPv6 listener should receive relayed HTTP callback")
            .unwrap();
        assert!(
            received.starts_with("GET /callback?code=CLAUDE_V6&state=st2 HTTP/"),
            "unexpected IPv6 relayed request: {received}"
        );
        server_task.await.unwrap();

        let mut logged = false;
        for _ in 0..40 {
            let lines = mgr
                .active_logins
                .lock()
                .unwrap()
                .get("intg-claude-v6")
                .unwrap()
                .state
                .output_lines
                .clone();
            if lines
                .iter()
                .any(|l| l.contains(&format!("Relayed OAuth callback to [::1]:{port} (HTTP 200)")))
            {
                logged = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(logged, "expected IPv6 relay success line in session output_lines");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_credential_validators_and_loopback_callback_ssrf_and_root_path_guards() {
        assert!(validate_git_credential_host("github.com").is_ok());
        assert!(validate_git_credential_host("git.corp-1.example.com").is_ok());
        assert!(validate_git_credential_host("github.com;id").is_err());
        assert!(validate_git_credential_host("github.com$(id)").is_err());
        assert!(validate_git_credential_host("-bad.com").is_err());

        assert!(validate_cli_binary("gh").is_ok());
        assert!(validate_cli_binary("/usr/local/bin/glab").is_ok());
        assert!(validate_cli_binary("gh;id").is_err());
        assert!(validate_cli_binary("gh $(id)").is_err());
        assert!(validate_cli_binary("-bad").is_err());

        // Self-SSRF against daemon port (8420 or custom) is blocked
        assert!(extract_loopback_callback_target_with_daemon_port(
            "https://auth.example.com/authorize?redirect_uri=http%3A%2F%2F127.0.0.1%3A8420%2Fapi%2Fv1%2Fprojects",
            8420
        )
        .is_none());
        assert!(extract_loopback_callback_target_with_daemon_port(
            "https://auth.example.com/authorize?redirect_uri=http%3A%2F%2F127.0.0.1%3A8429%2Fcb",
            8429
        )
        .is_none());
        assert_eq!(
            extract_loopback_callback_target_with_daemon_port(
                "https://auth.example.com/authorize?redirect_uri=http%3A%2F%2Flocalhost%3A1455%2F",
                8420
            ),
            Some((1455, "/".to_string()))
        );

        // Root "/" expected_path matches only "/", NOT "/api/v1/projects"
        assert!(parse_matching_loopback_callback("http://localhost:1455/?code=abc", 1455, "/").is_some());
        assert!(parse_matching_loopback_callback("http://localhost:1455/api/v1/projects", 1455, "/").is_none());
    }

    #[test]
    fn windows_browser_hook_preserves_oauth_ampersands_and_url_upgrade_replaces_truncated() {
        let script = render_windows_browser_hook_script(
            Path::new(r"C:\Users\sorre\AppData\Local\MetroDeck\credentials\int_anthropic\auth_url.txt"),
            true,
        );
        // Must NEVER use raw `echo %URL%`, `start "" "%URL%"`, or `%~1` (which allows cmd.exe quote breakout).
        assert!(!script.contains("echo %URL%"));
        assert!(!script.contains("start \"\" \"%URL%\""));
        assert!(!script.contains("%~1"));
        assert!(!script.contains("AE_OPEN_URL=%~1"));
        assert!(script.contains("DisableDelayedExpansion"));
        assert!(script.contains("^https?://"));
        assert!(script.contains("WriteAllText($urlFile, $u)"));
        assert!(script.contains("Start-Process -FilePath $u"));

        let remote_script = render_windows_browser_hook_script(
            Path::new(r"C:\temp\auth_url.txt"),
            false,
        );
        assert!(remote_script.contains("WriteAllText($urlFile, $u)"));
        assert!(!remote_script.contains("Start-Process"));

        // Truncated PTY fragment must be upgraded by the full unbroken Claude OAuth URL
        let truncated = "https://claude.ai/oauth/authorize?code=true";
        let full = "https://claude.ai/oauth/authorize?code=true&client_id=9d1c250a&response_type=code&redirect_uri=http%3A%2F%2Flocalhost%3A54321%2Fcallback&state=abc123";
        assert!(should_replace_login_auth_url(None, truncated));
        assert!(should_replace_login_auth_url(Some(truncated), full));
        assert!(!should_replace_login_auth_url(Some(full), truncated));
    }

    #[test]
    fn forge_hostname_login_email_and_oauth_browser_url_validators_block_injections() {
        assert_eq!(validate_forge_hostname("github.com").unwrap(), "github.com");
        assert_eq!(
            validate_forge_hostname("https://git.corp.example:8443/").unwrap(),
            "git.corp.example:8443"
        );
        for bad_host in [
            "",
            "-oProxyCommand=calc",
            "--evil",
            "github.com&calc.exe",
            "github.com|id",
            "github.com>out",
            "github.com<in",
            "github.com^calc",
            "github.com%PATH%",
            "github.com!x!",
            "github.com\"&calc",
            "github.com\ncalc",
            "github.com calc",
            "github..com",
        ] {
            assert!(
                validate_forge_hostname(bad_host).is_err(),
                "must reject unsafe hostname '{bad_host:?}'"
            );
        }

        assert_eq!(validate_login_email("dev@example.com").unwrap(), "dev@example.com");
        for bad_email in [
            "",
            "--flag",
            "dev@example.com&calc",
            "dev\"@example.com",
            "dev@example.com\ncalc",
            "not-an-email",
        ] {
            assert!(
                validate_login_email(bad_email).is_err(),
                "must reject unsafe email '{bad_email:?}'"
            );
        }

        assert!(validate_oauth_browser_url("https://claude.ai/oauth/authorize?a=1&b=2").is_ok());
        assert!(validate_oauth_browser_url("http://127.0.0.1:54321/callback?code=ok").is_ok());
        for bad_url in [
            "",
            "file:///etc/passwd",
            r"\\attacker\share\evil.exe",
            "javascript:alert(1)",
            "ms-msdt:/id",
            "calc.exe",
            "https://user:pass@example.com/oauth",
            "https://example.com/a b",
            "https://example.com/a\nb",
        ] {
            assert!(
                validate_oauth_browser_url(bad_url).is_err(),
                "must reject non-http(s)/unsafe browser URL '{bad_url:?}'"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn posix_browser_hook_single_quotes_url_file_and_enforces_http_scheme() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-browser-hook-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let bin_dir = tmp.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let url_file = tmp.join("it's $(touch pwn) auth_url.txt");
        let (hook, _) = write_posix_browser_hook_with_url_path(
            &bin_dir,
            &url_file,
            &url_file.to_string_lossy(),
            false,
        )
        .expect("write posix hook");
        let script = std::fs::read_to_string(&hook).unwrap();
        assert!(script.contains("http://*|https://*)"));
        assert!(!script.contains(&format!("\"{}\"", url_file.display())));

        // Non-HTTP(S) URL must NOT be written
        let st1 = std::process::Command::new(&hook)
            .arg("file:///etc/passwd")
            .status()
            .unwrap();
        assert!(st1.success());
        assert!(!url_file.exists(), "file:// URL must not be written by hook");
        assert!(!tmp.join("pwn").exists(), "command substitution must never execute");

        // Valid HTTPS URL IS written safely to the single-quoted path
        let valid = "https://example.com/oauth?code=1&state=2";
        let st2 = std::process::Command::new(&hook).arg(valid).status().unwrap();
        assert!(st2.success());
        assert_eq!(std::fs::read_to_string(&url_file).unwrap().trim(), valid);
        assert!(!tmp.join("pwn").exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}

/// Build the Windows `ae-browser.cmd` hook script without `echo %URL%`, `start "" "%URL%"`, or
/// `%~1` expansion (RUN-R7-H3): `cmd.exe` never expands the untrusted URL argument at all,
/// eliminating `cmd.exe` quote-breakout and `&` truncation. PowerShell extracts the argument
/// directly from its parent `cmd.exe` command line, enforces strict `^https?://` URI validation,
/// decodes the target `url_file` from Base64 UTF-8, writes `url_file`, and (when enabled) opens
/// the validated HTTP(S) URL via `Start-Process`.
#[cfg(any(windows, test))]
fn render_windows_browser_hook_script(url_file: &Path, open_host_browser: bool) -> String {
    use base64::Engine;
    let url_file_b64 = base64::engine::general_purpose::STANDARD
        .encode(url_file.to_string_lossy().as_bytes());
    let open_stmt = if open_host_browser {
        "; Start-Process -FilePath $u"
    } else {
        ""
    };
    let ps_cmd = format!(
        "$me = Get-CimInstance Win32_Process -Filter ('ProcessId=' + $PID); \
         $p = Get-CimInstance Win32_Process -Filter ('ProcessId=' + $me.ParentProcessId); \
         $cl = [string]$p.CommandLine; \
         $idx = $cl.IndexOf('ae-browser.cmd', [System.StringComparison]::OrdinalIgnoreCase); \
         if ($idx -lt 0) {{ exit 0 }}; \
         $rest = $cl.Substring($idx + 14).TrimStart('\"', ' ', \"`t\"); \
         if ([string]::IsNullOrWhiteSpace($rest)) {{ exit 0 }}; \
         if ($rest.StartsWith('\"')) {{ \
           $end = $rest.IndexOf('\"', 1); \
           if ($end -le 1) {{ exit 0 }}; \
           $u = $rest.Substring(1, $end - 1) \
         }} else {{ \
           $u = ($rest -split '\\s+', 2)[0] \
         }}; \
         if ($u -notmatch '^https?://[^\\s\"''<>]+$') {{ exit 0 }}; \
         [Uri]$uri = $null; \
         if (-not [Uri]::TryCreate($u, [UriKind]::Absolute, [ref]$uri)) {{ exit 0 }}; \
         if ($uri.Scheme -ne 'http' -and $uri.Scheme -ne 'https') {{ exit 0 }}; \
         $urlFile = [System.Text.Encoding]::UTF8.GetString([System.Convert]::FromBase64String('{url_file_b64}')); \
         [System.IO.File]::WriteAllText($urlFile, $u){open_stmt}"
    );
    format!(
        "@echo off\r\nsetlocal DisableDelayedExpansion\r\n\"%SystemRoot%\\System32\\WindowsPowerShell\\v1.0\\powershell.exe\" -NoProfile -NonInteractive -WindowStyle Hidden -Command \"{ps_cmd}\"\r\nexit /b 0\r\n",
        ps_cmd = ps_cmd.replace('"', "\\\""),
    )
}

#[cfg(not(windows))]
fn write_posix_browser_hook(
    bin_dir: &Path,
    url_file: &Path,
    open_host_browser: bool,
) -> Result<(PathBuf, PathBuf), String> {
    let url_str = url_file.to_string_lossy().into_owned();
    write_posix_browser_hook_with_url_path(bin_dir, url_file, &url_str, open_host_browser)
}

fn write_posix_browser_hook_with_url_path(
    bin_dir: &Path,
    host_url_file: &Path,
    posix_url_file: &str,
    open_host_browser: bool,
) -> Result<(PathBuf, PathBuf), String> {
    let hook_path = bin_dir.join("ae-browser");
    let quoted_url_file = shell_single_quote_strict(posix_url_file)?;
    let open_block = if open_host_browser {
        r#"  # Open in host browser in the background (WSL -> Windows browser, Linux -> xdg-open, macOS -> open)
  if [ -n "$WSL_DISTRO_NAME" ] || [ -x "/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe" ]; then
    PS_BIN="/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe"
    [ -x "$PS_BIN" ] || PS_BIN="$(command -v powershell.exe 2>/dev/null || true)"
    if [ -n "$PS_BIN" ]; then
      WSLENV="AE_OPEN_URL" AE_OPEN_URL="$URL" "$PS_BIN" -NoProfile -NonInteractive -InputFormat None -Command 'if ($env:AE_OPEN_URL -match "^https?://") { Start-Process -FilePath $env:AE_OPEN_URL }' </dev/null >/dev/null 2>&1 &
    elif [ -x "/mnt/c/Windows/System32/rundll32.exe" ]; then
      /mnt/c/Windows/System32/rundll32.exe url.dll,FileProtocolHandler "$URL" </dev/null >/dev/null 2>&1 &
    fi
  elif [ -x "/usr/bin/xdg-open" ] && [ -n "$DISPLAY$WAYLAND_DISPLAY" ]; then
    /usr/bin/xdg-open "$URL" </dev/null >/dev/null 2>&1 &
  elif [ -x "/usr/bin/open" ]; then
    /usr/bin/open "$URL" </dev/null >/dev/null 2>&1 &
  fi"#
    } else {
        "  # Remote/Android client mode: URL captured cleanly to auth_url.txt without popping host browser"
    };

    let script = format!(
        "#!/bin/sh\nURL=\"$1\"\ncase \"$URL\" in\n  http://*|https://*) ;;\n  *) exit 0 ;;\nesac\ncase \"$URL\" in\n  *[[:space:]]*) exit 0 ;;\nesac\nprintf '%s\\n' \"$URL\" > {url_file}\n{open_block}\nexit 0\n",
        url_file = quoted_url_file,
        open_block = open_block
    );

    std::fs::write(&hook_path, script)
        .map_err(|e| format!("write browser hook {}: {e}", hook_path.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&hook_path, std::fs::Permissions::from_mode(0o700));
        for alias in [
            "xdg-open",
            "open",
            "wslview",
            "sensible-browser",
            "x-www-browser",
        ] {
            let link_path = bin_dir.join(alias);
            let _ = std::fs::remove_file(&link_path);
            let _ = std::os::unix::fs::symlink(&hook_path, &link_path);
        }
    }

    Ok((hook_path, host_url_file.to_path_buf()))
}

fn spawn_host_browser_open(
    hook_path: &Path,
    url: &str,
    iso_env: &BTreeMap<String, String>,
) -> Result<(), String> {
    let safe_url = validate_oauth_browser_url(url)?;
    #[cfg(windows)]
    {
        let _ = (hook_path, iso_env);
        use std::os::windows::process::CommandExt;
        let ps = std::env::var("SystemRoot")
            .map(|r| PathBuf::from(r).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"))
            .unwrap_or_else(|_| PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"));
        std::process::Command::new(ps)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                "if ($env:AE_OPEN_URL -match '^https?://') { Start-Process -FilePath $env:AE_OPEN_URL }",
            ])
            .env("AE_OPEN_URL", &safe_url)
            .stdin(std::process::Stdio::null())
            .creation_flags(0x0800_0000)
            .spawn()
            .map_err(|e| format!("failed to open host browser: {e}"))?;
        return Ok(());
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new(hook_path)
            .arg(&safe_url)
            .stdin(std::process::Stdio::null())
            .env_clear()
            .envs(iso_env)
            .spawn()
            .map_err(|e| format!("failed to open host browser: {e}"))?;
        Ok(())
    }
}

/// Prefer a fuller OAuth URL when a previous PTY capture was truncated by line wrapping or `&`.
fn should_replace_login_auth_url(existing: Option<&str>, candidate: &str) -> bool {
    let Some(prev) = existing else {
        return true;
    };
    if candidate.len() <= prev.len() {
        return false;
    }
    if candidate.starts_with(prev) {
        return true;
    }
    let has_oauth_params = |u: &str| {
        u.contains("client_id=") || u.contains("state=") || u.contains("code_challenge=")
    };
    !has_oauth_params(prev) && has_oauth_params(candidate)
}

fn validate_git_credential_host(host: &str) -> Result<(), String> {
    let h = host.trim();
    if h.is_empty() || h.len() > 253 {
        return Err(format!("invalid git credential host '{h}'"));
    }
    if h.starts_with('-') || h.ends_with('-') || h.starts_with('.') || h.ends_with('.') {
        return Err(format!("invalid git credential host '{h}'"));
    }
    if !h
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
    {
        return Err(format!(
            "invalid git credential host '{h}': contains disallowed characters"
        ));
    }
    Ok(())
}

fn validate_cli_binary(bin: &str) -> Result<&str, String> {
    let trimmed = bin.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return Err(format!("invalid cli_binary '{trimmed}'"));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '\\' | '.' | '_' | '-' | ':'))
    {
        return Err(format!(
            "invalid cli_binary '{trimmed}': contains disallowed characters"
        ));
    }
    Ok(trimmed)
}

fn shell_single_quote_strict(s: &str) -> Result<String, String> {
    if s.contains('\0') || s.contains('\r') || s.contains('\n') {
        return Err("path contains disallowed control/newline characters".into());
    }
    Ok(format!("'{}'", s.replace('\'', "'\\''")))
}

#[cfg(test)]
fn extract_loopback_callback_target(auth_url: &str) -> Option<(u16, String)> {
    extract_loopback_callback_target_with_daemon_port(auth_url, 8420)
}

fn extract_loopback_callback_target_with_daemon_port(
    auth_url: &str,
    daemon_port: u16,
) -> Option<(u16, String)> {
    let parsed = reqwest::Url::parse(auth_url).ok()?;
    let redirect = parsed
        .query_pairs()
        .find(|(k, _)| k == "redirect_uri" || k == "redirect_to")
        .map(|(_, v)| v.into_owned())?;
    let redir_url = reqwest::Url::parse(&redirect).ok()?;
    if redir_url.scheme() != "http" {
        return None;
    }
    let host = redir_url.host_str()?.to_ascii_lowercase();
    if host != "localhost" && host != "127.0.0.1" {
        return None;
    }
    let port = redir_url.port()?;
    if port < 1024 || port == daemon_port || port == 8420 {
        return None;
    }
    let path = redir_url.path().to_string();
    Some((port, if path.is_empty() { "/".to_string() } else { path }))
}

fn parse_matching_loopback_callback(
    input: &str,
    expected_port: u16,
    expected_path: &str,
) -> Option<(u16, String)> {
    let parsed = reqwest::Url::parse(input.trim()).ok()?;
    if parsed.scheme() != "http" {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host != "localhost" && host != "127.0.0.1" {
        return None;
    }
    if parsed.port()? != expected_port {
        return None;
    }
    let path = parsed.path();
    let norm_expected = expected_path.trim_end_matches('/');
    let norm_actual = path.trim_end_matches('/');
    if norm_expected.is_empty() {
        if !norm_actual.is_empty() {
            return None;
        }
    } else if norm_actual != norm_expected && !path.starts_with(&format!("{norm_expected}/")) {
        return None;
    }
    let mut local_url = format!("http://127.0.0.1:{expected_port}{path}");
    if let Some(q) = parsed.query() {
        local_url.push('?');
        local_url.push_str(q);
    }
    Some((expected_port, local_url))
}
