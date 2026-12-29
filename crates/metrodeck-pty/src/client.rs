//! Async client for talking to a `metrodeck-pty` sidecar over Unix socket or TCP.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use base64::Engine;
use tokio::io::{AsyncRead, AsyncWrite, ReadHalf, WriteHalf};

use crate::protocol::{
    read_frame, write_json_frame, write_pty_frame, CaptureResult, ClientRequest, Frame, PtySignal,
    ServerMessage, SessionEvent, SessionInfo, SpawnRequest, FRAME_PTY_INPUT, PROTOCOL_VERSION,
};

#[cfg(unix)]
type TransportStream = tokio::net::UnixStream;
#[cfg(not(unix))]
type TransportStream = tokio::net::TcpStream;

#[derive(Debug, Clone)]
pub enum Endpoint {
    #[cfg(unix)]
    Unix(PathBuf),
    Tcp {
        addr: String,
        auth_token: Option<String>,
    },
}

impl Endpoint {
    pub fn from_socket_path(path: &Path) -> Self {
        #[cfg(unix)]
        {
            Self::Unix(path.to_path_buf())
        }
        #[cfg(not(unix))]
        {
            let raw = std::fs::read_to_string(path).unwrap_or_default();
            let mut lines = raw.lines().map(str::trim).filter(|s| !s.is_empty());
            let addr = lines
                .next()
                .map(ToString::to_string)
                .unwrap_or_else(|| "127.0.0.1:18429".to_string());
            let auth_token = lines.next().map(ToString::to_string);
            Self::Tcp { addr, auth_token }
        }
    }
}

pub struct PtyClient {
    reader: Box<dyn AsyncRead + Unpin + Send>,
    writer: Box<dyn AsyncWrite + Unpin + Send>,
}

impl PtyClient {
    #[cfg(unix)]
    pub async fn connect_unix(path: &Path) -> Result<Self> {
        let stream = tokio::net::UnixStream::connect(path)
            .await
            .with_context(|| format!("failed to connect to metrodeck-pty at {}", path.display()))?;
        let (r, w) = tokio::io::split(stream);
        Ok(Self {
            reader: Box::new(r),
            writer: Box::new(w),
        })
    }

    pub async fn connect_tcp(addr: &str) -> Result<Self> {
        let stream = tokio::net::TcpStream::connect(addr)
            .await
            .with_context(|| format!("failed to connect to metrodeck-pty at {addr}"))?;
        let _ = stream.set_nodelay(true);
        let (r, w) = tokio::io::split(stream);
        Ok(Self {
            reader: Box::new(r),
            writer: Box::new(w),
        })
    }

    pub async fn connect(endpoint: &Endpoint) -> Result<Self> {
        match endpoint {
            #[cfg(unix)]
            Endpoint::Unix(p) => Self::connect_unix(p).await,
            Endpoint::Tcp { addr, auth_token } => {
                let mut c = Self::connect_tcp(addr).await?;
                if let Some(tok) = auth_token {
                    c.hello_with_token("metrodeck-client", Some(tok.clone()))
                        .await?;
                }
                Ok(c)
            }
        }
    }

    /// Connect to an already-running `metrodeck-pty`, or auto-spawn a detached sidecar binary
    /// (`metrodeck-pty serve --socket <path>`) and wait until it answers `Ping`.
    pub async fn connect_or_spawn(socket_path: &Path, binary: &Path) -> Result<Self> {
        Self::connect_or_spawn_command(socket_path, binary, &["serve", "--socket"]).await
    }

    /// Connect to an already-running `metrodeck-pty`, or auto-spawn a detached sidecar using
    /// `<program> <pre_socket_args...> <socket_path>` (supporting both standalone `metrodeck-pty`
    /// and built-in `metrodeck-daemon --pty-server --socket <path>`).
    pub async fn connect_or_spawn_command(
        socket_path: &Path,
        program: &Path,
        pre_socket_args: &[&str],
    ) -> Result<Self> {
        async fn try_connect(p: &Path) -> Result<PtyClient> {
            let ep = Endpoint::from_socket_path(p);
            let mut c = PtyClient::connect(&ep).await?;
            c.ping().await?;
            Ok(c)
        }
        if let Ok(c) = try_connect(socket_path).await {
            return Ok(c);
        }
        spawn_detached_sidecar_command(socket_path, program, pre_socket_args)?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
        loop {
            if let Ok(c) = try_connect(socket_path).await {
                return Ok(c);
            }
            if tokio::time::Instant::now() >= deadline {
                bail!(
                    "timed out waiting for metrodeck-pty sidecar at {} (cmd={} {:?})",
                    socket_path.display(),
                    program.display(),
                    pre_socket_args
                );
            }
            tokio::time::sleep(Duration::from_millis(35)).await;
        }
    }

    async fn rpc(&mut self, req: &ClientRequest) -> Result<ServerMessage> {
        write_json_frame(&mut self.writer, req).await?;
        match read_frame(&mut self.reader).await? {
            Some(Frame::Control(raw)) => {
                let msg: ServerMessage = serde_json::from_slice(&raw)?;
                if let ServerMessage::Error { code, message } = &msg {
                    bail!("metrodeck-pty error ({code}): {message}");
                }
                Ok(msg)
            }
            Some(other) => bail!("unexpected non-control frame during RPC: {other:?}"),
            None => bail!("metrodeck-pty connection closed unexpectedly"),
        }
    }

    pub async fn hello(&mut self, client_name: &str) -> Result<(u32, String, usize)> {
        self.hello_with_token(client_name, None).await
    }

    pub async fn hello_with_token(
        &mut self,
        client_name: &str,
        auth_token: Option<String>,
    ) -> Result<(u32, String, usize)> {
        match self
            .rpc(&ClientRequest::Hello {
                client_name: client_name.to_string(),
                protocol_version: PROTOCOL_VERSION,
                auth_token,
            })
            .await?
        {
            ServerMessage::HelloAck {
                pid,
                started_at,
                session_count,
                ..
            } => Ok((pid, started_at, session_count)),
            other => bail!("unexpected Hello reply: {other:?}"),
        }
    }

    pub async fn ping(&mut self) -> Result<()> {
        match self.rpc(&ClientRequest::Ping).await? {
            ServerMessage::Pong => Ok(()),
            other => bail!("unexpected Ping reply: {other:?}"),
        }
    }

    pub async fn spawn(&mut self, req: SpawnRequest) -> Result<SessionInfo> {
        match self.rpc(&ClientRequest::Spawn(req)).await? {
            ServerMessage::Session { session } => Ok(session),
            other => bail!("unexpected Spawn reply: {other:?}"),
        }
    }

    pub async fn list(&mut self) -> Result<Vec<SessionInfo>> {
        match self.rpc(&ClientRequest::List).await? {
            ServerMessage::Sessions { sessions } => Ok(sessions),
            other => bail!("unexpected List reply: {other:?}"),
        }
    }

    pub async fn info(&mut self, id: &str) -> Result<Option<SessionInfo>> {
        write_json_frame(
            &mut self.writer,
            &ClientRequest::Info { id: id.to_string() },
        )
        .await?;
        match read_frame(&mut self.reader).await? {
            Some(Frame::Control(raw)) => match serde_json::from_slice::<ServerMessage>(&raw)? {
                ServerMessage::Session { session } => Ok(Some(session)),
                ServerMessage::Error { code, .. } if code == "not_found" => Ok(None),
                ServerMessage::Error { code, message } => {
                    bail!("metrodeck-pty error ({code}): {message}")
                }
                other => bail!("unexpected Info reply: {other:?}"),
            },
            _ => bail!("metrodeck-pty connection closed"),
        }
    }

    pub async fn capture(
        &mut self,
        id: &str,
        include_ansi: bool,
        scrollback_lines: usize,
    ) -> Result<CaptureResult> {
        match self
            .rpc(&ClientRequest::Capture {
                id: id.to_string(),
                include_ansi,
                scrollback_lines,
            })
            .await?
        {
            ServerMessage::Capture(cap) => Ok(cap),
            other => bail!("unexpected Capture reply: {other:?}"),
        }
    }

    pub async fn send_input(
        &mut self,
        id: &str,
        data: &[u8],
        bracketed_paste: bool,
        append_enter: bool,
    ) -> Result<usize> {
        let data_b64 = base64::engine::general_purpose::STANDARD.encode(data);
        match self
            .rpc(&ClientRequest::SendInput {
                id: id.to_string(),
                data_b64,
                bracketed_paste,
                append_enter,
            })
            .await?
        {
            ServerMessage::Ack { bytes_written, .. } => Ok(bytes_written.unwrap_or(0)),
            other => bail!("unexpected SendInput reply: {other:?}"),
        }
    }

    pub async fn resize(&mut self, id: &str, cols: u16, rows: u16) -> Result<()> {
        match self
            .rpc(&ClientRequest::Resize {
                id: id.to_string(),
                cols,
                rows,
            })
            .await?
        {
            ServerMessage::Ack { .. } => Ok(()),
            other => bail!("unexpected Resize reply: {other:?}"),
        }
    }

    pub async fn signal(&mut self, id: &str, signal: PtySignal) -> Result<()> {
        match self
            .rpc(&ClientRequest::Signal {
                id: id.to_string(),
                signal,
            })
            .await?
        {
            ServerMessage::Ack { .. } => Ok(()),
            other => bail!("unexpected Signal reply: {other:?}"),
        }
    }

    pub async fn kill(&mut self, id: &str) -> Result<()> {
        match self
            .rpc(&ClientRequest::Kill { id: id.to_string() })
            .await?
        {
            ServerMessage::Ack { .. } => Ok(()),
            other => bail!("unexpected Kill reply: {other:?}"),
        }
    }

    pub async fn shutdown(&mut self) -> Result<()> {
        let _ = self.rpc(&ClientRequest::Shutdown).await?;
        Ok(())
    }

    /// Convert this client connection into a live bidirectional attached session stream.
    pub async fn attach(mut self, id: &str, replay_snapshot: bool) -> Result<AttachedSession> {
        write_json_frame(
            &mut self.writer,
            &ClientRequest::Attach {
                id: id.to_string(),
                replay_snapshot,
            },
        )
        .await?;
        Ok(AttachedSession {
            session_id: id.to_string(),
            reader: self.reader,
            writer: self.writer,
        })
    }
}

#[derive(Debug, Clone)]
pub enum AttachedEvent {
    Snapshot {
        session: SessionInfo,
        ansi: Vec<u8>,
        plain: String,
    },
    Output(Vec<u8>),
    SessionEvent(SessionEvent),
}

pub struct AttachedSession {
    session_id: String,
    reader: Box<dyn AsyncRead + Unpin + Send>,
    writer: Box<dyn AsyncWrite + Unpin + Send>,
}

impl AttachedSession {
    pub fn split(self) -> (AttachedReader, AttachedWriter) {
        (
            AttachedReader {
                reader: self.reader,
            },
            AttachedWriter {
                session_id: self.session_id,
                writer: self.writer,
            },
        )
    }

    pub async fn next_event(&mut self) -> Result<Option<AttachedEvent>> {
        read_attached_event(&mut self.reader).await
    }

    pub async fn send_bytes(&mut self, data: &[u8]) -> Result<()> {
        write_pty_frame(&mut self.writer, FRAME_PTY_INPUT, &self.session_id, data).await
    }

    pub async fn resize(&mut self, cols: u16, rows: u16) -> Result<()> {
        write_json_frame(
            &mut self.writer,
            &ClientRequest::Resize {
                id: self.session_id.clone(),
                cols,
                rows,
            },
        )
        .await
    }

    pub async fn detach(mut self) -> Result<()> {
        write_json_frame(
            &mut self.writer,
            &ClientRequest::Detach {
                id: self.session_id,
            },
        )
        .await
    }
}

pub struct AttachedReader {
    reader: Box<dyn AsyncRead + Unpin + Send>,
}

impl AttachedReader {
    pub async fn next_event(&mut self) -> Result<Option<AttachedEvent>> {
        read_attached_event(&mut self.reader).await
    }
}

pub struct AttachedWriter {
    session_id: String,
    writer: Box<dyn AsyncWrite + Unpin + Send>,
}

impl AttachedWriter {
    pub async fn send_bytes(&mut self, data: &[u8]) -> Result<()> {
        write_pty_frame(&mut self.writer, FRAME_PTY_INPUT, &self.session_id, data).await
    }

    pub async fn resize(&mut self, cols: u16, rows: u16) -> Result<()> {
        write_json_frame(
            &mut self.writer,
            &ClientRequest::Resize {
                id: self.session_id.clone(),
                cols,
                rows,
            },
        )
        .await
    }

    pub async fn detach(&mut self) -> Result<()> {
        write_json_frame(
            &mut self.writer,
            &ClientRequest::Detach {
                id: self.session_id.clone(),
            },
        )
        .await
    }
}

async fn read_attached_event(
    reader: &mut (dyn AsyncRead + Unpin + Send),
) -> Result<Option<AttachedEvent>> {
    loop {
        let Some(frame) = read_frame(reader).await? else {
            return Ok(None);
        };
        match frame {
            Frame::PtyOutput { data, .. } => return Ok(Some(AttachedEvent::Output(data))),
            Frame::Control(raw) => match serde_json::from_slice::<ServerMessage>(&raw)? {
                ServerMessage::Snapshot {
                    session,
                    ansi_b64,
                    plain,
                } => {
                    let ansi = base64::engine::general_purpose::STANDARD
                        .decode(&ansi_b64)
                        .unwrap_or_default();
                    return Ok(Some(AttachedEvent::Snapshot {
                        session,
                        ansi,
                        plain,
                    }));
                }
                ServerMessage::Event(ev) => return Ok(Some(AttachedEvent::SessionEvent(ev))),
                ServerMessage::Error { code, message } => {
                    bail!("metrodeck-pty stream error ({code}): {message}")
                }
                ServerMessage::Ack { .. } | ServerMessage::Pong => continue,
                _ => continue,
            },
            Frame::PtyInput { .. } => continue,
        }
    }
}

/// Spawn `metrodeck-pty serve --socket <socket_path>` in its own detached session/process group
/// so it survives parent (`metrodeck-daemon`) restarts and self-updates.
pub fn spawn_detached_sidecar(socket_path: &Path, binary: &Path) -> Result<()> {
    spawn_detached_sidecar_command(socket_path, binary, &["serve", "--socket"])
}

/// Spawn `<program> <pre_socket_args...> <socket_path>` in its own detached session/process group
/// so it survives parent (`metrodeck-daemon`) restarts and self-updates.
pub fn spawn_detached_sidecar_command(
    socket_path: &Path,
    program: &Path,
    pre_socket_args: &[&str],
) -> Result<()> {
    use std::process::{Command, Stdio};

    let mut cmd = Command::new(program);
    cmd.args(pre_socket_args)
        .arg(socket_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW
        const DETACHED_FLAGS: u32 = 0x0000_0008 | 0x0000_0200 | 0x0800_0000;
        cmd.creation_flags(DETACHED_FLAGS);
    }

    cmd.spawn().with_context(|| {
        format!(
            "failed to spawn detached metrodeck-pty sidecar ({} {:?})",
            program.display(),
            pre_socket_args
        )
    })?;
    Ok(())
}

// Keep unused imports silent on non-unix builds.
#[allow(dead_code)]
fn _unused_types(_: Option<ReadHalf<TransportStream>>, _: Option<WriteHalf<TransportStream>>) {}
