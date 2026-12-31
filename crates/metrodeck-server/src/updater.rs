//! Unified Versioning, Release Checking, Self-Update & Rollback Engine (`metrodeck-daemon`).
//!
//! Supports three update paths out of the box:
//! 1. **GitHub Releases** (`stable`, `beta`, `nightly`) — strict SemVer comparison, release notes,
//!    platform asset matching, backup + atomic binary swap + rollback.
//! 2. **Custom Release Manifest URL** — self-hosted homelab/LAN `releases.json` support.
//! 3. **Local Git / Source Workspace (`git` channel)** — tracks repo commit/branch/remote behind
//!    count, detects newer compiled binaries on disk (`restart_required`), pulls & rebuilds
//!    `metrodeck-daemon` and the integrated `ui/` frontend.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::process::Command;

use crate::state::AppState;

pub const PROTOCOL_VERSION: u32 = 1;
pub const DAEMON_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const DAEMON_GIT_SHA: &str = env!("AE_GIT_SHA");
pub const DAEMON_GIT_FULL_SHA: &str = env!("AE_GIT_FULL_SHA");
pub const DAEMON_GIT_BRANCH: &str = env!("AE_GIT_BRANCH");
pub const DAEMON_GIT_DIRTY: &str = env!("AE_GIT_DIRTY");
pub const DAEMON_BUILD_TIME: &str = env!("AE_BUILD_TIME");
pub const DAEMON_TARGET_TRIPLE: &str = env!("AE_TARGET_TRIPLE");
pub const DAEMON_BUILD_PROFILE: &str = env!("AE_BUILD_PROFILE");

fn process_started_at() -> &'static (Instant, DateTime<Utc>, SystemTime) {
    static STARTED: OnceLock<(Instant, DateTime<Utc>, SystemTime)> = OnceLock::new();
    STARTED.get_or_init(|| (Instant::now(), Utc::now(), SystemTime::now()))
}

/// Touch startup timestamp early during daemon boot.
pub fn mark_process_started() {
    let _ = process_started_at();
}

// -----------------------------------------------------------------------------
// Strict SemVer Parser & Comparator (zero extra crate deps)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

impl std::fmt::Display for SemVer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.pre.as_deref() {
            Some(pre) if !pre.is_empty() => {
                write!(f, "{}.{}.{}-{}", self.major, self.minor, self.patch, pre)
            }
            _ => write!(f, "{}.{}.{}", self.major, self.minor, self.patch),
        }
    }
}

impl SemVer {
    pub fn parse(raw: &str) -> Option<Self> {
        let cleaned = raw.trim().trim_start_matches(['v', 'V']);
        let without_build = cleaned.split('+').next()?.trim();
        let (core, pre) = match without_build.split_once('-') {
            Some((c, p)) if !p.is_empty() => (c, Some(p.to_string())),
            Some((c, _)) => (c, None),
            None => (without_build, None),
        };
        let mut parts = core.split('.');
        let major = parts.next()?.parse::<u64>().ok()?;
        let minor = parts.next()?.parse::<u64>().ok()?;
        let patch = parts.next()?.parse::<u64>().ok()?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }

    pub fn is_prerelease(&self) -> bool {
        self.pre.is_some()
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater, // 1.0.0 > 1.0.0-beta.1
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => {
                    let a_segs: Vec<&str> = a.split('.').collect();
                    let b_segs: Vec<&str> = b.split('.').collect();
                    for (sa, sb) in a_segs.iter().zip(b_segs.iter()) {
                        let ord = match (sa.parse::<u64>(), sb.parse::<u64>()) {
                            (Ok(na), Ok(nb)) => na.cmp(&nb),
                            (Ok(_), Err(_)) => Ordering::Less,
                            (Err(_), Ok(_)) => Ordering::Greater,
                            (Err(_), Err(_)) => sa.cmp(sb),
                        };
                        if ord != Ordering::Equal {
                            return ord;
                        }
                    }
                    a_segs.len().cmp(&b_segs.len())
                }
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

// -----------------------------------------------------------------------------
// Persisted Update Configuration & Runtime State
// -----------------------------------------------------------------------------

pub const UPDATER_CONFIG_SCHEMA_VERSION: u32 = 1;

fn default_updater_config_schema() -> u32 {
    UPDATER_CONFIG_SCHEMA_VERSION
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateConfig {
    #[serde(default = "default_updater_config_schema")]
    pub schema_version: u32,
    /// `"alpha"` | `"branch"` (legacy `"stable"`/`"beta"`/`"nightly"` normalize to `"alpha"`, `"git"` normalizes to `"branch"`)
    #[serde(default = "default_channel")]
    pub channel: String,
    #[serde(default = "default_true")]
    pub auto_check: bool,
    #[serde(default)]
    pub auto_apply: bool,
    /// When `true` (default), standalone daemons automatically self-update up to the highest
    /// authenticated client version that connects (strictly upward, never downgrading, and
    /// never jumping ahead of the newest client). Set to `false` to pin this host manually.
    #[serde(default = "default_true")]
    pub auto_sync_to_client_version: bool,
    #[serde(default = "default_release_repo")]
    pub release_repo: String,
    #[serde(default = "default_dashboard_repo")]
    pub dashboard_repo: String,
    #[serde(default)]
    pub custom_manifest_url: Option<String>,
    #[serde(default)]
    pub source_repo_dir: Option<String>,
    #[serde(default)]
    pub dashboard_repo_dir: Option<String>,
    /// Optional hybrid `Ed25519 + ML-DSA-65` verifying public key (`mdk_hpk1:...`) for release binaries.
    #[serde(default)]
    pub signing_public_key: Option<String>,
    /// When `true`, refuse to install downloaded release binaries unless a valid hybrid PQ signature verifies.
    #[serde(default)]
    pub require_pq_signature: bool,
}

/// Normalize channel names to MetroDeck's two active tracks: `"alpha"` (GitHub releases)
/// and `"branch"` (isolated git branch preview/sandbox/live dev runner).
/// Legacy values (`stable`, `beta`, `nightly`, `git`) normalize cleanly for backwards compatibility.
pub fn normalize_update_channel(raw: &str) -> Result<String, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "alpha" | "stable" | "beta" | "nightly" => Ok("alpha".to_string()),
        "branch" | "git" => Ok("branch".to_string()),
        other => Err(format!(
            "unsupported channel '{other}' (expected alpha or branch)"
        )),
    }
}

fn default_channel() -> String {
    "alpha".to_string()
}

fn default_true() -> bool {
    true
}

fn default_release_repo() -> String {
    "AlwaysOverScope/metrodeck".to_string()
}

fn default_dashboard_repo() -> String {
    "AlwaysOverScope/metrodeck".to_string()
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            schema_version: UPDATER_CONFIG_SCHEMA_VERSION,
            channel: default_channel(),
            auto_check: true,
            auto_apply: false,
            auto_sync_to_client_version: true,
            release_repo: default_release_repo(),
            dashboard_repo: default_dashboard_repo(),
            custom_manifest_url: None,
            source_repo_dir: detect_source_repo_dir().map(|p| p.to_string_lossy().into_owned()),
            dashboard_repo_dir: detect_dashboard_repo_dir()
                .map(|p| p.to_string_lossy().into_owned()),
            signing_public_key: None,
            require_pq_signature: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoVersionSnapshot {
    pub path: String,
    pub branch: String,
    pub head_sha: String,
    pub dirty: bool,
    pub remote_url: Option<String>,
    pub latest_tag: Option<String>,
    pub ahead_count: u32,
    pub behind_count: u32,
    pub package_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DataSchemaVersions {
    pub sqlite_schema_version: u32,
    pub sqlite_latest_version: u32,
    pub sqlite_applied_migrations: Vec<String>,
    pub portable_tree_schema_version: u32,
    pub sync_bundle_schema_version: u32,
    pub vault_archive_version: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PqcPostureInfo {
    pub tls_outbound_pqc_active: bool,
    pub tls_kx_groups: Vec<String>,
    pub daemon_tls_enabled: bool,
    pub vault_at_rest: String,
    pub vault_asymmetric_kem: String,
    pub oidc_supported_algs: Vec<String>,
    pub release_signing: String,
    pub release_signing_key_configured: bool,
    pub release_signature_required: bool,
    pub ssh_kex_preferred: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildVersionInfo {
    pub service: String,
    pub version: String,
    pub git_sha: String,
    pub git_full_sha: String,
    pub git_branch: String,
    pub git_dirty: bool,
    pub build_time: String,
    pub target_triple: String,
    pub build_profile: String,
    pub protocol_version: u32,
    #[serde(default)]
    pub supported_apis: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_versions: Option<DataSchemaVersions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pqc_status: Option<PqcPostureInfo>,
    pub started_at: DateTime<Utc>,
    pub uptime_secs: u64,
    pub executable_path: Option<String>,
    pub binary_drift_detected: bool,
    pub source_repo: Option<RepoVersionSnapshot>,
    pub dashboard_repo: Option<RepoVersionSnapshot>,
    pub changelog_excerpt: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IncomingCommit {
    pub sha: String,
    pub subject: String,
    pub author: String,
    pub date: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompanionToolStatus {
    pub name: String,
    pub cargo_package: String,
    pub description: String,
    /// `"core"` (standalone CLI binary) | `"tools"` (from `metrodeck-tools-<platform>` bundle)
    pub bundle_group: String,
    pub installed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    pub update_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_pq_signature: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_update_result: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateCheckResult {
    pub checked_at: DateTime<Utc>,
    pub channel: String,
    pub source: String, // "github_releases" | "custom_manifest" | "git" | "local_binary"
    pub current_version: String,
    pub available_version: Option<String>,
    pub update_available: bool,
    pub restart_required: bool,
    pub release_url: Option<String>,
    pub release_notes: Option<String>,
    pub published_at: Option<String>,
    pub asset_url: Option<String>,
    pub asset_name: Option<String>,
    pub asset_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_pq_signature: Option<String>,
    pub incoming_commits: Vec<IncomingCommit>,
    pub status_message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_protocol_version: Option<u32>,
    #[serde(default)]
    pub removed_apis: Vec<String>,
    #[serde(default)]
    pub companion_tools: Vec<CompanionToolStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateJobState {
    pub state: String, // "idle" | "checking" | "downloading" | "pulling" | "building" | "installing" | "completed" | "failed"
    pub strategy: Option<String>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub message: Option<String>,
    pub error: Option<String>,
    pub logs: Vec<String>,
    pub restart_required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compatibility_summary: Option<crate::compat::CompatibilitySummary>,
}

impl Default for UpdateJobState {
    fn default() -> Self {
        Self {
            state: "idle".to_string(),
            strategy: None,
            started_at: None,
            finished_at: None,
            message: None,
            error: None,
            logs: Vec::new(),
            restart_required: false,
            compatibility_summary: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RollbackBackupInfo {
    pub path: String,
    pub version_label: String,
    pub modified_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Default)]
struct UpdaterRuntimeState {
    last_check: Option<UpdateCheckResult>,
    job: UpdateJobState,
}

fn runtime_state() -> &'static Mutex<UpdaterRuntimeState> {
    static STATE: OnceLock<Mutex<UpdaterRuntimeState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(UpdaterRuntimeState::default()))
}

pub fn last_checked_available_version() -> Option<String> {
    runtime_state()
        .lock()
        .ok()
        .and_then(|g| g.last_check.as_ref().and_then(|c| c.available_version.clone()))
}

fn push_job_log(line: impl Into<String>) {
    if let Ok(mut guard) = runtime_state().lock() {
        guard.job.logs.push(line.into());
        if guard.job.logs.len() > 200 {
            let drain = guard.job.logs.len() - 200;
            guard.job.logs.drain(0..drain);
        }
    }
}

fn set_job_phase(phase: &str, msg: impl Into<String>) {
    let m = msg.into();
    if let Ok(mut guard) = runtime_state().lock() {
        guard.job.state = phase.to_string();
        guard.job.message = Some(m.clone());
        guard.job.logs.push(format!("[{phase}] {m}"));
    }
}

// -----------------------------------------------------------------------------
// Config Persistence & Workspace Discovery
// -----------------------------------------------------------------------------

fn updater_config_path(state: &AppState) -> PathBuf {
    state.config.credentials_dir.join("_updater").join("config.json")
}

pub fn load_update_config(state: &AppState) -> UpdateConfig {
    let path = updater_config_path(state);
    if let Ok(raw) = std::fs::read_to_string(&path) {
        if let Ok(mut cfg) = serde_json::from_str::<UpdateConfig>(&raw) {
            let mut migrated = false;
            if let Ok(normalized) = normalize_update_channel(&cfg.channel) {
                if normalized != cfg.channel {
                    cfg.channel = normalized;
                    migrated = true;
                }
            }
            if cfg.release_repo.trim().is_empty() {
                cfg.release_repo = default_release_repo();
                migrated = true;
            }
            if cfg.dashboard_repo.trim().is_empty() {
                cfg.dashboard_repo = default_dashboard_repo();
                migrated = true;
            }
            if cfg.source_repo_dir.is_none() {
                cfg.source_repo_dir =
                    resolve_source_repo_dir(state, &cfg).map(|p| p.to_string_lossy().into_owned());
            }
            if cfg.dashboard_repo_dir.is_none() {
                cfg.dashboard_repo_dir =
                    detect_dashboard_repo_dir().map(|p| p.to_string_lossy().into_owned());
            }
            if migrated {
                let _ = save_update_config(state, &cfg);
            }
            return cfg;
        }
    }
    let mut cfg = UpdateConfig::default();
    if cfg.source_repo_dir.is_none() {
        cfg.source_repo_dir =
            resolve_source_repo_dir(state, &cfg).map(|p| p.to_string_lossy().into_owned());
    }
    cfg
}

pub fn save_update_config(state: &AppState, cfg: &UpdateConfig) -> Result<(), String> {
    let path = updater_config_path(state);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create updater config dir {}: {e}", parent.display()))?;
    }
    let body = serde_json::to_string_pretty(cfg)
        .map_err(|e| format!("serialize update config: {e}"))?;
    std::fs::write(&path, body)
        .map_err(|e| format!("write updater config {}: {e}", path.display()))
}

/// Resolve the MetroDeck monorepo checkout path on this host (explicit config, env var,
/// executable/cwd ancestors, or standard `workspaces_dir/metrodeck[/main]` layout).
pub fn resolve_source_repo_dir(state: &AppState, cfg: &UpdateConfig) -> Option<PathBuf> {
    if let Some(ref explicit) = cfg.source_repo_dir {
        let p = PathBuf::from(explicit.trim());
        if p.join("Cargo.toml").is_file() && p.join("crates").join("metrodeck-server").is_dir() {
            return Some(p);
        }
    }
    if let Some(detected) = detect_source_repo_dir() {
        return Some(detected);
    }
    let ws = &state.config.workspaces_dir;
    for candidate in [
        ws.join("metrodeck").join("main"),
        ws.join("metrodeck"),
        ws.join("auto-entity").join("main"),
    ] {
        if candidate.join("Cargo.toml").is_file()
            && candidate.join("crates").join("metrodeck-server").is_dir()
        {
            return Some(candidate);
        }
    }
    None
}

fn detect_source_repo_dir() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("AE_SOURCE_REPO_DIR") {
        let p = PathBuf::from(explicit.trim());
        if p.join("Cargo.toml").is_file() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors() {
            if anc.join("Cargo.toml").is_file()
                && anc.join("crates").join("metrodeck-server").is_dir()
            {
                return Some(anc.to_path_buf());
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        for anc in cwd.ancestors() {
            if anc.join("Cargo.toml").is_file()
                && anc.join("crates").join("metrodeck-server").is_dir()
            {
                return Some(anc.to_path_buf());
            }
        }
    }
    None
}

fn detect_dashboard_repo_dir() -> Option<PathBuf> {
    for env_key in ["AE_UI_DIR", "AE_DASHBOARD_REPO_DIR"] {
        if let Ok(explicit) = std::env::var(env_key) {
            let p = PathBuf::from(explicit.trim());
            if p.join("package.json").is_file() {
                return Some(p);
            }
        }
    }
    let src = detect_source_repo_dir()?;
    // Monorepo layout: <repo>/ui or <repo>/dashboard
    let candidates = vec![src.join("ui"), src.join("dashboard")];
    for cand in candidates {
        if cand.join("package.json").is_file() {
            return Some(cand);
        }
    }
    None
}

fn detect_binary_drift() -> bool {
    let (_, _, started_sys) = process_started_at();
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let Ok(meta) = std::fs::metadata(&exe) else {
        return false;
    };
    let Ok(modified) = meta.modified() else {
        return false;
    };
    // If binary on disk was rebuilt/replaced more than 2 seconds after this process started,
    // a newer build is waiting on disk for a restart!
    modified
        .duration_since(*started_sys)
        .map(|d| d.as_secs() >= 2)
        .unwrap_or(false)
}

pub fn list_rollback_backups() -> Vec<RollbackBackupInfo> {
    let Ok(exe) = std::env::current_exe() else {
        return Vec::new();
    };
    let Some(dir) = exe.parent() else {
        return Vec::new();
    };
    let Some(exe_name) = exe.file_name().and_then(|s| s.to_str()) else {
        return Vec::new();
    };
    let prefix = format!("{exe_name}.bak.");
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(ver) = name.strip_prefix(&prefix) {
                let modified_at = entry
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .map(DateTime::<Utc>::from);
                out.push(RollbackBackupInfo {
                    path: entry.path().to_string_lossy().into_owned(),
                    version_label: ver.to_string(),
                    modified_at,
                });
            }
        }
    }
    out.sort_by(|a, b| b.modified_at.cmp(&a.modified_at));
    out
}

async fn run_git_capture(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Some(text)
}

fn read_manifest_version(dir: &Path) -> Option<String> {
    let pkg_json = dir.join("package.json");
    if pkg_json.is_file() {
        if let Ok(raw) = std::fs::read_to_string(&pkg_json) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                if let Some(ver) = v.get("version").and_then(|x| x.as_str()) {
                    return Some(ver.to_string());
                }
            }
        }
    }
    let cargo = dir.join("Cargo.toml");
    if cargo.is_file() {
        if let Ok(raw) = std::fs::read_to_string(&cargo) {
            if let Ok(v) = toml::from_str::<toml::Value>(&raw) {
                if let Some(ver) = v
                    .get("workspace")
                    .and_then(|w| w.get("package"))
                    .and_then(|p| p.get("version"))
                    .and_then(|s| s.as_str())
                {
                    return Some(ver.to_string());
                }
            }
        }
    }
    None
}

async fn inspect_git_repo(dir: &Path, fetch_remote: bool) -> Option<RepoVersionSnapshot> {
    if !dir.is_dir() {
        return None;
    }
    let branch = run_git_capture(dir, &["rev-parse", "--abbrev-ref", "HEAD"]).await?;
    let head_sha = run_git_capture(dir, &["rev-parse", "--short=8", "HEAD"])
        .await
        .unwrap_or_else(|| "unknown".into());
    let dirty = run_git_capture(dir, &["status", "--porcelain"])
        .await
        .map(|s| !s.is_empty())
        .unwrap_or(false);
    let remote_url = run_git_capture(dir, &["remote", "get-url", "origin"])
        .await
        .filter(|s| !s.is_empty());
    if fetch_remote && remote_url.is_some() {
        let _ = Command::new("git")
            .current_dir(dir)
            .args(["fetch", "--tags", "--prune", "origin"])
            .output()
            .await;
    }
    let latest_tag = run_git_capture(dir, &["describe", "--tags", "--abbrev=0"])
        .await
        .filter(|s| !s.is_empty());

    let mut ahead_count = 0u32;
    let mut behind_count = 0u32;
    if let Some(counts) =
        run_git_capture(dir, &["rev-list", "--left-right", "--count", "HEAD...@{u}"]).await
    {
        let mut parts = counts.split_whitespace();
        ahead_count = parts.next().and_then(|n| n.parse().ok()).unwrap_or(0);
        behind_count = parts.next().and_then(|n| n.parse().ok()).unwrap_or(0);
    }

    Some(RepoVersionSnapshot {
        path: dir.to_string_lossy().into_owned(),
        branch,
        head_sha,
        dirty,
        remote_url,
        latest_tag,
        ahead_count,
        behind_count,
        package_version: read_manifest_version(dir),
    })
}

pub async fn build_version_info(state: &AppState) -> BuildVersionInfo {
    let (started_inst, started_at, _) = process_started_at();
    let cfg = load_update_config(state);
    let src_dir = cfg.source_repo_dir.as_deref().map(PathBuf::from);
    let dash_dir = cfg.dashboard_repo_dir.as_deref().map(PathBuf::from);

    let source_repo = match src_dir.as_deref() {
        Some(p) => inspect_git_repo(p, false).await,
        None => None,
    };
    let dashboard_repo = match dash_dir.as_deref() {
        Some(p) => inspect_git_repo(p, false).await,
        None => None,
    };

    let disk_changelog = src_dir
        .as_deref()
        .map(|d| d.join("CHANGELOG.md"))
        .and_then(|p| std::fs::read_to_string(p).ok())
        .filter(|s| !s.trim().is_empty());
    let changelog_excerpt = resolve_changelog_excerpt(
        disk_changelog.as_deref(),
        EMBEDDED_CHANGELOG,
        DAEMON_VERSION,
    );

    let schema_versions = state.store.schema_info().ok().map(|info| DataSchemaVersions {
        sqlite_schema_version: info.schema_version,
        sqlite_latest_version: info.latest_version,
        sqlite_applied_migrations: info
            .applied_migrations
            .into_iter()
            .map(|m| format!("v{}:{}", m.version, m.name))
            .collect(),
        portable_tree_schema_version: crate::storage_sync::PORTABLE_TREE_SCHEMA_VERSION,
        sync_bundle_schema_version: metrodeck_protocol::SETUP_BUNDLE_SCHEMA_VERSION,
        vault_archive_version: 2,
    });

    let pqc_status = Some(PqcPostureInfo {
        tls_outbound_pqc_active: metrodeck_vault::is_pqc_rustls_provider_active(),
        tls_kx_groups: metrodeck_vault::active_tls_kx_group_names(),
        daemon_tls_enabled: state.config.tls_cert_path.is_some()
            && state.config.tls_key_path.is_some(),
        vault_at_rest: "Argon2id (32 MiB) + ChaCha20-Poly1305 (256-bit)".to_string(),
        vault_asymmetric_kem: "Hybrid X25519 + ML-KEM-768 (NIST FIPS 203) + HKDF-SHA256".to_string(),
        oidc_supported_algs: crate::auth::SUPPORTED_OIDC_ALGS
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        release_signing: "SHA-256 + Hybrid Ed25519/ML-DSA-65 (NIST FIPS 204)".to_string(),
        release_signing_key_configured: cfg
            .signing_public_key
            .as_deref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false),
        release_signature_required: cfg.require_pq_signature,
        ssh_kex_preferred: "mlkem768x25519-sha256".to_string(),
    });

    BuildVersionInfo {
        service: "metrodeck".to_string(),
        version: DAEMON_VERSION.to_string(),
        git_sha: DAEMON_GIT_SHA.to_string(),
        git_full_sha: DAEMON_GIT_FULL_SHA.to_string(),
        git_branch: DAEMON_GIT_BRANCH.to_string(),
        git_dirty: DAEMON_GIT_DIRTY == "true",
        build_time: DAEMON_BUILD_TIME.to_string(),
        target_triple: DAEMON_TARGET_TRIPLE.to_string(),
        build_profile: DAEMON_BUILD_PROFILE.to_string(),
        protocol_version: PROTOCOL_VERSION,
        supported_apis: crate::compat::daemon_supported_apis(),
        schema_versions,
        pqc_status,
        started_at: *started_at,
        uptime_secs: started_inst.elapsed().as_secs(),
        executable_path: std::env::current_exe()
            .ok()
            .map(|p| p.to_string_lossy().into_owned()),
        binary_drift_detected: detect_binary_drift(),
        source_repo,
        dashboard_repo,
        changelog_excerpt,
    }
}

const EMBEDDED_CHANGELOG: &str = include_str!("../../../CHANGELOG.md");

/// Resolve the active daemon's changelog excerpt without letting a stale local
/// `source_repo_dir/CHANGELOG.md` shadow the running release binary's compiled-in notes.
fn resolve_changelog_excerpt(
    disk_changelog: Option<&str>,
    embedded_changelog: &str,
    version: &str,
) -> Option<String> {
    if let Some(exact) = extract_changelog_section_exact(embedded_changelog, version) {
        return Some(exact);
    }
    if let Some(disk) = disk_changelog {
        if let Some(exact) = extract_changelog_section_exact(disk, version) {
            return Some(exact);
        }
        if let Some(fallback) = extract_changelog_section(disk, version) {
            return Some(fallback);
        }
    }
    extract_changelog_section(embedded_changelog, version)
}

fn truncate_changelog_excerpt(body: String) -> Option<String> {
    let trimmed = body.trim().to_string();
    if trimmed.is_empty() {
        return None;
    }
    const MAX_BYTES: usize = 4000;
    if trimmed.len() <= MAX_BYTES {
        return Some(trimmed);
    }
    let mut end = MAX_BYTES;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    Some(trimmed[..end].trim_end().to_string())
}

/// Extract ONLY an exact `## [v<version>]` (or `## [<version>]`) section body.
fn extract_changelog_section_exact(changelog: &str, version: &str) -> Option<String> {
    let ver = version.trim().trim_start_matches(['v', 'V']);
    if ver.is_empty() {
        return None;
    }
    let mut lines_buf: Option<Vec<&str>> = None;
    for line in changelog.lines() {
        if let Some(rest) = line.strip_prefix("## [") {
            let heading_ver = rest
                .split(']')
                .next()
                .unwrap_or("")
                .trim()
                .trim_start_matches(['v', 'V']);
            if lines_buf.is_some() {
                break;
            }
            if heading_ver == ver {
                lines_buf = Some(Vec::new());
            }
            continue;
        }
        if let Some(buf) = lines_buf.as_mut() {
            buf.push(line);
        }
    }
    truncate_changelog_excerpt(lines_buf?.join("\n"))
}

/// Extract the Markdown body of the matching `## [v<version>]` (or `## [<version>]`)
/// section from `CHANGELOG.md`, falling back to the top-most release section when the
/// running version is not explicitly listed (e.g. a dev build). Truncates safely on a
/// UTF-8 character boundary.
fn extract_changelog_section(changelog: &str, version: &str) -> Option<String> {
    if let Some(exact) = extract_changelog_section_exact(changelog, version) {
        return Some(exact);
    }
    let mut first_lines: Option<Vec<&str>> = None;
    for line in changelog.lines() {
        if let Some(rest) = line.strip_prefix("## [") {
            let heading_ver = rest
                .split(']')
                .next()
                .unwrap_or("")
                .trim()
                .trim_start_matches(['v', 'V']);
            if first_lines.is_some() {
                break;
            }
            if !heading_ver.is_empty() {
                first_lines = Some(Vec::new());
            }
            continue;
        }
        if let Some(buf) = first_lines.as_mut() {
            buf.push(line);
        }
    }
    truncate_changelog_excerpt(first_lines?.join("\n"))
}

// -----------------------------------------------------------------------------
// Update Checkers (Custom Manifest, GitHub Releases, Git Source)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
struct CustomManifestAsset {
    url: String,
    #[serde(default)]
    sha256: Option<String>,
    #[serde(default)]
    pq_signature: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CustomManifest {
    version: String,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    release_url: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    protocol_version: Option<u32>,
    #[serde(default)]
    removed_apis: Vec<String>,
    #[serde(default)]
    assets: HashMap<String, CustomManifestAsset>,
    #[serde(default)]
    components: HashMap<String, HashMap<String, CustomManifestAsset>>,
}

struct SuppliedToolSpec {
    name: &'static str,
    cargo_package: &'static str,
    description: &'static str,
    bundle_group: &'static str,
}

const SUPPLIED_COMPANION_TOOLS: &[SuppliedToolSpec] = &[
    SuppliedToolSpec {
        name: "metrodeck",
        cargo_package: "metrodeck-cli",
        description: "MetroDeck control-plane CLI",
        bundle_group: "core",
    },
    SuppliedToolSpec {
        name: "mdt",
        cargo_package: "mdt-cli",
        description: "MetroDeck tools & manifest CLI",
        bundle_group: "tools",
    },
    SuppliedToolSpec {
        name: "mdt-invoice",
        cargo_package: "mdt-invoice",
        description: "2-phase human-approved invoicing tool",
        bundle_group: "tools",
    },
    SuppliedToolSpec {
        name: "mdt-stt",
        cargo_package: "mdt-stt",
        description: "Local & OpenAI-compatible speech-to-text provider",
        bundle_group: "tools",
    },
    SuppliedToolSpec {
        name: "mdt-ups-collector",
        cargo_package: "mdt-ups-collector",
        description: "Linux host & NUT UPS telemetry collector",
        bundle_group: "tools",
    },
];

fn platform_release_suffix() -> &'static str {
    let target = DAEMON_TARGET_TRIPLE;
    if target.contains("windows") {
        "windows-x86_64"
    } else if target.contains("apple") || target.contains("darwin") {
        "darwin-aarch64"
    } else if target.contains("aarch64") || target.contains("arm64") {
        "linux-aarch64"
    } else {
        "linux-x86_64"
    }
}

fn companion_binary_filename(base: &str) -> String {
    if cfg!(windows) {
        format!("{base}.exe")
    } else {
        base.to_string()
    }
}

fn companion_cli_asset_name() -> String {
    let suffix = platform_release_suffix();
    if suffix.starts_with("windows-") {
        format!("metrodeck-{suffix}.exe")
    } else {
        format!("metrodeck-{suffix}")
    }
}

fn companion_tools_archive_name() -> String {
    let suffix = platform_release_suffix();
    if suffix.starts_with("windows-") {
        format!("metrodeck-tools-{suffix}.zip")
    } else {
        format!("metrodeck-tools-{suffix}.tar.gz")
    }
}

/// Extract the first SemVer token from `<bin> --version` stdout/stderr (e.g. `"mdt-stt 0.2.3"` -> `"0.2.3"`).
pub fn parse_version_from_cli_output(output: &str) -> Option<String> {
    for token in output.split_whitespace() {
        let cleaned = token.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.' && c != '-');
        if let Some(sv) = SemVer::parse(cleaned) {
            let formatted = match sv.pre {
                Some(pre) => format!("{}.{}.{}-{pre}", sv.major, sv.minor, sv.patch),
                None => format!("{}.{}.{}", sv.major, sv.minor, sv.patch),
            };
            return Some(formatted);
        }
    }
    None
}

/// Returns `true` when a discovered `metrodeck` binary is actually the Tauri Desktop GUI
/// executable (`MetroDeck.exe` on case-insensitive Windows NTFS or `MetroDeck.app/Contents/MacOS/MetroDeck`
/// on macOS) rather than the standalone `metrodeck` CLI binary.
///
/// Preventing this false match avoids both bogus `v0.0.0 → vX.Y.Z` UI badges (because the GUI
/// binary does not implement CLI `--version`) and accidentally overwriting the Desktop GUI binary
/// during companion CLI auto-updates.
fn is_desktop_gui_bundle_binary(bin_name: &str, candidate: &Path) -> bool {
    if !bin_name.eq_ignore_ascii_case("metrodeck") {
        return false;
    }
    let norm = candidate.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    if norm.contains(".app/contents/macos/") {
        return true;
    }
    if let Some(dir) = candidate.parent() {
        // Windows Tauri Desktop installs place `MetroDeck.exe` alongside `WebView2Loader.dll`
        // or NSIS `uninstall.exe` (and the bundled `metrodeck-daemon.exe` sidecar).
        if dir.join("WebView2Loader.dll").is_file() || dir.join("uninstall.exe").is_file() {
            return true;
        }
        // Check actual directory entry casing: the Tauri GUI productName is `MetroDeck.exe`,
        // whereas the CLI release binary is lowercase `metrodeck.exe`.
        if let Ok(rd) = std::fs::read_dir(dir) {
            for entry in rd.flatten() {
                if let Some(name) = entry.file_name().to_str() {
                    if name == "MetroDeck.exe" || name == "MetroDeck" {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn locate_companion_binary(bin_name: &str, sibling_dir: Option<&Path>) -> Option<PathBuf> {
    let fname = companion_binary_filename(bin_name);
    if let Some(dir) = sibling_dir {
        let candidate = dir.join(&fname);
        if candidate.is_file() && !is_desktop_gui_bundle_binary(bin_name, &candidate) {
            return Some(candidate);
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(&fname);
            if candidate.is_file() && !is_desktop_gui_bundle_binary(bin_name, &candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

async fn probe_binary_version(path: &Path) -> Option<String> {
    let fut = Command::new(path).arg("--version").output();
    let out = tokio::time::timeout(std::time::Duration::from_secs(2), fut)
        .await
        .ok()?
        .ok()?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    parse_version_from_cli_output(&combined)
}

async fn discover_companion_tools(
    sibling_dir: Option<&Path>,
    latest_version: Option<&str>,
    cli_asset: Option<&CustomManifestAsset>,
    tools_archive: Option<&CustomManifestAsset>,
) -> Vec<CompanionToolStatus> {
    let latest_clean = latest_version
        .map(|v| v.trim().trim_start_matches(['v', 'V']).to_string())
        .filter(|v| !v.is_empty());
    let latest_sv = latest_clean.as_deref().and_then(SemVer::parse);

    let mut out = Vec::with_capacity(SUPPLIED_COMPANION_TOOLS.len());
    for spec in SUPPLIED_COMPANION_TOOLS {
        let installed_path = locate_companion_binary(spec.name, sibling_dir);
        let installed = installed_path.is_some();
        let installed_version = match installed_path.as_deref() {
            Some(p) => probe_binary_version(p).await,
            None => None,
        };
        let update_available = if installed {
            match (
                installed_version.as_deref().and_then(SemVer::parse),
                &latest_sv,
            ) {
                (Some(cur), Some(lat)) => lat > &cur,
                _ => false,
            }
        } else {
            false
        };
        let asset = if spec.bundle_group == "core" {
            cli_asset
        } else {
            tools_archive
        };
        let default_asset_name = if spec.bundle_group == "core" {
            companion_cli_asset_name()
        } else {
            companion_tools_archive_name()
        };

        out.push(CompanionToolStatus {
            name: spec.name.to_string(),
            cargo_package: spec.cargo_package.to_string(),
            description: spec.description.to_string(),
            bundle_group: spec.bundle_group.to_string(),
            installed,
            installed_path: installed_path.map(|p| p.to_string_lossy().into_owned()),
            installed_version,
            latest_version: latest_clean.clone(),
            update_available,
            asset_name: asset
                .and_then(|a| a.name.clone())
                .or(Some(default_asset_name)),
            download_url: asset.map(|a| a.url.clone()),
            asset_sha256: asset.and_then(|a| a.sha256.clone()),
            asset_pq_signature: asset.and_then(|a| a.pq_signature.clone()),
            last_update_result: None,
        });
    }
    out
}

fn daemon_bin_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
}

fn companion_assets_from_components(
    components: &HashMap<String, HashMap<String, CustomManifestAsset>>,
) -> (Option<CustomManifestAsset>, Option<CustomManifestAsset>) {
    let cli_name = companion_cli_asset_name();
    let tools_name = companion_tools_archive_name();
    let cli = components
        .get("core")
        .and_then(|m| m.get(&cli_name))
        .cloned()
        .map(|mut a| {
            if a.name.is_none() {
                a.name = Some(cli_name.clone());
            }
            a
        });
    let tools = components
        .get("tools")
        .and_then(|m| m.get(&tools_name))
        .cloned()
        .map(|mut a| {
            if a.name.is_none() {
                a.name = Some(tools_name.clone());
            }
            a
        });
    (cli, tools)
}

/// Fetches the release's `releases.json` asset (if published) to inspect unified component URLs & SHA-256s.
async fn fetch_release_manifest_json(
    client: &reqwest::Client,
    assets: &[Value],
) -> Option<CustomManifest> {
    let manifest_url = assets.iter().find_map(|a| {
        if a.get("name")?.as_str()? == "releases.json" {
            a.get("browser_download_url")?.as_str().map(String::from)
        } else {
            None
        }
    })?;
    let validated_url = validate_custom_manifest_url(&manifest_url).ok()?;
    let resp = client
        .get(validated_url)
        .header("User-Agent", format!("metrodeck/{DAEMON_VERSION}"))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let bytes = crate::net_security::read_bounded_response_bytes(resp, 4 * 1024 * 1024)
        .await
        .ok()?;
    serde_json::from_slice::<CustomManifest>(&bytes).ok()
}

/// Lowercase hex SHA-256 of `bytes` (in-process; no reliance on `sha256sum`, which macOS lacks).
pub fn sha256_hex(bytes: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, bytes)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Finds `asset_name`'s hash in a `SHA256SUMS.txt` body (`<hex>  <name>` or `<hex> *<name>`).
pub fn sha256_from_sums(sums: &str, asset_name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        (name == asset_name && hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()))
            .then(|| hash.to_ascii_lowercase())
    })
}

/// Replaces `exe` with `staged`. Windows can't overwrite a running executable but can
/// rename it, so the current one is moved aside to `<exe>.old` first.
fn replace_executable(staged: &Path, exe: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        let old = exe.with_extension("old");
        let _ = std::fs::remove_file(&old);
        if exe.exists() {
            std::fs::rename(exe, &old)?;
        }
        if let Err(e) = std::fs::rename(staged, exe) {
            let _ = std::fs::rename(&old, exe);
            return Err(e);
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(staged, exe)
    }
}

fn pick_github_asset(assets: &[Value]) -> (Option<String>, Option<String>) {
    pick_github_asset_for_target(assets, DAEMON_TARGET_TRIPLE)
}

pub(crate) fn pick_github_asset_for_target(
    assets: &[Value],
    target_triple: &str,
) -> (Option<String>, Option<String>) {
    let target = target_triple.to_ascii_lowercase();
    let arch_hint = if target.contains("aarch64") || target.contains("arm64") {
        "aarch64"
    } else {
        "x86_64"
    };
    let os_hint = if target.contains("windows") {
        "windows"
    } else if target.contains("apple") || target.contains("darwin") {
        "darwin"
    } else {
        "linux"
    };

    // Match MetroDeck daemon release assets (`metrodeck-daemon-*` or exact target triple)
    for a in assets {
        let name = a
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let url = a
            .get("browser_download_url")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if url.is_empty() || name.ends_with(".sha256") || name.ends_with(".sig") {
            continue;
        }
        let matched = (name.contains("metrodeck-daemon")
            && (name.contains(&target) || (name.contains(os_hint) && name.contains(arch_hint))))
            || name.contains(&target);
        if matched {
            return (
                Some(url.to_string()),
                a.get("name").and_then(|v| v.as_str()).map(String::from),
            );
        }
    }
    (None, None)
}

fn validate_github_repo_slug(raw: &str) -> Result<&str, String> {
    let trimmed = raw.trim();
    let Some((owner, name)) = trimmed.split_once('/') else {
        return Err(format!(
            "invalid GitHub repo '{trimmed}': expected 'owner/repo'"
        ));
    };
    if name.contains('/') {
        return Err(format!(
            "invalid GitHub repo '{trimmed}': expected exactly one '/'"
        ));
    }
    let valid_part = |part: &str| {
        !part.is_empty()
            && part != "."
            && part != ".."
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    if !valid_part(owner) || !valid_part(name) {
        return Err(format!(
            "invalid GitHub repo '{trimmed}': only [A-Za-z0-9._-]+/[A-Za-z0-9._-]+ is permitted"
        ));
    }
    Ok(trimmed)
}

fn is_disallowed_manifest_ipv4(v4: std::net::Ipv4Addr) -> bool {
    let is_cgnat = crate::net_routes::in_cgnat(v4);
    v4.is_private()
        || v4.is_loopback()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        || is_cgnat
}

fn is_disallowed_manifest_ipv6(v6: std::net::Ipv6Addr) -> bool {
    let segs = v6.segments();
    let is_ula = (segs[0] & 0xfe00) == 0xfc00;
    let is_ll = (segs[0] & 0xffc0) == 0xfe80;
    let is_site_local = (segs[0] & 0xffc0) == 0xfec0;
    let is_nat64_well_known = segs[0] == 0x0064
        && segs[1] == 0xff9b
        && segs[2] == 0
        && segs[3] == 0
        && segs[4] == 0
        && segs[5] == 0;
    let is_nat64_local = segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 0x0001;
    let is_6to4 = segs[0] == 0x2002;
    let is_v4_compat = segs[0..6] == [0, 0, 0, 0, 0, 0];
    v6.is_loopback()
        || v6.is_unspecified()
        || v6.is_multicast()
        || is_ula
        || is_ll
        || is_site_local
        || is_nat64_well_known
        || is_nat64_local
        || is_6to4
        || is_v4_compat
        || v6.to_ipv4_mapped().is_some_and(is_disallowed_manifest_ipv4)
}

fn validate_custom_manifest_url(raw: &str) -> Result<reqwest::Url, String> {
    let trimmed = raw.trim();
    let parsed =
        reqwest::Url::parse(trimmed).map_err(|e| format!("invalid custom_manifest_url: {e}"))?;
    if parsed.scheme() != "https" {
        return Err("custom_manifest_url must use https://".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("custom_manifest_url must not contain embedded credentials".into());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "custom_manifest_url must include a host".to_string())?;
    let bare = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if bare == "localhost"
        || bare.ends_with(".localhost")
        || bare.ends_with(".local")
        || bare.ends_with(".internal")
        || bare == "metadata.google.internal"
        || bare == "metadata.goog"
    {
        return Err(format!(
            "custom_manifest_url host '{bare}' is not permitted"
        ));
    }
    if let Ok(ip) = bare.parse::<std::net::IpAddr>() {
        let blocked = match ip {
            std::net::IpAddr::V4(v4) => is_disallowed_manifest_ipv4(v4),
            std::net::IpAddr::V6(v6) => is_disallowed_manifest_ipv6(v6),
        };
        if blocked {
            return Err(format!(
                "custom_manifest_url IP '{bare}' is a private, loopback, or metadata address"
            ));
        }
    }
    Ok(parsed)
}

/// Build an HTTPS-only release download client whose redirect policy refuses HTTP downgrades
/// and any redirect to loopback, private, or cloud-metadata IP ranges.
fn build_safe_release_download_client(timeout_secs: u64) -> Result<reqwest::Client, String> {
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 5 {
            return attempt.error("too many redirects while downloading release asset");
        }
        if let Err(reason) = validate_custom_manifest_url(attempt.url().as_str()) {
            return attempt.error(format!("blocked unsafe redirect: {reason}"));
        }
        attempt.follow()
    });
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(timeout_secs))
        .redirect(policy)
        .dns_resolver(std::sync::Arc::new(
            crate::net_security::SsrfBlockingResolver::remote(),
        ))
        .build()
        .map_err(|e| format!("http client error: {e}"))
}

/// Write staged executable bytes to a brand-new unique file (`create_new(true)`) so pre-existing
/// symlinks or predictable `.new` paths can never be hijacked.
fn write_unique_staged_file(dir: &Path, prefix: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    use std::io::Write as _;
    let staged_path = dir.join(format!("{prefix}.{}", uuid::Uuid::now_v7().simple()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o755);
    }
    let mut f = opts
        .open(&staged_path)
        .map_err(|e| format!("failed creating unique staged file {}: {e}", staged_path.display()))?;
    f.write_all(bytes)
        .map_err(|e| format!("failed writing staged binary {}: {e}", staged_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&staged_path, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("chmod +x staged binary failed: {e}"))?;
    }
    Ok(staged_path)
}

async fn check_custom_manifest(url: &str, channel: &str) -> Result<UpdateCheckResult, String> {
    let validated_url = validate_custom_manifest_url(url)?;
    let client = build_safe_release_download_client(12)?;
    let resp = client
        .get(validated_url)
        .header("User-Agent", format!("metrodeck/{DAEMON_VERSION}"))
        .send()
        .await
        .map_err(|e| format!("failed to fetch manifest {url}: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("manifest returned HTTP {}", resp.status()));
    }
    let bytes = crate::net_security::read_bounded_response_bytes(resp, 4 * 1024 * 1024).await?;
    let manifest: CustomManifest = serde_json::from_slice(&bytes)
        .map_err(|e| format!("invalid manifest JSON: {e}"))?;

    let cur = SemVer::parse(DAEMON_VERSION);
    let avail = SemVer::parse(&manifest.version);
    let version_is_newer = match (&cur, &avail) {
        (Some(c), Some(a)) => a > c,
        _ => manifest.version.trim_start_matches('v') != DAEMON_VERSION,
    };
    let asset = manifest.assets.get(DAEMON_TARGET_TRIPLE);
    let update_available = version_is_newer && asset.is_some();
    if let Some(a) = asset {
        validate_custom_manifest_url(&a.url)
            .map_err(|e| format!("invalid release asset.url in custom manifest: {e}"))?;
    }
    let drift = detect_binary_drift();
    let avail_str = manifest.version.trim_start_matches(['v', 'V']).to_string();
    let (cli_asset, tools_archive) = companion_assets_from_components(&manifest.components);
    let bin_dir = daemon_bin_dir();
    let companion_tools = discover_companion_tools(
        bin_dir.as_deref(),
        Some(&avail_str),
        cli_asset.as_ref(),
        tools_archive.as_ref(),
    )
    .await;

    Ok(UpdateCheckResult {
        checked_at: Utc::now(),
        channel: channel.to_string(),
        source: "custom_manifest".to_string(),
        current_version: DAEMON_VERSION.to_string(),
        available_version: Some(avail_str.clone()),
        update_available,
        restart_required: drift,
        release_url: manifest.release_url,
        release_notes: manifest.notes,
        published_at: manifest.published_at,
        asset_url: asset.map(|a| a.url.clone()),
        asset_name: asset.and_then(|a| a.name.clone()),
        asset_sha256: asset.and_then(|a| a.sha256.clone()),
        asset_pq_signature: asset.and_then(|a| a.pq_signature.clone()),
        incoming_commits: Vec::new(),
        status_message: if update_available {
            format!("Update v{avail_str} available from custom manifest.")
        } else if version_is_newer {
            format!(
                "Release v{avail_str} is still building for {DAEMON_TARGET_TRIPLE} — update will appear once its binary is published."
            )
        } else if drift {
            "On-disk binary is newer than the running daemon — restart to activate.".into()
        } else {
            format!("Up to date (v{DAEMON_VERSION}).")
        },
        target_protocol_version: manifest.protocol_version,
        removed_apis: manifest.removed_apis,
        companion_tools,
    })
}

/// Extracts a valid 64-hex SHA-256 checksum from a GitHub release asset's `digest` field
/// (e.g. `"sha256:<hex>"`), if present.
fn sha256_from_github_asset_digest(assets: &[Value], asset_name: &str) -> Option<String> {
    let digest = assets.iter().find_map(|a| {
        if a.get("name")?.as_str()? == asset_name {
            a.get("digest")?.as_str()
        } else {
            None
        }
    })?;
    let hex = digest
        .trim()
        .strip_prefix("sha256:")
        .or_else(|| digest.trim().strip_prefix("SHA256:"))
        .unwrap_or_else(|| digest.trim())
        .to_ascii_lowercase();
    (hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit())).then_some(hex)
}

/// Downloads the release's `SHA256SUMS.txt` (if published) and returns `asset_name`'s hash.
/// Requires a redirect-capable HTTPS client (such as `build_safe_release_download_client`) because
/// GitHub `browser_download_url` always responds with HTTP 302 to `release-assets.githubusercontent.com`.
async fn fetch_release_sha256(
    client: &reqwest::Client,
    assets: &[Value],
    asset_name: &str,
) -> Option<String> {
    let sums_url = assets.iter().find_map(|a| {
        if a.get("name")?.as_str()? == "SHA256SUMS.txt" {
            a.get("browser_download_url")?.as_str().map(String::from)
        } else {
            None
        }
    })?;
    let validated_url = validate_custom_manifest_url(&sums_url).ok()?;
    let resp = client
        .get(validated_url)
        .header("User-Agent", format!("metrodeck/{DAEMON_VERSION}"))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let bytes = crate::net_security::read_bounded_response_bytes(resp, 1024 * 1024)
        .await
        .ok()?;
    let body = String::from_utf8_lossy(&bytes);
    sha256_from_sums(&body, asset_name)
}

/// Select the highest non-draft GitHub release matching `allow_prerelease` and (when provided)
/// capped at `<= target_cap` so client-version fleet sync never jumps past the highest client.
pub(crate) fn select_best_github_release<'a>(
    releases: &'a [Value],
    allow_prerelease: bool,
    target_cap: Option<&SemVer>,
) -> Option<(SemVer, &'a Value)> {
    let mut best: Option<(SemVer, &'a Value)> = None;
    for rel in releases {
        if rel.get("draft").and_then(|v| v.as_bool()).unwrap_or(false) {
            continue;
        }
        let is_pre = rel
            .get("prerelease")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if is_pre && !allow_prerelease {
            continue;
        }
        let tag = rel.get("tag_name").and_then(|v| v.as_str()).unwrap_or("");
        let Some(ver) = SemVer::parse(tag) else {
            continue;
        };
        if ver.is_prerelease() && !allow_prerelease {
            continue;
        }
        if let Some(cap) = target_cap {
            if &ver > cap {
                continue;
            }
        }
        if best.as_ref().map(|(b, _)| &ver > b).unwrap_or(true) {
            best = Some((ver, rel));
        }
    }
    best
}

/// Select the highest non-draft GitHub release matching `allow_prerelease`, capped at
/// `<= target_cap`, AND containing a downloadable binary for `target_triple`.
///
/// Prevents advertising a partially-published release (e.g. while macOS arm64 is still building
/// or queued) as "update ready" on a platform whose binary does not exist yet.
pub(crate) fn select_best_github_release_for_target<'a>(
    releases: &'a [Value],
    allow_prerelease: bool,
    target_cap: Option<&SemVer>,
    target_triple: &str,
) -> Option<(SemVer, &'a Value)> {
    let mut best: Option<(SemVer, &'a Value)> = None;
    for rel in releases {
        if rel.get("draft").and_then(|v| v.as_bool()).unwrap_or(false) {
            continue;
        }
        let is_pre = rel
            .get("prerelease")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if is_pre && !allow_prerelease {
            continue;
        }
        let tag = rel.get("tag_name").and_then(|v| v.as_str()).unwrap_or("");
        let Some(ver) = SemVer::parse(tag) else {
            continue;
        };
        if ver.is_prerelease() && !allow_prerelease {
            continue;
        }
        if let Some(cap) = target_cap {
            if &ver > cap {
                continue;
            }
        }
        let assets = rel
            .get("assets")
            .and_then(|v| v.as_array())
            .map(|a| a.as_slice())
            .unwrap_or(&[]);
        if pick_github_asset_for_target(assets, target_triple).0.is_none() {
            continue;
        }
        if best.as_ref().map(|(b, _)| &ver > b).unwrap_or(true) {
            best = Some((ver, rel));
        }
    }
    best
}

/// Resolve which release should be presented to this host given the newest release overall
/// (`highest_any`) and the newest release that actually carries a binary for this host
/// (`highest_for_target`).
/// Returns `(selected_release, pending_newer_version_still_building)`.
pub(crate) fn resolve_target_ready_release<'a>(
    current: Option<&SemVer>,
    highest_any: Option<(SemVer, &'a Value)>,
    highest_for_target: Option<(SemVer, &'a Value)>,
) -> (Option<(SemVer, &'a Value)>, Option<SemVer>) {
    let pending_newer = match (&highest_any, &highest_for_target) {
        (Some((any_ver, _)), Some((target_ver, _))) if any_ver > target_ver => {
            Some(any_ver.clone())
        }
        (Some((any_ver, _)), None) if current.map(|c| any_ver > c).unwrap_or(true) => {
            Some(any_ver.clone())
        }
        _ => None,
    };

    // Prefer the highest release that ACTUALLY has a downloadable binary for this target so
    // an older client can still upgrade to the latest complete build; fall back to `highest_any`
    // only for informational metadata when no target-ready release exists at all.
    let selected = highest_for_target.or(highest_any);
    (selected, pending_newer)
}

async fn check_github_releases(
    state: &AppState,
    repo: &str,
    channel: &str,
    target_cap: Option<&SemVer>,
) -> Result<UpdateCheckResult, String> {
    let repo = validate_github_repo_slug(repo)?;
    let client =
        crate::net_security::build_remote_http_client(std::time::Duration::from_secs(12))?;
    let url = format!("https://api.github.com/repos/{repo}/releases?per_page=25");
    let mut req = client
        .get(&url)
        .header("User-Agent", format!("metrodeck/{DAEMON_VERSION}"))
        .header("Accept", "application/vnd.github+json");

    // Optionally authenticate with isolated MetroDeck GitHub integration if connected
    // so private forks/releases work seamlessly.
    if let Ok(list) = state.integrations.list() {
        if let Some(gh) = list.into_iter().find(|i| {
            i.provider == metrodeck_protocol::AiProviderKind::Github
                && i.status == metrodeck_protocol::IntegrationStatus::Connected
        }) {
            if let Some(token) = state.integrations.read_secret(&gh.id) {
                req = req.header("Authorization", format!("Bearer {token}"));
            }
        }
    }

    let resp = req
        .send()
        .await
        .map_err(|e| format!("GitHub releases request failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "GitHub releases ({repo}) returned HTTP {}",
            resp.status()
        ));
    }
    let releases: Vec<Value> = resp
        .json()
        .await
        .map_err(|e| format!("invalid GitHub releases JSON: {e}"))?;

    let allow_prerelease = matches!(channel, "alpha" | "beta" | "nightly");
    let cur_ver = SemVer::parse(DAEMON_VERSION);
    let highest_any = select_best_github_release(&releases, allow_prerelease, target_cap);
    let highest_for_target = select_best_github_release_for_target(
        &releases,
        allow_prerelease,
        target_cap,
        DAEMON_TARGET_TRIPLE,
    );
    let (best, pending_newer_ver) =
        resolve_target_ready_release(cur_ver.as_ref(), highest_any, highest_for_target);

    let drift = detect_binary_drift();
    let bin_dir = daemon_bin_dir();
    let Some((best_ver, rel)) = best else {
        let companion_tools =
            discover_companion_tools(bin_dir.as_deref(), Some(DAEMON_VERSION), None, None).await;
        return Ok(UpdateCheckResult {
            checked_at: Utc::now(),
            channel: channel.to_string(),
            source: "github_releases".to_string(),
            current_version: DAEMON_VERSION.to_string(),
            available_version: None,
            update_available: false,
            restart_required: drift,
            release_url: Some(format!("https://github.com/{repo}/releases")),
            release_notes: None,
            published_at: None,
            asset_url: None,
            asset_name: None,
            asset_sha256: None,
            asset_pq_signature: None,
            incoming_commits: Vec::new(),
            status_message: if drift {
                "Newer local binary detected on disk — restart daemon to activate.".into()
            } else {
                format!("No published {channel} releases found on {repo} yet (running v{DAEMON_VERSION}).")
            },
            target_protocol_version: None,
            removed_apis: Vec::new(),
            companion_tools,
        });
    };

    let avail_str = rel
        .get("tag_name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim_start_matches(['v', 'V'])
        .to_string();
    let assets = rel
        .get("assets")
        .and_then(|v| v.as_array())
        .map(|a| a.as_slice())
        .unwrap_or(&[]);
    let (asset_url, asset_name) = pick_github_asset(assets);
    let version_is_newer = cur_ver.map(|c| best_ver > c).unwrap_or(false);
    // Never advertise an update as ready unless this release actually provides a downloadable
    // binary for THIS host's architecture/OS.
    let update_available = version_is_newer && asset_url.is_some();
    // GitHub `browser_download_url` assets (`SHA256SUMS.txt`, `releases.json`) always respond
    // with HTTP 302 to `release-assets.githubusercontent.com`. Use a separate unauthenticated
    // redirect-following HTTPS client so the API Bearer token is never leaked on redirects and
    // every redirect hop is validated against SSRF/HTTPS-downgrade rules.
    let asset_client = build_safe_release_download_client(15)?;
    let rel_manifest = fetch_release_manifest_json(&asset_client, assets).await;
    let manifest_daemon_asset = rel_manifest.as_ref().and_then(|m| {
        m.assets.get(DAEMON_TARGET_TRIPLE).or_else(|| {
            let name = asset_name.as_deref()?;
            m.components.get("core").and_then(|c| c.get(name))
        })
    });
    let mut asset_sha256 = match &asset_name {
        Some(name) => fetch_release_sha256(&asset_client, assets, name).await,
        None => None,
    };
    if asset_sha256.is_none() {
        asset_sha256 = manifest_daemon_asset.and_then(|a| a.sha256.clone());
    }
    if asset_sha256.is_none() {
        if let Some(name) = asset_name.as_deref() {
            asset_sha256 = sha256_from_github_asset_digest(assets, name);
        }
    }
    let asset_pq_signature = manifest_daemon_asset.and_then(|a| a.pq_signature.clone());

    // Inspect unified releases.json (if present) for supplied CLI & companion tool URLs + SHA-256s
    let (mut cli_asset, tools_archive) = match rel_manifest.as_ref() {
        Some(m) => companion_assets_from_components(&m.components),
        None => (None, None),
    };
    if cli_asset.is_none() {
        let cli_name = companion_cli_asset_name();
        if let Some(url) = assets.iter().find_map(|a| {
            if a.get("name")?.as_str()? == cli_name {
                a.get("browser_download_url")?.as_str().map(String::from)
            } else {
                None
            }
        }) {
            let sha = fetch_release_sha256(&asset_client, assets, &cli_name)
                .await
                .or_else(|| sha256_from_github_asset_digest(assets, &cli_name));
            cli_asset = Some(CustomManifestAsset {
                url,
                sha256: sha,
                pq_signature: None,
                name: Some(cli_name),
            });
        }
    }
    let companion_tools = discover_companion_tools(
        bin_dir.as_deref(),
        Some(&avail_str),
        cli_asset.as_ref(),
        tools_archive.as_ref(),
    )
    .await;

    Ok(UpdateCheckResult {
        checked_at: Utc::now(),
        channel: channel.to_string(),
        source: "github_releases".to_string(),
        current_version: DAEMON_VERSION.to_string(),
        available_version: Some(avail_str.clone()),
        update_available,
        restart_required: drift,
        release_url: rel
            .get("html_url")
            .and_then(|v| v.as_str())
            .map(String::from),
        release_notes: rel.get("body").and_then(|v| v.as_str()).map(String::from),
        published_at: rel
            .get("published_at")
            .and_then(|v| v.as_str())
            .map(String::from),
        asset_url,
        asset_name,
        asset_sha256,
        asset_pq_signature,
        incoming_commits: Vec::new(),
        status_message: if update_available {
            format!("New {channel} release v{avail_str} is available.")
        } else if let Some(ref pending_ver) = pending_newer_ver {
            format!(
                "Release v{pending_ver} is still building for {DAEMON_TARGET_TRIPLE} — update will appear automatically once all platform binaries finish publishing."
            )
        } else if drift {
            "On-disk binary is newer than the running daemon — restart to activate.".into()
        } else {
            format!("You are running the latest {channel} release (v{DAEMON_VERSION}).")
        },
        target_protocol_version: None,
        removed_apis: Vec::new(),
        companion_tools,
    })
}

async fn check_git_workspace_updates(cfg: &UpdateConfig) -> UpdateCheckResult {
    let drift = detect_binary_drift();
    let bin_dir = daemon_bin_dir();
    let Some(repo_str) = cfg.source_repo_dir.as_deref() else {
        let companion_tools =
            discover_companion_tools(bin_dir.as_deref(), Some(DAEMON_VERSION), None, None).await;
        return UpdateCheckResult {
            checked_at: Utc::now(),
            channel: "git".into(),
            source: "git".into(),
            current_version: DAEMON_VERSION.into(),
            available_version: None,
            update_available: false,
            restart_required: drift,
            release_url: None,
            release_notes: None,
            published_at: None,
            asset_url: None,
            asset_name: None,
            asset_sha256: None,
            asset_pq_signature: None,
            incoming_commits: Vec::new(),
            status_message:
                "No local git source workspace detected; switch channel to Stable/Beta or set a Custom Manifest URL."
                    .into(),
            target_protocol_version: None,
            removed_apis: Vec::new(),
            companion_tools,
        };
    };

    let repo = Path::new(repo_str);
    let snap = inspect_git_repo(repo, true).await;
    let mut incoming_commits = Vec::new();
    let mut behind = 0u32;
    let mut has_remote = false;
    let mut source_ver: Option<String> = None;
    let mut source_sha_differs = false;

    if let Some(ref s) = snap {
        behind = s.behind_count;
        has_remote = s.remote_url.is_some();
        source_ver = s.package_version.clone();
        if s.head_sha != DAEMON_GIT_SHA && DAEMON_GIT_SHA != "unknown" {
            source_sha_differs = true;
        }
        if behind > 0 {
            if let Some(raw) = run_git_capture(
                repo,
                &[
                    "log",
                    "HEAD..@{u}",
                    "--max-count=15",
                    "--pretty=format:%h\t%s\t%an\t%cs",
                ],
            )
            .await
            {
                for line in raw.lines() {
                    let cols: Vec<&str> = line.split('\t').collect();
                    if cols.len() >= 4 {
                        incoming_commits.push(IncomingCommit {
                            sha: cols[0].to_string(),
                            subject: cols[1].to_string(),
                            author: cols[2].to_string(),
                            date: cols[3].to_string(),
                        });
                    }
                }
            }
        }
    }

    let manifest_bump = source_ver
        .as_deref()
        .and_then(SemVer::parse)
        .zip(SemVer::parse(DAEMON_VERSION))
        .map(|(s, c)| s > c)
        .unwrap_or(false);

    let update_available = behind > 0 || manifest_bump || source_sha_differs;
    let status_message = if drift {
        "Newer compiled metrodeck-daemon binary is already on disk — restart daemon to activate.".into()
    } else if behind > 0 {
        format!("{behind} new commit(s) available on upstream git branch.")
    } else if manifest_bump {
        format!(
            "Local workspace Cargo.toml is at v{} (running daemon is v{DAEMON_VERSION}) — rebuild & restart to activate.",
            source_ver.as_deref().unwrap_or("")
        )
    } else if source_sha_differs {
        format!(
            "Local git HEAD ({}) is ahead of running daemon build ({DAEMON_GIT_SHA}) — rebuild & restart to activate.",
            snap.as_ref().map(|s| s.head_sha.as_str()).unwrap_or("?")
        )
    } else if !has_remote {
        format!("Running v{DAEMON_VERSION} ({DAEMON_GIT_SHA}) from local git workspace (no remote configured yet).")
    } else {
        format!("Up to date with git upstream (v{DAEMON_VERSION} @ {DAEMON_GIT_SHA}).")
    };

    let avail = source_ver.or_else(|| Some(DAEMON_VERSION.into()));
    let companion_tools =
        discover_companion_tools(bin_dir.as_deref(), avail.as_deref(), None, None).await;

    UpdateCheckResult {
        checked_at: Utc::now(),
        channel: "git".into(),
        source: "git".into(),
        current_version: DAEMON_VERSION.into(),
        available_version: avail,
        update_available,
        restart_required: drift,
        release_url: None,
        release_notes: None,
        published_at: None,
        asset_url: None,
        asset_name: None,
        asset_sha256: None,
        asset_pq_signature: None,
        incoming_commits,
        status_message,
        target_protocol_version: None,
        removed_apis: Vec::new(),
        companion_tools,
    }
}

pub async fn run_update_check(state: &AppState) -> UpdateCheckResult {
    run_update_check_for_target(state, None).await
}

pub async fn run_update_check_for_target(
    state: &AppState,
    target_version: Option<&str>,
) -> UpdateCheckResult {
    let cfg = load_update_config(state);
    let target_cap = target_version
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(SemVer::parse);
    let result = if let Some(url) = cfg
        .custom_manifest_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match check_custom_manifest(url, &cfg.channel).await {
            Ok(r) => r,
            Err(e) => {
                let bin_dir = daemon_bin_dir();
                let companion_tools =
                    discover_companion_tools(bin_dir.as_deref(), Some(DAEMON_VERSION), None, None)
                        .await;
                UpdateCheckResult {
                    checked_at: Utc::now(),
                    channel: cfg.channel.clone(),
                    source: "custom_manifest".into(),
                    current_version: DAEMON_VERSION.into(),
                    available_version: None,
                    update_available: false,
                    restart_required: detect_binary_drift(),
                    release_url: None,
                    release_notes: None,
                    published_at: None,
                    asset_url: None,
                    asset_name: None,
                    asset_sha256: None,
                    asset_pq_signature: None,
                    incoming_commits: Vec::new(),
                    status_message: e,
                    target_protocol_version: None,
                    removed_apis: Vec::new(),
                    companion_tools,
                }
            }
        }
    } else if matches!(cfg.channel.as_str(), "branch" | "git") {
        check_git_workspace_updates(&cfg).await
    } else {
        match check_github_releases(state, &cfg.release_repo, &cfg.channel, target_cap.as_ref())
            .await
        {
            Ok(r) => r,
            Err(err_msg) => {
                // Gracefully fall back to local git/binary status if GitHub is unreachable or repo has no releases yet
                let mut fallback = check_git_workspace_updates(&cfg).await;
                fallback.channel = cfg.channel.clone();
                fallback.status_message = format!(
                    "{err_msg}. Local status: {}",
                    fallback.status_message
                );
                fallback
            }
        }
    };

    if target_cap.is_none() {
        if let Ok(mut guard) = runtime_state().lock() {
            guard.last_check = Some(result.clone());
            if result.restart_required {
                guard.job.restart_required = true;
            }
        }
    }
    result
}

// -----------------------------------------------------------------------------
// Update Execution (Git Rebuild or Release Download + Atomic Swap) & Rollback
// -----------------------------------------------------------------------------

#[derive(Debug, Deserialize, Default)]
pub struct ApplyUpdateRequest {
    /// `"auto"` | `"git"` | `"release"`
    #[serde(default)]
    pub strategy: Option<String>,
    #[serde(default)]
    pub rebuild_dashboard: bool,
    #[serde(default)]
    pub auto_restart: bool,
    /// Optional target SemVer cap (used by fleet client-version auto-sync so remote daemons
    /// update strictly up to the highest observed client version without jumping ahead).
    #[serde(default)]
    pub target_version: Option<String>,
}

async fn execute_update_job(state: AppState, req: ApplyUpdateRequest) {
    let cfg = load_update_config(&state);
    let check = run_update_check_for_target(&state, req.target_version.as_deref()).await;
    if req.target_version.is_some() && !check.update_available && !check.restart_required {
        let msg = if check.status_message.trim().is_empty() {
            format!("Already running v{} (at or above requested target).", check.current_version)
        } else {
            check.status_message.clone()
        };
        if let Ok(mut guard) = runtime_state().lock() {
            guard.job.state = "completed".into();
            guard.job.finished_at = Some(Utc::now());
            guard.job.message = Some(msg.clone());
            guard.job.error = None;
            guard.job.restart_required = false;
            guard.job.logs.push(format!("[completed] {msg}"));
        }
        return;
    }

    let strategy = match req.strategy.as_deref().unwrap_or("auto") {
        "git" => "git",
        "release" => "release",
        _ => {
            if check.asset_url.is_some() && cfg.channel != "git" {
                "release"
            } else if cfg.source_repo_dir.is_some()
                && (cfg.channel == "git" || detect_source_repo_dir().is_some())
            {
                // Only fall back to rebuilding from source when this daemon actually runs from
                // (or was pointed at) a source checkout. A release build that merely finds a
                // MetroDeck project workspace must not try to compile it: that can't update the
                // desktop app, and a release with no asset for this platform should say so.
                "git"
            } else {
                "release"
            }
        }
    };

    if let Ok(mut guard) = runtime_state().lock() {
        guard.job.strategy = Some(strategy.to_string());
    }

    let outcome: Result<String, String> = match strategy {
        "git" => apply_git_source_update(&cfg, req.rebuild_dashboard).await,
        "release" => apply_release_binary_update(&cfg, &check).await,
        other => Err(format!("unknown update strategy '{other}'")),
    };

    match outcome {
        Ok(msg) => {
            // Reconcile extension & tool compatibility against the target daemon version:
            // auto-upgrade any broken extension that has a compatible newer version, and
            // auto-disable any broken extension/tool without a compatible update.
            set_job_phase(
                "installing",
                "Checking extension & tool compatibility for target version…",
            );
            let mut compat_target = crate::compat::DaemonCompatProfile::current();
            if let Some(ref avail) = check.available_version {
                if !avail.trim().is_empty() {
                    compat_target.daemon_version = avail.trim_start_matches(['v', 'V']).to_string();
                }
            }
            if let Some(proto) = check.target_protocol_version {
                compat_target.protocol_version = proto;
            }
            if !check.removed_apis.is_empty() {
                let removed: std::collections::HashSet<&str> =
                    check.removed_apis.iter().map(String::as_str).collect();
                compat_target
                    .supported_apis
                    .retain(|api| !removed.contains(api.as_str()));
            }
            let compat_res = crate::compat::reconcile_compatibility(
                &state,
                &compat_target,
                None,
                true,
                true,
            )
            .await;
            for ext in &compat_res.extensions {
                match ext.action_taken.as_str() {
                    "upgraded" => push_job_log(format!(
                        "[compat] Auto-updated {} (v{} → v{}) for daemon v{} compatibility",
                        ext.name,
                        ext.current_version,
                        ext.upgraded_to.as_deref().unwrap_or("?"),
                        compat_target.daemon_version
                    )),
                    "disabled" => push_job_log(format!(
                        "[compat] Auto-disabled {} (v{}): {}",
                        ext.name,
                        ext.current_version,
                        ext.report.reasons.join("; ")
                    )),
                    "re_enabled" => push_job_log(format!(
                        "[compat] Re-enabled {} (compatible with daemon v{})",
                        ext.name, compat_target.daemon_version
                    )),
                    _ => {}
                }
            }
            for tool in &compat_res.tools {
                if tool.action_taken == "disabled" {
                    push_job_log(format!(
                        "[compat] Auto-disabled standalone tool '{}': {}",
                        tool.name,
                        tool.report.reasons.join("; ")
                    ));
                }
            }
            push_job_log(format!(
                "[compat] Checked {} tool(s)/extension(s): {} compatible, {} auto-updated, {} auto-disabled.",
                compat_res.summary.total_checked,
                compat_res.summary.compatible_count,
                compat_res.summary.auto_upgraded_count,
                compat_res.summary.auto_disabled_count,
            ));

            if req.auto_restart {
                if let Ok(mut guard) = runtime_state().lock() {
                    guard.job.state = "restarting".into();
                    guard.job.finished_at = None;
                    guard.job.message = Some(msg.clone());
                    guard.job.error = None;
                    guard.job.restart_required = true;
                    guard.job.compatibility_summary = Some(compat_res.summary.clone());
                    guard.job.logs.push(format!("[restarting] {msg}"));
                }
            } else if let Ok(mut guard) = runtime_state().lock() {
                guard.job.state = "completed".into();
                guard.job.finished_at = Some(Utc::now());
                guard.job.message = Some(msg.clone());
                guard.job.error = None;
                guard.job.restart_required = true;
                guard.job.compatibility_summary = Some(compat_res.summary.clone());
                guard.job.logs.push(format!("[completed] {msg}"));
            }
            let _ = state.store.append_event(
                "system.update_applied",
                None,
                None,
                json!({
                    "strategy": strategy,
                    "message": msg,
                    "compatibility_summary": compat_res.summary,
                }),
            );
            emit_update_state_changed(&state);
            if req.auto_restart {
                tokio::spawn(restart_when_compute_jobs_finish(state.clone()));
            }
        }
        Err(err) => {
            if let Ok(mut guard) = runtime_state().lock() {
                guard.job.state = "failed".into();
                guard.job.finished_at = Some(Utc::now());
                guard.job.error = Some(err.clone());
                guard.job.logs.push(format!("[failed] {err}"));
            }
            emit_update_state_changed(&state);
        }
    }
}

/// `cargo` / `npm` as commands that still work when the daemon was started without the login
/// shell's PATH (macOS app launched from Finder, launchd, systemd, Windows services): rustup and
/// Homebrew install into folders that are only on PATH through shell profiles.
fn build_tool_command(name: &str) -> Command {
    let Some(path) = locate_build_tool(name) else {
        return Command::new(name);
    };
    let mut cmd = Command::new(&path);
    // npm's launcher runs `env node`, and cargo calls rustc/rustup proxies by name, so the tool's
    // own folder has to be on the child's PATH too.
    if let Some(dir) = path.parent() {
        let mut dirs = vec![dir.to_path_buf()];
        if let Some(cur) = std::env::var_os("PATH") {
            dirs.extend(std::env::split_paths(&cur));
        }
        if let Ok(joined) = std::env::join_paths(dirs) {
            cmd.env("PATH", joined);
        }
    }
    cmd
}

fn locate_build_tool(name: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    dirs.extend(build_tool_fallback_dirs(home.map(PathBuf::from)));
    locate_build_tool_in(name, dirs)
}

fn locate_build_tool_in(name: &str, dirs: Vec<PathBuf>) -> Option<PathBuf> {
    let file_names: Vec<String> = if cfg!(windows) {
        vec![format!("{name}.exe"), format!("{name}.cmd")]
    } else {
        vec![name.to_string()]
    };
    dirs.into_iter()
        .flat_map(|d| file_names.iter().map(move |f| d.join(f)))
        .find(|p| p.is_file())
}

fn build_tool_fallback_dirs(home: Option<PathBuf>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(cargo_home) = std::env::var_os("CARGO_HOME") {
        dirs.push(PathBuf::from(cargo_home).join("bin"));
    }
    if let Some(home) = home {
        dirs.push(home.join(".cargo").join("bin"));
        dirs.push(home.join(".volta").join("bin"));
    }
    for prefix in ["/opt/homebrew", "/usr/local"] {
        dirs.push(PathBuf::from(prefix).join("bin"));
        // Versioned Homebrew Node formulae (node@24, …) are keg-only: not linked into bin/.
        if let Ok(entries) = std::fs::read_dir(PathBuf::from(prefix).join("opt")) {
            let mut kegs: Vec<PathBuf> = entries
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with("node"))
                .map(|e| e.path().join("bin"))
                .collect();
            kegs.sort();
            kegs.reverse();
            dirs.extend(kegs);
        }
    }
    if cfg!(windows) {
        if let Some(pf) = std::env::var_os("ProgramFiles") {
            dirs.push(PathBuf::from(pf).join("nodejs"));
        }
    }
    dirs
}

async fn apply_git_source_update(
    cfg: &UpdateConfig,
    rebuild_dashboard: bool,
) -> Result<String, String> {
    let repo_str = cfg
        .source_repo_dir
        .as_deref()
        .ok_or_else(|| "No local source repository configured for git update.".to_string())?;
    let repo = Path::new(repo_str);

    // 1. Pull if remote is configured and working tree is clean
    let snap = inspect_git_repo(repo, true).await;
    if let Some(ref s) = snap {
        if s.remote_url.is_some() && s.behind_count > 0 {
            if s.dirty {
                push_job_log(
                    "Working tree has uncommitted edits — skipping git pull and rebuilding current workspace.",
                );
            } else {
                set_job_phase("pulling", "Pulling latest commits from origin…");
                let pull = Command::new("git")
                    .current_dir(repo)
                    .args(["pull", "--ff-only"])
                    .output()
                    .await
                    .map_err(|e| format!("git pull failed: {e}"))?;
                if !pull.status.success() {
                    return Err(format!(
                        "git pull --ff-only failed: {}",
                        String::from_utf8_lossy(&pull.stderr).trim()
                    ));
                }
                push_job_log(String::from_utf8_lossy(&pull.stdout).trim().to_string());
            }
        }
    }

    // 2. Rebuild metrodeck-daemon matching current profile (debug or release)
    let is_release = DAEMON_BUILD_PROFILE == "release";
    set_job_phase(
        "building",
        if is_release {
            "Building metrodeck-daemon (release profile)…"
        } else {
            "Building metrodeck-daemon (debug profile)…"
        },
    );
    let mut build_cmd = build_tool_command("cargo");
    build_cmd
        .current_dir(repo)
        .args(["build", "--bin", "metrodeck-daemon"]);
    if is_release {
        build_cmd.arg("--release");
    }
    let build_out = build_cmd
        .output()
        .await
        .map_err(|e| format!("failed to run cargo build: {e}"))?;
    if !build_out.status.success() {
        let stderr = String::from_utf8_lossy(&build_out.stderr);
        let tail: String = stderr
            .lines()
            .rev()
            .take(15)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n");
        return Err(format!("cargo build --bin metrodeck-daemon failed:\n{tail}"));
    }
    push_job_log("Built metrodeck-daemon successfully.");

    // 2b. Auto-rebuild & swap any already-installed supplied companion tools (`metrodeck`, `mdt-*`)
    let bin_dir = daemon_bin_dir();
    let installed_companions: Vec<(String, String, PathBuf)> = SUPPLIED_COMPANION_TOOLS
        .iter()
        .filter_map(|spec| {
            locate_companion_binary(spec.name, bin_dir.as_deref())
                .map(|p| (spec.name.to_string(), spec.cargo_package.to_string(), p))
        })
        .collect();
    if !installed_companions.is_empty() {
        let names: Vec<&str> = installed_companions.iter().map(|(n, _, _)| n.as_str()).collect();
        set_job_phase(
            "building",
            format!("Rebuilding installed companion tools ({})…", names.join(", ")),
        );
        let mut tcmd = build_tool_command("cargo");
        tcmd.current_dir(repo).arg("build");
        if is_release {
            tcmd.arg("--release");
        }
        for (bin_name, pkg, _) in &installed_companions {
            tcmd.args(["-p", pkg, "--bin", bin_name]);
        }
        match tcmd.output().await {
            Ok(out) if out.status.success() => {
                let target_dir = std::env::var_os("CARGO_TARGET_DIR")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| repo.join("target"))
                    .join(if is_release { "release" } else { "debug" });
                let mut updated_names = Vec::new();
                for (bin_name, _, dest_path) in &installed_companions {
                    let built = target_dir.join(companion_binary_filename(bin_name));
                    if !built.is_file() {
                        push_job_log(format!("[tools] Built artifact missing for {bin_name}, skipping swap."));
                        continue;
                    }
                    if let Err(e) = swap_companion_binary(&built, dest_path) {
                        push_job_log(format!("[tools] Warning: failed updating {bin_name}: {e}"));
                    } else {
                        updated_names.push(bin_name.clone());
                    }
                }
                if !updated_names.is_empty() {
                    push_job_log(format!(
                        "[tools] Auto-updated installed companion tool(s): {}",
                        updated_names.join(", ")
                    ));
                }
            }
            Ok(out) => {
                push_job_log(format!(
                    "[tools] Warning: companion tool rebuild failed (core daemon update unaffected): {}",
                    String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("cargo build failed")
                ));
            }
            Err(e) => {
                push_job_log(format!(
                    "[tools] Warning: could not run cargo build for companion tools: {e}"
                ));
            }
        }
    }

    // 3. Optionally rebuild Vue UI bundle (monorepo ui/ or legacy sibling repo)
    if rebuild_dashboard {
        if let Some(dash_str) = cfg.dashboard_repo_dir.as_deref() {
            let dash = Path::new(dash_str);
            if dash.join("package.json").is_file() {
                set_job_phase("building", "Building MetroDeck UI (npm run build)…");
                let npm_out = build_tool_command("npm")
                    .current_dir(dash)
                    .args(["run", "build"])
                    .output()
                    .await
                    .map_err(|e| format!("failed to run npm run build: {e}"))?;
                if !npm_out.status.success() {
                    return Err(format!(
                        "UI npm run build failed: {}",
                        String::from_utf8_lossy(&npm_out.stderr).trim()
                    ));
                }
                push_job_log("Built UI bundle successfully.");
            }
        }
    }

    Ok("Rebuild complete. Restart metrodeck-daemon to activate the new version.".to_string())
}

/// Pure-Rust in-process SHA-256 verification (fails closed when missing or invalid).
pub fn verify_release_sha256(
    binary_bytes: &[u8],
    expected_sha256: Option<&str>,
) -> Result<String, String> {
    let expected = expected_sha256
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            "Release metadata did not supply a SHA-256 checksum — refusing to install unverified binary"
                .to_string()
        })?;
    let expected_clean = expected
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if expected_clean.len() != 64 || !expected_clean.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("Invalid expected SHA-256 format '{expected}'"));
    }
    let actual_sha256 = sha256_hex(binary_bytes);
    if !crate::auth::constant_time_eq(actual_sha256.as_bytes(), expected_clean.as_bytes()) {
        return Err(format!(
            "SHA-256 checksum mismatch: expected {expected_clean}, got {actual_sha256}"
        ));
    }
    Ok(actual_sha256)
}

/// Verify a downloaded release binary against a hybrid `Ed25519 + ML-DSA-65` (FIPS 204)
/// signature when configured or required. Returns `Ok(true)` if cryptographically verified,
/// `Ok(false)` if optional and no key/signature was present, or `Err(...)` (fail-closed)
/// on any verification failure or missing mandatory signature.
pub fn verify_release_pq_signature(
    binary_bytes: &[u8],
    asset_pq_signature: Option<&str>,
    signing_public_key: Option<&str>,
    require_pq_signature: bool,
) -> Result<bool, String> {
    let sig_opt = asset_pq_signature.map(str::trim).filter(|s| !s.is_empty());
    let pk_opt = signing_public_key.map(str::trim).filter(|s| !s.is_empty());
    match (pk_opt, sig_opt) {
        (Some(pk_raw), Some(sig_raw)) => {
            let vk = metrodeck_vault::HybridVerifyingKey::from_encoded(pk_raw)
                .map_err(|e| format!("Invalid configured hybrid PQ verifying key: {e}"))?;
            let sig = metrodeck_vault::HybridSignature::from_encoded(sig_raw)
                .map_err(|e| format!("Invalid release hybrid PQ signature: {e}"))?;
            if !vk.verify(binary_bytes, &sig) {
                return Err(
                    "Hybrid Ed25519 + ML-DSA-65 release signature verification FAILED — refusing to install binary"
                        .into(),
                );
            }
            Ok(true)
        }
        (Some(_), None) => {
            if require_pq_signature {
                Err("Release metadata did not include a hybrid PQ signature (require_pq_signature=true)".into())
            } else {
                Ok(false)
            }
        }
        (None, Some(_)) => {
            if require_pq_signature {
                Err("Hybrid PQ signature verification is required, but no signing_public_key is configured".into())
            } else {
                Ok(false)
            }
        }
        (None, None) => {
            if require_pq_signature {
                Err("Hybrid PQ signature verification is required, but neither signing_public_key nor asset_pq_signature is present".into())
            } else {
                Ok(false)
            }
        }
    }
}

/// Atomically stage, backup (`<dest>.bak.<DAEMON_VERSION>`), chmod +x, and swap a companion tool binary.
fn swap_companion_binary(src_file: &Path, dest_path: &Path) -> Result<(), String> {
    let parent = dest_path
        .parent()
        .ok_or_else(|| format!("destination '{}' has no parent directory", dest_path.display()))?;
    let fname = dest_path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| format!("invalid destination filename '{}'", dest_path.display()))?;
    let bytes = std::fs::read(src_file)
        .map_err(|e| format!("failed reading {}: {e}", src_file.display()))?;
    let staged = write_unique_staged_file(parent, &format!("{fname}.new"), &bytes)?;
    if dest_path.is_file() {
        let backup = parent.join(format!("{fname}.bak.{DAEMON_VERSION}"));
        let _ = std::fs::copy(dest_path, &backup);
    }
    replace_executable(&staged, dest_path)
        .map_err(|e| format!("failed replacing {}: {e}", dest_path.display()))?;
    Ok(())
}

/// Safely extract a `.tar.gz` or `.zip` tools bundle into `extract_dir` (rejecting path traversal)
/// and swap ONLY the supplied companion binaries whose paths are listed in `installed_targets`.
pub fn extract_and_swap_installed_companion_tools(
    archive_bytes: &[u8],
    archive_name: &str,
    expected_sha256: Option<&str>,
    installed_targets: &[(String, PathBuf)],
) -> Result<Vec<String>, String> {
    if installed_targets.is_empty() {
        return Ok(Vec::new());
    }
    verify_release_sha256(archive_bytes, expected_sha256)?;

    let tmp_root = std::env::temp_dir().join(format!(
        "mdt-tools-update-{}",
        uuid::Uuid::now_v7().simple()
    ));
    std::fs::create_dir_all(&tmp_root)
        .map_err(|e| format!("failed creating temp extract dir: {e}"))?;
    let archive_path = tmp_root.join(
        Path::new(archive_name)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("metrodeck-tools.tar.gz"),
    );
    let extract_dir = tmp_root.join("extracted");
    std::fs::create_dir_all(&extract_dir)
        .map_err(|e| format!("failed creating extract subdir: {e}"))?;

    let result = (|| -> Result<Vec<String>, String> {
        std::fs::write(&archive_path, archive_bytes)
            .map_err(|e| format!("failed writing temp archive: {e}"))?;

        const MAX_COMPANION_EXTRACT_BYTES: u64 = 512 * 1024 * 1024;
        if archive_name.ends_with(".zip") {
            crate::net_security::safe_extract_zip(
                archive_bytes,
                &archive_path,
                &extract_dir,
                MAX_COMPANION_EXTRACT_BYTES,
            )?;
        } else {
            crate::net_security::safe_extract_tar_gz(
                &archive_path,
                &extract_dir,
                MAX_COMPANION_EXTRACT_BYTES,
            )?;
        }

        let canonical_root = std::fs::canonicalize(&extract_dir)
            .map_err(|e| format!("canonicalize extract dir failed: {e}"))?;
        let mut found_files: HashMap<String, PathBuf> = HashMap::new();
        let mut stack = vec![extract_dir.clone()];
        while let Some(cur) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&cur) else {
                continue;
            };
            for ent in rd.flatten() {
                let p = ent.path();
                let Ok(meta) = std::fs::symlink_metadata(&p) else {
                    continue;
                };
                if meta.file_type().is_symlink() {
                    continue;
                }
                if meta.is_dir() {
                    stack.push(p);
                } else if meta.is_file() {
                    if let Ok(canon) = std::fs::canonicalize(&p) {
                        if canon.starts_with(&canonical_root) {
                            if let Some(fname) = p.file_name().and_then(|s| s.to_str()) {
                                found_files.insert(fname.to_string(), canon);
                            }
                        }
                    }
                }
            }
        }

        let mut updated = Vec::new();
        for (tool_name, dest_path) in installed_targets {
            let bin_fname = companion_binary_filename(tool_name);
            let Some(src) = found_files.get(&bin_fname) else {
                continue;
            };
            swap_companion_binary(src, dest_path)?;
            updated.push(tool_name.clone());
        }
        Ok(updated)
    })();

    let _ = std::fs::remove_dir_all(&tmp_root);
    result
}

const MAX_RELEASE_ASSET_BYTES: usize = 256 * 1024 * 1024;

/// Auto-update any already-installed supplied companion tools (`metrodeck`, `mdt`, `mdt-invoice`,
/// `mdt-stt`, `mdt-ups-collector`) from the verified release assets. Optional/non-fatal so a single
/// tool failure never blocks the core daemon update.
async fn update_installed_companion_tools_from_release(
    client: &reqwest::Client,
    cfg: &UpdateConfig,
    check: &UpdateCheckResult,
) -> Vec<String> {
    let target_ver = check.available_version.as_deref().unwrap_or("latest");
    let mut updated_names = Vec::new();
    let mut per_tool_status: HashMap<String, String> = HashMap::new();

    // 1. Standalone Core CLI (`metrodeck`) if installed and version-verified as a CLI binary
    if let Some(cli) = check
        .companion_tools
        .iter()
        .find(|t| t.bundle_group == "core" && t.installed && t.installed_version.is_some())
    {
        match (
            cli.installed_path.as_deref(),
            cli.download_url.as_deref(),
            cli.asset_sha256.as_deref(),
        ) {
            (Some(dest_str), Some(url), Some(sha)) if validate_custom_manifest_url(url).is_ok() => {
                set_job_phase("installing", format!("Auto-updating installed {} CLI…", cli.name));
                match client
                    .get(url)
                    .header("User-Agent", format!("metrodeck/{DAEMON_VERSION}"))
                    .send()
                    .await
                {
                    Ok(resp) if resp.status().is_success() => match crate::net_security::read_bounded_response_bytes(resp, MAX_RELEASE_ASSET_BYTES).await {
                        Ok(bytes) if !bytes.is_empty() => {
                            let verify_res = verify_release_sha256(&bytes, Some(sha)).and_then(|_| {
                                verify_release_pq_signature(
                                    &bytes,
                                    cli.asset_pq_signature.as_deref(),
                                    cfg.signing_public_key.as_deref(),
                                    cfg.require_pq_signature,
                                )
                            });
                            match verify_res {
                                Ok(_) => {
                                    let dest = PathBuf::from(dest_str);
                                    let tmp_bin = std::env::temp_dir().join(format!(
                                        "mdt-cli-{}-{}",
                                        cli.name,
                                        uuid::Uuid::now_v7().simple()
                                    ));
                                    let swap_res = std::fs::write(&tmp_bin, &bytes)
                                        .map_err(|e| format!("write temp CLI failed: {e}"))
                                        .and_then(|_| swap_companion_binary(&tmp_bin, &dest));
                                    let _ = std::fs::remove_file(&tmp_bin);
                                    match swap_res {
                                        Ok(()) => {
                                            push_job_log(format!(
                                                "[tools] Auto-updated {} → v{target_ver} ({})",
                                                cli.name, dest_str
                                            ));
                                            updated_names.push(cli.name.clone());
                                            per_tool_status.insert(cli.name.clone(), "updated".into());
                                        }
                                        Err(e) => {
                                            push_job_log(format!(
                                                "[tools] Warning: failed updating {}: {e}",
                                                cli.name
                                            ));
                                            per_tool_status.insert(cli.name.clone(), format!("failed: {e}"));
                                        }
                                    }
                                }
                                Err(e) => {
                                    push_job_log(format!(
                                        "[tools] Warning: integrity/PQ signature check failed for {}: {e}",
                                        cli.name
                                    ));
                                    per_tool_status.insert(cli.name.clone(), format!("failed: {e}"));
                                }
                            }
                        }
                        Ok(_) => {
                            per_tool_status.insert(cli.name.clone(), "failed: empty download".into());
                        }
                        Err(e) => {
                            per_tool_status.insert(cli.name.clone(), format!("failed: {e}"));
                        }
                    },
                    Ok(resp) => {
                        push_job_log(format!(
                            "[tools] Warning: {} download returned HTTP {}",
                            cli.name,
                            resp.status()
                        ));
                        per_tool_status.insert(
                            cli.name.clone(),
                            format!("failed: HTTP {}", resp.status()),
                        );
                    }
                    Err(e) => {
                        push_job_log(format!("[tools] Warning: {} download failed: {e}", cli.name));
                        per_tool_status.insert(cli.name.clone(), format!("failed: {e}"));
                    }
                }
            }
            _ => {
                push_job_log(format!(
                    "[tools] Skipping {} auto-update (no verified HTTPS release asset in manifest).",
                    cli.name
                ));
                per_tool_status.insert(cli.name.clone(), "skipped_no_manifest_asset".into());
            }
        }
    }

    // 2. Tools bundle (`mdt`, `mdt-invoice`, `mdt-stt`, `mdt-ups-collector`) — download ONCE if any are installed
    let installed_bundle_tools: Vec<&CompanionToolStatus> = check
        .companion_tools
        .iter()
        .filter(|t| t.bundle_group == "tools" && t.installed && t.installed_path.is_some())
        .collect();
    if !installed_bundle_tools.is_empty() {
        let sample = installed_bundle_tools[0];
        let targets: Vec<(String, PathBuf)> = installed_bundle_tools
            .iter()
            .filter_map(|t| {
                t.installed_path
                    .as_deref()
                    .map(|p| (t.name.clone(), PathBuf::from(p)))
            })
            .collect();
        match (
            sample.download_url.as_deref(),
            sample.asset_name.as_deref(),
            sample.asset_sha256.as_deref(),
        ) {
            (Some(url), Some(archive_name), Some(sha)) if validate_custom_manifest_url(url).is_ok() => {
                set_job_phase(
                    "installing",
                    format!("Auto-updating installed companion tools from {archive_name}…"),
                );
                match client
                    .get(url)
                    .header("User-Agent", format!("metrodeck/{DAEMON_VERSION}"))
                    .send()
                    .await
                {
                    Ok(resp) if resp.status().is_success() => match crate::net_security::read_bounded_response_bytes(resp, MAX_RELEASE_ASSET_BYTES).await {
                        Ok(bytes) if !bytes.is_empty() => {
                            if let Err(sig_err) = verify_release_pq_signature(
                                &bytes,
                                sample.asset_pq_signature.as_deref(),
                                cfg.signing_public_key.as_deref(),
                                cfg.require_pq_signature,
                            ) {
                                push_job_log(format!(
                                    "[tools] Warning: PQ signature check failed for {archive_name}: {sig_err}"
                                ));
                                for (name, _) in &targets {
                                    per_tool_status.insert(name.clone(), format!("failed: {sig_err}"));
                                }
                            } else {
                                let aname = archive_name.to_string();
                                let esha = sha.to_string();
                                let tclone = targets.clone();
                                let swap_res = tokio::task::spawn_blocking(move || {
                                    extract_and_swap_installed_companion_tools(
                                        &bytes,
                                        &aname,
                                        Some(&esha),
                                        &tclone,
                                    )
                                })
                                .await
                                .map_err(|e| format!("extract worker panicked: {e}"))
                                .and_then(|r| r);
                                match swap_res {
                                    Ok(swapped) => {
                                        for name in &swapped {
                                            push_job_log(format!(
                                                "[tools] Auto-updated {name} → v{target_ver}"
                                            ));
                                            per_tool_status.insert(name.clone(), "updated".into());
                                        }
                                        updated_names.extend(swapped);
                                    }
                                    Err(e) => {
                                        push_job_log(format!(
                                            "[tools] Warning: failed updating companion tools from {archive_name}: {e}"
                                        ));
                                        for (name, _) in &targets {
                                            per_tool_status.insert(name.clone(), format!("failed: {e}"));
                                        }
                                    }
                                }
                            }
                        }
                        Ok(_) => {
                            for (name, _) in &targets {
                                per_tool_status.insert(name.clone(), "failed: empty archive".into());
                            }
                        }
                        Err(e) => {
                            for (name, _) in &targets {
                                per_tool_status.insert(name.clone(), format!("failed: {e}"));
                            }
                        }
                    },
                    Ok(resp) => {
                        push_job_log(format!(
                            "[tools] Warning: {archive_name} download returned HTTP {}",
                            resp.status()
                        ));
                        for (name, _) in &targets {
                            per_tool_status
                                .insert(name.clone(), format!("failed: HTTP {}", resp.status()));
                        }
                    }
                    Err(e) => {
                        push_job_log(format!(
                            "[tools] Warning: {archive_name} download failed: {e}"
                        ));
                        for (name, _) in &targets {
                            per_tool_status.insert(name.clone(), format!("failed: {e}"));
                        }
                    }
                }
            }
            _ => {
                push_job_log(
                    "[tools] Skipping companion tools bundle auto-update (no verified HTTPS tools archive in manifest).",
                );
            }
        }
    }

    // Persist per-tool update outcomes into runtime_state.last_check for immediate UI visibility
    if let Ok(mut guard) = runtime_state().lock() {
        if let Some(ref mut lc) = guard.last_check {
            for tool in &mut lc.companion_tools {
                if let Some(st) = per_tool_status.get(&tool.name) {
                    tool.last_update_result = Some(st.clone());
                    if st == "updated" {
                        tool.installed_version = lc.available_version.clone();
                        tool.update_available = false;
                    }
                } else if !tool.installed {
                    tool.last_update_result = Some("not_installed".into());
                }
            }
        }
    }

    updated_names
}

async fn apply_release_binary_update(
    cfg: &UpdateConfig,
    check: &UpdateCheckResult,
) -> Result<String, String> {
    let url = check.asset_url.as_deref().ok_or_else(|| {
        format!(
            "No downloadable release binary found for target '{}' (current channel: {}).",
            DAEMON_TARGET_TRIPLE, check.channel
        )
    })?;
    let exe = std::env::current_exe()
        .map_err(|e| format!("cannot locate current executable path: {e}"))?;
    let dir = exe
        .parent()
        .ok_or_else(|| "executable has no parent directory".to_string())?;
    let exe_name = exe
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("metrodeck-daemon");

    set_job_phase("downloading", format!("Downloading {url}…"));
    let validated_asset_url = validate_custom_manifest_url(url)
        .map_err(|e| format!("Refusing to download daemon update from unsafe URL: {e}"))?;
    let client = build_safe_release_download_client(120)?;
    let resp = client
        .get(validated_asset_url)
        .header("User-Agent", format!("metrodeck/{DAEMON_VERSION}"))
        .send()
        .await
        .map_err(|e| format!("download failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("asset download returned HTTP {}", resp.status()));
    }
    let bytes = crate::net_security::read_bounded_response_bytes(resp, MAX_RELEASE_ASSET_BYTES)
        .await
        .map_err(|e| format!("failed reading asset bytes: {e}"))?;
    if bytes.is_empty() {
        return Err("downloaded release binary was empty".into());
    }
    push_job_log(format!("Downloaded {} bytes.", bytes.len()));

    // Pure-Rust in-process SHA-256 verification (fails closed when SHA-256 is missing or mismatched).
    let actual_sha256 = verify_release_sha256(&bytes, check.asset_sha256.as_deref())?;
    push_job_log(format!("Verified SHA-256 checksum ({actual_sha256})."));

    // Hybrid Post-Quantum (`Ed25519 + ML-DSA-65`, FIPS 204) signature verification before binary swap.
    let pq_verified = verify_release_pq_signature(
        &bytes,
        check.asset_pq_signature.as_deref(),
        cfg.signing_public_key.as_deref(),
        cfg.require_pq_signature,
    )?;
    if pq_verified {
        push_job_log("Verified Hybrid Post-Quantum signature (Ed25519 + ML-DSA-65, FIPS 204).");
    }

    let staged_path = write_unique_staged_file(dir, &format!("{exe_name}.new"), &bytes)?;

    set_job_phase("installing", "Backing up current binary and installing update…");
    let backup_path = dir.join(format!("{exe_name}.bak.{DAEMON_VERSION}"));
    let _ = std::fs::copy(&exe, &backup_path);

    // Atomic rename on Unix (the running process keeps its old inode); on Windows the
    // running exe is moved aside first.
    replace_executable(&staged_path, &exe)
        .map_err(|e| format!("failed replacing binary {}: {e}", exe.display()))?;

    // Auto-update any already-installed supplied companion tools (`metrodeck`, `mdt-*`) in lockstep
    let updated_tools = update_installed_companion_tools_from_release(&client, cfg, check).await;

    let target_ver = check.available_version.as_deref().unwrap_or("latest");
    let tools_note = if updated_tools.is_empty() {
        String::new()
    } else {
        format!(" + auto-updated {}", updated_tools.join(", "))
    };
    Ok(format!(
        "Installed v{target_ver}{tools_note} (backup saved to {}). Restart metrodeck-daemon to activate.",
        backup_path.display()
    ))
}

pub fn rollback_to_backup() -> Result<String, String> {
    let backups = list_rollback_backups();
    let latest = backups
        .first()
        .ok_or_else(|| "No backup binary available to roll back to.".to_string())?;
    let exe = std::env::current_exe()
        .map_err(|e| format!("cannot locate current executable path: {e}"))?;
    let exe_name = exe
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("metrodeck-daemon");
    let staged = exe.with_file_name(format!(
        ".{exe_name}.rollback.{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::copy(&latest.path, &staged)
        .map_err(|e| format!("failed staging backup {}: {e}", latest.path))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755));
    }
    if let Err(e) = replace_executable(&staged, &exe) {
        let _ = std::fs::remove_file(&staged);
        return Err(format!("failed restoring binary {}: {e}", exe.display()));
    }

    // Best-effort restore any sibling supplied companion tool backups matching this version
    if let Some(dir) = exe.parent() {
        for spec in SUPPLIED_COMPANION_TOOLS {
            let fname = companion_binary_filename(spec.name);
            let backup = dir.join(format!("{fname}.bak.{}", latest.version_label));
            if backup.is_file() {
                let target = dir.join(&fname);
                let _ = swap_companion_binary(&backup, &target);
            }
        }
    }

    if let Ok(mut guard) = runtime_state().lock() {
        guard.job.restart_required = true;
        guard.job.message = Some(format!("Rolled back to v{}", latest.version_label));
    }
    Ok(format!(
        "Restored backup v{}. Restart metrodeck-daemon to activate.",
        latest.version_label
    ))
}

/// Strip secret CLI flags (`--pairing-token`, `--hub-refresh-token`) from restart argv and
/// promote them to their equivalent environment variables (`AE_PAIRING_TOKEN`, `MDT_HUB_REFRESH_TOKEN`)
/// so tokens never appear in intermediate shell/restart process command lines.
fn strip_sensitive_restart_args(args: &[String]) -> (Vec<String>, Vec<(&'static str, String)>) {
    let mut clean = Vec::with_capacity(args.len());
    let mut envs: Vec<(&'static str, String)> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--pairing-token" {
            if let Some(val) = args.get(i + 1) {
                envs.push(("AE_PAIRING_TOKEN", val.clone()));
                i += 2;
                continue;
            }
        } else if let Some(val) = arg.strip_prefix("--pairing-token=") {
            envs.push(("AE_PAIRING_TOKEN", val.to_string()));
            i += 1;
            continue;
        } else if arg == "--hub-refresh-token" {
            if let Some(val) = args.get(i + 1) {
                envs.push(("MDT_HUB_REFRESH_TOKEN", val.clone()));
                i += 2;
                continue;
            }
        } else if let Some(val) = arg.strip_prefix("--hub-refresh-token=") {
            envs.push(("MDT_HUB_REFRESH_TOKEN", val.to_string()));
            i += 1;
            continue;
        }
        clean.push(arg.clone());
        i += 1;
    }
    (clean, envs)
}

/// Longest a restart waits for running compute jobs: a job can run for an hour at most.
const COMPUTE_DRAIN_MAX_WAIT: Duration = Duration::from_secs(3_660);

/// Restart to activate an update, but only once the compute jobs this daemon is running are done:
/// a restart in the middle of one ends it. New jobs are refused meanwhile, so the wait has an end.
pub(crate) async fn restart_when_compute_jobs_finish(state: AppState) {
    state.compute.begin_drain();
    let started = Instant::now();
    let mut last_reported = usize::MAX;
    loop {
        let running = state.compute.active_total();
        if running == 0 {
            break;
        }
        if started.elapsed() >= COMPUTE_DRAIN_MAX_WAIT {
            push_job_log(format!(
                "[restarting] {running} compute job(s) still running after an hour; restarting anyway"
            ));
            break;
        }
        if running != last_reported {
            last_reported = running;
            let msg = format!(
                "Update installed. Restarting once {running} running compute job(s) finish."
            );
            push_job_log(format!("[waiting] {msg}"));
            if let Ok(mut guard) = runtime_state().lock() {
                guard.job.message = Some(msg);
            }
            emit_update_state_changed(&state);
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    if let Err(e) = schedule_self_restart() {
        state.compute.end_drain();
        if let Ok(mut guard) = runtime_state().lock() {
            guard.job.state = "failed".into();
            guard.job.finished_at = Some(Utc::now());
            guard.job.error = Some(e.clone());
            guard.job.logs.push(format!("[failed] {e}"));
        }
        emit_update_state_changed(&state);
    }
}

use std::sync::atomic::{AtomicI32, Ordering as AtomicOrdering};

/// Process-wide shutdown trigger used by `schedule_self_restart()` so self-restarts go through
/// `main.rs`'s clean graceful shutdown path (draining HTTP, freeing the bound port, marking
/// regular terminals shutting down, and terminating live ACP child processes) instead of
/// abruptly calling `std::process::exit(0)`.
fn self_restart_shutdown_channel() -> &'static tokio::sync::watch::Sender<bool> {
    static TX: OnceLock<tokio::sync::watch::Sender<bool>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, _rx) = tokio::sync::watch::channel(false);
        tx
    })
}

fn self_restart_exit_code_atomic() -> &'static AtomicI32 {
    static CODE: OnceLock<AtomicI32> = OnceLock::new();
    CODE.get_or_init(|| AtomicI32::new(0))
}

/// Resolves when an in-process self-restart requests the daemon to shut down cleanly.
pub async fn wait_for_self_restart_shutdown() {
    let mut rx = self_restart_shutdown_channel().subscribe();
    let _ = rx.wait_for(|&v| v).await;
}

/// Exit code requested by an in-process self-restart (`0` for normal shutdown, `75` under systemd
/// so both `Restart=always` and `Restart=on-failure` units cleanly restart the daemon under
/// systemd's tracked `MainPID`).
pub fn requested_shutdown_exit_code() -> i32 {
    self_restart_exit_code_atomic().load(AtomicOrdering::SeqCst)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SelfRestartStrategy {
    /// Exit cleanly with `exit_code` and let the external service supervisor (`systemd`) launch
    /// the replacement binary as its tracked `MainPID` — never spawning a competing `nohup` copy
    /// outside the supervisor's control.
    ExitForSupervisor { exit_code: i32 },
    /// Spawn a detached replacement binary and exit cleanly (standalone CLI, macOS, Windows).
    SpawnDetachedAndExit,
}

pub(crate) fn is_supervised_by_systemd_env(invocation_id: Option<&str>) -> bool {
    invocation_id.is_some_and(|v| !v.trim().is_empty())
}

pub(crate) fn decide_self_restart_strategy(
    is_linux: bool,
    supervised_by_systemd: bool,
) -> SelfRestartStrategy {
    if is_linux && supervised_by_systemd {
        // Exit code 75 (`EX_TEMPFAIL`) triggers automatic restart on both `Restart=always`
        // (standalone/homelab units) and `Restart=on-failure` (desktop supervisor units).
        SelfRestartStrategy::ExitForSupervisor { exit_code: 75 }
    } else {
        SelfRestartStrategy::SpawnDetachedAndExit
    }
}

/// Normalize the executable path reported by `std::env::current_exe()` after an in-place binary
/// swap: on Linux `/proc/self/exe` appends `" (deleted)"` once the old inode is unlinked; on
/// Windows `replace_executable` renames the running binary aside to `.old`.
pub(crate) fn sanitize_restart_executable_path(exe: &Path) -> PathBuf {
    let raw = exe.to_string_lossy();
    if let Some(stripped) = raw.strip_suffix(" (deleted)") {
        let cand = PathBuf::from(stripped);
        if !stripped.is_empty() {
            return cand;
        }
    }
    if let Some(name) = exe.file_name().and_then(|s| s.to_str()) {
        if let Some(orig) = name.strip_suffix(".old") {
            let cand = exe.with_file_name(orig);
            if cand.is_file() {
                return cand;
            }
        }
    }
    exe.to_path_buf()
}

/// Restart `metrodeck-daemon` cleanly into the newly installed binary.
///
/// Under Linux `systemd` (`INVOCATION_ID` set), triggers an in-process graceful shutdown and exits
/// with code `75` so `systemd` restarts the unit cleanly as its tracked `MainPID` (preventing a
/// detached `nohup` copy from stealing `:8420` and trapping systemd in an `AddrInUse` restart
/// loop). Outside `systemd` (manual CLI, macOS, Windows), spawns the sanitized replacement binary
/// detached and triggers graceful shutdown.
pub fn schedule_self_restart() -> Result<(), String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("cannot locate current executable for restart: {e}"))?;
    let launch_exe = sanitize_restart_executable_path(&exe);
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let (args, secret_envs) = strip_sensitive_restart_args(&raw_args);

    let supervised_by_systemd =
        is_supervised_by_systemd_env(std::env::var("INVOCATION_ID").ok().as_deref());
    let strategy = decide_self_restart_strategy(cfg!(target_os = "linux"), supervised_by_systemd);

    let exit_code = match strategy {
        SelfRestartStrategy::ExitForSupervisor { exit_code } => {
            tracing::info!(
                exit_code,
                executable = %launch_exe.display(),
                "systemd supervision detected (INVOCATION_ID); exiting cleanly so systemd restarts into the new binary"
            );
            exit_code
        }
        SelfRestartStrategy::SpawnDetachedAndExit => {
            #[cfg(unix)]
            {
                // Pass executable and arguments strictly as positional argv (`"$@"`) without shell
                // string interpolation, and pass sensitive tokens exclusively via env vars.
                let mut cmd = std::process::Command::new("sh");
                cmd.args([
                    "-c",
                    "nohup sh -c 'sleep 0.8; exec \"$@\"' _ \"$@\" >/dev/null 2>&1 &",
                    "_",
                ])
                .arg(&launch_exe)
                .args(&args);
                for (k, v) in &secret_envs {
                    cmd.env(k, v);
                }
                cmd.spawn()
                    .map_err(|e| format!("failed spawning restart helper: {e}"))?;
            }

            #[cfg(not(unix))]
            {
                let mut cmd = std::process::Command::new(&launch_exe);
                cmd.args(&args);
                for (k, v) in &secret_envs {
                    cmd.env(k, v);
                }
                cmd.spawn()
                    .map_err(|e| format!("failed spawning replacement daemon: {e}"))?;
            }
            0
        }
    };

    self_restart_exit_code_atomic().store(exit_code, AtomicOrdering::SeqCst);
    tokio::spawn(async move {
        // Brief pause so the HTTP response acknowledging the update/restart flushes cleanly.
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        let _ = self_restart_shutdown_channel().send(true);
        // Hard safety net in case `schedule_self_restart` is invoked outside `main.rs`'s serve loop.
        tokio::time::sleep(std::time::Duration::from_secs(8)).await;
        std::process::exit(exit_code);
    });

    Ok(())
}

// -----------------------------------------------------------------------------
// HTTP Endpoints
// -----------------------------------------------------------------------------

/// `GET /api/v1/system/version`
pub async fn api_system_version(State(state): State<AppState>) -> Json<Value> {
    let info = build_version_info(&state).await;
    Json(json!({
        "ok": true,
        "version_info": info,
    }))
}

/// True when `state` names an active daemon update/restart phase rather than idle/completed/failed.
pub(crate) fn is_active_update_state(state: Option<&str>) -> bool {
    let Some(raw) = state else {
        return false;
    };
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "checking"
            | "downloading"
            | "pulling"
            | "building"
            | "installing"
            | "restarting"
            | "updating"
            | "requesting"
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ActiveUpdateSignal {
    pub state: String,
    pub message: Option<String>,
    pub target_version: Option<String>,
    pub started_at: Option<String>,
}

/// Snapshot of the daemon's active self-update signal, exposed only on auth-guarded endpoints
/// (`/infra/v1/telemetry`, `/api/v1/local-infra`, `/api/v1/system/update/status`, and SSE).
pub(crate) fn current_update_signal() -> Option<ActiveUpdateSignal> {
    let guard = runtime_state().lock().ok()?;
    let state = guard.job.state.trim().to_ascii_lowercase();
    if !is_active_update_state(Some(&state)) {
        return None;
    }
    let message = guard
        .job
        .message
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let target_version = guard
        .last_check
        .as_ref()
        .and_then(|lc| lc.available_version.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let started_at = guard.job.started_at.map(|dt| dt.to_rfc3339());
    Some(ActiveUpdateSignal {
        state,
        message,
        target_version,
        started_at,
    })
}

/// Publish an authenticated SSE event whenever this daemon's update signal changes so connected
/// Work/Infra views immediately display or clear "Machine is updating".
pub(crate) fn emit_update_state_changed(state: &AppState) {
    let sig = current_update_signal();
    let _ = state.store.append_event(
        "system.update_state_changed",
        None,
        None,
        json!({
            "updating": sig.is_some(),
            "update_state": sig.as_ref().map(|s| s.state.as_str()),
            "update_message": sig.as_ref().and_then(|s| s.message.as_deref()),
            "update_target_version": sig.as_ref().and_then(|s| s.target_version.as_deref()),
            "update_started_at": sig.as_ref().and_then(|s| s.started_at.as_deref()),
            "version": DAEMON_VERSION,
        }),
    );
}

/// `GET /api/v1/system/update/status`
pub async fn api_update_status(State(state): State<AppState>) -> Json<Value> {
    let cfg = load_update_config(&state);
    let version_info = build_version_info(&state).await;
    let backups = list_rollback_backups();
    let (last_check, mut job) = runtime_state()
        .lock()
        .map(|g| (g.last_check.clone(), g.job.clone()))
        .unwrap_or_default();
    if version_info.binary_drift_detected {
        job.restart_required = true;
    }
    let companion_tools = match last_check.as_ref() {
        Some(lc) if !lc.companion_tools.is_empty() => lc.companion_tools.clone(),
        _ => {
            let bin_dir = daemon_bin_dir();
            discover_companion_tools(bin_dir.as_deref(), Some(DAEMON_VERSION), None, None).await
        }
    };

    Json(json!({
        "ok": true,
        "version_info": version_info,
        "config": cfg,
        "last_check": last_check,
        "job": job,
        "rollback_backups": backups,
        "companion_tools": companion_tools,
        "highest_client_version": highest_observed_client_version(),
        "fleet_target_version": effective_fleet_target_version().map(|v| v.to_string()),
    }))
}

/// `POST /api/v1/system/update/check`
pub async fn api_update_check(State(state): State<AppState>) -> Json<Value> {
    let check = run_update_check(&state).await;
    let cfg = load_update_config(&state);
    let version_info = build_version_info(&state).await;
    let backups = list_rollback_backups();
    let job = runtime_state()
        .lock()
        .map(|g| g.job.clone())
        .unwrap_or_default();
    let companion_tools = check.companion_tools.clone();

    Json(json!({
        "ok": true,
        "check": check,
        "version_info": version_info,
        "config": cfg,
        "job": job,
        "rollback_backups": backups,
        "companion_tools": companion_tools,
    }))
}

#[derive(Debug, Deserialize)]
pub struct UpdateConfigPatch {
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub auto_check: Option<bool>,
    #[serde(default)]
    pub auto_apply: Option<bool>,
    #[serde(default)]
    pub auto_sync_to_client_version: Option<bool>,
    #[serde(default)]
    pub release_repo: Option<String>,
    #[serde(default)]
    pub dashboard_repo: Option<String>,
    #[serde(default)]
    pub custom_manifest_url: Option<String>,
    #[serde(default)]
    pub signing_public_key: Option<String>,
    #[serde(default)]
    pub require_pq_signature: Option<bool>,
}

/// `PUT /api/v1/system/update/config`
pub async fn api_update_config(
    State(state): State<AppState>,
    Json(patch): Json<UpdateConfigPatch>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let mut cfg = load_update_config(&state);
    if let Some(ch) = patch.channel {
        let norm = normalize_update_channel(&ch).map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": e })),
            )
        })?;
        cfg.channel = norm;
    }
    if let Some(v) = patch.auto_check {
        cfg.auto_check = v;
    }
    if let Some(v) = patch.auto_apply {
        cfg.auto_apply = v;
    }
    if let Some(v) = patch.auto_sync_to_client_version {
        cfg.auto_sync_to_client_version = v;
    }
    if let Some(repo) = patch.release_repo {
        let trimmed = repo.trim().to_string();
        if !trimmed.is_empty() {
            validate_github_repo_slug(&trimmed).map_err(|e| {
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": e })),
                )
            })?;
            cfg.release_repo = trimmed;
        }
    }
    if let Some(repo) = patch.dashboard_repo {
        let trimmed = repo.trim().to_string();
        if !trimmed.is_empty() {
            validate_github_repo_slug(&trimmed).map_err(|e| {
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": e })),
                )
            })?;
            cfg.dashboard_repo = trimmed;
        }
    }
    if let Some(url) = patch.custom_manifest_url {
        let trimmed = url.trim().to_string();
        cfg.custom_manifest_url = if trimmed.is_empty() {
            None
        } else {
            validate_custom_manifest_url(&trimmed).map_err(|e| {
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": e })),
                )
            })?;
            Some(trimmed)
        };
    }
    if let Some(pk) = patch.signing_public_key {
        let trimmed = pk.trim().to_string();
        let existing_pk = cfg
            .signing_public_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(existing) = existing_pk {
            if trimmed != existing {
                return Err((
                    StatusCode::FORBIDDEN,
                    Json(json!({
                        "ok": false,
                        "error": "signing_public_key is already configured and cannot be replaced or cleared via HTTP API; rotate keys in local host config/env"
                    })),
                ));
            }
        } else if trimmed.is_empty() {
            cfg.signing_public_key = None;
        } else {
            metrodeck_vault::HybridVerifyingKey::from_encoded(&trimmed).map_err(|e| {
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "ok": false,
                        "error": format!("invalid hybrid signing public key: {e}")
                    })),
                )
            })?;
            cfg.signing_public_key = Some(trimmed);
        }
    }
    if let Some(req_sig) = patch.require_pq_signature {
        if cfg.require_pq_signature && !req_sig {
            return Err((
                StatusCode::FORBIDDEN,
                Json(json!({
                    "ok": false,
                    "error": "require_pq_signature cannot be disabled via HTTP API once enabled; edit local host config/env"
                })),
            ));
        }
        cfg.require_pq_signature = req_sig;
    }

    save_update_config(&state, &cfg).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e })),
        )
    })?;

    Ok(Json(json!({
        "ok": true,
        "config": cfg,
    })))
}

/// `POST /api/v1/system/update/apply`
pub async fn api_update_apply(
    State(state): State<AppState>,
    Json(req): Json<ApplyUpdateRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    {
        let mut guard = runtime_state().lock().map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": "updater state lock poisoned" })),
            )
        })?;
        if matches!(
            guard.job.state.as_str(),
            "checking" | "downloading" | "pulling" | "building" | "installing"
        ) {
            return Err((
                StatusCode::CONFLICT,
                Json(json!({
                    "ok": false,
                    "error": "An update job is already in progress.",
                    "job": guard.job,
                })),
            ));
        }
        guard.job = UpdateJobState {
            state: "checking".into(),
            strategy: req.strategy.clone(),
            started_at: Some(Utc::now()),
            finished_at: None,
            message: Some("Starting update…".into()),
            error: None,
            logs: vec!["[checking] Starting update job…".into()],
            restart_required: false,
            compatibility_summary: None,
        };
    }
    emit_update_state_changed(&state);

    let state_clone = state.clone();
    tokio::spawn(async move {
        execute_update_job(state_clone, req).await;
    });

    let job = runtime_state()
        .lock()
        .map(|g| g.job.clone())
        .unwrap_or_default();
    Ok(Json(json!({
        "ok": true,
        "started": true,
        "job": job,
    })))
}

/// HTTP request header carried by Desktop, Android, Web, and federated peers so standalone
/// daemons (like Homelab) learn the highest connected client version and stay in sync.
pub const CLIENT_VERSION_HEADER: &str = "x-metrodeck-client-version";

const CLIENT_VERSION_AUTO_SYNC_COOLDOWN_SECS: u64 = 15 * 60;
const CLIENT_VERSION_GLOBAL_COOLDOWN_SECS: u64 = 10 * 60;

static HIGHEST_OBSERVED_CLIENT_VERSION: OnceLock<Mutex<Option<SemVer>>> = OnceLock::new();
static SELF_AUTO_SYNC_LAST_ATTEMPT: OnceLock<Mutex<HashMap<String, std::time::Instant>>> =
    OnceLock::new();
static SELF_AUTO_SYNC_GLOBAL_LAST_ATTEMPT: OnceLock<Mutex<Option<std::time::Instant>>> =
    OnceLock::new();

fn highest_client_version_lock() -> &'static Mutex<Option<SemVer>> {
    HIGHEST_OBSERVED_CLIENT_VERSION.get_or_init(|| Mutex::new(None))
}

fn self_auto_sync_cooldown_lock() -> &'static Mutex<HashMap<String, std::time::Instant>> {
    SELF_AUTO_SYNC_LAST_ATTEMPT.get_or_init(|| Mutex::new(HashMap::new()))
}

fn self_auto_sync_global_cooldown_lock() -> &'static Mutex<Option<std::time::Instant>> {
    SELF_AUTO_SYNC_GLOBAL_LAST_ATTEMPT.get_or_init(|| Mutex::new(None))
}

/// Latch `HIGHEST_OBSERVED_CLIENT_VERSION` monotonically without ever exceeding a verified
/// release ceiling (preventing permanent fleet target poisoning via spoofed version headers).
fn latch_verified_client_version(observed: &SemVer, verified_ceiling: &SemVer) {
    let capped = if observed > verified_ceiling {
        verified_ceiling
    } else {
        observed
    };
    if let Ok(mut guard) = highest_client_version_lock().lock() {
        let should_update = guard.as_ref().map_or(true, |prev| capped > prev);
        if should_update {
            *guard = Some(capped.clone());
        }
    }
}

/// Return the highest release version verified from GitHub Releases or custom manifest checks
/// (never an unverified client header).
fn last_verified_release_semver() -> Option<SemVer> {
    runtime_state().lock().ok().and_then(|g| {
        let check = g.last_check.as_ref()?;
        if !matches!(check.source.as_str(), "github_releases" | "custom_manifest") {
            return None;
        }
        check
            .available_version
            .as_deref()
            .and_then(SemVer::parse)
    })
}

pub fn highest_observed_client_version() -> Option<String> {
    highest_client_version_lock()
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .map(|v| v.to_string())
}

/// Target version this machine should advertise/sync remote peers toward:
/// `max(local DAEMON_VERSION, highest_observed_client_version)`.
pub fn effective_fleet_target_version() -> Option<SemVer> {
    let local = SemVer::parse(DAEMON_VERSION);
    let client = highest_client_version_lock()
        .lock()
        .ok()
        .and_then(|g| g.clone());
    match (local, client) {
        (Some(l), Some(c)) => Some(if c > l { c } else { l }),
        (Some(l), None) => Some(l),
        (None, Some(c)) => Some(c),
        (None, None) => None,
    }
}

/// True when this process is a local developer cargo build (`debug_assertions` or running directly
/// from `target/debug` / `target/release`), so local dev binaries never self-overwrite with
/// published GitHub releases or auto-push dev versions onto production hosts.
pub(crate) fn is_local_dev_binary() -> bool {
    if std::env::var("MDT_ALLOW_DEV_AUTO_SYNC")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    {
        return false;
    }
    if cfg!(debug_assertions) {
        return true;
    }
    if let Ok(exe) = std::env::current_exe() {
        let s = exe.to_string_lossy().replace('\\', "/");
        if s.contains("/target/debug/") || s.contains("/target/release/") {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone)]
pub(crate) struct SelfAutoSyncCheck {
    pub current_version: String,
    pub observed_client_version: String,
    pub client_only: bool,
    pub is_local_dev_binary: bool,
    pub auto_sync_enabled: bool,
    pub channel: String,
    pub env_disabled: bool,
}

/// Pure decision function for whether a daemon should self-update in response to an
/// authenticated client reporting a newer `X-MetroDeck-Client-Version`.
pub(crate) fn should_auto_sync_self_to_client_version(input: &SelfAutoSyncCheck) -> bool {
    if input.client_only
        || input.is_local_dev_binary
        || !input.auto_sync_enabled
        || input.env_disabled
    {
        return false;
    }
    if matches!(input.channel.as_str(), "branch" | "git") {
        return false;
    }
    let Some(cur) = SemVer::parse(&input.current_version) else {
        return false;
    };
    let Some(client) = SemVer::parse(&input.observed_client_version) else {
        return false;
    };
    client > cur
}

async fn has_active_acp_turn(state: &AppState) -> bool {
    let Ok(sessions) = state.store.list_agent_sessions() else {
        return false;
    };
    for spec in sessions {
        if spec.transport == metrodeck_protocol::AgentTransport::Acp {
            if let Some(snap) = state.acp.live_meta(&spec.entity_id).await {
                if matches!(snap.status, Some(metrodeck_protocol::EntityStatus::Working)) {
                    return true;
                }
            }
        }
    }
    false
}

/// Record an authenticated Owner/Admin client's version (from `X-MetroDeck-Client-Version`)
/// and, if this daemon is an older standalone server with `auto_sync_to_client_version` enabled,
/// schedule a globally cooldown-guarded background self-update up to that client version.
///
/// Security (FED-R8-M2):
/// - Restricted strictly to Owner/Admin identities (Viewer and unauthenticated callers ignored).
/// - Enforces a daemon-wide 10-minute global cooldown regardless of distinct version strings.
/// - Never latches `HIGHEST_OBSERVED_CLIENT_VERSION` above a verified GitHub release version.
pub fn observe_authenticated_client_version(
    state: &AppState,
    raw_version: &str,
    oidc: Option<&crate::auth::VerifiedOidcIdentity>,
    verified_op: Option<&crate::auth::VerifiedOperatorAuth>,
) {
    if state.config.auth_mode != metrodeck_protocol::InfraAuthMode::Disabled
        && verified_op.is_none()
    {
        return;
    }
    let collab_cfg = crate::collab::get_collab_config(state);
    let scope = crate::collab::resolve_daemon_collab_scope(state, &collab_cfg);
    let role = crate::collab::resolve_actor_role(state, &scope, oidc, verified_op);
    if !matches!(
        role,
        metrodeck_protocol::CollabRole::Owner | metrodeck_protocol::CollabRole::Admin
    ) {
        return;
    }

    let Some(parsed) = SemVer::parse(raw_version) else {
        return;
    };

    // Only latch immediately up to an already-verified release ceiling (or local DAEMON_VERSION).
    // Never latch an arbitrary unverified client header (e.g. `999.0.0`) before GitHub confirms it.
    let known_ceiling = match (SemVer::parse(DAEMON_VERSION), last_verified_release_semver()) {
        (Some(cur), Some(rel)) => Some(if rel > cur { rel } else { cur }),
        (Some(cur), None) => Some(cur),
        (None, Some(rel)) => Some(rel),
        (None, None) => None,
    };
    if let Some(ref ceiling) = known_ceiling {
        latch_verified_client_version(&parsed, ceiling);
    }

    let env_disabled = std::env::var("MDT_DISABLE_CLIENT_VERSION_AUTO_SYNC")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let cfg = load_update_config(state);
    let check = SelfAutoSyncCheck {
        current_version: DAEMON_VERSION.to_string(),
        observed_client_version: parsed.to_string(),
        client_only: state.config.client_only,
        is_local_dev_binary: is_local_dev_binary(),
        auto_sync_enabled: cfg.auto_sync_to_client_version,
        channel: cfg.channel,
        env_disabled,
    };
    if !should_auto_sync_self_to_client_version(&check) {
        return;
    }

    let target_str = parsed.to_string();
    let should_trigger = {
        let Ok(mut global_last) = self_auto_sync_global_cooldown_lock().lock() else {
            return;
        };
        let now = std::time::Instant::now();
        if global_last.is_some_and(|last| {
            now.duration_since(last)
                < std::time::Duration::from_secs(CLIENT_VERSION_GLOBAL_COOLDOWN_SECS)
        }) {
            false
        } else {
            let Ok(mut cooldowns) = self_auto_sync_cooldown_lock().lock() else {
                return;
            };
            let in_target_cooldown = cooldowns.get(&target_str).is_some_and(|last| {
                now.duration_since(*last)
                    < std::time::Duration::from_secs(CLIENT_VERSION_AUTO_SYNC_COOLDOWN_SECS)
            });
            if in_target_cooldown {
                false
            } else {
                if cooldowns.len() > 32 {
                    cooldowns.retain(|_, last| {
                        now.duration_since(*last)
                            < std::time::Duration::from_secs(CLIENT_VERSION_AUTO_SYNC_COOLDOWN_SECS)
                    });
                }
                cooldowns.insert(target_str.clone(), now);
                *global_last = Some(now);
                true
            }
        }
    };
    if !should_trigger {
        return;
    }

    let bg_state = state.clone();
    let parsed_target = parsed.clone();
    tokio::spawn(async move {
        // Wait briefly for any live streaming ACP turns to settle before swapping/restarting
        // (detached tmux sessions survive daemon restarts with zero interruption).
        let wait_start = std::time::Instant::now();
        while has_active_acp_turn(&bg_state).await
            && wait_start.elapsed() < std::time::Duration::from_secs(120)
        {
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        }
        tracing::info!(
            current_version = %DAEMON_VERSION,
            target_version = %target_str,
            "Authenticated Owner/Admin client reported newer MetroDeck version; auto-syncing daemon to match"
        );
        match trigger_self_update_for_infra_target(
            &bg_state,
            true,
            false,
            Some(target_str.as_str()),
            true,
        )
        .await
        {
            Ok(val) => {
                // Only latch HIGHEST_OBSERVED_CLIENT_VERSION up to the verified release returned
                // by the update check (never the unverified header value if higher than published).
                if let Some(verified_avail) = val
                    .get("available_version")
                    .and_then(serde_json::Value::as_str)
                    .and_then(SemVer::parse)
                    .or_else(last_verified_release_semver)
                {
                    latch_verified_client_version(&parsed_target, &verified_avail);
                }
                let status = val
                    .get("status")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("unknown");
                tracing::info!(
                    target_version = %target_str,
                    status = %status,
                    "Client-version daemon auto-sync check finished"
                );
            }
            Err((code, Json(val))) => {
                tracing::warn!(
                    target_version = %target_str,
                    status_code = %code,
                    error = %val,
                    "Client-version daemon auto-sync failed"
                );
            }
        }
    });
}

/// Shared self-update entry point used by embedded `POST /infra/v1/update` so remote
/// peers and Hosting & Machines can check/apply `metrodeck-daemon` updates directly
/// over the `/infra/v1/*` protocol without requiring a separate `ae-infra` binary.
pub async fn trigger_self_update_for_infra(
    state: &AppState,
    auto_restart: bool,
    dry_run: bool,
) -> Result<Value, (StatusCode, Json<Value>)> {
    trigger_self_update_for_infra_target(state, auto_restart, dry_run, None, false).await
}

pub async fn trigger_self_update_for_infra_target(
    state: &AppState,
    auto_restart: bool,
    dry_run: bool,
    requested_target_version: Option<&str>,
    enforce_auto_sync_policy: bool,
) -> Result<Value, (StatusCode, Json<Value>)> {
    if state.config.client_only {
        return Ok(json!({
            "ok": false,
            "status": "unsupported",
            "updated": false,
            "message": "Embedded client-only Core updates with its host application rather than daemon self-update.",
        }));
    }

    if enforce_auto_sync_policy {
        let cfg = load_update_config(state);
        if !cfg.auto_sync_to_client_version {
            return Ok(json!({
                "ok": true,
                "status": "policy_disabled",
                "updated": false,
                "current_version": DAEMON_VERSION,
                "message": "Automatic client-version sync is disabled on this daemon.",
            }));
        }
    }

    let clean_target = requested_target_version
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let (Some(target_raw), Some(cur_sv)) = (clean_target, SemVer::parse(DAEMON_VERSION)) {
        if let Some(target_sv) = SemVer::parse(target_raw) {
            if target_sv <= cur_sv {
                return Ok(json!({
                    "ok": true,
                    "status": "up_to_date",
                    "updated": false,
                    "current_version": DAEMON_VERSION,
                    "available_version": DAEMON_VERSION,
                    "message": format!(
                        "Already running v{} (at or above target v{}).",
                        DAEMON_VERSION, target_sv
                    ),
                }));
            }
        }
    }

    if let Ok(guard) = runtime_state().lock() {
        if matches!(
            guard.job.state.as_str(),
            "checking" | "downloading" | "pulling" | "building" | "installing"
        ) {
            return Ok(json!({
                "ok": true,
                "status": "updating",
                "updated": false,
                "current_version": DAEMON_VERSION,
                "message": guard
                    .job
                    .message
                    .clone()
                    .unwrap_or_else(|| "An update job is already in progress.".to_string()),
                "job": guard.job,
            }));
        }
    }

    let check = run_update_check_for_target(state, clean_target).await;
    if dry_run {
        let status = if check.update_available {
            "update_available"
        } else if check.restart_required {
            "restart_required"
        } else {
            "up_to_date"
        };
        return Ok(json!({
            "ok": true,
            "status": status,
            "updated": false,
            "current_version": check.current_version,
            "available_version": check.available_version,
            "restart_required": check.restart_required,
            "message": check.status_message,
        }));
    }

    if !check.update_available && !check.restart_required {
        return Ok(json!({
            "ok": true,
            "status": "up_to_date",
            "updated": false,
            "current_version": check.current_version,
            "available_version": check.available_version,
            "message": if check.status_message.trim().is_empty() {
                format!("Already running latest version (v{}).", check.current_version)
            } else {
                check.status_message
            },
        }));
    }

    if !check.update_available && check.restart_required {
        if auto_restart {
            if let Ok(mut guard) = runtime_state().lock() {
                guard.job.state = "restarting".into();
                guard.job.started_at = Some(Utc::now());
                guard.job.finished_at = None;
                guard.job.message = Some("Restarting daemon to activate installed update…".into());
                guard.job.restart_required = true;
            }
            emit_update_state_changed(state);
            tokio::spawn(restart_when_compute_jobs_finish(state.clone()));
            return Ok(json!({
                "ok": true,
                "status": "restarting",
                "updated": true,
                "restart_scheduled": true,
                "current_version": check.current_version,
                "message": "Newer metrodeck-daemon binary already installed on disk; scheduled restart (detached tmux sessions and database state are preserved).",
            }));
        }
        return Ok(json!({
            "ok": true,
            "status": "restart_required",
            "updated": false,
            "restart_scheduled": false,
            "current_version": check.current_version,
            "message": "Newer metrodeck-daemon binary is already installed on disk; restart required.",
        }));
    }

    let target_version = check.available_version.clone();
    let current_version = check.current_version.clone();
    let apply_res = api_update_apply(
        State(state.clone()),
        Json(ApplyUpdateRequest {
            strategy: Some("auto".to_string()),
            rebuild_dashboard: false,
            auto_restart,
            target_version: clean_target.map(String::from),
        }),
    )
    .await;

    match apply_res {
        Ok(Json(val)) => {
            let status = if auto_restart {
                "updating_restarting"
            } else {
                "updating"
            };
            let target_label = target_version
                .as_deref()
                .map(|v| format!("v{}", v.trim_start_matches(['v', 'V'])))
                .unwrap_or_else(|| "latest release".to_string());
            Ok(json!({
                "ok": true,
                "status": status,
                "updated": true,
                "restart_scheduled": auto_restart,
                "current_version": current_version,
                "target_version": target_version,
                "job": val.get("job").cloned().unwrap_or(Value::Null),
                "message": format!(
                    "Started metrodeck-daemon update from v{} to {}{}. Detached tmux sessions and database state are preserved.",
                    current_version.trim_start_matches(['v', 'V']),
                    target_label,
                    if auto_restart { " with auto-restart" } else { "" }
                ),
            }))
        }
        Err((StatusCode::CONFLICT, Json(val))) => Ok(json!({
            "ok": true,
            "status": "updating",
            "updated": false,
            "current_version": current_version,
            "job": val.get("job").cloned().unwrap_or(Value::Null),
            "message": val
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("An update job is already in progress."),
        })),
        Err(other) => Err(other),
    }
}

/// `POST /api/v1/system/update/rollback`
pub async fn api_update_rollback() -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    match rollback_to_backup() {
        Ok(msg) => Ok(Json(json!({
            "ok": true,
            "message": msg,
            "restart_required": true,
        }))),
        Err(e) => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e })),
        )),
    }
}

/// `POST /api/v1/system/restart`
pub async fn api_system_restart(
    State(state): State<AppState>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if let Ok(mut guard) = runtime_state().lock() {
        guard.job.state = "restarting".into();
        guard.job.started_at = Some(Utc::now());
        guard.job.finished_at = None;
        guard.job.message = Some("Restarting metrodeck-daemon…".into());
    }
    emit_update_state_changed(&state);
    match schedule_self_restart() {
        Ok(()) => Ok(Json(json!({
            "ok": true,
            "restarting": true,
            "message": "metrodeck-daemon is restarting and will reconnect automatically.",
        }))),
        Err(e) => {
            if let Ok(mut guard) = runtime_state().lock() {
                guard.job.state = "failed".into();
                guard.job.finished_at = Some(Utc::now());
                guard.job.error = Some(e.clone());
            }
            emit_update_state_changed(&state);
            Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": e })),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_update_channel_maps_alpha_branch_and_legacy_values() {
        assert_eq!(normalize_update_channel("alpha").unwrap(), "alpha");
        assert_eq!(normalize_update_channel("stable").unwrap(), "alpha");
        assert_eq!(normalize_update_channel("beta").unwrap(), "alpha");
        assert_eq!(normalize_update_channel("nightly").unwrap(), "alpha");
        assert_eq!(normalize_update_channel("branch").unwrap(), "branch");
        assert_eq!(normalize_update_channel("git").unwrap(), "branch");
        assert!(normalize_update_channel("canary").is_err());
    }

    #[test]
    fn sha256_is_computed_in_process() {
        // Previously shelled out to `sha256sum`, which macOS lacks: verification was skipped.
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn release_sums_lookup_matches_exact_asset_only() {
        let a = "a".repeat(64);
        let b = "B".repeat(64);
        let sums = format!(
            "{a}  metrodeck-daemon-darwin-aarch64.tar.gz\n{b} *metrodeck-daemon-darwin-aarch64\nnot-a-hash  x\n"
        );
        assert_eq!(
            sha256_from_sums(&sums, "metrodeck-daemon-darwin-aarch64").as_deref(),
            Some("b".repeat(64).as_str())
        );
        assert_eq!(sha256_from_sums(&sums, "metrodeck-daemon-linux-x86_64"), None);
        assert_eq!(sha256_from_sums(&sums, "x"), None, "malformed hashes are ignored");
    }

    #[test]
    fn semver_ordering_handles_stable_and_prerelease() {
        let v010 = SemVer::parse("v0.1.0").unwrap();
        let v020_alpha = SemVer::parse("0.2.0-alpha.1").unwrap();
        let v020_beta1 = SemVer::parse("0.2.0-beta.1").unwrap();
        let v020_beta2 = SemVer::parse("0.2.0-beta.2").unwrap();
        let v020_beta10 = SemVer::parse("0.2.0-beta.10").unwrap();
        let v020 = SemVer::parse("0.2.0").unwrap();
        let v100 = SemVer::parse("v1.0.0+build42").unwrap();

        assert!(v010 < v020_alpha);
        assert!(v020_alpha < v020_beta1);
        assert!(v020_beta1 < v020_beta2);
        assert!(v020_beta2 < v020_beta10);
        assert!(v020_beta10 < v020);
        assert!(v020 < v100);
        assert!(v020_beta1.is_prerelease());
        assert!(!v020.is_prerelease());
    }

    #[test]
    fn semver_rejects_invalid_strings() {
        assert!(SemVer::parse("").is_none());
        assert!(SemVer::parse("0.1").is_none());
        assert!(SemVer::parse("not-a-version").is_none());
        assert!(SemVer::parse("1.2.3.4").is_none());
    }

    #[test]
    fn hybrid_pq_release_signature_enforces_integrity_and_fail_closed() {
        let kp = metrodeck_vault::HybridSigningKeypair::generate().unwrap();
        let pk = kp.verifying_key().to_encoded();
        let bin = b"metrodeck-daemon-elf-binary-payload";
        let sig = kp.sign(bin).unwrap().to_encoded();

        // Valid signature verifies
        assert_eq!(
            verify_release_pq_signature(bin, Some(&sig), Some(&pk), true),
            Ok(true)
        );
        // Tampered binary fails closed even if optional
        assert!(verify_release_pq_signature(b"tampered-binary", Some(&sig), Some(&pk), false).is_err());
        // Missing signature rejected when required
        assert!(verify_release_pq_signature(bin, None, Some(&pk), true).is_err());
        // Missing signature allowed when optional
        assert_eq!(verify_release_pq_signature(bin, None, Some(&pk), false), Ok(false));
    }

    #[tokio::test]
    async fn updater_security_enforces_sha256_fail_closed_repo_slug_https_manifest_and_pq_lock() {
        // 1. SHA-256 fails closed when missing or mismatched
        assert!(verify_release_sha256(b"abc", None).is_err());
        assert!(verify_release_sha256(b"abc", Some("")).is_err());
        assert!(verify_release_sha256(b"abc", Some(&"0".repeat(64))).is_err());
        assert!(verify_release_sha256(
            b"abc",
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
        )
        .is_ok());

        // 2. GitHub repo slug validation
        assert!(validate_github_repo_slug("AlwaysOverScope/metrodeck").is_ok());
        assert!(validate_github_repo_slug("owner/repo/extra").is_err());
        assert!(validate_github_repo_slug("../evil").is_err());
        assert!(validate_github_repo_slug("owner/repo?foo=1").is_err());

        // 3. custom_manifest_url enforces https:// and blocks loopback/private/metadata IPs
        assert!(validate_custom_manifest_url("https://releases.example.com/manifest.json").is_ok());
        assert!(validate_custom_manifest_url("http://releases.example.com/manifest.json").is_err());
        assert!(validate_custom_manifest_url("https://127.0.0.1/manifest.json").is_err());
        assert!(validate_custom_manifest_url("https://169.254.169.254/latest/meta-data").is_err());
        assert!(validate_custom_manifest_url("https://10.0.0.1/manifest.json").is_err());
        assert!(validate_custom_manifest_url("https://[::ffff:169.254.169.254]/m.json").is_err());
        assert!(validate_custom_manifest_url("https://[fd00:ec2::254]/m.json").is_err());

        // 4. api_update_config prevents disabling require_pq_signature or rotating signing_public_key via API
        let tmp = std::env::temp_dir().join(format!("ae-updater-sec-{}", uuid::Uuid::now_v7().simple()));
        let cfg = crate::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..crate::AppConfig::default()
        };
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);

        let kp1 = metrodeck_vault::HybridSigningKeypair::generate().unwrap();
        let kp2 = metrodeck_vault::HybridSigningKeypair::generate().unwrap();
        let pk1 = kp1.verifying_key().to_encoded();
        let pk2 = kp2.verifying_key().to_encoded();

        // Initial set succeeds
        assert!(api_update_config(
            State(state.clone()),
            Json(UpdateConfigPatch {
                channel: None,
                auto_check: None,
                auto_apply: None,
                auto_sync_to_client_version: None,
                release_repo: None,
                dashboard_repo: None,
                custom_manifest_url: None,
                signing_public_key: Some(pk1.clone()),
                require_pq_signature: Some(true),
            }),
        )
        .await
        .is_ok());

        // Disabling require_pq_signature -> 403
        let res = api_update_config(
            State(state.clone()),
            Json(UpdateConfigPatch {
                channel: None,
                auto_check: None,
                auto_apply: None,
                auto_sync_to_client_version: None,
                release_repo: None,
                dashboard_repo: None,
                custom_manifest_url: None,
                signing_public_key: None,
                require_pq_signature: Some(false),
            }),
        )
        .await;
        assert_eq!(res.unwrap_err().0, StatusCode::FORBIDDEN);

        // Replacing signing_public_key -> 403
        let res = api_update_config(
            State(state.clone()),
            Json(UpdateConfigPatch {
                channel: None,
                auto_check: None,
                auto_apply: None,
                auto_sync_to_client_version: None,
                release_repo: None,
                dashboard_repo: None,
                custom_manifest_url: None,
                signing_public_key: Some(pk2),
                require_pq_signature: None,
            }),
        )
        .await;
        assert_eq!(res.unwrap_err().0, StatusCode::FORBIDDEN);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parse_version_from_cli_output_extracts_semver() {
        assert_eq!(parse_version_from_cli_output("mdt-stt 0.2.3\n"), Some("0.2.3".into()));
        assert_eq!(parse_version_from_cli_output("metrodeck v0.2.4-beta.1"), Some("0.2.4-beta.1".into()));
        assert_eq!(parse_version_from_cli_output("no version here"), None);
    }

    #[tokio::test]
    async fn discover_companion_tools_shows_latest_version_even_when_not_installed() {
        let empty_dir = std::env::temp_dir().join(format!(
            "mdt-empty-tools-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&empty_dir).unwrap();
        let cli_asset = CustomManifestAsset {
            url: "https://example.com/metrodeck-linux-x86_64".into(),
            sha256: Some("a".repeat(64)),
            pq_signature: None,
            name: Some("metrodeck-linux-x86_64".into()),
        };
        let tools_asset = CustomManifestAsset {
            url: "https://example.com/metrodeck-tools-linux-x86_64.tar.gz".into(),
            sha256: Some("b".repeat(64)),
            pq_signature: None,
            name: Some("metrodeck-tools-linux-x86_64.tar.gz".into()),
        };
        let list = discover_companion_tools(
            Some(&empty_dir),
            Some("v9.9.9"),
            Some(&cli_asset),
            Some(&tools_asset),
        )
        .await;
        assert_eq!(list.len(), SUPPLIED_COMPANION_TOOLS.len());
        for item in &list {
            assert_eq!(item.latest_version.as_deref(), Some("9.9.9"));
            assert!(item.download_url.is_some());
            assert!(item.asset_sha256.is_some());
        }
        let _ = std::fs::remove_dir_all(&empty_dir);
    }

    #[test]
    fn extract_and_swap_only_updates_installed_companion_tools_and_verifies_sha256() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-swap-test-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let bin_dir = tmp.join("bin");
        let stage_dir = tmp.join("stage/metrodeck-tools-linux-x86_64");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&stage_dir).unwrap();

        // Only `mdt-stt` is installed on disk; `mdt-invoice` is NOT installed
        let installed_stt = bin_dir.join(companion_binary_filename("mdt-stt"));
        let absent_invoice = bin_dir.join(companion_binary_filename("mdt-invoice"));
        std::fs::write(&installed_stt, b"old-stt-binary").unwrap();

        std::fs::write(stage_dir.join(companion_binary_filename("mdt-stt")), b"new-stt-binary-v0.2.4").unwrap();
        std::fs::write(stage_dir.join(companion_binary_filename("mdt-invoice")), b"new-invoice-v0.2.4").unwrap();

        let tar_path = tmp.join("metrodeck-tools-linux-x86_64.tar.gz");
        let st = std::process::Command::new("tar")
            .args(["-czf"])
            .arg(&tar_path)
            .arg("-C")
            .arg(tmp.join("stage"))
            .arg("metrodeck-tools-linux-x86_64")
            .status()
            .unwrap();
        assert!(st.success());
        let bytes = std::fs::read(&tar_path).unwrap();
        let good_sha = sha256_hex(&bytes);

        // Wrong SHA-256 must fail closed and leave existing binary untouched
        let bad = extract_and_swap_installed_companion_tools(
            &bytes,
            "metrodeck-tools-linux-x86_64.tar.gz",
            Some(&"0".repeat(64)),
            &[("mdt-stt".into(), installed_stt.clone())],
        );
        assert!(bad.is_err());
        assert_eq!(std::fs::read(&installed_stt).unwrap(), b"old-stt-binary");

        // Good SHA-256 updates ONLY the installed tool and never creates absent tools
        let swapped = extract_and_swap_installed_companion_tools(
            &bytes,
            "metrodeck-tools-linux-x86_64.tar.gz",
            Some(&good_sha),
            &[("mdt-stt".into(), installed_stt.clone())],
        )
        .unwrap();
        assert_eq!(swapped, vec!["mdt-stt".to_string()]);
        assert_eq!(std::fs::read(&installed_stt).unwrap(), b"new-stt-binary-v0.2.4");
        assert!(!absent_invoice.exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn sha256_from_github_asset_digest_parses_prefixed_and_ignores_invalid() {
        let good = "b1543da551ceb1f713baa3558903afb7c935ec555c3e2f321e7ea8567c810a5b";
        let assets = vec![
            serde_json::json!({
                "name": "metrodeck-daemon-linux-x86_64",
                "digest": format!("sha256:{}", good.to_uppercase()),
            }),
            serde_json::json!({
                "name": "metrodeck-daemon-darwin-aarch64",
                "digest": "sha256:not-a-valid-hash",
            }),
            serde_json::json!({
                "name": "metrodeck-daemon-linux-aarch64",
                "digest": null,
            }),
        ];
        assert_eq!(
            sha256_from_github_asset_digest(&assets, "metrodeck-daemon-linux-x86_64").as_deref(),
            Some(good)
        );
        assert_eq!(
            sha256_from_github_asset_digest(&assets, "metrodeck-daemon-darwin-aarch64"),
            None
        );
        assert_eq!(
            sha256_from_github_asset_digest(&assets, "metrodeck-daemon-linux-aarch64"),
            None
        );
        assert_eq!(
            sha256_from_github_asset_digest(&assets, "missing-asset"),
            None
        );
    }

    #[tokio::test]
    async fn safe_release_download_client_blocks_unsafe_redirect_targets() {
        // Verify that build_safe_release_download_client still refuses loopback/private/HTTP URLs
        let client = build_safe_release_download_client(5).expect("client builds");
        let err = client
            .get("https://127.0.0.1:1/SHA256SUMS.txt")
            .send()
            .await;
        assert!(err.is_err(), "loopback must be refused by SSRF resolver");
    }

    #[test]
    fn strip_sensitive_restart_args_promotes_tokens_to_env_without_argv_leak() {
        let args = vec![
            "--bind".to_string(),
            "127.0.0.1:8420".to_string(),
            "--pairing-token".to_string(),
            "secret-tok-1".to_string(),
            "--hub-refresh-token=secret-hub-2".to_string(),
            "--auth-mode".to_string(),
            "pairing_token".to_string(),
        ];
        let (clean, envs) = strip_sensitive_restart_args(&args);
        assert_eq!(clean, vec!["--bind", "127.0.0.1:8420", "--auth-mode", "pairing_token"]);
        assert_eq!(
            envs,
            vec![
                ("AE_PAIRING_TOKEN", "secret-tok-1".to_string()),
                ("MDT_HUB_REFRESH_TOKEN", "secret-hub-2".to_string()),
            ]
        );
    }

    #[test]
    fn extract_changelog_section_matches_exact_version_and_falls_back_to_latest() {
        let sample = "# Changelog\n\n## [v0.2.26] - 2026-12-12\n\n### Features\n\n- Added real release notes\n\n## [v0.2.25] - 2026-12-12\n\n### Fixes\n\n- In-place macOS updater\n";
        assert_eq!(
            extract_changelog_section(sample, "0.2.25").as_deref(),
            Some("### Fixes\n\n- In-place macOS updater")
        );
        assert_eq!(
            extract_changelog_section(sample, "v0.2.26").as_deref(),
            Some("### Features\n\n- Added real release notes")
        );
        assert_eq!(
            extract_changelog_section(sample, "0.9.9-dev").as_deref(),
            Some("### Features\n\n- Added real release notes")
        );
    }

    #[test]
    fn extract_changelog_section_handles_utf8_truncation_and_embedded_changelog() {
        let long_body = format!("## [v0.2.25] - 2026-12-12\n\n{}", "—".repeat(2000));
        let excerpt = extract_changelog_section(&long_body, "0.2.25").expect("non-empty excerpt");
        assert!(excerpt.len() <= 4000);
        assert!(excerpt.is_char_boundary(excerpt.len()));

        let embedded = extract_changelog_section(EMBEDDED_CHANGELOG, DAEMON_VERSION);
        assert!(embedded.is_some(), "embedded CHANGELOG.md should produce an excerpt");
    }

    #[test]
    fn resolve_changelog_excerpt_prefers_embedded_exact_version_over_stale_disk_checkout() {
        let stale_disk = "# Changelog\n\n## [v0.2.10] - 2026-12-01\n\n- Old disk entry\n";
        let embedded = "# Changelog\n\n## [v0.2.26] - 2026-12-12\n\n### Features\n\n- Fresh binary notes\n";
        assert_eq!(
            resolve_changelog_excerpt(Some(stale_disk), embedded, "0.2.26").as_deref(),
            Some("### Features\n\n- Fresh binary notes")
        );
        // If a dev build runs an unreleased version edited on disk, disk exact match wins over embedded fallback
        let dev_disk = "# Changelog\n\n## [v0.2.27] - 2026-12-12\n\n- Dev notes\n";
        assert_eq!(
            resolve_changelog_excerpt(Some(dev_disk), embedded, "0.2.27").as_deref(),
            Some("- Dev notes")
        );
    }

    #[test]
    fn desktop_gui_bundle_binary_is_not_misidentified_as_metrodeck_cli() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-gui-bundle-guard-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let gui_exe = tmp.join("MetroDeck.exe");
        std::fs::write(&gui_exe, b"gui-stub").unwrap();
        std::fs::write(tmp.join("WebView2Loader.dll"), b"dll-stub").unwrap();

        assert!(is_desktop_gui_bundle_binary("metrodeck", &gui_exe));
        assert!(is_desktop_gui_bundle_binary(
            "metrodeck",
            Path::new("/Applications/MetroDeck.app/Contents/MacOS/MetroDeck")
        ));
        assert!(!is_desktop_gui_bundle_binary("mdt", &tmp.join("mdt.exe")));

        let cli_dir = tmp.join("cli-only");
        std::fs::create_dir_all(&cli_dir).unwrap();
        let cli_bin = cli_dir.join("metrodeck");
        std::fs::write(&cli_bin, b"cli-stub").unwrap();
        assert!(!is_desktop_gui_bundle_binary("metrodeck", &cli_bin));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn select_best_github_release_caps_at_target_version_and_never_jumps_ahead() {
        let releases = vec![
            json!({ "tag_name": "v0.3.12", "draft": false, "prerelease": false }),
            json!({ "tag_name": "v0.3.11", "draft": false, "prerelease": false }),
            json!({ "tag_name": "v0.3.10", "draft": false, "prerelease": false }),
            json!({ "tag_name": "v0.3.13", "draft": true, "prerelease": false }),
        ];

        // Uncapped picks highest non-draft release (v0.3.12).
        let (uncapped, _) = select_best_github_release(&releases, true, None).unwrap();
        assert_eq!(uncapped.to_string(), "0.3.12");

        // Capped at highest client version v0.3.11 selects exact v0.3.11 (never jumps ahead to v0.3.12).
        let cap_11 = SemVer::parse("0.3.11").unwrap();
        let (capped, _) = select_best_github_release(&releases, true, Some(&cap_11)).unwrap();
        assert_eq!(capped.to_string(), "0.3.11");

        // Capped at v0.3.9 finds no release <= 0.3.9.
        let cap_9 = SemVer::parse("0.3.9").unwrap();
        assert!(select_best_github_release(&releases, true, Some(&cap_9)).is_none());
    }

    #[test]
    fn select_best_github_release_for_target_skips_partial_releases_missing_host_binary() {
        let releases = vec![
            // v0.3.24 published Linux/Windows only while macOS arm64 is still building
            json!({
                "tag_name": "v0.3.24",
                "draft": false,
                "prerelease": false,
                "assets": [
                    { "name": "metrodeck-daemon-linux-x86_64", "browser_download_url": "https://example.invalid/linux" },
                    { "name": "metrodeck-daemon-windows-x86_64.exe", "browser_download_url": "https://example.invalid/win.exe" }
                ]
            }),
            // v0.3.23 has all platforms including macOS arm64
            json!({
                "tag_name": "v0.3.23",
                "draft": false,
                "prerelease": false,
                "assets": [
                    { "name": "metrodeck-daemon-linux-x86_64", "browser_download_url": "https://example.invalid/linux-23" },
                    { "name": "metrodeck-daemon-darwin-aarch64", "browser_download_url": "https://example.invalid/mac-23" }
                ]
            }),
        ];

        // Linux sees v0.3.24 ready immediately
        let linux_any = select_best_github_release(&releases, true, None);
        let linux_target = select_best_github_release_for_target(
            &releases,
            true,
            None,
            "x86_64-unknown-linux-gnu",
        );
        let (linux_sel, linux_pending) = resolve_target_ready_release(
            SemVer::parse("0.3.23").as_ref(),
            linux_any,
            linux_target,
        );
        assert_eq!(linux_sel.unwrap().0.to_string(), "0.3.24");
        assert!(linux_pending.is_none());

        // macOS arm64 on v0.3.23 does NOT see v0.3.24 as ready yet, and knows v0.3.24 is still building
        let mac_any = select_best_github_release(&releases, true, None);
        let mac_target = select_best_github_release_for_target(
            &releases,
            true,
            None,
            "aarch64-apple-darwin",
        );
        let (mac_sel, mac_pending) = resolve_target_ready_release(
            SemVer::parse("0.3.23").as_ref(),
            mac_any,
            mac_target,
        );
        assert_eq!(mac_sel.unwrap().0.to_string(), "0.3.23");
        assert_eq!(mac_pending.unwrap().to_string(), "0.3.24");

        // macOS arm64 on v0.3.22 gets offered v0.3.23 (the newest complete build for macOS)
        let (mac_old_sel, mac_old_pending) = resolve_target_ready_release(
            SemVer::parse("0.3.22").as_ref(),
            select_best_github_release(&releases, true, None),
            select_best_github_release_for_target(&releases, true, None, "aarch64-apple-darwin"),
        );
        assert_eq!(mac_old_sel.unwrap().0.to_string(), "0.3.23");
        assert_eq!(mac_old_pending.unwrap().to_string(), "0.3.24");
    }

    #[test]
    fn should_auto_sync_self_to_client_version_enforces_upward_only_and_safety_guards() {
        let base = SelfAutoSyncCheck {
            current_version: "0.3.10".into(),
            observed_client_version: "0.3.11".into(),
            client_only: false,
            is_local_dev_binary: false,
            auto_sync_enabled: true,
            channel: "alpha".into(),
            env_disabled: false,
        };
        assert!(should_auto_sync_self_to_client_version(&base));

        // Never downgrade or re-apply same version.
        assert!(!should_auto_sync_self_to_client_version(&SelfAutoSyncCheck {
            observed_client_version: "0.3.10".into(),
            ..base.clone()
        }));
        assert!(!should_auto_sync_self_to_client_version(&SelfAutoSyncCheck {
            observed_client_version: "0.3.9".into(),
            ..base.clone()
        }));

        // Respects client_only, dev binary, opt-out policy, env disable, and git/branch channel.
        assert!(!should_auto_sync_self_to_client_version(&SelfAutoSyncCheck {
            client_only: true,
            ..base.clone()
        }));
        assert!(!should_auto_sync_self_to_client_version(&SelfAutoSyncCheck {
            is_local_dev_binary: true,
            ..base.clone()
        }));
        assert!(!should_auto_sync_self_to_client_version(&SelfAutoSyncCheck {
            auto_sync_enabled: false,
            ..base.clone()
        }));
        assert!(!should_auto_sync_self_to_client_version(&SelfAutoSyncCheck {
            env_disabled: true,
            ..base.clone()
        }));
        assert!(!should_auto_sync_self_to_client_version(&SelfAutoSyncCheck {
            channel: "branch".into(),
            ..base
        }));
    }

    #[tokio::test]
    async fn trigger_self_update_for_infra_target_blocks_downgrade_and_respects_policy_opt_out() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-target-self-update-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        // Requesting target <= DAEMON_VERSION immediately returns up_to_date without hitting GitHub.
        let same = trigger_self_update_for_infra_target(
            &state,
            true,
            false,
            Some(DAEMON_VERSION),
            true,
        )
        .await
        .unwrap();
        assert_eq!(same.get("status").and_then(Value::as_str), Some("up_to_date"));
        assert_eq!(same.get("updated").and_then(Value::as_bool), Some(false));

        let lower = trigger_self_update_for_infra_target(&state, true, false, Some("0.0.1"), true)
            .await
            .unwrap();
        assert_eq!(
            lower.get("status").and_then(Value::as_str),
            Some("up_to_date")
        );

        // Disabling `auto_sync_to_client_version` blocks automated pings with `policy_disabled`.
        let mut upd_cfg = load_update_config(&state);
        upd_cfg.auto_sync_to_client_version = false;
        save_update_config(&state, &upd_cfg).unwrap();
        let blocked =
            trigger_self_update_for_infra_target(&state, true, false, Some("9.9.9"), true)
                .await
                .unwrap();
        assert_eq!(
            blocked.get("status").and_then(Value::as_str),
            Some("policy_disabled")
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn build_tool_lookup_finds_tools_outside_path() {
        let dir = std::env::temp_dir().join(format!("md-build-tool-{}", std::process::id()));
        let bin = dir.join(".cargo").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let name = "md-fake-build-tool";
        let file = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
        std::fs::write(bin.join(&file), b"").unwrap();
        // Not on PATH: only reachable through the per-user rustup fallback folder.
        let dirs = super::build_tool_fallback_dirs(Some(dir.clone()));
        let found = super::locate_build_tool_in(name, dirs);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(found, Some(bin.join(file)));
    }

    #[test]
    fn fed_r8_m2_client_version_observer_blocks_viewer_unauth_and_unverified_version_poisoning() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-fed-r8-m2-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = crate::state::AppConfig {
            auth_mode: metrodeck_protocol::InfraAuthMode::Oidc,
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());
        let mut profile = crate::account_sync::get_or_init_profile(&state);
        profile.primary_email = Some("owner@example.com".into());
        crate::account_sync::save_profile(&state, &mut profile).unwrap();

        // Reset global state for test isolation
        *highest_client_version_lock().lock().unwrap() = None;
        *self_auto_sync_global_cooldown_lock().lock().unwrap() = None;

        // 1. Unauthenticated caller must NEVER latch HIGHEST_OBSERVED_CLIENT_VERSION
        observe_authenticated_client_version(&state, "999.0.0", None, None);
        assert!(highest_observed_client_version().is_none());

        // 2. Viewer OIDC identity must NEVER latch HIGHEST_OBSERVED_CLIENT_VERSION
        let viewer = crate::auth::VerifiedOidcIdentity {
            sub: "sub-viewer".into(),
            email: Some("viewer@example.com".into()),
            expires_at: None,
            from_device_session: false,
            device_session_id: None,
        };
        let op = crate::auth::VerifiedOperatorAuth { method: "oidc_jwt" };
        observe_authenticated_client_version(&state, "999.0.0", Some(&viewer), Some(&op));
        assert!(highest_observed_client_version().is_none());

        // 3. Even Owner sending spoofed `999.0.0` must NOT poison HIGHEST_OBSERVED_CLIENT_VERSION
        // above DAEMON_VERSION / verified GitHub release version!
        let owner = crate::auth::VerifiedOidcIdentity {
            sub: "sub-owner".into(),
            email: Some("owner@example.com".into()),
            expires_at: None,
            from_device_session: false,
            device_session_id: None,
        };
        observe_authenticated_client_version(&state, "999.0.0", Some(&owner), Some(&op));
        assert_ne!(
            highest_observed_client_version().as_deref(),
            Some("999.0.0"),
            "unverified header value 999.0.0 must NEVER poison HIGHEST_OBSERVED_CLIENT_VERSION"
        );

        // 4. latch_verified_client_version strictly caps at the verified release version.
        //    Reset the global latch first so any background GitHub release check spawned by
        //    step 3 (e.g., when a newer release tag exists on GitHub than local `DAEMON_VERSION`)
        //    cannot race with this pure unit assertion.
        *highest_client_version_lock().lock().unwrap() = None;
        let spoofed = SemVer::parse("999.0.0").unwrap();
        let verified_release = SemVer::parse("0.3.25").unwrap();
        latch_verified_client_version(&spoofed, &verified_release);
        let latched = highest_observed_client_version().unwrap();
        let latched_sv = SemVer::parse(&latched).unwrap();
        let max_allowed = std::cmp::max(
            SemVer::parse(DAEMON_VERSION).unwrap(),
            verified_release,
        );
        assert!(
            latched_sv <= max_allowed,
            "latched version {latched_sv} exceeded verified ceiling {max_allowed}"
        );

        *highest_client_version_lock().lock().unwrap() = None;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn self_restart_uses_supervisor_exit_under_systemd_and_strips_deleted_exe_suffix() {
        assert!(is_supervised_by_systemd_env(Some(
            "c6e36d2ce5684d5f9b91b2ad12dd227c"
        )));
        assert!(!is_supervised_by_systemd_env(None));
        assert!(!is_supervised_by_systemd_env(Some("   ")));

        assert_eq!(
            decide_self_restart_strategy(true, true),
            SelfRestartStrategy::ExitForSupervisor { exit_code: 75 }
        );
        assert_eq!(
            decide_self_restart_strategy(true, false),
            SelfRestartStrategy::SpawnDetachedAndExit
        );
        assert_eq!(
            decide_self_restart_strategy(false, true),
            SelfRestartStrategy::SpawnDetachedAndExit
        );

        assert_eq!(
            sanitize_restart_executable_path(Path::new("/srv/alice/bin/ae-daemon (deleted)")),
            PathBuf::from("/srv/alice/bin/ae-daemon")
        );
        assert_eq!(
            sanitize_restart_executable_path(Path::new("/srv/alice/bin/ae-daemon")),
            PathBuf::from("/srv/alice/bin/ae-daemon")
        );
    }
}
