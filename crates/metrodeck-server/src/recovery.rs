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
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use metrodeck_protocol::{AgentRuntime, AgentSessionSpec, EntityStatus};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::process::Command;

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
    Ok(())
}

/// Mutate and atomically persist the recovery manifest.
pub fn update_manifest<F>(state: &AppState, mutate: F)
where
    F: FnOnce(&mut RecoveryManifest),
{
    let _guard = manifest_mutex().lock().ok();
    let path = manifest_path(state);
    let mut manifest = load_manifest_from(&path);
    mutate(&mut manifest);
    manifest.updated_at = now_secs();
    if let Err(err) = save_manifest_atomic(&path, &manifest) {
        tracing::warn!(error = %err, path = %path.display(), "failed to save tmux recovery manifest");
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
    let rt_str = runtime_key(&spec.runtime);
    update_manifest(state, |m| {
        if let Some(existing) = m.entries.iter_mut().find(|e| e.agent_id == spec.entity_id) {
            existing.tmux_name = tmux_name.to_string();
            existing.project_id = spec.project_id.clone();
            existing.runtime = rt_str;
            existing.integration_id = spec.integration_id.clone();
            if let Some(c) = cwd.filter(|s| !s.trim().is_empty()) {
                existing.cwd = Some(c.to_string());
            }
            if let Some(cid) = conversation_id.filter(|s| !s.trim().is_empty()) {
                existing.conversation_id = Some(cid.to_string());
            } else if let Some(cid) = spec.conversation_id.as_deref().filter(|s| !s.trim().is_empty()) {
                existing.conversation_id = Some(cid.to_string());
            }
            if let Some(pm) = permission_mode {
                existing.permission_mode = Some(pm.to_string());
                if pm == "bypassPermissions" {
                    existing.skip_permissions = true;
                }
            }
            if let Some(am) = agent_mode {
                existing.agent_mode = Some(am.to_string());
            }
            existing.last_active_at = now;
            existing.reaped_at = reaped_at;
            existing.explicitly_closed = false;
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
            });
        }
    });
}

/// Remove an explicitly shut-down agent from the recovery manifest (never deletes transcripts!).
pub fn forget_session(state: &AppState, agent_id: &str) {
    update_manifest(state, |m| {
        m.entries.retain(|e| e.agent_id != agent_id);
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
    if conv_id.trim().is_empty() || conv_id.contains('/') {
        return None;
    }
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

    let mut f = std::fs::File::open(transcript).ok()?;
    let len = f.metadata().ok()?.len();
    if len > TAIL {
        f.seek(SeekFrom::Start(len - TAIL)).ok()?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).ok()?;
        if let Some(m) = find_last(&String::from_utf8_lossy(&buf)) {
            return Some(m);
        }
        if len > MAX_FULL {
            return None;
        }
        f.seek(SeekFrom::Start(0)).ok()?;
    }
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    find_last(&String::from_utf8_lossy(&buf))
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
    if conv_id.trim().is_empty() || conv_id.contains('/') {
        return false;
    }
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
    let out = Command::new("tmux")
        .args(["list-panes", "-t", &format!("={sess_name}"), "-F", "#{pane_pid}"])
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let root_pids: Vec<u32> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.trim().parse::<u32>().ok())
        .collect();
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
            if let Some(cid) = id.filter(|s| !s.is_empty()) {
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
// Background Supervisor: Live Metadata Harvester + Idle Tmux Reaper
// -----------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct LiveTmuxInfo {
    attached: u32,
    activity_secs: u64,
}

async fn list_live_tmux_sessions() -> HashMap<String, LiveTmuxInfo> {
    let mut map = HashMap::new();
    let Ok(out) = Command::new("tmux")
        .args([
            "list-sessions",
            "-F",
            "#{session_name}\t#{session_attached}\t#{session_activity}",
        ])
        .output()
        .await
    else {
        return map;
    };
    if !out.status.success() {
        return map;
    }
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let mut parts = line.split('\t');
        let Some(name) = parts.next().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let attached = parts
            .next()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(0);
        let activity_secs = parts
            .next()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        map.insert(
            name.to_string(),
            LiveTmuxInfo {
                attached,
                activity_secs,
            },
        );
    }
    map
}

fn idle_reap_timeout_secs() -> u64 {
    std::env::var("AE_TMUX_IDLE_REAP_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_IDLE_REAP_SECS)
}

/// Harvest live conversation IDs & modes from a running tmux session and persist them to
/// SQLite + `tmux-recovery.json`.
pub async fn harvest_live_session(state: &AppState, spec: &AgentSessionSpec, sess_name: &str) {
    let Ok((_, env_map)) = state
        .integrations
        .resolve_local_exec_env(&spec.runtime, spec.integration_id.as_deref())
    else {
        return;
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
            if let Some(claude_dir) = env_map.get("CLAUDE_CONFIG_DIR") {
                if conv_id.is_none() {
                    conv_id = crate::transcript::discover_conversation_id_for_agent(
                        state, spec, &env_map,
                    );
                }
                if let Some(ref cid) = conv_id {
                    if let Some(path) =
                        claude_transcript_path(Path::new(claude_dir), cwd.as_deref().map(Path::new), cid)
                    {
                        permission_mode = read_claude_last_permission_mode(&path);
                    }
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
        let _ = Command::new("tmux")
            .args([
                "set-environment",
                "-t",
                &format!("={sess_name}"),
                "AE_CONVERSATION_ID",
                cid,
            ])
            .output()
            .await;
    }

    record_session_state(
        state,
        spec,
        sess_name,
        cwd.as_deref(),
        conv_id.as_deref(),
        permission_mode.as_deref(),
        agent_mode.as_deref(),
        None,
    );
}

/// Spawn the background tmux recovery supervisor:
/// 1. Periodically harvests live AGY/Claude conversation IDs and permission/agent modes so a
///    sudden crash, `tmux kill-server`, or WSL reboot never loses session state.
/// 2. Cleanly reaps idle, unattached `ae-*` tmux sessions after `AE_TMUX_IDLE_REAP_SECS`
///    (default 30m) into dormant state; they rebuild automatically with full transcripts on next use.
pub fn spawn_tmux_recovery_supervisor(state: AppState) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(SUPERVISOR_TICK_SECS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Let daemon finish booting before first tick
        interval.tick().await;

        loop {
            interval.tick().await;
            run_supervisor_pass(&state).await;
        }
    });
}

async fn run_supervisor_pass(state: &AppState) {
    let live_map = list_live_tmux_sessions().await;
    let Ok(sessions) = state.store.list_agent_sessions() else {
        return;
    };

    let reap_secs = idle_reap_timeout_secs();
    let now = now_secs();

    for mut spec in sessions {
        let sess_name = crate::tmux::tmux_session_name(&spec.entity_id, spec.clawtree_session.as_deref());
        let live_opt = live_map.get(&sess_name);

        if live_opt.is_some() {
            // Always harvest latest conversation ID & mode while tmux is alive.
            harvest_live_session(state, &spec, &sess_name).await;
        }

        // Reconcile live tmux sessions (including `Idle` sessions that woke up reactively or
        // survived a daemon restart) and self-heal stale `Working` / `WaitingOnSubagents` /
        // `NeedsInput` sessions even if their tmux session already exited/became dormant.
        if live_opt.is_some()
            || matches!(
                spec.status,
                EntityStatus::Working | EntityStatus::WaitingOnSubagents | EntityStatus::NeedsInput
            )
        {
            spec.status = crate::engine::reconcile_working_status_from_tmux(state, &spec).await;
        }

        let Some(live) = live_opt else {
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
                let kill_ok = Command::new("tmux")
                    .args(["kill-session", "-t", &format!("={sess_name}")])
                    .output()
                    .await
                    .map(|o| o.status.success())
                    .unwrap_or(false);
                if kill_ok {
                    tracing::info!(
                        agent_id = %spec.entity_id,
                        tmux_session = %sess_name,
                        idle_secs = now.saturating_sub(last_seen),
                        "reaped idle unattached tmux session to dormant state (transcript preserved for recovery)"
                    );
                    update_manifest(state, |m| {
                        if let Some(e) = m.entries.iter_mut().find(|e| e.agent_id == spec.entity_id)
                        {
                            e.reaped_at = Some(now);
                        }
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
        if let Some(ref pid) = q.project_id {
            if spec.project_id.as_deref() != Some(pid.as_str()) {
                continue;
            }
        }
        let sess_name = crate::tmux::tmux_session_name(&spec.entity_id, spec.clawtree_session.as_deref());
        let live = live_map.get(&sess_name);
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

        let tmux_alive = live.is_some();
        let reaped_at = entry
            .and_then(|e| e.reaped_at)
            .and_then(|ts| DateTime::<Utc>::from_timestamp(ts as i64, 0));

        rows.push(SessionRecoveryStatus {
            agent_id: spec.entity_id,
            name: spec.name,
            runtime: spec.runtime,
            project_id: spec.project_id,
            tmux_session: sess_name,
            tmux_alive,
            attached_clients: live.map(|l| l.attached).unwrap_or(0),
            dormant: !tmux_alive && reaped_at.is_some(),
            recoverable: !tmux_alive,
            conversation_id: conv_id,
            resume_source,
            mode,
            reaped_at,
        });
    }

    let dead_count = rows.iter().filter(|r| !r.tmux_alive).count();
    Ok(Json(json!({
        "ok": true,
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

/// `POST /api/v1/agents/{id}/tmux/recover` — rebuild a dead/dormant (or force-restarted) tmux
/// session with its full conversation transcript and saved permission/agent mode.
pub async fn api_tmux_recover_one(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    body: Option<Json<RecoverOneBody>>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let force = body.map(|Json(b)| b.force).unwrap_or(false);
    let spec = state
        .store
        .get_agent_session(&id)
        .map_err(|e| (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": e.to_string() }))))?;
    let sess_name = crate::tmux::tmux_session_name(&id, spec.clawtree_session.as_deref());

    if force {
        // Harvest latest conversation_id & mode BEFORE killing so rebuild preserves everything.
        harvest_live_session(&state, &spec, &sess_name).await;
        let _ = Command::new("tmux")
            .args(["kill-session", "-t", &format!("={sess_name}")])
            .output()
            .await;
    }

    match crate::tmux::ensure_tmux_session_detailed(&state, &id).await {
        Ok(res) => Ok(Json(json!({
            "ok": true,
            "agent_id": id,
            "tmux_session": res.session_name,
            "created": res.created,
            "recovered": res.recovered,
            "conversation_id": res.conversation_id,
            "resume_source": res.resume_source,
            "mode": res.mode,
            "attach_command": format!("tmux attach -t {}", res.session_name),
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
        if let Some(ref pid) = project_filter {
            if spec.project_id.as_deref() != Some(pid.as_str()) {
                continue;
            }
        }
        let sess_name = crate::tmux::tmux_session_name(&spec.entity_id, spec.clawtree_session.as_deref());
        if live_map.contains_key(&sess_name) {
            skipped_live += 1;
            continue;
        }
        match crate::tmux::ensure_tmux_session_detailed(&state, &spec.entity_id).await {
            Ok(res) => recovered.push(json!({
                "agent_id": spec.entity_id,
                "tmux_session": res.session_name,
                "recovered": res.recovered,
                "conversation_id": res.conversation_id,
                "resume_source": res.resume_source,
                "mode": res.mode,
            })),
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
        let _ = std::fs::remove_dir_all(&dir);
    }
}
