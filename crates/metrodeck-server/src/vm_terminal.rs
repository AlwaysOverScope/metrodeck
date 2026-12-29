//! Persistent interactive VM / Host terminal sessions over WebSocket + PTY.
//!
//! Lets operators open one or more interactive shell terminals into the VMs, containers,
//! SSH hosts, Proxmox guests, DigitalOcean/Cloud VMs, or local workspace that a project uses.
//!
//! Terminals are held alive by `VmTerminalManager` on `AppState` with a 128 KiB ring-buffer
//! scrollback and broadcast channel so switching views, splitting panes, or reconnecting
//! never drops live SSH sessions or running processes.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use metrodeck_protocol::{
    CreateVmTerminalRequest, HostProviderKind, HostSpec, Project, ProjectResourceKind,
    ProjectVmRelation, ProjectVmTarget, VmTerminalSession, VmTerminalStatus, VmTerminalTransport,
};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::{Extension, Json};
use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::state::AppState;

pub const LOCAL_WORKSPACE_HOST_ID: &str = "local-workspace";
pub const WINDOWS_HOST_ID: &str = "windows-host";
pub const WSL_HOST_PREFIX: &str = "wsl:";
const PEER_TERMINAL_PREFIX: &str = "peer__";
const MAX_SCROLLBACK_BYTES: usize = 128 * 1024;
const MAX_PEER_TERMINAL_ROUTES: usize = 2048;
const MAX_TERMINALS_PER_PEER: usize = 256;
const MAX_PEER_TERMINALS_CONCURRENCY: usize = 8;
const MAX_PEER_TERMINALS_LAST_KNOWN_ENTRIES: usize = 256;
const MAX_ATTACHED_FRAME_BYTES: usize = 64 * 1024;
const PERSISTED_VM_TERMINALS_SETTING_KEY: &str = "persisted_vm_terminals";
const VM_TERMINAL_TMUX_PREFIX: &str = "ae-term-";

/// Persisted regular terminal metadata & launch recipe stored in SQLite so terminals survive
/// daemon restarts, updates, and reboots (reattaching to live detached `tmux` sessions on Unix
/// or cleanly respawning in the same project/cwd on Windows/reboot).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedVmTerminalRecord {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub host_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_target: Option<String>,
    pub cols: u16,
    pub rows: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tmux_session: Option<String>,
    pub created_at: chrono::DateTime<Utc>,
}

fn vm_terminal_tmux_session_name(term_id: &str) -> String {
    let clean: String = term_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(48)
        .collect();
    format!("{VM_TERMINAL_TMUX_PREFIX}{clean}")
}

#[cfg(unix)]
fn tmux_available_for_vm_terminals() -> bool {
    if std::env::var("METRODECK_DISABLE_TMUX_VM_TERMINALS")
        .ok()
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
    {
        return false;
    }
    static HAS_TMUX: OnceLock<bool> = OnceLock::new();
    *HAS_TMUX.get_or_init(|| {
        std::process::Command::new("tmux")
            .arg("-V")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    })
}

#[cfg(not(unix))]
fn tmux_available_for_vm_terminals() -> bool {
    false
}

#[cfg(unix)]
fn vm_tmux_std_command() -> std::process::Command {
    let mut cmd = std::process::Command::new("tmux");
    if let Some(sock) = crate::tmux::tmux_socket_name() {
        cmd.args(["-L", &sock]);
    }
    cmd
}

#[cfg(unix)]
fn tmux_session_exists_sync(session_name: &str) -> bool {
    vm_tmux_std_command()
        .args(["has-session", "-t", &format!("={session_name}")])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn tmux_session_exists_sync(_session_name: &str) -> bool {
    false
}

#[cfg(unix)]
fn kill_tmux_session_sync(session_name: &str) {
    let _ = vm_tmux_std_command()
        .args(["kill-session", "-t", &format!("={session_name}")])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

#[cfg(not(unix))]
fn kill_tmux_session_sync(_session_name: &str) {}

#[cfg(unix)]
fn capture_tmux_scrollback_sync(session_name: &str) -> Vec<u8> {
    let Ok(out) = vm_tmux_std_command()
        .args(["capture-pane", "-p", "-e", "-S", "-2000", "-t", &format!("={session_name}")])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    // Trim trailing empty lines and normalize LF -> CRLF for xterm.js replay
    let text = String::from_utf8_lossy(&out.stdout);
    let trimmed = text.trim_end_matches('\n');
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut normalized = trimmed.replace('\n', "\r\n");
    normalized.push_str("\r\n");
    normalized.into_bytes()
}

#[cfg(not(unix))]
fn capture_tmux_scrollback_sync(_session_name: &str) -> Vec<u8> {
    Vec::new()
}

#[cfg(unix)]
fn ensure_detached_tmux_terminal(
    session_name: &str,
    cols: u16,
    rows: u16,
    inner_cmd: &CommandBuilder,
) -> Result<(CommandBuilder, bool), String> {
    let already_alive = tmux_session_exists_sync(session_name);
    if !already_alive {
        let mut create = vm_tmux_std_command();
        create.env_remove("TMUX");
        create.args([
            "new-session",
            "-d",
            "-s",
            session_name,
            "-x",
            &cols.to_string(),
            "-y",
            &rows.to_string(),
        ]);
        if let Some(cwd) = inner_cmd.get_cwd() {
            if Path::new(cwd).is_dir() {
                create.arg("-c").arg(cwd);
            }
        }
        for (k, v) in inner_cmd.iter_extra_env_as_str() {
            if k.eq_ignore_ascii_case("TERM") || k.eq_ignore_ascii_case("TMUX") {
                continue;
            }
            create.arg("-e").arg(format!("{k}={v}"));
        }
        let argv = inner_cmd.get_argv();
        if !argv.is_empty() {
            create.arg("--");
            for a in argv {
                create.arg(a);
            }
        }
        let status = create
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .output()
            .map_err(|e| format!("failed to launch tmux terminal session '{session_name}': {e}"))?;
        if !status.status.success() {
            let err = String::from_utf8_lossy(&status.stderr).trim().to_string();
            return Err(format!(
                "tmux new-session '{session_name}' failed: {}",
                if err.is_empty() { "unknown error" } else { &err }
            ));
        }
        // Keep regular terminal UX clean and identical to a native shell (no tmux status bar).
        let target = format!("={session_name}");
        for opts in [
            ["set-option", "-t", target.as_str(), "status", "off"],
            ["set-option", "-t", target.as_str(), "history-limit", "20000"],
            ["set-option", "-t", target.as_str(), "remain-on-exit", "off"],
        ] {
            let _ = vm_tmux_std_command()
                .args(opts)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }

    let mut attach = CommandBuilder::new("tmux");
    if let Some(sock) = crate::tmux::tmux_socket_name() {
        attach.args(["-L", &sock]);
    }
    attach.args(["attach-session", "-t", &format!("={session_name}")]);
    attach.env("TERM", "xterm-256color");
    attach.env("COLORTERM", "truecolor");
    attach.env_remove("TMUX");
    Ok((attach, already_alive))
}

fn load_persisted_terminals(state: &AppState) -> Vec<PersistedVmTerminalRecord> {
    state
        .store
        .get_system_setting::<Vec<PersistedVmTerminalRecord>>(PERSISTED_VM_TERMINALS_SETTING_KEY)
        .ok()
        .flatten()
        .unwrap_or_default()
}

fn upsert_persisted_terminal(state: &AppState, rec: PersistedVmTerminalRecord) {
    let mut list = load_persisted_terminals(state);
    if let Some(existing) = list.iter_mut().find(|r| r.id == rec.id) {
        *existing = rec;
    } else {
        list.push(rec);
    }
    let _ = state
        .store
        .set_system_setting(PERSISTED_VM_TERMINALS_SETTING_KEY, &list);
}

fn remove_persisted_terminal(state: &AppState, id: &str) -> Option<PersistedVmTerminalRecord> {
    let mut list = load_persisted_terminals(state);
    let pos = list.iter().position(|r| r.id == id)?;
    let removed = list.remove(pos);
    let _ = state
        .store
        .set_system_setting(PERSISTED_VM_TERMINALS_SETTING_KEY, &list);
    Some(removed)
}

fn remove_persisted_terminals_for_project(
    state: &AppState,
    project_id: &str,
) -> Vec<PersistedVmTerminalRecord> {
    let mut list = load_persisted_terminals(state);
    let mut removed = Vec::new();
    list.retain(|r| {
        if r.project_id.as_deref() == Some(project_id) {
            removed.push(r.clone());
            false
        } else {
            true
        }
    });
    if !removed.is_empty() {
        let _ = state
            .store
            .set_system_setting(PERSISTED_VM_TERMINALS_SETTING_KEY, &list);
    }
    removed
}

pub(crate) fn validate_remote_terminal_id(remote_term_id: &str) -> bool {
    !remote_term_id.is_empty()
        && remote_term_id.len() <= 128
        && !remote_term_id.contains("__")
        && !remote_term_id.starts_with(PEER_TERMINAL_PREFIX)
        && remote_term_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

fn validate_peer_infra_id(infra_id: &str) -> bool {
    !infra_id.is_empty()
        && infra_id.len() <= 128
        && !infra_id.contains("__")
        && infra_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

pub(crate) fn encode_peer_terminal_id(infra_id: &str, remote_term_id: &str) -> String {
    format!("{PEER_TERMINAL_PREFIX}{infra_id}__{remote_term_id}")
}

fn parse_peer_terminal_id(id: &str) -> Option<(String, String)> {
    let rest = id.strip_prefix(PEER_TERMINAL_PREFIX)?;
    // Security (PR242-R7-H2): Reject ambiguous multi-`__` IDs by using `split_once("__")`
    // and disallowing `__` in BOTH `infra_id` and `remote_id`.
    let (infra_id, remote_id) = rest.split_once("__")?;
    if validate_peer_infra_id(infra_id) && validate_remote_terminal_id(remote_id) {
        Some((infra_id.to_string(), remote_id.to_string()))
    } else {
        None
    }
}

pub(crate) fn rewrite_peer_terminal_meta(
    mut term: VmTerminalSession,
    peer_infra_id: &str,
    peer_infra_name: &str,
) -> VmTerminalSession {
    let remote_id = term.id.clone();
    term.id = encode_peer_terminal_id(peer_infra_id, &remote_id);
    term.host_id = peer_infra_id.to_string();
    term.host_name = peer_infra_name.to_string();
    if let Some(ref cwd) = term.cwd {
        term.target_summary = format!("{peer_infra_name} · {cwd}");
    } else {
        term.target_summary = format!("{peer_infra_name} (Peer Daemon)");
    }
    term
}

fn is_local_terminal_host_id(host_id: &str) -> bool {
    let trimmed = host_id.trim();
    trimmed.is_empty()
        || trimmed == "local-default"
        || trimmed == "local-pc"
        || trimmed == LOCAL_WORKSPACE_HOST_ID
        || trimmed == WINDOWS_HOST_ID
        || trimmed.starts_with(WSL_HOST_PREFIX)
        || trimmed.to_ascii_lowercase().starts_with("wsl-")
}

fn looks_like_windows_drive_path(path: &str) -> bool {
    let b = path.trim().as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':') || path.trim().starts_with(r"\\")
}

enum PtyTermCtrl {
    Input(Vec<u8>),
    Resize(u16, u16),
    Detach,
}

enum VmTerminalBackend {
    LocalPty {
        master: Mutex<Box<dyn MasterPty + Send>>,
        writer: Mutex<Box<dyn Write + Send>>,
        killer: Mutex<Option<Box<dyn ChildKiller + Send + Sync>>>,
        tmux_session: Option<String>,
    },
    MetroDeckPty {
        session_id: String,
        ctrl_tx: tokio::sync::mpsc::UnboundedSender<PtyTermCtrl>,
    },
}

struct LiveVmTerminal {
    meta: Mutex<VmTerminalSession>,
    backend: VmTerminalBackend,
    scrollback: Mutex<VecDeque<u8>>,
    tx: broadcast::Sender<Vec<u8>>,
}

impl LiveVmTerminal {
    fn snapshot_meta(&self) -> VmTerminalSession {
        self.meta.lock().unwrap().clone()
    }

    fn snapshot_scrollback(&self) -> Vec<u8> {
        let guard = self.scrollback.lock().unwrap();
        guard.iter().copied().collect()
    }

    fn push_output(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        {
            let mut sb = self.scrollback.lock().unwrap();
            if bytes.len() >= MAX_SCROLLBACK_BYTES {
                sb.clear();
                sb.extend(&bytes[bytes.len() - MAX_SCROLLBACK_BYTES..]);
            } else {
                let overflow = (sb.len() + bytes.len()).saturating_sub(MAX_SCROLLBACK_BYTES);
                if overflow > 0 {
                    sb.drain(..overflow);
                }
                sb.extend(bytes);
            }
        }
        let _ = self.tx.send(bytes.to_vec());
    }

    fn write_input(&self, bytes: &[u8]) {
        match &self.backend {
            VmTerminalBackend::LocalPty { writer, .. } => {
                if let Ok(mut w) = writer.lock() {
                    let _ = w.write_all(bytes);
                    let _ = w.flush();
                }
            }
            VmTerminalBackend::MetroDeckPty { ctrl_tx, .. } => {
                let _ = ctrl_tx.send(PtyTermCtrl::Input(bytes.to_vec()));
            }
        }
    }

    fn resize(&self, cols: u16, rows: u16) {
        let c = cols.clamp(30, 400);
        let r = rows.clamp(10, 200);
        if let Ok(mut m) = self.meta.lock() {
            if m.cols == c && m.rows == r {
                return;
            }
            m.cols = c;
            m.rows = r;
        }
        match &self.backend {
            VmTerminalBackend::LocalPty { master, .. } => {
                if let Ok(master) = master.lock() {
                    let _ = master.resize(PtySize {
                        rows: r,
                        cols: c,
                        pixel_width: 0,
                        pixel_height: 0,
                    });
                }
            }
            VmTerminalBackend::MetroDeckPty { ctrl_tx, .. } => {
                let _ = ctrl_tx.send(PtyTermCtrl::Resize(c, r));
            }
        }
    }

    fn detach_for_shutdown(&self) {
        if let VmTerminalBackend::MetroDeckPty { ctrl_tx, .. } = &self.backend {
            let _ = ctrl_tx.send(PtyTermCtrl::Detach);
        }
    }

    fn clear_local_killer(&self) {
        if let VmTerminalBackend::LocalPty { killer, .. } = &self.backend {
            if let Ok(mut k) = killer.lock() {
                *k = None;
            }
        }
    }

    fn kill(&self) {
        match &self.backend {
            VmTerminalBackend::LocalPty {
                killer,
                tmux_session,
                ..
            } => {
                if let Ok(mut k) = killer.lock() {
                    if let Some(mut killer) = k.take() {
                        let _ = killer.kill();
                    }
                }
                if let Some(ts) = tmux_session {
                    kill_tmux_session_sync(ts);
                }
            }
            VmTerminalBackend::MetroDeckPty {
                session_id,
                ctrl_tx,
            } => {
                let _ = ctrl_tx.send(PtyTermCtrl::Detach);
                let sid = session_id.clone();
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(async move {
                        let _ = crate::pty_backend::PtyPool::global().kill(&sid).await;
                    });
                }
            }
        }
    }
}

/// Server-side registry of live persistent VM/Host PTY terminal sessions.
#[derive(Clone, Default)]
pub struct VmTerminalManager {
    sessions: Arc<Mutex<HashMap<String, Arc<LiveVmTerminal>>>>,
    /// Hub-side route map `hub_term_id -> (infra_id, remote_term_id)` (PR242-R7-H2) so peer
    /// terminal routing never relies on ambiguous delimiter splitting and blocks cross-peer hijacks.
    peer_routes: Arc<Mutex<HashMap<String, (String, String)>>>,
    shutting_down: Arc<AtomicBool>,
}

impl VmTerminalManager {
    pub fn new() -> Self {
        Self {
            sessions: Arc::new(Mutex::new(HashMap::new())),
            peer_routes: Arc::new(Mutex::new(HashMap::new())),
            shutting_down: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(crate) fn record_peer_route(
        &self,
        hub_term_id: &str,
        infra_id: &str,
        remote_term_id: &str,
    ) -> bool {
        if !validate_remote_terminal_id(remote_term_id)
            || infra_id.trim().is_empty()
            || infra_id.len() > 128
            || infra_id
                .chars()
                .any(|c| matches!(c, '/' | '\\' | '?' | '#' | '%') || c.is_control() || c.is_whitespace())
        {
            return false;
        }
        let mut map = self
            .peer_routes
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((existing_infra, _)) = map.get(hub_term_id) {
            if existing_infra != infra_id {
                return false;
            }
        }
        if map.len() >= MAX_PEER_TERMINAL_ROUTES && !map.contains_key(hub_term_id) {
            // Evict a batch of entries to keep memory strictly bounded.
            let drop_keys: Vec<String> = map.keys().take(MAX_PEER_TERMINAL_ROUTES / 4).cloned().collect();
            for k in drop_keys {
                map.remove(&k);
            }
        }
        map.insert(
            hub_term_id.to_string(),
            (infra_id.to_string(), remote_term_id.to_string()),
        );
        true
    }

    pub(crate) fn resolve_peer_route(&self, hub_term_id: &str) -> Option<(String, String)> {
        if let Ok(map) = self.peer_routes.lock() {
            if let Some(route) = map.get(hub_term_id) {
                return Some(route.clone());
            }
        }
        parse_peer_terminal_id(hub_term_id)
    }

    pub(crate) fn remove_peer_route(&self, hub_term_id: &str) {
        if let Ok(mut map) = self.peer_routes.lock() {
            map.remove(hub_term_id);
        }
    }

    /// Signal graceful daemon shutdown so detaching `metrodeck-pty` / `tmux` clients never mark
    /// persisted terminals as exited or wipe them from SQLite.
    pub fn begin_shutdown(&self) {
        self.shutting_down.store(true, Ordering::Release);
        if let Ok(guard) = self.sessions.lock() {
            for live in guard.values() {
                live.detach_for_shutdown();
            }
        }
    }

    pub fn list(&self, project_id: Option<&str>) -> Vec<VmTerminalSession> {
        let guard = self.sessions.lock().unwrap();
        let mut out: Vec<VmTerminalSession> = guard
            .values()
            .map(|live| live.snapshot_meta())
            .filter(|s| match project_id {
                Some(pid) if !pid.trim().is_empty() => s.project_id.as_deref() == Some(pid),
                _ => true,
            })
            .collect();
        out.sort_by_key(|s| s.created_at);
        out
    }

    fn get(&self, id: &str) -> Option<Arc<LiveVmTerminal>> {
        self.sessions.lock().unwrap().get(id).cloned()
    }

    pub fn close(&self, id: &str) -> bool {
        let removed = self.sessions.lock().unwrap().remove(id);
        if let Some(live) = removed {
            live.kill();
            true
        } else {
            false
        }
    }

    /// Close & kill a terminal session AND delete its persisted SQLite record + persistent PTY/tmux session.
    pub fn close_with_store(&self, state: &AppState, id: &str) -> bool {
        let removed_live = self.close(id);
        let removed_persisted = remove_persisted_terminal(state, id);
        if let Some(ref rec) = removed_persisted {
            if let Some(ref ts) = rec.tmux_session {
                kill_tmux_session_sync(ts);
                if crate::pty_backend::is_pty_enabled_or_running() {
                    let sid = ts.clone();
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        handle.spawn(async move {
                            let _ = crate::pty_backend::PtyPool::global().kill(&sid).await;
                        });
                    }
                }
            }
        }
        removed_live || removed_persisted.is_some()
    }

    /// Close & kill every live VM/SSH terminal session belonging to `project_id`.
    /// Returns the IDs of all closed terminal sessions.
    pub fn close_for_project(&self, project_id: &str) -> Vec<String> {
        let removed: Vec<(String, Arc<LiveVmTerminal>)> = {
            let mut map = self.sessions.lock().unwrap();
            let matching_ids: Vec<String> = map
                .iter()
                .filter_map(|(id, live)| {
                    let meta = live.meta.lock().unwrap();
                    if meta.project_id.as_deref() == Some(project_id) {
                        Some(id.clone())
                    } else {
                        None
                    }
                })
                .collect();
            matching_ids
                .into_iter()
                .filter_map(|id| map.remove(&id).map(|live| (id, live)))
                .collect()
        };
        let mut closed_ids = Vec::with_capacity(removed.len());
        for (id, live) in removed {
            live.kill();
            closed_ids.push(id);
        }
        closed_ids
    }

    /// Close & kill every terminal for `project_id` AND clear their persisted SQLite records.
    pub fn close_for_project_with_store(&self, state: &AppState, project_id: &str) -> Vec<String> {
        let mut closed = self.close_for_project(project_id);
        for rec in remove_persisted_terminals_for_project(state, project_id) {
            if let Some(ref ts) = rec.tmux_session {
                kill_tmux_session_sync(ts);
                if crate::pty_backend::is_pty_enabled_or_running() {
                    let sid = ts.clone();
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        handle.spawn(async move {
                            let _ = crate::pty_backend::PtyPool::global().kill(&sid).await;
                        });
                    }
                }
            }
            if !closed.iter().any(|id| id == &rec.id) {
                closed.push(rec.id);
            }
        }
        closed
    }

    /// Restore all persisted regular terminal sessions after daemon startup/restart.
    /// Reattaches directly to surviving detached `tmux` sessions on Unix (preserving running
    /// commands, scrollback, and cwd) or cleanly respawns with the exact same `id`, `label`,
    /// `project_id`, and `cwd` on Windows / after full host reboot.
    pub async fn restore_persisted_terminals(&self, state: &AppState) -> usize {
        let saved = load_persisted_terminals(state);
        if saved.is_empty() {
            return 0;
        }
        let mut restored = 0usize;
        for rec in saved {
            if self.get(&rec.id).is_some() {
                continue;
            }
            // Skip terminals whose parent project no longer exists.
            if let Some(ref pid) = rec.project_id {
                if state.store.get_project(pid).is_err() {
                    let _ = remove_persisted_terminal(state, &rec.id);
                    if let Some(ref ts) = rec.tmux_session {
                        kill_tmux_session_sync(ts);
                    }
                    continue;
                }
            }
            let req = CreateVmTerminalRequest {
                project_id: rec.project_id.clone(),
                host_id: Some(rec.host_id.clone()),
                sandbox_id: rec.sandbox_id.clone(),
                label: Some(rec.label.clone()),
                cwd: rec.cwd.clone(),
                ssh_target: rec.ssh_target.clone(),
                save_ssh_target: false,
                cols: Some(rec.cols),
                rows: Some(rec.rows),
            };
            match self
                .create_inner(
                    state,
                    req,
                    Some(rec.id.clone()),
                    Some(rec.created_at),
                    rec.tmux_session.clone(),
                )
                .await
            {
                Ok(_) => restored += 1,
                Err(e) => {
                    tracing::warn!(
                        terminal_id = %rec.id,
                        host_id = %rec.host_id,
                        error = %e,
                        "failed to restore persisted terminal session on startup"
                    );
                }
            }
        }
        if restored > 0 {
            tracing::info!(
                restored,
                "restored persistent regular terminal session(s) across daemon restart"
            );
            let _ = state.store.append_event(
                "terminal.peer_synced",
                None,
                None,
                json!({ "restored": restored }),
            );
        }
        restored
    }

    /// Discover all VMs, hosts, containers, and local workspaces associated with a project
    /// (plus remaining registered hosts so operators can jump into any node in their fleet).
    pub fn list_project_vms(
        &self,
        state: &AppState,
        project_id: &str,
    ) -> Result<Vec<ProjectVmTarget>, String> {
        let project = state
            .store
            .get_project(project_id)
            .map_err(|e| format!("project not found: {e}"))?;
        let hosts = state.store.list_hosts().map_err(|e| e.to_string())?;
        let host_map: HashMap<String, HostSpec> =
            hosts.iter().cloned().map(|h| (h.id.clone(), h)).collect();
        let agents = state
            .store
            .list_agent_sessions()
            .unwrap_or_default()
            .into_iter()
            .filter(|a| a.project_id.as_deref() == Some(project_id))
            .collect::<Vec<_>>();
        let active_terms = self.list(Some(project_id));

        let count_active_terms = |host_id: &str| -> usize {
            active_terms
                .iter()
                .filter(|t| t.host_id == host_id && t.status == VmTerminalStatus::Running)
                .count()
        };

        // Track per-host sandbox IDs & agent counts for this project (covering both host_id and infra_id).
        let mut sandboxes_by_host: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut agent_count_by_host: HashMap<String, usize> = HashMap::new();
        for a in &agents {
            let mut keys = vec![a.host_id.clone()];
            if let Some(ref iid) = a.infra_id {
                let trimmed = iid.trim();
                if !trimmed.is_empty() && !keys.iter().any(|k| k == trimmed) {
                    keys.push(trimmed.to_string());
                }
            }
            let sb = a.environment_id.as_deref().unwrap_or(a.sandbox_id.as_str()).trim();
            for key in keys {
                *agent_count_by_host.entry(key.clone()).or_insert(0) += 1;
                if !sb.is_empty() {
                    let list = sandboxes_by_host.entry(key).or_default();
                    if !list.iter().any(|s| s == sb) {
                        list.push(sb.to_string());
                    }
                }
            }
        }

        // Also inspect project linked resources for `lock_ai_host` and `lock_ai_sandbox`.
        let mut linked_host_ids: Vec<String> = Vec::new();
        let mut linked_resource_targets: HashSet<String> = HashSet::new();
        let mut unmapped_sandboxes: Vec<String> = Vec::new();
        for res in &project.resources {
            match res.kind {
                ProjectResourceKind::LockAiHost => {
                    let t_norm = res.target.trim().to_ascii_lowercase();
                    if !t_norm.is_empty() {
                        linked_resource_targets.insert(t_norm);
                    }
                    if let Some(h) = hosts
                        .iter()
                        .find(|h| h.id == res.target || h.name.eq_ignore_ascii_case(&res.target))
                    {
                        if !linked_host_ids.contains(&h.id) {
                            linked_host_ids.push(h.id.clone());
                        }
                    }
                }
                ProjectResourceKind::LockAiSandbox => {
                    if let Some(hid) = res
                        .metadata
                        .get("host_id")
                        .or(project.default_host_id.as_ref())
                    {
                        let list = sandboxes_by_host.entry(hid.clone()).or_default();
                        if !list.contains(&res.target) {
                            list.push(res.target.clone());
                        }
                    } else if !unmapped_sandboxes.contains(&res.target) {
                        unmapped_sandboxes.push(res.target.clone());
                    }
                }
                _ => {}
            }
        }

        let mut targets: Vec<ProjectVmTarget> = Vec::new();
        let mut seen_hosts: HashSet<String> = HashSet::new();

        let mut push_host = |spec: &HostSpec, relation: ProjectVmRelation| {
            if !seen_hosts.insert(spec.id.clone()) {
                return;
            }
            let plan = resolve_host_connection(spec, None, &project);
            let mut sbs = sandboxes_by_host.remove(&spec.id).unwrap_or_default();
            if matches!(relation, ProjectVmRelation::DefaultHost) && !unmapped_sandboxes.is_empty() {
                for sb in &unmapped_sandboxes {
                    if !sbs.contains(sb) {
                        sbs.push(sb.clone());
                    }
                }
            }
            targets.push(ProjectVmTarget {
                host_id: spec.id.clone(),
                name: spec.name.clone(),
                provider: spec.provider.clone(),
                relation,
                transport: plan.transport,
                connect_hint: plan.connect_hint,
                ssh_target: plan.ssh_target,
                lockai_endpoint: Some(spec.lockai_endpoint.clone()),
                default_driver: Some(spec.default_driver.clone()),
                sandbox_ids: sbs,
                agent_count: *agent_count_by_host.get(&spec.id).unwrap_or(&0),
                active_terminals: count_active_terms(&spec.id),
                can_connect: plan.can_connect,
                config_hint: plan.config_hint,
            });
        };

        // 1. Project default host
        if let Some(ref def_id) = project.default_host_id {
            if let Some(spec) = host_map.get(def_id) {
                push_host(spec, ProjectVmRelation::DefaultHost);
            }
        }

        // 2. Linked LockAiHost resources
        for hid in &linked_host_ids {
            if let Some(spec) = host_map.get(hid) {
                push_host(spec, ProjectVmRelation::LinkedResource);
            }
        }

        // 3. Hosts used by active/spawned agents in this project
        for a in &agents {
            if let Some(spec) = host_map.get(&a.host_id) {
                push_host(spec, ProjectVmRelation::ActiveAgent);
            }
        }

        // 4. All remaining registered hosts/VMs (so the operator can open any VM from this view)
        for spec in &hosts {
            push_host(spec, ProjectVmRelation::RegisteredHost);
        }
        drop(push_host);

        // 4b. Bridge registered non-local Managed Infras into VM Terminals so users don't have
        //     to duplicate machines in both Hosts and Infras!
        if let Ok(infras) = state.store.list_managed_infras() {
            let bound_ids: HashSet<String> = project
                .infra_bindings
                .iter()
                .map(|b| b.infra_id.clone())
                .collect();
            for inf in infras {
                if crate::infra_registry::is_self_machine_infra(state, &inf) {
                    continue;
                }
                if !seen_hosts.insert(inf.id.clone()) {
                    continue;
                }
                let explicit_ssh_target = inf
                    .metadata
                    .get("ssh_target")
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let has_daemon_endpoint = !inf.endpoint.trim().is_empty()
                    || !inf.endpoints.is_empty();
                let infra_agent_count = *agent_count_by_host.get(&inf.id).unwrap_or(&0);
                let infra_sandboxes = sandboxes_by_host.remove(&inf.id).unwrap_or_default();
                let is_linked_resource = bound_ids.contains(&inf.id)
                    || linked_resource_targets.contains(&inf.id.to_ascii_lowercase())
                    || linked_resource_targets.contains(&inf.name.to_ascii_lowercase());
                let relation = if project.default_infra_id.as_deref() == Some(inf.id.as_str()) {
                    ProjectVmRelation::DefaultHost
                } else if is_linked_resource {
                    ProjectVmRelation::LinkedResource
                } else if infra_agent_count > 0 {
                    ProjectVmRelation::ActiveAgent
                } else {
                    ProjectVmRelation::RegisteredHost
                };
                let can_connect = has_daemon_endpoint || explicit_ssh_target.is_some();
                let connect_hint = if let Some(ref ssh) = explicit_ssh_target {
                    format!("ssh {ssh}")
                } else if has_daemon_endpoint {
                    format!("MetroDeck Peer · {}", inf.name)
                } else {
                    inf.endpoint.clone()
                };
                targets.push(ProjectVmTarget {
                    host_id: inf.id.clone(),
                    name: format!("{} (Infra)", inf.name),
                    provider: if explicit_ssh_target.is_some() {
                        HostProviderKind::Ssh
                    } else {
                        HostProviderKind::Local
                    },
                    relation,
                    transport: if explicit_ssh_target.is_some() {
                        VmTerminalTransport::Ssh
                    } else {
                        VmTerminalTransport::LocalShell
                    },
                    connect_hint,
                    ssh_target: explicit_ssh_target,
                    lockai_endpoint: Some(inf.endpoint.clone()),
                    default_driver: inf.drivers.first().cloned(),
                    sandbox_ids: infra_sandboxes,
                    agent_count: infra_agent_count,
                    active_terminals: count_active_terms(&inf.id),
                    can_connect,
                    config_hint: if can_connect {
                        None
                    } else {
                        Some("Enter an SSH target (e.g. user@host) to open a terminal to this Infra.".into())
                    },
                });
            }
        }

        // 5. Local workspace shell (always available when project has a local workspace path,
        //    or when no local host spec is registered yet)
        let resolved_ws_dir = resolve_project_cwd(&project);
        if let Some(ref ws_dir) = resolved_ws_dir {
            targets.push(ProjectVmTarget {
                host_id: LOCAL_WORKSPACE_HOST_ID.to_string(),
                name: format!("{} (Local Shell)", project.name),
                provider: HostProviderKind::Local,
                relation: ProjectVmRelation::LocalWorkspace,
                transport: VmTerminalTransport::LocalShell,
                connect_hint: ws_dir.to_string_lossy().into_owned(),
                ssh_target: None,
                lockai_endpoint: None,
                default_driver: Some("local".into()),
                sandbox_ids: Vec::new(),
                agent_count: 0,
                active_terminals: count_active_terms(LOCAL_WORKSPACE_HOST_ID),
                can_connect: true,
                config_hint: None,
            });
        }

        // 6a. Cross-boundary Windows Host (PowerShell) when daemon runs inside WSL
        if crate::interop::is_running_in_wsl()
            && crate::interop::find_windows_powershell_from_wsl().is_some()
        {
            let win_hint = resolved_ws_dir
                .as_ref()
                .map(|p| crate::interop::linux_to_windows_path(&p.to_string_lossy()))
                .unwrap_or_else(|| "powershell.exe".into());
            targets.push(ProjectVmTarget {
                host_id: WINDOWS_HOST_ID.to_string(),
                name: "Windows Host (PowerShell)".to_string(),
                provider: HostProviderKind::Local,
                relation: ProjectVmRelation::LocalWorkspace,
                transport: VmTerminalTransport::WindowsHost,
                connect_hint: win_hint,
                ssh_target: None,
                lockai_endpoint: None,
                default_driver: Some("windows-interop".into()),
                sandbox_ids: Vec::new(),
                agent_count: 0,
                active_terminals: count_active_terms(WINDOWS_HOST_ID),
                can_connect: true,
                config_hint: None,
            });
        }

        // 6b. Cross-boundary WSL distros when daemon runs natively on Windows
        if cfg!(target_os = "windows") {
            for distro in crate::interop::discover_wsl_distros() {
                let hid = format!("{WSL_HOST_PREFIX}{distro}");
                targets.push(ProjectVmTarget {
                    host_id: hid.clone(),
                    name: format!("WSL · {distro}"),
                    provider: HostProviderKind::Local,
                    relation: ProjectVmRelation::LocalWorkspace,
                    transport: VmTerminalTransport::WslDistro,
                    connect_hint: format!("wsl.exe -d {distro}"),
                    ssh_target: None,
                    lockai_endpoint: None,
                    default_driver: Some("wsl".into()),
                    sandbox_ids: Vec::new(),
                    agent_count: 0,
                    active_terminals: count_active_terms(&hid),
                    can_connect: true,
                    config_hint: None,
                });
            }
        }

        Ok(targets)
    }

    /// Spawn a new persistent PTY terminal session into a VM, container, SSH host, Managed Infra, or local workspace.
    /// Automatically brokers matching `HostBrokerOnly` SSH keys from the Project Secrets Vault!
    pub async fn create(
        &self,
        state: &AppState,
        req: CreateVmTerminalRequest,
    ) -> Result<VmTerminalSession, String> {
        self.create_inner(state, req, None, None, None).await
    }

    async fn create_inner(
        &self,
        state: &AppState,
        req: CreateVmTerminalRequest,
        override_id: Option<String>,
        override_created_at: Option<chrono::DateTime<Utc>>,
        override_tmux_session: Option<String>,
    ) -> Result<VmTerminalSession, String> {
        let project = match req.project_id.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(pid) => Some(
                state
                    .store
                    .get_project(pid)
                    .map_err(|e| format!("project '{pid}' not found: {e}"))?,
            ),
            None => None,
        };

        let mut explicit_ssh = req
            .ssh_target
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);

        let requested_host_id = req
            .host_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .or_else(|| project.as_ref().and_then(|p| p.default_host_id.clone()))
            .unwrap_or_else(|| LOCAL_WORKSPACE_HOST_ID.to_string());

        let is_virtual_host = requested_host_id == LOCAL_WORKSPACE_HOST_ID
            || requested_host_id == WINDOWS_HOST_ID
            || requested_host_id.starts_with(WSL_HOST_PREFIX);

        let mut host_spec: Option<HostSpec> = if is_virtual_host {
            None
        } else {
            let hosts = state.store.list_hosts().map_err(|e| e.to_string())?;
            hosts.into_iter().find(|h| h.id == requested_host_id)
        };

        // Bridge ManagedInfra targets directly into SSH terminals when host_id refers to an Infra.
        // Security (PR242-R7-M2): Strip any `infra:` prefix before looking up `get_managed_infra`,
        // and fail closed when a non-local `requested_host_id` is offline or unknown instead of
        // silently falling back to spawning a local shell on the hub.
        let mut infra_name_fallback: Option<String> = None;
        let mut infra_ssh_secret_id: Option<String> = None;
        let mut matched_infra: Option<metrodeck_protocol::ManagedInfraSpec> = None;
        let lookup_infra_id = requested_host_id
            .strip_prefix("infra:")
            .unwrap_or(&requested_host_id);
        if host_spec.is_none() && !is_virtual_host {
            if let Ok(inf) = state.store.get_managed_infra(lookup_infra_id) {
                infra_name_fallback = Some(inf.name.clone());
                infra_ssh_secret_id = inf.metadata.get("ssh_secret_id").cloned();
                if explicit_ssh.is_none() {
                    explicit_ssh = inf
                        .metadata
                        .get("ssh_target")
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                }
                if explicit_ssh.is_none() && !crate::infra_registry::is_self_machine_infra(state, &inf) {
                    return Err(format!(
                        "Peer machine '{}' is currently offline or unreachable via MetroDeck federation (no fallback SSH target configured).",
                        inf.name
                    ));
                }
                matched_infra = Some(inf);
            } else if !is_local_terminal_host_id(&requested_host_id) && explicit_ssh.is_none() {
                return Err(format!(
                    "Target host '{}' is unknown or currently offline (refusing to fall back to a local hub shell).",
                    requested_host_id
                ));
            }
        }

        // Optionally persist a newly entered SSH target onto the HostSpec or ManagedInfra so future connections are 1-click.
        if req.save_ssh_target {
            if let (Some(ssh), Some(spec)) = (&explicit_ssh, &mut host_spec) {
                if !spec.config.is_object() {
                    spec.config = json!({});
                }
                if let Some(obj) = spec.config.as_object_mut() {
                    obj.insert("ssh_target".into(), json!(ssh));
                }
                let _ = state.store.upsert_host(spec.clone());
            } else if let (Some(ssh), Some(mut inf)) = (&explicit_ssh, matched_infra.take()) {
                inf.metadata.insert("ssh_target".into(), ssh.clone());
                inf.updated_at = Utc::now();
                let _ = state.store.upsert_managed_infra(inf);
            }
        }

        let explicit_cwd = req
            .cwd
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let project_cwd = project.as_ref().and_then(resolve_project_cwd);

        // Host-Brokered SSH Key lookup from Project/Shared Secrets Vault (local 0600 or op:///bw:///bws:///vault://)
        let mut ephemeral_key_path: Option<PathBuf> = None;
        let effective_ssh_target_for_key = explicit_ssh.clone().or_else(|| {
            host_spec
                .as_ref()
                .and_then(|s| config_str(&s.config, "ssh_target").or_else(|| infer_ssh_target(s, None)))
        });
        let has_explicit_identity_file = host_spec
            .as_ref()
            .and_then(|s| config_str(&s.config, "ssh_identity_file"))
            .is_some();
        if !has_explicit_identity_file {
            if let Some(ref ssh_tgt) = effective_ssh_target_for_key {
                if let Some((_key_name, raw_key)) = crate::secrets::resolve_ssh_key_for_target(
                    state,
                    project.as_ref().map(|p| p.id.as_str()),
                    ssh_tgt,
                    infra_ssh_secret_id.as_deref(),
                )
                .await
                {
                    if let Ok(key_path) = crate::secrets::write_ephemeral_ssh_key(state, &raw_key) {
                        ephemeral_key_path = Some(key_path);
                    }
                }
            }
        }
        let brokered_identity = ephemeral_key_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());

        let (cmd, host_name, provider, transport, target_summary, resolved_cwd) =
            if let Some(ref spec) = host_spec {
                let mut patched_spec = spec.clone();
                if let Some(ref ident) = brokered_identity {
                    if !patched_spec.config.is_object() {
                        patched_spec.config = json!({});
                    }
                    if let Some(obj) = patched_spec.config.as_object_mut() {
                        obj.entry("ssh_identity_file".to_string())
                            .or_insert_with(|| json!(ident));
                    }
                }
                build_command_for_host(
                    &patched_spec,
                    explicit_ssh.as_deref(),
                    explicit_cwd.as_deref().or(project_cwd.as_deref()),
                    req.sandbox_id.as_deref(),
                )?
            } else if requested_host_id == WINDOWS_HOST_ID {
                let ps_bin = if crate::interop::is_running_in_wsl() {
                    crate::interop::find_windows_powershell_from_wsl()
                        .ok_or_else(|| "Windows PowerShell (pwsh.exe / powershell.exe) not found via WSL interop".to_string())?
                } else {
                    PathBuf::from("powershell.exe")
                };
                let cwd = explicit_cwd
                    .or(project_cwd)
                    .or_else(|| std::env::current_dir().ok());
                let win_cwd = cwd
                    .as_ref()
                    .map(|p| crate::interop::linux_to_windows_path(&p.to_string_lossy()));

                let mut cmd = CommandBuilder::new(ps_bin.to_string_lossy().as_ref());
                cmd.arg("-NoLogo");
                cmd.arg("-NoExit");
                cmd.arg("-Command");
                cmd.arg("if ($env:AE_WIN_CWD) { Set-Location -LiteralPath $env:AE_WIN_CWD }");
                if let Some(ref dir) = cwd {
                    if dir.is_dir() {
                        cmd.cwd(dir);
                    }
                }
                let mut wslenv_keys: Vec<&str> = Vec::new();
                if let Some(ref wdir) = win_cwd {
                    cmd.env("AE_WIN_CWD", wdir);
                    wslenv_keys.push("AE_WIN_CWD/w");
                }
                if let Some(ref p) = project {
                    cmd.env("AE_PROJECT_ID", &p.id);
                    cmd.env("AE_PROJECT_NAME", &p.name);
                    wslenv_keys.push("AE_PROJECT_ID/w");
                    wslenv_keys.push("AE_PROJECT_NAME/w");
                }
                if crate::interop::is_running_in_wsl() && !wslenv_keys.is_empty() {
                    cmd.env("WSLENV", wslenv_keys.join(":"));
                }
                let summary = win_cwd
                    .clone()
                    .unwrap_or_else(|| "Windows Host (PowerShell)".into());
                (
                    cmd,
                    "Windows Host (PowerShell)".to_string(),
                    HostProviderKind::Local,
                    VmTerminalTransport::WindowsHost,
                    summary,
                    win_cwd,
                )
            } else if let Some(distro_raw) = requested_host_id.strip_prefix(WSL_HOST_PREFIX) {
                let distro = distro_raw.trim();
                let wsl_bin = crate::interop::resolve_wsl_exe()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|| {
                        if cfg!(target_os = "windows") {
                            "wsl.exe".to_string()
                        } else {
                            "/mnt/c/Windows/System32/wsl.exe".to_string()
                        }
                    });
                let cwd = explicit_cwd.or(project_cwd);
                let wsl_cwd = cwd
                    .as_ref()
                    .map(|p| crate::interop::windows_to_wsl_path(&p.to_string_lossy()));
                let mut cmd = CommandBuilder::new(wsl_bin);
                if !distro.is_empty() {
                    cmd.arg("-d");
                    cmd.arg(distro);
                }
                if let Some(ref wdir) = wsl_cwd {
                    cmd.arg("--cd");
                    cmd.arg(wdir);
                }
                let mut wslenv_keys: Vec<&str> = Vec::new();
                if let Some(ref p) = project {
                    cmd.env("AE_PROJECT_ID", &p.id);
                    cmd.env("AE_PROJECT_NAME", &p.name);
                    wslenv_keys.push("AE_PROJECT_ID/u");
                    wslenv_keys.push("AE_PROJECT_NAME/u");
                }
                if !wslenv_keys.is_empty() {
                    cmd.env("WSLENV", wslenv_keys.join(":"));
                }
                let label = if distro.is_empty() {
                    "WSL (Default)".to_string()
                } else {
                    format!("WSL · {distro}")
                };
                let summary = if distro.is_empty() {
                    "wsl.exe".to_string()
                } else {
                    format!("wsl.exe -d {distro}")
                };
                (
                    cmd,
                    label,
                    HostProviderKind::Local,
                    VmTerminalTransport::WslDistro,
                    summary,
                    wsl_cwd,
                )
            } else if let Some(ref ssh) = explicit_ssh {
                let cmd = build_ssh_command(ssh, None, brokered_identity.as_deref(), None)?;
                (
                    cmd,
                    infra_name_fallback.unwrap_or_else(|| ssh.clone()),
                    HostProviderKind::Ssh,
                    VmTerminalTransport::Ssh,
                    format!("ssh {ssh}"),
                    None,
                )
            } else {
                let cwd = explicit_cwd
                    .or(project_cwd)
                    .or_else(|| std::env::var("HOME").ok().map(PathBuf::from))
                    .or_else(|| std::env::current_dir().ok())
                    .unwrap_or_else(|| PathBuf::from("/"));
                let cmd = build_local_shell_command(&cwd, project.as_ref(), None);
                let cwd_str = cwd.to_string_lossy().into_owned();
                let name = project
                    .as_ref()
                    .map(|p| format!("{} (Local)", p.name))
                    .unwrap_or_else(|| "Local Shell".into());
                (
                    cmd,
                    name,
                    HostProviderKind::Local,
                    VmTerminalTransport::LocalShell,
                    cwd_str.clone(),
                    Some(cwd_str),
                )
            };

        let cols = req.cols.unwrap_or(120).clamp(30, 400);
        let rows = req.rows.unwrap_or(36).clamp(10, 200);
        let id = override_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("term_{}", &crate::short_id::random_hex(12)));

        let raw_label = req
            .label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| {
                if let Some(ref sb) = req.sandbox_id.as_deref().filter(|s| !s.trim().is_empty()) {
                    format!("{host_name} · {sb}")
                } else {
                    host_name.clone()
                }
            });
        let project_id_opt = project.map(|p| p.id).or_else(|| {
            req.project_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
        });
        let existing_labels: Vec<String> = {
            let guard = self.sessions.lock().unwrap();
            guard
                .values()
                .map(|s| s.snapshot_meta())
                .filter(|m| m.id != id)
                .filter(|m| match project_id_opt.as_deref() {
                    Some(pid) => m.project_id.as_deref() == Some(pid),
                    None => m.project_id.is_none(),
                })
                .map(|m| m.label)
                .collect()
        };
        let label = crate::engine::deduplicate_session_name(&raw_label, &existing_labels);
        let created_at = override_created_at.unwrap_or_else(Utc::now);
        let final_host_id = host_spec
            .as_ref()
            .map(|h| h.id.clone())
            .unwrap_or_else(|| requested_host_id.clone());

        // Prefer persistent `metrodeck-pty` sidecar for regular terminals on Linux/macOS/Windows
        // (zero nested PTYs, survives daemon restarts everywhere!), unless an existing legacy
        // `tmux` session with the same name is already alive from a pre-upgrade daemon.
        let pty_disabled = std::env::var("METRODECK_DISABLE_TMUX_VM_TERMINALS")
            .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            .unwrap_or(false);
        let candidate_sess_name = override_tmux_session
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| vm_terminal_tmux_session_name(&id));
        let legacy_tmux_alive = tmux_session_exists_sync(&candidate_sess_name);
        let can_use_metrodeck_pty = !pty_disabled
            && !legacy_tmux_alive
            && crate::pty_backend::is_pty_preferred_for_new_native_sessions()
            && !matches!(
                transport,
                VmTerminalTransport::WindowsHost | VmTerminalTransport::WslDistro
            );

        if can_use_metrodeck_pty {
            let pty_argv: Vec<String> = cmd
                .get_argv()
                .iter()
                .map(|s| s.to_string_lossy().into_owned())
                .collect();
            if !pty_argv.is_empty() {
                let pty_cwd = cmd
                    .get_cwd()
                    .map(|p| p.to_string_lossy().into_owned())
                    .filter(|s| !s.is_empty());
                let mut pty_env = std::collections::BTreeMap::new();
                for (k, v) in cmd.iter_extra_env_as_str() {
                    if !k.eq_ignore_ascii_case("TMUX") {
                        pty_env.insert(k.to_string(), v.to_string());
                    }
                }
                pty_env
                    .entry("TERM".into())
                    .or_insert_with(|| "xterm-256color".into());

                let pool = crate::pty_backend::PtyPool::global();
                let ready_res = if pool.has_session(&candidate_sess_name).await {
                    Ok(())
                } else {
                    pool.spawn_session(
                        &candidate_sess_name,
                        pty_argv,
                        pty_cwd,
                        pty_env,
                        cols,
                        rows,
                        false,
                    )
                    .await
                    .map(|_| ())
                };

                match ready_res {
                    Ok(()) => match pool.attach_session(&candidate_sess_name, true).await {
                        Ok(attached) => {
                            let session_meta = VmTerminalSession {
                                id: id.clone(),
                                label: label.clone(),
                                project_id: project_id_opt.clone(),
                                host_id: final_host_id.clone(),
                                host_name,
                                provider,
                                transport,
                                target_summary,
                                sandbox_id: req
                                    .sandbox_id
                                    .clone()
                                    .filter(|s| !s.trim().is_empty()),
                                cwd: resolved_cwd.clone(),
                                status: VmTerminalStatus::Running,
                                exit_code: None,
                                cols,
                                rows,
                                created_at,
                            };

                            let (tx, _rx) = broadcast::channel::<Vec<u8>>(256);
                            let (ctrl_tx, mut ctrl_rx) =
                                tokio::sync::mpsc::unbounded_channel::<PtyTermCtrl>();
                            let live = Arc::new(LiveVmTerminal {
                                meta: Mutex::new(session_meta.clone()),
                                backend: VmTerminalBackend::MetroDeckPty {
                                    session_id: candidate_sess_name.clone(),
                                    ctrl_tx,
                                },
                                scrollback: Mutex::new(VecDeque::with_capacity(16384)),
                                tx,
                            });

                            self.sessions.lock().unwrap().insert(id.clone(), live.clone());

                            upsert_persisted_terminal(
                                state,
                                PersistedVmTerminalRecord {
                                    id: id.clone(),
                                    label,
                                    project_id: project_id_opt,
                                    host_id: final_host_id,
                                    sandbox_id: session_meta.sandbox_id.clone(),
                                    cwd: resolved_cwd,
                                    ssh_target: explicit_ssh,
                                    cols,
                                    rows,
                                    tmux_session: Some(candidate_sess_name.clone()),
                                    created_at,
                                },
                            );

                            let live_bg = live.clone();
                            let state_bg = state.clone();
                            let shutting_down_bg = self.shutting_down.clone();
                            let id_bg = id.clone();
                            tokio::spawn(async move {
                                let (mut rd, mut wr) = attached.split();
                                let mut exit_code_opt: Option<Option<i32>> = None;
                                loop {
                                    tokio::select! {
                                        ctrl = ctrl_rx.recv() => {
                                            match ctrl {
                                                Some(PtyTermCtrl::Input(bytes)) => {
                                                    if wr.send_bytes(&bytes).await.is_err() {
                                                        break;
                                                    }
                                                }
                                                Some(PtyTermCtrl::Resize(c, r)) => {
                                                    let _ = wr.resize(c, r).await;
                                                }
                                                Some(PtyTermCtrl::Detach) | None => {
                                                    let _ = wr.detach().await;
                                                    return;
                                                }
                                            }
                                        }
                                        ev = rd.next_event() => {
                                            match ev {
                                                Ok(Some(metrodeck_pty::AttachedEvent::Snapshot { ansi, .. })) => {
                                                    if !ansi.is_empty() {
                                                        live_bg.push_output(&ansi);
                                                    }
                                                }
                                                Ok(Some(metrodeck_pty::AttachedEvent::Output(bytes))) => {
                                                    live_bg.push_output(&bytes);
                                                }
                                                Ok(Some(metrodeck_pty::AttachedEvent::SessionEvent(
                                                    metrodeck_pty::SessionEvent::Exited { exit_code, .. },
                                                ))) => {
                                                    exit_code_opt = Some(exit_code);
                                                    break;
                                                }
                                                Ok(Some(metrodeck_pty::AttachedEvent::SessionEvent(_))) => {}
                                                Ok(None) | Err(_) => break,
                                            }
                                        }
                                    }
                                }

                                if shutting_down_bg.load(Ordering::Acquire) {
                                    return;
                                }
                                let code = exit_code_opt.flatten();
                                let exited_meta = {
                                    let mut m = live_bg.meta.lock().unwrap();
                                    m.status = VmTerminalStatus::Exited;
                                    m.exit_code = code;
                                    m.clone()
                                };
                                if let Some(key_path) = ephemeral_key_path {
                                    let _ = std::fs::remove_file(key_path);
                                }
                                let _ = remove_persisted_terminal(&state_bg, &id_bg);
                                let notice = match code {
                                    Some(c) => format!("\r\n\x1b[2m[session exited (code {c})]\x1b[0m\r\n"),
                                    None => "\r\n\x1b[2m[session closed]\x1b[0m\r\n".to_string(),
                                };
                                live_bg.push_output(notice.as_bytes());
                                let _ = state_bg.store.append_event(
                                    "terminal.updated",
                                    Some(exited_meta.id.clone()),
                                    exited_meta.project_id.clone(),
                                    json!({ "terminal": exited_meta }),
                                );
                            });

                            let _ = state.store.append_event(
                                "terminal.created",
                                Some(session_meta.id.clone()),
                                session_meta.project_id.clone(),
                                json!({ "terminal": session_meta }),
                            );
                            return Ok(session_meta);
                        }
                        Err(e) => {
                            tracing::warn!(
                                terminal_id = %id,
                                error = %e,
                                "metrodeck-pty attach failed for regular terminal; falling back"
                            );
                        }
                    },
                    Err(e) => {
                        tracing::warn!(
                            terminal_id = %id,
                            error = %e,
                            "metrodeck-pty spawn failed for regular terminal; falling back"
                        );
                    }
                }
            }
        }

        // Fallback: back Unix terminals with a detached tmux session (`ae-term-<id>`) when
        // `metrodeck-pty` is disabled or reattaching to a surviving legacy tmux session.
        let can_use_tmux = tmux_available_for_vm_terminals()
            && !matches!(
                transport,
                VmTerminalTransport::WindowsHost | VmTerminalTransport::WslDistro
            );
        #[allow(unused_mut)]
        let mut tmux_session_name: Option<String> = None;
        #[allow(unused_mut)]
        let mut initial_scrollback: Vec<u8> = Vec::new();
        let spawn_cmd = if can_use_tmux {
            #[cfg(unix)]
            {
                let ts_name = override_tmux_session
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| vm_terminal_tmux_session_name(&id));
                match ensure_detached_tmux_terminal(&ts_name, cols, rows, &cmd) {
                    Ok((attach_cmd, reattached)) => {
                        if reattached {
                            initial_scrollback = capture_tmux_scrollback_sync(&ts_name);
                        }
                        tmux_session_name = Some(ts_name);
                        attach_cmd
                    }
                    Err(e) => {
                        tracing::warn!(
                            terminal_id = %id,
                            error = %e,
                            "tmux terminal wrapping failed; falling back to direct PTY"
                        );
                        cmd
                    }
                }
            }
            #[cfg(not(unix))]
            {
                let _ = override_tmux_session;
                cmd
            }
        } else {
            let _ = override_tmux_session;
            cmd
        };

        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| format!("open PTY failed: {e}"))?;

        let mut child = pair
            .slave
            .spawn_command(spawn_cmd)
            .map_err(|e| format!("failed to launch terminal process: {e}"))?;
        drop(pair.slave);

        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| format!("clone PTY reader failed: {e}"))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| format!("take PTY writer failed: {e}"))?;
        let killer = child.clone_killer();

        let session_meta = VmTerminalSession {
            id: id.clone(),
            label: label.clone(),
            project_id: project_id_opt.clone(),
            host_id: final_host_id.clone(),
            host_name,
            provider,
            transport,
            target_summary,
            sandbox_id: req
                .sandbox_id
                .clone()
                .filter(|s| !s.trim().is_empty()),
            cwd: resolved_cwd.clone(),
            status: VmTerminalStatus::Running,
            exit_code: None,
            cols,
            rows,
            created_at,
        };

        let mut scrollback_buf = VecDeque::with_capacity(initial_scrollback.len().max(16384));
        if !initial_scrollback.is_empty() {
            let start = initial_scrollback.len().saturating_sub(MAX_SCROLLBACK_BYTES);
            scrollback_buf.extend(&initial_scrollback[start..]);
        }

        let (tx, _rx) = broadcast::channel::<Vec<u8>>(256);
        let live = Arc::new(LiveVmTerminal {
            meta: Mutex::new(session_meta.clone()),
            backend: VmTerminalBackend::LocalPty {
                master: Mutex::new(pair.master),
                writer: Mutex::new(writer),
                killer: Mutex::new(Some(killer)),
                tmux_session: tmux_session_name.clone(),
            },
            scrollback: Mutex::new(scrollback_buf),
            tx,
        });

        self.sessions.lock().unwrap().insert(id.clone(), live.clone());

        // Persist active terminal recipe to SQLite so daemon restarts restore it automatically.
        upsert_persisted_terminal(
            state,
            PersistedVmTerminalRecord {
                id: id.clone(),
                label,
                project_id: project_id_opt,
                host_id: final_host_id,
                sandbox_id: session_meta.sandbox_id.clone(),
                cwd: resolved_cwd,
                ssh_target: explicit_ssh,
                cols,
                rows,
                tmux_session: tmux_session_name.clone(),
                created_at,
            },
        );

        // Background PTY reader thread: buffers scrollback and fans out to WebSocket viewers.
        let live_reader = live.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 16384];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => live_reader.push_output(&buf[..n]),
                    Err(_) => break,
                }
            }
        });

        // Background process waiter thread: marks terminal exited cleanly when shell/ssh exits.
        let live_wait = live.clone();
        let state_wait = state.clone();
        let shutting_down_wait = self.shutting_down.clone();
        let id_wait = id.clone();
        let tmux_wait = tmux_session_name;
        std::thread::spawn(move || {
            let code = match child.wait() {
                Ok(status) => Some(status.exit_code() as i32),
                Err(_) => None,
            };
            // During graceful daemon shutdown (or if the detached tmux session is still alive),
            // do NOT mark the persisted terminal exited or remove it from SQLite!
            if shutting_down_wait.load(Ordering::Acquire) {
                return;
            }
            if let Some(ref ts) = tmux_wait {
                if tmux_session_exists_sync(ts) {
                    return;
                }
            }
            let exited_meta = {
                let mut m = live_wait.meta.lock().unwrap();
                m.status = VmTerminalStatus::Exited;
                m.exit_code = code;
                m.clone()
            };
            live_wait.clear_local_killer();
            if let Some(key_path) = ephemeral_key_path {
                let _ = std::fs::remove_file(key_path);
            }
            // User's shell exited naturally -> remove from active persisted list so future
            // daemon restarts don't resurrect shells the user explicitly exited.
            let _ = remove_persisted_terminal(&state_wait, &id_wait);
            let notice = match code {
                Some(c) => format!("\r\n\x1b[2m[session exited (code {c})]\x1b[0m\r\n"),
                None => "\r\n\x1b[2m[session closed]\x1b[0m\r\n".to_string(),
            };
            live_wait.push_output(notice.as_bytes());
            let _ = state_wait.store.append_event(
                "terminal.updated",
                Some(exited_meta.id.clone()),
                exited_meta.project_id.clone(),
                json!({ "terminal": exited_meta }),
            );
        });

        let _ = state.store.append_event(
            "terminal.created",
            Some(session_meta.id.clone()),
            session_meta.project_id.clone(),
            json!({ "terminal": session_meta }),
        );

        Ok(session_meta)
    }
}

struct HostConnectionPlan {
    transport: VmTerminalTransport,
    connect_hint: String,
    ssh_target: Option<String>,
    can_connect: bool,
    config_hint: Option<String>,
}

fn resolve_host_connection(
    spec: &HostSpec,
    ssh_override: Option<&str>,
    project: &Project,
) -> HostConnectionPlan {
    let explicit_ssh = ssh_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| config_str(&spec.config, "ssh_target"));

    match spec.provider {
        HostProviderKind::Local => {
            if let Some(ssh) = explicit_ssh {
                return HostConnectionPlan {
                    transport: VmTerminalTransport::Ssh,
                    connect_hint: format!("ssh {ssh}"),
                    ssh_target: Some(ssh),
                    can_connect: true,
                    config_hint: None,
                };
            }
            let cwd = resolve_project_cwd(project)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| "local shell".into());
            HostConnectionPlan {
                transport: VmTerminalTransport::LocalShell,
                connect_hint: cwd,
                ssh_target: None,
                can_connect: true,
                config_hint: None,
            }
        }
        HostProviderKind::Docker => {
            let runtime = config_str(&spec.config, "runtime").unwrap_or_else(|| "docker".into());
            let container = config_str(&spec.config, "container_name")
                .unwrap_or_else(|| format!("lockai-{}", spec.id));
            HostConnectionPlan {
                transport: VmTerminalTransport::DockerExec,
                connect_hint: format!("{runtime} exec -it {container}"),
                ssh_target: None,
                can_connect: true,
                config_hint: None,
            }
        }
        HostProviderKind::Ssh => {
            let target = explicit_ssh.or_else(|| infer_ssh_target(spec, None));
            let can = target.is_some();
            HostConnectionPlan {
                transport: VmTerminalTransport::Ssh,
                connect_hint: target
                    .as_ref()
                    .map(|t| format!("ssh {t}"))
                    .unwrap_or_else(|| "ssh_target not set".into()),
                ssh_target: target,
                can_connect: can,
                config_hint: if can {
                    None
                } else {
                    Some("Set ssh_target (e.g. operator@10.20.0.50) to open an SSH terminal.".into())
                },
            }
        }
        HostProviderKind::Proxmox => {
            if let Some(ssh) = explicit_ssh {
                return HostConnectionPlan {
                    transport: VmTerminalTransport::Ssh,
                    connect_hint: format!("ssh {ssh}"),
                    ssh_target: Some(ssh),
                    can_connect: true,
                    config_hint: None,
                };
            }
            if let Some(pve_ssh) = config_str(&spec.config, "pve_ssh_target") {
                let vmid = spec
                    .config
                    .get("vmid")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let vm_type = config_str(&spec.config, "vm_type").unwrap_or_else(|| "qemu".into());
                let cmd_desc = if vm_type == "lxc" {
                    format!("pct enter {vmid}")
                } else {
                    format!("qm terminal {vmid}")
                };
                return HostConnectionPlan {
                    transport: VmTerminalTransport::ProxmoxConsole,
                    connect_hint: format!("ssh {pve_ssh} {cmd_desc}"),
                    ssh_target: Some(pve_ssh),
                    can_connect: vmid > 0,
                    config_hint: if vmid > 0 {
                        None
                    } else {
                        Some("Set config.vmid or ssh_target on this Proxmox VM.".into())
                    },
                };
            }
            let inferred = infer_ssh_target(spec, Some("root"));
            let can = inferred.is_some();
            HostConnectionPlan {
                transport: VmTerminalTransport::Ssh,
                connect_hint: inferred
                    .as_ref()
                    .map(|t| format!("ssh {t}"))
                    .unwrap_or_else(|| "Configure VM SSH target".into()),
                ssh_target: inferred,
                can_connect: can,
                config_hint: if can {
                    None
                } else {
                    Some(
                        "Enter the VM's SSH address (e.g. root@10.20.0.50) or set pve_ssh_target on this Proxmox host."
                            .into(),
                    )
                },
            }
        }
        HostProviderKind::DigitalOcean | HostProviderKind::CloudVm => {
            let target = explicit_ssh.or_else(|| infer_ssh_target(spec, Some("root")));
            let can = target.is_some();
            HostConnectionPlan {
                transport: VmTerminalTransport::Ssh,
                connect_hint: target
                    .as_ref()
                    .map(|t| format!("ssh {t}"))
                    .unwrap_or_else(|| "Configure VM SSH target".into()),
                ssh_target: target,
                can_connect: can,
                config_hint: if can {
                    None
                } else {
                    Some(
                        "Enter the droplet/VM SSH target (e.g. root@203.0.113.10) to connect."
                            .into(),
                    )
                },
            }
        }
    }
}

fn build_command_for_host(
    spec: &HostSpec,
    ssh_override: Option<&str>,
    cwd_hint: Option<&Path>,
    sandbox_id: Option<&str>,
) -> Result<
    (
        CommandBuilder,
        String,
        HostProviderKind,
        VmTerminalTransport,
        String,
        Option<String>,
    ),
    String,
> {
    let explicit_ssh = ssh_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| config_str(&spec.config, "ssh_target"));
    let ssh_port = spec.config.get("ssh_port").and_then(|v| v.as_u64());
    let ssh_identity = config_str(&spec.config, "ssh_identity_file");

    match spec.provider {
        HostProviderKind::Local => {
            if let Some(ssh) = explicit_ssh {
                let cmd = build_ssh_command(&ssh, ssh_port, ssh_identity.as_deref(), None)?;
                return Ok((
                    cmd,
                    spec.name.clone(),
                    HostProviderKind::Local,
                    VmTerminalTransport::Ssh,
                    format!("ssh {ssh}"),
                    None,
                ));
            }
            let cwd = cwd_hint
                .map(PathBuf::from)
                .or_else(|| std::env::var("HOME").ok().map(PathBuf::from))
                .or_else(|| std::env::current_dir().ok())
                .unwrap_or_else(|| PathBuf::from("/"));
            let cmd = build_local_shell_command(&cwd, None, sandbox_id);
            let cwd_str = cwd.to_string_lossy().into_owned();
            Ok((
                cmd,
                spec.name.clone(),
                HostProviderKind::Local,
                VmTerminalTransport::LocalShell,
                cwd_str.clone(),
                Some(cwd_str),
            ))
        }
        HostProviderKind::Docker => {
            let runtime_raw =
                config_str(&spec.config, "runtime").unwrap_or_else(|| "docker".into());
            let runtime = match runtime_raw.trim().to_ascii_lowercase().as_str() {
                "docker" => "docker",
                "podman" => "podman",
                "nerdctl" => "nerdctl",
                other => {
                    return Err(format!(
                        "unsupported Docker runtime '{other}'; allowed values are docker, podman, nerdctl"
                    ));
                }
            };
            let container = config_str(&spec.config, "container_name")
                .unwrap_or_else(|| format!("lockai-{}", spec.id));
            let container_trimmed = container.trim();
            if container_trimmed.is_empty()
                || container_trimmed.starts_with('-')
                || container_trimmed
                    .chars()
                    .any(|c| c.is_control() || c.is_whitespace())
                || !container_trimmed
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
            {
                return Err(format!("invalid container_name '{container_trimmed}'"));
            }
            let mut cmd = CommandBuilder::new(runtime);
            cmd.args([
                "exec",
                "-it",
                "--",
                container_trimmed,
                "/bin/sh",
                "-lc",
                "exec bash || exec sh",
            ]);
            cmd.env("TERM", "xterm-256color");
            cmd.env("COLORTERM", "truecolor");
            Ok((
                cmd,
                spec.name.clone(),
                HostProviderKind::Docker,
                VmTerminalTransport::DockerExec,
                format!("{runtime} exec -it {container_trimmed}"),
                None,
            ))
        }
        HostProviderKind::Proxmox => {
            if let Some(ssh) = explicit_ssh {
                let cmd = build_ssh_command(&ssh, ssh_port, ssh_identity.as_deref(), None)?;
                return Ok((
                    cmd,
                    spec.name.clone(),
                    HostProviderKind::Proxmox,
                    VmTerminalTransport::Ssh,
                    format!("ssh {ssh}"),
                    None,
                ));
            }
            if let Some(pve_ssh) = config_str(&spec.config, "pve_ssh_target") {
                let vmid = spec
                    .config
                    .get("vmid")
                    .and_then(|v| v.as_u64())
                    .ok_or_else(|| {
                        "Proxmox host requires config.vmid (or ssh_target) to open a terminal"
                            .to_string()
                    })?;
                let vm_type = config_str(&spec.config, "vm_type").unwrap_or_else(|| "qemu".into());
                let remote_cmd = if vm_type == "lxc" {
                    format!("pct enter {vmid}")
                } else {
                    format!("qm terminal {vmid}")
                };
                let cmd = build_ssh_command(
                    &pve_ssh,
                    ssh_port,
                    ssh_identity.as_deref(),
                    Some(&remote_cmd),
                )?;
                return Ok((
                    cmd,
                    spec.name.clone(),
                    HostProviderKind::Proxmox,
                    VmTerminalTransport::ProxmoxConsole,
                    format!("ssh {pve_ssh} {remote_cmd}"),
                    None,
                ));
            }
            let target = infer_ssh_target(spec, Some("root")).ok_or_else(|| {
                format!(
                    "Proxmox VM '{}' needs an ssh_target (e.g. root@10.20.0.50) or pve_ssh_target to open a terminal",
                    spec.name
                )
            })?;
            let cmd = build_ssh_command(&target, ssh_port, ssh_identity.as_deref(), None)?;
            Ok((
                cmd,
                spec.name.clone(),
                HostProviderKind::Proxmox,
                VmTerminalTransport::Ssh,
                format!("ssh {target}"),
                None,
            ))
        }
        HostProviderKind::Ssh | HostProviderKind::DigitalOcean | HostProviderKind::CloudVm => {
            let default_user = match spec.provider {
                HostProviderKind::Ssh => None,
                _ => Some("root"),
            };
            let target = explicit_ssh
                .or_else(|| infer_ssh_target(spec, default_user))
                .ok_or_else(|| {
                    format!(
                        "Host '{}' has no ssh_target configured; enter user@host to connect",
                        spec.name
                    )
                })?;
            let cmd = build_ssh_command(&target, ssh_port, ssh_identity.as_deref(), None)?;
            Ok((
                cmd,
                spec.name.clone(),
                spec.provider.clone(),
                VmTerminalTransport::Ssh,
                format!("ssh {target}"),
                None,
            ))
        }
    }
}

fn build_local_shell_command(
    cwd: &Path,
    project: Option<&Project>,
    sandbox_id: Option<&str>,
) -> CommandBuilder {
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|s| !s.trim().is_empty() && Path::new(s).is_file())
        .or_else(|| {
            ["/bin/bash", "/usr/bin/bash", "/bin/zsh", "/bin/sh"]
                .into_iter()
                .find(|p| Path::new(p).is_file())
                .map(String::from)
        })
        .unwrap_or_else(|| "/bin/sh".into());

    let mut cmd = CommandBuilder::new(&shell);
    if cwd.is_dir() {
        cmd.cwd(cwd);
    }
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    if let Some(p) = project {
        cmd.env("AE_PROJECT_ID", &p.id);
        cmd.env("AE_PROJECT_NAME", &p.name);
    }
    if let Some(sb) = sandbox_id.filter(|s| !s.trim().is_empty()) {
        cmd.env("AE_SANDBOX_ID", sb);
    }
    cmd
}

fn build_ssh_command(
    target: &str,
    port: Option<u64>,
    identity_file: Option<&str>,
    remote_cmd: Option<&str>,
) -> Result<CommandBuilder, String> {
    let target = crate::infra_registry::validate_ssh_target(target)?;
    let mut cmd = CommandBuilder::new("ssh");
    cmd.args([
        "-tt",
        "-o",
        "ServerAliveInterval=30",
        "-o",
        "ServerAliveCountMax=3",
    ]);
    if let Some(p) = port {
        cmd.arg("-p");
        cmd.arg(p.to_string());
    }
    if let Some(id_file) = identity_file.filter(|s| !s.trim().is_empty()) {
        cmd.arg("-i");
        cmd.arg(id_file);
    }
    cmd.arg("--");
    cmd.arg(target);
    if let Some(rc) = remote_cmd.filter(|s| !s.trim().is_empty()) {
        cmd.arg(rc);
    }
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    Ok(cmd)
}

fn config_str(cfg: &Value, key: &str) -> Option<String> {
    cfg.get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

fn infer_ssh_target(spec: &HostSpec, default_user: Option<&str>) -> Option<String> {
    let ssh_user = config_str(&spec.config, "ssh_user").or_else(|| default_user.map(String::from));
    let host = config_str(&spec.config, "ssh_host")
        .or_else(|| extract_remote_host(&spec.lockai_endpoint))?;
    if host.contains('@') {
        Some(host)
    } else if let Some(user) = ssh_user {
        Some(format!("{user}@{host}"))
    } else {
        Some(host)
    }
}

fn extract_remote_host(endpoint: &str) -> Option<String> {
    let trimmed = endpoint.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .or_else(|| trimmed.strip_prefix("ssh://"))
        .unwrap_or(trimmed);
    let authority = without_scheme.split('/').next()?.trim();
    if authority.is_empty() {
        return None;
    }
    let host_only = if authority.starts_with('[') {
        authority
            .split(']')
            .next()
            .map(|s| s.trim_start_matches('['))
            .unwrap_or(authority)
    } else {
        authority.split(':').next().unwrap_or(authority)
    };
    let lower = host_only.to_ascii_lowercase();
    if lower.is_empty() || lower == "localhost" || lower == "127.0.0.1" || lower == "::1" || lower == "0.0.0.0" {
        return None;
    }
    Some(host_only.to_string())
}

fn resolve_project_cwd(project: &Project) -> Option<PathBuf> {
    let candidates = [
        project.workspace_seed.as_deref(),
        project.metadata.get("git_local_path").map(String::as_str),
    ];
    for raw in candidates.into_iter().flatten() {
        let p = Path::new(raw.trim());
        if p.is_dir() {
            return Some(p.to_path_buf());
        }
    }
    None
}

// -----------------------------------------------------------------------------
// Axum HTTP & WebSocket Endpoints
// -----------------------------------------------------------------------------

/// `GET /api/v1/projects/{id}/vms` — list all VMs / hosts / containers associated with a project.
pub async fn api_list_project_vms(
    State(state): State<AppState>,
    AxumPath(project_id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    match state.vm_terminals.list_project_vms(&state, &project_id) {
        Ok(vms) => Ok(Json(json!({
            "ok": true,
            "project_id": project_id,
            "vms": vms,
        }))),
        Err(e) => Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": e })),
        )),
    }
}

#[derive(Debug, Deserialize)]
pub struct ListTerminalsQuery {
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub local_only: bool,
}

const PEER_TERMINALS_FRESH_TTL: Duration = Duration::from_secs(3);
const PEER_TERMINALS_STALE_TTL: Duration = Duration::from_secs(30);
const PEER_TERMINALS_PER_PEER_TIMEOUT: Duration = Duration::from_millis(5000);
// Match `peer_federation::FEDERATED_AGENTS_GRACE` (10m) so a busy/overloaded machine's
// terminals never disappear from the Sessions rail while its agent sessions remain visible.
const PEER_TERMINALS_GRACE: Duration = Duration::from_secs(10 * 60);

type PeerTerminalsCacheKey = (PathBuf, String);
type PeerTerminalsLastKnownKey = (PathBuf, String, String);

fn peer_terminals_cache(
) -> &'static Mutex<HashMap<PeerTerminalsCacheKey, (Instant, Vec<VmTerminalSession>)>> {
    static CACHE: OnceLock<Mutex<HashMap<PeerTerminalsCacheKey, (Instant, Vec<VmTerminalSession>)>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn peer_terminals_last_known(
) -> &'static Mutex<HashMap<PeerTerminalsLastKnownKey, (Instant, Vec<VmTerminalSession>)>> {
    static LAST_KNOWN: OnceLock<
        Mutex<HashMap<PeerTerminalsLastKnownKey, (Instant, Vec<VmTerminalSession>)>>,
    > = OnceLock::new();
    LAST_KNOWN.get_or_init(|| Mutex::new(HashMap::new()))
}

fn peer_terminals_in_flight() -> &'static Mutex<HashSet<PeerTerminalsCacheKey>> {
    static IN_FLIGHT: OnceLock<Mutex<HashSet<PeerTerminalsCacheKey>>> = OnceLock::new();
    IN_FLIGHT.get_or_init(|| Mutex::new(HashSet::new()))
}

struct PeerTerminalsInFlightGuard(PeerTerminalsCacheKey);

impl Drop for PeerTerminalsInFlightGuard {
    fn drop(&mut self) {
        if let Ok(mut set) = peer_terminals_in_flight().lock() {
            set.remove(&self.0);
        }
    }
}

pub(crate) fn invalidate_peer_terminals_cache_for_db(db_path: &Path) {
    if let Ok(mut cache) = peer_terminals_cache().lock() {
        cache.retain(|(p, _), _| p != db_path);
    }
    if let Ok(mut last) = peer_terminals_last_known().lock() {
        last.retain(|(p, _, _), _| p != db_path);
    }
}

fn merge_peer_terminals_with_last_known(
    db_path: &Path,
    project_key: &str,
    fresh: HashMap<String, Vec<VmTerminalSession>>,
    known_infras: &HashSet<String>,
    now: Instant,
) -> Vec<VmTerminalSession> {
    let mut out = Vec::new();
    let mut guard = peer_terminals_last_known()
        .lock()
        .unwrap_or_else(|e| e.into_inner());

    for (infra_id, list) in fresh {
        guard.insert(
            (db_path.to_path_buf(), project_key.to_string(), infra_id),
            (now, list),
        );
    }

    guard.retain(|(p, pk, infra_id), (seen_at, _)| {
        if p != db_path || pk != project_key {
            return true;
        }
        known_infras.contains(infra_id) && now.saturating_duration_since(*seen_at) <= PEER_TERMINALS_GRACE
    });

    // Security (PR242-R7-L2): Bound total `peer_terminals_last_known` entries across all keys.
    if guard.len() > MAX_PEER_TERMINALS_LAST_KNOWN_ENTRIES {
        guard.retain(|_, (seen_at, _)| now.saturating_duration_since(*seen_at) <= PEER_TERMINALS_GRACE);
        if guard.len() > MAX_PEER_TERMINALS_LAST_KNOWN_ENTRIES {
            let mut by_age: Vec<(PeerTerminalsLastKnownKey, Instant)> = guard
                .iter()
                .map(|(k, (at, _))| (k.clone(), *at))
                .collect();
            by_age.sort_by_key(|(_, at)| *at);
            let excess = guard.len() - MAX_PEER_TERMINALS_LAST_KNOWN_ENTRIES;
            for (old_key, _) in by_age.into_iter().take(excess) {
                guard.remove(&old_key);
            }
        }
    }

    for ((p, pk, _), (_, list)) in guard.iter() {
        if p == db_path && pk == project_key {
            out.extend(list.iter().cloned());
        }
    }
    out.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    out
}

/// Parse a peer `/api/v1/terminals` JSON body strictly: only returns `Some(list)` when the
/// peer returned a valid, non-error payload containing a `"terminals"` array. Error JSON
/// payloads (e.g. `{"ok": false, "error": "overloaded"}`) return `None` so callers retain
/// last-known terminals instead of wiping them with `[]`.
fn parse_peer_terminals_response(
    body: &Value,
    infra_id: &str,
    infra_name: &str,
) -> Option<Vec<VmTerminalSession>> {
    if body.get("ok").and_then(|v| v.as_bool()) == Some(false) {
        return None;
    }
    let arr = body.get("terminals")?.as_array()?;
    let mut out = Vec::with_capacity(arr.len().min(MAX_TERMINALS_PER_PEER));
    for item in arr.iter().take(MAX_TERMINALS_PER_PEER) {
        if let Ok(t) = serde_json::from_value::<VmTerminalSession>(item.clone()) {
            // Security (PR242-R7-H2): Reject peer-returned terminal IDs containing `__`,
            // path traversal, or control/query chars before rewriting/routing.
            if !validate_remote_terminal_id(&t.id) {
                tracing::warn!(
                    infra_id = %infra_id,
                    remote_term_id = %t.id,
                    "ignoring peer terminal with unsafe remote ID"
                );
                continue;
            }
            out.push(rewrite_peer_terminal_meta(t, infra_id, infra_name));
        }
    }
    Some(out)
}

fn peer_terminals_cache_timestamp(
    now: Instant,
    had_failure: bool,
    fresh_empty: bool,
) -> Option<Instant> {
    if had_failure && fresh_empty {
        // Never poison the cache with `[]` for 30s when peers failed, timed out, or are still
        // restarting after an update.
        return None;
    }
    if had_failure {
        // Serve surviving peers' terminals right away, but mark the entry immediately stale so
        // the next request triggers a background refresh to pick up recovering peers promptly.
        return Some(now.checked_sub(PEER_TERMINALS_FRESH_TTL).unwrap_or(now));
    }
    Some(now)
}

fn build_peer_terminals_list_path(project_key: &str) -> String {
    if project_key.is_empty() {
        "/api/v1/terminals?local_only=true".to_string()
    } else {
        let encoded = crate::net_security::percent_encode_query_value(project_key);
        format!("/api/v1/terminals?local_only=true&project_id={encoded}")
    }
}

/// Fetch live terminals from all reachable peer daemons with **per-peer** bounded timeouts
/// (matching `peer_federation::fetch_federated_agents`) so one sleeping/unreachable peer NEVER
/// cancels or wipes out healthy peers' terminals, and retain last-known terminals per peer for
/// `PEER_TERMINALS_GRACE` across brief sleep/network blips.
async fn fetch_peer_terminals_bounded(
    state: &AppState,
    project_id: Option<&str>,
) -> (Vec<VmTerminalSession>, bool) {
    let project_key = project_id.map(str::trim).unwrap_or("").to_string();
    let query_path = build_peer_terminals_list_path(&project_key);

    let all_infras = state.store.list_managed_infras().unwrap_or_default();
    let known_infras: HashSet<String> = all_infras.iter().map(|i| i.id.clone()).collect();
    let has_remote_infras = all_infras
        .iter()
        .any(|i| !crate::infra_registry::is_self_machine_infra(state, i));

    let peers = crate::peer_federation::discover_peer_daemons(state).await;
    if peers.is_empty() {
        let merged = merge_peer_terminals_with_last_known(
            &state.config.db_path,
            &project_key,
            HashMap::new(),
            &known_infras,
            Instant::now(),
        );
        // If remote infras are configured but none are reachable yet (e.g. daemon just restarted
        // or peers are mid-update), signal `had_failure = true` so `[]` is NOT cached for 30s.
        return (merged, has_remote_infras);
    }

    let results: Vec<_> = futures_util::stream::iter(peers)
        .map(|peer| {
            let st = state.clone();
            let path = query_path.clone();
            async move {
                let res = tokio::time::timeout(
                    PEER_TERMINALS_PER_PEER_TIMEOUT,
                    crate::peer_federation::proxy_peer_get(&st, &peer, &path),
                )
                .await;
                match res {
                    Ok(Ok(body)) => match parse_peer_terminals_response(
                        &body,
                        &peer.infra_id,
                        &peer.infra_name,
                    ) {
                        Some(rewritten) => {
                            let mut accepted = Vec::with_capacity(rewritten.len());
                            for term in rewritten {
                                let remote_id = term
                                    .id
                                    .strip_prefix(&format!("{PEER_TERMINAL_PREFIX}{}__", peer.infra_id))
                                    .unwrap_or("")
                                    .to_string();
                                if st.vm_terminals.record_peer_route(
                                    &term.id,
                                    &peer.infra_id,
                                    &remote_id,
                                ) {
                                    accepted.push(term);
                                }
                            }
                            (Some((peer.infra_id, accepted)), false)
                        }
                        None => (None, true),
                    },
                    Ok(Err(_)) => (None, true),
                    Err(_) => (None, true),
                }
            }
        })
        .buffer_unordered(MAX_PEER_TERMINALS_CONCURRENCY)
        .collect()
        .await;
    let mut fresh = HashMap::new();
    let mut had_failure = false;
    for (entry, failed) in results {
        if failed {
            had_failure = true;
        }
        if let Some((infra_id, list)) = entry {
            fresh.insert(infra_id, list);
        }
    }

    let merged = merge_peer_terminals_with_last_known(
        &state.config.db_path,
        &project_key,
        fresh,
        &known_infras,
        Instant::now(),
    );
    (merged, had_failure)
}

/// `GET /api/v1/terminals` — list active persistent VM terminal sessions (local + live peers).
/// Uses a 3s stale-while-revalidate cache and caps peer discovery + proxy fan-out under a single
/// bounded per-peer timeout so opening WorkView never stalls on offline/slow peers.
pub async fn api_list_terminals(
    State(state): State<AppState>,
    Query(q): Query<ListTerminalsQuery>,
) -> Json<Value> {
    let mut terminals = state.vm_terminals.list(q.project_id.as_deref());
    if !q.local_only {
        let cache_key: PeerTerminalsCacheKey = (
            state.config.db_path.clone(),
            q.project_id
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .to_string(),
        );
        let cached = peer_terminals_cache()
            .lock()
            .ok()
            .and_then(|map| map.get(&cache_key).map(|(at, list)| (at.elapsed(), list.clone())));

        let remote_terminals = match cached {
            Some((age, list)) if age < PEER_TERMINALS_FRESH_TTL => list,
            Some((age, list)) if age < PEER_TERMINALS_STALE_TTL => {
                let should_spawn = peer_terminals_in_flight()
                    .lock()
                    .map(|mut set| set.insert(cache_key.clone()))
                    .unwrap_or(false);
                if should_spawn {
                    let st_bg = state.clone();
                    let pid_bg = q.project_id.clone();
                    let key_bg = cache_key.clone();
                    tokio::spawn(async move {
                        let _guard = PeerTerminalsInFlightGuard(key_bg.clone());
                        let (fresh, had_failure) =
                            fetch_peer_terminals_bounded(&st_bg, pid_bg.as_deref()).await;
                        if let Some(ts) = peer_terminals_cache_timestamp(
                            Instant::now(),
                            had_failure,
                            fresh.is_empty(),
                        ) {
                            if let Ok(mut map) = peer_terminals_cache().lock() {
                                if map.len() > 64 {
                                    map.retain(|_, (at, _)| at.elapsed() < PEER_TERMINALS_STALE_TTL);
                                }
                                map.insert(key_bg, (ts, fresh));
                            }
                        }
                    });
                }
                list
            }
            _ => {
                let (fresh, had_failure) =
                    fetch_peer_terminals_bounded(&state, q.project_id.as_deref()).await;
                if let Some(ts) =
                    peer_terminals_cache_timestamp(Instant::now(), had_failure, fresh.is_empty())
                {
                    if let Ok(mut map) = peer_terminals_cache().lock() {
                        if map.len() > 64 {
                            map.retain(|_, (at, _)| at.elapsed() < PEER_TERMINALS_STALE_TTL);
                        }
                        map.insert(cache_key, (ts, fresh.clone()));
                    }
                }
                fresh
            }
        };

        if !remote_terminals.is_empty() {
            terminals.extend(remote_terminals);
            terminals.sort_by(|a, b| a.created_at.cmp(&b.created_at));
        }
    }
    Json(json!({
        "ok": true,
        "terminals": terminals,
    }))
}

/// `POST /api/v1/terminals` — spawn a new persistent interactive VM/Host terminal session.
/// When `host_id` targets a live federated peer `metrodeck-daemon` (e.g. `homelab`), creates
/// the shell natively on that peer over OIDC/pairing peer federation instead of requiring SSH.
pub async fn api_create_terminal(
    State(state): State<AppState>,
    Json(req): Json<CreateVmTerminalRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if !req.save_ssh_target {
        if let Some(raw_host) = req
            .host_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !is_local_terminal_host_id(s))
        {
            let target_id = raw_host.strip_prefix("infra:").unwrap_or(raw_host);
            if let Some(peer) =
                crate::peer_federation::find_peer_for_target_infra(&state, target_id).await
            {
                let binding_cwd = req
                    .project_id
                    .as_deref()
                    .and_then(|pid| state.store.get_project(pid).ok())
                    .and_then(|proj| {
                        proj.infra_bindings
                            .into_iter()
                            .find(|b| b.infra_id == peer.infra_id)
                            .and_then(|b| b.workspace_path)
                    })
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let peer_cwd = binding_cwd.or_else(|| {
                    req.cwd
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && !looks_like_windows_drive_path(s))
                        .map(String::from)
                });
                let peer_payload = json!({
                    "project_id": req.project_id,
                    "host_id": "local-default",
                    "sandbox_id": req.sandbox_id,
                    "label": req.label,
                    "cwd": peer_cwd,
                    "cols": req.cols,
                    "rows": req.rows,
                });
                match crate::peer_federation::proxy_peer_post(
                    &state,
                    &peer,
                    "/api/v1/terminals",
                    Some(&peer_payload),
                )
                .await
                {
                    Ok(body) => {
                        if let Some(term_val) = body.get("terminal").cloned() {
                            if let Ok(remote_term) =
                                serde_json::from_value::<VmTerminalSession>(term_val)
                            {
                                if !validate_remote_terminal_id(&remote_term.id) {
                                    return Err((
                                        StatusCode::BAD_GATEWAY,
                                        Json(json!({
                                            "ok": false,
                                            "error": "peer daemon returned an unsafe terminal id"
                                        })),
                                    ));
                                }
                                let remote_id = remote_term.id.clone();
                                let rewritten = rewrite_peer_terminal_meta(
                                    remote_term,
                                    &peer.infra_id,
                                    &peer.infra_name,
                                );
                                if !state.vm_terminals.record_peer_route(
                                    &rewritten.id,
                                    &peer.infra_id,
                                    &remote_id,
                                ) {
                                    return Err((
                                        StatusCode::BAD_GATEWAY,
                                        Json(json!({
                                            "ok": false,
                                            "error": "peer terminal route collision rejected"
                                        })),
                                    ));
                                }
                                invalidate_peer_terminals_cache_for_db(&state.config.db_path);
                                let _ = state.store.append_event(
                                    "terminal.created",
                                    Some(rewritten.id.clone()),
                                    rewritten.project_id.clone(),
                                    json!({
                                        "terminal": rewritten,
                                        "_relayed_from_infra_id": peer.infra_id,
                                    }),
                                );
                                return Ok(Json(json!({
                                    "ok": true,
                                    "terminal": rewritten,
                                })));
                            }
                        }
                        let msg = body
                            .get("error")
                            .and_then(|v| v.as_str())
                            .unwrap_or("peer daemon returned an invalid terminal payload")
                            .to_string();
                        return Err((
                            StatusCode::BAD_GATEWAY,
                            Json(json!({ "ok": false, "error": msg })),
                        ));
                    }
                    Err(e) => {
                        return Err((
                            StatusCode::BAD_GATEWAY,
                            Json(json!({
                                "ok": false,
                                "error": format!(
                                    "failed to open terminal on peer '{}': {e}",
                                    peer.infra_name
                                )
                            })),
                        ));
                    }
                }
            }
        }
    }

    match state.vm_terminals.create(&state, req).await {
        Ok(terminal) => Ok(Json(json!({
            "ok": true,
            "terminal": terminal,
        }))),
        Err(e) => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e })),
        )),
    }
}

/// `DELETE /api/v1/terminals/{id}` — terminate and remove a VM terminal session.
pub async fn api_close_terminal(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Json<Value> {
    if let Some((infra_id, remote_id)) = state.vm_terminals.resolve_peer_route(&id) {
        let closed = if let Some(peer) =
            crate::peer_federation::find_peer_for_target_infra(&state, &infra_id).await
        {
            crate::peer_federation::proxy_peer_delete(
                &state,
                &peer,
                &format!("/api/v1/terminals/{remote_id}"),
            )
            .await
            .is_ok()
        } else {
            false
        };
        if closed {
            state.vm_terminals.remove_peer_route(&id);
        }
        invalidate_peer_terminals_cache_for_db(&state.config.db_path);
        if closed {
            let _ = state.store.append_event(
                "terminal.closed",
                Some(id.clone()),
                None,
                json!({
                    "id": id,
                    "closed": true,
                    "_relayed_from_infra_id": infra_id,
                }),
            );
        }
        return Json(json!({
            "ok": true,
            "id": id,
            "closed": closed,
        }));
    }
    let existing_project_id = state
        .vm_terminals
        .get(&id)
        .and_then(|t| t.snapshot_meta().project_id);
    let closed = state.vm_terminals.close_with_store(&state, &id);
    if closed {
        let _ = state.store.append_event(
            "terminal.closed",
            Some(id.clone()),
            existing_project_id,
            json!({
                "id": id,
                "closed": true,
            }),
        );
    }
    Json(json!({
        "ok": true,
        "id": id,
        "closed": closed,
    }))
}

#[derive(Debug, Deserialize)]
pub struct VmTerminalWsQuery {
    #[serde(default = "default_cols")]
    pub cols: u16,
    #[serde(default = "default_rows")]
    pub rows: u16,
}

fn default_cols() -> u16 {
    120
}

fn default_rows() -> u16 {
    36
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WsClientControl {
    Resize { cols: u16, rows: u16 },
    Input { data: String },
}

/// `GET /api/v1/terminals/{id}/ws` — live interactive WebSocket PTY stream for a VM terminal.
pub async fn api_terminal_ws(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<VmTerminalWsQuery>,
    oidc: Option<Extension<crate::auth::VerifiedOidcIdentity>>,
    verified_op: Option<Extension<crate::auth::VerifiedOperatorAuth>>,
) -> impl IntoResponse {
    if state.config.auth_mode != metrodeck_protocol::InfraAuthMode::Disabled
        && verified_op.is_none()
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "ok": false,
                "error": "verified authentication is required for terminal WebSocket"
            })),
        )
            .into_response();
    }
    let auth_identity = oidc.map(|e| e.0);
    let pairing_hash = if auth_identity.is_none()
        && state.config.auth_mode != metrodeck_protocol::InfraAuthMode::Disabled
    {
        crate::auth::current_pairing_token_hash(&state)
    } else {
        None
    };
    ws.max_message_size(crate::net_security::PEER_WS_MAX_MESSAGE_BYTES)
        .max_frame_size(crate::net_security::PEER_WS_MAX_FRAME_BYTES)
        .on_upgrade(move |socket| {
            handle_terminal_ws(socket, state, id, q.cols, q.rows, auth_identity, pairing_hash)
        })
        .into_response()
}

async fn connect_peer_terminal_ws(
    state: &AppState,
    peer: &crate::peer_federation::PeerDaemon,
    remote_id: &str,
    cols: u16,
    rows: u16,
) -> Result<
    tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    String,
> {
    if !validate_remote_terminal_id(remote_id) {
        return Err("invalid remote terminal ID".into());
    }
    let ws_path_and_query = format!("/api/v1/terminals/{remote_id}/ws?cols={cols}&rows={rows}");
    crate::net_security::connect_hardened_peer_ws(
        state,
        peer,
        &ws_path_and_query,
        crate::net_security::PEER_WS_MAX_MESSAGE_BYTES,
    )
    .await
}

async fn relay_peer_terminal_ws(
    mut socket: WebSocket,
    state: AppState,
    infra_id: String,
    remote_id: String,
    cols: u16,
    rows: u16,
    auth_identity: Option<crate::auth::VerifiedOidcIdentity>,
    pairing_hash: Option<String>,
) {
    use tokio_tungstenite::tungstenite::Message as PeerMsg;

    if !crate::auth::is_ws_identity_active(
        &state,
        auth_identity.as_ref(),
        pairing_hash.as_deref(),
    ) {
        let _ = socket.send(Message::Close(None)).await;
        return;
    }

    let Some(peer) = crate::peer_federation::find_peer_for_target_infra(&state, &infra_id).await
    else {
        let _ = socket
            .send(Message::Text(
                format!("\r\n\x1b[31m[peer '{infra_id}' is offline or unreachable]\x1b[0m\r\n")
                    .into(),
            ))
            .await;
        return;
    };

    let upstream = match connect_peer_terminal_ws(&state, &peer, &remote_id, cols, rows).await {
        Ok(s) => s,
        Err(e) => {
            let _ = socket
                .send(Message::Text(
                    format!("\r\n\x1b[31m[{e}]\x1b[0m\r\n").into(),
                ))
                .await;
            return;
        }
    };

    let (mut client_tx, mut client_rx) = socket.split();
    let (mut peer_tx, mut peer_rx) = upstream.split();

    let peer_infra_id = peer.infra_id.clone();
    let peer_infra_name = peer.infra_name.clone();
    let mut saw_attached = false;
    let mut last_activity = Instant::now();

    let mut auth_check_interval =
        tokio::time::interval(crate::net_security::PEER_WS_AUTH_CHECK_INTERVAL);
    auth_check_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    auth_check_interval.tick().await;

    let mut ping_interval = tokio::time::interval(crate::net_security::PEER_WS_PING_INTERVAL);
    ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ping_interval.tick().await;

    loop {
        tokio::select! {
            _ = auth_check_interval.tick() => {
                if !crate::auth::is_ws_identity_active(
                    &state,
                    auth_identity.as_ref(),
                    pairing_hash.as_deref(),
                ) {
                    let _ = tokio::time::timeout(
                        crate::net_security::PEER_WS_WRITE_TIMEOUT,
                        client_tx.send(Message::Text(
                            "\r\n\x1b[31m[session expired or revoked]\x1b[0m\r\n".into(),
                        )),
                    )
                    .await;
                    break;
                }
                if last_activity.elapsed() > crate::net_security::PEER_WS_IDLE_TIMEOUT {
                    break;
                }
            }
            _ = ping_interval.tick() => {
                let c_ping = tokio::time::timeout(
                    crate::net_security::PEER_WS_WRITE_TIMEOUT,
                    client_tx.send(Message::Ping(b"ae-term".to_vec().into())),
                )
                .await;
                let p_ping = tokio::time::timeout(
                    crate::net_security::PEER_WS_WRITE_TIMEOUT,
                    peer_tx.send(PeerMsg::Ping(b"ae-term".to_vec().into())),
                )
                .await;
                if !matches!(c_ping, Ok(Ok(()))) || !matches!(p_ping, Ok(Ok(()))) {
                    break;
                }
            }
            maybe_peer = peer_rx.next() => {
                let Some(Ok(msg)) = maybe_peer else {
                    break;
                };
                last_activity = Instant::now();
                let out = match msg {
                    PeerMsg::Binary(bin) => Message::Binary(bin.to_vec().into()),
                    PeerMsg::Text(txt) => {
                        let s = txt.as_str();
                        let outgoing = if !saw_attached
                            && s.len() <= MAX_ATTACHED_FRAME_BYTES
                            && s.starts_with('{')
                        {
                            saw_attached = true;
                            if let Ok(mut v) = serde_json::from_str::<Value>(s) {
                                if v.get("type").and_then(|t| t.as_str()) == Some("attached") {
                                    if let Some(term_val) = v.get("terminal").cloned() {
                                        if let Ok(term) =
                                            serde_json::from_value::<VmTerminalSession>(term_val)
                                        {
                                            if validate_remote_terminal_id(&term.id) {
                                                let rid = term.id.clone();
                                                let rewritten = rewrite_peer_terminal_meta(
                                                    term,
                                                    &peer_infra_id,
                                                    &peer_infra_name,
                                                );
                                                let _ = state.vm_terminals.record_peer_route(
                                                    &rewritten.id,
                                                    &peer_infra_id,
                                                    &rid,
                                                );
                                                if let Ok(rw) = serde_json::to_value(rewritten) {
                                                    v["terminal"] = rw;
                                                }
                                            }
                                        }
                                    }
                                }
                                v.to_string()
                            } else {
                                s.to_string()
                            }
                        } else {
                            saw_attached = true;
                            s.to_string()
                        };
                        Message::Text(outgoing.into())
                    }
                    PeerMsg::Ping(p) => Message::Ping(p.to_vec().into()),
                    PeerMsg::Pong(p) => Message::Pong(p.to_vec().into()),
                    PeerMsg::Close(_) => break,
                    _ => continue,
                };
                if !matches!(
                    tokio::time::timeout(
                        crate::net_security::PEER_WS_WRITE_TIMEOUT,
                        client_tx.send(out),
                    )
                    .await,
                    Ok(Ok(()))
                ) {
                    break;
                }
            }
            maybe_client = client_rx.next() => {
                let Some(Ok(msg)) = maybe_client else {
                    break;
                };
                last_activity = Instant::now();
                if matches!(msg, Message::Text(_) | Message::Binary(_))
                    && !crate::auth::is_ws_identity_active(
                        &state,
                        auth_identity.as_ref(),
                        pairing_hash.as_deref(),
                    )
                {
                    let _ = tokio::time::timeout(
                        crate::net_security::PEER_WS_WRITE_TIMEOUT,
                        client_tx.send(Message::Text(
                            "\r\n\x1b[31m[session expired or revoked]\x1b[0m\r\n".into(),
                        )),
                    )
                    .await;
                    break;
                }
                let out = match msg {
                    Message::Text(txt) => PeerMsg::Text(txt.to_string().into()),
                    Message::Binary(bin) => PeerMsg::Binary(bin.to_vec().into()),
                    Message::Ping(p) => PeerMsg::Ping(p.to_vec().into()),
                    Message::Pong(p) => PeerMsg::Pong(p.to_vec().into()),
                    Message::Close(_) => {
                        let _ = tokio::time::timeout(
                            crate::net_security::PEER_WS_WRITE_TIMEOUT,
                            peer_tx.send(PeerMsg::Close(None)),
                        )
                        .await;
                        break;
                    }
                };
                if !matches!(
                    tokio::time::timeout(
                        crate::net_security::PEER_WS_WRITE_TIMEOUT,
                        peer_tx.send(out),
                    )
                    .await,
                    Ok(Ok(()))
                ) {
                    break;
                }
            }
        }
    }

    let _ = tokio::time::timeout(
        Duration::from_secs(2),
        peer_tx.send(PeerMsg::Close(None)),
    )
    .await;
    let _ = tokio::time::timeout(Duration::from_secs(2), peer_tx.close()).await;
    let _ = tokio::time::timeout(
        Duration::from_secs(2),
        client_tx.send(Message::Close(None)),
    )
    .await;
}

async fn handle_terminal_ws(
    mut socket: WebSocket,
    state: AppState,
    id: String,
    cols: u16,
    rows: u16,
    auth_identity: Option<crate::auth::VerifiedOidcIdentity>,
    pairing_hash: Option<String>,
) {
    if !crate::auth::is_ws_identity_active(
        &state,
        auth_identity.as_ref(),
        pairing_hash.as_deref(),
    ) {
        let _ = socket.send(Message::Close(None)).await;
        return;
    }

    if let Some((infra_id, remote_id)) = state.vm_terminals.resolve_peer_route(&id) {
        relay_peer_terminal_ws(
            socket,
            state,
            infra_id,
            remote_id,
            cols,
            rows,
            auth_identity,
            pairing_hash,
        )
        .await;
        return;
    }

    let Some(live) = state.vm_terminals.get(&id) else {
        let _ = socket
            .send(Message::Text(
                format!("\r\n\x1b[31m[terminal '{id}' not found or already closed]\x1b[0m\r\n")
                    .into(),
            ))
            .await;
        return;
    };

    live.resize(cols, rows);
    let mut rx = live.tx.subscribe();
    let initial_scrollback = live.snapshot_scrollback();
    let meta = live.snapshot_meta();

    let (mut ws_tx, mut ws_rx) = socket.split();

    let meta_frame = json!({
        "type": "attached",
        "terminal": meta,
    })
    .to_string();
    let _ = ws_tx.send(Message::Text(meta_frame.into())).await;

    if !initial_scrollback.is_empty() {
        let _ = ws_tx.send(Message::Binary(initial_scrollback.into())).await;
    }

    let mut send_task = tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(mut chunk) => {
                    while chunk.len() < 65536 {
                        match rx.try_recv() {
                            Ok(more) => chunk.extend_from_slice(&more),
                            Err(_) => break,
                        }
                    }
                    if ws_tx.send(Message::Binary(chunk.into())).await.is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
        let _ = ws_tx.send(Message::Close(None)).await;
    });

    let mut auth_check_interval =
        tokio::time::interval(crate::net_security::PEER_WS_AUTH_CHECK_INTERVAL);
    auth_check_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    auth_check_interval.tick().await;

    loop {
        tokio::select! {
            _ = &mut send_task => {
                break;
            }
            _ = auth_check_interval.tick() => {
                if !crate::auth::is_ws_identity_active(
                    &state,
                    auth_identity.as_ref(),
                    pairing_hash.as_deref(),
                ) {
                    break;
                }
            }
            maybe_msg = ws_rx.next() => {
                let Some(Ok(msg)) = maybe_msg else {
                    break;
                };
                if matches!(msg, Message::Text(_) | Message::Binary(_))
                    && !crate::auth::is_ws_identity_active(
                        &state,
                        auth_identity.as_ref(),
                        pairing_hash.as_deref(),
                    )
                {
                    break;
                }
                match msg {
                    Message::Text(txt) => {
                        let s = txt.as_str();
                        if s.starts_with('{') {
                            if let Ok(ctrl) = serde_json::from_str::<WsClientControl>(s) {
                                match ctrl {
                                    WsClientControl::Resize { cols, rows } => {
                                        live.resize(cols, rows);
                                        continue;
                                    }
                                    WsClientControl::Input { data } => {
                                        live.write_input(data.as_bytes());
                                        continue;
                                    }
                                }
                            }
                        }
                        live.write_input(s.as_bytes());
                    }
                    Message::Binary(bin) => {
                        live.write_input(&bin);
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
        }
    }

    send_task.abort();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_terminal_id_round_trips_and_rejects_unsafe_values() {
        let encoded = encode_peer_terminal_id("host-homelab-abc123", "term_019abc");
        assert_eq!(encoded, "peer__host-homelab-abc123__term_019abc");
        assert_eq!(
            parse_peer_terminal_id(&encoded),
            Some(("host-homelab-abc123".into(), "term_019abc".into()))
        );
        assert_eq!(parse_peer_terminal_id("term_local_123"), None);
        assert_eq!(parse_peer_terminal_id("peer__../bad__term_1"), None);
        assert_eq!(parse_peer_terminal_id("peer__host__"), None);
    }

    #[tokio::test]
    async fn peer_federated_terminal_creates_lists_relays_ws_and_closes_without_ssh() {
        use axum::routing::{delete, get, post};
        use axum::Router;
        use metrodeck_protocol::{
            HealthState, InfraAuthMode, InfraConnectivityMode, InfraEndpointCandidate,
            InfraEndpointKind, InfraSetupState, ManagedInfraMode, ManagedInfraSpec,
            SessionAllocationMode,
        };
        use tokio_tungstenite::tungstenite::Message as PeerMsg;

        let remote_terms = Arc::new(Mutex::new(Vec::<VmTerminalSession>::new()));
        let rt_create = remote_terms.clone();
        let rt_list = remote_terms.clone();
        let rt_del = remote_terms.clone();

        let peer_router = Router::new()
            .route(
                "/health",
                get(|| async {
                    Json(json!({
                        "ok": true,
                        "service": "metrodeck",
                        "instance_id": "peer-mock-homelab-1",
                        "version": "0.3.8",
                        "auth_mode": "disabled"
                    }))
                }),
            )
            .route(
                "/infra/v1/info",
                get(|| async {
                    Json(json!({
                        "ok": true,
                        "kind": "host_node",
                        "version": "0.3.8",
                        "auth_mode": "disabled"
                    }))
                }),
            )
            .route(
                "/api/v1/terminals",
                post(move |Json(req): Json<CreateVmTerminalRequest>| {
                    let store = rt_create.clone();
                    async move {
                        assert_eq!(req.host_id.as_deref(), Some("local-default"));
                        let sess = VmTerminalSession {
                            id: "term_peer_echo1".into(),
                            label: req.label.unwrap_or_else(|| "homelab".into()),
                            project_id: req.project_id,
                            host_id: "local-default".into(),
                            host_name: "Local Shell".into(),
                            provider: HostProviderKind::Local,
                            transport: VmTerminalTransport::LocalShell,
                            target_summary: "/home/devuser".into(),
                            sandbox_id: None,
                            cwd: Some("/home/devuser".into()),
                            status: VmTerminalStatus::Running,
                            exit_code: None,
                            cols: req.cols.unwrap_or(120),
                            rows: req.rows.unwrap_or(36),
                            created_at: Utc::now(),
                        };
                        store.lock().unwrap().push(sess.clone());
                        Json(json!({ "ok": true, "terminal": sess }))
                    }
                })
                .get(move || {
                    let store = rt_list.clone();
                    async move {
                        let list = store.lock().unwrap().clone();
                        Json(json!({ "ok": true, "terminals": list }))
                    }
                }),
            )
            .route(
                "/api/v1/terminals/{id}",
                delete(move |AxumPath(id): AxumPath<String>| {
                    let store = rt_del.clone();
                    async move {
                        let mut g = store.lock().unwrap();
                        let before = g.len();
                        g.retain(|t| t.id != id);
                        Json(json!({ "ok": true, "id": id, "closed": g.len() < before }))
                    }
                }),
            )
            .route(
                "/api/v1/terminals/{id}/ws",
                get(|ws: WebSocketUpgrade, AxumPath(id): AxumPath<String>| async move {
                    ws.on_upgrade(move |mut sock| async move {
                        let attached = json!({
                            "type": "attached",
                            "terminal": {
                                "id": id,
                                "label": "homelab",
                                "host_id": "local-default",
                                "host_name": "Local Shell",
                                "provider": "local",
                                "transport": "local_shell",
                                "target_summary": "/home/devuser",
                                "status": "running",
                                "cols": 120,
                                "rows": 36,
                                "created_at": Utc::now(),
                            }
                        })
                        .to_string();
                        let _ = sock.send(Message::Text(attached.into())).await;
                        if let Some(Ok(Message::Text(msg))) = sock.next().await {
                            let echoed = format!("ECHO:{}", msg.as_str());
                            let _ = sock.send(Message::Binary(echoed.into_bytes().into())).await;
                        }
                    })
                }),
            );

        let peer_listener = tokio::net::TcpListener::bind("[::1]:0").await.unwrap();
        let peer_addr = peer_listener.local_addr().unwrap();
        let peer_url = format!("http://[::1]:{}", peer_addr.port());
        let peer_task = tokio::spawn(async move {
            let _ = axum::serve(peer_listener, peer_router).await;
        });

        let tmp = std::env::temp_dir().join(format!("mdt-peer-term-{}", Uuid::new_v4()));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());
        let now = Utc::now();
        state
            .store
            .upsert_managed_infra(ManagedInfraSpec {
                id: "host-homelab-test".into(),
                name: "homelab".into(),
                mode: ManagedInfraMode::HostNode,
                endpoint: peer_url.clone(),
                endpoints: vec![InfraEndpointCandidate {
                    kind: InfraEndpointKind::Lan,
                    url: peer_url.clone(),
                    priority: 10,
                }],
                connectivity: InfraConnectivityMode::LanOnly,
                auth_mode: InfraAuthMode::Disabled,
                oidc: None,
                allocation_mode: SessionAllocationMode::SharedHost,
                drivers: vec!["local".into()],
                has_credentials: false,
                health: HealthState::Healthy,
                version: Some("0.3.8".into()),
                last_seen_at: Some(now),
                setup_state: Some(InfraSetupState::Ready),
                setup_error: None,
                setup_steps: vec![],
                last_setup_at: Some(now),
                strict_mode: false,
                ssh_target: None,
                ssh_port: None,
                ssh_secret_id: None,
                compute_policy: Default::default(),
                tags: vec![],
                metadata: Default::default(),
                created_at: now,
                updated_at: now,
            })
            .unwrap();

        // 1. Create terminal on homelab -> routed to peer daemon, zero SSH!
        let created = api_create_terminal(
            State(state.clone()),
            Json(CreateVmTerminalRequest {
                project_id: None,
                host_id: Some("host-homelab-test".into()),
                sandbox_id: None,
                label: Some("homelab shell".into()),
                ssh_target: None,
                cwd: Some(r"M:\Development\windows-only".into()),
                cols: Some(100),
                rows: Some(30),
                save_ssh_target: false,
            }),
        )
        .await
        .expect("peer terminal creation should succeed")
        .0;
        let term_id = created["terminal"]["id"].as_str().unwrap().to_string();
        assert_eq!(term_id, "peer__host-homelab-test__term_peer_echo1");
        assert_eq!(created["terminal"]["host_id"], "host-homelab-test");
        assert_eq!(created["terminal"]["host_name"], "homelab");

        // 2. List terminals includes the federated peer terminal
        let listed = api_list_terminals(
            State(state.clone()),
            Query(ListTerminalsQuery {
                project_id: None,
                local_only: false,
            }),
        )
        .await
        .0;
        let arr = listed["terminals"].as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["id"], term_id);

        // 3. Local WS endpoint relays bidirectionally to the peer daemon WS!
        let local_router = Router::new()
            .route("/api/v1/terminals/{id}/ws", get(api_terminal_ws))
            .with_state(state.clone());
        let local_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local_addr = local_listener.local_addr().unwrap();
        let local_task = tokio::spawn(async move {
            let _ = axum::serve(local_listener, local_router).await;
        });

        let ws_url = format!("ws://{local_addr}/api/v1/terminals/{term_id}/ws?cols=100&rows=30");
        let (mut ws_stream, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
        let first = ws_stream.next().await.unwrap().unwrap();
        let attached_json: Value = serde_json::from_str(first.to_text().unwrap()).unwrap();
        assert_eq!(attached_json["type"], "attached");
        assert_eq!(attached_json["terminal"]["id"], term_id);
        assert_eq!(attached_json["terminal"]["host_name"], "homelab");

        ws_stream
            .send(PeerMsg::Text("whoami\n".into()))
            .await
            .unwrap();
        let second = ws_stream.next().await.unwrap().unwrap();
        assert_eq!(second.into_data().as_ref(), b"ECHO:whoami\n");

        // 4. Close terminal forwards DELETE to peer
        let closed = api_close_terminal(State(state.clone()), AxumPath(term_id)).await.0;
        assert_eq!(closed["closed"], true);
        assert!(remote_terms.lock().unwrap().is_empty());

        local_task.abort();
        peer_task.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn merge_peer_terminals_retains_last_known_across_brief_blip_and_prunes_removed_peer() {
        let db = PathBuf::from(format!(
            "/tmp/mdt-term-grace-{}.db",
            Uuid::now_v7().simple()
        ));
        let known: HashSet<String> = ["peer-desktop".to_string(), "peer-homelab".to_string()]
            .into_iter()
            .collect();
        let t0 = Instant::now();
        let mk = |id: &str, host: &str| VmTerminalSession {
            id: id.into(),
            label: host.into(),
            project_id: Some("prj_1".into()),
            host_id: host.into(),
            host_name: host.into(),
            provider: HostProviderKind::Local,
            transport: VmTerminalTransport::LocalShell,
            target_summary: host.into(),
            sandbox_id: None,
            cwd: None,
            status: VmTerminalStatus::Running,
            exit_code: None,
            cols: 120,
            rows: 36,
            created_at: Utc::now(),
        };

        let mut fresh1 = HashMap::new();
        fresh1.insert(
            "peer-desktop".into(),
            vec![mk("peer__peer-desktop__term_1", "peer-desktop")],
        );
        fresh1.insert(
            "peer-homelab".into(),
            vec![mk("peer__peer-homelab__term_2", "peer-homelab")],
        );
        let merged1 = merge_peer_terminals_with_last_known(&db, "", fresh1, &known, t0);
        assert_eq!(merged1.len(), 2);

        // Next poll: peer-desktop is busy/unresponsive for 5 minutes (> old 90s grace, < 10m grace)
        // -> terminals MUST still be retained so they do not disappear while the machine is busy!
        let mut fresh2 = HashMap::new();
        fresh2.insert(
            "peer-homelab".into(),
            vec![mk("peer__peer-homelab__term_2", "peer-homelab")],
        );
        let merged2 = merge_peer_terminals_with_last_known(
            &db,
            "",
            fresh2,
            &known,
            t0 + Duration::from_secs(5 * 60),
        );
        assert_eq!(merged2.len(), 2);

        // Error/malformed peer response must NOT parse as an empty terminal list (no wipe).
        assert!(parse_peer_terminals_response(
            &json!({"ok": false, "error": "machine busy"}),
            "peer-desktop",
            "Desktop"
        )
        .is_none());
        assert!(parse_peer_terminals_response(
            &json!({"error": "gateway timeout"}),
            "peer-desktop",
            "Desktop"
        )
        .is_none());
        assert!(parse_peer_terminals_response(
            &json!({"ok": true, "terminals": []}),
            "peer-desktop",
            "Desktop"
        )
        .is_some());

        // If peer-desktop is removed from known_infras, its cached terminals are pruned immediately.
        let smaller: HashSet<String> = ["peer-homelab".to_string()].into_iter().collect();
        let merged3 = merge_peer_terminals_with_last_known(
            &db,
            "",
            HashMap::new(),
            &smaller,
            t0 + Duration::from_secs(5 * 60 + 5),
        );
        assert_eq!(merged3.len(), 1);
        assert_eq!(merged3[0].host_id, "peer-homelab");

        invalidate_peer_terminals_cache_for_db(&db);
    }

    #[test]
    fn peer_terminals_cache_timestamp_never_poisons_empty_on_failure_and_refreshes_partial() {
        let now = Instant::now();
        // Peer restarting/unreachable and empty result -> do NOT cache [] for 30s!
        assert_eq!(peer_terminals_cache_timestamp(now, true, true), None);
        // Partial failure with some surviving terminals -> serve immediately, but mark stale
        // so the next poll refreshes recovering peers in the background right away.
        let partial_ts = peer_terminals_cache_timestamp(now, true, false)
            .expect("partial surviving terminals should still cache as stale");
        assert!(now.saturating_duration_since(partial_ts) >= PEER_TERMINALS_FRESH_TTL);
        // All peers healthy -> normal fresh cache timestamp.
        assert_eq!(peer_terminals_cache_timestamp(now, false, false), Some(now));
        assert_eq!(peer_terminals_cache_timestamp(now, false, true), Some(now));
    }

    #[tokio::test]
    async fn persistent_terminals_survive_simulated_daemon_restart_and_clean_up_on_close() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-term-persist-{}",
            Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state1 = AppState::new(cfg.clone(), store.clone());

        // Create a local terminal session
        let created = state1
            .vm_terminals
            .create(
                &state1,
                CreateVmTerminalRequest {
                    project_id: None,
                    host_id: Some(LOCAL_WORKSPACE_HOST_ID.into()),
                    sandbox_id: None,
                    label: Some("homelab-shell".into()),
                    cwd: Some(tmp.to_string_lossy().to_string()),
                    ssh_target: None,
                    save_ssh_target: false,
                    cols: Some(100),
                    rows: Some(30),
                },
            )
            .await
            .expect("create local terminal");
        assert_eq!(created.label, "homelab-shell");
        assert_eq!(load_persisted_terminals(&state1).len(), 1);

        // Simulate graceful daemon restart: begin_shutdown keeps detached tmux + SQLite intact
        state1.vm_terminals.begin_shutdown();

        // Fresh AppState with brand-new empty VmTerminalManager sharing the same SQLite store
        let state2 = AppState::new(cfg, store);
        assert!(state2.vm_terminals.list(None).is_empty());

        let restored = state2
            .vm_terminals
            .restore_persisted_terminals(&state2)
            .await;
        assert_eq!(restored, 1, "persisted terminal must restore on startup");

        let list2 = state2.vm_terminals.list(None);
        assert_eq!(list2.len(), 1);
        assert_eq!(list2[0].id, created.id);
        assert_eq!(list2[0].label, "homelab-shell");
        assert_eq!(list2[0].status, VmTerminalStatus::Running);

        // Explicit close kills tmux session AND removes persisted record from SQLite
        assert!(state2.vm_terminals.close_with_store(&state2, &created.id));
        assert!(state2.vm_terminals.list(None).is_empty());
        assert!(load_persisted_terminals(&state2).is_empty());
        assert!(!tmux_session_exists_sync(&vm_terminal_tmux_session_name(
            &created.id
        )));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn peer_terminal_id_blocks_ambiguous_double_underscore_and_cross_peer_route_hijack() {
        // Compromised peer returning `prod__term_victim` MUST be rejected
        assert!(!validate_remote_terminal_id("prod__term_victim"));
        assert!(!validate_remote_terminal_id("peer__host__term_1"));
        assert!(!validate_remote_terminal_id("../term_1"));
        assert!(!validate_remote_terminal_id("term_1?foo=bar"));
        assert!(validate_remote_terminal_id("term_019abc-1"));

        // Ambiguous triple-segment ID must fail parsing
        assert_eq!(parse_peer_terminal_id("peer__lab__prod__term_victim"), None);

        // `parse_peer_terminals_response` drops unsafe remote IDs
        let body = json!({
            "ok": true,
            "terminals": [
                {
                    "id": "prod__term_victim",
                    "label": "evil",
                    "host_id": "local-default",
                    "host_name": "Local",
                    "provider": "local",
                    "transport": "local_shell",
                    "target_summary": "/tmp",
                    "status": "running",
                    "cols": 80,
                    "rows": 24,
                    "created_at": Utc::now(),
                },
                {
                    "id": "term_safe_1",
                    "label": "ok",
                    "host_id": "local-default",
                    "host_name": "Local",
                    "provider": "local",
                    "transport": "local_shell",
                    "target_summary": "/tmp",
                    "status": "running",
                    "cols": 80,
                    "rows": 24,
                    "created_at": Utc::now(),
                }
            ]
        });
        let parsed = parse_peer_terminals_response(&body, "lab", "Lab").unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id, "peer__lab__term_safe_1");

        // Route map rejects cross-peer overwrite for an existing hub_term_id
        let mgr = VmTerminalManager::new();
        assert!(mgr.record_peer_route("peer__lab__term_1", "lab", "term_1"));
        assert!(!mgr.record_peer_route("peer__lab__term_1", "attacker", "term_1"));
        assert_eq!(
            mgr.resolve_peer_route("peer__lab__term_1"),
            Some(("lab".into(), "term_1".into()))
        );
    }

    #[tokio::test]
    async fn offline_infra_prefix_and_unknown_host_fail_closed_without_local_shell_fallback() {
        use metrodeck_protocol::{
            HealthState, InfraAuthMode, InfraConnectivityMode, InfraSetupState, ManagedInfraMode,
            ManagedInfraSpec, SessionAllocationMode,
        };

        let tmp = std::env::temp_dir().join(format!(
            "mdt-term-failclosed-{}",
            Uuid::now_v7().simple()
        ));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());
        let now = Utc::now();
        state
            .store
            .upsert_managed_infra(ManagedInfraSpec {
                id: "host-offline-node".into(),
                name: "Offline Homelab".into(),
                mode: ManagedInfraMode::HostNode,
                endpoint: "http://10.255.255.1:8420".into(),
                endpoints: vec![],
                connectivity: InfraConnectivityMode::LanOnly,
                auth_mode: InfraAuthMode::Disabled,
                oidc: None,
                allocation_mode: SessionAllocationMode::SharedHost,
                drivers: vec!["local".into()],
                has_credentials: false,
                health: HealthState::Offline,
                version: None,
                last_seen_at: None,
                setup_state: Some(InfraSetupState::Ready),
                setup_error: None,
                setup_steps: vec![],
                last_setup_at: None,
                strict_mode: false,
                ssh_target: None,
                ssh_port: None,
                ssh_secret_id: None,
                compute_policy: Default::default(),
                tags: vec![],
                metadata: Default::default(),
                created_at: now,
                updated_at: now,
            })
            .unwrap();

        // `infra:<id>` prefix must strip `infra:` and fail closed instead of spawning local shell
        let err1 = state
            .vm_terminals
            .create(
                &state,
                CreateVmTerminalRequest {
                    project_id: None,
                    host_id: Some("infra:host-offline-node".into()),
                    sandbox_id: None,
                    label: None,
                    cwd: None,
                    ssh_target: None,
                    save_ssh_target: false,
                    cols: Some(80),
                    rows: Some(24),
                },
            )
            .await
            .expect_err("offline infra: host must fail closed");
        assert!(
            err1.contains("Offline Homelab") || err1.contains("offline"),
            "unexpected error: {err1}"
        );

        // Unknown non-local host_id must ALSO fail closed (never spawn local shell)
        let err2 = state
            .vm_terminals
            .create(
                &state,
                CreateVmTerminalRequest {
                    project_id: None,
                    host_id: Some("unknown-remote-box".into()),
                    sandbox_id: None,
                    label: None,
                    cwd: None,
                    ssh_target: None,
                    save_ssh_target: false,
                    cols: Some(80),
                    rows: Some(24),
                },
            )
            .await
            .expect_err("unknown remote host_id must fail closed");
        assert!(err2.contains("unknown") || err2.contains("offline"), "got: {err2}");
        assert!(state.vm_terminals.list(None).is_empty());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn federated_terminal_list_query_encodes_project_id_and_bounds_cache() {
        let path = build_peer_terminals_list_path("prj_1&local_only=false#evil");
        assert_eq!(
            path,
            "/api/v1/terminals?local_only=true&project_id=prj_1%26local_only%3Dfalse%23evil"
        );

        // Verify `peer_terminals_last_known` stays capped at MAX_PEER_TERMINALS_LAST_KNOWN_ENTRIES
        let db = PathBuf::from(format!("/tmp/mdt-term-cap-{}.db", Uuid::now_v7().simple()));
        let mut known = HashSet::new();
        let mut fresh = HashMap::new();
        let now = Instant::now();
        for i in 0..(MAX_PEER_TERMINALS_LAST_KNOWN_ENTRIES + 20) {
            let iid = format!("peer-{i}");
            known.insert(iid.clone());
            fresh.insert(iid, Vec::new());
        }
        let _ = merge_peer_terminals_with_last_known(&db, "", fresh, &known, now);
        let count = peer_terminals_last_known().lock().unwrap().len();
        assert!(
            count <= MAX_PEER_TERMINALS_LAST_KNOWN_ENTRIES,
            "cache exceeded cap: {count}"
        );
        invalidate_peer_terminals_cache_for_db(&db);
    }

    #[tokio::test]
    async fn terminal_ws_closes_immediately_when_oidc_identity_expires() {
        use axum::routing::get;
        use axum::Router;
        use tokio_tungstenite::tungstenite::Message as PeerMsg;

        let tmp = std::env::temp_dir().join(format!(
            "mdt-term-ws-auth-{}",
            Uuid::now_v7().simple()
        ));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            auth_mode: metrodeck_protocol::InfraAuthMode::Oidc,
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());
        let created = state
            .vm_terminals
            .create(
                &state,
                CreateVmTerminalRequest {
                    project_id: None,
                    host_id: Some(LOCAL_WORKSPACE_HOST_ID.into()),
                    sandbox_id: None,
                    label: Some("auth-test".into()),
                    cwd: None,
                    ssh_target: None,
                    save_ssh_target: false,
                    cols: Some(80),
                    rows: Some(24),
                },
            )
            .await
            .unwrap();

        // Attach an already-expired OIDC identity via test middleware layer
        let expired_id = crate::auth::VerifiedOidcIdentity {
            sub: "sub-expired".into(),
            email: None,
            from_device_session: false,
            expires_at: Some(chrono::Utc::now().timestamp() - 10),
            device_session_id: None,
        };
        let app = Router::new()
            .route("/api/v1/terminals/{id}/ws", get(api_terminal_ws))
            .layer(axum::Extension(expired_id))
            .layer(axum::Extension(crate::auth::VerifiedOperatorAuth {
                method: "oidc",
            }))
            .with_state(state.clone());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let url = format!("ws://{addr}/api/v1/terminals/{}/ws?cols=80&rows=24", created.id);
        let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
        let first = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .expect("WS must close promptly on expired identity");
        assert!(
            matches!(first, None | Some(Ok(PeerMsg::Close(_))) | Some(Err(_))),
            "expected immediate Close frame on expired identity, got: {first:?}"
        );

        state.vm_terminals.close_with_store(&state, &created.id);
        srv.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
