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
use std::time::{Instant, SystemTime};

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
    /// `"stable"` | `"beta"` | `"nightly"` | `"git"`
    #[serde(default = "default_channel")]
    pub channel: String,
    #[serde(default = "default_true")]
    pub auto_check: bool,
    #[serde(default)]
    pub auto_apply: bool,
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

fn default_channel() -> String {
    if detect_source_repo_dir().is_some() {
        "git".to_string()
    } else {
        "stable".to_string()
    }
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
                    detect_source_repo_dir().map(|p| p.to_string_lossy().into_owned());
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
    UpdateConfig::default()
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

    let changelog_excerpt = src_dir
        .as_deref()
        .map(|d| d.join("CHANGELOG.md"))
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|s| {
            if s.len() > 4000 {
                s[..4000].to_string()
            } else {
                s
            }
        });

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

// -----------------------------------------------------------------------------
// Update Checkers (Custom Manifest, GitHub Releases, Git Source)
// -----------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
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
    let target = DAEMON_TARGET_TRIPLE.to_ascii_lowercase();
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
    let o = v4.octets();
    let is_cgnat = o[0] == 100 && (o[1] & 0xc0) == 64;
    v4.is_private()
        || v4.is_loopback()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        || is_cgnat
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
    {
        return Err(format!(
            "custom_manifest_url host '{bare}' is not permitted"
        ));
    }
    if let Ok(ip) = bare.parse::<std::net::IpAddr>() {
        let blocked = match ip {
            std::net::IpAddr::V4(v4) => is_disallowed_manifest_ipv4(v4),
            std::net::IpAddr::V6(v6) => {
                let seg0 = v6.segments()[0];
                let is_ula = (seg0 & 0xfe00) == 0xfc00;
                let is_ll = (seg0 & 0xffc0) == 0xfe80;
                v6.is_loopback()
                    || v6.is_unspecified()
                    || v6.is_multicast()
                    || is_ula
                    || is_ll
                    || v6.to_ipv4_mapped().is_some_and(is_disallowed_manifest_ipv4)
            }
        };
        if blocked {
            return Err(format!(
                "custom_manifest_url IP '{bare}' is a private, loopback, or metadata address"
            ));
        }
    }
    Ok(parsed)
}

async fn check_custom_manifest(url: &str, channel: &str) -> Result<UpdateCheckResult, String> {
    let validated_url = validate_custom_manifest_url(url)?;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(12))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("http client error: {e}"))?;
    let resp = client
        .get(validated_url)
        .header("User-Agent", format!("metrodeck/{DAEMON_VERSION}"))
        .send()
        .await
        .map_err(|e| format!("failed to fetch manifest {url}: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("manifest returned HTTP {}", resp.status()));
    }
    let manifest: CustomManifest = resp
        .json()
        .await
        .map_err(|e| format!("invalid manifest JSON: {e}"))?;

    let cur = SemVer::parse(DAEMON_VERSION);
    let avail = SemVer::parse(&manifest.version);
    let update_available = match (&cur, &avail) {
        (Some(c), Some(a)) => a > c,
        _ => manifest.version.trim_start_matches('v') != DAEMON_VERSION,
    };
    let asset = manifest.assets.get(DAEMON_TARGET_TRIPLE);
    let drift = detect_binary_drift();

    Ok(UpdateCheckResult {
        checked_at: Utc::now(),
        channel: channel.to_string(),
        source: "custom_manifest".to_string(),
        current_version: DAEMON_VERSION.to_string(),
        available_version: Some(manifest.version.trim_start_matches('v').to_string()),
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
            format!("Update v{} available from custom manifest.", manifest.version.trim_start_matches('v'))
        } else if drift {
            "On-disk binary is newer than the running daemon — restart to activate.".into()
        } else {
            format!("Up to date (v{DAEMON_VERSION}).")
        },
        target_protocol_version: manifest.protocol_version,
        removed_apis: manifest.removed_apis,
    })
}

/// Downloads the release's `SHA256SUMS.txt` (if published) and returns `asset_name`'s hash.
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
    let body = client
        .get(&sums_url)
        .header("User-Agent", format!("metrodeck/{DAEMON_VERSION}"))
        .send()
        .await
        .ok()?
        .text()
        .await
        .ok()?;
    sha256_from_sums(&body, asset_name)
}

async fn check_github_releases(
    state: &AppState,
    repo: &str,
    channel: &str,
) -> Result<UpdateCheckResult, String> {
    let repo = validate_github_repo_slug(repo)?;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(12))
        .build()
        .map_err(|e| format!("http client error: {e}"))?;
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

    let allow_prerelease = matches!(channel, "beta" | "nightly");
    let mut best: Option<(SemVer, &Value)> = None;
    for rel in &releases {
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
        if best.as_ref().map(|(b, _)| &ver > b).unwrap_or(true) {
            best = Some((ver, rel));
        }
    }

    let drift = detect_binary_drift();
    let Some((best_ver, rel)) = best else {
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
        });
    };

    let cur_ver = SemVer::parse(DAEMON_VERSION);
    let update_available = cur_ver.map(|c| best_ver > c).unwrap_or(false);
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
    let asset_sha256 = match &asset_name {
        Some(name) => fetch_release_sha256(&client, assets, name).await,
        None => None,
    };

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
        asset_pq_signature: None,
        incoming_commits: Vec::new(),
        status_message: if update_available {
            format!("New {channel} release v{avail_str} is available.")
        } else if drift {
            "On-disk binary is newer than the running daemon — restart to activate.".into()
        } else {
            format!("You are running the latest {channel} release (v{DAEMON_VERSION}).")
        },
        target_protocol_version: None,
        removed_apis: Vec::new(),
    })
}

async fn check_git_workspace_updates(cfg: &UpdateConfig) -> UpdateCheckResult {
    let drift = detect_binary_drift();
    let Some(repo_str) = cfg.source_repo_dir.as_deref() else {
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

    UpdateCheckResult {
        checked_at: Utc::now(),
        channel: "git".into(),
        source: "git".into(),
        current_version: DAEMON_VERSION.into(),
        available_version: source_ver.or_else(|| Some(DAEMON_VERSION.into())),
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
    }
}

pub async fn run_update_check(state: &AppState) -> UpdateCheckResult {
    let cfg = load_update_config(state);
    let result = if let Some(url) = cfg
        .custom_manifest_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match check_custom_manifest(url, &cfg.channel).await {
            Ok(r) => r,
            Err(e) => UpdateCheckResult {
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
            },
        }
    } else if cfg.channel == "git" {
        check_git_workspace_updates(&cfg).await
    } else {
        match check_github_releases(state, &cfg.release_repo, &cfg.channel).await {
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

    if let Ok(mut guard) = runtime_state().lock() {
        guard.last_check = Some(result.clone());
        if result.restart_required {
            guard.job.restart_required = true;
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
}

async fn execute_update_job(state: AppState, req: ApplyUpdateRequest) {
    let cfg = load_update_config(&state);
    let check = run_update_check(&state).await;

    let strategy = match req.strategy.as_deref().unwrap_or("auto") {
        "git" => "git",
        "release" => "release",
        _ => {
            if check.asset_url.is_some() && cfg.channel != "git" {
                "release"
            } else if cfg.source_repo_dir.is_some() {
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

            if let Ok(mut guard) = runtime_state().lock() {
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
            if req.auto_restart {
                let _ = schedule_self_restart();
            }
        }
        Err(err) => {
            if let Ok(mut guard) = runtime_state().lock() {
                guard.job.state = "failed".into();
                guard.job.finished_at = Some(Utc::now());
                guard.job.error = Some(err.clone());
                guard.job.logs.push(format!("[failed] {err}"));
            }
        }
    }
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
    let mut build_cmd = Command::new("cargo");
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

    // 3. Optionally rebuild Vue UI bundle (monorepo ui/ or legacy sibling repo)
    if rebuild_dashboard {
        if let Some(dash_str) = cfg.dashboard_repo_dir.as_deref() {
            let dash = Path::new(dash_str);
            if dash.join("package.json").is_file() {
                set_job_phase("building", "Building MetroDeck UI (npm run build)…");
                let npm_out = Command::new("npm")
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
    if !url.trim().starts_with("https://") {
        return Err("Refusing to download daemon update over non-HTTPS URL".into());
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|e| format!("http client error: {e}"))?;
    let resp = client
        .get(url)
        .header("User-Agent", format!("metrodeck/{DAEMON_VERSION}"))
        .send()
        .await
        .map_err(|e| format!("download failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("asset download returned HTTP {}", resp.status()));
    }
    let bytes = resp
        .bytes()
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

    let staged_path = dir.join(format!("{exe_name}.new"));
    std::fs::write(&staged_path, &bytes)
        .map_err(|e| format!("failed writing staged binary: {e}"))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&staged_path, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("chmod +x staged binary failed: {e}"))?;
    }

    set_job_phase("installing", "Backing up current binary and installing update…");
    let backup_path = dir.join(format!("{exe_name}.bak.{DAEMON_VERSION}"));
    let _ = std::fs::copy(&exe, &backup_path);

    // Atomic rename on Unix (the running process keeps its old inode); on Windows the
    // running exe is moved aside first.
    replace_executable(&staged_path, &exe)
        .map_err(|e| format!("failed replacing binary {}: {e}", exe.display()))?;

    let target_ver = check.available_version.as_deref().unwrap_or("latest");
    Ok(format!(
        "Installed v{target_ver} (backup saved to {}). Restart metrodeck-daemon to activate.",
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
    let staged = exe.with_extension("rollback");
    std::fs::copy(&latest.path, &staged)
        .map_err(|e| format!("failed staging backup {}: {e}", latest.path))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755));
    }
    replace_executable(&staged, &exe)
        .map_err(|e| format!("failed restoring binary {}: {e}", exe.display()))?;

    if let Ok(mut guard) = runtime_state().lock() {
        guard.job.restart_required = true;
        guard.job.message = Some(format!("Rolled back to v{}", latest.version_label));
    }
    Ok(format!(
        "Restored backup v{}. Restart metrodeck-daemon to activate.",
        latest.version_label
    ))
}

/// Spawn a detached replacement `metrodeck-daemon` with the same CLI args and exit cleanly so the new
/// binary binds the same port immediately.
pub fn schedule_self_restart() -> Result<(), String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("cannot locate current executable for restart: {e}"))?;
    let args: Vec<String> = std::env::args().skip(1).collect();

    #[cfg(unix)]
    {
        let mut quoted = vec![shell_quote(&exe.to_string_lossy())];
        for a in &args {
            quoted.push(shell_quote(a));
        }
        let cmdline = format!("sleep 0.6; exec {}", quoted.join(" "));
        std::process::Command::new("sh")
            .args(["-c", &format!("nohup sh -c {} >/dev/null 2>&1 &", shell_quote(&cmdline))])
            .spawn()
            .map_err(|e| format!("failed spawning restart helper: {e}"))?;
    }

    #[cfg(not(unix))]
    {
        std::process::Command::new(&exe)
            .args(&args)
            .spawn()
            .map_err(|e| format!("failed spawning replacement daemon: {e}"))?;
    }

    tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        std::process::exit(0);
    });

    Ok(())
}

#[cfg(unix)]
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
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

    Json(json!({
        "ok": true,
        "version_info": version_info,
        "config": cfg,
        "last_check": last_check,
        "job": job,
        "rollback_backups": backups,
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

    Json(json!({
        "ok": true,
        "check": check,
        "version_info": version_info,
        "config": cfg,
        "job": job,
        "rollback_backups": backups,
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
        let norm = ch.trim().to_ascii_lowercase();
        if !matches!(norm.as_str(), "stable" | "beta" | "nightly" | "git") {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "error": format!("unsupported channel '{ch}' (expected stable, beta, nightly, or git)")
                })),
            ));
        }
        cfg.channel = norm;
    }
    if let Some(v) = patch.auto_check {
        cfg.auto_check = v;
    }
    if let Some(v) = patch.auto_apply {
        cfg.auto_apply = v;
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
pub async fn api_system_restart() -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    match schedule_self_restart() {
        Ok(()) => Ok(Json(json!({
            "ok": true,
            "restarting": true,
            "message": "metrodeck-daemon is restarting and will reconnect automatically.",
        }))),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e })),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
