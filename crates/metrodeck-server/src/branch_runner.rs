//! Isolated Git Branch Runner & Preview Server for MetroDeck (`Alpha` vs `Branch` mode).
//!
//! Enables rapid prototyping of feature branches without risking `main`, production SQLite
//! state, running `tmux` agent sessions, or other devices (Android / other desktops):
//!
//! - **UI-only branch** (`!touches_backend`): builds `ui/dist` in an isolated git worktree
//!   and serves it at `/branch-ui/<slug>/` right on the live daemon (~6s switch, real live data).
//! - **Shadow Sandbox** (default when `crates/` changed): builds `metrodeck-daemon` in the
//!   isolated worktree (reusing the shared `CARGO_TARGET_DIR`), snapshots `auto-entity.db` to
//!   a temporary directory, and starts a second daemon on `:8429` with an isolated tmux socket
//!   (`AE_TMUX_SOCKET=metrodeck-branch-<slug>`). Production `:8420`, DB, and other devices
//!   stay 100% untouched.
//! - **Live Homelab Swap** (explicit opt-in): runs tests + staging smoke check, preserves an
//!   `ae-daemon.alpha` fallback binary + pre-swap DB backup, and atomically swaps `:8420`.

use std::collections::HashMap;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use axum::Json;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::process::{Child, Command};

use crate::state::AppState;
use crate::updater::{
    load_update_config, resolve_source_repo_dir, DAEMON_BUILD_PROFILE, DAEMON_GIT_BRANCH,
    DAEMON_GIT_SHA,
};

const MAX_BRANCH_LOG_LINES: usize = 200;

// -----------------------------------------------------------------------------
// Types
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchInfo {
    pub name: String,
    pub git_ref: String,
    pub sha: String,
    pub subject: String,
    pub committer_date: String,
    pub ahead_of_main: u32,
    pub behind_main: u32,
    pub touches_backend: bool,
    pub touches_ui: bool,
    pub touches_migrations: bool,
    pub is_remote_only: bool,
    pub is_main: bool,
    pub recommended_mode: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveBranchSession {
    pub branch: String,
    pub slug: String,
    pub sha: String,
    /// `"ui_only"` | `"sandbox"` | `"live"`
    pub mode: String,
    pub worktree_path: String,
    pub ui_dist_path: Option<String>,
    pub ui_preview_path: Option<String>,
    pub sandbox_port: Option<u16>,
    pub sandbox_pid: Option<u32>,
    pub sandbox_tmux_socket: Option<String>,
    pub started_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchJobStatus {
    /// `"idle"` | `"preparing"` | `"building_ui"` | `"building_daemon"` | `"starting_sandbox"` | `"swapping_live"` | `"active"` | `"stopping"` | `"failed"`
    pub state: String,
    pub branch: Option<String>,
    pub mode: Option<String>,
    pub message: Option<String>,
    pub error: Option<String>,
    pub logs: Vec<String>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
}

impl Default for BranchJobStatus {
    fn default() -> Self {
        Self {
            state: "idle".to_string(),
            branch: None,
            mode: None,
            message: None,
            error: None,
            logs: Vec::new(),
            started_at: None,
            finished_at: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchesOverviewResponse {
    pub ok: bool,
    pub repo_dir: Option<String>,
    pub current_daemon_branch: String,
    pub current_daemon_sha: String,
    pub is_sandbox_daemon: bool,
    pub sandbox_branch_name: Option<String>,
    pub alpha_fallback_available: bool,
    pub branches: Vec<BranchInfo>,
    pub active: Option<ActiveBranchSession>,
    pub job: BranchJobStatus,
}

#[derive(Debug, Deserialize)]
pub struct ListBranchesQuery {
    #[serde(default)]
    pub refresh: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct ActivateBranchRequest {
    pub branch: String,
    /// `"auto"` | `"ui_only"` | `"sandbox"` | `"live"`
    #[serde(default = "default_activate_mode")]
    pub mode: String,
    /// Must be explicitly `true` to allow `live` swap when the branch touches SQLite migrations.
    #[serde(default)]
    pub allow_migrations: bool,
}

fn default_activate_mode() -> String {
    "auto".to_string()
}

#[derive(Debug, Deserialize, Default)]
pub struct StopBranchRequest {
    /// When `true` and an `ae-daemon.alpha` fallback binary exists, atomically restore it and restart.
    #[serde(default)]
    pub restore_live_alpha: bool,
}

struct BranchRuntimeState {
    active: Option<ActiveBranchSession>,
    job: BranchJobStatus,
    sandbox_child: Option<Child>,
    sandbox_state_dir: Option<PathBuf>,
}

fn branch_runtime() -> &'static Mutex<BranchRuntimeState> {
    static STATE: OnceLock<Mutex<BranchRuntimeState>> = OnceLock::new();
    STATE.get_or_init(|| {
        Mutex::new(BranchRuntimeState {
            active: None,
            job: BranchJobStatus::default(),
            sandbox_child: None,
            sandbox_state_dir: None,
        })
    })
}

fn push_branch_log(line: impl Into<String>) {
    let text = line.into();
    if text.trim().is_empty() {
        return;
    }
    if let Ok(mut guard) = branch_runtime().lock() {
        guard.job.logs.push(text);
        if guard.job.logs.len() > MAX_BRANCH_LOG_LINES {
            let overflow = guard.job.logs.len() - MAX_BRANCH_LOG_LINES;
            guard.job.logs.drain(0..overflow);
        }
    }
}

fn set_branch_job(state: &str, message: impl Into<String>) {
    let msg = message.into();
    if let Ok(mut guard) = branch_runtime().lock() {
        guard.job.state = state.to_string();
        guard.job.message = Some(msg.clone());
    }
    push_branch_log(format!("[{state}] {msg}"));
}

// -----------------------------------------------------------------------------
// Strict Validation & Security Helpers
// -----------------------------------------------------------------------------

/// Validate a Git branch name strictly to prevent CLI flag injection, path traversal,
/// and shell metacharacter abuse.
pub fn validate_branch_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("branch name cannot be empty".to_string());
    }
    if trimmed.len() > 120 {
        return Err("branch name exceeds 120 characters".to_string());
    }
    if trimmed.starts_with('-')
        || trimmed.starts_with('/')
        || trimmed.ends_with('/')
        || trimmed.ends_with('.')
        || trimmed.ends_with(".lock")
        || trimmed.contains("..")
        || trimmed.contains("//")
        || trimmed.contains("@{")
    {
        return Err(format!("invalid git branch name '{trimmed}'"));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
    {
        return Err(format!(
            "invalid characters in branch name '{trimmed}' (only [A-Za-z0-9._/-] allowed)"
        ));
    }
    for segment in trimmed.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." || segment.starts_with('.') {
            return Err(format!("invalid branch segment in '{trimmed}'"));
        }
    }
    Ok(trimmed.to_string())
}

/// Derive a collision-resistant, filesystem-safe slug for a branch name.
pub fn branch_slug(branch: &str) -> String {
    let mut base: String = branch
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    while base.contains("--") {
        base = base.replace("--", "-");
    }
    let trimmed = base.trim_matches('-');
    let prefix = if trimmed.is_empty() {
        "branch"
    } else if trimmed.len() > 36 {
        &trimmed[..36]
    } else {
        trimmed
    };
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in branch.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let short_hash = format!("{:06x}", hash & 0xff_ffff);
    format!("{prefix}-{short_hash}")
}

/// Validate an incoming HTTP `Origin` header before forwarding it into a sandbox daemon's
/// `METRODECK_ALLOWED_ORIGINS` environment variable.
///
/// Accepts ONLY a single `http://` or `https://` origin (no commas, whitespace, path, query,
/// fragment, or userinfo) whose host is loopback (`localhost` / `127.0.0.1` / `::1`),
/// Tailscale (`100.64.0.0/10` or `*.ts.net`), or already listed in `existing_allowed`.
pub fn validate_caller_origin(raw: &str, existing_allowed: &[String]) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 256
        || trimmed.contains(',')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let parsed = reqwest::Url::parse(trimmed).ok()?;
    let scheme = parsed.scheme();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || (parsed.path() != "" && parsed.path() != "/")
    {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    let normalized = match parsed.port() {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    };
    let bare_host = host.trim_start_matches('[').trim_end_matches(']');
    let is_loopback = bare_host == "localhost"
        || bare_host
            .parse::<std::net::IpAddr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false);
    let is_tailscale = bare_host.ends_with(".ts.net")
        || bare_host
            .parse::<std::net::Ipv4Addr>()
            .map(|v4| {
                let o = v4.octets();
                o[0] == 100 && (o[1] & 0xc0) == 64
            })
            .unwrap_or(false);
    let is_explicitly_allowed = existing_allowed.iter().any(|allowed| {
        let a = allowed.trim().trim_end_matches('/');
        a.eq_ignore_ascii_case(&normalized)
    });
    if is_loopback || is_tailscale || is_explicitly_allowed {
        Some(normalized)
    } else {
        None
    }
}

/// Create and verify a `0700` user-private directory (refusing symlinks).
fn ensure_private_dir(path: &Path) -> Result<(), String> {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "refusing symlinked branch-runner directory '{}'",
                path.display()
            ));
        }
    }
    std::fs::create_dir_all(path)
        .map_err(|e| format!("create private dir '{}': {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("chmod 0700 '{}': {e}", path.display()))?;
    }
    Ok(())
}

/// User-private base directory for branch worktrees, sandbox DBs, and isolated Cargo target cache
/// (never predictable world-writable `/tmp/metrodeck-branch-*` and never clobbering the live repo's `target/`).
fn branch_runner_private_root(state: &AppState) -> Result<PathBuf, String> {
    let base = state
        .config
        .db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .or_else(|| {
            std::env::var_os("XDG_CACHE_HOME")
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        })
        .unwrap_or_else(|| PathBuf::from("data"));
    let abs_base = if base.is_absolute() {
        base
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(&base))
            .unwrap_or(base)
    };
    let root = abs_base.join("branch-runner");
    ensure_private_dir(&root)?;
    Ok(root)
}

pub fn is_sandbox_daemon() -> bool {
    std::env::var("METRODECK_BRANCH_SANDBOX")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

pub fn sandbox_branch_name() -> Option<String> {
    std::env::var("METRODECK_BRANCH_NAME")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn alpha_fallback_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let mut name = exe.file_name()?.to_os_string();
    name.push(".alpha");
    Some(exe.with_file_name(name))
}

fn has_alpha_fallback() -> bool {
    alpha_fallback_path().map(|p| p.is_file()).unwrap_or(false)
}

/// Resolve a requested static path safely inside `dist_root`, preventing traversal/symlink escape.
pub fn resolve_branch_ui_file(dist_root: &Path, rel_path: &str) -> Option<PathBuf> {
    let canon_root = std::fs::canonicalize(dist_root).ok()?;
    let cleaned = rel_path.trim_start_matches('/');
    if cleaned.contains('\0') {
        return None;
    }
    let candidate = if cleaned.is_empty() {
        canon_root.join("index.html")
    } else {
        // Reject explicit traversal segments before hitting the filesystem.
        for seg in cleaned.split('/') {
            if seg == ".." || seg == "." || seg.contains('\\') {
                return None;
            }
        }
        let direct = canon_root.join(cleaned);
        if direct.is_file() {
            direct
        } else if !cleaned.contains('.') {
            // SPA fallback only for extensionless client routes
            canon_root.join("index.html")
        } else {
            return None;
        }
    };
    let canon_file = std::fs::canonicalize(&candidate).ok()?;
    if !canon_file.starts_with(&canon_root) || !canon_file.is_file() {
        return None;
    }
    Some(canon_file)
}

fn mime_type_for_path(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("html") | Some("htm") => "text/html; charset=utf-8",
        Some("js") | Some("mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("json") | Some("webmanifest") => "application/json; charset=utf-8",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    }
}

fn pick_sandbox_port(bind_host: &str) -> Result<u16, String> {
    for port in 8429u16..=8459u16 {
        if TcpListener::bind((bind_host, port)).is_ok() {
            return Ok(port);
        }
    }
    let listener = TcpListener::bind((bind_host, 0))
        .map_err(|e| format!("failed to allocate sandbox port on {bind_host}: {e}"))?;
    listener
        .local_addr()
        .map(|a| a.port())
        .map_err(|e| format!("failed to read allocated sandbox port: {e}"))
}

fn extract_bind_host(bind_addr: &str) -> String {
    if let Some(rest) = bind_addr.strip_prefix('[') {
        if let Some((host, _)) = rest.split_once(']') {
            return host.to_string();
        }
    }
    if let Some((host, _)) = bind_addr.rsplit_once(':') {
        if !host.is_empty() {
            return host.to_string();
        }
    }
    "127.0.0.1".to_string()
}

async fn run_git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .await
        .map_err(|e| format!("git {:?} spawn failed: {e}", args))?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

async fn resolve_main_base_ref(repo: &Path) -> Option<String> {
    for candidate in ["origin/main", "main", "origin/master", "master"] {
        if run_git(repo, &["rev-parse", "--verify", "--quiet", candidate])
            .await
            .is_ok()
        {
            return Some(candidate.to_string());
        }
    }
    None
}

async fn inspect_branches(repo: &Path, refresh: bool) -> Result<Vec<BranchInfo>, String> {
    if refresh {
        let _ = Command::new("git")
            .current_dir(repo)
            .args(["fetch", "--all", "--prune", "--quiet"])
            .output()
            .await;
    }

    let main_ref = resolve_main_base_ref(repo).await;
    let raw = run_git(
        repo,
        &[
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname)\t%(refname:short)\t%(objectname:short=8)\t%(committerdate:iso-strict)\t%(subject)",
            "refs/heads",
            "refs/remotes/origin",
        ],
    )
    .await?;

    // Deduplicate: prefer local branch over origin/<branch> when both exist
    let mut by_name: HashMap<String, (String, String, String, String, bool)> = HashMap::new();
    let mut order: Vec<String> = Vec::new();

    for line in raw.lines() {
        let cols: Vec<&str> = line.splitn(5, '\t').collect();
        if cols.len() < 5 {
            continue;
        }
        let full_ref = cols[0].trim();
        let short_ref = cols[1].trim();
        let sha = cols[2].trim().to_string();
        let date = cols[3].trim().to_string();
        let subject = cols[4].trim().to_string();

        if full_ref == "refs/remotes/origin/HEAD" || short_ref == "origin/HEAD" {
            continue;
        }

        let (logical_name, is_remote) = if let Some(rest) = full_ref.strip_prefix("refs/heads/") {
            (rest.to_string(), false)
        } else if let Some(rest) = full_ref.strip_prefix("refs/remotes/origin/") {
            (rest.to_string(), true)
        } else {
            continue;
        };

        if validate_branch_name(&logical_name).is_err() {
            continue;
        }

        if let Some(existing) = by_name.get(&logical_name) {
            // Keep local branch over remote-only duplicate
            if !existing.4 {
                continue;
            }
        } else {
            order.push(logical_name.clone());
        }
        by_name.insert(
            logical_name,
            (short_ref.to_string(), sha, date, subject, is_remote),
        );
    }

    // Limit to 30 most recent branches to keep endpoint crisp
    order.truncate(30);

    let mut out = Vec::with_capacity(order.len());
    for name in order {
        let Some((git_ref, sha, committer_date, subject, is_remote_only)) = by_name.remove(&name)
        else {
            continue;
        };
        let is_main = name == "main" || name == "master";
        let (ahead_of_main, behind_main, touches_backend, touches_ui, touches_migrations) =
            if let Some(ref base) = main_ref {
                if is_main {
                    (0, 0, false, false, false)
                } else {
                    let counts = run_git(
                        repo,
                        &[
                            "rev-list",
                            "--left-right",
                            "--count",
                            &format!("{base}...{git_ref}"),
                        ],
                    )
                    .await
                    .ok()
                    .and_then(|s| {
                        let mut parts = s.split_whitespace();
                        let behind = parts.next()?.parse::<u32>().ok()?;
                        let ahead = parts.next()?.parse::<u32>().ok()?;
                        Some((ahead, behind))
                    })
                    .unwrap_or((0, 0));

                    let diff_files = run_git(
                        repo,
                        &[
                            "diff",
                            "--name-only",
                            &format!("{base}...{git_ref}"),
                        ],
                    )
                    .await
                    .unwrap_or_default();

                    let mut backend = false;
                    let mut ui = false;
                    let mut migrations = false;
                    for file in diff_files.lines() {
                        if file.starts_with("crates/") || file == "Cargo.toml" || file == "Cargo.lock"
                        {
                            backend = true;
                        }
                        if file.starts_with("crates/metrodeck-store/") {
                            migrations = true;
                        }
                        if file.starts_with("ui/") {
                            ui = true;
                        }
                    }
                    (counts.0, counts.1, backend, ui, migrations)
                }
            } else {
                (0, 0, false, true, false)
            };

        let recommended_mode = if touches_backend {
            "sandbox".to_string()
        } else {
            "ui_only".to_string()
        };

        out.push(BranchInfo {
            name,
            git_ref,
            sha,
            subject,
            committer_date,
            ahead_of_main,
            behind_main,
            touches_backend,
            touches_ui,
            touches_migrations,
            is_remote_only,
            is_main,
            recommended_mode,
        });
    }

    Ok(out)
}

// -----------------------------------------------------------------------------
// Stop / Cleanup Helpers
// -----------------------------------------------------------------------------

async fn stop_sandbox_process_and_cleanup() {
    let (child_opt, socket_opt, state_dir_opt) = {
        let mut guard = match branch_runtime().lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        let socket = guard
            .active
            .as_ref()
            .and_then(|a| a.sandbox_tmux_socket.clone());
        (
            guard.sandbox_child.take(),
            socket,
            guard.sandbox_state_dir.take(),
        )
    };

    if let Some(mut child) = child_opt {
        let _ = child.kill().await;
        let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
    }

    if let Some(sock) = socket_opt {
        let _ = Command::new("tmux")
            .args(["-L", &sock, "kill-server"])
            .output()
            .await;
    }

    if let Some(dir) = state_dir_opt {
        let _ = std::fs::remove_dir_all(&dir);
    }
}

fn snapshot_sqlite_db(src_db: &Path, dst_db: &Path) -> Result<(), String> {
    if let Some(parent) = dst_db.parent() {
        ensure_private_dir(parent)?;
    }
    if src_db.is_file() {
        std::fs::copy(src_db, dst_db)
            .map_err(|e| format!("snapshot db {}: {e}", src_db.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dst_db, std::fs::Permissions::from_mode(0o600));
        }
        for suffix in ["-wal", "-shm"] {
            let mut src_extra = src_db.as_os_str().to_os_string();
            src_extra.push(suffix);
            let src_extra_path = PathBuf::from(src_extra);
            if src_extra_path.is_file() {
                let mut dst_extra = dst_db.as_os_str().to_os_string();
                dst_extra.push(suffix);
                let dst_extra_path = PathBuf::from(dst_extra);
                if std::fs::copy(&src_extra_path, &dst_extra_path).is_ok() {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = std::fs::set_permissions(
                            &dst_extra_path,
                            std::fs::Permissions::from_mode(0o600),
                        );
                    }
                }
            }
        }
    }
    Ok(())
}

// -----------------------------------------------------------------------------
// Branch Activation Worker
// -----------------------------------------------------------------------------

async fn run_branch_activation(
    state: AppState,
    repo: PathBuf,
    branch_info: BranchInfo,
    requested_mode: String,
    allow_migrations: bool,
    caller_origin: Option<String>,
) {
    let branch_name = branch_info.name.clone();
    let slug = branch_slug(&branch_name);

    let effective_mode = match requested_mode.as_str() {
        "ui_only" | "sandbox" | "live" => requested_mode.clone(),
        _ => branch_info.recommended_mode.clone(),
    };

    if effective_mode == "live" && branch_info.touches_migrations && !allow_migrations {
        let err = format!(
            "Branch '{}' modifies database schema (crates/metrodeck-store/). Use Shadow Sandbox (:8429) or confirm allow_migrations to promote live.",
            branch_name
        );
        if let Ok(mut guard) = branch_runtime().lock() {
            guard.job.state = "failed".to_string();
            guard.job.error = Some(err.clone());
            guard.job.finished_at = Some(Utc::now());
            guard.job.logs.push(format!("[failed] {err}"));
        }
        return;
    }

    let result: Result<ActiveBranchSession, String> = async {
        set_branch_job(
            "preparing",
            format!("Creating isolated worktree for '{}' ({})…", branch_name, effective_mode),
        );

        let private_root = branch_runner_private_root(&state)?;
        let worktree_root = private_root.join("worktrees");
        ensure_private_dir(&worktree_root)?;
        let wt_dir = worktree_root.join(&slug);

        // Clean any stale worktree cleanly
        let _ = Command::new("git")
            .current_dir(&repo)
            .args(["worktree", "remove", "--force", &wt_dir.to_string_lossy()])
            .output()
            .await;
        if wt_dir.exists() {
            let _ = std::fs::remove_dir_all(&wt_dir);
        }
        let _ = Command::new("git")
            .current_dir(&repo)
            .args(["worktree", "prune"])
            .output()
            .await;

        run_git(
            &repo,
            &[
                "worktree",
                "add",
                "--force",
                "--detach",
                &wt_dir.to_string_lossy(),
                &branch_info.git_ref,
            ],
        )
        .await?;

        let resolved_sha = run_git(&wt_dir, &["rev-parse", "--short=8", "HEAD"])
            .await
            .unwrap_or_else(|_| branch_info.sha.clone());
        push_branch_log(format!(
            "Checked out {} @ {} in {}",
            branch_info.git_ref,
            resolved_sha,
            wt_dir.display()
        ));

        // Build UI bundle with exact base `/branch-ui/<slug>/` so assets load cleanly
        // even on older branches whose vite.config.ts doesn't set a relative base.
        let ui_dir = wt_dir.join("ui");
        let ui_dist_dir = ui_dir.join("dist");
        let mut ui_dist_path: Option<String> = None;
        let mut ui_preview_path: Option<String> = None;

        if ui_dir.join("package.json").is_file() {
            set_branch_job("building_ui", format!("Building branch UI bundle for '{}'…", branch_name));

            let repo_nm = repo.join("ui").join("node_modules");
            let wt_nm = ui_dir.join("node_modules");
            if !wt_nm.exists() && repo_nm.is_dir() {
                #[cfg(unix)]
                {
                    let _ = std::os::unix::fs::symlink(&repo_nm, &wt_nm);
                }
            }
            if !wt_nm.exists() {
                push_branch_log("Installing UI dependencies (npm install)…");
                let npm_install = Command::new("npm")
                    .current_dir(&ui_dir)
                    .args(["install", "--no-audit", "--no-fund"])
                    .output()
                    .await
                    .map_err(|e| format!("npm install failed: {e}"))?;
                if !npm_install.status.success() {
                    return Err(format!(
                        "npm install failed: {}",
                        String::from_utf8_lossy(&npm_install.stderr).trim()
                    ));
                }
            }

            let base_arg = format!("--base=/branch-ui/{slug}/");
            let vite_build = Command::new("npx")
                .current_dir(&ui_dir)
                .args(["vite", "build", &base_arg])
                .output()
                .await
                .map_err(|e| format!("vite build failed: {e}"))?;
            if !vite_build.status.success() {
                let stderr = String::from_utf8_lossy(&vite_build.stderr);
                let stdout = String::from_utf8_lossy(&vite_build.stdout);
                return Err(format!(
                    "UI build failed:\n{}\n{}",
                    stdout.trim(),
                    stderr.trim()
                ));
            }
            push_branch_log(format!("Built UI bundle -> {}", ui_dist_dir.display()));
            ui_dist_path = Some(ui_dist_dir.to_string_lossy().into_owned());
            ui_preview_path = Some(format!("/branch-ui/{slug}/"));
        }

        // Stop any previous sandbox before starting the new target
        stop_sandbox_process_and_cleanup().await;

        if effective_mode == "ui_only" {
            return Ok(ActiveBranchSession {
                branch: branch_name.clone(),
                slug: slug.clone(),
                sha: resolved_sha,
                mode: "ui_only".to_string(),
                worktree_path: wt_dir.to_string_lossy().into_owned(),
                ui_dist_path,
                ui_preview_path,
                sandbox_port: None,
                sandbox_pid: None,
                sandbox_tmux_socket: None,
                started_at: Utc::now(),
            });
        }

        // Build metrodeck-daemon in an isolated user-private CARGO_TARGET_DIR so untrusted branch
        // builds never overwrite or poison the live repository's `target/` artifacts.
        let branch_target_dir = private_root.join("cargo-target");
        ensure_private_dir(&branch_target_dir)?;
        let use_release = effective_mode == "live" && DAEMON_BUILD_PROFILE == "release";
        set_branch_job(
            "building_daemon",
            format!(
                "Building branch daemon ({})…",
                if use_release { "release" } else { "debug" }
            ),
        );
        let mut cargo_args = vec!["build", "--bin", "metrodeck-daemon"];
        if use_release {
            cargo_args.push("--release");
        }
        let cargo_out = Command::new("cargo")
            .current_dir(&wt_dir)
            .env("CARGO_TARGET_DIR", &branch_target_dir)
            .args(&cargo_args)
            .output()
            .await
            .map_err(|e| format!("cargo build failed to spawn: {e}"))?;
        if !cargo_out.status.success() {
            let stderr = String::from_utf8_lossy(&cargo_out.stderr);
            let tail: String = stderr
                .lines()
                .rev()
                .take(25)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join("\n");
            return Err(format!("cargo build failed:\n{tail}"));
        }

        let bin_name = if cfg!(windows) {
            "metrodeck-daemon.exe"
        } else {
            "metrodeck-daemon"
        };
        let profile_dir = if use_release { "release" } else { "debug" };
        let built_bin = branch_target_dir.join(profile_dir).join(bin_name);
        if !built_bin.is_file() {
            return Err(format!(
                "built binary not found at {}",
                built_bin.display()
            ));
        }

        if effective_mode == "sandbox" {
            set_branch_job("starting_sandbox", "Snapshotting DB and starting isolated sandbox daemon…");
            let sandboxes_root = private_root.join("sandboxes");
            ensure_private_dir(&sandboxes_root)?;
            let sandbox_state_dir =
                sandboxes_root.join(format!("{slug}-{}", uuid::Uuid::now_v7().simple()));
            ensure_private_dir(&sandbox_state_dir)?;
            let sandbox_creds_dir = sandbox_state_dir.join("credentials");
            ensure_private_dir(&sandbox_creds_dir)?;
            let snapshot_db = sandbox_state_dir.join("auto-entity.db");
            snapshot_sqlite_db(&state.config.db_path, &snapshot_db)?;

            let bind_host = extract_bind_host(&state.config.bind_addr);
            let sandbox_port = pick_sandbox_port(&bind_host)?;
            let sandbox_bind = format!("{bind_host}:{sandbox_port}");
            let tmux_socket = format!("metrodeck-branch-{slug}");

            let mut cmd = Command::new(&built_bin);
            cmd.args([
                "--bind",
                &sandbox_bind,
                "--db",
                &snapshot_db.to_string_lossy(),
                "--credentials-dir",
                &sandbox_creds_dir.to_string_lossy(),
                "--workspaces-dir",
                &state.config.workspaces_dir.to_string_lossy(),
            ]);

            // Inherit auth posture cleanly so OIDC / pairing token works seamlessly
            let auth_mode_str = match state.config.auth_mode {
                metrodeck_protocol::InfraAuthMode::Disabled => "disabled",
                metrodeck_protocol::InfraAuthMode::PairingToken => "pairing_token",
                metrodeck_protocol::InfraAuthMode::Oidc => "oidc",
            };
            cmd.args(["--auth-mode", auth_mode_str]);
            if let Some(ref issuer) = state.config.oidc_issuer {
                cmd.args(["--oidc-issuer", issuer]);
            }
            if !state.config.oidc_allowed_emails.is_empty() {
                cmd.args([
                    "--oidc-allowed-email",
                    &state.config.oidc_allowed_emails.join(","),
                ]);
            }
            if !state.config.oidc_allowed_subs.is_empty() {
                cmd.args([
                    "--oidc-allowed-sub",
                    &state.config.oidc_allowed_subs.join(","),
                ]);
            }
            if !state.config.oidc_audiences.is_empty() {
                cmd.args(["--oidc-audience", &state.config.oidc_audiences.join(",")]);
            }
            if let Some(ref tok) = state.config.pairing_token {
                // Pass pairing token via env var (not CLI argv) so it never leaks in process listings.
                cmd.env("AE_PAIRING_TOKEN", tok);
            }

            // Allow the live daemon's UI origin to talk to the sandbox port cleanly (strictly validated)
            let mut allowed_origins: Vec<String> = Vec::new();
            if let Ok(existing) = std::env::var("METRODECK_ALLOWED_ORIGINS") {
                for o in existing.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    allowed_origins.push(o.to_string());
                }
            }
            if let Some(ref orig) = caller_origin {
                if let Some(valid_origin) = validate_caller_origin(orig, &allowed_origins) {
                    if !allowed_origins
                        .iter()
                        .any(|a| a.eq_ignore_ascii_case(&valid_origin))
                    {
                        allowed_origins.push(valid_origin);
                    }
                }
            }
            if !allowed_origins.is_empty() {
                cmd.env("METRODECK_ALLOWED_ORIGINS", allowed_origins.join(","));
            }

            cmd.env("AE_TMUX_SOCKET", &tmux_socket);
            cmd.env("METRODECK_BRANCH_SANDBOX", "1");
            cmd.env("METRODECK_BRANCH_NAME", &branch_name);
            if let Some(ref dist) = ui_dist_path {
                cmd.env("METRODECK_BRANCH_UI_DIR", dist);
            }
            cmd.stdout(std::process::Stdio::null());
            cmd.stderr(std::process::Stdio::null());

            let child = cmd
                .spawn()
                .map_err(|e| format!("failed to spawn sandbox daemon: {e}"))?;
            let sandbox_pid = child.id();

            // Wait for sandbox /healthz
            let probe_url = format!("http://127.0.0.1:{sandbox_port}/healthz");
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(2))
                .build()
                .map_err(|e| format!("http client init failed: {e}"))?;
            let mut healthy = false;
            for _ in 0..40 {
                if let Ok(resp) = client.get(&probe_url).send().await {
                    if resp.status().is_success() {
                        healthy = true;
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            if !healthy {
                let mut dead = child;
                let _ = dead.kill().await;
                let _ = std::fs::remove_dir_all(&sandbox_state_dir);
                return Err(format!(
                    "Sandbox daemon on port {sandbox_port} failed to pass /healthz within 20s"
                ));
            }

            if let Ok(mut guard) = branch_runtime().lock() {
                guard.sandbox_child = Some(child);
                guard.sandbox_state_dir = Some(sandbox_state_dir);
            }
            push_branch_log(format!(
                "Sandbox daemon healthy on :{sandbox_port} (isolated tmux socket: {tmux_socket})"
            ));

            return Ok(ActiveBranchSession {
                branch: branch_name.clone(),
                slug: slug.clone(),
                sha: resolved_sha,
                mode: "sandbox".to_string(),
                worktree_path: wt_dir.to_string_lossy().into_owned(),
                ui_dist_path,
                ui_preview_path,
                sandbox_port: Some(sandbox_port),
                sandbox_pid,
                sandbox_tmux_socket: Some(tmux_socket),
                started_at: Utc::now(),
            });
        }

        // Live swap mode: preserve `.alpha` fallback binary + pre-swap DB backup + smoke check
        set_branch_job("swapping_live", "Running staging smoke test before live swap…");
        let smoke_port = pick_sandbox_port("127.0.0.1")?;
        let smoke_dir = private_root.join(format!(
            "live-smoke-{}",
            uuid::Uuid::now_v7().simple()
        ));
        ensure_private_dir(&smoke_dir)?;
        let mut smoke_child = Command::new(&built_bin)
            .args([
                "--bind",
                &format!("127.0.0.1:{smoke_port}"),
                "--db",
                &smoke_dir.join("smoke.db").to_string_lossy(),
                "--credentials-dir",
                &smoke_dir.join("creds").to_string_lossy(),
                "--workspaces-dir",
                &smoke_dir.join("ws").to_string_lossy(),
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("spawn staging smoke daemon failed: {e}"))?;

        let smoke_client = reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
            .map_err(|e| format!("smoke http client failed: {e}"))?;
        let mut smoke_ok = false;
        for _ in 0..30 {
            if let Ok(resp) = smoke_client
                .get(format!("http://127.0.0.1:{smoke_port}/healthz"))
                .send()
                .await
            {
                if resp.status().is_success() {
                    smoke_ok = true;
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        let _ = smoke_child.kill().await;
        let _ = smoke_child.wait().await;
        let _ = std::fs::remove_dir_all(&smoke_dir);
        if !smoke_ok {
            return Err("Staging smoke test failed — aborting live swap to protect :8420".into());
        }

        let live_exe = std::env::current_exe()
            .map_err(|e| format!("resolve current_exe failed: {e}"))?;
        // Preserve pristine Alpha fallback ONLY on first branch swap
        if let Some(alpha_bak) = alpha_fallback_path() {
            if !alpha_bak.is_file() {
                std::fs::copy(&live_exe, &alpha_bak)
                    .map_err(|e| format!("backup alpha fallback failed: {e}"))?;
                push_branch_log(format!("Saved Alpha rollback anchor -> {}", alpha_bak.display()));
            }
        }
        // Snapshot production DB before live swap
        let db_backup = state.config.db_path.with_extension(format!(
            "db.pre-branch-{}",
            Utc::now().format("%Y%m%d-%H%M%S")
        ));
        let _ = snapshot_sqlite_db(&state.config.db_path, &db_backup);

        // Atomic replace of live executable using unique staging path
        let exe_name = live_exe
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("metrodeck-daemon");
        let staged_new = live_exe.with_file_name(format!(
            ".{exe_name}.branch-new.{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::copy(&built_bin, &staged_new)
            .map_err(|e| format!("stage new binary failed: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&staged_new, std::fs::Permissions::from_mode(0o755));
        }
        std::fs::rename(&staged_new, &live_exe)
            .map_err(|e| {
                let _ = std::fs::remove_file(&staged_new);
                format!("atomic swap of live daemon failed: {e}")
            })?;

        push_branch_log("Atomic live binary swap complete — restarting daemon…");
        let _ = crate::updater::schedule_self_restart();

        Ok(ActiveBranchSession {
            branch: branch_name.clone(),
            slug: slug.clone(),
            sha: resolved_sha,
            mode: "live".to_string(),
            worktree_path: wt_dir.to_string_lossy().into_owned(),
            ui_dist_path,
            ui_preview_path,
            sandbox_port: None,
            sandbox_pid: None,
            sandbox_tmux_socket: None,
            started_at: Utc::now(),
        })
    }
    .await;

    match result {
        Ok(session) => {
            if let Ok(mut guard) = branch_runtime().lock() {
                guard.active = Some(session.clone());
                guard.job.state = "active".to_string();
                guard.job.message = Some(format!(
                    "Branch '{}' active ({})",
                    session.branch, session.mode
                ));
                guard.job.error = None;
                guard.job.finished_at = Some(Utc::now());
            }
        }
        Err(err) => {
            if let Ok(mut guard) = branch_runtime().lock() {
                guard.job.state = "failed".to_string();
                guard.job.error = Some(err.clone());
                guard.job.message = Some("Branch activation failed".to_string());
                guard.job.finished_at = Some(Utc::now());
                guard.job.logs.push(format!("[failed] {err}"));
            }
        }
    }
}

// -----------------------------------------------------------------------------
// HTTP Handlers
// -----------------------------------------------------------------------------

pub async fn api_list_branches(
    State(state): State<AppState>,
    Query(query): Query<ListBranchesQuery>,
) -> Json<BranchesOverviewResponse> {
    let cfg = load_update_config(&state);
    let repo_dir = resolve_source_repo_dir(&state, &cfg);
    let branches = match repo_dir.as_deref() {
        Some(repo) => inspect_branches(repo, query.refresh.unwrap_or(false))
            .await
            .unwrap_or_default(),
        None => Vec::new(),
    };
    let (active, job) = branch_runtime()
        .lock()
        .map(|g| (g.active.clone(), g.job.clone()))
        .unwrap_or_else(|_| (None, BranchJobStatus::default()));

    Json(BranchesOverviewResponse {
        ok: true,
        repo_dir: repo_dir.map(|p| p.to_string_lossy().into_owned()),
        current_daemon_branch: DAEMON_GIT_BRANCH.to_string(),
        current_daemon_sha: DAEMON_GIT_SHA.to_string(),
        is_sandbox_daemon: is_sandbox_daemon(),
        sandbox_branch_name: sandbox_branch_name(),
        alpha_fallback_available: has_alpha_fallback(),
        branches,
        active,
        job,
    })
}

pub async fn api_branch_status() -> Json<Value> {
    let (active, job) = branch_runtime()
        .lock()
        .map(|g| (g.active.clone(), g.job.clone()))
        .unwrap_or_else(|_| (None, BranchJobStatus::default()));
    Json(json!({
        "ok": true,
        "is_sandbox_daemon": is_sandbox_daemon(),
        "sandbox_branch_name": sandbox_branch_name(),
        "alpha_fallback_available": has_alpha_fallback(),
        "active": active,
        "job": job,
    }))
}

pub async fn api_activate_branch(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ActivateBranchRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let branch_name = validate_branch_name(&req.branch).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e })),
        )
    })?;

    let mode = req.mode.trim().to_ascii_lowercase();
    if !matches!(mode.as_str(), "auto" | "ui_only" | "sandbox" | "live") {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": format!("invalid mode '{}' (expected auto, ui_only, sandbox, or live)", req.mode)
            })),
        ));
    }

    let cfg = load_update_config(&state);
    let repo = resolve_source_repo_dir(&state, &cfg).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": "No MetroDeck git repository detected on this host. Set AE_SOURCE_REPO_DIR or clone MetroDeck under workspaces_dir/metrodeck/main."
            })),
        )
    })?;

    let branches = inspect_branches(&repo, true).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e })),
        )
    })?;
    let branch_info = branches
        .into_iter()
        .find(|b| b.name == branch_name)
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(json!({
                    "ok": false,
                    "error": format!("Branch '{branch_name}' not found locally or on origin")
                })),
            )
        })?;

    // Reject overlapping activation
    {
        let mut guard = branch_runtime().lock().map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": "branch runtime lock poisoned" })),
            )
        })?;
        if matches!(
            guard.job.state.as_str(),
            "preparing" | "building_ui" | "building_daemon" | "starting_sandbox" | "swapping_live"
        ) {
            return Err((
                StatusCode::CONFLICT,
                Json(json!({
                    "ok": false,
                    "error": "A branch activation is already in progress"
                })),
            ));
        }
        guard.job = BranchJobStatus {
            state: "preparing".to_string(),
            branch: Some(branch_name.clone()),
            mode: Some(mode.clone()),
            message: Some(format!("Starting branch '{branch_name}'…")),
            error: None,
            logs: vec![format!("[queued] Activating branch '{branch_name}' (mode={mode})")],
            started_at: Some(Utc::now()),
            finished_at: None,
        };
    }

    let caller_origin = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    tokio::spawn(run_branch_activation(
        state,
        repo,
        branch_info,
        mode,
        req.allow_migrations,
        caller_origin,
    ));

    let job = branch_runtime()
        .lock()
        .map(|g| g.job.clone())
        .unwrap_or_default();
    Ok(Json(json!({ "ok": true, "job": job })))
}

pub async fn api_stop_branch(
    Json(req): Json<StopBranchRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if let Ok(mut guard) = branch_runtime().lock() {
        guard.job.state = "stopping".to_string();
        guard.job.message = Some("Returning to Alpha…".to_string());
    }

    stop_sandbox_process_and_cleanup().await;

    let mut restored_alpha = false;
    if req.restore_live_alpha {
        if let (Ok(live_exe), Some(alpha_bak)) = (std::env::current_exe(), alpha_fallback_path()) {
            if alpha_bak.is_file() {
                let staged = live_exe.with_extension("alpha-restore");
                if std::fs::copy(&alpha_bak, &staged).is_ok() {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = std::fs::set_permissions(
                            &staged,
                            std::fs::Permissions::from_mode(0o755),
                        );
                    }
                    if std::fs::rename(&staged, &live_exe).is_ok() {
                        let _ = std::fs::remove_file(&alpha_bak);
                        restored_alpha = true;
                        let _ = crate::updater::schedule_self_restart();
                    }
                }
            }
        }
    }

    if let Ok(mut guard) = branch_runtime().lock() {
        guard.active = None;
        guard.job = BranchJobStatus {
            state: "idle".to_string(),
            branch: None,
            mode: None,
            message: Some(if restored_alpha {
                "Restored Alpha daemon binary — restarting…".to_string()
            } else {
                "Returned to Alpha".to_string()
            }),
            error: None,
            logs: Vec::new(),
            started_at: None,
            finished_at: Some(Utc::now()),
        };
    }

    Ok(Json(json!({
        "ok": true,
        "restored_live_alpha": restored_alpha
    })))
}

fn active_ui_dist_for_slug(slug: &str) -> Option<PathBuf> {
    if let Ok(guard) = branch_runtime().lock() {
        if let Some(ref active) = guard.active {
            if active.slug == slug {
                if let Some(ref dist) = active.ui_dist_path {
                    return Some(PathBuf::from(dist));
                }
            }
        }
    }
    // Also support serving from METRODECK_BRANCH_UI_DIR inside a sandbox daemon process
    if let Ok(env_dist) = std::env::var("METRODECK_BRANCH_UI_DIR") {
        let p = PathBuf::from(env_dist.trim());
        if p.is_dir() {
            return Some(p);
        }
    }
    None
}

fn serve_branch_asset(slug: &str, rel_path: &str) -> Response {
    let Some(dist_root) = active_ui_dist_for_slug(slug) else {
        return Response::builder()
            .status(StatusCode::NOT_FOUND)
            .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
            .body(Body::from("Branch UI preview is not active for this slug."))
            .unwrap();
    };
    let Some(file_path) = resolve_branch_ui_file(&dist_root, rel_path) else {
        return Response::builder()
            .status(StatusCode::NOT_FOUND)
            .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
            .body(Body::from("Asset not found."))
            .unwrap();
    };
    let Ok(bytes) = std::fs::read(&file_path) else {
        return Response::builder()
            .status(StatusCode::INTERNAL_SERVER_ERROR)
            .body(Body::from("Failed to read asset."))
            .unwrap();
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_static(mime_type_for_path(&file_path)),
        )
        .header(header::CACHE_CONTROL, "no-store")
        .header(
            header::CONTENT_SECURITY_POLICY,
            "default-src 'self'; script-src 'self'; object-src 'none'; frame-ancestors 'none'",
        )
        .header("x-content-type-options", "nosniff")
        .header("x-frame-options", "DENY")
        .body(Body::from(bytes))
        .unwrap()
}

pub async fn api_serve_branch_ui_root(AxumPath(slug): AxumPath<String>) -> Response {
    serve_branch_asset(&slug, "index.html")
}

pub async fn api_serve_branch_ui_asset(
    AxumPath((slug, path)): AxumPath<(String, String)>,
) -> Response {
    serve_branch_asset(&slug, &path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_branch_name_blocks_injection_and_traversal() {
        assert!(validate_branch_name("feat/ui-instant-sessions-simpler-spawn").is_ok());
        assert!(validate_branch_name("fix/tmux_3.2a").is_ok());
        assert!(validate_branch_name("").is_err());
        assert!(validate_branch_name("--upload-pack=evil").is_err());
        assert!(validate_branch_name("feat/../../etc/passwd").is_err());
        assert!(validate_branch_name("feat/a;rm -rf /").is_err());
        assert!(validate_branch_name("feat/a$(whoami)").is_err());
        assert!(validate_branch_name("feat/bad.lock").is_err());
        assert!(validate_branch_name("feat/@{1}").is_err());
    }

    #[test]
    fn branch_slug_is_safe_and_collision_resistant() {
        let a = branch_slug("feat/a_b");
        let b = branch_slug("feat/a-b");
        assert_ne!(a, b);
        assert!(a.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'));
    }

    #[test]
    fn resolve_branch_ui_file_confines_to_dist_root() {
        let root = std::env::temp_dir().join(format!("mdt-branch-ui-test-{}", uuid::Uuid::now_v7()));
        let dist = root.join("dist");
        let assets = dist.join("assets");
        std::fs::create_dir_all(&assets).unwrap();
        std::fs::write(dist.join("index.html"), "<html>ok</html>").unwrap();
        std::fs::write(assets.join("app.js"), "console.log(1)").unwrap();
        std::fs::write(root.join("secret.txt"), "top-secret").unwrap();

        assert!(resolve_branch_ui_file(&dist, "").is_some());
        assert!(resolve_branch_ui_file(&dist, "index.html").is_some());
        assert!(resolve_branch_ui_file(&dist, "assets/app.js").is_some());
        assert!(resolve_branch_ui_file(&dist, "../secret.txt").is_none());
        assert!(resolve_branch_ui_file(&dist, "assets/../../secret.txt").is_none());
        assert!(resolve_branch_ui_file(&dist, "missing.js").is_none());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn validate_caller_origin_allows_loopback_tailscale_and_rejects_external_or_injected() {
        let existing = vec!["https://metrodeck.internal:8443".to_string()];
        assert_eq!(
            validate_caller_origin("http://localhost:5173", &existing).as_deref(),
            Some("http://localhost:5173")
        );
        assert_eq!(
            validate_caller_origin("http://127.0.0.1:8420", &existing).as_deref(),
            Some("http://127.0.0.1:8420")
        );
        assert_eq!(
            validate_caller_origin("https://homelab.tail1234.ts.net:8420", &existing).as_deref(),
            Some("https://homelab.tail1234.ts.net:8420")
        );
        assert_eq!(
            validate_caller_origin("http://100.70.189.55:8420", &existing).as_deref(),
            Some("http://100.70.189.55:8420")
        );
        assert_eq!(
            validate_caller_origin("https://metrodeck.internal:8443", &existing).as_deref(),
            Some("https://metrodeck.internal:8443")
        );
        // Reject comma injection, whitespace, external origins, non-http schemes, and paths
        assert!(validate_caller_origin("http://localhost:5173,https://evil.com", &existing).is_none());
        assert!(validate_caller_origin("https://evil.com", &existing).is_none());
        assert!(validate_caller_origin("http://192.168.1.50:8420", &existing).is_none());
        assert!(validate_caller_origin("javascript:alert(1)", &existing).is_none());
        assert!(validate_caller_origin("http://localhost:5173/extra", &existing).is_none());
        assert!(validate_caller_origin("http://localhost:5173\nhttps://evil.com", &existing).is_none());
    }
}
