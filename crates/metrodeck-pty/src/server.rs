//! `metrodeck-pty` persistent socket server.
//!
//! Listens on a local owner-only Unix domain socket (Linux/macOS) or loopback TCP endpoint
//! (Windows) and multiplexes control RPCs and live `Attach` PTY byte streams across
//! concurrent clients (daemon, WebSocket bridges, `metrodeck-pty attach` CLI).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use anyhow::{Context, Result};
use base64::Engine;
use chrono::Utc;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{broadcast, mpsc, watch};

use crate::protocol::{
    read_frame, write_json_frame, write_pty_frame, ClientRequest, Frame, PtySignal, ServerMessage,
    SessionEvent, FRAME_PTY_OUTPUT, PROTOCOL_VERSION,
};
use crate::session::{AttachGuard, BroadcastItem, PtySession};

/// Compute the default per-user socket path for `metrodeck-pty`.
pub fn default_socket_path() -> PathBuf {
    if let Ok(custom) = std::env::var("METRODECK_PTY_SOCKET") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    #[cfg(unix)]
    {
        let uid = unsafe { libc::getuid() };
        let base = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        base.join(format!("metrodeck-pty-{uid}.sock"))
    }
    #[cfg(not(unix))]
    {
        std::env::temp_dir().join("metrodeck-pty.addr")
    }
}

pub struct PtyServer {
    started_at: String,
    sessions: RwLock<HashMap<String, Arc<PtySession>>>,
    shutdown_tx: watch::Sender<bool>,
    auth_token: Option<String>,
}

impl PtyServer {
    pub fn new() -> Arc<Self> {
        Self::with_auth_token(None)
    }

    pub fn with_auth_token(auth_token: Option<String>) -> Arc<Self> {
        let (shutdown_tx, _) = watch::channel(false);
        Arc::new(Self {
            started_at: Utc::now().to_rfc3339(),
            sessions: RwLock::new(HashMap::new()),
            shutdown_tx,
            auth_token: auth_token.filter(|t| !t.trim().is_empty()),
        })
    }

    pub fn shutdown_subscribe(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    pub fn trigger_shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    pub fn kill_all_sessions(&self) {
        let list: Vec<Arc<PtySession>> = self
            .sessions
            .read()
            .map(|g| g.values().cloned().collect())
            .unwrap_or_default();
        for sess in list {
            let _ = sess.send_signal(PtySignal::Kill);
        }
    }

    /// Run the server on a Unix domain socket until `Shutdown` is requested or the listener closes.
    #[cfg(unix)]
    pub async fn serve_unix(self: Arc<Self>, socket_path: &Path) -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        use tokio::net::UnixListener;

        if let Some(parent) = socket_path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        // Remove stale socket file if nothing is listening on it.
        if socket_path.exists() {
            match tokio::net::UnixStream::connect(socket_path).await {
                Ok(_) => {
                    anyhow::bail!(
                        "metrodeck-pty is already listening on {}",
                        socket_path.display()
                    );
                }
                Err(_) => {
                    let _ = std::fs::remove_file(socket_path);
                }
            }
        }

        let listener = UnixListener::bind(socket_path)
            .with_context(|| format!("failed to bind Unix socket {}", socket_path.display()))?;
        std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("failed to chmod 0600 {}", socket_path.display()))?;

        tracing::info!(
            socket = %socket_path.display(),
            pid = std::process::id(),
            "metrodeck-pty listening"
        );

        let mut shutdown_rx = self.shutdown_subscribe();
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                accept_res = listener.accept() => {
                    match accept_res {
                        Ok((stream, _addr)) => {
                            let srv = Arc::clone(&self);
                            tokio::spawn(async move {
                                let (rd, wr) = tokio::io::split(stream);
                                if let Err(e) = srv.handle_connection(rd, wr).await {
                                    tracing::debug!(error = %e, "client connection closed with error");
                                }
                            });
                        }
                        Err(e) => {
                            tracing::warn!(error = %e, "accept error");
                        }
                    }
                }
            }
        }

        let _ = std::fs::remove_file(socket_path);
        Ok(())
    }

    /// Cross-platform loopback TCP listener (used on Windows and for TCP tests).
    /// When `auth_token` is configured on the server, writes `<addr>\n<token>` to `addr_file`.
    pub async fn serve_tcp(
        self: Arc<Self>,
        bind_addr: &str,
        addr_file: Option<&Path>,
    ) -> Result<std::net::SocketAddr> {
        use tokio::net::TcpListener;

        let listener = TcpListener::bind(bind_addr).await?;
        let local_addr = listener.local_addr()?;
        if let Some(p) = addr_file {
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent).ok();
            }
            let content = match &self.auth_token {
                Some(tok) => format!("{local_addr}\n{tok}\n"),
                None => format!("{local_addr}\n"),
            };
            std::fs::write(p, content)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600));
            }
        }
        let mut shutdown_rx = self.shutdown_subscribe();
        let srv_loop = Arc::clone(&self);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    accept_res = listener.accept() => {
                        if let Ok((stream, _)) = accept_res {
                            let _ = stream.set_nodelay(true);
                            let srv = Arc::clone(&srv_loop);
                            tokio::spawn(async move {
                                let (rd, wr) = tokio::io::split(stream);
                                let _ = srv.handle_connection(rd, wr).await;
                            });
                        }
                    }
                }
            }
        });
        Ok(local_addr)
    }

    pub async fn handle_connection<R, W>(
        self: Arc<Self>,
        mut reader: R,
        mut writer: W,
    ) -> Result<()>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        enum Outbound {
            Control(ServerMessage),
            PtyOutput { session_id: String, data: Vec<u8> },
        }

        let (out_tx, mut out_rx) = mpsc::channel::<Outbound>(1024);
        let writer_task = tokio::spawn(async move {
            while let Some(msg) = out_rx.recv().await {
                let res = match msg {
                    Outbound::Control(ctrl) => write_json_frame(&mut writer, &ctrl).await,
                    Outbound::PtyOutput { session_id, data } => {
                        write_pty_frame(&mut writer, FRAME_PTY_OUTPUT, &session_id, &data).await
                    }
                };
                if res.is_err() {
                    break;
                }
            }
        });

        struct Attachment {
            task: tokio::task::JoinHandle<()>,
            _guard: AttachGuard,
        }
        let mut attachments: HashMap<String, Attachment> = HashMap::new();
        let mut authed = self.auth_token.is_none();

        while let Some(frame) = read_frame(&mut reader).await? {
            match frame {
                Frame::PtyInput { session_id, data } => {
                    if !authed {
                        let _ = out_tx
                            .send(Outbound::Control(ServerMessage::Error {
                                code: "unauthorized".into(),
                                message: "authenticate with Hello first".into(),
                            }))
                            .await;
                        continue;
                    }
                    let sess = self.get_session(&session_id);
                    if let Some(s) = sess {
                        if let Err(e) = s.write_bytes(&data) {
                            let _ = out_tx
                                .send(Outbound::Control(ServerMessage::Error {
                                    code: "write_failed".into(),
                                    message: e.to_string(),
                                }))
                                .await;
                        }
                    }
                }
                Frame::PtyOutput { .. } => {
                    // Clients do not send PtyOutput frames.
                }
                Frame::Control(raw) => {
                    let req: ClientRequest = match serde_json::from_slice(&raw) {
                        Ok(r) => r,
                        Err(e) => {
                            let _ = out_tx
                                .send(Outbound::Control(ServerMessage::Error {
                                    code: "bad_request".into(),
                                    message: format!("invalid JSON request: {e}"),
                                }))
                                .await;
                            continue;
                        }
                    };

                    if !authed && !matches!(req, ClientRequest::Hello { .. }) {
                        let _ = out_tx
                            .send(Outbound::Control(ServerMessage::Error {
                                code: "unauthorized".into(),
                                message: "authenticate with Hello first".into(),
                            }))
                            .await;
                        continue;
                    }

                    match req {
                        ClientRequest::Hello {
                            protocol_version,
                            auth_token,
                            ..
                        } => {
                            if let Some(expected) = &self.auth_token {
                                let supplied = auth_token.as_deref().unwrap_or("");
                                if !constant_time_eq(expected.as_bytes(), supplied.as_bytes()) {
                                    let _ = out_tx
                                        .send(Outbound::Control(ServerMessage::Error {
                                            code: "unauthorized".into(),
                                            message: "invalid metrodeck-pty auth token".into(),
                                        }))
                                        .await;
                                    continue;
                                }
                                authed = true;
                            }
                            if protocol_version != PROTOCOL_VERSION {
                                let _ = out_tx
                                    .send(Outbound::Control(ServerMessage::Error {
                                        code: "protocol_mismatch".into(),
                                        message: format!(
                                            "unsupported protocol version {protocol_version}; server speaks v{PROTOCOL_VERSION}"
                                        ),
                                    }))
                                    .await;
                            } else {
                                let count = self
                                    .sessions
                                    .read()
                                    .map(|g| g.len())
                                    .unwrap_or(0);
                                let _ = out_tx
                                    .send(Outbound::Control(ServerMessage::HelloAck {
                                        protocol_version: PROTOCOL_VERSION,
                                        pid: std::process::id(),
                                        started_at: self.started_at.clone(),
                                        session_count: count,
                                    }))
                                    .await;
                            }
                        }
                        ClientRequest::Ping => {
                            let _ = out_tx.send(Outbound::Control(ServerMessage::Pong)).await;
                        }
                        ClientRequest::Spawn(sreq) => {
                            let existing = self.get_session(&sreq.id);
                            if let Some(prev) = existing {
                                if prev.is_alive() && !sreq.replace {
                                    let _ = out_tx
                                        .send(Outbound::Control(ServerMessage::Session {
                                            session: prev.info(),
                                        }))
                                        .await;
                                    continue;
                                }
                                let _ = prev.send_signal(PtySignal::Kill);
                            }
                            match PtySession::spawn(sreq) {
                                Ok(sess) => {
                                    let info = sess.info();
                                    if let Ok(mut map) = self.sessions.write() {
                                        map.insert(sess.id().to_string(), sess);
                                    }
                                    let _ = out_tx
                                        .send(Outbound::Control(ServerMessage::Session {
                                            session: info,
                                        }))
                                        .await;
                                }
                                Err(e) => {
                                    let _ = out_tx
                                        .send(Outbound::Control(ServerMessage::Error {
                                            code: "spawn_failed".into(),
                                            message: e.to_string(),
                                        }))
                                        .await;
                                }
                            }
                        }
                        ClientRequest::List => {
                            let mut list: Vec<_> = self
                                .sessions
                                .read()
                                .map(|g| g.values().map(|s| s.info()).collect())
                                .unwrap_or_default();
                            list.sort_by(|a, b| a.id.cmp(&b.id));
                            let _ = out_tx
                                .send(Outbound::Control(ServerMessage::Sessions {
                                    sessions: list,
                                }))
                                .await;
                        }
                        ClientRequest::Info { id } => match self.get_session(&id) {
                            Some(s) => {
                                let _ = out_tx
                                    .send(Outbound::Control(ServerMessage::Session {
                                        session: s.info(),
                                    }))
                                    .await;
                            }
                            None => {
                                let _ = out_tx
                                    .send(Outbound::Control(ServerMessage::Error {
                                        code: "not_found".into(),
                                        message: format!("session '{id}' not found"),
                                    }))
                                    .await;
                            }
                        },
                        ClientRequest::Capture {
                            id,
                            include_ansi,
                            scrollback_lines,
                        } => match self.get_session(&id) {
                            Some(s) => {
                                let cap = s.capture(include_ansi, scrollback_lines);
                                let _ = out_tx
                                    .send(Outbound::Control(ServerMessage::Capture(cap)))
                                    .await;
                            }
                            None => {
                                let _ = out_tx
                                    .send(Outbound::Control(ServerMessage::Error {
                                        code: "not_found".into(),
                                        message: format!("session '{id}' not found"),
                                    }))
                                    .await;
                            }
                        },
                        ClientRequest::SendInput {
                            id,
                            data_b64,
                            bracketed_paste,
                            append_enter,
                        } => match self.get_session(&id) {
                            Some(s) => {
                                match base64::engine::general_purpose::STANDARD.decode(&data_b64) {
                                    Ok(bytes) => {
                                        match s.send_input(&bytes, bracketed_paste, append_enter) {
                                            Ok(n) => {
                                                let _ = out_tx
                                                    .send(Outbound::Control(ServerMessage::Ack {
                                                        id: Some(id),
                                                        bytes_written: Some(n),
                                                        bytes_out: Some(s.info().bytes_out),
                                                    }))
                                                    .await;
                                            }
                                            Err(e) => {
                                                let _ = out_tx
                                                    .send(Outbound::Control(
                                                        ServerMessage::Error {
                                                            code: "send_failed".into(),
                                                            message: e.to_string(),
                                                        },
                                                    ))
                                                    .await;
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        let _ = out_tx
                                            .send(Outbound::Control(ServerMessage::Error {
                                                code: "bad_base64".into(),
                                                message: e.to_string(),
                                            }))
                                            .await;
                                    }
                                }
                            }
                            None => {
                                let _ = out_tx
                                    .send(Outbound::Control(ServerMessage::Error {
                                        code: "not_found".into(),
                                        message: format!("session '{id}' not found"),
                                    }))
                                    .await;
                            }
                        },
                        ClientRequest::Resize { id, cols, rows } => match self.get_session(&id) {
                            Some(s) => match s.resize(cols, rows) {
                                Ok(()) => {
                                    let _ = out_tx
                                        .send(Outbound::Control(ServerMessage::Ack {
                                            id: Some(id),
                                            bytes_written: None,
                                            bytes_out: None,
                                        }))
                                        .await;
                                }
                                Err(e) => {
                                    let _ = out_tx
                                        .send(Outbound::Control(ServerMessage::Error {
                                            code: "resize_failed".into(),
                                            message: e.to_string(),
                                        }))
                                        .await;
                                }
                            },
                            None => {
                                let _ = out_tx
                                    .send(Outbound::Control(ServerMessage::Error {
                                        code: "not_found".into(),
                                        message: format!("session '{id}' not found"),
                                    }))
                                    .await;
                            }
                        },
                        ClientRequest::Signal { id, signal } => match self.get_session(&id) {
                            Some(s) => match s.send_signal(signal) {
                                Ok(()) => {
                                    let _ = out_tx
                                        .send(Outbound::Control(ServerMessage::Ack {
                                            id: Some(id),
                                            bytes_written: None,
                                            bytes_out: None,
                                        }))
                                        .await;
                                }
                                Err(e) => {
                                    let _ = out_tx
                                        .send(Outbound::Control(ServerMessage::Error {
                                            code: "signal_failed".into(),
                                            message: e.to_string(),
                                        }))
                                        .await;
                                }
                            },
                            None => {
                                let _ = out_tx
                                    .send(Outbound::Control(ServerMessage::Error {
                                        code: "not_found".into(),
                                        message: format!("session '{id}' not found"),
                                    }))
                                    .await;
                            }
                        },
                        ClientRequest::Kill { id } => {
                            let removed = self
                                .sessions
                                .write()
                                .ok()
                                .and_then(|mut g| g.remove(&id));
                            if let Some(prev) = attachments.remove(&id) {
                                prev.task.abort();
                            }
                            if let Some(s) = removed {
                                let _ = s.send_signal(PtySignal::Kill);
                                let _ = out_tx
                                    .send(Outbound::Control(ServerMessage::Ack {
                                        id: Some(id),
                                        bytes_written: None,
                                        bytes_out: None,
                                    }))
                                    .await;
                            } else {
                                let _ = out_tx
                                    .send(Outbound::Control(ServerMessage::Error {
                                        code: "not_found".into(),
                                        message: format!("session '{id}' not found"),
                                    }))
                                    .await;
                            }
                        }
                        ClientRequest::Attach {
                            id,
                            replay_snapshot,
                        } => match self.get_session(&id) {
                            Some(s) => {
                                if let Some(prev) = attachments.remove(&id) {
                                    prev.task.abort();
                                }
                                // Subscribe BEFORE taking snapshot so no output bytes are lost in the gap.
                                let (mut rx, guard) = s.subscribe();
                                if replay_snapshot {
                                    let (info, ansi_b64, plain) = s.snapshot();
                                    let _ = out_tx
                                        .send(Outbound::Control(ServerMessage::Snapshot {
                                            session: info,
                                            ansi_b64,
                                            plain,
                                        }))
                                        .await;
                                }
                                let tx_out = out_tx.clone();
                                let sid = id.clone();
                                let sess_ref = Arc::clone(&s);
                                let task = tokio::spawn(async move {
                                    loop {
                                        match rx.recv().await {
                                            Ok(BroadcastItem::Output(data)) => {
                                                if tx_out
                                                    .send(Outbound::PtyOutput {
                                                        session_id: sid.clone(),
                                                        data,
                                                    })
                                                    .await
                                                    .is_err()
                                                {
                                                    break;
                                                }
                                            }
                                            Ok(BroadcastItem::Event(ev)) => {
                                                if tx_out
                                                    .send(Outbound::Control(ServerMessage::Event(
                                                        ev,
                                                    )))
                                                    .await
                                                    .is_err()
                                                {
                                                    break;
                                                }
                                            }
                                            Err(broadcast::error::RecvError::Lagged(n)) => {
                                                // Recover slow viewer cleanly with a fresh full VT snapshot!
                                                let _ = tx_out
                                                    .send(Outbound::Control(ServerMessage::Event(
                                                        SessionEvent::Lagged {
                                                            id: sid.clone(),
                                                            dropped_chunks: n,
                                                        },
                                                    )))
                                                    .await;
                                                let (info, ansi_b64, plain) = sess_ref.snapshot();
                                                if tx_out
                                                    .send(Outbound::Control(
                                                        ServerMessage::Snapshot {
                                                            session: info,
                                                            ansi_b64,
                                                            plain,
                                                        },
                                                    ))
                                                    .await
                                                    .is_err()
                                                {
                                                    break;
                                                }
                                            }
                                            Err(broadcast::error::RecvError::Closed) => break,
                                        }
                                    }
                                });
                                attachments.insert(
                                    id,
                                    Attachment {
                                        task,
                                        _guard: guard,
                                    },
                                );
                            }
                            None => {
                                let _ = out_tx
                                    .send(Outbound::Control(ServerMessage::Error {
                                        code: "not_found".into(),
                                        message: format!("session '{id}' not found"),
                                    }))
                                    .await;
                            }
                        },
                        ClientRequest::Detach { id } => {
                            if let Some(prev) = attachments.remove(&id) {
                                prev.task.abort();
                            }
                            let _ = out_tx
                                .send(Outbound::Control(ServerMessage::Ack {
                                    id: Some(id),
                                    bytes_written: None,
                                    bytes_out: None,
                                }))
                                .await;
                        }
                        ClientRequest::Shutdown => {
                            let _ = out_tx
                                .send(Outbound::Control(ServerMessage::Ack {
                                    id: None,
                                    bytes_written: None,
                                    bytes_out: None,
                                }))
                                .await;
                            self.trigger_shutdown();
                            break;
                        }
                    }
                }
            }
        }

        for (_, att) in attachments {
            att.task.abort();
        }
        drop(out_tx);
        let _ = writer_task.await;
        Ok(())
    }

    fn get_session(&self, id: &str) -> Option<Arc<PtySession>> {
        self.sessions
            .read()
            .ok()
            .and_then(|g| g.get(id).cloned())
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Run the persistent `metrodeck-pty` sidecar server until shutdown is requested.
/// Shared by both the standalone `metrodeck-pty serve` binary and `metrodeck-daemon --pty-server`.
pub async fn run_pty_sidecar_server(socket_path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        let srv = PtyServer::new();
        srv.serve_unix(socket_path).await
    }
    #[cfg(not(unix))]
    {
        // Per-launch 256-bit OS CSPRNG token for Windows loopback TCP auth.
        let tok = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let srv = PtyServer::with_auth_token(Some(tok));
        let mut rx = srv.shutdown_subscribe();
        let _addr = srv.serve_tcp("127.0.0.1:0", Some(socket_path)).await?;
        let _ = rx.changed().await;
        Ok(())
    }
}
