//! `mdpty/v1` framed binary + JSON control wire protocol.
//!
//! Every frame on the wire is:
//! ```text
//! +-------------------+---------------+----------------------+
//! | length: u32 (BE)  | kind: u8      | payload: [u8; len-1] |
//! +-------------------+---------------+----------------------+
//! ```
//! - `FRAME_CONTROL (0x01)`: UTF-8 JSON (`ClientRequest` or `ServerMessage`).
//! - `FRAME_PTY_OUTPUT (0x02)`: `[id_len: u16 BE][session_id UTF-8][raw PTY output bytes]`.
//! - `FRAME_PTY_INPUT (0x03)`: `[id_len: u16 BE][session_id UTF-8][raw PTY input bytes]`.

use std::collections::BTreeMap;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const PROTOCOL_VERSION: u32 = 1;
pub const MAX_FRAME_LEN: usize = 16 * 1024 * 1024; // 16 MiB hard cap

pub const FRAME_CONTROL: u8 = 0x01;
pub const FRAME_PTY_OUTPUT: u8 = 0x02;
pub const FRAME_PTY_INPUT: u8 = 0x03;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    Control(Vec<u8>),
    PtyOutput { session_id: String, data: Vec<u8> },
    PtyInput { session_id: String, data: Vec<u8> },
}

pub fn encode_pty_payload(session_id: &str, data: &[u8]) -> Result<Vec<u8>> {
    let id_bytes = session_id.as_bytes();
    if id_bytes.len() > u16::MAX as usize {
        bail!("session_id exceeds 65535 bytes");
    }
    let mut out = Vec::with_capacity(2 + id_bytes.len() + data.len());
    out.extend_from_slice(&(id_bytes.len() as u16).to_be_bytes());
    out.extend_from_slice(id_bytes);
    out.extend_from_slice(data);
    Ok(out)
}

pub fn decode_pty_payload(payload: &[u8]) -> Result<(String, Vec<u8>)> {
    if payload.len() < 2 {
        bail!("truncated PTY frame payload");
    }
    let id_len = u16::from_be_bytes([payload[0], payload[1]]) as usize;
    if payload.len() < 2 + id_len {
        bail!("truncated session_id in PTY frame");
    }
    let session_id = std::str::from_utf8(&payload[2..2 + id_len])
        .context("invalid UTF-8 session_id in PTY frame")?
        .to_string();
    let data = payload[2 + id_len..].to_vec();
    Ok((session_id, data))
}

pub async fn write_raw_frame<W: AsyncWrite + Unpin + ?Sized>(
    writer: &mut W,
    kind: u8,
    payload: &[u8],
) -> Result<()> {
    let total_len = 1usize
        .checked_add(payload.len())
        .context("frame length overflow")?;
    if total_len > MAX_FRAME_LEN {
        bail!("frame length {total_len} exceeds MAX_FRAME_LEN ({MAX_FRAME_LEN})");
    }
    let mut header = [0u8; 5];
    header[..4].copy_from_slice(&(total_len as u32).to_be_bytes());
    header[4] = kind;
    writer.write_all(&header).await?;
    writer.write_all(payload).await?;
    writer.flush().await?;
    Ok(())
}

pub async fn write_json_frame<W: AsyncWrite + Unpin + ?Sized, T: Serialize>(
    writer: &mut W,
    value: &T,
) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    write_raw_frame(writer, FRAME_CONTROL, &bytes).await
}

pub async fn write_pty_frame<W: AsyncWrite + Unpin + ?Sized>(
    writer: &mut W,
    kind: u8,
    session_id: &str,
    data: &[u8],
) -> Result<()> {
    let payload = encode_pty_payload(session_id, data)?;
    write_raw_frame(writer, kind, &payload).await
}

pub async fn read_frame<R: AsyncRead + Unpin + ?Sized>(reader: &mut R) -> Result<Option<Frame>> {
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let total_len = u32::from_be_bytes(len_buf) as usize;
    if total_len == 0 || total_len > MAX_FRAME_LEN {
        bail!("invalid frame length: {total_len}");
    }
    let mut kind_buf = [0u8; 1];
    reader.read_exact(&mut kind_buf).await?;
    let mut payload = vec![0u8; total_len - 1];
    reader.read_exact(&mut payload).await?;
    match kind_buf[0] {
        FRAME_CONTROL => Ok(Some(Frame::Control(payload))),
        FRAME_PTY_OUTPUT => {
            let (session_id, data) = decode_pty_payload(&payload)?;
            Ok(Some(Frame::PtyOutput { session_id, data }))
        }
        FRAME_PTY_INPUT => {
            let (session_id, data) = decode_pty_payload(&payload)?;
            Ok(Some(Frame::PtyInput { session_id, data }))
        }
        other => bail!("unknown frame kind: 0x{other:02x}"),
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PtySignal {
    Int,
    Term,
    Kill,
    Eof,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpawnRequest {
    pub id: String,
    pub argv: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default = "default_cols")]
    pub cols: u16,
    #[serde(default = "default_rows")]
    pub rows: u16,
    #[serde(default = "default_scrollback")]
    pub scrollback_lines: usize,
    /// If true and an existing session with `id` is alive, kill and recreate it.
    #[serde(default)]
    pub replace: bool,
}

fn default_cols() -> u16 {
    120
}
fn default_rows() -> u16 {
    36
}
fn default_scrollback() -> usize {
    4000
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientRequest {
    Hello {
        client_name: String,
        protocol_version: u32,
        #[serde(default)]
        auth_token: Option<String>,
    },
    Ping,
    Spawn(SpawnRequest),
    List,
    Info {
        id: String,
    },
    Capture {
        id: String,
        #[serde(default)]
        include_ansi: bool,
        #[serde(default)]
        scrollback_lines: usize,
    },
    SendInput {
        id: String,
        /// Base64-encoded bytes to send.
        data_b64: String,
        #[serde(default)]
        bracketed_paste: bool,
        #[serde(default)]
        append_enter: bool,
    },
    Resize {
        id: String,
        cols: u16,
        rows: u16,
    },
    Signal {
        id: String,
        signal: PtySignal,
    },
    Kill {
        id: String,
    },
    Attach {
        id: String,
        #[serde(default = "default_true")]
        replay_snapshot: bool,
    },
    Detach {
        id: String,
    },
    Shutdown,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionInfo {
    pub id: String,
    pub pid: Option<u32>,
    pub argv: Vec<String>,
    pub cwd: Option<String>,
    pub cols: u16,
    pub rows: u16,
    pub alive: bool,
    pub exit_code: Option<i32>,
    pub osc_title: String,
    pub alternate_screen: bool,
    pub bytes_out: u64,
    pub started_at: String,
    pub last_output_at: Option<String>,
    pub attached_clients: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureResult {
    pub id: String,
    pub plain: String,
    #[serde(default)]
    pub ansi_b64: Option<String>,
    pub cols: u16,
    pub rows: u16,
    pub cursor_row: u16,
    pub cursor_col: u16,
    pub alternate_screen: bool,
    pub osc_title: String,
    pub alive: bool,
    pub exit_code: Option<i32>,
    pub bytes_out: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum SessionEvent {
    TitleChanged { id: String, title: String },
    Resized { id: String, cols: u16, rows: u16 },
    Exited { id: String, exit_code: Option<i32> },
    Lagged { id: String, dropped_chunks: u64 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    HelloAck {
        protocol_version: u32,
        pid: u32,
        started_at: String,
        session_count: usize,
    },
    Pong,
    Session {
        session: SessionInfo,
    },
    Sessions {
        sessions: Vec<SessionInfo>,
    },
    Capture(CaptureResult),
    Snapshot {
        session: SessionInfo,
        ansi_b64: String,
        plain: String,
    },
    Event(SessionEvent),
    Ack {
        id: Option<String>,
        bytes_written: Option<usize>,
        bytes_out: Option<u64>,
    },
    Error {
        code: String,
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn roundtrip_control_and_raw_pty_frames() {
        let mut buf = Vec::new();
        write_json_frame(&mut buf, &ClientRequest::Ping).await.unwrap();
        write_pty_frame(&mut buf, FRAME_PTY_OUTPUT, "ae-test-1", b"\x1b[32mhello\x1b[0m\r\n")
            .await
            .unwrap();
        write_pty_frame(&mut buf, FRAME_PTY_INPUT, "ae-test-1", b"ls -la\r")
            .await
            .unwrap();

        let mut cursor = std::io::Cursor::new(buf);
        let f1 = read_frame(&mut cursor).await.unwrap().unwrap();
        match f1 {
            Frame::Control(raw) => {
                let req: ClientRequest = serde_json::from_slice(&raw).unwrap();
                assert!(matches!(req, ClientRequest::Ping));
            }
            other => panic!("expected Control, got {other:?}"),
        }
        let f2 = read_frame(&mut cursor).await.unwrap().unwrap();
        assert_eq!(
            f2,
            Frame::PtyOutput {
                session_id: "ae-test-1".into(),
                data: b"\x1b[32mhello\x1b[0m\r\n".to_vec(),
            }
        );
        let f3 = read_frame(&mut cursor).await.unwrap().unwrap();
        assert_eq!(
            f3,
            Frame::PtyInput {
                session_id: "ae-test-1".into(),
                data: b"ls -la\r".to_vec(),
            }
        );
        assert!(read_frame(&mut cursor).await.unwrap().is_none());
    }
}
