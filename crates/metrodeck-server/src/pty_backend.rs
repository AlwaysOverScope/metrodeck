//! Optional `metrodeck-pty` sidecar backend for `metrodeck-server`.
//!
//! Selected via `METRODECK_TERMINAL_BACKEND`:
//! - `tmux` (default): use stock `tmux` CLI (existing behavior, zero regression risk).
//! - `pty`: use persistent `metrodeck-pty` sidecar (native Unix PTY / Windows ConPTY,
//!   survives `metrodeck-daemon` self-updates, zero `tmux` subprocesses).
//! - `auto`: use `pty` on native Windows or whenever `tmux` is unavailable, else `tmux`.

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
use serde::Deserialize;
use tokio::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
        Some("pty") | Some("metrodeck-pty") => TerminalBackendKind::Pty,
        Some("auto") => TerminalBackendKind::Auto,
        _ => TerminalBackendKind::Tmux,
    }
}

/// Returns true when the server should route native terminal operations through `metrodeck-pty`.
pub fn use_pty_for_native(tmux_installed: bool) -> bool {
    match configured_backend() {
        TerminalBackendKind::Pty => true,
        TerminalBackendKind::Tmux => false,
        TerminalBackendKind::Auto => cfg!(windows) || !tmux_installed,
    }
}

/// Locate the sibling `metrodeck-pty` binary next to `metrodeck-daemon` (or on `PATH`).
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
        POOL.get_or_init(|| PtyPool::new(default_socket_path()))
    }

    async fn connect_fresh(&self) -> Result<PtyClient, String> {
        #[cfg(unix)]
        {
            if let Ok(mut c) = PtyClient::connect_unix(&self.socket_path).await {
                if c.ping().await.is_ok() {
                    return Ok(c);
                }
            }
            let bin = resolve_pty_binary()
                .ok_or_else(|| "metrodeck-pty binary not found next to daemon or in PATH".to_string())?;
            PtyClient::connect_or_spawn(&self.socket_path, &bin)
                .await
                .map_err(|e| format!("failed to start/connect metrodeck-pty: {e}"))
        }
        #[cfg(not(unix))]
        {
            let ep = metrodeck_pty::client::Endpoint::from_socket_path(&self.socket_path);
            PtyClient::connect(&ep)
                .await
                .map_err(|e| format!("failed to connect metrodeck-pty: {e}"))
        }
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

    pub async fn has_session(&self, session_name: &str) -> bool {
        let name = session_name.trim_start_matches('=');
        let mut guard = self.client.lock().await;
        if let Some(c) = guard.as_mut() {
            if let Ok(info) = c.info(name).await {
                return info.is_some_and(|s| s.alive);
            }
            *guard = None;
        }
        let Ok(c) = self.ensure_connected(&mut guard).await else {
            return false;
        };
        c.info(name)
            .await
            .ok()
            .flatten()
            .is_some_and(|s| s.alive)
    }

    pub async fn list_sessions(&self) -> Result<Vec<SessionInfo>, String> {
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
            id: id.to_string(),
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
        let name = session_name.trim_start_matches('=');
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
        let name = session_name.trim_start_matches('=');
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

    pub async fn interrupt(&self, session_name: &str) -> Result<(), String> {
        let name = session_name.trim_start_matches('=');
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
        let name = session_name.trim_start_matches('=');
        let mut guard = self.client.lock().await;
        if let Some(c) = guard.as_mut() {
            if c.kill(name).await.is_ok() {
                return Ok(());
            }
            *guard = None;
        }
        let c = self.ensure_connected(&mut guard).await?;
        c.kill(name).await.map_err(|e| e.to_string())
    }

    /// Bridge an Axum WebSocket directly to a live `metrodeck-pty` session stream
    /// with zero nested `tmux attach-session` PTY overhead.
    pub async fn bridge_websocket(
        &self,
        ws: WebSocket,
        session_name: &str,
        initial_cols: u16,
        initial_rows: u16,
    ) {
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

        let attached = match client.attach(session_name, true).await {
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

        loop {
            tokio::select! {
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
                    match msg {
                        Some(Ok(Message::Binary(data))) => {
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
                            } else if pty_wr.send_bytes(text.as_bytes()).await.is_err() {
                                break;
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
    fn backend_selection_defaults_to_tmux_for_zero_regression_rollout() {
        // Without METRODECK_TERMINAL_BACKEND set, native Linux/macOS stays on tmux.
        if std::env::var("METRODECK_TERMINAL_BACKEND").is_err() {
            assert_eq!(configured_backend(), TerminalBackendKind::Tmux);
            assert!(!use_pty_for_native(true));
        }
    }
}
