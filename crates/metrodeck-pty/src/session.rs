//! Per-session PTY master, child lifecycle, VT100 screen engine, and broadcast fan-out.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{bail, Context, Result};
use base64::Engine;
use chrono::Utc;
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use tokio::sync::broadcast;

use crate::protocol::{CaptureResult, PtySignal, SessionEvent, SessionInfo, SpawnRequest};

const RAW_RING_CAPACITY: usize = 256 * 1024;
const BROADCAST_CAPACITY: usize = 512;

#[derive(Debug, Clone)]
pub enum BroadcastItem {
    Output(Vec<u8>),
    Event(SessionEvent),
}

struct SessionState {
    parser: vt100::Parser,
    cols: u16,
    rows: u16,
    raw_ring: VecDeque<u8>,
    osc_title: String,
    exit_code: Option<i32>,
    last_output_at: Option<String>,
}

pub struct PtySession {
    id: String,
    argv: Vec<String>,
    cwd: Option<String>,
    pid: Option<u32>,
    started_at: String,
    alive: Arc<AtomicBool>,
    bytes_out: Arc<AtomicU64>,
    attached_clients: Arc<AtomicUsize>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    child: Arc<Mutex<Box<dyn Child + Send + Sync>>>,
    state: Arc<Mutex<SessionState>>,
    tx: broadcast::Sender<BroadcastItem>,
}

impl PtySession {
    pub fn spawn(req: SpawnRequest) -> Result<Arc<Self>> {
        if req.id.trim().is_empty() {
            bail!("session id cannot be empty");
        }
        if req.argv.is_empty() {
            bail!("argv must contain at least the executable");
        }
        let cols = req.cols.clamp(20, 500);
        let rows = req.rows.clamp(5, 200);
        let scrollback = req.scrollback_lines.clamp(200, 50_000);

        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .context("openpty failed")?;

        let mut cmd = CommandBuilder::new(&req.argv[0]);
        for arg in &req.argv[1..] {
            cmd.arg(arg);
        }
        if let Some(cwd) = &req.cwd {
            if !cwd.trim().is_empty() {
                cmd.cwd(cwd);
            }
        }
        // Provide a sensible TERM if the caller didn't override it.
        if !req.env.contains_key("TERM") {
            cmd.env("TERM", "xterm-256color");
        }
        for (k, v) in &req.env {
            cmd.env(k, v);
        }

        let child = pair
            .slave
            .spawn_command(cmd)
            .with_context(|| format!("failed to spawn {:?}", req.argv))?;
        let pid = child.process_id();
        // Drop slave in the parent immediately so EOF is observed cleanly when the child exits.
        drop(pair.slave);

        let mut reader = pair
            .master
            .try_clone_reader()
            .context("clone PTY reader failed")?;
        let writer = Arc::new(Mutex::new(
            pair.master
                .take_writer()
                .context("take PTY writer failed")?,
        ));

        let started_at = Utc::now().to_rfc3339();
        let alive = Arc::new(AtomicBool::new(true));
        let bytes_out = Arc::new(AtomicU64::new(0));
        let attached_clients = Arc::new(AtomicUsize::new(0));
        let state = Arc::new(Mutex::new(SessionState {
            parser: vt100::Parser::new(rows, cols, scrollback),
            cols,
            rows,
            raw_ring: VecDeque::with_capacity(16 * 1024),
            osc_title: String::new(),
            exit_code: None,
            last_output_at: None,
        }));
        let child_arc = Arc::new(Mutex::new(child));
        let (tx, _rx) = broadcast::channel(BROADCAST_CAPACITY);

        let session = Arc::new(Self {
            id: req.id.clone(),
            argv: req.argv,
            cwd: req.cwd,
            pid,
            started_at,
            alive: Arc::clone(&alive),
            bytes_out: Arc::clone(&bytes_out),
            attached_clients: Arc::clone(&attached_clients),
            master: Mutex::new(pair.master),
            writer: Arc::clone(&writer),
            child: Arc::clone(&child_arc),
            state: Arc::clone(&state),
            tx: tx.clone(),
        });

        // Dedicated blocking PTY reader thread -> updates VT100 parser + ringbuffer + broadcasts live chunks.
        let id_clone = req.id;
        let reader_writer = Arc::clone(&writer);
        let reader_attached = Arc::clone(&attached_clients);
        std::thread::Builder::new()
            .name(format!("mdpty-rd-{}", &id_clone[..id_clone.len().min(20)]))
            .spawn(move || {
                let mut buf = [0u8; 8192];
                let mut query_scanner = HeadlessQueryScanner::default();
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            let chunk = buf[..n].to_vec();
                            bytes_out.fetch_add(n as u64, Ordering::Relaxed);
                            let mut title_changed: Option<String> = None;
                            let mut cursor_pos = (0u16, 0u16);
                            if let Ok(mut st) = state.lock() {
                                st.parser.process(&chunk);
                                cursor_pos = st.parser.screen().cursor_position();
                                let new_title = st.parser.screen().title().to_string();
                                if new_title != st.osc_title {
                                    st.osc_title = new_title.clone();
                                    title_changed = Some(new_title);
                                }
                                st.last_output_at = Some(Utc::now().to_rfc3339());
                                // Append to bounded raw ringbuffer.
                                if chunk.len() >= RAW_RING_CAPACITY {
                                    st.raw_ring.clear();
                                    st.raw_ring.extend(&chunk[chunk.len() - RAW_RING_CAPACITY..]);
                                } else {
                                    let overflow =
                                        (st.raw_ring.len() + chunk.len()).saturating_sub(RAW_RING_CAPACITY);
                                    if overflow > 0 {
                                        st.raw_ring.drain(..overflow);
                                    }
                                    st.raw_ring.extend(&chunk);
                                }
                            }
                            // When no interactive terminal client (xterm.js) is attached yet,
                            // answer standard terminal capability / cursor probes (DSR, DA1, DA2,
                            // OSC 10/11, Kitty keyboard query) so TUIs like AGY, Claude Code, and
                            // Codex don't stall for 5-10s on startup waiting for an absent terminal.
                            if reader_attached.load(Ordering::Relaxed) == 0 {
                                let reply =
                                    query_scanner.feed(&chunk, cursor_pos.0, cursor_pos.1);
                                if !reply.is_empty() {
                                    if let Ok(mut w) = reader_writer.lock() {
                                        let _ = w.write_all(&reply);
                                        let _ = w.flush();
                                    }
                                }
                            } else {
                                query_scanner.clear();
                            }
                            let _ = tx.send(BroadcastItem::Output(chunk));
                            if let Some(title) = title_changed {
                                let _ = tx.send(BroadcastItem::Event(SessionEvent::TitleChanged {
                                    id: id_clone.clone(),
                                    title,
                                }));
                            }
                        }
                        Err(e) => {
                            // Linux returns EIO on PTY master EOF once the last slave fd closes.
                            if e.raw_os_error() != Some(5) {
                                tracing::debug!(session_id = %id_clone, error = %e, "PTY reader ended");
                            }
                            break;
                        }
                    }
                }

                // Reap child exit code without leaking zombies.
                let exit_code = child_arc
                    .lock()
                    .ok()
                    .and_then(|mut c| c.wait().ok())
                    .map(|status| status.exit_code() as i32);

                alive.store(false, Ordering::SeqCst);
                if let Ok(mut st) = state.lock() {
                    st.exit_code = exit_code;
                }
                let _ = tx.send(BroadcastItem::Event(SessionEvent::Exited {
                    id: id_clone,
                    exit_code,
                }));
            })
            .context("failed to spawn PTY reader thread")?;

        Ok(session)
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    pub fn info(&self) -> SessionInfo {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        SessionInfo {
            id: self.id.clone(),
            pid: self.pid,
            argv: self.argv.clone(),
            cwd: self.cwd.clone(),
            cols: st.cols,
            rows: st.rows,
            alive: self.alive.load(Ordering::SeqCst),
            exit_code: st.exit_code,
            osc_title: st.osc_title.clone(),
            alternate_screen: st.parser.screen().alternate_screen(),
            bytes_out: self.bytes_out.load(Ordering::Relaxed),
            started_at: self.started_at.clone(),
            last_output_at: st.last_output_at.clone(),
            attached_clients: self.attached_clients.load(Ordering::Relaxed),
        }
    }

    pub fn capture(&self, include_ansi: bool, scrollback_lines: usize) -> CaptureResult {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let plain = if scrollback_lines > 0 {
            // Pull visible + requested scrollback lines cleanly.
            let mut out_lines: Vec<String> = Vec::new();
            let prev_offset = st.parser.screen().scrollback();
            st.parser.set_scrollback(scrollback_lines);
            let actual_sb = st.parser.screen().scrollback();
            if actual_sb > 0 {
                // Collect scrollback + visible rows using vt100's rows iterator at offset.
                let mut rows_iter = st.parser.screen().rows(0, st.cols);
                while let Some(r) = rows_iter.next() {
                    out_lines.push(r.trim_end().to_string());
                }
            }
            st.parser.set_scrollback(prev_offset);
            let visible = st.parser.screen().contents();
            if out_lines.is_empty() {
                visible
            } else {
                format!("{}\n{}", out_lines.join("\n"), visible)
            }
        } else {
            st.parser.screen().contents()
        };

        let ansi_b64 = if include_ansi {
            let formatted = st.parser.screen().contents_formatted();
            Some(base64::engine::general_purpose::STANDARD.encode(formatted))
        } else {
            None
        };
        let (cursor_row, cursor_col) = st.parser.screen().cursor_position();
        CaptureResult {
            id: self.id.clone(),
            plain,
            ansi_b64,
            cols: st.cols,
            rows: st.rows,
            cursor_row,
            cursor_col,
            alternate_screen: st.parser.screen().alternate_screen(),
            osc_title: st.osc_title.clone(),
            alive: self.alive.load(Ordering::SeqCst),
            exit_code: st.exit_code,
            bytes_out: self.bytes_out.load(Ordering::Relaxed),
        }
    }

    pub fn snapshot(&self) -> (SessionInfo, String, String) {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let formatted = st.parser.screen().contents_formatted();
        let ansi_b64 = base64::engine::general_purpose::STANDARD.encode(formatted);
        let plain = st.parser.screen().contents();
        let info = SessionInfo {
            id: self.id.clone(),
            pid: self.pid,
            argv: self.argv.clone(),
            cwd: self.cwd.clone(),
            cols: st.cols,
            rows: st.rows,
            alive: self.alive.load(Ordering::SeqCst),
            exit_code: st.exit_code,
            osc_title: st.osc_title.clone(),
            alternate_screen: st.parser.screen().alternate_screen(),
            bytes_out: self.bytes_out.load(Ordering::Relaxed),
            started_at: self.started_at.clone(),
            last_output_at: st.last_output_at.clone(),
            attached_clients: self.attached_clients.load(Ordering::Relaxed),
        };
        (info, ansi_b64, plain)
    }

    pub fn write_bytes(&self, data: &[u8]) -> Result<usize> {
        if !self.is_alive() {
            bail!("session '{}' has already exited", self.id);
        }
        let mut w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        w.write_all(data)?;
        w.flush()?;
        Ok(data.len())
    }

    pub fn send_input(
        &self,
        data: &[u8],
        bracketed_paste: bool,
        append_enter: bool,
    ) -> Result<usize> {
        let mut payload = Vec::with_capacity(data.len() + 16);
        if bracketed_paste {
            payload.extend_from_slice(b"\x1b[200~");
            payload.extend_from_slice(data);
            payload.extend_from_slice(b"\x1b[201~");
        } else {
            payload.extend_from_slice(data);
        }
        let mut written = self.write_bytes(&payload)?;
        if append_enter {
            // If bracketed paste was used, flush paste first and then send CR cleanly.
            if bracketed_paste {
                std::thread::sleep(std::time::Duration::from_millis(12));
            }
            written += self.write_bytes(b"\r")?;
        }
        Ok(written)
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        let cols = cols.clamp(20, 500);
        let rows = rows.clamp(5, 200);
        {
            let m = self.master.lock().unwrap_or_else(|e| e.into_inner());
            m.resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })?;
        }
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.cols = cols;
            st.rows = rows;
            st.parser.set_size(rows, cols);
        }
        let _ = self.tx.send(BroadcastItem::Event(SessionEvent::Resized {
            id: self.id.clone(),
            cols,
            rows,
        }));
        Ok(())
    }

    pub fn send_signal(&self, sig: PtySignal) -> Result<()> {
        match sig {
            PtySignal::Int => {
                // Send Ctrl-C through PTY line discipline first; also signal process group on Unix.
                let _ = self.write_bytes(&[0x03]);
                #[cfg(unix)]
                if let Some(pid) = self.pid {
                    unsafe {
                        let _ = libc::kill(-(pid as libc::pid_t), libc::SIGINT);
                    }
                }
                Ok(())
            }
            PtySignal::Eof => {
                let _ = self.write_bytes(&[0x04]);
                Ok(())
            }
            PtySignal::Term => {
                #[cfg(unix)]
                if let Some(pid) = self.pid {
                    unsafe {
                        let _ = libc::kill(-(pid as libc::pid_t), libc::SIGTERM);
                        let _ = libc::kill(pid as libc::pid_t, libc::SIGTERM);
                    }
                }
                #[cfg(not(unix))]
                if let Ok(mut c) = self.child.lock() {
                    let _ = c.kill();
                }
                Ok(())
            }
            PtySignal::Kill => {
                #[cfg(unix)]
                if let Some(pid) = self.pid {
                    unsafe {
                        let _ = libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
                        let _ = libc::kill(pid as libc::pid_t, libc::SIGKILL);
                    }
                }
                if let Ok(mut c) = self.child.lock() {
                    let _ = c.kill();
                }
                Ok(())
            }
        }
    }

    pub fn subscribe(&self) -> (broadcast::Receiver<BroadcastItem>, AttachGuard) {
        self.attached_clients.fetch_add(1, Ordering::Relaxed);
        let guard = AttachGuard {
            counter: Arc::clone(&self.attached_clients),
        };
        (self.tx.subscribe(), guard)
    }
}

pub struct AttachGuard {
    counter: Arc<AtomicUsize>,
}

impl Drop for AttachGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Lightweight streaming escape-sequence scanner that answers standard terminal capability and
/// cursor-position probes when a `metrodeck-pty` session has zero attached clients (`attached_clients == 0`).
#[derive(Default)]
struct HeadlessQueryScanner {
    pending: Vec<u8>,
}

impl HeadlessQueryScanner {
    fn clear(&mut self) {
        self.pending.clear();
    }

    fn feed(&mut self, chunk: &[u8], cursor_row: u16, cursor_col: u16) -> Vec<u8> {
        let mut replies = Vec::new();
        for &b in chunk {
            if self.pending.is_empty() {
                if b == 0x1b {
                    self.pending.push(b);
                }
                continue;
            }
            self.pending.push(b);
            if self.pending.len() == 2 {
                // Only CSI (`ESC[`) and OSC (`ESC]`) can form supported terminal queries.
                if b != b'[' && b != b']' {
                    self.pending.clear();
                    if b == 0x1b {
                        self.pending.push(b);
                    }
                }
                continue;
            }
            if self.pending.len() > 24 {
                self.pending.clear();
                if b == 0x1b {
                    self.pending.push(b);
                }
                continue;
            }
            match self.pending[1] {
                b'[' => {
                    // CSI terminates at final byte 0x40..=0x7E.
                    if (0x40..=0x7e).contains(&b) {
                        match self.pending.as_slice() {
                            b"\x1b[6n" => {
                                let r = cursor_row.saturating_add(1);
                                let c = cursor_col.saturating_add(1);
                                replies.extend_from_slice(format!("\x1b[{r};{c}R").as_bytes());
                            }
                            b"\x1b[5n" => {
                                replies.extend_from_slice(b"\x1b[0n");
                            }
                            b"\x1b[c" | b"\x1b[0c" => {
                                replies.extend_from_slice(b"\x1b[?62;22c");
                            }
                            b"\x1b[>c" | b"\x1b[>0c" => {
                                replies.extend_from_slice(b"\x1b[>0;276;0c");
                            }
                            b"\x1b[?u" => {
                                replies.extend_from_slice(b"\x1b[?0u");
                            }
                            _ => {}
                        }
                        self.pending.clear();
                    } else if b == 0x1b {
                        self.pending.clear();
                        self.pending.push(0x1b);
                    }
                }
                b']' => {
                    // OSC terminates on BEL (0x07) or ST (`ESC \`).
                    let terminated = b == 0x07
                        || (self.pending.len() >= 4
                            && self.pending[self.pending.len() - 2] == 0x1b
                            && b == b'\\');
                    if terminated {
                        match self.pending.as_slice() {
                            b"\x1b]10;?\x07" | b"\x1b]10;?\x1b\\" => {
                                replies.extend_from_slice(b"\x1b]10;rgb:e6e6/e8e8/ecec\x1b\\");
                            }
                            b"\x1b]11;?\x07" | b"\x1b]11;?\x1b\\" => {
                                replies.extend_from_slice(b"\x1b]11;rgb:0d0d/1010/1717\x1b\\");
                            }
                            _ => {}
                        }
                        self.pending.clear();
                    }
                }
                _ => {
                    self.pending.clear();
                }
            }
        }
        replies
    }
}

#[cfg(test)]
mod headless_query_tests {
    use super::HeadlessQueryScanner;

    #[test]
    fn answers_standard_terminal_queries_including_split_chunks() {
        let mut sc = HeadlessQueryScanner::default();
        assert_eq!(sc.feed(b"hello world", 0, 0), b"");
        // Split ESC[6n across two reads
        assert_eq!(sc.feed(b"prompt \x1b[", 4, 9), b"");
        assert_eq!(sc.feed(b"6n", 4, 9), b"\x1b[5;10R");
        // DA1, DA2, DSR5, Kitty keyboard
        assert_eq!(
            sc.feed(b"\x1b[c\x1b[>0c\x1b[5n\x1b[?u", 0, 0),
            b"\x1b[?62;22c\x1b[>0;276;0c\x1b[0n\x1b[?0u"
        );
        // OSC 10 & OSC 11 (both BEL and ST terminators)
        assert_eq!(
            sc.feed(b"\x1b]10;?\x07\x1b]11;?\x1b\\", 0, 0),
            b"\x1b]10;rgb:e6e6/e8e8/ecec\x1b\\\x1b]11;rgb:0d0d/1010/1717\x1b\\"
        );
        // Non-query CSI sequences produce no reply
        assert_eq!(sc.feed(b"\x1b[32mgreen\x1b[0m\x1b[2J", 0, 0), b"");
    }
}
