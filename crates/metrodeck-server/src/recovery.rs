//! Clawtree-style durable `tmux` session recovery, transcript resumption, and idle reaping.
//!
//! Keeps an atomic on-disk manifest (`tmux-recovery.json` alongside SQLite) recording every
//! managed agent's `conversation_id`, `permission_mode` (Claude), `agent_mode` (AGY), `cwd`,
//! and `integration_id`.
//!
//! When a `tmux` session dies — whether from a WSL reboot, `tmux kill-server`, OOM, crash,
//! or our own idle reaper — the session transparently rebuilds with its full transcript and
//! mode (`claude --resume <id> [--permission-mode <mode>]` or `agy --conversation <id> [--mode <mode>]`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use metrodeck_protocol::{AgentRuntime, AgentSessionSpec, EntityStatus};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::state::AppState;

const MANIFEST_VERSION: u32 = 1;
/// Default idle timeout before an unattached, idle `ae-*` tmux session is reaped to dormant
/// state (can be overridden via `AE_TMUX_IDLE_REAP_SECS`; set to `0` to disable reaping).
const DEFAULT_IDLE_REAP_SECS: u64 = 1800;
const SUPERVISOR_TICK_SECS: u64 = 20;

/// Permission modes accepted by `claude --permission-mode` (ported from Clawtree).
pub const CLAUDE_PERMISSION_MODES: &[&str] = &[
    "acceptEdits",
    "auto",
    "bypassPermissions",
    "manual",
    "dontAsk",
    "plan",
];

/// Modes accepted by `agy --mode` (ported from Clawtree).
pub const AGY_MODES: &[&str] = &["accept-edits", "auto", "plan"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryEntry {
    pub agent_id: String,
    pub tmux_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub runtime: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// Last known Claude permission mode (read from JSONL tail).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    /// Last known AGY footer mode (`auto`, `accept-edits`, `plan`, `default`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_mode: Option<String>,
    #[serde(default)]
    pub skip_permissions: bool,
    /// Unix epoch seconds.
    #[serde(default)]
    pub created_at: u64,
    /// Last time tmux activity or a prompt was observed (Unix seconds).
    #[serde(default)]
    pub last_active_at: u64,
    /// Set when the idle reaper cleanly put this tmux session into dormant state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reaped_at: Option<u64>,
    #[serde(default)]
    pub explicitly_closed: bool,
    /// Number of automatic crash recoveries performed for this session.
    #[serde(default)]
    pub crash_count: u32,
    /// Last time automatic crash recovery rebuilt this session (Unix seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_recovered_at: Option<u64>,
    /// Reason recorded for the most recent automatic crash recovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_crash_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryManifest {
    pub version: u32,
    pub updated_at: u64,
    #[serde(default)]
    pub entries: Vec<RecoveryEntry>,
}

impl Default for RecoveryManifest {
    fn default() -> Self {
        Self {
            version: MANIFEST_VERSION,
            updated_at: now_secs(),
            entries: Vec::new(),
        }
    }
}

/// Resolved launch instructions for rebuilding or starting an agent inside tmux.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResumeLaunch {
    /// Start a brand-new conversation (with pre-assigned UUID for Claude).
    Fresh { session_id: Option<String> },
    /// Resume an exact conversation UUID backed by an on-disk transcript.
    Resume {
        id: String,
        permission_mode: Option<String>,
        agent_mode: Option<String>,
        skip_permissions: bool,
        source: &'static str,
    },
    /// Fall back to `claude --continue` (most recent conversation in cwd).
    Continue,
}

impl ResumeLaunch {
    pub fn conversation_id(&self) -> Option<&str> {
        match self {
            ResumeLaunch::Fresh { session_id } => session_id.as_deref(),
            ResumeLaunch::Resume { id, .. } => Some(id.as_str()),
            ResumeLaunch::Continue => None,
        }
    }

    pub fn is_recovered(&self) -> bool {
        matches!(self, ResumeLaunch::Resume { .. } | ResumeLaunch::Continue)
    }

    pub fn source_label(&self) -> &'static str {
        match self {
            ResumeLaunch::Fresh { .. } => "fresh",
            ResumeLaunch::Resume { source, .. } => source,
            ResumeLaunch::Continue => "continue",
        }
    }

    pub fn mode_label(&self) -> Option<&str> {
        match self {
            ResumeLaunch::Resume {
                permission_mode,
                agent_mode,
                skip_permissions,
                ..
            } => {
                if let Some(m) = permission_mode.as_deref() {
                    Some(m)
                } else if let Some(m) = agent_mode.as_deref() {
                    Some(m)
                } else if *skip_permissions {
                    Some("bypassPermissions")
                } else {
                    None
                }
            }
            _ => None,
        }
    }
}

fn manifest_mutex() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn manifest_path(state: &AppState) -> PathBuf {
    let base = state
        .config
        .db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("data"));
    base.join("tmux-recovery.json")
}

pub fn load_manifest(state: &AppState) -> RecoveryManifest {
    let path = manifest_path(state);
    load_manifest_from(&path)
}

pub fn load_manifest_from(path: &Path) -> RecoveryManifest {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return RecoveryManifest::default();
    };
    serde_json::from_str::<RecoveryManifest>(&raw).unwrap_or_default()
}

/// Minimum interval (seconds) between persisting pure `last_active_at` heartbeat bumps when
/// no other durable session metadata changed. Prevents the 20s supervisor from fsyncing on every
/// tick across dozens/hundreds of steady-state tmux sessions.
const MANIFEST_HEARTBEAT_FLUSH_SECS: u64 = 300;

static MANIFEST_DISK_WRITES: AtomicU64 = AtomicU64::new(0);

/// Total atomic manifest disk writes performed by this process (for metrics & regression tests).
pub fn manifest_disk_write_count() -> u64 {
    MANIFEST_DISK_WRITES.load(Ordering::Relaxed)
}

fn tmux_conv_env_cache() -> &'static Mutex<HashMap<String, String>> {
    static CACHE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn invalidate_tmux_conv_env_cache(sess_name: &str) {
    if let Ok(mut guard) = tmux_conv_env_cache().lock() {
        guard.remove(sess_name);
    }
}

fn permission_mode_cache() -> &'static Mutex<HashMap<PathBuf, (u64, SystemTime, Option<String>)>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (u64, SystemTime, Option<String>)>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Atomic write (temp file + fsync + rename), ported from Clawtree's `layout::save_atomic_to`.
pub fn save_manifest_atomic(path: &Path, manifest: &RecoveryManifest) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec_pretty(manifest).map_err(std::io::Error::other)?;
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&bytes)?;
        f.write_all(b"\n")?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    MANIFEST_DISK_WRITES.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

/// Mutate and atomically persist the recovery manifest only when `mutate` reports a change.
pub fn update_manifest_if_dirty<F>(state: &AppState, mutate: F) -> bool
where
    F: FnOnce(&mut RecoveryManifest) -> bool,
{
    let _guard = manifest_mutex().lock().ok();
    let path = manifest_path(state);
    let mut manifest = load_manifest_from(&path);
    if !mutate(&mut manifest) {
        return false;
    }
    manifest.updated_at = now_secs();
    if let Err(err) = save_manifest_atomic(&path, &manifest) {
        tracing::warn!(error = %err, path = %path.display(), "failed to save tmux recovery manifest");
    }
    true
}

/// Offload a conditional manifest mutation + atomic `fsync()` onto Tokio's blocking pool so
/// slow disk/journal commits never stall async HTTP/SSE/WebSocket worker threads.
pub async fn update_manifest_if_dirty_async<F>(state: &AppState, mutate: F) -> bool
where
    F: FnOnce(&mut RecoveryManifest) -> bool + Send + 'static,
{
    let state_clone = state.clone();
    tokio::task::spawn_blocking(move || update_manifest_if_dirty(&state_clone, mutate))
        .await
        .unwrap_or(false)
}

/// Mutate and atomically persist the recovery manifest.
pub fn update_manifest<F>(state: &AppState, mutate: F)
where
    F: FnOnce(&mut RecoveryManifest),
{
    let _ = update_manifest_if_dirty(state, |m| {
        mutate(m);
        true
    });
}

/// Apply a session state update to an in-memory `RecoveryManifest`.
/// Returns `true` only if durable fields changed (or the 5-minute activity heartbeat elapsed),
/// allowing batched supervisor passes to skip redundant ext4 `fsync()` calls.
#[allow(clippy::too_many_arguments)]
pub fn apply_session_state_to_manifest(
    m: &mut RecoveryManifest,
    spec: &AgentSessionSpec,
    tmux_name: &str,
    cwd: Option<&str>,
    conversation_id: Option<&str>,
    permission_mode: Option<&str>,
    agent_mode: Option<&str>,
    reaped_at: Option<u64>,
    now: u64,
) -> bool {
    let rt_str = runtime_key(&spec.runtime);
    if let Some(existing) = m.entries.iter_mut().find(|e| e.agent_id == spec.entity_id) {
        let mut changed = false;
        if existing.tmux_name != tmux_name {
            existing.tmux_name = tmux_name.to_string();
            changed = true;
        }
        if existing.project_id != spec.project_id {
            existing.project_id = spec.project_id.clone();
            changed = true;
        }
        if existing.runtime != rt_str {
            existing.runtime = rt_str;
            changed = true;
        }
        if existing.integration_id != spec.integration_id {
            existing.integration_id = spec.integration_id.clone();
            changed = true;
        }
        if let Some(c) = cwd.filter(|s| !s.trim().is_empty()) {
            if existing.cwd.as_deref() != Some(c) {
                existing.cwd = Some(c.to_string());
                changed = true;
            }
        }
        let next_cid = conversation_id
            .filter(|s| !s.trim().is_empty())
            .or_else(|| spec.conversation_id.as_deref().filter(|s| !s.trim().is_empty()));
        if let Some(cid) = next_cid {
            if existing.conversation_id.as_deref() != Some(cid) {
                existing.conversation_id = Some(cid.to_string());
                changed = true;
            }
        }
        if let Some(pm) = permission_mode {
            if existing.permission_mode.as_deref() != Some(pm) {
                existing.permission_mode = Some(pm.to_string());
                changed = true;
            }
            if pm == "bypassPermissions" && !existing.skip_permissions {
                existing.skip_permissions = true;
                changed = true;
            }
        }
        if let Some(am) = agent_mode {
            if existing.agent_mode.as_deref() != Some(am) {
                existing.agent_mode = Some(am.to_string());
                changed = true;
            }
        }
        if existing.reaped_at != reaped_at {
            existing.reaped_at = reaped_at;
            changed = true;
        }
        if existing.explicitly_closed {
            existing.explicitly_closed = false;
            changed = true;
        }
        if changed || now.saturating_sub(existing.last_active_at) >= MANIFEST_HEARTBEAT_FLUSH_SECS {
            existing.last_active_at = now;
            changed = true;
        }
        changed
    } else {
        m.entries.push(RecoveryEntry {
            agent_id: spec.entity_id.clone(),
            tmux_name: tmux_name.to_string(),
            project_id: spec.project_id.clone(),
            runtime: rt_str,
            integration_id: spec.integration_id.clone(),
            cwd: cwd.map(String::from),
            conversation_id: conversation_id
                .map(String::from)
                .or_else(|| spec.conversation_id.clone()),
            permission_mode: permission_mode.map(String::from),
            agent_mode: agent_mode.map(String::from),
            skip_permissions: permission_mode == Some("bypassPermissions"),
            created_at: now,
            last_active_at: now,
            reaped_at,
            explicitly_closed: false,
            crash_count: 0,
            last_recovered_at: None,
            last_crash_reason: None,
        });
        true
    }
}

/// Record or update a session entry in the durable recovery manifest (never erasing a known
/// `conversation_id`, `permission_mode`, or `agent_mode` with `None`).
pub fn record_session_state(
    state: &AppState,
    spec: &AgentSessionSpec,
    tmux_name: &str,
    cwd: Option<&str>,
    conversation_id: Option<&str>,
    permission_mode: Option<&str>,
    agent_mode: Option<&str>,
    reaped_at: Option<u64>,
) {
    let now = now_secs();
    let _ = update_manifest_if_dirty(state, |m| {
        apply_session_state_to_manifest(
            m,
            spec,
            tmux_name,
            cwd,
            conversation_id,
            permission_mode,
            agent_mode,
            reaped_at,
            now,
        )
    });
}

/// Remove an explicitly shut-down agent from the recovery manifest (never deletes transcripts!).
pub fn forget_session(state: &AppState, agent_id: &str) {
    reset_crash_tracker(agent_id);
    let _ = update_manifest_if_dirty(state, |m| {
        let before = m.entries.len();
        m.entries.retain(|e| {
            let keep = e.agent_id != agent_id;
            if !keep {
                invalidate_tmux_conv_env_cache(&e.tmux_name);
            }
            keep
        });
        m.entries.len() != before
    });
}

fn runtime_key(rt: &AgentRuntime) -> String {
    match rt {
        AgentRuntime::Claude => "claude".into(),
        AgentRuntime::Agy => "agy".into(),
        AgentRuntime::Codex => "codex".into(),
        AgentRuntime::Custom(s) => format!("custom:{s}"),
    }
}

// -----------------------------------------------------------------------------
// Claude & AGY Transcript / Mode Inspection (ported from Clawtree)
// -----------------------------------------------------------------------------

/// Claude Code's mangled project-folder name for a `cwd` (non-alphanumerics -> `-`).
pub fn mangle_claude_project_dir(path: &Path) -> String {
    path.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Locate `<id>.jsonl` inside `claude_dir/projects/`, preferring the `cwd`'s mangled folder.
pub fn claude_transcript_path(
    claude_dir: &Path,
    cwd: Option<&Path>,
    conv_id: &str,
) -> Option<PathBuf> {
    let conv_id = crate::net_security::validate_conversation_id(conv_id).ok()?;
    let projects = claude_dir.join("projects");
    let file = format!("{conv_id}.jsonl");
    if let Some(dir) = cwd {
        let direct = projects.join(mangle_claude_project_dir(dir)).join(&file);
        if direct.is_file() {
            return Some(direct);
        }
    }
    std::fs::read_dir(&projects).ok()?.flatten().find_map(|d| {
        let p = d.path().join(&file);
        p.is_file().then_some(p)
    })
}

/// Read the last `"permissionMode":"..."` stamped in a Claude JSONL transcript
/// (reads tail 512 KiB first; ported directly from Clawtree `layout::last_permission_mode`).
pub fn read_claude_last_permission_mode(transcript: &Path) -> Option<String> {
    const KEY: &str = "\"permissionMode\":\"";
    const TAIL: u64 = 512 * 1024;
    const MAX_FULL: u64 = 64 * 1024 * 1024;

    let find_last = |text: &str| -> Option<String> {
        let mut rest = text;
        let mut last = None;
        while let Some(i) = rest.find(KEY) {
            rest = &rest[i + KEY.len()..];
            if let Some(end) = rest.find('"') {
                last = Some(rest[..end].to_string());
            }
        }
        last.filter(|m| CLAUDE_PERMISSION_MODES.contains(&m.as_str()))
    };

    let meta = std::fs::metadata(transcript).ok()?;
    let len = meta.len();
    let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    if let Ok(guard) = permission_mode_cache().lock() {
        if let Some((cached_len, cached_mtime, cached_mode)) = guard.get(transcript) {
            if *cached_len == len && *cached_mtime == mtime {
                return cached_mode.clone();
            }
        }
    }

    let mut f = std::fs::File::open(transcript).ok()?;
    let result = if len > TAIL {
        f.seek(SeekFrom::Start(len - TAIL)).ok()?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).ok()?;
        if let Some(m) = find_last(&String::from_utf8_lossy(&buf)) {
            Some(m)
        } else if len > MAX_FULL {
            None
        } else {
            f.seek(SeekFrom::Start(0)).ok()?;
            let mut full_buf = Vec::new();
            f.read_to_end(&mut full_buf).ok()?;
            find_last(&String::from_utf8_lossy(&full_buf))
        }
    } else {
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).ok()?;
        find_last(&String::from_utf8_lossy(&buf))
    };

    if let Ok(mut guard) = permission_mode_cache().lock() {
        if guard.len() >= 512 && !guard.contains_key(transcript) {
            guard.clear();
        }
        guard.insert(transcript.to_path_buf(), (len, mtime, result.clone()));
    }
    result
}

/// Top-level `*.jsonl` transcript candidates in `cwd`'s Claude project folder modified after
/// `newer_than` (Unix seconds), newest first, skipping `claimed` IDs.
pub fn claude_transcript_candidates(
    claude_dir: &Path,
    cwd: Option<&Path>,
    newer_than: u64,
    claimed: &HashSet<String>,
) -> Vec<String> {
    let projects = claude_dir.join("projects");
    let mut search_dirs = Vec::new();
    if let Some(dir) = cwd {
        let direct = projects.join(mangle_claude_project_dir(dir));
        if direct.is_dir() {
            search_dirs.push(direct);
        }
    }
    if search_dirs.is_empty() {
        if let Ok(rd) = std::fs::read_dir(&projects) {
            for e in rd.flatten() {
                if e.path().is_dir() {
                    search_dirs.push(e.path());
                }
            }
        }
    }

    let mut found: Vec<(u64, String)> = Vec::new();
    for dir in search_dirs {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if claimed.contains(id) {
                continue;
            }
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            if mtime >= newer_than {
                found.push((mtime, id.to_string()));
            }
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    found.into_iter().map(|(_, id)| id).collect()
}

fn any_claude_transcript_in_cwd(claude_dir: &Path, cwd: Option<&Path>) -> bool {
    let Some(dir) = cwd else {
        return false;
    };
    let proj_dir = claude_dir
        .join("projects")
        .join(mangle_claude_project_dir(dir));
    std::fs::read_dir(proj_dir)
        .map(|rd| {
            rd.flatten()
                .any(|e| e.path().extension().and_then(|s| s.to_str()) == Some("jsonl"))
        })
        .unwrap_or(false)
}

/// Check if an AGY conversation exists inside an isolated `HOME`.
pub fn agy_conversation_exists(home: &Path, conv_id: &str) -> bool {
    let Ok(conv_id) = crate::net_security::validate_conversation_id(conv_id) else {
        return false;
    };
    let base = home.join(".gemini").join("antigravity-cli");
    base.join("conversations")
        .join(format!("{conv_id}.db"))
        .is_file()
        || base
            .join("brain")
            .join(conv_id)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl")
            .is_file()
}

/// Parse AGY's footer mode (`auto`, `accept-edits`, `plan`, or `default`) from captured pane text.
/// Ported directly from Clawtree `agy::footer_mode`.
pub fn detect_agy_footer_mode(content: &str) -> Option<String> {
    let last_line = content
        .lines()
        .map(str::trim_end)
        .rev()
        .find(|l| !l.trim().is_empty())?;
    let trimmed = last_line.trim();
    let right = match trimmed.rfind("  ") {
        Some(i) => trimmed[i..].trim(),
        None => trimmed,
    };
    if !right.contains(" · ") {
        return None;
    }
    let first = right.split(" · ").next()?.trim();
    Some(
        if AGY_MODES.contains(&first) {
            first
        } else {
            "default"
        }
        .to_string(),
    )
}

/// Inspect `/proc/<pid>/fd` for a running `agy` process (or its descendants) inside `sess_name`
/// to discover its exact open conversation UUID (`presence/<id>.lock` or `conversations/<id>.db`).
/// Ported directly from Clawtree `agy::conversation_id_for_pid`.
pub async fn discover_agy_conversation_id_from_tmux(
    sess_name: &str,
    isolated_home: &Path,
    current: Option<&str>,
) -> Option<String> {
    let mut root_pids: Vec<u32> = Vec::new();
    if crate::pty_backend::is_pty_enabled_or_running() {
        if let Some(info) = crate::pty_backend::PtyPool::global()
            .session_info(sess_name)
            .await
        {
            if let Some(pid) = info.pid.filter(|p| *p > 0) {
                root_pids.push(pid);
            }
        }
    }
    if root_pids.is_empty() {
        let out = crate::tmux::tmux_command()
            .args(["list-panes", "-t", &format!("={sess_name}"), "-F", "#{pane_pid}"])
            .output()
            .await
            .ok()?;
        if !out.status.success() {
            return None;
        }
        root_pids = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| l.trim().parse::<u32>().ok())
            .collect();
    }
    if root_pids.is_empty() {
        return None;
    }

    let mut all_pids = Vec::new();
    let mut visited = HashSet::new();
    for pid in root_pids {
        collect_descendant_pids(pid, 4, &mut visited, &mut all_pids);
    }

    let base = isolated_home.join(".gemini").join("antigravity-cli");
    let base = std::fs::canonicalize(&base).unwrap_or(base);
    let presence = base.join("presence");
    let conversations = base.join("conversations");

    let mut open: Vec<(u32, String)> = Vec::new();
    for pid in all_pids {
        let Ok(rd) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
            continue;
        };
        for fd in rd.flatten() {
            let Ok(fd_num) = fd.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            let Ok(target) = std::fs::read_link(fd.path()) else {
                continue;
            };
            let Some(parent) = target.parent() else {
                continue;
            };
            let Some(name) = target.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                continue;
            };
            let id = if parent == presence {
                name.strip_suffix(".lock")
            } else if parent == conversations {
                name.strip_suffix(".db")
            } else {
                None
            };
            if let Some(cid) = id
                .and_then(|s| crate::net_security::validate_conversation_id(s).ok())
            {
                open.push((fd_num, cid.to_string()));
            }
        }
    }

    if let Some(cur) = current {
        if open.iter().any(|(_, id)| id == cur) {
            return Some(cur.to_string());
        }
    }
    open.sort_by_key(|(fd, _)| *fd);
    open.into_iter().next().map(|(_, id)| id)
}

pub(crate) fn collect_descendant_pids(
    pid: u32,
    depth: usize,
    visited: &mut HashSet<u32>,
    out: &mut Vec<u32>,
) {
    if !visited.insert(pid) {
        return;
    }
    out.push(pid);
    if depth == 0 {
        return;
    }
    if let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) {
        for task in tasks.flatten() {
            let children_path = task.path().join("children");
            if let Ok(text) = std::fs::read_to_string(children_path) {
                for tok in text.split_whitespace() {
                    if let Ok(child) = tok.parse::<u32>() {
                        collect_descendant_pids(child, depth - 1, visited, out);
                    }
                }
            }
        }
    }
}

// -----------------------------------------------------------------------------
// Cross-Profile Transcript Migration (keeps history alive across account switches)
// -----------------------------------------------------------------------------

fn copy_dir_recursive_if_missing(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let dst_path = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive_if_missing(&entry.path(), &dst_path)?;
        } else if ty.is_file() && !dst_path.exists() {
            let _ = std::fs::copy(entry.path(), dst_path);
        }
    }
    Ok(())
}

/// If a Claude conversation `<conv_id>.jsonl` lives in another isolated profile (e.g. after the
/// user switched Claude accounts), copy it into `target_claude_dir` so `claude --resume <id>`
/// rebuilds with the full conversation history.
fn ensure_claude_transcript_in_profile(
    state: &AppState,
    target_claude_dir: &Path,
    cwd: Option<&Path>,
    conv_id: &str,
) -> Option<PathBuf> {
    let conv_id = crate::net_security::validate_conversation_id(conv_id).ok()?;
    if let Some(existing) = claude_transcript_path(target_claude_dir, cwd, conv_id) {
        return Some(existing);
    }
    let creds_root = state.integrations.credentials_dir();
    let entries = std::fs::read_dir(creds_root).ok()?;
    let target_file = format!("{conv_id}.jsonl");
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        let other_claude = p.join("claude");
        if other_claude == target_claude_dir {
            continue;
        }
        if let Some(src) = claude_transcript_path(&other_claude, cwd, conv_id) {
            let proj_folder = cwd
                .map(mangle_claude_project_dir)
                .or_else(|| {
                    src.parent()
                        .and_then(|d| d.file_name())
                        .map(|n| n.to_string_lossy().into_owned())
                })
                .unwrap_or_else(|| "default".into());
            let dst_dir = target_claude_dir.join("projects").join(proj_folder);
            let _ = std::fs::create_dir_all(&dst_dir);
            let dst = dst_dir.join(&target_file);
            if std::fs::copy(&src, &dst).is_ok() {
                tracing::info!(
                    conv_id = %conv_id,
                    src = %src.display(),
                    dst = %dst.display(),
                    "migrated Claude transcript into target isolated profile for tmux recovery"
                );
                return Some(dst);
            }
        }
    }
    None
}

/// If an AGY conversation lives in another isolated profile (after switching Gemini accounts),
/// copy its SQLite conversation DB, brain transcript dir, and annotation into `target_home`.
fn ensure_agy_conversation_in_profile(
    state: &AppState,
    target_home: &Path,
    conv_id: &str,
) -> bool {
    let Ok(conv_id) = crate::net_security::validate_conversation_id(conv_id) else {
        return false;
    };
    if agy_conversation_exists(target_home, conv_id) {
        return true;
    }
    let creds_root = state.integrations.credentials_dir();
    let Ok(entries) = std::fs::read_dir(creds_root) else {
        return false;
    };
    let dst_base = target_home.join(".gemini").join("antigravity-cli");
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        let other_home = p.join("home");
        if other_home == target_home || !agy_conversation_exists(&other_home, conv_id) {
            continue;
        }
        let src_base = other_home.join(".gemini").join("antigravity-cli");
        let src_db = src_base.join("conversations").join(format!("{conv_id}.db"));
        if src_db.is_file() {
            let dst_conv_dir = dst_base.join("conversations");
            let _ = std::fs::create_dir_all(&dst_conv_dir);
            let _ = std::fs::copy(&src_db, dst_conv_dir.join(format!("{conv_id}.db")));
            for suffix in ["-wal", "-shm"] {
                let aux = src_base
                    .join("conversations")
                    .join(format!("{conv_id}.db{suffix}"));
                if aux.is_file() {
                    let _ = std::fs::copy(&aux, dst_conv_dir.join(format!("{conv_id}.db{suffix}")));
                }
            }
        }
        let src_brain = src_base.join("brain").join(conv_id);
        if src_brain.is_dir() {
            let _ = copy_dir_recursive_if_missing(&src_brain, &dst_base.join("brain").join(conv_id));
        }
        let src_ann = src_base
            .join("annotations")
            .join(format!("{conv_id}.pbtxt"));
        if src_ann.is_file() {
            let dst_ann_dir = dst_base.join("annotations");
            let _ = std::fs::create_dir_all(&dst_ann_dir);
            let _ = std::fs::copy(&src_ann, dst_ann_dir.join(format!("{conv_id}.pbtxt")));
        }
        if agy_conversation_exists(target_home, conv_id) {
            tracing::info!(
                conv_id = %conv_id,
                "migrated AGY conversation into target isolated profile for tmux recovery"
            );
            return true;
        }
    }
    false
}

// -----------------------------------------------------------------------------
// Resume Plan Resolver
// -----------------------------------------------------------------------------

/// Resolve how to launch or rebuild an agent inside tmux so dead/reaped tmux sessions always
/// recover their exact conversation transcript and permission/agent mode.
pub fn resolve_resume_plan(
    state: &AppState,
    spec: &AgentSessionSpec,
    env_map: &BTreeMap<String, String>,
    cwd: Option<&str>,
) -> ResumeLaunch {
    let manifest = load_manifest(state);
    let saved_entry = manifest
        .entries
        .iter()
        .find(|e| e.agent_id == spec.entity_id)
        .cloned();

    // Collect conversation IDs claimed by OTHER agents so two sessions never collide on one transcript.
    let mut claimed: HashSet<String> = state
        .store
        .list_agent_sessions()
        .unwrap_or_default()
        .into_iter()
        .filter(|other| other.entity_id != spec.entity_id)
        .filter_map(|other| other.conversation_id)
        .collect();
    for e in &manifest.entries {
        if e.agent_id != spec.entity_id && !e.explicitly_closed {
            if let Some(cid) = &e.conversation_id {
                claimed.insert(cid.clone());
            }
        }
    }

    let recorded_id = spec
        .conversation_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(String::from)
        .or_else(|| {
            saved_entry
                .as_ref()
                .and_then(|e| e.conversation_id.clone())
                .filter(|s| !s.trim().is_empty())
        });

    let cwd_path = cwd.map(Path::new);
    let created_cutoff = state
        .store
        .get_entity(&spec.entity_id)
        .ok()
        .map(|e| e.created_at.timestamp().saturating_sub(2).max(0) as u64)
        .or_else(|| saved_entry.as_ref().map(|e| e.created_at))
        .unwrap_or(0);

    match &spec.runtime {
        AgentRuntime::Claude => {
            let Some(claude_dir_str) = env_map.get("CLAUDE_CONFIG_DIR") else {
                return ResumeLaunch::Fresh {
                    session_id: Some(uuid::Uuid::new_v4().to_string()),
                };
            };
            let claude_dir = Path::new(claude_dir_str);
            let saved_skip = saved_entry
                .as_ref()
                .map(|e| e.skip_permissions)
                .unwrap_or(false);
            let saved_pm = saved_entry.as_ref().and_then(|e| e.permission_mode.clone());

            // 1. Exact recorded conversation ID (with cross-profile migration if account switched)
            if let Some(cid) = recorded_id {
                if let Some(path) =
                    ensure_claude_transcript_in_profile(state, claude_dir, cwd_path, &cid)
                {
                    let pm = read_claude_last_permission_mode(&path).or(saved_pm);
                    let skip = saved_skip || pm.as_deref() == Some("bypassPermissions");
                    return ResumeLaunch::Resume {
                        id: cid,
                        permission_mode: pm.filter(|m| m != "bypassPermissions"),
                        agent_mode: None,
                        skip_permissions: skip,
                        source: "session_id",
                    };
                }
                // Assigned at spawn but never wrote a transcript yet: reuse that exact UUID freshly!
                return ResumeLaunch::Fresh {
                    session_id: Some(cid),
                };
            }

            // 2. Guess from unclaimed *.jsonl transcripts created/modified after session start
            let candidates =
                claude_transcript_candidates(claude_dir, cwd_path, created_cutoff, &claimed);
            if let Some(cid) = candidates.into_iter().next() {
                let pm = claude_transcript_path(claude_dir, cwd_path, &cid)
                    .and_then(|p| read_claude_last_permission_mode(&p))
                    .or(saved_pm);
                let skip = saved_skip || pm.as_deref() == Some("bypassPermissions");
                return ResumeLaunch::Resume {
                    id: cid,
                    permission_mode: pm.filter(|m| m != "bypassPermissions"),
                    agent_mode: None,
                    skip_permissions: skip,
                    source: "guessed_transcript",
                };
            }

            // 3. Fallback to `--continue` if any transcript exists in cwd and this was previously live,
            //    NEVER when more than 1 Claude session shares the same working directory (avoid stealing
            //    another session's JSONL).
            let shared_cwd_claude_count = {
                let all_sessions = state.store.list_agent_sessions().unwrap_or_default();
                if let Some(target_cwd) = cwd {
                    let mut count = 0usize;
                    for other in &all_sessions {
                        if other.runtime != AgentRuntime::Claude {
                            continue;
                        }
                        if other.entity_id == spec.entity_id {
                            count += 1;
                            continue;
                        }
                        let other_cwd = other
                            .project_id
                            .as_deref()
                            .and_then(|pid| state.store.get_project(pid).ok())
                            .and_then(|p| p.workspace_seed)
                            .or_else(|| {
                                manifest
                                    .entries
                                    .iter()
                                    .find(|e| e.agent_id == other.entity_id && !e.explicitly_closed)
                                    .and_then(|e| e.cwd.clone())
                            });
                        if other_cwd.as_deref() == Some(target_cwd) {
                            count += 1;
                        }
                    }
                    for e in &manifest.entries {
                        if e.agent_id != spec.entity_id
                            && !e.explicitly_closed
                            && e.runtime == "claude"
                            && e.cwd.as_deref() == Some(target_cwd)
                            && !all_sessions.iter().any(|s| s.entity_id == e.agent_id)
                        {
                            count += 1;
                        }
                    }
                    count
                } else {
                    all_sessions
                        .iter()
                        .filter(|s| {
                            s.runtime == AgentRuntime::Claude && s.project_id == spec.project_id
                        })
                        .count()
                }
            };
            if saved_entry.is_some()
                && shared_cwd_claude_count <= 1
                && any_claude_transcript_in_cwd(claude_dir, cwd_path)
            {
                return ResumeLaunch::Continue;
            }

            // 4. Fresh session with pre-assigned UUID (Clawtree pattern so it is always trackable!)
            ResumeLaunch::Fresh {
                session_id: Some(uuid::Uuid::new_v4().to_string()),
            }
        }
        AgentRuntime::Agy => {
            let Some(home_str) = env_map.get("HOME") else {
                return ResumeLaunch::Fresh { session_id: None };
            };
            let home = Path::new(home_str);
            let saved_mode = saved_entry.as_ref().and_then(|e| e.agent_mode.clone());

            // 1. Exact recorded conversation ID (with cross-profile migration if account switched)
            if let Some(cid) = recorded_id {
                if ensure_agy_conversation_in_profile(state, home, &cid) {
                    return ResumeLaunch::Resume {
                        id: cid,
                        permission_mode: None,
                        agent_mode: saved_mode,
                        skip_permissions: false,
                        source: "session_id",
                    };
                }
            }

            // 2. Discover unclaimed AGY transcript in isolated profile
            if let Some(cid) =
                crate::transcript::discover_conversation_id_for_agent(state, spec, env_map)
            {
                if agy_conversation_exists(home, &cid) {
                    return ResumeLaunch::Resume {
                        id: cid,
                        permission_mode: None,
                        agent_mode: saved_mode,
                        skip_permissions: false,
                        source: "guessed_transcript",
                    };
                }
            }

            ResumeLaunch::Fresh { session_id: None }
        }
        _ => ResumeLaunch::Fresh { session_id: None },
    }
}

// -----------------------------------------------------------------------------
// Crash Detection, Exponential Backoff & Circuit Breaker (Pure, TDD-tested)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LivePaneSnapshot {
    pub attached: u32,
    pub activity_secs: u64,
    pub pane_dead: bool,
    pub pane_pid: u32,
    pub current_command: String,
    pub is_unauth_shell: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneHealth {
    /// Tmux session and expected agent CLI process are healthy.
    Healthy,
    /// Tmux session does not exist (OOM, `tmux kill-server`, reboot, or CLI exit without `remain-on-exit`).
    SessionMissing,
    /// Tmux pane exists, but `pane_dead == 1` (`Pane is dead`).
    PaneDead,
    /// Tmux pane exists for an AI runtime (`claude`/`agy`/`codex`), but the CLI crashed/exited
    /// back to a bare interactive shell (`bash`/`sh`/`zsh`/`fish`) with no live agent child process.
    AgentProcessExitedToShell,
}

impl PaneHealth {
    pub fn as_str(&self) -> &'static str {
        match self {
            PaneHealth::Healthy => "healthy",
            PaneHealth::SessionMissing => "session_missing",
            PaneHealth::PaneDead => "pane_dead",
            PaneHealth::AgentProcessExitedToShell => "agent_exited_to_shell",
        }
    }

    pub fn is_crashed(&self) -> bool {
        !matches!(self, PaneHealth::Healthy)
    }
}

pub fn is_bare_shell_command(cmd: &str) -> bool {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return false;
    }
    let bin = trimmed
        .rsplit('/')
        .next()
        .unwrap_or(trimmed)
        .trim_start_matches('-')
        .to_ascii_lowercase();
    matches!(
        bin.as_str(),
        "bash" | "sh" | "zsh" | "dash" | "fish" | "ash" | "ksh" | "pwsh" | "powershell" | "powershell.exe" | "cmd.exe"
    )
}

/// Pure classifier determining whether a managed agent's tmux pane is healthy, missing, dead,
/// or fell back to a bare shell after its internal agent CLI crashed.
pub fn classify_pane_health(
    runtime: &AgentRuntime,
    live: Option<&LivePaneSnapshot>,
    has_agent_descendant: bool,
) -> PaneHealth {
    let Some(pane) = live else {
        return PaneHealth::SessionMissing;
    };
    if pane.pane_dead {
        return PaneHealth::PaneDead;
    }
    if pane.is_unauth_shell {
        return PaneHealth::Healthy;
    }
    if matches!(
        runtime,
        AgentRuntime::Claude | AgentRuntime::Agy | AgentRuntime::Codex
    ) && is_bare_shell_command(&pane.current_command)
        && !has_agent_descendant
    {
        return PaneHealth::AgentProcessExitedToShell;
    }
    PaneHealth::Healthy
}

/// Inspect `/proc/<pid>/cmdline` descendants of `pane_pid` to confirm whether an expected AI CLI
/// (`claude`, `agy`, `codex`) is still running underneath a wrapper shell.
pub fn has_live_agent_descendant(pane_pid: u32, runtime: &AgentRuntime) -> bool {
    if pane_pid == 0 {
        return false;
    }
    let mut pids = Vec::new();
    let mut visited = HashSet::new();
    collect_descendant_pids(pane_pid, 6, &mut visited, &mut pids);
    for pid in pids {
        if pid == pane_pid {
            continue;
        }
        let Ok(raw) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
            continue;
        };
        let cmdline = raw
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).to_ascii_lowercase())
            .collect::<Vec<_>>()
            .join(" ");
        if cmdline.is_empty() {
            continue;
        }
        let matched = match runtime {
            AgentRuntime::Claude => {
                cmdline.contains("claude")
                    || cmdline.contains("@anthropic-ai/claude-code")
            }
            AgentRuntime::Agy => {
                cmdline.contains("antigravity")
                    || cmdline.split_whitespace().any(|tok| {
                        tok == "agy" || tok.ends_with("/agy") || tok.ends_with("\\agy.exe")
                    })
            }
            AgentRuntime::Codex => {
                cmdline.contains("codex") || cmdline.contains("@openai/codex")
            }
            AgentRuntime::Custom(_) => true,
        };
        if matched {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, Copy)]
pub struct CrashRecoveryPolicy {
    /// Sliding window in seconds for counting consecutive crash-recovery attempts.
    pub window_secs: u64,
    /// Maximum automatic recoveries allowed inside `window_secs` before tripping the circuit breaker.
    pub max_attempts_in_window: u32,
    /// Continuous healthy duration (seconds) after which crash history resets to zero.
    pub healthy_reset_secs: u64,
}

impl Default for CrashRecoveryPolicy {
    fn default() -> Self {
        Self {
            window_secs: 300,
            max_attempts_in_window: 5,
            healthy_reset_secs: 120,
        }
    }
}

impl CrashRecoveryPolicy {
    pub fn backoff_secs_for_attempt(&self, attempt: u32) -> u64 {
        match attempt {
            0 | 1 => 0,
            2 => 10,
            3 => 30,
            4 => 60,
            _ => 120,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct AgentCrashState {
    pub attempt_timestamps: Vec<u64>,
    pub last_attempt_at: Option<u64>,
    pub healthy_since: Option<u64>,
    pub circuit_open: bool,
    pub circuit_event_emitted: bool,
}

#[derive(Debug, Clone, Default)]
pub struct CrashTracker {
    entries: HashMap<String, AgentCrashState>,
}

impl CrashTracker {
    pub fn reset(&mut self, agent_id: &str) {
        self.entries.remove(agent_id);
    }

    pub fn is_circuit_open(&self, agent_id: &str) -> bool {
        self.entries
            .get(agent_id)
            .map(|e| e.circuit_open)
            .unwrap_or(false)
    }

    pub fn record_healthy(
        &mut self,
        agent_id: &str,
        now: u64,
        policy: &CrashRecoveryPolicy,
    ) -> bool {
        let Some(entry) = self.entries.get_mut(agent_id) else {
            return false;
        };
        let since = *entry.healthy_since.get_or_insert(now);
        if now.saturating_sub(since) >= policy.healthy_reset_secs {
            self.entries.remove(agent_id);
            return true;
        }
        false
    }

    pub fn record_attempt(&mut self, agent_id: &str, now: u64, policy: &CrashRecoveryPolicy) -> u32 {
        let entry = self.entries.entry(agent_id.to_string()).or_default();
        entry.healthy_since = None;
        entry
            .attempt_timestamps
            .retain(|&ts| now.saturating_sub(ts) <= policy.window_secs);
        entry.attempt_timestamps.push(now);
        entry.last_attempt_at = Some(now);
        entry.attempt_timestamps.len() as u32
    }

    pub fn mark_circuit_open(&mut self, agent_id: &str) -> bool {
        let entry = self.entries.entry(agent_id.to_string()).or_default();
        entry.circuit_open = true;
        let first_time = !entry.circuit_event_emitted;
        entry.circuit_event_emitted = true;
        first_time
    }

    pub fn evaluate_crash(
        &mut self,
        agent_id: &str,
        health: PaneHealth,
        now: u64,
        policy: &CrashRecoveryPolicy,
    ) -> RecoveryDecision {
        if !health.is_crashed() {
            return RecoveryDecision::Healthy;
        }
        let entry = self.entries.entry(agent_id.to_string()).or_default();
        entry.healthy_since = None;
        entry
            .attempt_timestamps
            .retain(|&ts| now.saturating_sub(ts) <= policy.window_secs);

        let recent_attempts = entry.attempt_timestamps.len() as u32;
        if recent_attempts >= policy.max_attempts_in_window {
            entry.circuit_open = true;
            return RecoveryDecision::CircuitOpen {
                attempts: recent_attempts,
                window_secs: policy.window_secs,
            };
        }

        let next_attempt = recent_attempts + 1;
        let required_backoff = policy.backoff_secs_for_attempt(next_attempt);
        if let Some(last_at) = entry.last_attempt_at {
            let elapsed = now.saturating_sub(last_at);
            if elapsed < required_backoff {
                return RecoveryDecision::BackoffWait {
                    retry_after_secs: required_backoff - elapsed,
                    attempt: next_attempt,
                };
            }
        }

        RecoveryDecision::RecoverNow {
            reason: health.as_str(),
            attempt: next_attempt,
            kill_existing_pane: matches!(
                health,
                PaneHealth::PaneDead | PaneHealth::AgentProcessExitedToShell
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryDecision {
    Healthy,
    Skip(&'static str),
    BackoffWait {
        retry_after_secs: u64,
        attempt: u32,
    },
    RecoverNow {
        reason: &'static str,
        attempt: u32,
        kill_existing_pane: bool,
    },
    CircuitOpen {
        attempts: u32,
        window_secs: u64,
    },
}

/// Pure end-to-end decision function for whether a session should be automatically recovered.
pub fn evaluate_recovery_action(
    spec: &AgentSessionSpec,
    manifest_entry: Option<&RecoveryEntry>,
    health: PaneHealth,
    integration_authenticated: bool,
    auto_recover_enabled: bool,
    tracker: &mut CrashTracker,
    now: u64,
    policy: &CrashRecoveryPolicy,
) -> RecoveryDecision {
    if !health.is_crashed() {
        return RecoveryDecision::Healthy;
    }
    if !auto_recover_enabled {
        return RecoveryDecision::Skip("auto_recover_disabled");
    }
    if spec.status == EntityStatus::Stopped {
        return RecoveryDecision::Skip("stopped");
    }
    if manifest_entry.map(|e| e.explicitly_closed).unwrap_or(false) {
        return RecoveryDecision::Skip("explicitly_closed");
    }
    if health == PaneHealth::SessionMissing
        && manifest_entry.and_then(|e| e.reaped_at).is_some()
    {
        return RecoveryDecision::Skip("intentionally_dormant");
    }
    // Never auto-boot a freshly registered session that has never had a tmux launch or conversation yet.
    if health == PaneHealth::SessionMissing
        && manifest_entry.is_none()
        && spec.conversation_id.as_deref().map(str::trim).unwrap_or("").is_empty()
        && spec.status == EntityStatus::Idle
    {
        return RecoveryDecision::Skip("never_started");
    }
    if !integration_authenticated {
        return RecoveryDecision::Skip("unauthenticated");
    }
    tracker.evaluate_crash(&spec.entity_id, health, now, policy)
}

fn global_crash_tracker() -> &'static Mutex<CrashTracker> {
    static TRACKER: OnceLock<Mutex<CrashTracker>> = OnceLock::new();
    TRACKER.get_or_init(|| Mutex::new(CrashTracker::default()))
}

pub fn reset_crash_tracker(agent_id: &str) {
    if let Ok(mut t) = global_crash_tracker().lock() {
        t.reset(agent_id);
    }
}

fn auto_recover_enabled() -> bool {
    match std::env::var("AE_TMUX_AUTO_RECOVER") {
        Ok(v) => {
            let low = v.trim().to_ascii_lowercase();
            !(low == "0" || low == "false" || low == "off" || low == "no")
        }
        Err(_) => true,
    }
}

// -----------------------------------------------------------------------------
// Background Supervisor: Live Metadata Harvester + Auto-Recovery + Idle Reaper
// -----------------------------------------------------------------------------

/// Extract the effective binary basename from a `metrodeck-pty` argv (skipping `env -u VAR`).
fn pty_argv_effective_command(argv: &[String]) -> String {
    let mut i = 0;
    while i < argv.len() {
        let tok = argv[i].as_str();
        let base = std::path::Path::new(tok)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(tok);
        if i == 0 && base == "env" {
            i += 1;
            continue;
        }
        if tok == "-u" || tok == "--unset" {
            i += 2;
            continue;
        }
        if tok.starts_with('-') || tok.contains('=') {
            i += 1;
            continue;
        }
        return base.to_string();
    }
    argv.first()
        .and_then(|s| std::path::Path::new(s).file_name().and_then(|n| n.to_str()))
        .unwrap_or("")
        .to_string()
}

pub async fn list_live_tmux_sessions() -> HashMap<String, LivePaneSnapshot> {
    let mut map = HashMap::new();
    if let Ok(out) = crate::tmux::tmux_command()
        .args([
            "list-panes",
            "-a",
            "-F",
            "#{session_name}\t#{session_attached}\t#{session_activity}\t#{pane_dead}\t#{pane_pid}\t#{pane_current_command}",
        ])
        .output()
        .await
    {
        if out.status.success() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let mut parts = line.split('\t');
                let Some(name) = parts.next().map(str::trim).filter(|s| !s.is_empty()) else {
                    continue;
                };
                // Keep the primary (first) pane per session so extra background panes never mask it.
                if map.contains_key(name) {
                    continue;
                }
                let attached = parts
                    .next()
                    .and_then(|s| s.trim().parse::<u32>().ok())
                    .unwrap_or(0);
                let activity_secs = parts
                    .next()
                    .and_then(|s| s.trim().parse::<u64>().ok())
                    .unwrap_or(0);
                let pane_dead = parts.next().map(str::trim) == Some("1");
                let pane_pid = parts
                    .next()
                    .and_then(|s| s.trim().parse::<u32>().ok())
                    .unwrap_or(0);
                let current_command = parts.next().map(str::trim).unwrap_or("").to_string();
                map.insert(
                    name.to_string(),
                    LivePaneSnapshot {
                        attached,
                        activity_secs,
                        pane_dead,
                        pane_pid,
                        current_command,
                        is_unauth_shell: false,
                    },
                );
            }
        }
    }

    // Merge live sessions hosted in `metrodeck-pty` (taking precedence over any legacy tmux
    // session of the same name during cutover).
    if crate::pty_backend::is_pty_enabled_or_running() {
        if let Ok(pty_sessions) = crate::pty_backend::PtyPool::global().list_sessions().await {
            for s in pty_sessions {
                let activity_secs = s
                    .last_output_at
                    .as_deref()
                    .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
                    .map(|dt| dt.timestamp().max(0) as u64)
                    .unwrap_or_else(now_secs);
                map.insert(
                    s.id.clone(),
                    LivePaneSnapshot {
                        attached: s.attached_clients as u32,
                        activity_secs,
                        pane_dead: !s.alive,
                        pane_pid: s.pid.unwrap_or(0),
                        current_command: pty_argv_effective_command(&s.argv),
                        is_unauth_shell: false,
                    },
                );
            }
        }
    }

    map
}

async fn tmux_session_is_unauth_shell(sess_name: &str) -> bool {
    crate::tmux::tmux_command()
        .args(["show-environment", "-t", &format!("={sess_name}"), "AE_TMUX_UNAUTH"])
        .output()
        .await
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains("=1"))
        .unwrap_or(false)
}

fn idle_reap_timeout_secs() -> u64 {
    std::env::var("AE_TMUX_IDLE_REAP_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_IDLE_REAP_SECS)
}

/// Pending mutation to apply to `tmux-recovery.json` in a single batched write at the end of a
/// supervisor pass (avoiding O(N) ext4 `fsync()` storms when dozens of tmux sessions are active).
enum SupervisorManifestPatch {
    Harvest {
        spec: AgentSessionSpec,
        tmux_name: String,
        cwd: Option<String>,
        conversation_id: Option<String>,
        permission_mode: Option<String>,
        agent_mode: Option<String>,
        now: u64,
    },
    Recovered {
        agent_id: String,
        now: u64,
        reason: String,
    },
    Reaped {
        agent_id: String,
        now: u64,
    },
}

/// Harvest live conversation IDs & modes from a running tmux session without touching disk yet.
/// Returns a `SupervisorManifestPatch` that callers can either persist immediately or batch across
/// a full supervisor sweep.
async fn harvest_live_session_patch(
    state: &AppState,
    spec: &AgentSessionSpec,
    sess_name: &str,
) -> Option<SupervisorManifestPatch> {
    let Ok((_, env_map)) = state
        .integrations
        .resolve_local_exec_env(&spec.runtime, spec.integration_id.as_deref())
    else {
        return None;
    };

    let cwd = spec
        .project_id
        .as_deref()
        .and_then(|pid| state.store.get_project(pid).ok())
        .and_then(|p| p.workspace_seed)
        .filter(|p| Path::new(p).is_dir());

    let mut conv_id = spec.conversation_id.clone();
    let mut permission_mode: Option<String> = None;
    let mut agent_mode: Option<String> = None;

    match &spec.runtime {
        AgentRuntime::Agy => {
            if let Some(home) = env_map.get("HOME") {
                if let Some(live_cid) = discover_agy_conversation_id_from_tmux(
                    sess_name,
                    Path::new(home),
                    conv_id.as_deref(),
                )
                .await
                {
                    conv_id = Some(live_cid);
                }
            }
            if let Ok(pane) = crate::tmux::capture_pane_plain(sess_name).await {
                agent_mode = detect_agy_footer_mode(&pane);
            }
        }
        AgentRuntime::Claude => {
            if let Some(claude_dir) = env_map.get("CLAUDE_CONFIG_DIR").cloned() {
                if conv_id.is_none() {
                    let state_bg = state.clone();
                    let spec_bg = spec.clone();
                    let env_bg = env_map.clone();
                    conv_id = tokio::task::spawn_blocking(move || {
                        crate::transcript::discover_conversation_id_for_agent(
                            &state_bg, &spec_bg, &env_bg,
                        )
                    })
                    .await
                    .ok()
                    .flatten();
                }
                if let Some(ref cid) = conv_id {
                    let cid_bg = cid.clone();
                    let cwd_bg = cwd.clone();
                    permission_mode = tokio::task::spawn_blocking(move || {
                        claude_transcript_path(
                            Path::new(&claude_dir),
                            cwd_bg.as_deref().map(Path::new),
                            &cid_bg,
                        )
                        .and_then(|path| read_claude_last_permission_mode(&path))
                    })
                    .await
                    .ok()
                    .flatten();
                }
            }
        }
        _ => {}
    }

    if let Some(ref cid) = conv_id {
        if spec.conversation_id.as_deref() != Some(cid.as_str()) {
            let mut updated = spec.clone();
            updated.conversation_id = Some(cid.clone());
            let _ = state.store.upsert_agent_session(updated);
        }
        let needs_tmux_env = tmux_conv_env_cache()
            .lock()
            .map(|g| g.get(sess_name).map(String::as_str) != Some(cid.as_str()))
            .unwrap_or(true);
        if needs_tmux_env {
            let ok = crate::tmux::tmux_command()
                .args([
                    "set-environment",
                    "-t",
                    &format!("={sess_name}"),
                    "AE_CONVERSATION_ID",
                    cid,
                ])
                .output()
                .await
                .map(|o| o.status.success())
                .unwrap_or(false);
            if ok {
                if let Ok(mut guard) = tmux_conv_env_cache().lock() {
                    if guard.len() >= 1024 && !guard.contains_key(sess_name) {
                        guard.clear();
                    }
                    guard.insert(sess_name.to_string(), cid.clone());
                }
            }
        }
    }

    Some(SupervisorManifestPatch::Harvest {
        spec: spec.clone(),
        tmux_name: sess_name.to_string(),
        cwd,
        conversation_id: conv_id,
        permission_mode,
        agent_mode,
        now: now_secs(),
    })
}

/// Harvest live conversation IDs & modes from a running tmux session and persist them to
/// SQLite + `tmux-recovery.json`.
pub async fn harvest_live_session(state: &AppState, spec: &AgentSessionSpec, sess_name: &str) {
    if let Some(patch) = harvest_live_session_patch(state, spec, sess_name).await {
        flush_supervisor_manifest_patches(state, vec![patch]).await;
    }
}

async fn flush_supervisor_manifest_patches(state: &AppState, patches: Vec<SupervisorManifestPatch>) {
    if patches.is_empty() {
        return;
    }
    let _ = update_manifest_if_dirty_async(state, move |m| {
        let mut any_dirty = false;
        for patch in patches {
            match patch {
                SupervisorManifestPatch::Harvest {
                    spec,
                    tmux_name,
                    cwd,
                    conversation_id,
                    permission_mode,
                    agent_mode,
                    now,
                } => {
                    if apply_session_state_to_manifest(
                        m,
                        &spec,
                        &tmux_name,
                        cwd.as_deref(),
                        conversation_id.as_deref(),
                        permission_mode.as_deref(),
                        agent_mode.as_deref(),
                        None,
                        now,
                    ) {
                        any_dirty = true;
                    }
                }
                SupervisorManifestPatch::Recovered {
                    agent_id,
                    now,
                    reason,
                } => {
                    if let Some(e) = m.entries.iter_mut().find(|e| e.agent_id == agent_id) {
                        e.crash_count = e.crash_count.saturating_add(1);
                        e.last_recovered_at = Some(now);
                        e.last_crash_reason = Some(reason);
                        e.reaped_at = None;
                        any_dirty = true;
                    }
                }
                SupervisorManifestPatch::Reaped { agent_id, now } => {
                    if let Some(e) = m.entries.iter_mut().find(|e| e.agent_id == agent_id) {
                        if e.reaped_at != Some(now) {
                            e.reaped_at = Some(now);
                            any_dirty = true;
                        }
                    }
                }
            }
        }
        any_dirty
    })
    .await;
}

/// Spawn the background tmux recovery supervisor:
/// 1. Periodically harvests live AGY/Claude conversation IDs and permission/agent modes so a
///    sudden crash, `tmux kill-server`, or WSL reboot never loses session state.
/// 2. Cleanly reaps idle, unattached `ae-*` tmux sessions after `AE_TMUX_IDLE_REAP_SECS`
///    (default 30m) into dormant state; they rebuild automatically with full transcripts on next use.
pub fn spawn_tmux_recovery_supervisor(state: AppState) {
    tokio::spawn(async move {
        // Short initial grace window so crashed sessions recover quickly after a daemon/host boot.
        tokio::time::sleep(Duration::from_secs(3)).await;
        run_supervisor_pass(&state).await;

        let mut interval = tokio::time::interval(Duration::from_secs(SUPERVISOR_TICK_SECS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        interval.tick().await;

        loop {
            interval.tick().await;
            run_supervisor_pass(&state).await;
        }
    });
}

/// Kill a tmux pane left behind for an ACP-transport session.
///
/// An ACP agent's child is owned by `AcpManager`, so a tmux pane for one is a second CLI on the
/// same `conversation_id`: it appends to the very session JSONL the ACP side reads back, and it
/// is invisible in the UI because chat is driven over ACP. Reaping is deliberately conservative,
/// because killing a pane discards whatever is on it:
///
/// - an **attached** pane is left alone (someone is looking at it) and only warned about;
/// - an unattached pane is reaped only when `AcpManager` really does own a live session for the
///   same agent, which makes it a provable duplicate rather than the only thing still running.
fn stray_tmux_warn_state() -> &'static std::sync::Mutex<HashMap<(String, String), &'static str>> {
    static STATE: std::sync::OnceLock<std::sync::Mutex<HashMap<(String, String), &'static str>>> =
        std::sync::OnceLock::new();
    STATE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

fn should_log_stray_tmux_warn(agent_id: &str, sess_name: &str, reason: &'static str) -> bool {
    let mut guard = stray_tmux_warn_state()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let key = (agent_id.to_string(), sess_name.to_string());
    if guard.get(&key).copied() == Some(reason) {
        return false;
    }
    if guard.len() >= 256 {
        guard.clear();
    }
    guard.insert(key, reason);
    true
}

fn clear_stray_tmux_warn(agent_id: &str, sess_name: &str) {
    if let Ok(mut guard) = stray_tmux_warn_state().lock() {
        guard.remove(&(agent_id.to_string(), sess_name.to_string()));
    }
}

async fn reap_stray_tmux_pane_for_acp_session(
    state: &AppState,
    spec: &AgentSessionSpec,
    live_map: &HashMap<String, LivePaneSnapshot>,
) {
    let sess_name = crate::tmux::tmux_session_name(&spec.entity_id, spec.clawtree_session.as_deref());
    let Some(pane) = live_map.get(&sess_name) else {
        clear_stray_tmux_warn(&spec.entity_id, &sess_name);
        return;
    };

    if pane.attached > 0 {
        if should_log_stray_tmux_warn(&spec.entity_id, &sess_name, "attached") {
            tracing::warn!(
                agent_id = %spec.entity_id,
                tmux_session = %sess_name,
                "ACP session has an attached tmux pane running a second CLI on the same conversation; \
                 leaving it alone because it is attached"
            );
        }
        return;
    }

    if !state.acp.has_live_handle(&spec.entity_id).await {
        if should_log_stray_tmux_warn(&spec.entity_id, &sess_name, "no_live_child") {
            tracing::warn!(
                agent_id = %spec.entity_id,
                tmux_session = %sess_name,
                "ACP session has a stray tmux pane but no live ACP child; leaving it rather than \
                 killing the only process that may still be running"
            );
        }
        return;
    }

    clear_stray_tmux_warn(&spec.entity_id, &sess_name);

    tracing::warn!(
        agent_id = %spec.entity_id,
        tmux_session = %sess_name,
        "reaping stray tmux pane duplicating a live ACP session on the same conversation id"
    );
    let _ = crate::tmux::kill_session_for(
        &sess_name,
        spec.execution_target,
        spec.execution_distro.as_deref(),
    )
    .await;
    let _ = state.store.append_event(
        "agent.stray_tmux_pane_reaped",
        Some(spec.entity_id.clone()),
        spec.project_id.clone(),
        json!({
            "agent_id": spec.entity_id,
            "tmux_session": sess_name,
            "transport": "acp",
        }),
    );
}

fn last_idle_reconcile_activity_map() -> &'static Mutex<HashMap<String, u64>> {
    static MAP: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Whether a healthy `Idle` tmux session can skip `capture-pane` / JSONL harvest & reconcile on
/// this supervisor tick because its tmux pane activity timestamp has not changed since the last
/// pass and its `conversation_id` is already persisted.
fn should_skip_unchanged_idle_tmux_work(
    spec: &AgentSessionSpec,
    manifest_entry: Option<&RecoveryEntry>,
    live: Option<&LivePaneSnapshot>,
    prev_activity_secs: Option<u64>,
) -> bool {
    if spec.status != EntityStatus::Idle {
        return false;
    }
    let Some(pane) = live else {
        return false;
    };
    if pane.activity_secs == 0 || prev_activity_secs != Some(pane.activity_secs) {
        return false;
    }
    let has_conv = spec
        .conversation_id
        .as_deref()
        .or_else(|| manifest_entry.and_then(|e| e.conversation_id.as_deref()))
        .is_some_and(|c| !c.trim().is_empty());
    has_conv
}

pub async fn run_supervisor_pass(state: &AppState) {
    let Ok(sessions) = state.store.list_agent_sessions() else {
        return;
    };
    if sessions.is_empty() {
        if let Ok(mut guard) = last_idle_reconcile_activity_map().lock() {
            guard.clear();
        }
        return;
    }
    let live_map = list_live_tmux_sessions().await;

    let manifest = {
        let state_bg = state.clone();
        tokio::task::spawn_blocking(move || load_manifest(&state_bg))
            .await
            .unwrap_or_default()
    };
    let reap_secs = idle_reap_timeout_secs();
    let auto_recover = auto_recover_enabled();
    let policy = CrashRecoveryPolicy::default();
    let now = now_secs();
    let mut pending_patches: Vec<SupervisorManifestPatch> = Vec::new();
    let live_entity_ids: HashSet<String> =
        sessions.iter().map(|s| s.entity_id.clone()).collect();

    for mut spec in sessions {
        // ACP-transport sessions run over direct structured stdio (never tmux); never spawn or
        // report competing tmux sessions for them. One may still exist — a daemon predating this
        // guard could resurrect one, and a tmux -> ACP switch can fail to kill its pane — so
        // check for that rather than skipping blindly and leaving it to run forever.
        if spec.transport == metrodeck_protocol::AgentTransport::Acp {
            reap_stray_tmux_pane_for_acp_session(state, &spec, &live_map).await;
            continue;
        }
        let sess_name = crate::tmux::tmux_session_name(&spec.entity_id, spec.clawtree_session.as_deref());
        let mut live_snap = live_map.get(&sess_name).cloned();
        let manifest_entry = manifest
            .entries
            .iter()
            .find(|e| e.agent_id == spec.entity_id);

        // If a live AI pane is running a bare shell, verify whether it's an intentional
        // unauthenticated login shell (`AE_TMUX_UNAUTH=1`) or a crashed CLI that exited to shell.
        let mut has_descendant = false;
        if let Some(ref mut snap) = live_snap {
            if !snap.pane_dead && is_bare_shell_command(&snap.current_command) {
                snap.is_unauth_shell = tmux_session_is_unauth_shell(&sess_name).await;
                if !snap.is_unauth_shell {
                    let pane_pid = snap.pane_pid;
                    let runtime = spec.runtime.clone();
                    has_descendant = tokio::task::spawn_blocking(move || {
                        has_live_agent_descendant(pane_pid, &runtime)
                    })
                    .await
                    .unwrap_or(false);
                }
            }
        }

        let health = classify_pane_health(&spec.runtime, live_snap.as_ref(), has_descendant);
        let prev_idle_activity = last_idle_reconcile_activity_map()
            .lock()
            .ok()
            .and_then(|g| g.get(&spec.entity_id).copied());
        let skip_unchanged_idle = health == PaneHealth::Healthy
            && should_skip_unchanged_idle_tmux_work(
                &spec,
                manifest_entry,
                live_snap.as_ref(),
                prev_idle_activity,
            );

        if health == PaneHealth::Healthy {
            // Reset crash streak after sustained healthy runtime; heal Degraded back to Idle.
            let streak_cleared = global_crash_tracker()
                .lock()
                .map(|mut t| t.record_healthy(&spec.entity_id, now, &policy))
                .unwrap_or(false);
            if streak_cleared && spec.status == EntityStatus::Degraded {
                spec.status = EntityStatus::Idle;
                spec.updated_at = Utc::now();
                let _ = state.store.upsert_agent_session(spec.clone());
                let _ = state.store.update_entity_status(&spec.entity_id, EntityStatus::Idle);
                let _ = state.store.append_event(
                    "agent.status_changed",
                    Some(spec.entity_id.clone()),
                    spec.project_id.clone(),
                    json!({ "status": EntityStatus::Idle, "reason": "crash_streak_cleared" }),
                );
            }
            // Harvest latest conversation ID & mode whenever the pane is non-idle, missing a
            // persisted conversation ID, or has observed new tmux activity since the last pass.
            if !skip_unchanged_idle {
                if let Some(patch) = harvest_live_session_patch(state, &spec, &sess_name).await {
                    pending_patches.push(patch);
                }
            }
        } else {
            // Inspect whether this crashed / missing / exited-to-shell session should auto-recover.
            let is_local_target = !crate::interop::is_cross_to_windows(spec.execution_target)
                && !crate::interop::is_cross_to_wsl(spec.execution_target);
            let is_authenticated = matches!(spec.runtime, AgentRuntime::Custom(_))
                || state
                    .integrations
                    .resolve_local_exec_env(&spec.runtime, spec.integration_id.as_deref())
                    .is_ok();
            let decision = if is_local_target {
                global_crash_tracker()
                    .lock()
                    .map(|mut t| {
                        evaluate_recovery_action(
                            &spec,
                            manifest_entry,
                            health,
                            is_authenticated,
                            auto_recover,
                            &mut t,
                            now,
                            &policy,
                        )
                    })
                    .unwrap_or(RecoveryDecision::Skip("tracker_lock"))
            } else {
                RecoveryDecision::Skip("non_local_target")
            };

            match decision {
                RecoveryDecision::RecoverNow {
                    reason,
                    attempt,
                    kill_existing_pane,
                } => {
                    if let Ok(mut t) = global_crash_tracker().lock() {
                        t.record_attempt(&spec.entity_id, now, &policy);
                    }
                    tracing::warn!(
                        agent_id = %spec.entity_id,
                        tmux_session = %sess_name,
                        reason = reason,
                        attempt = attempt,
                        "detected crashed agent session; automatically resuming from durable recovery manifest"
                    );
                    if kill_existing_pane {
                        invalidate_tmux_conv_env_cache(&sess_name);
                        let _ = crate::tmux::kill_session_for(
                            &sess_name,
                            spec.execution_target,
                            spec.execution_distro.as_deref(),
                        )
                        .await;
                    }
                    match crate::tmux::ensure_tmux_session_detailed(state, &spec.entity_id).await {
                        Ok(res) => {
                            pending_patches.push(SupervisorManifestPatch::Recovered {
                                agent_id: spec.entity_id.clone(),
                                now,
                                reason: reason.to_string(),
                            });
                            if spec.status == EntityStatus::Degraded
                                || spec.status == EntityStatus::Error
                            {
                                spec.status = EntityStatus::Idle;
                                spec.updated_at = Utc::now();
                                let _ = state.store.upsert_agent_session(spec.clone());
                                let _ = state
                                    .store
                                    .update_entity_status(&spec.entity_id, EntityStatus::Idle);
                            }
                            let _ = state.store.append_event(
                                "agent.auto_recovered",
                                Some(spec.entity_id.clone()),
                                spec.project_id.clone(),
                                json!({
                                    "agent_id": spec.entity_id,
                                    "tmux_session": res.session_name,
                                    "reason": reason,
                                    "attempt": attempt,
                                    "recovered": res.recovered,
                                    "conversation_id": res.conversation_id,
                                    "resume_source": res.resume_source,
                                    "mode": res.mode,
                                }),
                            );
                            continue;
                        }
                        Err(err) => {
                            tracing::error!(
                                agent_id = %spec.entity_id,
                                error = %err,
                                reason = reason,
                                attempt = attempt,
                                "automatic session crash recovery failed"
                            );
                        }
                    }
                }
                RecoveryDecision::CircuitOpen {
                    attempts,
                    window_secs,
                } => {
                    let should_emit = global_crash_tracker()
                        .lock()
                        .map(|mut t| t.mark_circuit_open(&spec.entity_id))
                        .unwrap_or(false);
                    if should_emit {
                        tracing::error!(
                            agent_id = %spec.entity_id,
                            attempts = attempts,
                            window_secs = window_secs,
                            "crash-recovery circuit breaker tripped; pausing auto-restart"
                        );
                        if spec.status != EntityStatus::Degraded {
                            spec.status = EntityStatus::Degraded;
                            spec.updated_at = Utc::now();
                            let _ = state.store.upsert_agent_session(spec.clone());
                            let _ = state
                                .store
                                .update_entity_status(&spec.entity_id, EntityStatus::Degraded);
                        }
                        let _ = state.store.append_event(
                            "agent.crash_loop",
                            Some(spec.entity_id.clone()),
                            spec.project_id.clone(),
                            json!({
                                "agent_id": spec.entity_id,
                                "tmux_session": sess_name,
                                "reason": health.as_str(),
                                "attempts": attempts,
                                "window_secs": window_secs,
                            }),
                        );
                    }
                }
                RecoveryDecision::BackoffWait {
                    retry_after_secs,
                    attempt,
                } => {
                    tracing::debug!(
                        agent_id = %spec.entity_id,
                        retry_after_secs = retry_after_secs,
                        attempt = attempt,
                        "waiting for crash-recovery backoff window"
                    );
                }
                RecoveryDecision::Healthy | RecoveryDecision::Skip(_) => {}
            }
        }

        // Reconcile live healthy tmux sessions (skipping unchanged idle panes that already have a
        // durable conversation ID) and self-heal stale `Working` / `WaitingOnSubagents` /
        // `NeedsInput` sessions even if their tmux session already exited/became dormant.
        if (health == PaneHealth::Healthy && !skip_unchanged_idle)
            || spec.status.heals_when_stale()
        {
            spec.status = crate::engine::reconcile_working_status_from_tmux(state, &spec).await;
        }

        if let Ok(mut guard) = last_idle_reconcile_activity_map().lock() {
            if health == PaneHealth::Healthy
                && spec.status == EntityStatus::Idle
                && live_snap.as_ref().is_some_and(|p| p.activity_secs > 0)
            {
                if let Some(ref p) = live_snap {
                    guard.insert(spec.entity_id.clone(), p.activity_secs);
                }
            } else {
                guard.remove(&spec.entity_id);
            }
        }

        let Some(live) = live_snap.filter(|_| health == PaneHealth::Healthy) else {
            continue;
        };

        // Reap unattached idle tmux sessions into dormant state so tmux processes don't linger
        // forever — transcripts & recovery metadata were just harvested above so rebuild is seamless.
        if reap_secs > 0
            && live.attached == 0
            && !matches!(
                spec.status,
                EntityStatus::Working
                    | EntityStatus::WaitingOnSubagents
                    | EntityStatus::NeedsInput
                    | EntityStatus::Provisioning
            )
        {
            let spec_updated = spec.updated_at.timestamp().max(0) as u64;
            let last_seen = live.activity_secs.max(spec_updated);
            if last_seen > 0 && now.saturating_sub(last_seen) >= reap_secs {
                let kill_ok = crate::tmux::kill_session_for(
                    &sess_name,
                    spec.execution_target,
                    spec.execution_distro.as_deref(),
                )
                .await;
                if kill_ok {
                    invalidate_tmux_conv_env_cache(&sess_name);
                    tracing::info!(
                        agent_id = %spec.entity_id,
                        tmux_session = %sess_name,
                        idle_secs = now.saturating_sub(last_seen),
                        "reaped idle unattached tmux session to dormant state (transcript preserved for recovery)"
                    );
                    pending_patches.push(SupervisorManifestPatch::Reaped {
                        agent_id: spec.entity_id.clone(),
                        now,
                    });
                    let _ = state.store.append_event(
                        "agent.tmux_dormant",
                        Some(spec.entity_id.clone()),
                        spec.project_id.clone(),
                        json!({
                            "tmux_session": sess_name,
                            "conversation_id": spec.conversation_id,
                            "reason": "idle_reap",
                        }),
                    );
                }
            }
        }
    }

    if let Ok(mut guard) = last_idle_reconcile_activity_map().lock() {
        guard.retain(|id, _| live_entity_ids.contains(id));
    }

    flush_supervisor_manifest_patches(state, pending_patches).await;
}

// -----------------------------------------------------------------------------
// HTTP API Endpoints: Inspection & Explicit Recovery
// -----------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct SessionRecoveryStatus {
    pub agent_id: String,
    pub name: String,
    pub runtime: AgentRuntime,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub tmux_session: String,
    pub tmux_alive: bool,
    pub pane_health: String,
    pub attached_clients: u32,
    pub dormant: bool,
    pub recoverable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    pub resume_source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reaped_at: Option<DateTime<Utc>>,
    pub crash_count: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_recovered_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_crash_reason: Option<String>,
    pub circuit_open: bool,
}

#[derive(Debug, Deserialize, Default)]
pub struct RecoveryQuery {
    #[serde(default)]
    pub project_id: Option<String>,
}

/// `GET /api/v1/tmux/recovery` — inspect live vs dormant/dead tmux sessions and their transcript
/// recovery plans.
pub async fn api_tmux_recovery_status(
    State(state): State<AppState>,
    Query(q): Query<RecoveryQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let live_map = list_live_tmux_sessions().await;
    let manifest = load_manifest(&state);
    let sessions = state
        .store
        .list_agent_sessions()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;

    let mut rows = Vec::new();
    for spec in sessions {
        if spec.transport == metrodeck_protocol::AgentTransport::Acp {
            continue;
        }
        if let Some(ref pid) = q.project_id {
            if spec.project_id.as_deref() != Some(pid.as_str()) {
                continue;
            }
        }
        let sess_name = crate::tmux::tmux_session_name(&spec.entity_id, spec.clawtree_session.as_deref());
        let entry = manifest.entries.iter().find(|e| e.agent_id == spec.entity_id);
        let cwd = spec
            .project_id
            .as_deref()
            .and_then(|pid| state.store.get_project(pid).ok())
            .and_then(|p| p.workspace_seed)
            .filter(|p| Path::new(p).is_dir());

        let (resume_source, mode, conv_id) = match state
            .integrations
            .resolve_local_exec_env(&spec.runtime, spec.integration_id.as_deref())
        {
            Ok((_, env_map)) => {
                let plan = resolve_resume_plan(&state, &spec, &env_map, cwd.as_deref());
                (
                    plan.source_label().to_string(),
                    plan.mode_label().map(String::from),
                    plan.conversation_id().map(String::from).or(spec.conversation_id.clone()),
                )
            }
            Err(_) => ("unauthenticated".into(), None, spec.conversation_id.clone()),
        };

        let mut live_snap = live_map.get(&sess_name).cloned();
        let mut has_desc = false;
        if let Some(ref mut snap) = live_snap {
            if !snap.pane_dead && is_bare_shell_command(&snap.current_command) {
                snap.is_unauth_shell = tmux_session_is_unauth_shell(&sess_name).await;
                if !snap.is_unauth_shell {
                    has_desc = has_live_agent_descendant(snap.pane_pid, &spec.runtime);
                }
            }
        }
        let health = classify_pane_health(&spec.runtime, live_snap.as_ref(), has_desc);
        let tmux_alive = health == PaneHealth::Healthy;
        let reaped_at = entry
            .and_then(|e| e.reaped_at)
            .and_then(|ts| DateTime::<Utc>::from_timestamp(ts as i64, 0));
        let last_recovered_at = entry
            .and_then(|e| e.last_recovered_at)
            .and_then(|ts| DateTime::<Utc>::from_timestamp(ts as i64, 0));
        let circuit_open = global_crash_tracker()
            .lock()
            .map(|t| t.is_circuit_open(&spec.entity_id))
            .unwrap_or(false);

        rows.push(SessionRecoveryStatus {
            agent_id: spec.entity_id,
            name: spec.name,
            runtime: spec.runtime,
            project_id: spec.project_id,
            tmux_session: sess_name,
            tmux_alive,
            pane_health: health.as_str().to_string(),
            attached_clients: live_snap.as_ref().map(|l| l.attached).unwrap_or(0),
            dormant: health == PaneHealth::SessionMissing && reaped_at.is_some(),
            recoverable: health.is_crashed(),
            conversation_id: conv_id,
            resume_source,
            mode,
            reaped_at,
            crash_count: entry.map(|e| e.crash_count).unwrap_or(0),
            last_recovered_at,
            last_crash_reason: entry.and_then(|e| e.last_crash_reason.clone()),
            circuit_open,
        });
    }

    let dead_count = rows.iter().filter(|r| !r.tmux_alive).count();
    Ok(Json(json!({
        "ok": true,
        "auto_recover": auto_recover_enabled(),
        "idle_reap_secs": idle_reap_timeout_secs(),
        "total": rows.len(),
        "dead_or_dormant": dead_count,
        "sessions": rows,
    })))
}

#[derive(Debug, Deserialize, Default)]
pub struct RecoverOneBody {
    /// If true, kills an existing live tmux session and rebuilds it cleanly from its transcript.
    #[serde(default)]
    pub force: bool,
}

fn clear_recovered_error_status(
    state: &AppState,
    agent_id: &str,
    project_id: Option<String>,
    prev_status: EntityStatus,
    reason: &str,
    transport: &str,
) {
    if matches!(prev_status, EntityStatus::Degraded | EntityStatus::Error) {
        let _ = state
            .store
            .update_agent_session_status(agent_id, EntityStatus::Idle);
        let _ = state
            .store
            .update_entity_status(agent_id, EntityStatus::Idle);
        let _ = state.store.append_event(
            "agent.status_changed",
            Some(agent_id.to_string()),
            project_id,
            json!({
                "agent_id": agent_id,
                "status": EntityStatus::Idle,
                "reason": reason,
                "transport": transport,
            }),
        );
    }
}

/// `POST /api/v1/agents/{id}/tmux/recover` — rebuild a dead/dormant (or force-restarted) agent
/// session with its full conversation transcript and saved permission/agent mode, resetting any
/// tripped crash-loop circuit breaker or `Degraded`/`Error` status.
pub async fn api_tmux_recover_one(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    body: Option<Json<RecoverOneBody>>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let force = body.map(|Json(b)| b.force).unwrap_or(false);
    if let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(&state, &id).await {
        let payload = json!({ "force": force });
        // ACP crash recovery may initialize + fail over from a stale session/load to session/new
        // on the remote host (up to ~45s), so use a 55s peer proxy timeout instead of 15s.
        let val = crate::peer_federation::proxy_peer_post_with_timeout(
            &state,
            &peer,
            &format!("/api/v1/agents/{id}/tmux/recover"),
            Some(&payload),
            std::time::Duration::from_secs(55),
        )
        .await
        .map_err(|e| {
            if e.to_ascii_lowercase().contains("not found: agent session") {
                (
                    StatusCode::NOT_FOUND,
                    Json(json!({ "ok": false, "ended": true, "error": format!("session ended: {e}") })),
                )
            } else {
                (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({ "ok": false, "error": e })),
                )
            }
        })?;
        crate::peer_federation::update_cached_federated_agent_status(&id, EntityStatus::Idle);
        return Ok(Json(val));
    }

    let spec = state
        .store
        .get_agent_session(&id)
        .map_err(|e| (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": e.to_string() }))))?;
    // Explicit manual recovery resets any tripped crash-loop circuit breaker.
    reset_crash_tracker(&id);

    // Native ACP sessions run over direct structured stdio (never tmux): recover by tearing down
    // any dead/errored ACP child handle (preserving retained transcript) and resuming in a fresh child.
    if spec.transport == metrodeck_protocol::AgentTransport::Acp {
        crate::engine::cancel_watcher(&id);
        crate::engine::clear_acp_inflight_checkpoint(&state, &id);
        if force {
            state.acp.recycle_session_preserving_transcript(&id).await;
        }
        match state.acp.ensure_session(&state, &id).await {
            Ok(_) => {
                clear_recovered_error_status(
                    &state,
                    &id,
                    spec.project_id.clone(),
                    spec.status,
                    "manual_recovery",
                    "acp",
                );
                state.acp.set_live_status(&id, EntityStatus::Idle).await;
                let fresh_cid = state
                    .acp
                    .live_snapshot(&id)
                    .await
                    .and_then(|s| s.session_id)
                    .or_else(|| {
                        state
                            .store
                            .get_agent_session(&id)
                            .ok()
                            .and_then(|s| s.conversation_id)
                    })
                    .or(spec.conversation_id.clone());
                let recovered = fresh_cid.is_some();
                return Ok(Json(json!({
                    "ok": true,
                    "agent_id": id,
                    "transport": "acp",
                    "created": true,
                    "recovered": recovered,
                    "conversation_id": fresh_cid,
                    "resume_source": if recovered { "acp_resume" } else { "acp_fresh" },
                })));
            }
            Err(e) => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": e })),
                ));
            }
        }
    }

    let sess_name = crate::tmux::tmux_session_name(&id, spec.clawtree_session.as_deref());

    if force {
        // Harvest latest conversation_id & mode BEFORE killing so rebuild preserves everything.
        harvest_live_session(&state, &spec, &sess_name).await;
        crate::tmux::mark_tmux_session_unconfigured(&sess_name);
        let _ = crate::tmux::kill_session_for(
            &sess_name,
            spec.execution_target,
            spec.execution_distro.as_deref(),
        )
        .await;
    }

    match crate::tmux::ensure_tmux_session_detailed(&state, &id).await {
        Ok(res) => {
            clear_recovered_error_status(
                &state,
                &id,
                spec.project_id.clone(),
                spec.status,
                "manual_recovery",
                "tmux",
            );
            let now = now_secs();
            update_manifest(&state, |m| {
                if let Some(e) = m.entries.iter_mut().find(|e| e.agent_id == id) {
                    e.last_recovered_at = Some(now);
                    e.reaped_at = None;
                }
            });
            Ok(Json(json!({
                "ok": true,
                "agent_id": id,
                "transport": "tmux",
                "tmux_session": res.session_name,
                "created": res.created,
                "recovered": res.recovered,
                "conversation_id": res.conversation_id,
                "resume_source": res.resume_source,
                "mode": res.mode,
                "attach_command": res.attach_command,
            })))
        }
        Err(e) => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e })),
        )),
    }
}

/// `POST /api/v1/agents/{id}/mcp/reconnect` — 1-click MCP reconnect for a session.
/// Re-seeds the session's MCP config with the current `metrodeck-daemon` binary + fresh signed
/// token and safely recycles an idle ACP or tmux session (preserving conversation & transcript)
/// so the CLI picks up the latest MetroDeck MCP tools without manual `/mcp` menus.
pub async fn api_reconnect_agent_mcp(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(&state, &id).await {
        let val = crate::peer_federation::proxy_peer_post_with_timeout(
            &state,
            &peer,
            &format!("/api/v1/agents/{id}/mcp/reconnect"),
            Some(&json!({})),
            std::time::Duration::from_secs(55),
        )
        .await
        .map_err(|e| {
            if e.to_ascii_lowercase().contains("409") || e.to_ascii_lowercase().contains("currently") {
                (
                    StatusCode::CONFLICT,
                    Json(json!({ "ok": false, "error": e })),
                )
            } else {
                (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({ "ok": false, "error": e })),
                )
            }
        })?;
        return Ok(Json(val));
    }

    let spec = state
        .store
        .get_agent_session(&id)
        .map_err(|e| (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": e.to_string() }))))?;

    if spec.transport == metrodeck_protocol::AgentTransport::Acp {
        if state.acp.has_active_turn(&id).await || state.acp.has_pending_permission(&id).await {
            return Err((
                StatusCode::CONFLICT,
                Json(json!({
                    "ok": false,
                    "error": "Session is currently mid-turn or waiting on a permission prompt — wait for it to finish or interrupt first before reconnecting MCP."
                })),
            ));
        }
        crate::mcp_integrations::reseed_agent_mcp_config(&state, &spec);
        reset_crash_tracker(&id);
        state.acp.recycle_session_preserving_transcript(&id).await;
        match state.acp.ensure_session(&state, &id).await {
            Ok(_) => {
                state.acp.set_live_status(&id, EntityStatus::Idle).await;
                return Ok(Json(json!({
                    "ok": true,
                    "agent_id": id,
                    "transport": "acp",
                    "reconnected": true,
                })));
            }
            Err(e) => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": e })),
                ));
            }
        }
    }

    if spec.status == EntityStatus::Working {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({
                "ok": false,
                "error": "Session is currently working — wait for it to go idle or interrupt first before reconnecting MCP."
            })),
        ));
    }

    crate::mcp_integrations::reseed_agent_mcp_config(&state, &spec);
    let sess_name = crate::tmux::tmux_session_name(&id, spec.clawtree_session.as_deref());
    harvest_live_session(&state, &spec, &sess_name).await;
    crate::tmux::mark_tmux_session_unconfigured(&sess_name);
    let _ = crate::tmux::kill_session_for(
        &sess_name,
        spec.execution_target,
        spec.execution_distro.as_deref(),
    )
    .await;

    match crate::tmux::ensure_tmux_session_detailed(&state, &id).await {
        Ok(res) => Ok(Json(json!({
            "ok": true,
            "agent_id": id,
            "transport": "tmux",
            "reconnected": true,
            "conversation_id": res.conversation_id,
            "resume_source": res.resume_source,
        }))),
        Err(e) => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e })),
        )),
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct RecoverAllBody {
    #[serde(default)]
    pub project_id: Option<String>,
}

/// `POST /api/v1/tmux/recover-all` — rebuild all dead/dormant sessions (e.g. after reboot or
/// `tmux kill-server`), skipping already-live sessions.
pub async fn api_tmux_recover_all(
    State(state): State<AppState>,
    body: Option<Json<RecoverAllBody>>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let project_filter = body.and_then(|Json(b)| b.project_id);
    let live_map = list_live_tmux_sessions().await;
    let sessions = state
        .store
        .list_agent_sessions()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))?;

    let mut recovered = Vec::new();
    let mut skipped_live = 0usize;
    let mut errors = Vec::new();

    for spec in sessions {
        if spec.transport == metrodeck_protocol::AgentTransport::Acp {
            continue;
        }
        if let Some(ref pid) = project_filter {
            if spec.project_id.as_deref() != Some(pid.as_str()) {
                continue;
            }
        }
        let sess_name = crate::tmux::tmux_session_name(&spec.entity_id, spec.clawtree_session.as_deref());
        let mut live_snap = live_map.get(&sess_name).cloned();
        let mut has_desc = false;
        if let Some(ref mut snap) = live_snap {
            if !snap.pane_dead && is_bare_shell_command(&snap.current_command) {
                snap.is_unauth_shell = tmux_session_is_unauth_shell(&sess_name).await;
                if !snap.is_unauth_shell {
                    has_desc = has_live_agent_descendant(snap.pane_pid, &spec.runtime);
                }
            }
        }
        let health = classify_pane_health(&spec.runtime, live_snap.as_ref(), has_desc);
        if health == PaneHealth::Healthy {
            skipped_live += 1;
            continue;
        }
        reset_crash_tracker(&spec.entity_id);
        if matches!(health, PaneHealth::PaneDead | PaneHealth::AgentProcessExitedToShell) {
            crate::tmux::mark_tmux_session_unconfigured(&sess_name);
            let _ = crate::tmux::kill_session_for(
                &sess_name,
                spec.execution_target,
                spec.execution_distro.as_deref(),
            )
            .await;
        }
        match crate::tmux::ensure_tmux_session_detailed(&state, &spec.entity_id).await {
            Ok(res) => {
                clear_recovered_error_status(
                    &state,
                    &spec.entity_id,
                    spec.project_id.clone(),
                    spec.status,
                    "manual_recover_all",
                    "tmux",
                );
                recovered.push(json!({
                    "agent_id": spec.entity_id,
                    "tmux_session": res.session_name,
                    "recovered": res.recovered,
                    "conversation_id": res.conversation_id,
                    "resume_source": res.resume_source,
                    "mode": res.mode,
                }));
            }
            Err(err) => errors.push(json!({
                "agent_id": spec.entity_id,
                "error": err,
            })),
        }
    }

    Ok(Json(json!({
        "ok": true,
        "recovered_count": recovered.len(),
        "skipped_live": skipped_live,
        "recovered": recovered,
        "errors": errors,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_agy_footer_modes_like_clawtree() {
        assert_eq!(
            detect_agy_footer_mode("hello\n? for shortcuts   auto · Gemini 4 Neon · high\n"),
            Some("auto".into())
        );
        assert_eq!(
            detect_agy_footer_mode("? for shortcuts   accept-edits · Gemini 4 Carbon · medium"),
            Some("accept-edits".into())
        );
        assert_eq!(
            detect_agy_footer_mode("? for shortcuts   plan · Gemini 4 Neon · high"),
            Some("plan".into())
        );
        assert_eq!(
            detect_agy_footer_mode("? for shortcuts   Gemini 4 Neon · high"),
            Some("default".into())
        );
        assert_eq!(detect_agy_footer_mode("plain shell output"), None);
    }

    #[test]
    fn reads_last_claude_permission_mode_from_jsonl() {
        let dir = std::env::temp_dir().join(format!("ae-rec-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sess.jsonl");
        std::fs::write(
            &file,
            concat!(
                "{\"type\":\"user\",\"permissionMode\":\"plan\"}\n",
                "{\"type\":\"assistant\",\"permissionMode\":\"acceptEdits\"}\n",
                "{\"type\":\"user\",\"permissionMode\":\"bypassPermissions\"}\n"
            ),
        )
        .unwrap();
        assert_eq!(
            read_claude_last_permission_mode(&file),
            Some("bypassPermissions".into())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_manifest_roundtrip_preserves_entries() {
        let dir = std::env::temp_dir().join(format!("ae-rec-man-{}", uuid::Uuid::new_v4()));
        let path = dir.join("tmux-recovery.json");
        let mut m = RecoveryManifest::default();
        m.entries.push(RecoveryEntry {
            agent_id: "coder-abc".into(),
            tmux_name: "ae-coder-abc".into(),
            project_id: Some("proj_1".into()),
            runtime: "claude".into(),
            integration_id: Some("int_anthropic".into()),
            cwd: Some("/tmp/repo".into()),
            conversation_id: Some("11111111-2222-4333-8444-555555555555".into()),
            permission_mode: Some("acceptEdits".into()),
            agent_mode: None,
            skip_permissions: false,
            created_at: 100,
            last_active_at: 200,
            reaped_at: Some(250),
            explicitly_closed: false,
            crash_count: 2,
            last_recovered_at: Some(240),
            last_crash_reason: Some("pane_dead".into()),
        });
        save_manifest_atomic(&path, &m).unwrap();
        let loaded = load_manifest_from(&path);
        assert_eq!(loaded.entries.len(), 1);
        assert_eq!(
            loaded.entries[0].conversation_id.as_deref(),
            Some("11111111-2222-4333-8444-555555555555")
        );
        assert_eq!(loaded.entries[0].permission_mode.as_deref(), Some("acceptEdits"));
        assert_eq!(loaded.entries[0].reaped_at, Some(250));
        assert_eq!(loaded.entries[0].crash_count, 2);
        assert_eq!(loaded.entries[0].last_recovered_at, Some(240));
        assert_eq!(loaded.entries[0].last_crash_reason.as_deref(), Some("pane_dead"));

        // Verify legacy manifest JSON without crash_* fields still deserializes cleanly.
        let legacy_json = r#"{
            "version": 1,
            "updated_at": 300,
            "entries": [{
                "agent_id": "legacy-1",
                "tmux_name": "ae-legacy-1",
                "runtime": "agy",
                "conversation_id": "conv-legacy",
                "created_at": 100,
                "last_active_at": 200
            }]
        }"#;
        std::fs::write(&path, legacy_json).unwrap();
        let legacy = load_manifest_from(&path);
        assert_eq!(legacy.entries.len(), 1);
        assert_eq!(legacy.entries[0].crash_count, 0);
        assert_eq!(legacy.entries[0].last_recovered_at, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn dummy_spec(id: &str, runtime: AgentRuntime, status: EntityStatus) -> AgentSessionSpec {
        AgentSessionSpec {
            entity_id: id.into(),
            name: id.into(),
            runtime,
            transport: Default::default(),
            role: "coder".into(),
            host_id: "local".into(),
            infra_id: None,
            environment_id: None,
            sandbox_id: format!("sbx-{id}"),
            lockai_session_id: None,
            conversation_id: Some(format!("conv-{id}")),
            project_id: Some("proj-1".into()),
            integration_id: None,
            mcp_ids: Vec::new(),
            clawtree_session: None,
            worktree_mode: Default::default(),
            worktree_path: None,
            worktree_branch: None,
            shared_worktree_agent_id: None,
            execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
            execution_distro: None,
            model: None,
            effort: None,
            yolo: false,
            permission_mode: None,
            active_goal: None,
            status,
            created_at: None,
            updated_at: Utc::now(),
        }
    }

    fn dummy_entry(id: &str) -> RecoveryEntry {
        RecoveryEntry {
            agent_id: id.into(),
            tmux_name: format!("ae-{id}"),
            project_id: Some("proj-1".into()),
            runtime: "agy".into(),
            integration_id: None,
            cwd: Some("/tmp/repo".into()),
            conversation_id: Some(format!("conv-{id}")),
            permission_mode: None,
            agent_mode: Some("auto".into()),
            skip_permissions: false,
            created_at: 100,
            last_active_at: 200,
            reaped_at: None,
            explicitly_closed: false,
            crash_count: 0,
            last_recovered_at: None,
            last_crash_reason: None,
        }
    }

    #[tokio::test]
    async fn stray_tmux_pane_for_an_acp_session_is_only_reaped_when_provably_duplicate() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-recovery-reap-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        let store = metrodeck_store::Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);

        let mut spec = dummy_spec("acp-stray", AgentRuntime::Claude, EntityStatus::Working);
        spec.transport = metrodeck_protocol::AgentTransport::Acp;
        state.store.upsert_agent_session(spec.clone()).unwrap();
        let sess_name =
            crate::tmux::tmux_session_name(&spec.entity_id, spec.clawtree_session.as_deref());

        let pane = |attached: u32| LivePaneSnapshot {
            attached,
            activity_secs: 10,
            pane_dead: false,
            pane_pid: 4242,
            current_command: "claude".into(),
            is_unauth_shell: false,
        };
        let reaped = |state: &AppState| {
            state
                .store
                .list_events_after(0, 200)
                .map(|(events, _, _)| {
                    events
                        .iter()
                        .any(|e| e.event_type == "agent.stray_tmux_pane_reaped")
                })
                .unwrap_or(false)
        };

        // No pane at all: nothing to do.
        reap_stray_tmux_pane_for_acp_session(&state, &spec, &HashMap::new()).await;
        assert!(!reaped(&state), "must not reap when there is no pane");

        // Attached pane: someone is looking at it, so never kill it out from under them.
        let mut map = HashMap::new();
        map.insert(sess_name.clone(), pane(1));
        reap_stray_tmux_pane_for_acp_session(&state, &spec, &map).await;
        assert!(!reaped(&state), "must never reap an attached pane");

        // Unattached, but no live ACP child owns the agent: this pane may be the only thing
        // still running, so warn rather than kill.
        let mut map = HashMap::new();
        map.insert(sess_name.clone(), pane(0));
        reap_stray_tmux_pane_for_acp_session(&state, &spec, &map).await;
        assert!(
            !reaped(&state),
            "must not reap when AcpManager owns no live session for the agent"
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn supervisor_pass_never_tmux_reconciles_a_live_acp_session() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-recovery-acp-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        let store = metrodeck_store::Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);

        // A live ACP turn: `Working`, no tmux session, and older than the 15s staleness window
        // (ACP streaming only appends events — it never bumps `updated_at`).
        let mut acp_spec = dummy_spec("acp-live-1", AgentRuntime::Claude, EntityStatus::Working);
        acp_spec.transport = metrodeck_protocol::AgentTransport::Acp;
        acp_spec.updated_at = Utc::now() - chrono::Duration::seconds(120);
        state.store.upsert_agent_session(acp_spec).unwrap();

        // A pending ACP permission card must survive the sweep too.
        let mut acp_prompt =
            dummy_spec("acp-live-2", AgentRuntime::Claude, EntityStatus::NeedsInput);
        acp_prompt.transport = metrodeck_protocol::AgentTransport::Acp;
        acp_prompt.updated_at = Utc::now() - chrono::Duration::seconds(120);
        state.store.upsert_agent_session(acp_prompt).unwrap();

        run_supervisor_pass(&state).await;

        assert_eq!(
            state.store.get_agent_session("acp-live-1").unwrap().status,
            EntityStatus::Working,
            "a live ACP turn must not be healed to Idle by the tmux supervisor"
        );
        assert_eq!(
            state.store.get_agent_session("acp-live-2").unwrap().status,
            EntityStatus::NeedsInput,
            "a pending ACP permission must not be cleared by the tmux supervisor"
        );
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn classify_pane_health_detects_missing_dead_and_crashed_to_shell() {
        // Missing tmux session
        assert_eq!(
            classify_pane_health(&AgentRuntime::Agy, None, false),
            PaneHealth::SessionMissing
        );

        // Pane marked dead (`pane_dead == 1`)
        let dead_snap = LivePaneSnapshot {
            attached: 0,
            activity_secs: 100,
            pane_dead: true,
            pane_pid: 1234,
            current_command: "agy".into(),
            is_unauth_shell: false,
        };
        assert_eq!(
            classify_pane_health(&AgentRuntime::Agy, Some(&dead_snap), false),
            PaneHealth::PaneDead
        );

        // AI runtime exited back to bare bash with NO agent child process -> crash!
        let shell_snap = LivePaneSnapshot {
            attached: 0,
            activity_secs: 100,
            pane_dead: false,
            pane_pid: 1234,
            current_command: "bash".into(),
            is_unauth_shell: false,
        };
        assert_eq!(
            classify_pane_health(&AgentRuntime::Claude, Some(&shell_snap), false),
            PaneHealth::AgentProcessExitedToShell
        );
        assert_eq!(
            classify_pane_health(&AgentRuntime::Agy, Some(&shell_snap), false),
            PaneHealth::AgentProcessExitedToShell
        );
        assert_eq!(
            classify_pane_health(&AgentRuntime::Codex, Some(&shell_snap), false),
            PaneHealth::AgentProcessExitedToShell
        );

        // Wrapper bash WITH a live agent child process -> Healthy!
        assert_eq!(
            classify_pane_health(&AgentRuntime::Claude, Some(&shell_snap), true),
            PaneHealth::Healthy
        );

        // Unauthenticated login-waiting shell (`AE_TMUX_UNAUTH=1`) -> Healthy (not a crash)!
        let unauth_snap = LivePaneSnapshot {
            is_unauth_shell: true,
            ..shell_snap.clone()
        };
        assert_eq!(
            classify_pane_health(&AgentRuntime::Agy, Some(&unauth_snap), false),
            PaneHealth::Healthy
        );

        // Custom shell runtime running bash -> Healthy!
        assert_eq!(
            classify_pane_health(&AgentRuntime::Custom("shell".into()), Some(&shell_snap), false),
            PaneHealth::Healthy
        );

        // Live agy / claude process directly -> Healthy!
        let live_agy = LivePaneSnapshot {
            current_command: "agy".into(),
            ..shell_snap
        };
        assert_eq!(
            classify_pane_health(&AgentRuntime::Agy, Some(&live_agy), false),
            PaneHealth::Healthy
        );
    }

    #[test]
    fn auto_recovery_skips_stopped_closed_dormant_unstarted_and_unauthenticated() {
        let policy = CrashRecoveryPolicy::default();
        let mut tracker = CrashTracker::default();

        // Disabled via env toggle
        let spec = dummy_spec("a1", AgentRuntime::Agy, EntityStatus::Idle);
        let entry = dummy_entry("a1");
        assert_eq!(
            evaluate_recovery_action(
                &spec,
                Some(&entry),
                PaneHealth::SessionMissing,
                true,
                false,
                &mut tracker,
                1000,
                &policy,
            ),
            RecoveryDecision::Skip("auto_recover_disabled")
        );

        // Stopped session must never auto-restart
        let stopped = dummy_spec("a2", AgentRuntime::Claude, EntityStatus::Stopped);
        assert_eq!(
            evaluate_recovery_action(
                &stopped,
                Some(&entry),
                PaneHealth::SessionMissing,
                true,
                true,
                &mut tracker,
                1000,
                &policy,
            ),
            RecoveryDecision::Skip("stopped")
        );

        // Explicitly closed manifest entry must never auto-restart
        let mut closed_entry = dummy_entry("a1");
        closed_entry.explicitly_closed = true;
        assert_eq!(
            evaluate_recovery_action(
                &spec,
                Some(&closed_entry),
                PaneHealth::SessionMissing,
                true,
                true,
                &mut tracker,
                1000,
                &policy,
            ),
            RecoveryDecision::Skip("explicitly_closed")
        );

        // Intentionally reaped (dormant) session stays dormant when SessionMissing
        let mut dormant_entry = dummy_entry("a1");
        dormant_entry.reaped_at = Some(900);
        assert_eq!(
            evaluate_recovery_action(
                &spec,
                Some(&dormant_entry),
                PaneHealth::SessionMissing,
                true,
                true,
                &mut tracker,
                1000,
                &policy,
            ),
            RecoveryDecision::Skip("intentionally_dormant")
        );

        // Freshly registered Idle session with no manifest entry & no conversation_id yet
        let mut unstarted = dummy_spec("a3", AgentRuntime::Agy, EntityStatus::Idle);
        unstarted.conversation_id = None;
        assert_eq!(
            evaluate_recovery_action(
                &unstarted,
                None,
                PaneHealth::SessionMissing,
                true,
                true,
                &mut tracker,
                1000,
                &policy,
            ),
            RecoveryDecision::Skip("never_started")
        );

        // Unauthenticated provider must not crash-loop auto-recover
        assert_eq!(
            evaluate_recovery_action(
                &spec,
                Some(&entry),
                PaneHealth::PaneDead,
                false,
                true,
                &mut tracker,
                1000,
                &policy,
            ),
            RecoveryDecision::Skip("unauthenticated")
        );
    }

    #[test]
    fn auto_recovery_enforces_exponential_backoff_and_circuit_breaker() {
        let policy = CrashRecoveryPolicy::default();
        let mut tracker = CrashTracker::default();
        let spec = dummy_spec("crashy", AgentRuntime::Agy, EntityStatus::Working);
        let entry = dummy_entry("crashy");

        // Attempt 1 at t=1000 -> immediate recovery (0s backoff), kills broken pane
        assert_eq!(
            evaluate_recovery_action(
                &spec,
                Some(&entry),
                PaneHealth::AgentProcessExitedToShell,
                true,
                true,
                &mut tracker,
                1000,
                &policy,
            ),
            RecoveryDecision::RecoverNow {
                reason: "agent_exited_to_shell",
                attempt: 1,
                kill_existing_pane: true,
            }
        );
        tracker.record_attempt("crashy", 1000, &policy);

        // At t=1005 (5s later): Attempt 2 requires 10s backoff -> BackoffWait(5s)
        assert_eq!(
            evaluate_recovery_action(
                &spec,
                Some(&entry),
                PaneHealth::SessionMissing,
                true,
                true,
                &mut tracker,
                1005,
                &policy,
            ),
            RecoveryDecision::BackoffWait {
                retry_after_secs: 5,
                attempt: 2,
            }
        );

        // At t=1010: Attempt 2 allowed (SessionMissing -> kill_existing_pane = false)
        assert_eq!(
            evaluate_recovery_action(
                &spec,
                Some(&entry),
                PaneHealth::SessionMissing,
                true,
                true,
                &mut tracker,
                1010,
                &policy,
            ),
            RecoveryDecision::RecoverNow {
                reason: "session_missing",
                attempt: 2,
                kill_existing_pane: false,
            }
        );
        tracker.record_attempt("crashy", 1010, &policy);

        // Attempt 3 requires 30s -> allowed at t=1040
        assert_eq!(
            evaluate_recovery_action(
                &spec,
                Some(&entry),
                PaneHealth::PaneDead,
                true,
                true,
                &mut tracker,
                1025,
                &policy,
            ),
            RecoveryDecision::BackoffWait {
                retry_after_secs: 15,
                attempt: 3,
            }
        );
        assert!(matches!(
            evaluate_recovery_action(
                &spec,
                Some(&entry),
                PaneHealth::PaneDead,
                true,
                true,
                &mut tracker,
                1040,
                &policy,
            ),
            RecoveryDecision::RecoverNow { attempt: 3, kill_existing_pane: true, .. }
        ));
        tracker.record_attempt("crashy", 1040, &policy);

        // Attempt 4 requires 60s -> allowed at t=1100
        assert!(matches!(
            evaluate_recovery_action(
                &spec,
                Some(&entry),
                PaneHealth::PaneDead,
                true,
                true,
                &mut tracker,
                1100,
                &policy,
            ),
            RecoveryDecision::RecoverNow { attempt: 4, .. }
        ));
        tracker.record_attempt("crashy", 1100, &policy);

        // Attempt 5 requires 120s -> allowed at t=1220
        assert!(matches!(
            evaluate_recovery_action(
                &spec,
                Some(&entry),
                PaneHealth::PaneDead,
                true,
                true,
                &mut tracker,
                1220,
                &policy,
            ),
            RecoveryDecision::RecoverNow { attempt: 5, .. }
        ));
        tracker.record_attempt("crashy", 1220, &policy);

        // 5 attempts inside 300s window -> 6th crash trips CircuitOpen!
        assert_eq!(
            evaluate_recovery_action(
                &spec,
                Some(&entry),
                PaneHealth::SessionMissing,
                true,
                true,
                &mut tracker,
                1240,
                &policy,
            ),
            RecoveryDecision::CircuitOpen {
                attempts: 5,
                window_secs: 300,
            }
        );
        assert!(tracker.is_circuit_open("crashy"));
        // Circuit event emits only once
        assert!(tracker.mark_circuit_open("crashy"));
        assert!(!tracker.mark_circuit_open("crashy"));

        // Manual reset clears the circuit breaker immediately
        tracker.reset("crashy");
        assert!(!tracker.is_circuit_open("crashy"));
        assert!(matches!(
            evaluate_recovery_action(
                &spec,
                Some(&entry),
                PaneHealth::SessionMissing,
                true,
                true,
                &mut tracker,
                1241,
                &policy,
            ),
            RecoveryDecision::RecoverNow { attempt: 1, .. }
        ));
    }

    #[test]
    fn auto_recovery_resets_streak_after_sustained_health_and_sliding_window_expiry() {
        let policy = CrashRecoveryPolicy::default();
        let mut tracker = CrashTracker::default();
        let spec = dummy_spec("steady", AgentRuntime::Claude, EntityStatus::Idle);
        let entry = dummy_entry("steady");

        // Record 2 crashes
        tracker.record_attempt("steady", 1000, &policy);
        tracker.record_attempt("steady", 1015, &policy);

        // Healthy for 60s -> not reset yet
        assert!(!tracker.record_healthy("steady", 1020, &policy));
        assert!(!tracker.record_healthy("steady", 1080, &policy));
        // Healthy for >= 120s (1020 -> 1140) -> streak resets cleanly!
        assert!(tracker.record_healthy("steady", 1140, &policy));

        // Next crash starts fresh at attempt 1 (0s backoff)
        assert_eq!(
            evaluate_recovery_action(
                &spec,
                Some(&entry),
                PaneHealth::SessionMissing,
                true,
                true,
                &mut tracker,
                1150,
                &policy,
            ),
            RecoveryDecision::RecoverNow {
                reason: "session_missing",
                attempt: 1,
                kill_existing_pane: false,
            }
        );

        // Sliding window expiry: old crashes (> 300s ago) drop out automatically
        tracker.record_attempt("steady", 2000, &policy);
        tracker.record_attempt("steady", 2010, &policy);
        assert_eq!(
            evaluate_recovery_action(
                &spec,
                Some(&entry),
                PaneHealth::PaneDead,
                true,
                true,
                &mut tracker,
                2500,
                &policy,
            ),
            RecoveryDecision::RecoverNow {
                reason: "pane_dead",
                attempt: 1,
                kill_existing_pane: true,
            }
        );
    }

    #[test]
    fn resolve_resume_plan_recovers_claude_and_agy_without_cross_session_collision() {
        let tmp = std::env::temp_dir().join(format!("ae-resume-tdd-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("test.db");
        let work_dir = tmp.join("workspace");
        let claude_dir = tmp.join("claude_profile");
        let agy_home = tmp.join("agy_home");
        std::fs::create_dir_all(&work_dir).unwrap();
        let mangled = mangle_claude_project_dir(&work_dir);
        let claude_proj = claude_dir.join("projects").join(&mangled);
        std::fs::create_dir_all(&claude_proj).unwrap();

        // Seed two Claude transcripts in the same workspace
        let cid_a = "aaaaaaaa-1111-4222-8333-444444444444";
        let cid_b = "bbbbbbbb-1111-4222-8333-444444444444";
        std::fs::write(
            claude_proj.join(format!("{cid_a}.jsonl")),
            "{\"type\":\"user\",\"permissionMode\":\"plan\"}\n",
        )
        .unwrap();
        std::fs::write(
            claude_proj.join(format!("{cid_b}.jsonl")),
            "{\"type\":\"user\",\"permissionMode\":\"acceptEdits\"}\n",
        )
        .unwrap();

        // Seed an AGY brain transcript
        let agy_cid = "cccccccc-1111-4222-8333-444444444444";
        let agy_logs = agy_home
            .join(".gemini")
            .join("antigravity-cli")
            .join("brain")
            .join(agy_cid)
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&agy_logs).unwrap();
        std::fs::write(agy_logs.join("transcript.jsonl"), "{}\n").unwrap();

        let store = metrodeck_store::Store::open(&db_path).unwrap();
        let mut cfg = crate::AppConfig::default();
        cfg.db_path = db_path.clone();
        cfg.enable_local_agent_exec = false;
        let state = crate::AppState::new(cfg, store);

        // Register agent A (claiming cid_a) and agent B (claiming cid_b), plus AGY agent C
        let mut spec_a = dummy_spec("claude-a", AgentRuntime::Claude, EntityStatus::Idle);
        spec_a.conversation_id = Some(cid_a.into());
        let mut spec_b = dummy_spec("claude-b", AgentRuntime::Claude, EntityStatus::Idle);
        spec_b.conversation_id = Some(cid_b.into());
        let mut spec_c = dummy_spec("agy-c", AgentRuntime::Agy, EntityStatus::Idle);
        spec_c.conversation_id = Some(agy_cid.into());
        state.store.upsert_agent_session(spec_a.clone()).unwrap();
        state.store.upsert_agent_session(spec_b.clone()).unwrap();
        state.store.upsert_agent_session(spec_c.clone()).unwrap();

        record_session_state(
            &state,
            &spec_c,
            "ae-agy-c",
            Some(&work_dir.to_string_lossy()),
            Some(agy_cid),
            None,
            Some("auto"),
            None,
        );

        let mut claude_env = BTreeMap::new();
        claude_env.insert("CLAUDE_CONFIG_DIR".into(), claude_dir.to_string_lossy().into());
        let plan_a = resolve_resume_plan(&state, &spec_a, &claude_env, Some(&work_dir.to_string_lossy()));
        assert_eq!(
            plan_a,
            ResumeLaunch::Resume {
                id: cid_a.into(),
                permission_mode: Some("plan".into()),
                agent_mode: None,
                skip_permissions: false,
                source: "session_id",
            }
        );

        let plan_b = resolve_resume_plan(&state, &spec_b, &claude_env, Some(&work_dir.to_string_lossy()));
        assert_eq!(
            plan_b,
            ResumeLaunch::Resume {
                id: cid_b.into(),
                permission_mode: Some("acceptEdits".into()),
                agent_mode: None,
                skip_permissions: false,
                source: "session_id",
            }
        );

        // A third brand-new Claude session in the same workspace MUST NOT steal cid_a or cid_b!
        let mut spec_new = dummy_spec("claude-new", AgentRuntime::Claude, EntityStatus::Idle);
        spec_new.conversation_id = None;
        let plan_new = resolve_resume_plan(&state, &spec_new, &claude_env, Some(&work_dir.to_string_lossy()));
        assert!(
            matches!(plan_new, ResumeLaunch::Fresh { session_id: Some(_) }),
            "new session must start fresh instead of stealing claimed transcripts: {plan_new:?}"
        );

        // AGY resumes its exact conversation ID with saved `auto` mode
        let mut agy_env = BTreeMap::new();
        agy_env.insert("HOME".into(), agy_home.to_string_lossy().into());
        let plan_c = resolve_resume_plan(&state, &spec_c, &agy_env, Some(&work_dir.to_string_lossy()));
        assert_eq!(
            plan_c,
            ResumeLaunch::Resume {
                id: agy_cid.into(),
                permission_mode: None,
                agent_mode: Some("auto".into()),
                skip_permissions: false,
                source: "session_id",
            }
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn api_tmux_recover_one_proxies_federated_agent_to_peer() {
        use axum::{routing::post, Router};

        let tmp = std::env::temp_dir().join(format!("ae-rec-fed-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("hub.db");
        let store = metrodeck_store::Store::open(&db_path).unwrap();
        let mut cfg = crate::AppConfig::default();
        cfg.db_path = db_path;
        cfg.credentials_dir = tmp.join("creds");
        cfg.enable_local_agent_exec = false;
        let state = crate::AppState::new(cfg, store);

        let peer_app = Router::new().route(
            "/api/v1/agents/{id}/tmux/recover",
            post(
                |AxumPath(id): AxumPath<String>, body: Option<Json<RecoverOneBody>>| async move {
                    let force = body.map(|Json(b)| b.force).unwrap_or(false);
                    Json(json!({
                        "ok": true,
                        "agent_id": id,
                        "proxied": true,
                        "force": force,
                    }))
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let peer_task = tokio::spawn(async move {
            let _ = axum::serve(listener, peer_app).await;
        });

        let remote_id = format!("agt-remote-recover-{}", uuid::Uuid::new_v4());
        let peer = crate::peer_federation::PeerDaemon {
            infra_id: "infra-peer-recover".into(),
            infra_name: "Peer Recover".into(),
            base_url: format!("http://{addr}"),
            hosts: vec!["127.0.0.1".into()],
            auth_mode: metrodeck_protocol::InfraAuthMode::Disabled,
            configured_auth_mode: metrodeck_protocol::InfraAuthMode::Disabled,
            oidc_issuer: None,
        };
        crate::peer_federation::record_remote_session_route(&remote_id, &peer);

        let res = api_tmux_recover_one(
            State(state),
            AxumPath(remote_id.clone()),
            Some(Json(RecoverOneBody { force: true })),
        )
        .await
        .expect("federated session recovery must proxy to owning peer instead of 404");

        assert_eq!(res.0["ok"], json!(true));
        assert_eq!(res.0["proxied"], json!(true));
        assert_eq!(res.0["force"], json!(true));
        assert_eq!(res.0["agent_id"], json!(remote_id));

        crate::peer_federation::forget_remote_session_route(&remote_id);
        peer_task.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn api_tmux_recover_one_recovers_acp_session_and_clears_error_status() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = std::env::temp_dir().join(format!("ae-rec-acp-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("acp.db");
        let store = metrodeck_store::Store::open(&db_path).unwrap();
        let mut cfg = crate::AppConfig::default();
        cfg.db_path = db_path;
        cfg.credentials_dir = tmp.join("creds");
        cfg.enable_local_agent_exec = false;
        let state = crate::AppState::new(cfg, store);

        let mock_bin = tmp.join("mock_acp_recover.py");
        std::fs::write(
            &mock_bin,
            r#"#!/usr/bin/env python3
import sys, json
for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    mid = msg.get("id")
    m = msg.get("method")
    if m == "initialize":
        print(json.dumps({"jsonrpc": "2.0", "id": mid, "result": {"protocolVersion": 1, "agentCapabilities": {"loadSession": True}}}), flush=True)
    elif m == "session/load":
        print(json.dumps({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": msg["params"]["sessionId"]}}), flush=True)
    elif m == "session/new":
        print(json.dumps({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "fresh-acp-cid"}}), flush=True)
    elif m == "session/close":
        print(json.dumps({"jsonrpc": "2.0", "id": mid, "result": {}}), flush=True)
"#,
        )
        .unwrap();
        let mut perms = std::fs::metadata(&mock_bin).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&mock_bin, perms).unwrap();
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;

        let agent_id = format!("agt-acp-recover-{}", uuid::Uuid::new_v4());
        let mut spec = dummy_spec(&agent_id, AgentRuntime::Agy, EntityStatus::Error);
        spec.transport = metrodeck_protocol::AgentTransport::Acp;
        spec.conversation_id = Some("existing-acp-cid".into());
        state.store.upsert_agent_session(spec.clone()).unwrap();
        state
            .store
            .upsert_entity(metrodeck_protocol::UpsertEntityRequest {
                id: Some(agent_id.clone()),
                kind: metrodeck_protocol::EntityKind::Agent,
                name: spec.name.clone(),
                status: EntityStatus::Error,
                parent_id: None,
                labels: BTreeMap::new(),
                attributes: json!({}),
            })
            .unwrap();

        let res = api_tmux_recover_one(
            State(state.clone()),
            AxumPath(agent_id.clone()),
            Some(Json(RecoverOneBody { force: true })),
        )
        .await
        .expect("ACP recovery must succeed without spawning tmux");

        assert_eq!(res.0["ok"], json!(true));
        assert_eq!(res.0["transport"], json!("acp"));
        assert_eq!(res.0["recovered"], json!(true));
        assert_eq!(res.0["conversation_id"], json!("existing-acp-cid"));

        let healed = state.store.get_agent_session(&agent_id).unwrap();
        assert_eq!(
            healed.status,
            EntityStatus::Idle,
            "manual recovery must reset Error/Degraded status back to Idle in SQLite"
        );
        let healed_entity = state.store.get_entity(&agent_id).unwrap();
        assert_eq!(healed_entity.status, EntityStatus::Idle);
        let snap = state
            .acp
            .live_snapshot(&agent_id)
            .await
            .expect("recovered ACP child should be live");
        assert_eq!(snap.status, Some(EntityStatus::Idle));

        state.acp.close_session(&agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn clear_recovered_error_status_heals_degraded_and_error_only() {
        let tmp = std::env::temp_dir().join(format!("ae-rec-heal-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("heal.db");
        let store = metrodeck_store::Store::open(&db_path).unwrap();
        let mut cfg = crate::AppConfig::default();
        cfg.db_path = db_path;
        cfg.credentials_dir = tmp.join("creds");
        cfg.enable_local_agent_exec = false;
        let state = crate::AppState::new(cfg, store);

        let spec = dummy_spec("agt-degraded", AgentRuntime::Claude, EntityStatus::Degraded);
        state.store.upsert_agent_session(spec.clone()).unwrap();
        state
            .store
            .upsert_entity(metrodeck_protocol::UpsertEntityRequest {
                id: Some(spec.entity_id.clone()),
                kind: metrodeck_protocol::EntityKind::Agent,
                name: spec.name.clone(),
                status: EntityStatus::Degraded,
                parent_id: None,
                labels: BTreeMap::new(),
                attributes: json!({}),
            })
            .unwrap();

        clear_recovered_error_status(
            &state,
            &spec.entity_id,
            spec.project_id.clone(),
            EntityStatus::Degraded,
            "manual_recovery",
            "tmux",
        );

        assert_eq!(
            state.store.get_agent_session(&spec.entity_id).unwrap().status,
            EntityStatus::Idle
        );
        assert_eq!(
            state.store.get_entity(&spec.entity_id).unwrap().status,
            EntityStatus::Idle
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn unchanged_idle_tmux_session_skips_redundant_capture_and_harvest() {
        let mut spec = dummy_spec("agt-idle", AgentRuntime::Claude, EntityStatus::Idle);
        spec.conversation_id = Some("conv-123".into());
        let pane = LivePaneSnapshot {
            pane_pid: 1234,
            pane_dead: false,
            current_command: "claude".into(),
            attached: 0,
            activity_secs: 1_700_000_100,
            is_unauth_shell: false,
        };

        // First observation (no cached timestamp) must still run harvest + reconcile.
        assert!(!should_skip_unchanged_idle_tmux_work(
            &spec,
            None,
            Some(&pane),
            None
        ));
        // Unchanged activity_secs on an idle session with persisted conversation_id skips work.
        assert!(should_skip_unchanged_idle_tmux_work(
            &spec,
            None,
            Some(&pane),
            Some(1_700_000_100)
        ));
        // Any new tmux pane activity immediately wakes harvest + reconcile.
        assert!(!should_skip_unchanged_idle_tmux_work(
            &spec,
            None,
            Some(&pane),
            Some(1_700_000_090)
        ));
        // Missing conversation_id must still harvest even when idle.
        spec.conversation_id = None;
        assert!(!should_skip_unchanged_idle_tmux_work(
            &spec,
            None,
            Some(&pane),
            Some(1_700_000_100)
        ));
        // Working sessions never skip reconcile.
        spec.conversation_id = Some("conv-123".into());
        spec.status = EntityStatus::Working;
        assert!(!should_skip_unchanged_idle_tmux_work(
            &spec,
            None,
            Some(&pane),
            Some(1_700_000_100)
        ));
    }

    #[test]
    fn recovery_rejects_path_traversal_conversation_ids() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-recovery-cid-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        for bad in ["", ".", "..", "../secret", r"..\secret", "a/b", "cid\0x"] {
            assert!(claude_transcript_path(&tmp, None, bad).is_none());
            assert!(!agy_conversation_exists(&tmp, bad));
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
