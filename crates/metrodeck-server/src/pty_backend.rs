//! `metrodeck-pty` persistent sidecar backend for `metrodeck-server`.
//!
//! Controlled by `METRODECK_TERMINAL_BACKEND`:
//! - `auto` (default): automatically uses `metrodeck-pty` for new & restarted native sessions
//!   whenever the `metrodeck-pty` sidecar binary is available (unless `METRODECK_TMUX_SOCKET`
//!   explicitly pins an isolated `tmux` test server), while transparently continuing to serve
//!   any already-running legacy `tmux` sessions until they migrate cleanly when idle.
//! - `pty`: always use `metrodeck-pty` for native sessions.
//! - `tmux`: stay exclusively on legacy `tmux` CLI.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use metrodeck_pty::{
    default_socket_path, AttachedEvent, PtyClient, PtySignal, SessionEvent, SessionInfo,
    SpawnRequest,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalBackendKind {
    Tmux,
    Pty,
    Auto,
}

pub fn configured_backend() -> TerminalBackendKind {
    match std::env::var("METRODECK_TERMINAL_BACKEND")
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("tmux") | Some("legacy") => TerminalBackendKind::Tmux,
        Some("pty") | Some("metrodeck-pty") => TerminalBackendKind::Pty,
        _ => TerminalBackendKind::Auto,
    }
}

fn has_explicit_tmux_socket_env() -> bool {
    for key in ["AE_TMUX_SOCKET", "METRODECK_TMUX_SOCKET"] {
        if std::env::var(key)
            .ok()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
        {
            return true;
        }
    }
    false
}

fn has_explicit_pty_socket_env() -> bool {
    std::env::var("METRODECK_PTY_SOCKET")
        .ok()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
}

/// Resolve the `metrodeck-pty` socket path for this process.
///
/// Honors `METRODECK_PTY_SOCKET` when set. Under `cargo test` (unit OR integration tests)
/// without an explicit `METRODECK_PTY_SOCKET`, returns a per-PID isolated temp path so test
/// processes can never connect to or inject prompts into the host's live `metrodeck-pty` daemon.
pub fn effective_pty_socket_path() -> PathBuf {
    if let Ok(explicit) = std::env::var("METRODECK_PTY_SOCKET") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if crate::tmux::is_cargo_test_binary() {
        return std::env::temp_dir().join(format!("metrodeck-pty-test-{}.sock", std::process::id()));
    }
    default_socket_path()
}

fn should_isolate_pty_in_test() -> bool {
    crate::tmux::is_cargo_test_binary() && !has_explicit_pty_socket_env()
}

/// True when `metrodeck-pty` should be used to spawn new/restarted native sessions.
pub fn use_pty_for_native(tmux_installed: bool) -> bool {
    if should_isolate_pty_in_test() {
        return false;
    }
    match configured_backend() {
        TerminalBackendKind::Pty => true,
        TerminalBackendKind::Tmux => false,
        TerminalBackendKind::Auto => {
            // Respect explicit test/isolation overrides pinned to a custom tmux socket.
            if has_explicit_tmux_socket_env() {
                return false;
            }
            if resolve_pty_launch().is_some() {
                return true;
            }
            cfg!(windows) || !tmux_installed
        }
    }
}

/// Fast synchronous check (no subprocesses) for whether `metrodeck-pty` is preferred for new
/// native sessions on this host.
pub fn is_pty_preferred_for_new_native_sessions() -> bool {
    if should_isolate_pty_in_test() {
        return false;
    }
    match configured_backend() {
        TerminalBackendKind::Pty => true,
        TerminalBackendKind::Tmux => false,
        TerminalBackendKind::Auto => {
            if has_explicit_tmux_socket_env() {
                return false;
            }
            resolve_pty_launch().is_some() || effective_pty_socket_path().exists()
        }
    }
}

/// Fast synchronous check for whether we should query `metrodeck-pty` for existing sessions.
pub fn is_pty_enabled_or_running() -> bool {
    if should_isolate_pty_in_test() {
        return false;
    }
    match configured_backend() {
        TerminalBackendKind::Tmux => false,
        TerminalBackendKind::Pty => true,
        TerminalBackendKind::Auto => {
            if has_explicit_tmux_socket_env() {
                return false;
            }
            effective_pty_socket_path().exists() || resolve_pty_launch().is_some()
        }
    }
}

/// Strip tmux exact-target prefixes (`=`) and pane-target suffixes (`:`) to get the bare session id.
pub fn bare_session_name(raw: &str) -> &str {
    raw.trim().trim_start_matches('=').trim_end_matches(':')
}

/// Command used to auto-spawn the detached persistent `metrodeck-pty` sidecar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtyLaunchSpec {
    pub program: PathBuf,
    pub pre_socket_args: Vec<String>,
    pub builtin_daemon_mode: bool,
}

impl PtyLaunchSpec {
    pub fn display_command(&self) -> String {
        if self.builtin_daemon_mode {
            format!("{} --pty-server", self.program.display())
        } else {
            self.program.to_string_lossy().into_owned()
        }
    }
}

/// Returns `true` when `path` is a real `metrodeck-daemon` / `ae-daemon` executable (including
/// Tauri target-suffixed sidecars like `metrodeck-daemon-x86_64-pc-windows-msvc.exe`), and
/// `false` for `cargo test` harness binaries (`metrodeck_server-<hash>`).
pub(crate) fn is_daemon_binary_path(path: &std::path::Path) -> bool {
    let raw = path.to_string_lossy();
    let file_name = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let stem = file_name
        .strip_suffix(".exe")
        .or_else(|| file_name.strip_suffix(".EXE"))
        .unwrap_or(file_name);
    let low = stem.to_ascii_lowercase();
    low == "metrodeck-daemon"
        || low == "ae-daemon"
        || low.starts_with("metrodeck-daemon-")
        || low.starts_with("ae-daemon-")
}

/// Resolve how to launch the persistent `metrodeck-pty` sidecar:
/// 1. Explicit `METRODECK_PTY_BIN` env override (`<bin> serve --socket <path>`)
/// 2. Sibling `metrodeck-pty` binary next to the running daemon or on `PATH`
/// 3. Built-in `<current_daemon_exe> --pty-server --socket <path>` — always available out of
///    the box on every self-updated homelab and every Windows/macOS/Linux desktop install with
///    zero separate binary required.
pub fn resolve_pty_launch() -> Option<PtyLaunchSpec> {
    if let Some(standalone) = resolve_pty_binary() {
        return Some(PtyLaunchSpec {
            program: standalone,
            pre_socket_args: vec!["serve".into(), "--socket".into()],
            builtin_daemon_mode: false,
        });
    }
    let daemon_raw = crate::tmux::current_daemon_exe_path();
    let daemon_path = PathBuf::from(&daemon_raw);
    if daemon_path.is_file() && is_daemon_binary_path(&daemon_path) {
        return Some(PtyLaunchSpec {
            program: daemon_path,
            pre_socket_args: vec!["--pty-server".into(), "--socket".into()],
            builtin_daemon_mode: true,
        });
    }
    None
}

/// Locate a standalone `metrodeck-pty` binary via `METRODECK_PTY_BIN`, sibling directory, or `PATH`.
pub fn resolve_pty_binary() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("METRODECK_PTY_BIN") {
        let p = PathBuf::from(explicit.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    let bin_name = if cfg!(windows) {
        "metrodeck-pty.exe"
    } else {
        "metrodeck-pty"
    };
    if let Ok(cur) = std::env::current_exe() {
        if let Some(dir) = cur.parent() {
            let sibling = dir.join(bin_name);
            if sibling.is_file() {
                return Some(sibling);
            }
            // In `cargo test`, test binaries live in `target/debug/deps/` while `metrodeck-pty`
            // lives one level up in `target/debug/`.
            if dir.file_name().and_then(|n| n.to_str()) == Some("deps") {
                if let Some(parent) = dir.parent() {
                    let up = parent.join(bin_name);
                    if up.is_file() {
                        return Some(up);
                    }
                }
            }
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let cand = dir.join(bin_name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// Extract `(cwd, env_map, argv)` from a prepared `tmux new-session ...` argument vector
/// so `metrodeck-pty` launches with the exact same runtime flags, MCP config, git shims,
/// resume arguments, and `env -u` sanitization as `tmux.rs` with zero duplicated logic.
pub fn extract_pty_spawn_from_tmux_args(
    args: &[String],
) -> Option<(Option<String>, BTreeMap<String, String>, Vec<String>)> {
    let mut i = 0;
    // Advance past optional `-L <socket>` before `new-session`.
    while i < args.len() {
        if args[i] == "new-session" {
            i += 1;
            break;
        }
        i += 1;
    }
    if i >= args.len() {
        return None;
    }

    let mut cwd: Option<String> = None;
    let mut env_map = BTreeMap::new();
    let mut argv = Vec::new();
    let mut in_command = false;

    while i < args.len() {
        let tok = &args[i];
        if in_command {
            argv.push(tok.clone());
            i += 1;
            continue;
        }
        match tok.as_str() {
            "--" => {
                in_command = true;
                i += 1;
            }
            "-d" => {
                i += 1;
            }
            "-s" | "-x" | "-y" => {
                i += 2;
            }
            "-c" => {
                if i + 1 < args.len() {
                    cwd = Some(args[i + 1].clone());
                }
                i += 2;
            }
            "-e" => {
                if i + 1 < args.len() {
                    if let Some((k, v)) = args[i + 1].split_once('=') {
                        env_map.insert(k.to_string(), v.to_string());
                    }
                }
                i += 2;
            }
            other if other.starts_with('-') => {
                i += 1;
            }
            _ => {
                in_command = true;
                argv.push(tok.clone());
                i += 1;
            }
        }
    }

    if argv.is_empty() {
        return None;
    }
    // Use xterm-256color inside metrodeck-pty (no tmux outer multiplexer).
    env_map.insert("TERM".into(), "xterm-256color".into());
    Some((cwd, env_map, argv))
}

/// Map a tmux symbolic key name (`Enter`, `Escape`, `Down`, `C-c`, etc.) to raw PTY bytes.
pub fn tmux_key_to_pty_bytes(key: &str) -> Option<&'static [u8]> {
    match key {
        "Enter" => Some(b"\r"),
        "Escape" => Some(b"\x1b"),
        "Down" => Some(b"\x1b[B"),
        "Up" => Some(b"\x1b[A"),
        "Right" => Some(b"\x1b[C"),
        "Left" => Some(b"\x1b[D"),
        "Tab" => Some(b"\t"),
        "BSpace" => Some(b"\x7f"),
        "C-c" => Some(b"\x03"),
        "C-d" => Some(b"\x04"),
        "C-e" => Some(b"\x05"),
        "C-u" => Some(b"\x15"),
        "C-l" => Some(b"\x0c"),
        _ => None,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PtySidecarStatus {
    pub configured_backend: TerminalBackendKind,
    pub pty_preferred: bool,
    pub socket_path: String,
    pub binary_path: Option<String>,
    pub sidecar_running: bool,
    pub sidecar_pid: Option<u32>,
    pub sidecar_started_at: Option<String>,
    pub pty_session_count: usize,
}

/// Persistent pooled RPC client to the local `metrodeck-pty` sidecar.
pub struct PtyPool {
    socket_path: PathBuf,
    client: Mutex<Option<PtyClient>>,
}

impl PtyPool {
    pub fn new(socket_path: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            socket_path,
            client: Mutex::new(None),
        })
    }

    pub fn global() -> &'static Arc<Self> {
        static POOL: std::sync::OnceLock<Arc<PtyPool>> = std::sync::OnceLock::new();
        POOL.get_or_init(|| PtyPool::new(effective_pty_socket_path()))
    }

    pub fn socket_path(&self) -> &PathBuf {
        &self.socket_path
    }

    async fn connect_existing_only(&self) -> Result<PtyClient, String> {
        let ep = metrodeck_pty::client::Endpoint::from_socket_path(&self.socket_path);
        let mut c = PtyClient::connect(&ep)
            .await
            .map_err(|e| format!("metrodeck-pty not running: {e}"))?;
        c.ping()
            .await
            .map_err(|e| format!("metrodeck-pty ping failed: {e}"))?;
        Ok(c)
    }

    async fn connect_fresh(&self) -> Result<PtyClient, String> {
        if let Ok(c) = self.connect_existing_only().await {
            return Ok(c);
        }
        let launch = resolve_pty_launch().ok_or_else(|| {
            "metrodeck-pty sidecar unavailable (neither standalone metrodeck-pty nor daemon binary found)".to_string()
        })?;
        let arg_refs: Vec<&str> = launch.pre_socket_args.iter().map(String::as_str).collect();
        PtyClient::connect_or_spawn_command(&self.socket_path, &launch.program, &arg_refs)
            .await
            .map_err(|e| format!("failed to start/connect metrodeck-pty: {e}"))
    }

    async fn ensure_connected<'a>(
        &self,
        guard: &'a mut tokio::sync::MutexGuard<'_, Option<PtyClient>>,
    ) -> Result<&'a mut PtyClient, String> {
        if guard.is_none() {
            let fresh = self.connect_fresh().await?;
            **guard = Some(fresh);
        }
        Ok(guard.as_mut().expect("just populated"))
    }

    /// Inspect sidecar health without auto-spawning if not already running.
    pub async fn status(&self) -> PtySidecarStatus {
        let binary_path = resolve_pty_launch().map(|l| l.display_command());
        let mut sidecar_running = false;
        let mut sidecar_pid = None;
        let mut sidecar_started_at = None;
        let mut pty_session_count = 0;

        if let Ok(mut c) = self.connect_existing_only().await {
            if let Ok((pid, started_at, count)) = c.hello("metrodeck-daemon-status").await {
                sidecar_running = true;
                sidecar_pid = Some(pid);
                sidecar_started_at = Some(started_at);
                pty_session_count = count;
            }
        }

        PtySidecarStatus {
            configured_backend: configured_backend(),
            pty_preferred: is_pty_preferred_for_new_native_sessions(),
            socket_path: self.socket_path.to_string_lossy().into_owned(),
            binary_path,
            sidecar_running,
            sidecar_pid,
            sidecar_started_at,
            pty_session_count,
        }
    }

    /// Check if `session_name` is alive in `metrodeck-pty` WITHOUT auto-spawning the sidecar
    /// if the socket doesn't even exist yet.
    pub async fn has_session(&self, session_name: &str) -> bool {
        if !self.socket_path.exists() {
            return false;
        }
        self.session_info(session_name)
            .await
            .is_some_and(|s| s.alive)
    }

    pub async fn session_info(&self, session_name: &str) -> Option<SessionInfo> {
        if !self.socket_path.exists() {
            return None;
        }
        let name = bare_session_name(session_name);
        let mut guard = self.client.lock().await;
        if let Some(c) = guard.as_mut() {
            if let Ok(info) = c.info(name).await {
                return info;
            }
            *guard = None;
        }
        let Ok(mut fresh) = self.connect_existing_only().await else {
            return None;
        };
        let res = fresh.info(name).await.ok().flatten();
        *guard = Some(fresh);
        res
    }

    pub async fn list_sessions(&self) -> Result<Vec<SessionInfo>, String> {
        if !self.socket_path.exists() {
            return Ok(Vec::new());
        }
        let mut guard = self.client.lock().await;
        if let Some(c) = guard.as_mut() {
            if let Ok(v) = c.list().await {
                return Ok(v);
            }
            *guard = None;
        }
        let c = self.ensure_connected(&mut guard).await?;
        c.list().await.map_err(|e| e.to_string())
    }

    pub async fn spawn_session(
        &self,
        id: &str,
        argv: Vec<String>,
        cwd: Option<String>,
        env: BTreeMap<String, String>,
        cols: u16,
        rows: u16,
        replace: bool,
    ) -> Result<SessionInfo, String> {
        let req = SpawnRequest {
            id: bare_session_name(id).to_string(),
            argv,
            cwd,
            env,
            cols,
            rows,
            scrollback_lines: 4000,
            replace,
        };
        let mut guard = self.client.lock().await;
        if let Some(c) = guard.as_mut() {
            if let Ok(v) = c.spawn(req.clone()).await {
                return Ok(v);
            }
            *guard = None;
        }
        let c = self.ensure_connected(&mut guard).await?;
        c.spawn(req).await.map_err(|e| e.to_string())
    }

    pub async fn capture_plain(&self, session_name: &str) -> Result<String, String> {
        let name = bare_session_name(session_name);
        let mut guard = self.client.lock().await;
        let cap = if let Some(c) = guard.as_mut() {
            match c.capture(name, false, 300).await {
                Ok(v) => v,
                Err(_) => {
                    *guard = None;
                    let c = self.ensure_connected(&mut guard).await?;
                    c.capture(name, false, 300)
                        .await
                        .map_err(|e| e.to_string())?
                }
            }
        } else {
            let c = self.ensure_connected(&mut guard).await?;
            c.capture(name, false, 300)
                .await
                .map_err(|e| e.to_string())?
        };
        Ok(cap
            .plain
            .lines()
            .map(|l| l.trim_end())
            .collect::<Vec<_>>()
            .join("\n")
            .trim_end()
            .to_string())
    }

    pub async fn send_input(
        &self,
        session_name: &str,
        data: &[u8],
        bracketed_paste: bool,
        append_enter: bool,
    ) -> Result<usize, String> {
        let name = bare_session_name(session_name);
        let mut guard = self.client.lock().await;
        if let Some(c) = guard.as_mut() {
            if let Ok(n) = c
                .send_input(name, data, bracketed_paste, append_enter)
                .await
            {
                return Ok(n);
            }
            *guard = None;
        }
        let c = self.ensure_connected(&mut guard).await?;
        c.send_input(name, data, bracketed_paste, append_enter)
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn send_raw(&self, session_name: &str, bytes: &[u8]) -> Result<usize, String> {
        self.send_input(session_name, bytes, false, false).await
    }

    pub async fn send_key(&self, session_name: &str, key: &str) -> Result<(), String> {
        let bytes = tmux_key_to_pty_bytes(key)
            .ok_or_else(|| format!("unsupported symbolic key for metrodeck-pty: {key}"))?;
        self.send_raw(session_name, bytes).await?;
        Ok(())
    }

    pub async fn interrupt(&self, session_name: &str) -> Result<(), String> {
        let name = bare_session_name(session_name);
        let mut guard = self.client.lock().await;
        if let Some(c) = guard.as_mut() {
            if c.signal(name, PtySignal::Int).await.is_ok() {
                return Ok(());
            }
            *guard = None;
        }
        let c = self.ensure_connected(&mut guard).await?;
        c.signal(name, PtySignal::Int)
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn kill(&self, session_name: &str) -> Result<(), String> {
        if !self.socket_path.exists() {
            return Ok(());
        }
        let name = bare_session_name(session_name);
        let mut guard = self.client.lock().await;
        if let Some(c) = guard.as_mut() {
            if c.kill(name).await.is_ok() {
                return Ok(());
            }
            *guard = None;
        }
        if let Ok(mut fresh) = self.connect_existing_only().await {
            let _ = fresh.kill(name).await;
            *guard = Some(fresh);
        }
        Ok(())
    }

    /// Open a dedicated live attached stream (`Snapshot` + raw `Output` + `SessionEvent`) to
    /// an existing `metrodeck-pty` session (reused by both agent terminals and regular terminals).
    pub async fn attach_session(
        &self,
        session_name: &str,
        include_snapshot: bool,
    ) -> Result<metrodeck_pty::AttachedSession, String> {
        let bare = bare_session_name(session_name);
        let client = self.connect_fresh().await?;
        client
            .attach(bare, include_snapshot)
            .await
            .map_err(|e| format!("metrodeck-pty attach failed: {e}"))
    }

    /// Bridge an Axum WebSocket directly to a live `metrodeck-pty` session stream
    /// with zero nested `tmux attach-session` PTY overhead.
    pub async fn bridge_websocket(
        &self,
        ws: WebSocket,
        session_name: &str,
        initial_cols: u16,
        initial_rows: u16,
        state: crate::state::AppState,
        auth_identity: Option<crate::auth::VerifiedOidcIdentity>,
        pairing_hash: Option<String>,
    ) {
        if !crate::auth::is_ws_identity_active(
            &state,
            auth_identity.as_ref(),
            pairing_hash.as_deref(),
        ) {
            let (mut tx, _) = ws.split();
            let _ = tx.send(Message::Close(None)).await;
            return;
        }
        let bare = bare_session_name(session_name);
        let client = match self.connect_fresh().await {
            Ok(c) => c,
            Err(e) => {
                let (mut tx, _) = ws.split();
                let _ = tx
                    .send(Message::Text(
                        format!("\r\n[metrodeck-pty unavailable: {e}]\r\n").into(),
                    ))
                    .await;
                return;
            }
        };

        let attached = match client.attach(bare, true).await {
            Ok(a) => a,
            Err(e) => {
                let (mut tx, _) = ws.split();
                let _ = tx
                    .send(Message::Text(
                        format!("\r\n[metrodeck-pty attach failed: {e}]\r\n").into(),
                    ))
                    .await;
                return;
            }
        };

        let (mut pty_rd, mut pty_wr) = attached.split();
        let _ = pty_wr.resize(initial_cols, initial_rows).await;
        let (mut ws_tx, mut ws_rx) = ws.split();

        #[derive(Deserialize)]
        #[serde(tag = "type", rename_all = "snake_case")]
        enum WsCtrl {
            Resize { cols: u16, rows: u16 },
            Input { data: String },
            Refresh { cols: Option<u16>, rows: Option<u16> },
        }

        let mut ping_interval = tokio::time::interval(Duration::from_secs(20));
        ping_interval.tick().await;

        let mut auth_check_interval =
            tokio::time::interval(crate::net_security::PEER_WS_AUTH_CHECK_INTERVAL);
        auth_check_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        auth_check_interval.tick().await;

        loop {
            tokio::select! {
                _ = auth_check_interval.tick() => {
                    if !crate::auth::is_ws_identity_active(
                        &state,
                        auth_identity.as_ref(),
                        pairing_hash.as_deref(),
                    ) {
                        let _ = ws_tx.send(Message::Close(None)).await;
                        break;
                    }
                }
                _ = ping_interval.tick() => {
                    if ws_tx.send(Message::Ping(Vec::new().into())).await.is_err() {
                        break;
                    }
                }
                ev = pty_rd.next_event() => {
                    match ev {
                        Ok(Some(AttachedEvent::Snapshot { ansi, .. })) => {
                            let mut frame = Vec::with_capacity(ansi.len() + 7);
                            frame.extend_from_slice(b"\x1b[2J\x1b[H");
                            frame.extend_from_slice(&ansi);
                            if ws_tx.send(Message::Binary(frame.into())).await.is_err() {
                                break;
                            }
                        }
                        Ok(Some(AttachedEvent::Output(bytes))) => {
                            if ws_tx.send(Message::Binary(bytes.into())).await.is_err() {
                                break;
                            }
                        }
                        Ok(Some(AttachedEvent::SessionEvent(SessionEvent::Exited { exit_code, .. }))) => {
                            let _ = ws_tx.send(Message::Text(
                                format!("\r\n[session exited: {exit_code:?}]\r\n").into()
                            )).await;
                            break;
                        }
                        Ok(Some(AttachedEvent::SessionEvent(_))) => {}
                        Ok(None) | Err(_) => break,
                    }
                }
                msg = ws_rx.next() => {
                    if matches!(msg, Some(Ok(Message::Binary(_) | Message::Text(_))))
                        && !crate::auth::is_ws_identity_active(
                            &state,
                            auth_identity.as_ref(),
                            pairing_hash.as_deref(),
                        )
                    {
                        let _ = ws_tx.send(Message::Close(None)).await;
                        break;
                    }
                    match msg {
                        Some(Ok(Message::Binary(data))) => {
                            crate::tmux::record_live_ws_input(bare);
                            if pty_wr.send_bytes(&data).await.is_err() {
                                break;
                            }
                        }
                        Some(Ok(Message::Text(text))) => {
                            if let Ok(ctrl) = serde_json::from_str::<WsCtrl>(&text) {
                                match ctrl {
                                    WsCtrl::Resize { cols, rows } => {
                                        let _ = pty_wr.resize(cols, rows).await;
                                    }
                                    WsCtrl::Input { data } => {
                                        crate::tmux::record_live_ws_input(bare);
                                        if pty_wr.send_bytes(data.as_bytes()).await.is_err() {
                                            break;
                                        }
                                    }
                                    WsCtrl::Refresh { cols, rows } => {
                                        if let (Some(c), Some(r)) = (cols, rows) {
                                            let _ = pty_wr.resize(c, r).await;
                                        }
                                    }
                                }
                            } else {
                                crate::tmux::record_live_ws_input(bare);
                                if pty_wr.send_bytes(text.as_bytes()).await.is_err() {
                                    break;
                                }
                            }
                        }
                        Some(Ok(Message::Pong(_))) => {}
                        Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                        _ => {}
                    }
                }
            }
        }
        let _ = pty_wr.detach().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_pty_spawn_parses_tmux_new_session_command() {
        let args: Vec<String> = vec![
            "-L",
            "custom-sock",
            "new-session",
            "-d",
            "-s",
            "ae-demo-1",
            "-x",
            "120",
            "-y",
            "36",
            "-e",
            "TERM=tmux-256color",
            "-c",
            "/workspace/proj",
            "-e",
            "AE_AGENT_ID=demo-1",
            "-e",
            "PATH=/custom/bin:/usr/bin",
            "--",
            "env",
            "-u",
            "ANTHROPIC_API_KEY",
            "claude",
            "--resume",
            "conv-123",
        ]
        .into_iter()
        .map(String::from)
        .collect();

        let (cwd, env, argv) = extract_pty_spawn_from_tmux_args(&args).expect("parsed");
        assert_eq!(cwd.as_deref(), Some("/workspace/proj"));
        assert_eq!(env.get("AE_AGENT_ID").map(String::as_str), Some("demo-1"));
        assert_eq!(env.get("TERM").map(String::as_str), Some("xterm-256color"));
        assert_eq!(
            argv,
            vec!["env", "-u", "ANTHROPIC_API_KEY", "claude", "--resume", "conv-123"]
        );
    }

    #[test]
    fn bare_session_name_strips_exact_and_pane_markers() {
        assert_eq!(bare_session_name("=ae-foo-123:"), "ae-foo-123");
        assert_eq!(bare_session_name("=ae-foo-123"), "ae-foo-123");
        assert_eq!(bare_session_name("ae-foo-123"), "ae-foo-123");
    }

    #[test]
    fn tmux_key_mapping_covers_control_and_navigation_keys() {
        assert_eq!(tmux_key_to_pty_bytes("Enter"), Some(b"\r".as_slice()));
        assert_eq!(tmux_key_to_pty_bytes("Escape"), Some(b"\x1b".as_slice()));
        assert_eq!(tmux_key_to_pty_bytes("Down"), Some(b"\x1b[B".as_slice()));
        assert_eq!(tmux_key_to_pty_bytes("C-c"), Some(b"\x03".as_slice()));
    }

    #[test]
    fn is_daemon_binary_path_matches_real_daemons_and_rejects_test_harnesses() {
        assert!(is_daemon_binary_path(std::path::Path::new(
            "/srv/alice/auto-entity/bin/ae-daemon"
        )));
        assert!(is_daemon_binary_path(std::path::Path::new(
            "/usr/local/bin/metrodeck-daemon"
        )));
        assert!(is_daemon_binary_path(std::path::Path::new(
            r"C:\Program Files\MetroDeck\metrodeck-daemon.exe"
        )));
        assert!(is_daemon_binary_path(std::path::Path::new(
            "/Applications/MetroDeck.app/Contents/MacOS/metrodeck-daemon-aarch64-apple-darwin"
        )));
        // Cargo test harnesses must never be spawned with `--pty-server`
        assert!(!is_daemon_binary_path(std::path::Path::new(
            "/tmp/target/debug/deps/metrodeck_server-9a3b12c4"
        )));
        assert!(!is_daemon_binary_path(std::path::Path::new(
            "/usr/bin/bash"
        )));
    }
}
