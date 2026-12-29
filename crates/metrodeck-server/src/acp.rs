//! Unified Structured Agent Protocol (ACP) stdio transport for MetroDeck.
//!
//! Replaces tmux screen-scraping across all supported coding-agent runtimes with structured
//! bidirectional NDJSON/JSON-RPC stdio protocols:
//! - **AGY** (`agy acp --stdio`) & custom ACP CLIs (`gemini --experimental-acp`, `opencode acp`, etc.):
//!   Native Agent Client Protocol (`initialize`, `session/new|load`, `session/prompt`, `session/update`,
//!   `session/request_permission`, `session/cancel`, `session/close`).
//! - **Claude Code** (`claude --print --verbose --input-format=stream-json --output-format=stream-json
//!   --include-partial-messages --permission-prompt-tool stdio`, or `--dangerously-skip-permissions`
//!   in YOLO mode, or an optional `METRODECK_CLAUDE_ACP_BIN` standard ACP adapter):
//!   Native streaming `text_delta`/`thinking_delta`/`tool_use` and native `control_request`
//!   (`can_use_tool`) -> `control_response` approvals.
//! - **Codex** (`codex app-server`, or an optional `METRODECK_CODEX_ACP_BIN` standard ACP adapter):
//!   Native JSON-RPC 2.0 (`initialize`, `thread/start|resume`, `turn/start`, `turn/interrupt`,
//!   `item/agentMessage/delta`, `item/reasoning/*Delta`, `item/commandExecution|fileChange/requestApproval`).

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use chrono::{DateTime, Utc};
use metrodeck_protocol::{
    AgentActivityInfo, AgentRuntime, AgentSessionSpec, EntityStatus, InteractivePromptInfo,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::{oneshot, Mutex, Notify, RwLock};

use crate::state::AppState;
use crate::transcript::{TranscriptMessage, TranscriptToolCall};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpProtocolKind {
    /// Standard ACP JSON-RPC stdio (`agy acp --stdio`, `gemini --experimental-acp`, custom ACP).
    StandardAcp,
    /// Native Claude Code bidirectional `stream-json` stdio (`--permission-prompt-tool stdio`).
    ClaudeStreamJson,
    /// Native Codex `app-server` JSON-RPC 2.0 stdio.
    CodexAppServer,
}

impl AcpProtocolKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            AcpProtocolKind::StandardAcp => "acp",
            AcpProtocolKind::ClaudeStreamJson => "claude_stream_json",
            AcpProtocolKind::CodexAppServer => "codex_app_server",
        }
    }
}

#[derive(Debug, Clone)]
pub struct AcpPermissionOption {
    pub option_id: String,
    pub name: String,
    pub kind: String,
}

#[derive(Debug, Clone)]
pub enum PendingPermissionPayload {
    StandardAcp {
        rpc_id: Value,
        options: Vec<AcpPermissionOption>,
    },
    ClaudeControl {
        request_id: String,
        tool_input: Value,
    },
    CodexApproval {
        rpc_id: Value,
        method: String,
        requested_permissions: Option<Value>,
    },
}

#[derive(Debug, Clone)]
pub struct PendingAcpPermission {
    pub payload: PendingPermissionPayload,
    pub info: InteractivePromptInfo,
}

#[derive(Debug, Clone, Default)]
pub struct AcpLiveState {
    pub acp_session_id: Option<String>,
    pub active_turn_id: Option<String>,
    pub messages: Vec<TranscriptMessage>,
    pub active_assistant_idx: Option<usize>,
    /// Start index in `messages` of the assistant slots created for the current in-flight turn.
    pub turn_start_idx: Option<usize>,
    pub tool_call_indices: HashMap<String, usize>,
    pub pending_permission: Option<PendingAcpPermission>,
    pub status: Option<EntityStatus>,
    /// Live descriptive activity for the current in-flight turn (e.g. `Running shell · cargo test`).
    pub activity: Option<AgentActivityInfo>,
    /// Which streamed content block the accumulated `text` / `thinking` currently belongs to.
    /// A turn is streamed as several blocks across several assistant messages, and they must be
    /// separated when concatenated or prose runs together ("...end of one.Start of the next").
    stream_message_seq: u64,
    active_text_block: Option<(u64, i64)>,
    active_thinking_block: Option<(u64, i64)>,
}

/// Outcome of attempting to push/steer a follow-up prompt directly into an active ACP turn
/// without interrupting/cancelling the in-flight execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpMidTurnSteerOutcome {
    /// Delivered directly into the active ACP turn (AGY concurrent `session/prompt`,
    /// Claude mid-turn `stream-json` user frame, or Codex `turn/steer`).
    /// The existing turn runner stays alive as the single owner of completion & tail drain.
    InjectedIntoActiveTurn,
    /// No active parent turn is currently in flight (e.g. turn just completed or session is
    /// `WaitingOnSubagents` with only background work running). Caller may start a fresh
    /// turn without cancelling anything.
    NoActiveTurn,
    /// The active turn cannot accept mid-turn steering (e.g. blocked on a permission prompt,
    /// strict ACP v1 adapter rejecting concurrent `session/prompt`, or Codex `/compact`).
    Rejected(String),
}

pub struct AcpLiveSnapshot {
    pub session_id: Option<String>,
    pub messages: Vec<TranscriptMessage>,
    pub interactive_prompt: Option<InteractivePromptInfo>,
    pub status: Option<EntityStatus>,
    pub activity: Option<AgentActivityInfo>,
}

/// Lightweight live status/activity view of an ACP session without cloning `messages`.
#[derive(Debug, Clone)]
pub struct AcpLiveMeta {
    pub session_id: Option<String>,
    pub interactive_prompt: Option<InteractivePromptInfo>,
    pub status: Option<EntityStatus>,
    pub activity: Option<AgentActivityInfo>,
}

pub struct AcpSessionHandle {
    pub agent_id: String,
    pub project_id: Option<String>,
    pub protocol: AcpProtocolKind,
    pub yolo: bool,
    pub session_id: RwLock<String>,
    credentials_dir: PathBuf,
    child_pid: Option<u32>,
    stdin: Mutex<ChildStdin>,
    child: Mutex<Child>,
    next_rpc_id: AtomicU64,
    pending_rpcs: Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>,
    /// Used by event-driven turn protocols (`ClaudeStreamJson` and `CodexAppServer`) to signal
    /// when the current turn finishes (`result` / `turn/completed`).
    turn_waiter: Mutex<Option<oneshot::Sender<Result<(String, String), String>>>>,
    /// Serialises turns on one session.
    ///
    /// Two turns on the same child cannot interleave: the second would overwrite the first's
    /// completion waiter, and the first would then fail with a dropped-waiter error that reads
    /// like the child died. That happens whenever a prompt arrives while a turn is still
    /// running — a queued follow-up, or the operator typing mid-turn.
    turn_lock: Mutex<()>,
    /// In-flight `session/prompt` RPC id (`StandardAcp`), so a cancel that the agent ignores can
    /// still force the turn to unwind instead of hanging for the full turn timeout.
    active_turn_rpc: Mutex<Option<u64>>,
    /// Follow-up `session/prompt` RPCs accepted mid-turn (`StandardAcp`, e.g. `agy acp`), where
    /// the child supersedes the previous `session/prompt` RPC and transfers turn ownership to the
    /// steered RPC without cancelling backend work.
    steered_prompt_rpcs: Mutex<VecDeque<(u64, oneshot::Receiver<Result<Value, String>>)>>,
    /// Count of in-flight `StandardAcp` steer probes deciding whether the child accepted a
    /// concurrent `session/prompt`. `run_prompt_with_command_id` waits for this to reach 0 before
    /// finishing a turn so a superseded RPC #1 never races ahead of pushing RPC #2.
    standard_acp_steer_in_flight: AtomicU32,
    steer_gate_notify: Notify,
    /// Signaled whenever any JSON-RPC response resolves in `resolve_jsonrpc_response`.
    rpc_resolved_notify: Notify,
    /// Number of mid-turn `user` frames injected onto Claude `stream-json` stdin during the
    /// active turn. Used to distinguish mid-turn folding (1 `result`, then silent) from a late
    /// end-of-turn race (2 `result`s where Claude immediately starts a follow-up turn).
    claude_mid_turn_steers: AtomicU32,
    /// Monotonic counter of non-`result` substantive Claude stream frames (`stream_event`,
    /// `assistant`, `system`, `user`), paired with `claude_activity_notify` for race-free
    /// post-`result` follow-up turn detection after a mid-turn steer.
    claude_frame_seq: AtomicU64,
    claude_last_result_frame_seq: AtomicU64,
    claude_activity_notify: Notify,
    /// Buffers a follow-up Claude `result` frame if it arrives in the brief scheduling gap
    /// between Turn 1 resolving `turn_waiter` and the turn loop re-arming `turn_waiter` after
    /// a mid-turn steer.
    buffered_claude_results: Mutex<VecDeque<Result<(String, String), String>>>,
    /// Deadlines for turn-completion frames (`result` / `turn/completed`) still expected for
    /// turns already resolved locally by a cancel; they must never resolve a *newer* turn.
    /// Expiring entries matters: a cancelled turn that never emits its trailing frame would
    /// otherwise leave a credit behind that swallows a real completion and hangs that turn.
    stale_turn_results: Mutex<Vec<Instant>>,
    live: Mutex<AcpLiveState>,
    /// When this session last emitted an `agent.transcript_updated`.
    ///
    /// Shared with the keepalive task so it can tell "nothing to report yet" from "this session
    /// has gone quiet while still working". See `acp_turn_keepalive_loop`.
    last_stream_emit: Mutex<Instant>,
    /// When the child last wrote a frame we could parse.
    ///
    /// Deliberately separate from `last_stream_emit`: this is the child's own liveness, counting
    /// every frame including no-ops, and nothing on our side ever refreshes it. The keepalive
    /// writes `last_stream_emit` on a timer, so measuring silence against that would mask exactly
    /// the stall the turn timeout exists to catch.
    last_frame_at: Mutex<Instant>,
    stderr_tail: Mutex<String>,
    /// True while `session/load` is in flight so replayed historical `session/update` frames are
    /// ignored instead of being stamped with `Utc::now()` at the bottom of the live transcript.
    loading_session: AtomicBool,
    /// True while `cancel_turn` is unwinding an active turn so concurrent `steer_active_turn`
    /// calls reject cleanly instead of steering into a dying / `watcher_gen`-invalidated turn.
    cancelling_turn: AtomicBool,
    closed: AtomicBool,
}

struct LoadingSessionGuard<'a>(&'a AtomicBool);

impl<'a> LoadingSessionGuard<'a> {
    fn enter(flag: &'a AtomicBool) -> Self {
        flag.store(true, Ordering::SeqCst);
        Self(flag)
    }
}

impl Drop for LoadingSessionGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

struct PendingPromptGuard {
    map: Arc<std::sync::Mutex<HashMap<String, Vec<TranscriptMessage>>>>,
    agent_id: String,
    msg_id: String,
}

impl Drop for PendingPromptGuard {
    fn drop(&mut self) {
        let mut guard = self.map.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(list) = guard.get_mut(&self.agent_id) {
            list.retain(|m| m.id != self.msg_id);
            if list.is_empty() {
                guard.remove(&self.agent_id);
            }
        }
    }
}

fn saturating_dec_u32(counter: &AtomicU32) {
    let mut cur = counter.load(Ordering::SeqCst);
    while cur > 0 {
        match counter.compare_exchange_weak(cur, cur - 1, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => break,
            Err(next) => cur = next,
        }
    }
}

struct StandardAcpSteerGateGuard<'a> {
    handle: &'a AcpSessionHandle,
}

impl<'a> StandardAcpSteerGateGuard<'a> {
    fn enter(handle: &'a AcpSessionHandle) -> Self {
        handle
            .standard_acp_steer_in_flight
            .fetch_add(1, Ordering::SeqCst);
        Self { handle }
    }
}

impl Drop for StandardAcpSteerGateGuard<'_> {
    fn drop(&mut self) {
        self.handle
            .standard_acp_steer_in_flight
            .fetch_sub(1, Ordering::SeqCst);
        self.handle.steer_gate_notify.notify_waiters();
    }
}

/// How long a cancelled turn may still claim its trailing completion frame.
const STALE_TURN_CREDIT_TTL: Duration = Duration::from_secs(15);

impl AcpSessionHandle {
    async fn write_json_line(&self, value: &Value) -> Result<(), String> {
        if self.closed.load(Ordering::Relaxed) {
            return Err("ACP session is closed".into());
        }
        let mut line = serde_json::to_string(value).map_err(|e| format!("encode rpc: {e}"))?;
        line.push('\n');
        let mut stdin = self.stdin.lock().await;
        // A write failure here almost always means the child has already died (EPIPE). The
        // errno alone ("Broken pipe") says nothing about why, so attach whatever the child
        // printed on its way out — that is the part an operator can act on.
        if let Err(e) = stdin.write_all(line.as_bytes()).await {
            return Err(format!("write ACP stdin: {e}{}", self.stderr_detail().await));
        }
        if let Err(e) = stdin.flush().await {
            return Err(format!("flush ACP stdin: {e}{}", self.stderr_detail().await));
        }
        Ok(())
    }

    /// Trailing stderr from the child, formatted for appending to an error message.
    ///
    /// stderr is drained by a separate task, so at the moment a write fails the child may have
    /// died without its last line having been read yet. Wait briefly for the drain to catch up
    /// rather than reporting a bare errno — this runs only on the error path.
    async fn stderr_detail(&self) -> String {
        for _ in 0..10 {
            let tail = self.stderr_tail.lock().await.trim().to_string();
            if !tail.is_empty() {
                return format!(": {tail}");
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        String::new()
    }

    async fn call_rpc(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        self.call_rpc_inner(method, params, timeout, false).await
    }

    /// Send a JSON-RPC request and return `(rpc_id, rx)` without waiting for the response.
    async fn send_rpc_no_wait(
        &self,
        method: &str,
        params: Value,
        track_as_turn: bool,
    ) -> Result<(u64, oneshot::Receiver<Result<Value, String>>), String> {
        let id = self.next_rpc_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut map = self.pending_rpcs.lock().await;
            map.insert(id, tx);
        }
        if track_as_turn {
            *self.active_turn_rpc.lock().await = Some(id);
        }
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if let Err(e) = self.write_json_line(&req).await {
            self.pending_rpcs.lock().await.remove(&id);
            self.clear_active_turn_rpc(track_as_turn, id).await;
            return Err(e);
        }
        Ok((id, rx))
    }

    async fn await_turn_rpc(
        &self,
        method: &str,
        id: u64,
        rx: oneshot::Receiver<Result<Value, String>>,
        timeout: Duration,
    ) -> Result<Value, String> {
        let out = match await_turn_until_child_goes_silent(self, rx, timeout).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(format!("ACP process exited while awaiting `{method}`")),
            Err(_) => {
                self.pending_rpcs.lock().await.remove(&id);
                Err(format!(
                    "ACP `{method}` timed out after {}s with no output",
                    timeout.as_secs().max(1)
                ))
            }
        };
        self.clear_active_turn_rpc(true, id).await;
        out
    }

    async fn call_rpc_inner(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
        track_as_turn: bool,
    ) -> Result<Value, String> {
        let (id, rx) = self.send_rpc_no_wait(method, params, track_as_turn).await?;
        if track_as_turn {
            self.await_turn_rpc(method, id, rx, timeout).await
        } else {
            match tokio::time::timeout(timeout, rx).await {
                Ok(Ok(res)) => res,
                Ok(Err(_)) => Err(format!("ACP process exited while awaiting `{method}`")),
                Err(_) => {
                    self.pending_rpcs.lock().await.remove(&id);
                    Err(format!("ACP `{method}` timed out after {}s", timeout.as_secs()))
                }
            }
        }
    }

    async fn clear_active_turn_rpc(&self, tracked: bool, id: u64) {
        if !tracked {
            return;
        }
        let mut cur = self.active_turn_rpc.lock().await;
        if *cur == Some(id) {
            *cur = None;
        }
    }

    async fn active_turn_rpc_id(&self) -> Option<u64> {
        *self.active_turn_rpc.lock().await
    }

    /// Fail a still-outstanding tracked turn RPC (used when the agent ignores `session/cancel`).
    ///
    /// `expected` pins this to the exact turn the caller meant to cancel: by the time the grace
    /// window elapses the agent may have unwound cleanly and a *new* turn may be in flight, and
    /// failing that one would kill healthy work.
    async fn force_fail_turn_rpc(&self, expected: u64, reason: &str) -> bool {
        {
            let mut cur = self.active_turn_rpc.lock().await;
            if *cur != Some(expected) {
                return false;
            }
            *cur = None;
        }
        let tx = self.pending_rpcs.lock().await.remove(&expected);
        match tx {
            Some(tx) => {
                let _ = tx.send(Err(reason.to_string()));
                true
            }
            None => false,
        }
    }

    /// Reply to an agent-initiated JSON-RPC request this client does not implement. Without
    /// this the agent blocks forever waiting on a response that never comes.
    async fn send_error_response(&self, rpc_id: Value, code: i64, message: &str) {
        let resp = json!({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "error": { "code": code, "message": message },
        });
        let _ = self.write_json_line(&resp).await;
    }

    async fn send_notification(&self, method: &str, params: Value) -> Result<(), String> {
        let notif = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        self.write_json_line(&notif).await
    }

    async fn send_response(&self, rpc_id: Value, result: Value) -> Result<(), String> {
        let resp = json!({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "result": result,
        });
        self.write_json_line(&resp).await
    }

    async fn fail_all_pending(&self, reason: &str) {
        let mut map = self.pending_rpcs.lock().await;
        for (_, tx) in map.drain() {
            let _ = tx.send(Err(reason.to_string()));
        }
        if let Some(tx) = self.turn_waiter.lock().await.take() {
            let _ = tx.send(Err(reason.to_string()));
        }
    }
}

/// Manages live ACP / structured stdio sessions keyed by MetroDeck `agent_id`.
#[derive(Default)]
pub struct AcpManager {
    sessions: RwLock<HashMap<String, Arc<AcpSessionHandle>>>,
    bin_override: RwLock<Option<String>>,
    /// Last known transcript for agents whose child has exited.
    ///
    /// A Claude `--print` child exits at the end of every turn, and a crashed one exits mid
    /// reply. Without this the transcript vanishes the moment the child goes — taking with it
    /// the error message and any partial answer explaining what happened — and the next
    /// session re-numbers every message, so the UI re-keys the whole feed and loses scroll.
    retained: RwLock<HashMap<String, RetainedTranscript>>,
    /// Remote session/trajectory IDs explicitly rejected by an ACP child (e.g. `trajectory not found`),
    /// skipped on subsequent `session/load` attempts so recovery opens a fresh working session instead
    /// of looping on a dead trajectory ID.
    stale_session_ids: RwLock<HashSet<String>>,
    /// Manager-level per-agent turn mutex so concurrent turns serialize BEFORE `ensure_session`
    /// and BEFORE mutating `handle.live.messages`. If Turn 1 fails and recycles its handle, Turn 2
    /// acquires this lock afterwards and spawns a fresh child instead of waking up on a dead one.
    agent_turn_locks: std::sync::Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// Prompts currently waiting on `agent_turn_locks` so `live_snapshot` can still show accepted
    /// queued prompts without polluting the active handle's `live.messages` or `self.retained`.
    pending_prompts: Arc<std::sync::Mutex<HashMap<String, Vec<TranscriptMessage>>>>,
    turn_timeout_override: RwLock<Option<Duration>>,
}

fn is_acp_stale_session_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("trajectory not found")
        || lower.contains("session not found")
        || lower.contains("thread not found")
        || lower.contains("unknown session")
        || lower.contains("invalid session")
}

/// Whether an ACP `session/prompt` error indicates the agent gracefully acknowledged an operator
/// cancellation (e.g. JSON-RPC `-32800` / "Request cancelled"), as opposed to the 10s hang
/// watchdog (`"ACP turn cancelled by operator"`) or a real transport/process failure.
fn is_acp_graceful_cancel_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    if lower.contains("acp turn cancelled by operator")
        || lower.contains("timed out")
        || lower.contains("exited")
    {
        return false;
    }
    lower.contains("-32800")
        || lower.contains("cancelled")
        || lower.contains("canceled")
        || lower.contains("interrupted")
}

/// Cap on retained messages per agent, so a long-lived session cannot grow without bound.
const RETAINED_MESSAGE_LIMIT: usize = 400;

#[derive(Clone)]
struct RetainedTranscript {
    session_id: Option<String>,
    messages: Vec<TranscriptMessage>,
    status: Option<EntityStatus>,
}

impl AcpManager {
    pub fn new() -> Self {
        Self {
            retained: RwLock::new(HashMap::new()),
            stale_session_ids: RwLock::new(HashSet::new()),
            agent_turn_locks: std::sync::Mutex::new(HashMap::new()),
            pending_prompts: Arc::new(std::sync::Mutex::new(HashMap::new())),
            sessions: RwLock::new(HashMap::new()),
            bin_override: RwLock::new(None),
            turn_timeout_override: RwLock::new(None),
        }
    }

    fn agent_turn_lock(&self, agent_id: &str) -> Arc<Mutex<()>> {
        let mut guard = self
            .agent_turn_locks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if guard.len() > 2048 {
            guard.retain(|_, lock| Arc::strong_count(lock) > 1);
        }
        guard
            .entry(agent_id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    fn append_pending_prompts(&self, agent_id: &str, messages: &mut Vec<TranscriptMessage>) {
        let pending = {
            let guard = self
                .pending_prompts
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.get(agent_id).cloned()
        };
        if let Some(items) = pending {
            for item in items {
                if !messages.iter().any(|m| m.id == item.id) {
                    messages.push(item);
                }
            }
        }
    }

    /// Override the spawned binary path (useful for deterministic integration tests).
    pub async fn set_bin_override(&self, bin: Option<String>) {
        *self.bin_override.write().await = bin;
    }

    /// Override the per-turn timeout (useful for deterministic timeout-recycle tests).
    #[cfg(test)]
    pub async fn set_turn_timeout_override(&self, timeout: Option<Duration>) {
        *self.turn_timeout_override.write().await = timeout;
    }

    async fn turn_timeout(&self) -> Duration {
        self.turn_timeout_override
            .read()
            .await
            .unwrap_or_else(|| Duration::from_secs(1800))
    }

    /// ACP mode supports AGY, Claude, Codex, and custom ACP-compatible CLIs.
    pub fn supports_runtime(_runtime: &AgentRuntime) -> bool {
        true
    }

    pub async fn has_pending_permission(&self, agent_id: &str) -> bool {
        let handle = { self.sessions.read().await.get(agent_id).cloned() };
        let Some(handle) = handle else {
            return false;
        };
        handle.live.lock().await.pending_permission.is_some()
    }

    /// Whether this ACP agent currently has an in-flight parent turn (`session/prompt`,
    /// Claude `turn_waiter`, or Codex `active_turn_id`/`turn_waiter`).
    ///
    /// Distinct from `spec.status.is_busy()`, which is also true during `WaitingOnSubagents`
    /// after the parent turn has already returned and only background subagents remain active.
    pub async fn has_active_turn(&self, agent_id: &str) -> bool {
        let handle = { self.sessions.read().await.get(agent_id).cloned() };
        let Some(handle) = handle else {
            return false;
        };
        if handle.closed.load(Ordering::Relaxed) {
            return false;
        }
        match handle.protocol {
            AcpProtocolKind::StandardAcp => handle.active_turn_rpc_id().await.is_some(),
            AcpProtocolKind::ClaudeStreamJson => handle.turn_waiter.lock().await.is_some(),
            AcpProtocolKind::CodexAppServer => {
                handle.turn_waiter.lock().await.is_some()
                    || handle.live.lock().await.active_turn_id.is_some()
            }
        }
    }

    /// OS pid of the live ACP child, for walking the background work it has spawned.
    ///
    /// Worth having because the child PERSISTS across turns — it is started lazily on the first
    /// prompt and only exits on failure, a timeout recycle, or `close_session`. So a shell it
    /// launched in one turn is still its descendant afterwards, which is the only handle on ACP
    /// background shells: the tmux collector walks pane pids, and an ACP session has no pane.
    pub async fn child_pid(&self, agent_id: &str) -> Option<u32> {
        let handle = { self.sessions.read().await.get(agent_id).cloned() };
        let handle = handle?;
        if handle.closed.load(Ordering::Relaxed) {
            return None;
        }
        handle.child.lock().await.id()
    }

    /// Current live (or retained) ACP conversation/session ID for this agent,
    /// without cloning the full in-memory transcript.
    pub async fn session_id(&self, agent_id: &str) -> Option<String> {
        let handle = { self.sessions.read().await.get(agent_id).cloned() };
        if let Some(handle) = handle {
            if !handle.closed.load(Ordering::Relaxed) {
                let sid = handle.session_id.read().await.clone();
                if !sid.trim().is_empty() {
                    return Some(sid);
                }
                if let Some(sid) = handle.live.lock().await.acp_session_id.clone() {
                    if !sid.trim().is_empty() {
                        return Some(sid);
                    }
                }
            }
        }
        self.retained
            .read()
            .await
            .get(agent_id)
            .and_then(|r| r.session_id.clone())
            .filter(|s| !s.trim().is_empty())
    }

    /// Align the live ACP status with an authoritative decision made by the turn runner, so the
    /// in-memory stream and SQLite can never report different states for the same agent.
    pub async fn set_live_status(&self, agent_id: &str, status: EntityStatus) {
        let handle = { self.sessions.read().await.get(agent_id).cloned() };
        if let Some(handle) = handle {
            handle.live.lock().await.status = Some(status);
        }
        // The child may already be gone — a failed turn kills it before the runner records the
        // outcome. The retained transcript is what `live_snapshot` serves from that point on, so
        // it has to carry the decision too; otherwise chat reports the stale status the session
        // had mid-turn while the sidebar reads the real one from SQLite.
        if let Some(retained) = self.retained.write().await.get_mut(agent_id) {
            retained.status = Some(status);
        }
    }

    pub async fn live_snapshot(&self, agent_id: &str) -> Option<AcpLiveSnapshot> {
        let handle = { self.sessions.read().await.get(agent_id).cloned() };
        if let Some(handle) = handle {
            if !handle.closed.load(Ordering::Relaxed) {
                let (session_id, mut messages, interactive_prompt, status, activity) = {
                    let guard = handle.live.lock().await;
                    (
                        guard.acp_session_id.clone(),
                        guard.messages.clone(),
                        guard.pending_permission.as_ref().map(|p| p.info.clone()),
                        guard.status,
                        guard.activity.clone(),
                    )
                };
                self.append_pending_prompts(agent_id, &mut messages);
                return Some(AcpLiveSnapshot {
                    session_id,
                    messages,
                    interactive_prompt,
                    status,
                    activity,
                });
            }
        }
        // The child is gone. Serve the last transcript rather than nothing: it carries the
        // failure and any partial reply, which is exactly what the operator needs to see.
        // No interactive prompt is reported — nothing is left alive to answer one.
        let retained = self.retained.read().await.get(agent_id).cloned()?;
        let mut messages = retained.messages;
        self.append_pending_prompts(agent_id, &mut messages);
        Some(AcpLiveSnapshot {
            session_id: retained.session_id,
            messages,
            interactive_prompt: None,
            status: retained.status,
            activity: None,
        })
    }

    /// Lightweight status/activity metadata without deep-cloning the full `messages` transcript.
    pub async fn live_meta(&self, agent_id: &str) -> Option<AcpLiveMeta> {
        let handle = { self.sessions.read().await.get(agent_id).cloned() };
        if let Some(handle) = handle {
            if !handle.closed.load(Ordering::Relaxed) {
                let guard = handle.live.lock().await;
                return Some(AcpLiveMeta {
                    session_id: guard.acp_session_id.clone(),
                    interactive_prompt: guard.pending_permission.as_ref().map(|p| p.info.clone()),
                    status: guard.status,
                    activity: guard.activity.clone(),
                });
            }
        }
        let retained = self.retained.read().await;
        retained.get(agent_id).map(|r| AcpLiveMeta {
            session_id: r.session_id.clone(),
            interactive_prompt: None,
            status: r.status,
            activity: None,
        })
    }

    /// Whether a live (non-closed) child is still registered for this agent.
    ///
    /// Distinct from `live_snapshot`, which deliberately keeps serving the transcript after the
    /// child exits so a failed or truncated turn remains visible.
    pub async fn has_live_handle(&self, agent_id: &str) -> bool {
        self.sessions
            .read()
            .await
            .get(agent_id)
            .map(|h| !h.closed.load(Ordering::Relaxed))
            .unwrap_or(false)
    }

    /// Keep an agent's transcript after its child exits (bounded to 32 retained sessions).
    async fn retain_transcript(&self, handle: &Arc<AcpSessionHandle>) {
        const MAX_RETAINED_SESSIONS: usize = 32;
        let guard = handle.live.lock().await;
        if guard.messages.is_empty() {
            return;
        }
        let start = guard.messages.len().saturating_sub(RETAINED_MESSAGE_LIMIT);
        let mut retained = self.retained.write().await;
        if retained.len() >= MAX_RETAINED_SESSIONS && !retained.contains_key(&handle.agent_id) {
            if let Some(evict_key) = retained.keys().next().cloned() {
                retained.remove(&evict_key);
            }
        }
        retained.insert(
            handle.agent_id.clone(),
            RetainedTranscript {
                session_id: guard.acp_session_id.clone(),
                messages: guard.messages[start..].to_vec(),
                status: guard.status,
            },
        );
    }

    /// Drop a retained transcript (the agent is being torn down or handed to another transport).
    async fn forget_retained(&self, agent_id: &str) {
        self.retained.write().await.remove(agent_id);
    }

    /// Ensure an active structured stdio child process exists for `agent_id` across AGY,
    /// Claude, Codex, or custom ACP CLIs, persisting `conversation_id` on `spec`.
    /// Ensure an active structured-protocol session exists for `agent_id`, spawning and
    /// initializing the CLI child process if needed.
    ///
    /// If initializing with an existing `conversation_id` fails (e.g. `session/load` crashes or
    /// hangs the child on a corrupted trajectory), marks that session ID stale and retries once
    /// in a fresh child process with `session/new` so crash recovery never loops on a dead child.
    pub async fn ensure_session(
        &self,
        state: &AppState,
        agent_id: &str,
    ) -> Result<Arc<AcpSessionHandle>, String> {
        if let Some(existing) = self.sessions.read().await.get(agent_id).cloned() {
            if !existing.closed.load(Ordering::Relaxed) {
                return Ok(existing);
            }
        }

        let spec = state
            .store
            .get_agent_session(agent_id)
            .map_err(|e| format!("agent session not found: {e}"))?;

        let raw_initial_cid = spec
            .conversation_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let initial_cid = match raw_initial_cid {
            Some(cid) if self.stale_session_ids.read().await.contains(&cid) => {
                tracing::warn!(
                    agent_id = %agent_id,
                    conversation_id = %cid,
                    "skipping stale ACP session id previously rejected by backend; starting fresh session"
                );
                None
            }
            other => other,
        };

        match self
            .spawn_and_init_session(state, &spec, agent_id, initial_cid.clone())
            .await
        {
            Ok(handle) => Ok(handle),
            Err(first_err) => {
                let Some(stale_cid) = initial_cid else {
                    return Err(first_err);
                };
                tracing::warn!(
                    agent_id = %agent_id,
                    conversation_id = %stale_cid,
                    error = %first_err,
                    "ACP session init failed while loading existing conversation_id; marking stale and retrying in a fresh child"
                );
                self.stale_session_ids.write().await.insert(stale_cid);
                self.spawn_and_init_session(state, &spec, agent_id, None)
                    .await
            }
        }
    }

    async fn spawn_and_init_session(
        &self,
        state: &AppState,
        spec: &AgentSessionSpec,
        agent_id: &str,
        initial_cid: Option<String>,
    ) -> Result<Arc<AcpSessionHandle>, String> {
        // Ensure no orphaned ACP process from a previous daemon instance is still running for
        // this session before spawning a new child on the same workspace.
        let _ = reap_orphaned_acp_process_for_agent(state, agent_id).await;

        let override_bin = self.bin_override.read().await.clone();
        let spawn_cfg = build_acp_spawn_config(state, spec, override_bin.as_deref()).await?;

        let mut cmd = crate::resource_guard::build_acp_child_command(
            state,
            &spawn_cfg.bin,
            &spawn_cfg.args,
            override_bin.is_none(),
        );
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(target_os = "windows")]
        {
            cmd.creation_flags(0x0800_0000);
        }
        if let Some(ref dir) = spawn_cfg.cwd {
            cmd.current_dir(dir);
        }
        // Security (RUN-R7-M1): Always scrub daemon control-plane secrets (AE_PAIRING_TOKEN,
        // METRODECK_PAIRING_TOKEN, MDT_HUB_REFRESH_TOKEN, AE_*_CLIENT_SECRET), vault/forge tokens,
        // and unrelated AI provider keys before applying MetroDeck's isolated env map.
        crate::net_security::scrub_agent_child_env(&mut cmd, &spec.runtime, spawn_cfg.preserve_host_env);
        for (k, v) in &spawn_cfg.env_map {
            cmd.env(k, v);
        }

        // ETXTBSY is transient: MetroDeck writes helper executables (the git pipeline shim,
        // runtime wrappers) while agents are spawning, and a process that forked while one was
        // open for writing holds that descriptor until it execs. Retry briefly rather than
        // failing a whole session on a race that clears itself in milliseconds.
        let mut child = {
            let mut attempt = 0;
            loop {
                match cmd.spawn() {
                    Ok(child) => break child,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 25 =>
                    {
                        attempt += 1;
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    Err(e) => {
                        return Err(format!(
                            "failed to spawn `{}` ({}) in ACP mode: {e}",
                            spawn_cfg.bin,
                            spawn_cfg.protocol.as_str()
                        ))
                    }
                }
            }
        };
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "ACP child missing stdin pipe".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "ACP child missing stdout pipe".to_string())?;
        let stderr = child.stderr.take();

        if spec.runtime == AgentRuntime::Agy {
            if let Some(ref cid) = initial_cid {
                let home_opt = spawn_cfg.env_map.get("HOME").cloned();
                let cid_owned = cid.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    crate::routes::api::maybe_repair_agy_conversation_db(
                        home_opt.as_deref(),
                        &cid_owned,
                    );
                })
                .await;
            }
        }

        let child_pid = child.id();
        if let Some(pid) = child_pid {
            save_acp_child_pid(&state.config.credentials_dir, agent_id, pid);
        }

        let handle = Arc::new(AcpSessionHandle {
            agent_id: agent_id.to_string(),
            project_id: spec.project_id.clone(),
            protocol: spawn_cfg.protocol,
            yolo: spawn_cfg.yolo_enabled,
            session_id: RwLock::new(initial_cid.clone().unwrap_or_default()),
            credentials_dir: state.config.credentials_dir.clone(),
            child_pid,
            stdin: Mutex::new(stdin),
            child: Mutex::new(child),
            next_rpc_id: AtomicU64::new(1),
            pending_rpcs: Mutex::new(HashMap::new()),
            turn_waiter: Mutex::new(None),
            turn_lock: Mutex::new(()),
            active_turn_rpc: Mutex::new(None),
            steered_prompt_rpcs: Mutex::new(VecDeque::new()),
            standard_acp_steer_in_flight: AtomicU32::new(0),
            steer_gate_notify: Notify::new(),
            rpc_resolved_notify: Notify::new(),
            claude_mid_turn_steers: AtomicU32::new(0),
            claude_frame_seq: AtomicU64::new(0),
            claude_last_result_frame_seq: AtomicU64::new(0),
            claude_activity_notify: Notify::new(),
            buffered_claude_results: Mutex::new(VecDeque::new()),
            stale_turn_results: Mutex::new(Vec::new()),
            live: Mutex::new(AcpLiveState {
                acp_session_id: initial_cid.clone(),
                status: Some(spec.status),
                ..Default::default()
            }),
            last_stream_emit: Mutex::new(Instant::now()),
            last_frame_at: Mutex::new(Instant::now()),
            stderr_tail: Mutex::new(String::new()),
            loading_session: AtomicBool::new(false),
            cancelling_turn: AtomicBool::new(false),
            closed: AtomicBool::new(false),
        });

        if let Some(stderr_pipe) = stderr {
            let err_handle = Arc::clone(&handle);
            tokio::spawn(async move {
                acp_stderr_reader_loop(err_handle, stderr_pipe).await;
            });
        }

        if let Some(prev) = self.retained.read().await.get(agent_id).cloned() {
            let mut live = handle.live.lock().await;
            if live.messages.is_empty() {
                live.messages = prev.messages;
            }
        }

        let reader_handle = Arc::clone(&handle);
        let reader_state = state.clone();
        tokio::spawn(async move {
            acp_stdout_reader_loop(reader_state, reader_handle, stdout).await;
        });

        let keepalive_handle = Arc::clone(&handle);
        let keepalive_state = state.clone();
        tokio::spawn(async move {
            acp_turn_keepalive_loop(keepalive_state, keepalive_handle).await;
        });

        let effective_cwd = spawn_cfg.cwd.unwrap_or_else(|| {
            std::env::current_dir()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| "/tmp".into())
        });

        match spawn_cfg.protocol {
            AcpProtocolKind::StandardAcp => {
                match init_standard_acp_session(state, spec, &handle, &effective_cwd, initial_cid)
                    .await
                {
                    Ok(created_fresh) => {
                        if created_fresh {
                            // Clear stale retained errors/unsent prompts when a brand-new ACP
                            // session starts cleanly via `session/new`.
                            handle.live.lock().await.messages.clear();
                            self.forget_retained(agent_id).await;
                        }
                    }
                    Err(e) => {
                        let detail = {
                            let tail = handle.stderr_tail.lock().await.trim().to_string();
                            if tail.is_empty() {
                                String::new()
                            } else {
                                format!(": {tail}")
                            }
                        };
                        handle.closed.store(true, Ordering::Relaxed);
                        terminate_acp_handle_process(&handle).await;
                        return Err(format!("{e}{detail}"));
                    }
                }
            }
            AcpProtocolKind::ClaudeStreamJson => {
                // Claude Code `stream-json` initializes lazily on the first user NDJSON turn
                // (emitting `{"type":"system","subtype":"init","session_id":...}`) — no separate
                // RPC handshake is required.
            }
            AcpProtocolKind::CodexAppServer => {
                if let Err(e) =
                    init_codex_app_server_session(state, spec, &handle, &effective_cwd, initial_cid)
                        .await
                {
                    let detail = {
                        let tail = handle.stderr_tail.lock().await.trim().to_string();
                        if tail.is_empty() { String::new() } else { format!(": {tail}") }
                    };
                    handle.closed.store(true, Ordering::Relaxed);
                    terminate_acp_handle_process(&handle).await;
                    return Err(format!("{e}{detail}"));
                }
            }
        }

        self.sessions
            .write()
            .await
            .insert(agent_id.to_string(), Arc::clone(&handle));

        Ok(handle)
    }

    /// Execute one full prompt turn over the session's structured protocol, streaming chunks
    /// into live state & SSE. Returns `(assistant_reply_text, stop_reason)`.
    pub async fn run_prompt(
        &self,
        state: &AppState,
        agent_id: &str,
        prompt_text: &str,
    ) -> Result<(String, String), String> {
        self.run_prompt_with_command_id(state, agent_id, prompt_text, None)
            .await
    }

    /// Execute one full prompt turn over the session's structured protocol, propagating `command_id`
    /// onto the live user `TranscriptMessage` and serializing concurrent turns per agent before
    /// `ensure_session` and before mutating `handle.live.messages`.
    pub async fn run_prompt_with_command_id(
        &self,
        state: &AppState,
        agent_id: &str,
        prompt_text: &str,
        command_id: Option<&str>,
    ) -> Result<(String, String), String> {
        let parsed = parse_prompt_with_images(state, agent_id, prompt_text);
        let clean_cmd_id = command_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);

        // A new prompt may arrive while the agent is still blocked on a permission request (a
        // pending prompt leaves the session `NeedsInput`, which does not gate new prompts).
        // Deny it BEFORE waiting on the per-agent turn lock — otherwise the blocked turn could
        // never unwind and we would deadlock waiting for it.
        if let Some(existing) = { self.sessions.read().await.get(agent_id).cloned() } {
            if !existing.closed.load(Ordering::Relaxed) {
                let superseded_permission = { existing.live.lock().await.pending_permission.take() };
                if let Some(pending) = superseded_permission {
                    deny_pending_permission(
                        &existing,
                        pending,
                        "Superseded by a new operator prompt",
                    )
                    .await;
                    emit_permission_cleared(state, agent_id, "superseded_by_prompt").await;
                }
            }
        }

        // Track this accepted prompt in `pending_prompts` while waiting on the manager-level
        // per-agent turn lock so `live_snapshot` reflects it immediately without writing into an
        // in-flight handle's `live.messages` (which could be killed/retained if Turn 1 fails).
        let user_msg_id = format!("acp-u-{}", uuid::Uuid::now_v7().simple());
        let user_created_at = Utc::now().to_rfc3339();
        let pending_guard = {
            let pending_msg = TranscriptMessage {
                id: user_msg_id.clone(),
                role: "user".into(),
                text: parsed.clean_text.clone(),
                thinking: None,
                tool_calls: Vec::new(),
                model: None,
                created_at: Some(user_created_at.clone()),
                queued: true,
                images: parsed.image_paths.clone(),
                command_id: clean_cmd_id.clone(),
            };
            let mut guard = self
                .pending_prompts
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard
                .entry(agent_id.to_string())
                .or_default()
                .push(pending_msg);
            PendingPromptGuard {
                map: Arc::clone(&self.pending_prompts),
                agent_id: agent_id.to_string(),
                msg_id: user_msg_id.clone(),
            }
        };

        // Acquire the manager-level per-agent turn lock BEFORE calling `ensure_session` and BEFORE
        // pushing the user message into `handle.live.messages`. If Turn 1 fails and recycles its
        // handle, Turn 2 wakes up after the recycle completes and spawns a fresh healthy child.
        let agent_lock = self.agent_turn_lock(agent_id);
        let _agent_turn_guard = agent_lock.lock().await;

        let handle = self.ensure_session(state, agent_id).await?;

        let superseded_permission = { handle.live.lock().await.pending_permission.take() };
        if let Some(pending) = superseded_permission {
            deny_pending_permission(&handle, pending, "Superseded by a new operator prompt").await;
            emit_permission_cleared(state, agent_id, "superseded_by_prompt").await;
        }

        let _turn_guard = handle.turn_lock.lock().await;

        // Push the user message and prepare an active assistant accumulator slot under the turn lock.
        let assistant_idx = {
            let mut live = handle.live.lock().await;
            live.status = Some(EntityStatus::Working);
            live.activity = Some(crate::activity::activity_thinking());
            live.pending_permission = None;
            live.messages.push(TranscriptMessage {
                id: user_msg_id,
                role: "user".into(),
                text: parsed.clean_text.clone(),
                thinking: None,
                tool_calls: Vec::new(),
                model: None,
                created_at: Some(user_created_at),
                queued: false,
                images: parsed.image_paths.clone(),
                command_id: clean_cmd_id,
            });
            let now_iso = Utc::now().to_rfc3339();
            let a_idx = live.messages.len();
            live.messages.push(TranscriptMessage {
                id: format!("acp-a-{a_idx}-{}", Utc::now().timestamp_millis()),
                role: "assistant".into(),
                text: String::new(),
                thinking: None,
                tool_calls: Vec::new(),
                model: None,
                created_at: Some(now_iso),
                queued: false,
                images: Vec::new(),
                command_id: None,
            });
            live.active_assistant_idx = Some(a_idx);
            live.turn_start_idx = Some(a_idx);
            live.tool_call_indices.clear();
            a_idx
        };
        drop(pending_guard);

        let _ = state.store.broadcast_ephemeral_event(
            "agent.transcript_updated",
            Some(agent_id.to_string()),
            handle.project_id.clone(),
            json!({
                "agent_id": agent_id,
                "streaming": true,
                "transport": "acp",
                "protocol": handle.protocol.as_str(),
                "activity": crate::activity::activity_thinking(),
            }),
        );

        let turn_timeout = self.turn_timeout().await;
        handle.cancelling_turn.store(false, Ordering::SeqCst);
        let mut timed_out = false;
        let turn_res: Result<String, String> = match handle.protocol {
            AcpProtocolKind::StandardAcp => {
                handle.steered_prompt_rpcs.lock().await.clear();
                let sid = handle.session_id.read().await.clone();
                let blocks = parsed.to_standard_acp_blocks();
                let res = match handle
                    .send_rpc_no_wait(
                        "session/prompt",
                        json!({
                            "sessionId": sid,
                            "prompt": blocks,
                        }),
                        true,
                    )
                    .await
                {
                    Err(e) => Err(e),
                    Ok((mut current_rpc_id, mut current_rx)) => loop {
                        let step_res = handle
                            .await_turn_rpc("session/prompt", current_rpc_id, current_rx, turn_timeout)
                            .await;
                        // Wait if a mid-turn steer probe is actively deciding whether the child
                        // accepted a concurrent `session/prompt` so we never race ahead of it.
                        while handle.standard_acp_steer_in_flight.load(Ordering::SeqCst) > 0 {
                            handle.steer_gate_notify.notified().await;
                        }
                        if let Some((next_rpc_id, next_rx)) =
                            handle.steered_prompt_rpcs.lock().await.pop_front()
                        {
                            // The previous `session/prompt` RPC was superseded by a non-interrupting
                            // mid-turn steer (e.g. `agy acp` `Lease.Steer`): keep the turn alive and
                            // await the steered RPC until IT finishes.
                            *handle.active_turn_rpc.lock().await = Some(next_rpc_id);
                            current_rpc_id = next_rpc_id;
                            current_rx = next_rx;
                            continue;
                        }
                        break step_res;
                    },
                }
                .map(|result| {
                    result
                        .get("stopReason")
                        .and_then(|v| v.as_str())
                        .unwrap_or("end_turn")
                        .to_string()
                })
                .or_else(|e| {
                    // A clean JSON-RPC cancellation response from the child (e.g. -32800 /
                    // "Request cancelled") means the child is healthy and cancelled the turn
                    // cleanly — treat it as a normal `cancelled` stop reason so we do NOT
                    // kill/recycle the child process and terminate its running subagents.
                    if is_acp_graceful_cancel_error(&e) {
                        Ok("cancelled".to_string())
                    } else {
                        Err(e)
                    }
                });
                if let Err(ref e) = res {
                    if e.contains("timed out") {
                        timed_out = true;
                    }
                }
                res
            }
            AcpProtocolKind::ClaudeStreamJson => {
                handle.claude_mid_turn_steers.store(0, Ordering::SeqCst);
                handle.buffered_claude_results.lock().await.clear();
                let (tx, mut rx) = oneshot::channel();
                {
                    *handle.turn_waiter.lock().await = Some(tx);
                }
                let content = parsed.to_claude_content_blocks();
                let user_msg = json!({
                    "type": "user",
                    "message": {
                        "role": "user",
                        "content": content,
                    }
                });
                if let Err(e) = handle.write_json_line(&user_msg).await {
                    handle.turn_waiter.lock().await.take();
                    Err(e)
                } else {
                    loop {
                        let turn_outcome =
                            await_turn_until_child_goes_silent(&handle, rx, turn_timeout).await;
                        match turn_outcome {
                            Ok(Ok(Ok((result_text, subtype)))) => {
                                if !result_text.trim().is_empty() {
                                    let mut live = handle.live.lock().await;
                                    let turn_slice_start = live
                                        .turn_start_idx
                                        .unwrap_or(assistant_idx)
                                        .min(live.messages.len());
                                    // Only backfill `result_text` when NO assistant message from this
                                    // turn slice received any streamed text. On multi-step turns where
                                    // step 1 only holds `tool_use` / `thinking` and step 2 streamed
                                    // the final answer, copying `result_text` into `assistant_idx`
                                    // would duplicate the entire answer into both messages.
                                    let any_turn_text = live.messages[turn_slice_start..]
                                        .iter()
                                        .any(|m| m.role == "assistant" && !m.text.trim().is_empty());
                                    if !any_turn_text {
                                        let has_later_or_tools = live.messages.len() > turn_slice_start + 1
                                            || live
                                                .messages
                                                .get(turn_slice_start)
                                                .is_some_and(|m| {
                                                    m.role != "assistant" || !m.tool_calls.is_empty()
                                                });
                                        if has_later_or_tools {
                                            let last_clean_idx = live.messages[turn_slice_start..]
                                                .iter()
                                                .rposition(|m| {
                                                    m.role == "assistant"
                                                        && m.text.trim().is_empty()
                                                        && m.tool_calls.is_empty()
                                                        && m.thinking
                                                            .as_deref()
                                                            .unwrap_or("")
                                                            .trim()
                                                            .is_empty()
                                                })
                                                .map(|rel| turn_slice_start + rel);
                                            if let Some(idx) = last_clean_idx {
                                                live.messages[idx].text = result_text;
                                            } else {
                                                let now_iso = Utc::now().to_rfc3339();
                                                let new_idx = live.messages.len();
                                                live.messages.push(TranscriptMessage {
                                                    id: format!(
                                                        "acp-a-{new_idx}-{}",
                                                        Utc::now().timestamp_millis()
                                                    ),
                                                    role: "assistant".into(),
                                                    text: result_text,
                                                    thinking: None,
                                                    tool_calls: Vec::new(),
                                                    model: None,
                                                    created_at: Some(now_iso),
                                                    queued: false,
                                                    images: Vec::new(),
                                                    command_id: None,
                                                });
                                            }
                                        } else if let Some(msg) = live.messages.get_mut(turn_slice_start) {
                                            if msg.role == "assistant" {
                                                msg.text = result_text;
                                            }
                                        }
                                    }
                                }

                                // If a prompt was steered mid-turn onto Claude stdin, Claude either:
                                // (A) folded it into the turn that just completed (stdout stays silent), or
                                // (B) finished Turn 1 right as the steer arrived and immediately begins
                                //     Turn 2 (`stream_event` / `assistant` / `result`).
                                // Wait briefly for any immediate follow-up turn so we never flip `Idle`
                                // while Claude is still answering the steered message.
                                if subtype == "cancelled"
                                    || handle.claude_mid_turn_steers.load(Ordering::SeqCst) == 0
                                {
                                    break Ok(subtype);
                                }

                                let seq_at_result =
                                    handle.claude_last_result_frame_seq.load(Ordering::SeqCst);
                                let (tx2, mut rx2) = oneshot::channel();
                                let buffered_next = {
                                    let mut waiter_guard = handle.turn_waiter.lock().await;
                                    let mut buf = handle.buffered_claude_results.lock().await;
                                    if let Some(res) = buf.pop_front() {
                                        Some(res)
                                    } else {
                                        *waiter_guard = Some(tx2);
                                        None
                                    }
                                };
                                if let Some(res) = buffered_next {
                                    saturating_dec_u32(&handle.claude_mid_turn_steers);
                                    let (immed_tx, immed_rx) = oneshot::channel();
                                    let _ = immed_tx.send(res);
                                    rx = immed_rx;
                                    continue;
                                }

                                let follow_up_detected = if handle.claude_frame_seq.load(Ordering::SeqCst)
                                    > seq_at_result
                                {
                                    true
                                } else {
                                    let notified = handle.claude_activity_notify.notified();
                                    tokio::pin!(notified);
                                    tokio::select! {
                                        biased;
                                        res = &mut rx2 => {
                                            // Follow-up turn already resolved within the settle window.
                                            saturating_dec_u32(&handle.claude_mid_turn_steers);
                                            if let Ok(inner) = res {
                                                let (immed_tx, immed_rx) = oneshot::channel();
                                                let _ = immed_tx.send(inner);
                                                rx = immed_rx;
                                                continue;
                                            }
                                            break Err(
                                                "Claude stream-json turn was superseded before it completed"
                                                    .into(),
                                            );
                                        }
                                        _ = &mut notified => true,
                                        _ = tokio::time::sleep(Duration::from_millis(1500)) => false,
                                    }
                                };

                                if follow_up_detected {
                                    saturating_dec_u32(&handle.claude_mid_turn_steers);
                                    rx = rx2;
                                    continue;
                                }

                                // No follow-up frames arrived within the settle window -> Claude
                                // folded the steered message into the turn that just completed.
                                handle.turn_waiter.lock().await.take();
                                handle.claude_mid_turn_steers.store(0, Ordering::SeqCst);
                                break Ok(subtype);
                            }
                            Ok(Ok(Err(e))) => {
                                handle.claude_mid_turn_steers.store(0, Ordering::SeqCst);
                                break Err(e);
                            }
                            Ok(Err(_)) => {
                                handle.claude_mid_turn_steers.store(0, Ordering::SeqCst);
                                break Err(
                                    "Claude stream-json turn was superseded before it completed"
                                        .into(),
                                );
                            }
                            Err(_) => {
                                handle.turn_waiter.lock().await.take();
                                handle.claude_mid_turn_steers.store(0, Ordering::SeqCst);
                                timed_out = true;
                                break Err(format!(
                                    "Claude stream-json turn timed out after {}s with no output",
                                    turn_timeout.as_secs().max(1)
                                ));
                            }
                        }
                    }
                }
            }
            AcpProtocolKind::CodexAppServer => {
                let thread_id = handle.session_id.read().await.clone();
                let (tx, rx) = oneshot::channel();
                {
                    *handle.turn_waiter.lock().await = Some(tx);
                }
                let input = parsed.to_codex_input_items();
                let start_res = handle
                    .call_rpc(
                        "turn/start",
                        json!({
                            "threadId": thread_id,
                            "input": input,
                        }),
                        Duration::from_secs(30),
                    )
                    .await;
                match start_res {
                    Err(e) => {
                        handle.turn_waiter.lock().await.take();
                        if e.contains("timed out") {
                            timed_out = true;
                        }
                        Err(e)
                    }
                    Ok(started) => {
                        let turn_id = started
                            .get("turn")
                            .and_then(|t| t.get("id"))
                            .or_else(|| started.get("turnId"))
                            .and_then(|v| v.as_str())
                            .map(String::from);
                        {
                            handle.live.lock().await.active_turn_id = turn_id;
                        }
                        match await_turn_until_child_goes_silent(&handle, rx, turn_timeout).await {
                            Ok(Ok(Ok((_, stop_reason)))) => Ok(stop_reason),
                            Ok(Ok(Err(e))) => Err(e),
                            Ok(Err(_)) => Err("Codex app-server exited mid-turn".into()),
                            Err(_) => {
                                handle.turn_waiter.lock().await.take();
                                timed_out = true;
                                Err(format!(
                                    "Codex app-server turn timed out after {}s with no output",
                                    turn_timeout.as_secs().max(1)
                                ))
                            }
                        }
                    }
                }
            }
        };

        handle.cancelling_turn.store(false, Ordering::SeqCst);

        match turn_res {
            Ok(stop_reason) => {
                let final_text = {
                    let mut live = handle.live.lock().await;
                    live.active_assistant_idx = None;
                    live.turn_start_idx = None;
                    live.active_turn_id = None;
                    live.pending_permission = None;
                    live.status = Some(EntityStatus::Idle);
                    live.activity = None;
                    // Drop the slot opened for this turn if nothing ever landed in it.
                    if let Some(msg) = live.messages.get(assistant_idx) {
                        if msg.role == "assistant"
                            && msg.text.trim().is_empty()
                            && msg.thinking.as_deref().unwrap_or("").trim().is_empty()
                            && msg.tool_calls.is_empty()
                        {
                            live.messages.remove(assistant_idx);
                        }
                    }
                    // A turn spans several assistant messages — narration, tool calls, then the
                    // answer. The reply is the LAST one with prose, not the first slot: that is
                    // what the operator reads, and what usage accounting and `agent.output`
                    // should carry. Returning the first would report the opening narration as
                    // the answer.
                    live.messages[assistant_idx.min(live.messages.len())..]
                        .iter()
                        .filter(|m| m.role == "assistant" && !m.text.trim().is_empty())
                        .next_back()
                        .map(|m| m.text.clone())
                        .unwrap_or_default()
                };
                if handle.closed.load(Ordering::Relaxed) {
                    self.retain_transcript(&handle).await;
                }
                Ok((final_text, stop_reason))
            }
            Err(err_msg) => {
                let had_pending_permission = {
                    let mut live = handle.live.lock().await;
                    live.active_assistant_idx = None;
                    live.turn_start_idx = None;
                    live.active_turn_id = None;
                    let had_perm = live.pending_permission.take().is_some();
                    live.status = Some(EntityStatus::Idle);
                    live.activity = None;
                    // A turn can fail *after* text or tool calls have already streamed in (across
                    // one or more assistant messages in this turn) — a timeout, the child dying
                    // mid-reply, a cancelled turn. Keep any partial output and mark it truncated.
                    let turn_slice_start = assistant_idx.min(live.messages.len());
                    let truncated_partial = live.messages[turn_slice_start..].iter().any(|m| {
                        m.role == "assistant"
                            && (!m.text.trim().is_empty() || !m.tool_calls.is_empty())
                    });
                    if truncated_partial {
                        // Drop an untouched placeholder slot at `assistant_idx` if later slots carry
                        // the partial output so no empty bubble lingers before the real work.
                        if live.messages.len() > turn_slice_start + 1 {
                            if let Some(first) = live.messages.get(turn_slice_start) {
                                if first.role == "assistant"
                                    && first.text.trim().is_empty()
                                    && first.thinking.as_deref().unwrap_or("").trim().is_empty()
                                    && first.tool_calls.is_empty()
                                {
                                    live.messages.remove(turn_slice_start);
                                }
                            }
                        }
                        let now_iso = Utc::now().to_rfc3339();
                        live.messages.push(TranscriptMessage {
                            id: format!("acp-trunc-{}", Utc::now().timestamp_millis()),
                            role: "error".into(),
                            text: format!(
                                "Reply above is incomplete — the stream ended before the turn \
                                 finished: {err_msg}"
                            ),
                            thinking: None,
                            tool_calls: Vec::new(),
                            model: None,
                            created_at: Some(now_iso),
                            queued: false,
                            images: Vec::new(),
                            command_id: None,
                        });
                    } else if let Some(msg) = live.messages.get_mut(assistant_idx) {
                        if msg.text.trim().is_empty() && msg.tool_calls.is_empty() {
                            msg.role = "error".into();
                            msg.text = format!("ACP turn error: {err_msg}");
                        }
                    }
                    had_perm
                };
                if had_pending_permission {
                    emit_permission_cleared(
                        state,
                        agent_id,
                        if timed_out {
                            "turn_timed_out"
                        } else {
                            "turn_failed"
                        },
                    )
                    .await;
                }
                if is_acp_stale_session_error(&err_msg) {
                    let stale_sid = handle.session_id.read().await.clone();
                    if !stale_sid.trim().is_empty() {
                        self.stale_session_ids.write().await.insert(stale_sid);
                    }
                }
                // Retain the transcript BEFORE recycling so the error message and any partial
                // reply always survive even when the child process is torn down.
                self.retain_transcript(&handle).await;
                if timed_out {
                    tracing::warn!(
                        agent_id = %agent_id,
                        protocol = handle.protocol.as_str(),
                        "ACP turn timed out; recycling unresponsive child process so the next turn resumes cleanly"
                    );
                    self.recycle_failed_handle(
                        agent_id,
                        &handle,
                        "ACP turn timed out; recycling child process",
                    )
                    .await;
                } else if !handle.closed.load(Ordering::Relaxed) {
                    tracing::warn!(
                        agent_id = %agent_id,
                        protocol = handle.protocol.as_str(),
                        error = %err_msg,
                        "ACP turn failed on live child; recycling handle so the next turn starts cleanly"
                    );
                    self.recycle_failed_handle(
                        agent_id,
                        &handle,
                        "ACP turn failed; recycling child process",
                    )
                    .await;
                }
                Err(err_msg)
            }
        }
    }

    /// Answer an in-flight native permission prompt across AGY ACP, Claude `control_request`,
    /// or Codex `requestApproval`.
    pub async fn respond_permission(
        &self,
        state: &AppState,
        agent_id: &str,
        choice: &str,
        always_allow: bool,
    ) -> Result<bool, String> {
        let handle = {
            self.sessions
                .read()
                .await
                .get(agent_id)
                .cloned()
                .ok_or_else(|| "no active ACP session for agent".to_string())?
        };

        let pending = {
            let mut live = handle.live.lock().await;
            live.pending_permission.take()
        };

        let Some(pending) = pending else {
            return Ok(false);
        };

        match pending.payload {
            PendingPermissionPayload::StandardAcp { rpc_id, options } => {
                let response_payload =
                    match select_acp_permission_option(&options, choice, always_allow) {
                        Some(option_id) => json!({
                            "outcome": {
                                "outcome": "selected",
                                "optionId": option_id,
                            }
                        }),
                        None => json!({
                            "outcome": {
                                "outcome": "cancelled",
                            }
                        }),
                    };
                handle.send_response(rpc_id, response_payload).await?;
            }
            PendingPermissionPayload::ClaudeControl {
                request_id,
                tool_input,
            } => {
                let intent = classify_approval_intent(choice, always_allow);
                let inner = match intent {
                    ApprovalIntent::AllowOnce | ApprovalIntent::AllowAlways => json!({
                        "behavior": "allow",
                        "updatedInput": tool_input,
                    }),
                    ApprovalIntent::Deny => json!({
                        "behavior": "deny",
                        "message": "Denied by MetroDeck operator",
                    }),
                };
                let resp = json!({
                    "type": "control_response",
                    "response": {
                        "subtype": "success",
                        "request_id": request_id,
                        "response": inner,
                    }
                });
                handle.write_json_line(&resp).await?;
            }
            PendingPermissionPayload::CodexApproval {
                rpc_id,
                method,
                requested_permissions,
            } => {
                let intent = classify_approval_intent(choice, always_allow);
                let result = build_codex_approval_result(
                    &method,
                    intent,
                    requested_permissions.as_ref(),
                );
                handle.send_response(rpc_id, result).await?;
            }
        }

        {
            let mut live = handle.live.lock().await;
            live.status = Some(EntityStatus::Working);
        }

        if let Ok(mut spec) = state.store.get_agent_session(agent_id) {
            spec.status = EntityStatus::Working;
            spec.updated_at = Utc::now();
            let _ = state.store.upsert_agent_session(spec.clone());
            let _ = state
                .store
                .update_entity_status(agent_id, EntityStatus::Working);
            let _ = state.store.append_event(
                "agent.interactive_prompt_cleared",
                Some(agent_id.to_string()),
                spec.project_id.clone(),
                json!({ "agent_id": agent_id, "transport": "acp" }),
            );
            let _ = state.store.append_event(
                "agent.approval_responded",
                Some(agent_id.to_string()),
                spec.project_id.clone(),
                json!({
                    "agent_id": agent_id,
                    "choice": choice,
                    "transport": "acp",
                }),
            );
            let _ = state.store.append_event(
                "agent.status_changed",
                Some(agent_id.to_string()),
                spec.project_id,
                json!({
                    "agent_id": agent_id,
                    "status": EntityStatus::Working,
                    "approval_response": choice,
                }),
            );
        }

        Ok(true)
    }

    /// Gracefully interrupt an in-flight turn (`session/cancel`, Claude `control_request`
    /// interrupt, or Codex `turn/interrupt`).
    ///
    /// Takes `state` so that dropping an in-flight permission request also clears the operator's
    /// permission card — otherwise the UI keeps showing a prompt that can no longer be answered.
    pub async fn cancel_turn(&self, state: &AppState, agent_id: &str) -> Result<bool, String> {
        let handle = { self.sessions.read().await.get(agent_id).cloned() };
        let Some(handle) = handle else {
            return Ok(false);
        };
        if handle.closed.load(Ordering::Relaxed) {
            return Ok(false);
        }

        // Unblock any pending permission request first so the turn unwinds cleanly.
        let (pending, active_turn_id) = {
            let mut live = handle.live.lock().await;
            (live.pending_permission.take(), live.active_turn_id.clone())
        };
        let had_pending_permission = pending.is_some();
        if let Some(p) = pending {
            deny_pending_permission(&handle, p, "Interrupted by operator").await;
            emit_permission_cleared(state, agent_id, "interrupted").await;
        }

        let sid = handle.session_id.read().await.clone();
        let mut cancelled_turn = false;
        match handle.protocol {
            AcpProtocolKind::StandardAcp => {
                // Only send `session/cancel` when a parent `session/prompt` turn is actually in
                // flight. Sending a stray `session/cancel` while idle in `WaitingOnSubagents`
                // cancels the agent's running background subagents even though no parent turn is
                // active.
                handle.steered_prompt_rpcs.lock().await.clear();
                if let Some(cancelled_rpc_id) = handle.active_turn_rpc_id().await {
                    cancelled_turn = true;
                    handle.cancelling_turn.store(true, Ordering::SeqCst);
                    if !sid.is_empty() {
                        handle
                            .send_notification("session/cancel", json!({ "sessionId": sid }))
                            .await?;
                    }
                    // `session/cancel` is a notification: an agent that ignores it would otherwise
                    // hold the turn open for the full 1800s prompt timeout. Give it a grace window,
                    // then force the outstanding `session/prompt` to unwind.
                    let watchdog = Arc::clone(&handle);
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_secs(10)).await;
                        if watchdog
                            .force_fail_turn_rpc(
                                cancelled_rpc_id,
                                "ACP turn cancelled by operator",
                            )
                            .await
                        {
                            tracing::warn!(
                                agent_id = %watchdog.agent_id,
                                "ACP agent ignored session/cancel; forced the turn to unwind"
                            );
                        }
                    });
                }
            }
            AcpProtocolKind::ClaudeStreamJson => {
                // Only send an interrupt control_request when a parent turn is actually in flight;
                // sending it while idle in `WaitingOnSubagents` cancels running subagents.
                handle.claude_mid_turn_steers.store(0, Ordering::SeqCst);
                handle.buffered_claude_results.lock().await.clear();
                let maybe_tx = {
                    let mut waiter_guard = handle.turn_waiter.lock().await;
                    if let Some(tx) = waiter_guard.take() {
                        // Push stale credit BEFORE dropping `turn_waiter` and BEFORE awaiting
                        // stdin write so a `result` landing on stdout during the write consumes
                        // this credit instead of leaving an orphan credit to swallow Prompt 2.
                        handle.cancelling_turn.store(true, Ordering::SeqCst);
                        handle
                            .stale_turn_results
                            .lock()
                            .await
                            .push(Instant::now() + STALE_TURN_CREDIT_TTL);
                        Some(tx)
                    } else {
                        None
                    }
                };
                if let Some(tx) = maybe_tx {
                    cancelled_turn = true;
                    let req_id = format!("int-{}", Utc::now().timestamp_millis());
                    let _ = handle
                        .write_json_line(&json!({
                            "type": "control_request",
                            "request_id": req_id,
                            "request": { "subtype": "interrupt" }
                        }))
                        .await;
                    let _ = tx.send(Ok((String::new(), "cancelled".into())));
                }
            }
            AcpProtocolKind::CodexAppServer => {
                let waiter = {
                    let mut waiter_guard = handle.turn_waiter.lock().await;
                    let w = waiter_guard.take();
                    if w.is_some() {
                        // Push stale credit BEFORE awaiting `turn/interrupt` RPC so Codex's
                        // `turn/completed` arriving during the RPC consumes this credit instead
                        // of leaving an orphan credit that later swallows Prompt 2's completion.
                        handle.cancelling_turn.store(true, Ordering::SeqCst);
                        handle
                            .stale_turn_results
                            .lock()
                            .await
                            .push(Instant::now() + STALE_TURN_CREDIT_TTL);
                    }
                    w
                };
                if active_turn_id.is_some() || waiter.is_some() {
                    cancelled_turn = true;
                    handle.cancelling_turn.store(true, Ordering::SeqCst);
                    if !sid.is_empty() {
                        if let Some(tid) = active_turn_id {
                            let _ = handle
                                .call_rpc(
                                    "turn/interrupt",
                                    json!({ "threadId": sid, "turnId": tid }),
                                    Duration::from_secs(5),
                                )
                                .await;
                        }
                    }
                    if let Some(tx) = waiter {
                        let _ = tx.send(Ok((String::new(), "cancelled".into())));
                    }
                }
            }
        }

        if cancelled_turn || had_pending_permission {
            handle.live.lock().await.status = Some(EntityStatus::Idle);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Push/steer a follow-up prompt directly into an active ACP turn WITHOUT calling
    /// `cancel_turn` / `session/cancel` / `turn/interrupt`:
    /// - **AGY / `StandardAcp`**: sends a concurrent `session/prompt` on the active `sessionId`.
    ///   `agy acp` transfers turn ownership (`Lease.Steer`) without cancelling backend work;
    ///   ACP v2 adapters acknowledge immediately; strict ACP v1 adapters reject cleanly while
    ///   leaving the running turn untouched.
    /// - **Claude (`ClaudeStreamJson`)**: writes a `{"type":"user", ...}` NDJSON line onto stdin;
    ///   Claude Code folds it mid-turn at the next tool boundary (or seamlessly runs it next if
    ///   Turn 1 was already wrapping up).
    /// - **Codex (`CodexAppServer`)**: sends `turn/steer` with `{threadId, expectedTurnId, input}`.
    pub async fn steer_active_turn(
        &self,
        state: &AppState,
        agent_id: &str,
        prompt_text: &str,
        command_id: Option<&str>,
    ) -> Result<AcpMidTurnSteerOutcome, String> {
        let handle = { self.sessions.read().await.get(agent_id).cloned() };
        let Some(handle) = handle else {
            return Ok(AcpMidTurnSteerOutcome::NoActiveTurn);
        };
        if handle.closed.load(Ordering::Relaxed) {
            return Ok(AcpMidTurnSteerOutcome::NoActiveTurn);
        }

        // If the active turn is blocked waiting on a permission/question card, do not pretend a
        // mid-turn steer succeeded — let the caller resolve/cancel cleanly (matching `agy acp`'s
        // own rule).
        if handle.live.lock().await.pending_permission.is_some() {
            return Ok(AcpMidTurnSteerOutcome::Rejected(
                "active ACP turn is waiting for a permission response".into(),
            ));
        }

        let parsed = parse_prompt_with_images(state, agent_id, prompt_text);
        let clean_cmd_id = command_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);

        match handle.protocol {
            AcpProtocolKind::CodexAppServer => {
                let sid = handle.session_id.read().await.clone();
                let active_turn_id = handle.live.lock().await.active_turn_id.clone();
                let has_waiter = handle.turn_waiter.lock().await.is_some();
                if !has_waiter && active_turn_id.is_none() {
                    return Ok(AcpMidTurnSteerOutcome::NoActiveTurn);
                }
                let Some(expected_turn_id) = active_turn_id.filter(|s| !s.trim().is_empty()) else {
                    return Ok(AcpMidTurnSteerOutcome::Rejected(
                        "Codex active turn id is not yet established".into(),
                    ));
                };
                if sid.trim().is_empty() {
                    return Ok(AcpMidTurnSteerOutcome::NoActiveTurn);
                }
                // Stage the user message BEFORE sending `turn/steer` so any post-steer deltas
                // emitted immediately by Codex land in a fresh assistant message below `User2`.
                let staged = stage_steered_user_message(&handle, &parsed, clean_cmd_id).await;
                let input = parsed.to_codex_input_items();
                match handle
                    .call_rpc(
                        "turn/steer",
                        json!({
                            "threadId": sid,
                            "expectedTurnId": expected_turn_id,
                            "input": input,
                        }),
                        Duration::from_secs(15),
                    )
                    .await
                {
                    Ok(resp) => {
                        if let Some(tid) = resp
                            .get("turnId")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            handle.live.lock().await.active_turn_id = Some(tid.to_string());
                        }
                        emit_steered_transcript_updated(state, &handle);
                        Ok(AcpMidTurnSteerOutcome::InjectedIntoActiveTurn)
                    }
                    Err(err) => {
                        rollback_steered_user_message(&handle, staged).await;
                        if !self.has_active_turn(agent_id).await {
                            Ok(AcpMidTurnSteerOutcome::NoActiveTurn)
                        } else {
                            Ok(AcpMidTurnSteerOutcome::Rejected(err))
                        }
                    }
                }
            }
            AcpProtocolKind::ClaudeStreamJson => {
                if handle.cancelling_turn.load(Ordering::SeqCst) {
                    return Ok(AcpMidTurnSteerOutcome::Rejected(
                        "active turn is cancelling".into(),
                    ));
                }
                // Hold `turn_waiter` across the active check and `claude_mid_turn_steers` increment
                // so a racing `result` frame on stdout cannot complete & exit the turn runner
                // between checking `turn_waiter.is_some()` and bumping `claude_mid_turn_steers`.
                let staged = {
                    let waiter_guard = handle.turn_waiter.lock().await;
                    if waiter_guard.is_none() {
                        return Ok(AcpMidTurnSteerOutcome::NoActiveTurn);
                    }
                    handle.claude_mid_turn_steers.fetch_add(1, Ordering::SeqCst);
                    drop(waiter_guard);
                    stage_steered_user_message(&handle, &parsed, clean_cmd_id).await
                };
                let content = parsed.to_claude_content_blocks();
                let user_msg = json!({
                    "type": "user",
                    "message": {
                        "role": "user",
                        "content": content,
                    }
                });
                if let Err(e) = handle.write_json_line(&user_msg).await {
                    saturating_dec_u32(&handle.claude_mid_turn_steers);
                    rollback_steered_user_message(&handle, staged).await;
                    return Err(e);
                }
                emit_steered_transcript_updated(state, &handle);
                Ok(AcpMidTurnSteerOutcome::InjectedIntoActiveTurn)
            }
            AcpProtocolKind::StandardAcp => {
                if handle.cancelling_turn.load(Ordering::SeqCst) {
                    return Ok(AcpMidTurnSteerOutcome::Rejected(
                        "active turn is cancelling".into(),
                    ));
                }
                // Enter the steer gate BEFORE reading `active_turn_rpc_id` so the active turn
                // runner cannot finish, see `standard_acp_steer_in_flight == 0`, and exit between
                // the read and pushing the steered RPC (which would orphan the steered prompt).
                let _steer_gate = StandardAcpSteerGateGuard::enter(&handle);
                if handle.cancelling_turn.load(Ordering::SeqCst) {
                    return Ok(AcpMidTurnSteerOutcome::Rejected(
                        "active turn is cancelling".into(),
                    ));
                }
                let Some(orig_rpc_id) = handle.active_turn_rpc_id().await else {
                    return Ok(AcpMidTurnSteerOutcome::NoActiveTurn);
                };
                let sid = handle.session_id.read().await.clone();
                if sid.trim().is_empty() {
                    return Ok(AcpMidTurnSteerOutcome::NoActiveTurn);
                }
                // Stage the user message BEFORE sending the concurrent `session/prompt` so
                // `session/update` chunks emitted immediately after steering always start a fresh
                // assistant message below `User2`. Rolled back cleanly if rejected.
                let staged = stage_steered_user_message(&handle, &parsed, clean_cmd_id).await;
                let blocks = parsed.to_standard_acp_blocks();
                let (new_rpc_id, mut new_rx) = match handle
                    .send_rpc_no_wait(
                        "session/prompt",
                        json!({
                            "sessionId": sid,
                            "prompt": blocks,
                        }),
                        false,
                    )
                    .await
                {
                    Ok(pair) => pair,
                    Err(e) => {
                        rollback_steered_user_message(&handle, staged).await;
                        return Err(e);
                    }
                };

                // Probe briefly to distinguish:
                // 1. Strict ACP v1 server rejecting concurrent `session/prompt` (`Err`) -> Rejected
                // 2. ACP v2 server ACKing message insertion immediately (`Ok`) -> Injected (RPC #1 stays owner)
                // 3. `agy acp` superseding `orig_rpc_id` and transferring turn ownership to `new_rpc_id` ->
                //    push `(new_rpc_id, new_rx)` onto `steered_prompt_rpcs` and update `active_turn_rpc`!
                let probe_deadline = tokio::time::Instant::now() + Duration::from_millis(250);
                let immediate_outcome = loop {
                    let orig_still_pending =
                        handle.pending_rpcs.lock().await.contains_key(&orig_rpc_id);
                    if !orig_still_pending {
                        // `orig_rpc_id` already resolved (e.g. `agy acp` superseded RPC #1).
                        // Still peek `new_rx` with `try_recv` in case `new_rx` also errored.
                        match new_rx.try_recv() {
                            Ok(Err(e)) => break Some(Err(e)),
                            Ok(Ok(_)) => break Some(Ok(())),
                            Err(oneshot::error::TryRecvError::Closed) => {
                                break Some(Err("ACP process exited during steer".into()));
                            }
                            Err(oneshot::error::TryRecvError::Empty) => break None,
                        }
                    }

                    let notified = handle.rpc_resolved_notify.notified();
                    tokio::pin!(notified);
                    tokio::select! {
                        biased;
                        res = &mut new_rx => {
                            match res {
                                Ok(Ok(_)) => break Some(Ok(())),
                                Ok(Err(e)) => break Some(Err(e)),
                                Err(_) => break Some(Err("ACP process exited during steer".into())),
                            }
                        }
                        _ = &mut notified => {
                            // Re-check whether `orig_rpc_id` resolved on the next iteration.
                            continue;
                        }
                        _ = tokio::time::sleep_until(probe_deadline) => {
                            break None;
                        }
                    }
                };

                match immediate_outcome {
                    Some(Err(e)) => {
                        rollback_steered_user_message(&handle, staged).await;
                        Ok(AcpMidTurnSteerOutcome::Rejected(e))
                    }
                    Some(Ok(())) => {
                        emit_steered_transcript_updated(state, &handle);
                        Ok(AcpMidTurnSteerOutcome::InjectedIntoActiveTurn)
                    }
                    None => {
                        // `new_rpc_id` stayed open (accepted as the steered turn!). Hand it off
                        // to the active turn runner so it awaits `new_rpc_id` once `orig_rpc_id`
                        // unwinds. Do NOT overwrite `active_turn_rpc` while `orig_rpc_id` is still
                        // pending (so `cancel_turn`'s 10s watchdog for `orig_rpc_id` stays armed;
                        // `run_prompt_with_command_id` promotes `active_turn_rpc` on handoff).
                        handle
                            .steered_prompt_rpcs
                            .lock()
                            .await
                            .push_back((new_rpc_id, new_rx));
                        if !handle.pending_rpcs.lock().await.contains_key(&orig_rpc_id) {
                            *handle.active_turn_rpc.lock().await = Some(new_rpc_id);
                        }
                        emit_steered_transcript_updated(state, &handle);
                        Ok(AcpMidTurnSteerOutcome::InjectedIntoActiveTurn)
                    }
                }
            }
        }
    }

    /// Update the active model on a live ACP session when the underlying protocol supports live
    /// switching (`StandardAcp` `session/set_model`).
    ///
    /// Returns `Ok(true)` if the new model was applied in-place on the running child (so no
    /// restart is needed and running subagents are unaffected), or `Ok(false)` if the caller
    /// should close/recycle the child so the next turn respawns with the updated CLI flags.
    pub async fn set_session_model(
        &self,
        agent_id: &str,
        model: Option<&str>,
    ) -> Result<bool, String> {
        let Some(model_id) = model.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(false);
        };
        let handle = { self.sessions.read().await.get(agent_id).cloned() };
        let Some(handle) = handle else {
            return Ok(false);
        };
        if handle.closed.load(Ordering::Relaxed) {
            return Ok(false);
        }
        if handle.protocol != AcpProtocolKind::StandardAcp {
            return Ok(false);
        }
        let sid = handle.session_id.read().await.clone();
        if sid.is_empty() {
            return Ok(false);
        }
        match handle
            .call_rpc(
                "session/set_model",
                json!({
                    "sessionId": sid,
                    "modelId": model_id,
                }),
                Duration::from_secs(8),
            )
            .await
        {
            Ok(_) => Ok(true),
            Err(e) => {
                tracing::debug!(
                    agent_id = %agent_id,
                    model = %model_id,
                    error = %e,
                    "live ACP session/set_model rejected; falling back to next-turn respawn"
                );
                Ok(false)
            }
        }
    }

    /// Terminate and evict a specific handle whose turn timed out or failed, so a deadlocked or
    /// desynchronized child is never reused by subsequent prompts.
    async fn recycle_failed_handle(
        &self,
        agent_id: &str,
        handle: &Arc<AcpSessionHandle>,
        reason: &str,
    ) {
        {
            let mut sessions = self.sessions.write().await;
            if let Some(cur) = sessions.get(agent_id) {
                if Arc::ptr_eq(cur, handle) {
                    sessions.remove(agent_id);
                }
            }
        }
        handle.closed.store(true, Ordering::Relaxed);
        handle.fail_all_pending(reason).await;
        terminate_acp_handle_process(handle).await;
    }

    /// Tear down any live ACP child for `agent_id` while preserving its retained transcript
    /// (used by explicit crash/session recovery so the chat history stays visible).
    pub async fn recycle_session_preserving_transcript(&self, agent_id: &str) {
        let removed = { self.sessions.write().await.remove(agent_id) };
        let Some(handle) = removed else {
            return;
        };
        self.retain_transcript(&handle).await;
        handle.closed.store(true, Ordering::Relaxed);
        handle
            .fail_all_pending("ACP session recycled for recovery")
            .await;
        terminate_acp_handle_process(&handle).await;
    }

    /// [`Self::recycle_session_preserving_transcript`], but only while nothing is running.
    ///
    /// Holds the per-agent turn lock for the whole check-and-recycle, so a prompt cannot start
    /// between the idle check and the kill. Refuses when a turn holds the lock, a prompt is
    /// waiting for it, a permission request is open, or no child is alive. Returns whether a
    /// child was recycled; the next prompt respawns it and resumes the stored conversation.
    pub async fn recycle_if_idle_preserving_transcript(&self, agent_id: &str) -> bool {
        let agent_lock = self.agent_turn_lock(agent_id);
        let Ok(_turn_guard) = agent_lock.try_lock() else {
            return false;
        };
        let prompt_waiting = self
            .pending_prompts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(agent_id)
            .is_some_and(|v| !v.is_empty());
        if prompt_waiting
            || !self.has_live_handle(agent_id).await
            || self.has_active_turn(agent_id).await
            || self.has_pending_permission(agent_id).await
        {
            return false;
        }
        self.recycle_session_preserving_transcript(agent_id).await;
        true
    }

    /// Close and terminate a live ACP/structured session cleanly (used on shutdown or handoff).
    pub async fn close_session(&self, agent_id: &str) {
        self.forget_retained(agent_id).await;
        let removed = { self.sessions.write().await.remove(agent_id) };
        let Some(handle) = removed else {
            return;
        };
        let sid = handle.session_id.read().await.clone();
        if !sid.is_empty()
            && !handle.closed.load(Ordering::Relaxed)
            && handle.protocol == AcpProtocolKind::StandardAcp
        {
            let _ = handle
                .call_rpc(
                    "session/close",
                    json!({ "sessionId": sid }),
                    Duration::from_secs(2),
                )
                .await;
        }
        handle.closed.store(true, Ordering::Relaxed);
        handle.fail_all_pending("ACP session closed").await;
        terminate_acp_handle_process(&handle).await;
    }

    /// Terminate all live ACP child processes cleanly on daemon shutdown (`SIGTERM` / `SIGINT`)
    /// so restarting `metrodeck-daemon` (under `KillMode=process` or separate `systemd-run --scope`
    /// slices) NEVER leaves an orphaned copy of an ACP session editing files while the new daemon
    /// resumes the same session.
    pub async fn close_all_sessions(&self) -> usize {
        let handles: Vec<Arc<AcpSessionHandle>> = {
            let mut guard = self.sessions.write().await;
            guard.drain().map(|(_, h)| h).collect()
        };
        let count = handles.len();
        if count == 0 {
            return 0;
        }
        let futs = handles.into_iter().map(|handle| async move {
            handle.closed.store(true, Ordering::Relaxed);
            handle
                .fail_all_pending("MetroDeck daemon shutting down")
                .await;
            terminate_acp_handle_process(&handle).await;
        });
        futures_util::future::join_all(futs).await;
        count
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedAcpChildPid {
    agent_id: String,
    pid: u32,
    daemon_pid: u32,
    /// Linux `/proc/<pid>/stat` field 22 (`starttime` ticks since boot), preventing false kills
    /// if the OS later recycles the same PID for an unrelated process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    proc_start_ticks: Option<u64>,
    /// Cross-platform start-time identity token (macOS `ps -o lstart=` / Windows process start time)
    /// so non-Linux platforms also verify PID ownership and fail closed against PID reuse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    proc_start_token: Option<String>,
    started_at: DateTime<Utc>,
}

fn acp_pids_dir(credentials_dir: &Path) -> PathBuf {
    credentials_dir.join("acp-pids")
}

fn acp_pid_safe_id(agent_id: &str) -> String {
    agent_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn acp_pid_file_path(credentials_dir: &Path, agent_id: &str) -> PathBuf {
    acp_pids_dir(credentials_dir).join(format!("{}.json", acp_pid_safe_id(agent_id)))
}

#[cfg(target_os = "linux")]
fn read_linux_proc_start_ticks(pid: u32) -> Option<u64> {
    let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rparen = raw.rfind(')')?;
    let rest = raw.get(rparen + 1..)?.trim();
    let mut fields = rest.split_whitespace();
    // Field 3 (index 0 after comm) is process state; treat zombies/dead as already gone.
    let state = fields.next()?;
    if matches!(state, "Z" | "X" | "x") {
        return None;
    }
    // Field 22 overall = index 18 after state (index 19 after comm).
    fields.nth(18)?.parse::<u64>().ok()
}

#[cfg(not(target_os = "linux"))]
fn read_linux_proc_start_ticks(_pid: u32) -> Option<u64> {
    None
}

#[cfg(all(unix, not(target_os = "linux")))]
fn read_proc_start_token(pid: u32) -> Option<String> {
    if !is_safe_signalable_pid(pid) {
        return None;
    }
    let out = std::process::Command::new("/bin/ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let tok = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if tok.is_empty() { None } else { Some(tok) }
}

#[cfg(windows)]
fn read_proc_start_token(pid: u32) -> Option<String> {
    if !is_safe_signalable_pid(pid) {
        return None;
    }
    use std::os::windows::process::CommandExt;
    let ps = std::env::var("SystemRoot")
        .map(|r| PathBuf::from(r).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"))
        .unwrap_or_else(|_| PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"));
    let out = std::process::Command::new(ps)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!(
                "(Get-Process -Id {pid} -ErrorAction SilentlyContinue).StartTime.ToUniversalTime().ToString('o')"
            ),
        ])
        .stdin(Stdio::null())
        .creation_flags(0x0800_0000)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let tok = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if tok.is_empty() { None } else { Some(tok) }
}

#[cfg(target_os = "linux")]
fn read_proc_start_token(_pid: u32) -> Option<String> {
    None
}

/// Security (TRM-R8-H3): Strictly validate a PID before ever signaling or probing it.
/// Rejects `pid <= 1` (prevents `kill(-1, ...)` / init kills), `pid > i32::MAX` (prevents
/// signed `pid_t` wraparound), our own daemon PID, and our own Unix process group ID.
fn is_safe_signalable_pid(pid: u32) -> bool {
    if pid <= 1 || pid > i32::MAX as u32 || pid == std::process::id() {
        return false;
    }
    #[cfg(unix)]
    {
        let my_pgid = unsafe { libc::getpgrp() };
        if my_pgid > 0 && (pid as libc::pid_t) == my_pgid {
            return false;
        }
    }
    true
}

#[cfg(unix)]
fn send_signal_to_verified_process_or_group(pid: u32, sig: libc::c_int) {
    if !is_safe_signalable_pid(pid) {
        return;
    }
    let pid_t = pid as libc::pid_t;
    let my_pgid = unsafe { libc::getpgrp() };
    let actual_pgid = unsafe { libc::getpgid(pid_t) };
    unsafe {
        // Only signal the process group if `pid` is actually a valid, non-daemon group leader.
        if actual_pgid == pid_t && actual_pgid > 1 && actual_pgid != my_pgid {
            let _ = libc::kill(-actual_pgid, sig);
        }
        let _ = libc::kill(pid_t, sig);
    }
}

fn is_persisted_acp_pid_alive(entry: &PersistedAcpChildPid) -> bool {
    if !is_safe_signalable_pid(entry.pid) {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        // Security (TRM-R8-H3): Fail closed when `proc_start_ticks` is absent; never signal
        // or reap a PID whose start time cannot be verified against the persisted record.
        let Some(expected_ticks) = entry.proc_start_ticks else {
            return false;
        };
        let Some(current_ticks) = read_linux_proc_start_ticks(entry.pid) else {
            return false;
        };
        current_ticks == expected_ticks
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        // Security (TRM-R8-H3): Never treat `EPERM` as alive/owned, and fail closed when
        // `proc_start_token` is absent or does not match the live process start time.
        let rc = unsafe { libc::kill(entry.pid as libc::pid_t, 0) };
        if rc != 0 {
            return false;
        }
        let Some(expected_tok) = entry
            .proc_start_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return false;
        };
        read_proc_start_token(entry.pid).as_deref() == Some(expected_tok)
    }
    #[cfg(windows)]
    {
        let Some(expected_tok) = entry
            .proc_start_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return false;
        };
        read_proc_start_token(entry.pid).as_deref() == Some(expected_tok)
    }
}

fn save_acp_child_pid(credentials_dir: &Path, agent_id: &str, pid: u32) {
    if !is_safe_signalable_pid(pid) {
        return;
    }
    let dir = acp_pids_dir(credentials_dir);
    if let Ok(meta) = std::fs::symlink_metadata(&dir) {
        if meta.file_type().is_symlink() {
            return;
        }
    }
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let entry = PersistedAcpChildPid {
        agent_id: agent_id.to_string(),
        pid,
        daemon_pid: std::process::id(),
        proc_start_ticks: read_linux_proc_start_ticks(pid),
        proc_start_token: read_proc_start_token(pid),
        started_at: Utc::now(),
    };
    if let Ok(body) = serde_json::to_string(&entry) {
        let path = acp_pid_file_path(credentials_dir, agent_id);
        let _ = crate::net_security::write_secret_file_atomic(&path, body.as_bytes());
    }
}

fn clear_acp_child_pid_if_matches(credentials_dir: &Path, agent_id: &str, pid: u32) {
    let path = acp_pid_file_path(credentials_dir, agent_id);
    if let Ok(raw) = std::fs::read_to_string(&path) {
        if let Ok(entry) = serde_json::from_str::<PersistedAcpChildPid>(&raw) {
            if entry.pid == pid && entry.daemon_pid == std::process::id() {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

async fn terminate_persisted_acp_pid(entry: &PersistedAcpChildPid) -> bool {
    if !is_safe_signalable_pid(entry.pid) || !is_persisted_acp_pid_alive(entry) {
        return false;
    }
    #[cfg(unix)]
    {
        send_signal_to_verified_process_or_group(entry.pid, libc::SIGTERM);
        let grace_deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < grace_deadline {
            if !is_persisted_acp_pid_alive(entry) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // Re-verify start-time ownership immediately before SIGKILL.
        if is_persisted_acp_pid_alive(entry) {
            send_signal_to_verified_process_or_group(entry.pid, libc::SIGKILL);
            let kill_deadline = Instant::now() + Duration::from_secs(1);
            while Instant::now() < kill_deadline {
                if !is_persisted_acp_pid_alive(entry) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        true
    }
    #[cfg(windows)]
    {
        if !is_persisted_acp_pid_alive(entry) {
            return false;
        }
        let _ = tokio::process::Command::new("taskkill")
            .args(["/PID", &entry.pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
        true
    }
}

async fn terminate_acp_handle_process(handle: &AcpSessionHandle) {
    // Security (TRM-R8-M1): Coordinate signaling strictly under `handle.child.lock().await`
    // so the stdout reader task cannot concurrently reap `child.wait()` and allow OS PID reuse
    // before `kill(-pgid, ...)` runs.
    let mut child = handle.child.lock().await;
    let already_reaped = matches!(child.try_wait(), Ok(Some(_))) || child.id().is_none();
    if !already_reaped {
        #[cfg(unix)]
        if let Some(pid) = child.id().filter(|p| is_safe_signalable_pid(*p)) {
            send_signal_to_verified_process_or_group(pid, libc::SIGTERM);
            let deadline = Instant::now() + Duration::from_millis(400);
            let mut exited = false;
            while Instant::now() < deadline {
                if let Ok(Some(_)) = child.try_wait() {
                    exited = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
            if !exited && child.id() == Some(pid) {
                send_signal_to_verified_process_or_group(pid, libc::SIGKILL);
            }
        }
        let _ = child.kill().await;
        let _ = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
    }
    drop(child);
    if let Some(pid) = handle.child_pid {
        clear_acp_child_pid_if_matches(&handle.credentials_dir, &handle.agent_id, pid);
    }
}

/// Reap any orphaned ACP child process left behind by a previous `metrodeck-daemon` instance
/// for `agent_id`. Safe against PID reuse via Linux `/proc/<pid>/stat` start-time verification.
pub async fn reap_orphaned_acp_process_for_agent(state: &AppState, agent_id: &str) -> bool {
    let path = acp_pid_file_path(&state.config.credentials_dir, agent_id);
    let Ok(meta) = std::fs::symlink_metadata(&path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        let _ = std::fs::remove_file(&path);
        return false;
    }
    let Ok(raw) = std::fs::read_to_string(&path) else {
        let _ = std::fs::remove_file(&path);
        return false;
    };
    let Ok(entry) = serde_json::from_str::<PersistedAcpChildPid>(&raw) else {
        let _ = std::fs::remove_file(&path);
        return false;
    };
    if entry.daemon_pid == std::process::id() {
        return false;
    }
    let reaped = if is_persisted_acp_pid_alive(&entry) {
        tracing::warn!(
            agent_id = %entry.agent_id,
            pid = entry.pid,
            old_daemon_pid = entry.daemon_pid,
            "reaping orphaned ACP session process from previous daemon before resuming/spawning"
        );
        terminate_persisted_acp_pid(&entry).await
    } else {
        false
    };
    let _ = std::fs::remove_file(&path);
    reaped
}

/// On daemon startup (strictly BEFORE `resume_interrupted_acp_turns`), reap any orphaned ACP
/// child processes left alive by a previous daemon instance (e.g. `SIGKILL`, crash, or
/// `KillMode=process` restart) so a resumed session can NEVER run concurrently with its old copy.
pub async fn reap_orphaned_acp_processes(state: &AppState) -> usize {
    let dir = acp_pids_dir(&state.config.credentials_dir);
    if let Ok(meta) = std::fs::symlink_metadata(&dir) {
        if meta.file_type().is_symlink() {
            return 0;
        }
    }
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return 0;
    };
    let mut paths = Vec::new();
    for ent in entries.flatten() {
        let path = ent.path();
        if path.extension().and_then(|e| e.to_str()) == Some("json") {
            paths.push(path);
        }
    }
    let mut reaped = 0usize;
    for path in paths {
        if let Ok(meta) = std::fs::symlink_metadata(&path) {
            if meta.file_type().is_symlink() || !meta.is_file() {
                let _ = std::fs::remove_file(&path);
                continue;
            }
        }
        let Ok(raw) = std::fs::read_to_string(&path) else {
            let _ = std::fs::remove_file(&path);
            continue;
        };
        let Ok(entry) = serde_json::from_str::<PersistedAcpChildPid>(&raw) else {
            let _ = std::fs::remove_file(&path);
            continue;
        };
        if entry.daemon_pid == std::process::id() {
            continue;
        }
        if is_persisted_acp_pid_alive(&entry) {
            tracing::warn!(
                agent_id = %entry.agent_id,
                pid = entry.pid,
                old_daemon_pid = entry.daemon_pid,
                "reaping orphaned ACP session process from previous daemon on startup"
            );
            if terminate_persisted_acp_pid(&entry).await {
                reaped += 1;
            }
        }
        let _ = std::fs::remove_file(&path);
    }
    reaped
}

/// Tell clients an ACP permission card is gone so it can never linger as an unanswerable prompt.
struct StagedSteeredUserMessage {
    msg_id: String,
    prev_active_assistant_idx: Option<usize>,
    prev_turn_start_idx: Option<usize>,
    popped_placeholder: Option<TranscriptMessage>,
}

async fn stage_steered_user_message(
    handle: &Arc<AcpSessionHandle>,
    parsed: &ParsedPrompt,
    clean_cmd_id: Option<String>,
) -> StagedSteeredUserMessage {
    let msg_id = format!("acp-u-{}", uuid::Uuid::now_v7().simple());
    let mut live = handle.live.lock().await;
    let prev_active_assistant_idx = live.active_assistant_idx;
    let prev_turn_start_idx = live.turn_start_idx;
    // If Turn 1's opening assistant placeholder is still untouched at the tail, pop it so an empty
    // assistant bubble does not sit between Turn 1's prompt and the steered prompt.
    let mut popped_placeholder = None;
    if let Some(last_idx) = live.active_assistant_idx {
        if last_idx + 1 == live.messages.len() {
            if let Some(last_msg) = live.messages.get(last_idx) {
                if last_msg.role == "assistant"
                    && last_msg.text.trim().is_empty()
                    && last_msg.thinking.as_deref().unwrap_or("").trim().is_empty()
                    && last_msg.tool_calls.is_empty()
                {
                    popped_placeholder = live.messages.pop();
                }
            }
        }
    }
    // Close the pre-steer assistant accumulator so post-steer streaming starts a fresh assistant
    // message below the injected user prompt.
    live.active_assistant_idx = None;
    live.tool_call_indices.clear();
    live.active_text_block = None;
    live.active_thinking_block = None;

    live.messages.push(TranscriptMessage {
        id: msg_id.clone(),
        role: "user".into(),
        text: parsed.clean_text.clone(),
        thinking: None,
        tool_calls: Vec::new(),
        model: None,
        created_at: Some(Utc::now().to_rfc3339()),
        queued: false,
        images: parsed.image_paths.clone(),
        command_id: clean_cmd_id,
    });
    live.turn_start_idx = Some(live.messages.len());
    live.status = Some(EntityStatus::Working);
    live.activity = Some(crate::activity::activity_thinking());

    StagedSteeredUserMessage {
        msg_id,
        prev_active_assistant_idx,
        prev_turn_start_idx,
        popped_placeholder,
    }
}

async fn rollback_steered_user_message(
    handle: &Arc<AcpSessionHandle>,
    staged: StagedSteeredUserMessage,
) {
    let mut live = handle.live.lock().await;
    live.messages.retain(|m| m.id != staged.msg_id);
    if live.active_assistant_idx.is_none() {
        if let Some(placeholder) = staged.popped_placeholder {
            let idx = live.messages.len();
            live.messages.push(placeholder);
            live.active_assistant_idx = Some(idx);
        } else if staged
            .prev_active_assistant_idx
            .is_some_and(|idx| idx < live.messages.len())
        {
            live.active_assistant_idx = staged.prev_active_assistant_idx;
        }
        live.turn_start_idx = staged.prev_turn_start_idx;
    }
}

fn emit_steered_transcript_updated(state: &AppState, handle: &Arc<AcpSessionHandle>) {
    let _ = state.store.broadcast_ephemeral_event(
        "agent.transcript_updated",
        Some(handle.agent_id.clone()),
        handle.project_id.clone(),
        json!({
            "agent_id": handle.agent_id,
            "streaming": true,
            "steered": true,
            "transport": "acp",
            "protocol": handle.protocol.as_str(),
            "activity": crate::activity::activity_thinking(),
        }),
    );
}

async fn emit_permission_cleared(state: &AppState, agent_id: &str, reason: &str) {
    let project_id = state
        .store
        .get_agent_session(agent_id)
        .ok()
        .and_then(|s| s.project_id);
    let _ = state.store.append_event(
        "agent.interactive_prompt_cleared",
        Some(agent_id.to_string()),
        project_id,
        json!({
            "agent_id": agent_id,
            "transport": "acp",
            "reason": reason,
        }),
    );
}

/// Answer an in-flight permission request with a denial so the child unwinds, instead of
/// dropping it and leaving the agent blocked on a response that will never arrive.
async fn deny_pending_permission(
    handle: &Arc<AcpSessionHandle>,
    pending: PendingAcpPermission,
    reason: &str,
) {
    match pending.payload {
        PendingPermissionPayload::StandardAcp { rpc_id, .. } => {
            let _ = handle
                .send_response(rpc_id, json!({ "outcome": { "outcome": "cancelled" } }))
                .await;
        }
        PendingPermissionPayload::ClaudeControl { request_id, .. } => {
            let _ = handle
                .write_json_line(&json!({
                    "type": "control_response",
                    "response": {
                        "subtype": "success",
                        "request_id": request_id,
                        "response": { "behavior": "deny", "message": reason },
                    }
                }))
                .await;
        }
        PendingPermissionPayload::CodexApproval {
            rpc_id,
            method,
            requested_permissions,
        } => {
            let res = build_codex_approval_result(
                &method,
                ApprovalIntent::Deny,
                requested_permissions.as_ref(),
            );
            let _ = handle.send_response(rpc_id, res).await;
        }
    }
}

async fn init_standard_acp_session(
    state: &AppState,
    spec: &AgentSessionSpec,
    handle: &Arc<AcpSessionHandle>,
    effective_cwd: &str,
    existing_cid: Option<String>,
) -> Result<bool, String> {
    let init = handle
        .call_rpc(
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {},
                "clientInfo": {
                    "name": "metrodeck",
                    "version": env!("CARGO_PKG_VERSION"),
                },
            }),
            Duration::from_secs(20),
        )
        .await
        .map_err(|e| format!("ACP initialize failed: {e}"))?;

    let mcp_servers = crate::tmux::build_acp_mcp_servers_param(state, spec);

    // Only skip `session/load` when the agent explicitly declares it cannot serve one; agents
    // that omit the capability keep the previous try-then-fall-back behaviour.
    let load_session_unsupported = init
        .get("agentCapabilities")
        .and_then(|c| c.get("loadSession"))
        .and_then(|v| v.as_bool())
        == Some(false);

    let existing_cid = existing_cid.filter(|_| !load_session_unsupported);
    let (acp_session_id, created_fresh) = if let Some(cid) = existing_cid {
        // Suppress replayed historical `session/update` notifications while `session/load` is in
        // flight so old messages are not stamped with `Utc::now()` at the bottom of the transcript.
        let load_res = {
            let _loading_guard = LoadingSessionGuard::enter(&handle.loading_session);
            handle
                .call_rpc(
                    "session/load",
                    json!({
                        "sessionId": cid,
                        "cwd": effective_cwd,
                        "mcpServers": mcp_servers,
                    }),
                    Duration::from_secs(25),
                )
                .await
        };
        match load_res {
            Ok(_) => (cid, false),
            Err(load_err) => {
                tracing::warn!(
                    agent_id = %spec.entity_id,
                    conversation_id = %cid,
                    error = %load_err,
                    "ACP session/load failed; creating a fresh ACP session"
                );
                let created = handle
                    .call_rpc(
                        "session/new",
                        json!({
                            "cwd": effective_cwd,
                            "mcpServers": mcp_servers,
                        }),
                        Duration::from_secs(25),
                    )
                    .await?;
                let new_sid = created
                    .get("sessionId")
                    .and_then(|v| v.as_str())
                    .map(String::from)
                    .ok_or_else(|| "ACP session/new returned no sessionId".to_string())?;
                (new_sid, true)
            }
        }
    } else {
        let created = handle
            .call_rpc(
                "session/new",
                json!({
                    "cwd": effective_cwd,
                    "mcpServers": mcp_servers,
                }),
                Duration::from_secs(25),
            )
            .await?;
        let new_sid = created
            .get("sessionId")
            .and_then(|v| v.as_str())
            .map(String::from)
            .ok_or_else(|| "ACP session/new returned no sessionId".to_string())?;
        (new_sid, true)
    };

    persist_session_conversation_id(state, spec, handle, &acp_session_id).await;

    if let Some(model) = spec.model.as_deref().filter(|s| !s.trim().is_empty()) {
        let _ = handle
            .call_rpc(
                "session/set_model",
                json!({
                    "sessionId": acp_session_id,
                    "modelId": model.trim(),
                }),
                Duration::from_secs(8),
            )
            .await;
    }
    if !handle.yolo {
        if let Some(mode) = spec
            .permission_mode
            .as_deref()
            .filter(|m| matches!(*m, "auto" | "plan"))
        {
            let _ = handle
                .call_rpc(
                    "session/set_mode",
                    json!({
                        "sessionId": acp_session_id,
                        "modeId": mode,
                    }),
                    Duration::from_secs(8),
                )
                .await;
        }
    }
    Ok(created_fresh)
}

async fn init_codex_app_server_session(
    state: &AppState,
    spec: &AgentSessionSpec,
    handle: &Arc<AcpSessionHandle>,
    effective_cwd: &str,
    existing_cid: Option<String>,
) -> Result<(), String> {
    handle
        .call_rpc(
            "initialize",
            json!({
                "clientInfo": {
                    "name": "metrodeck",
                    "version": env!("CARGO_PKG_VERSION"),
                },
            }),
            Duration::from_secs(20),
        )
        .await
        .map_err(|e| format!("Codex app-server initialize failed: {e}"))?;

    let _ = handle.send_notification("initialized", json!({})).await;

    let approval_policy = if handle.yolo { "never" } else { "on-request" };
    let sandbox = if handle.yolo {
        "danger-full-access"
    } else {
        "workspace-write"
    };

    let mut base_params = json!({
        "cwd": effective_cwd,
        "approvalPolicy": approval_policy,
        "sandbox": sandbox,
    });
    if let Some(model) = spec.model.as_deref().filter(|s| !s.trim().is_empty()) {
        base_params["model"] = Value::String(model.trim().to_string());
    }

    let thread_id = if let Some(cid) = existing_cid {
        let mut resume_params = base_params.clone();
        resume_params["threadId"] = Value::String(cid.clone());
        match handle
            .call_rpc("thread/resume", resume_params, Duration::from_secs(25))
            .await
        {
            Ok(res) => extract_codex_thread_id(&res).unwrap_or(cid),
            Err(resume_err) => {
                tracing::warn!(
                    agent_id = %spec.entity_id,
                    conversation_id = %cid,
                    error = %resume_err,
                    "Codex thread/resume failed; starting fresh thread"
                );
                let started = handle
                    .call_rpc("thread/start", base_params, Duration::from_secs(25))
                    .await?;
                extract_codex_thread_id(&started)
                    .ok_or_else(|| "Codex thread/start returned no thread id".to_string())?
            }
        }
    } else {
        let started = handle
            .call_rpc("thread/start", base_params, Duration::from_secs(25))
            .await?;
        extract_codex_thread_id(&started)
            .ok_or_else(|| "Codex thread/start returned no thread id".to_string())?
    };

    persist_session_conversation_id(state, spec, handle, &thread_id).await;
    Ok(())
}

fn extract_codex_thread_id(val: &Value) -> Option<String> {
    val.get("thread")
        .and_then(|t| t.get("id"))
        .or_else(|| val.get("threadId"))
        .or_else(|| val.get("id"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

async fn persist_session_conversation_id(
    state: &AppState,
    spec: &AgentSessionSpec,
    handle: &Arc<AcpSessionHandle>,
    cid: &str,
) {
    *handle.session_id.write().await = cid.to_string();
    {
        handle.live.lock().await.acp_session_id = Some(cid.to_string());
    }
    if spec.conversation_id.as_deref() != Some(cid) {
        if let Ok(mut fresh) = state.store.get_agent_session(&spec.entity_id) {
            fresh.conversation_id = Some(cid.to_string());
            fresh.updated_at = Utc::now();
            let _ = state.store.upsert_agent_session(fresh);
        }
    }
}

async fn acp_stdout_reader_loop(
    state: AppState,
    handle: Arc<AcpSessionHandle>,
    stdout: tokio::process::ChildStdout,
) {
    let mut lines = BufReader::new(stdout).lines();
    let mut last_sse_emit = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .unwrap_or_else(Instant::now);

    // A malformed byte in one frame must never be mistaken for end-of-stream and silently kill a
    // live session, so read errors are skipped until they prove to be persistent.
    let mut consecutive_read_errors = 0u32;
    let mut last_emitted_activity: Option<AgentActivityInfo> = None;
    loop {
        let raw_line = match lines.next_line().await {
            Ok(Some(line)) => {
                consecutive_read_errors = 0;
                line
            }
            Ok(None) => break,
            Err(e) => {
                consecutive_read_errors += 1;
                if consecutive_read_errors >= 8 {
                    tracing::warn!(
                        agent_id = %handle.agent_id,
                        error = %e,
                        "ACP stdout read failed repeatedly; closing session"
                    );
                    break;
                }
                continue;
            }
        };
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        *handle.last_frame_at.lock().await = Instant::now();

        match handle.protocol {
            AcpProtocolKind::StandardAcp => {
                let changed = handle_standard_acp_frame(&state, &handle, &msg).await;
                maybe_emit_stream_sse(
                    &state,
                    &handle,
                    changed,
                    &mut last_sse_emit,
                    &mut last_emitted_activity,
                )
                .await;
            }
            AcpProtocolKind::ClaudeStreamJson => {
                let changed = handle_claude_stream_frame(&state, &handle, &msg).await;
                maybe_emit_stream_sse(
                    &state,
                    &handle,
                    changed,
                    &mut last_sse_emit,
                    &mut last_emitted_activity,
                )
                .await;
            }
            AcpProtocolKind::CodexAppServer => {
                let changed = handle_codex_app_server_frame(&state, &handle, &msg).await;
                maybe_emit_stream_sse(
                    &state,
                    &handle,
                    changed,
                    &mut last_sse_emit,
                    &mut last_emitted_activity,
                )
                .await;
            }
        }
    }

    handle.closed.store(true, Ordering::Relaxed);
    // Give stderr drain task a brief moment to capture any final CLI error line before failing waiters.
    tokio::time::sleep(Duration::from_millis(40)).await;
    let stderr_snippet = handle.stderr_tail.lock().await.trim().to_string();
    // Reap the child so the failure also names *how* it died (bad flag, auth error, panic)
    // instead of collapsing every case into a bare "stream closed".
    let exit_detail = {
        let mut child = handle.child.lock().await;
        match tokio::time::timeout(Duration::from_secs(2), child.wait()).await {
            Ok(Ok(status)) => match status.code() {
                Some(code) => format!(" (exit code {code})"),
                None => " (killed by signal)".to_string(),
            },
            _ => String::new(),
        }
    };
    if let Some(pid) = handle.child_pid {
        clear_acp_child_pid_if_matches(&handle.credentials_dir, &handle.agent_id, pid);
    }
    let close_reason = if stderr_snippet.is_empty() {
        format!("ACP stdio stream closed{exit_detail}")
    } else {
        format!("ACP stdio stream closed{exit_detail}: {stderr_snippet}")
    };
    handle.fail_all_pending(&close_reason).await;
    state.acp.retain_transcript(&handle).await;
    let mut sessions = state.acp.sessions.write().await;
    if let Some(cur) = sessions.get(&handle.agent_id) {
        if Arc::ptr_eq(cur, &handle) {
            sessions.remove(&handle.agent_id);
        }
    }
}

async fn acp_stderr_reader_loop(
    handle: Arc<AcpSessionHandle>,
    stderr: tokio::process::ChildStderr,
) {
    let mut lines = BufReader::new(stderr).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        tracing::warn!(
            agent_id = %handle.agent_id,
            protocol = handle.protocol.as_str(),
            stderr = %trimmed,
            "ACP process stderr"
        );
        let mut buf = handle.stderr_tail.lock().await;
        if !buf.is_empty() {
            buf.push('\n');
        }
        buf.push_str(trimmed);
        if buf.len() > 1500 {
            let cut = buf.len() - 1500;
            let mut idx = cut;
            while idx < buf.len() && !buf.is_char_boundary(idx) {
                idx += 1;
            }
            buf.drain(..idx);
        }
    }
}

async fn maybe_emit_stream_sse(
    state: &AppState,
    handle: &Arc<AcpSessionHandle>,
    changed: bool,
    last_sse_emit: &mut Instant,
    last_emitted_activity: &mut Option<AgentActivityInfo>,
) {
    if !changed {
        return;
    }
    let current_activity = handle.live.lock().await.activity.clone();
    let activity_changed = current_activity != *last_emitted_activity;
    if activity_changed || last_sse_emit.elapsed() >= Duration::from_millis(180) {
        *last_sse_emit = Instant::now();
        *last_emitted_activity = current_activity.clone();
        *handle.last_stream_emit.lock().await = Instant::now();
        let _ = state.store.broadcast_ephemeral_event(
            "agent.transcript_updated",
            Some(handle.agent_id.clone()),
            handle.project_id.clone(),
            json!({
                "agent_id": handle.agent_id,
                "streaming": true,
                "transport": "acp",
                "protocol": handle.protocol.as_str(),
                "activity": current_activity,
            }),
        );
    }
}

/// How long a working ACP session may emit nothing before the keepalive re-announces it.
const STREAM_KEEPALIVE_SILENCE: Duration = Duration::from_secs(5);
/// How often the keepalive checks for silence.
const STREAM_KEEPALIVE_TICK: Duration = Duration::from_secs(2);

/// Re-announce a working session that has gone quiet.
///
/// Every chat-side liveness signal is derived from `agent.transcript_updated`, and those are only
/// emitted when a frame actually changes the transcript. Claude's extended thinking changes
/// nothing observable: the `thinking_delta` frames carry empty strings (only signatures), so they
/// are dropped as no-ops — and a long reasoning stretch emits *nothing at all*. Measured on a
/// live session: a prompt at 01:31:18, one `Thinking` event, then 122 seconds of total silence
/// before the reply resumed.
///
/// To the operator that reads as a reply that stopped mid-thought with nothing working on it —
/// whatever lead-in last streamed ("we need to determine:") sits there while every staleness
/// heuristic in the UI, which has only these events to go on, decides the turn is over.
///
/// The turn is fine; only the reporting is missing. So emit a heartbeat carrying the current
/// activity while the session is `Working` and genuinely silent. Nothing is fabricated: the
/// status and activity are whatever the stream last established.
async fn acp_turn_keepalive_loop(state: AppState, handle: Arc<AcpSessionHandle>) {
    loop {
        tokio::time::sleep(STREAM_KEEPALIVE_TICK).await;
        if handle.closed.load(Ordering::Relaxed) {
            return;
        }
        let activity = {
            let live = handle.live.lock().await;
            if live.status != Some(EntityStatus::Working) {
                continue;
            }
            live.activity.clone()
        };
        {
            let mut last = handle.last_stream_emit.lock().await;
            if last.elapsed() < STREAM_KEEPALIVE_SILENCE {
                continue;
            }
            *last = Instant::now();
        }
        let _ = state.store.broadcast_ephemeral_event(
            "agent.transcript_updated",
            Some(handle.agent_id.clone()),
            handle.project_id.clone(),
            json!({
                "agent_id": handle.agent_id,
                "streaming": true,
                "transport": "acp",
                "protocol": handle.protocol.as_str(),
                "activity": activity,
                "keepalive": true,
            }),
        );
    }
}

/// How often to re-check whether the child has gone silent while a turn is outstanding.
const TURN_SILENCE_TICK: Duration = Duration::from_secs(5);

/// Wait for a turn to finish, giving up only once the child has stopped talking.
///
/// The turn timeout used to be a deadline on the whole turn, which guillotined healthy work.
/// Measured on a live session: 472 frames over 30 minutes, still emitting `Writing response` in
/// the very second it was killed, and the operator got "the reply above is incomplete" halfway
/// through a sentence. The longest silence anywhere in that turn was 26 seconds — nothing was
/// stuck; the turn was simply long.
///
/// A stalled child is the thing worth killing, so measure that instead: the deadline resets on
/// every frame the reader loop parses, and a turn that keeps producing output runs as long as it
/// needs to.
async fn await_turn_until_child_goes_silent<T>(
    handle: &AcpSessionHandle,
    rx: oneshot::Receiver<T>,
    silence_timeout: Duration,
) -> Result<Result<T, oneshot::error::RecvError>, ()> {
    // Never tick slower than the window itself, or a short timeout could not be observed.
    let tick = TURN_SILENCE_TICK.min(silence_timeout.max(Duration::from_millis(50)));
    // Anchor silence measurement at the start of *this* turn so a session that sat idle longer
    // than `silence_timeout` between turns never trips immediately on the first tick before the
    // child emits its opening frame.
    let mut last_activity = Instant::now();
    tokio::pin!(rx);
    loop {
        tokio::select! {
            res = &mut rx => return Ok(res),
            _ = tokio::time::sleep(tick) => {
                if handle.closed.load(Ordering::Relaxed) {
                    return Err(());
                }
                // A turn parked on a human permission prompt is waiting on the operator, not stalled.
                if handle.live.lock().await.pending_permission.is_some() {
                    last_activity = Instant::now();
                    continue;
                }
                let frame_at = *handle.last_frame_at.lock().await;
                if frame_at > last_activity {
                    last_activity = frame_at;
                }
                if last_activity.elapsed() >= silence_timeout {
                    return Err(());
                }
            }
        }
    }
}

async fn resolve_jsonrpc_response(handle: &Arc<AcpSessionHandle>, msg: &Value) -> bool {
    let has_id = msg.get("id").is_some();
    let method = msg.get("method").and_then(|v| v.as_str());
    if !(has_id && method.is_none()) {
        return false;
    }
    if let Some(id_num) = msg.get("id").and_then(|v| v.as_u64()) {
        let tx = handle.pending_rpcs.lock().await.remove(&id_num);
        if let Some(tx) = tx {
            if let Some(err_obj) = msg.get("error") {
                let code = err_obj.get("code").and_then(|v| v.as_i64());
                let raw_msg = err_obj
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown JSON-RPC error");
                let emsg = if code == Some(-32800) && !raw_msg.contains("-32800") {
                    format!("{raw_msg} (-32800)")
                } else {
                    raw_msg.to_string()
                };
                let _ = tx.send(Err(emsg));
            } else {
                let _ = tx.send(Ok(msg.get("result").cloned().unwrap_or(Value::Null)));
            }
        }
        handle.rpc_resolved_notify.notify_waiters();
    }
    true
}

async fn handle_standard_acp_frame(
    state: &AppState,
    handle: &Arc<AcpSessionHandle>,
    msg: &Value,
) -> bool {
    if resolve_jsonrpc_response(handle, msg).await {
        return false;
    }
    let has_id = msg.get("id").is_some();
    let method = msg.get("method").and_then(|v| v.as_str());

    if has_id && method == Some("session/request_permission") {
        let rpc_id = msg.get("id").cloned().unwrap_or(Value::Null);
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        handle_incoming_acp_permission(state, handle, rpc_id, &params).await;
        return false;
    }

    if method == Some("session/update") {
        if handle.loading_session.load(Ordering::SeqCst) {
            return false;
        }
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        return apply_standard_acp_update(handle, &params).await;
    }

    // Any other agent-initiated request (`fs/read_text_file`, `terminal/create`, ...) must still
    // get a reply — MetroDeck advertises no such client capabilities, and an unanswered request
    // blocks the agent until the turn times out.
    if let (true, Some(unsupported)) = (has_id, method) {
        let rpc_id = msg.get("id").cloned().unwrap_or(Value::Null);
        tracing::debug!(
            agent_id = %handle.agent_id,
            method = unsupported,
            "declining unsupported ACP client method"
        );
        handle
            .send_error_response(
                rpc_id,
                -32601,
                &format!("MetroDeck does not implement client method `{unsupported}`"),
            )
            .await;
    }
    false
}

/// Consume one outstanding "stale" turn-completion credit, if any. Returns `true` when the
/// caller should drop the frame because it belongs to a turn that a cancel already resolved.
async fn discard_stale_turn_completion(handle: &Arc<AcpSessionHandle>) -> bool {
    let mut credits = handle.stale_turn_results.lock().await;
    let now = Instant::now();
    credits.retain(|deadline| *deadline > now);
    if credits.is_empty() {
        return false;
    }
    credits.remove(0);
    true
}

async fn handle_claude_stream_frame(
    state: &AppState,
    handle: &Arc<AcpSessionHandle>,
    msg: &Value,
) -> bool {
    let frame_type = msg.get("type").and_then(|v| v.as_str()).unwrap_or("");
    if matches!(frame_type, "system" | "stream_event" | "assistant" | "user") {
        handle.claude_frame_seq.fetch_add(1, Ordering::SeqCst);
        handle.claude_activity_notify.notify_waiters();
    }
    match frame_type {
        "system" => {
            if let Some(sid) = msg
                .get("session_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if let Ok(spec) = state.store.get_agent_session(&handle.agent_id) {
                    persist_session_conversation_id(state, &spec, handle, sid).await;
                }
            }
            false
        }
        "stream_event" => {
            let Some(ev) = msg.get("event") else {
                return false;
            };
            let ev_type = ev.get("type").and_then(|v| v.as_str()).unwrap_or("");
            // One turn spans several assistant messages (text, tool call, text again). Count
            // them so blocks from different messages are not concatenated without a break.
            if ev_type == "message_start" {
                let mut live = handle.live.lock().await;
                live.stream_message_seq += 1;
                // Close the message being accumulated so the next delta starts a new one.
                //
                // One turn is several assistant messages: a line of narration, the tool calls it
                // introduces, then the next line, and finally the answer. Accumulating all of
                // that into ONE message buries the answer in working text and denies the UI the
                // structure it needs — it groups a message with its tool calls into a turn with
                // a collapsible work log, which is why tmux sessions read cleanly. The on-disk
                // JSONL has one record per assistant message; live now matches it.
                //
                // An untouched slot is reused rather than left behind as a blank message.
                let started = live
                    .active_assistant_idx
                    .and_then(|idx| live.messages.get(idx))
                    .map(|m| {
                        !m.text.trim().is_empty()
                            || m.thinking.is_some()
                            || !m.tool_calls.is_empty()
                    })
                    .unwrap_or(false);
                if started {
                    live.active_assistant_idx = None;
                    live.tool_call_indices.clear();
                    live.active_text_block = None;
                    live.active_thinking_block = None;
                }
                return false;
            }
            if ev_type == "content_block_delta" {
                let block = {
                    let live = handle.live.lock().await;
                    (
                        live.stream_message_seq,
                        ev.get("index").and_then(|v| v.as_i64()).unwrap_or(0),
                    )
                };
                if let Some(delta) = ev.get("delta") {
                    match delta.get("type").and_then(|v| v.as_str()) {
                        Some("text_delta") => {
                            if let Some(text) = delta.get("text").and_then(|v| v.as_str()) {
                                if !text.is_empty() {
                                    append_assistant_text_in_block(handle, text, Some(block)).await;
                                    return true;
                                }
                            }
                        }
                        Some("thinking_delta") => {
                            if let Some(th) = delta.get("thinking").and_then(|v| v.as_str()) {
                                if !th.is_empty() {
                                    append_assistant_thinking_in_block(handle, th, Some(block))
                                        .await;
                                    return true;
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            false
        }
        "assistant" => {
            let Some(blocks) = msg
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(|c| c.as_array())
            else {
                return false;
            };
            let mut changed = false;
            for block in blocks {
                match block.get("type").and_then(|v| v.as_str()) {
                    Some("tool_use") => {
                        let tc_id = block
                            .get("id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let name = block
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("tool")
                            .to_string();
                        let input = block.get("input").cloned();
                        let summary = input
                            .as_ref()
                            .and_then(format_tool_input_preview)
                            .unwrap_or_else(|| name.clone());
                        upsert_assistant_tool_call(handle, &tc_id, name, summary, input, false)
                            .await;
                        changed = true;
                    }
                    Some("text") => {
                        // Without `--include-partial-messages` this is the only copy of the
                        // text; with it, the deltas already carry it. Deduplicate whitespace-safely
                        // across the current turn's assistant messages so a delayed/repeated
                        // `assistant` frame never re-appends streamed text.
                        if let Some(text) = block.get("text").and_then(|v| v.as_str()) {
                            let trimmed = text.trim();
                            if !trimmed.is_empty() {
                                let mut live = handle.live.lock().await;
                                let turn_start = live
                                    .turn_start_idx
                                    .unwrap_or_else(|| live.messages.len().saturating_sub(1))
                                    .min(live.messages.len());
                                let already = live.messages[turn_start..]
                                    .iter()
                                    .any(|m| m.role == "assistant" && m.text.contains(trimmed));
                                if !already {
                                    let idx = ensure_assistant_idx_locked(&mut live);
                                    if !ends_with_break(&live.messages[idx].text) {
                                        live.messages[idx].text.push_str(BLOCK_SEPARATOR);
                                    }
                                    live.messages[idx].text.push_str(text);
                                    live.activity = Some(crate::activity::activity_responding());
                                    changed = true;
                                }
                            }
                        }
                    }
                    Some("thinking") => {
                        if let Some(th) = block.get("thinking").and_then(|v| v.as_str()) {
                            let trimmed = th.trim();
                            if !trimmed.is_empty() {
                                let mut live = handle.live.lock().await;
                                let turn_start = live
                                    .turn_start_idx
                                    .unwrap_or_else(|| live.messages.len().saturating_sub(1))
                                    .min(live.messages.len());
                                let already = live.messages[turn_start..].iter().any(|m| {
                                    m.role == "assistant"
                                        && m.thinking
                                            .as_deref()
                                            .is_some_and(|existing| existing.contains(trimmed))
                                });
                                if !already {
                                    let idx = ensure_assistant_idx_locked(&mut live);
                                    let entry =
                                        live.messages[idx].thinking.get_or_insert_with(String::new);
                                    if !ends_with_break(entry) {
                                        entry.push_str(BLOCK_SEPARATOR);
                                    }
                                    entry.push_str(th);
                                    live.activity = Some(crate::activity::activity_thinking());
                                    changed = true;
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            changed
        }
        "user" => {
            // Tool results arrive as `user` messages in Claude stream-json: transition back from
            // the finished tool activity to `Thinking` while Claude digests the output.
            let has_tool_result = msg
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(|c| c.as_array())
                .map(|blocks| {
                    blocks
                        .iter()
                        .any(|b| b.get("type").and_then(|t| t.as_str()) == Some("tool_result"))
                })
                .unwrap_or(false);
            if has_tool_result {
                handle.live.lock().await.activity = Some(crate::activity::activity_thinking());
                return true;
            }
            false
        }
        "control_request" => {
            let request_id = msg
                .get("request_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let req = msg.get("request").cloned().unwrap_or(Value::Null);
            let subtype = req
                .get("subtype")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if subtype != "can_use_tool" && !request_id.is_empty() {
                // Claude blocks on every `control_request` until it is answered, so decline the
                // subtypes this client does not implement instead of dropping them.
                tracing::debug!(
                    agent_id = %handle.agent_id,
                    subtype = %subtype,
                    "declining unsupported Claude control_request"
                );
                let _ = handle
                    .write_json_line(&json!({
                        "type": "control_response",
                        "response": {
                            "subtype": "error",
                            "request_id": request_id,
                            "error": format!(
                                "MetroDeck does not implement control_request subtype `{subtype}`"
                            ),
                        }
                    }))
                    .await;
                return false;
            }
            if subtype == "can_use_tool" && !request_id.is_empty() {
                let tool_name = req
                    .get("tool_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("tool")
                    .to_string();
                let tool_input = req.get("input").cloned().unwrap_or_else(|| json!({}));

                if handle.yolo {
                    let _ = handle
                        .write_json_line(&json!({
                            "type": "control_response",
                            "response": {
                                "subtype": "success",
                                "request_id": request_id,
                                "response": {
                                    "behavior": "allow",
                                    "updatedInput": tool_input,
                                }
                            }
                        }))
                        .await;
                    return false;
                }

                let preview = format_tool_input_preview(&tool_input);
                let prompt_text = match preview {
                    Some(p) => format!("{tool_name}\n{p}"),
                    None => format!("Allow {tool_name}?"),
                };
                let info = InteractivePromptInfo {
                    kind: "permission".into(),
                    prompt_text,
                    options: vec!["Allow once".into(), "Always allow".into(), "Deny".into()],
                    tool_name: Some(tool_name),
                };
                publish_pending_permission(
                    state,
                    handle,
                    PendingAcpPermission {
                        payload: PendingPermissionPayload::ClaudeControl {
                            request_id,
                            tool_input,
                        },
                        info,
                    },
                )
                .await;
            }
            false
        }
        "result" => {
            // Trailing `result` for a turn already resolved locally by a cancel: it must not
            // complete whatever turn is running now.
            if discard_stale_turn_completion(handle).await {
                return false;
            }
            let subtype = msg
                .get("subtype")
                .and_then(|v| v.as_str())
                .unwrap_or("end_turn")
                .to_string();
            let is_error = msg
                .get("is_error")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let result_text = msg
                .get("result")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let outcome = if is_error {
                Err(if result_text.is_empty() {
                    format!("Claude returned error ({subtype})")
                } else {
                    result_text
                })
            } else {
                Ok((result_text, subtype))
            };
            handle.claude_last_result_frame_seq.store(
                handle.claude_frame_seq.load(Ordering::SeqCst),
                Ordering::SeqCst,
            );
            let waiter = handle.turn_waiter.lock().await.take();
            if let Some(tx) = waiter {
                let _ = tx.send(outcome);
            } else if handle.claude_mid_turn_steers.load(Ordering::SeqCst) > 0 {
                handle.buffered_claude_results.lock().await.push_back(outcome);
                handle.claude_activity_notify.notify_waiters();
            }
            false
        }
        _ => false,
    }
}

async fn handle_codex_app_server_frame(
    state: &AppState,
    handle: &Arc<AcpSessionHandle>,
    msg: &Value,
) -> bool {
    if resolve_jsonrpc_response(handle, msg).await {
        return false;
    }

    let has_id = msg.get("id").is_some();
    let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or(Value::Null);

    // Server-to-client approval requests
    if has_id
        && matches!(
            method,
            "item/commandExecution/requestApproval"
                | "item/fileChange/requestApproval"
                | "item/permissions/requestApproval"
                | "execCommandApproval"
        )
    {
        let rpc_id = msg.get("id").cloned().unwrap_or(Value::Null);
        let requested_permissions = params.get("permissions").cloned();

        if handle.yolo {
            let res = build_codex_approval_result(
                method,
                ApprovalIntent::AllowOnce,
                requested_permissions.as_ref(),
            );
            let _ = handle.send_response(rpc_id, res).await;
            return false;
        }

        let (tool_name, prompt_text) = match method {
            "item/commandExecution/requestApproval" | "execCommandApproval" => {
                let cmd_str = params
                    .get("command")
                    .and_then(|v| {
                        v.as_str().map(String::from).or_else(|| {
                            v.as_array().map(|arr| {
                                arr.iter()
                                    .filter_map(|x| x.as_str())
                                    .collect::<Vec<_>>()
                                    .join(" ")
                            })
                        })
                    })
                    .unwrap_or_else(|| "Run command".into());
                let reason = params.get("reason").and_then(|v| v.as_str());
                let text = match reason {
                    Some(r) if !r.trim().is_empty() => format!("{cmd_str}\n{r}"),
                    _ => cmd_str,
                };
                ("Command".to_string(), text)
            }
            "item/fileChange/requestApproval" => {
                let reason = params
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Approve file edits");
                let root = params.get("grantRoot").and_then(|v| v.as_str());
                let text = match root {
                    Some(r) if !r.trim().is_empty() => format!("{reason}\n{r}"),
                    _ => reason.to_string(),
                };
                ("File Change".to_string(), text)
            }
            _ => {
                let reason = params
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Approve Codex tool permissions");
                ("Permissions".to_string(), reason.to_string())
            }
        };

        let info = InteractivePromptInfo {
            kind: "permission".into(),
            prompt_text,
            options: vec!["Allow once".into(), "Allow for session".into(), "Deny".into()],
            tool_name: Some(tool_name),
        };
        publish_pending_permission(
            state,
            handle,
            PendingAcpPermission {
                payload: PendingPermissionPayload::CodexApproval {
                    rpc_id,
                    method: method.to_string(),
                    requested_permissions,
                },
                info,
            },
        )
        .await;
        return false;
    }

    match method {
        "item/agentMessage/delta" => {
            if let Some(delta) = params.get("delta").and_then(|v| v.as_str()) {
                if !delta.is_empty() {
                    // Codex streams one item per assistant message; key on the item so two
                    // messages in the same turn keep a paragraph break between them.
                    let block = {
                        let live = handle.live.lock().await;
                        (live.stream_message_seq, 0)
                    };
                    append_assistant_text_in_block(handle, delta, Some(block)).await;
                    return true;
                }
            }
            false
        }
        "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
            if let Some(delta) = params.get("delta").and_then(|v| v.as_str()) {
                if !delta.is_empty() {
                    append_assistant_thinking(handle, delta).await;
                    return true;
                }
            }
            false
        }
        "item/started" | "item/completed" => {
            let Some(item) = params.get("item") else {
                return false;
            };
            let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let item_id = item
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if item_type == "agentMessage" && method == "item/started" {
                handle.live.lock().await.stream_message_seq += 1;
            }
            let item_completed = method == "item/completed";
            match item_type {
                "commandExecution" => {
                    let cmd = item
                        .get("command")
                        .and_then(|v| v.as_str())
                        .unwrap_or("command")
                        .to_string();
                    let status = item.get("status").and_then(|v| v.as_str()).unwrap_or("");
                    let summary = if !status.is_empty() && item_completed {
                        format!("{} ({status})", truncate_chars(&cmd, 200))
                    } else {
                        truncate_chars(&cmd, 200)
                    };
                    upsert_assistant_tool_call(
                        handle,
                        &item_id,
                        "Bash".into(),
                        summary,
                        Some(json!({ "command": cmd })),
                        item_completed,
                    )
                    .await;
                    true
                }
                "fileChange" => {
                    let count = item
                        .get("changes")
                        .and_then(|v| v.as_array())
                        .map(|a| a.len())
                        .unwrap_or(0);
                    let first_path = item
                        .get("changes")
                        .and_then(|v| v.as_array())
                        .and_then(|arr| arr.first())
                        .and_then(|c| c.get("path").or_else(|| c.get("file_path")))
                        .and_then(|v| v.as_str())
                        .map(String::from);
                    let summary = if let Some(ref fp) = first_path {
                        if count > 1 {
                            format!("{fp} (+{} more)", count - 1)
                        } else {
                            fp.clone()
                        }
                    } else if count > 0 {
                        format!("Edited {count} file(s)")
                    } else {
                        "File changes".into()
                    };
                    let args = first_path
                        .map(|p| json!({ "path": p }))
                        .or_else(|| item.get("changes").cloned());
                    upsert_assistant_tool_call(
                        handle,
                        &item_id,
                        "Edit".into(),
                        summary,
                        args,
                        item_completed,
                    )
                    .await;
                    true
                }
                "mcpToolCall" => {
                    let tool = item
                        .get("tool")
                        .and_then(|v| v.as_str())
                        .unwrap_or("mcp")
                        .to_string();
                    let args = item.get("arguments").cloned();
                    let summary = args
                        .as_ref()
                        .and_then(format_tool_input_preview)
                        .unwrap_or_else(|| tool.clone());
                    upsert_assistant_tool_call(
                        handle,
                        &item_id,
                        tool,
                        summary,
                        args,
                        item_completed,
                    )
                    .await;
                    true
                }
                "agentMessage" if method == "item/completed" => {
                    if let Some(text) = item.get("text").and_then(|v| v.as_str()) {
                        let trimmed = text.trim();
                        if !trimmed.is_empty() {
                            let mut live = handle.live.lock().await;
                            let turn_start = live
                                .turn_start_idx
                                .unwrap_or_else(|| live.messages.len().saturating_sub(1))
                                .min(live.messages.len());
                            let already = live.messages[turn_start..]
                                .iter()
                                .any(|m| m.role == "assistant" && m.text.contains(trimmed));
                            if !already {
                                let idx = ensure_assistant_idx_locked(&mut live);
                                if !ends_with_break(&live.messages[idx].text) {
                                    live.messages[idx].text.push_str(BLOCK_SEPARATOR);
                                }
                                live.messages[idx].text.push_str(text);
                                return true;
                            }
                        }
                    }
                    false
                }
                _ => false,
            }
        }
        "turn/completed" => {
            if discard_stale_turn_completion(handle).await {
                return false;
            }
            let status = params
                .get("turn")
                .and_then(|t| t.get("status"))
                .and_then(|v| v.as_str())
                .unwrap_or("completed")
                .to_string();
            let err_msg = params
                .get("turn")
                .and_then(|t| t.get("error"))
                .and_then(|e| e.get("message"))
                .and_then(|v| v.as_str())
                .map(String::from);
            if let Some(tx) = handle.turn_waiter.lock().await.take() {
                if status == "failed" {
                    let _ = tx.send(Err(err_msg.unwrap_or_else(|| "Codex turn failed".into())));
                } else {
                    let stop = if status == "interrupted" {
                        "cancelled".into()
                    } else {
                        "end_turn".into()
                    };
                    let _ = tx.send(Ok((String::new(), stop)));
                }
            }
            false
        }
        _ => {
            // Same contract as standard ACP: never leave an agent-initiated request unanswered.
            if has_id {
                let rpc_id = msg.get("id").cloned().unwrap_or(Value::Null);
                tracing::debug!(
                    agent_id = %handle.agent_id,
                    method = method,
                    "declining unsupported Codex app-server client method"
                );
                handle
                    .send_error_response(
                        rpc_id,
                        -32601,
                        &format!("MetroDeck does not implement client method `{method}`"),
                    )
                    .await;
            }
            false
        }
    }
}

async fn handle_incoming_acp_permission(
    state: &AppState,
    handle: &Arc<AcpSessionHandle>,
    rpc_id: Value,
    params: &Value,
) {
    let parsed_options: Vec<AcpPermissionOption> = params
        .get("options")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|o| {
                    let option_id = o
                        .get("optionId")
                        .or_else(|| o.get("id"))
                        .and_then(|v| v.as_str())?
                        .to_string();
                    let name = o
                        .get("name")
                        .or_else(|| o.get("label"))
                        .and_then(|v| v.as_str())
                        .unwrap_or(&option_id)
                        .to_string();
                    let kind = o
                        .get("kind")
                        .and_then(|v| v.as_str())
                        .unwrap_or("allow_once")
                        .to_string();
                    Some(AcpPermissionOption {
                        option_id,
                        name,
                        kind,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    if handle.yolo {
        let opt_id = select_acp_permission_option(&parsed_options, "allow", false)
            .or_else(|| parsed_options.first().map(|o| o.option_id.clone()));
        let payload = match opt_id {
            Some(oid) => json!({ "outcome": { "outcome": "selected", "optionId": oid } }),
            None => json!({ "outcome": { "outcome": "cancelled" } }),
        };
        let _ = handle.send_response(rpc_id, payload).await;
        return;
    }

    let tool_call = params.get("toolCall");
    let tool_name = tool_call
        .and_then(|tc| tc.get("title").or_else(|| tc.get("kind")).and_then(|v| v.as_str()))
        .map(String::from);
    let raw_input_preview = tool_call
        .and_then(|tc| tc.get("rawInput"))
        .and_then(format_tool_input_preview);
    let prompt_text = match (&tool_name, &raw_input_preview) {
        (Some(title), Some(preview)) => format!("{title}\n{preview}"),
        (Some(title), None) => format!("Allow {title}?"),
        (None, Some(preview)) => preview.clone(),
        (None, None) => "Agent requested tool execution permission".into(),
    };
    let option_labels: Vec<String> = if parsed_options.is_empty() {
        vec!["Allow once".into(), "Deny".into()]
    } else {
        parsed_options.iter().map(|o| o.name.clone()).collect()
    };

    let info = InteractivePromptInfo {
        kind: "permission".into(),
        prompt_text,
        options: option_labels,
        tool_name,
    };

    publish_pending_permission(
        state,
        handle,
        PendingAcpPermission {
            payload: PendingPermissionPayload::StandardAcp {
                rpc_id,
                options: parsed_options,
            },
            info,
        },
    )
    .await;
}

async fn publish_pending_permission(
    state: &AppState,
    handle: &Arc<AcpSessionHandle>,
    pending: PendingAcpPermission,
) {
    let info = pending.info.clone();
    {
        let mut live = handle.live.lock().await;
        live.pending_permission = Some(pending);
        live.status = Some(EntityStatus::NeedsInput);
    }

    if let Ok(mut spec) = state.store.get_agent_session(&handle.agent_id) {
        spec.status = EntityStatus::NeedsInput;
        spec.updated_at = Utc::now();
        let _ = state.store.upsert_agent_session(spec.clone());
        let _ = state
            .store
            .update_entity_status(&handle.agent_id, EntityStatus::NeedsInput);
        let _ = state.store.append_event(
            "agent.status_changed",
            Some(handle.agent_id.clone()),
            spec.project_id.clone(),
            json!({
                "agent_id": handle.agent_id,
                "status": EntityStatus::NeedsInput,
                "transport": "acp",
            }),
        );
        let _ = state.store.append_event(
            "agent.interactive_prompt",
            Some(handle.agent_id.clone()),
            spec.project_id,
            json!({
                "agent_id": handle.agent_id,
                "prompt": info,
                "transport": "acp",
            }),
        );
    }
}

fn ensure_assistant_idx_locked(state: &mut AcpLiveState) -> usize {
    if let Some(idx) = state.active_assistant_idx {
        if idx < state.messages.len() {
            return idx;
        }
    }
    let idx = state.messages.len();
    state.messages.push(TranscriptMessage {
        id: format!("acp-a-{idx}-{}", Utc::now().timestamp_millis()),
        role: "assistant".into(),
        text: String::new(),
        thinking: None,
        tool_calls: Vec::new(),
        model: None,
        created_at: Some(Utc::now().to_rfc3339()),
        queued: false,
        images: Vec::new(),
        command_id: None,
    });
    state.active_assistant_idx = Some(idx);
    idx
}

/// Paragraph break inserted between two separately streamed content blocks.
const BLOCK_SEPARATOR: &str = "\n\n";

/// True when `buf` already ends in whitespace, so no separator is needed.
fn ends_with_break(buf: &str) -> bool {
    buf.is_empty() || buf.ends_with(char::is_whitespace)
}

async fn append_assistant_text(handle: &Arc<AcpSessionHandle>, text: &str) {
    append_assistant_text_in_block(handle, text, None).await;
}

/// Append streamed assistant text. `block` identifies the content block it belongs to; when it
/// differs from the block being accumulated, a paragraph break is inserted first so prose from
/// two blocks (e.g. either side of a tool call) never runs together.
async fn append_assistant_text_in_block(
    handle: &Arc<AcpSessionHandle>,
    text: &str,
    block: Option<(u64, i64)>,
) {
    let mut live = handle.live.lock().await;
    let idx = ensure_assistant_idx_locked(&mut live);
    if let Some(key) = block {
        let changed = live.active_text_block != Some(key);
        live.active_text_block = Some(key);
        if changed && !ends_with_break(&live.messages[idx].text) {
            live.messages[idx].text.push_str(BLOCK_SEPARATOR);
        }
    }
    live.messages[idx].text.push_str(text);
    live.activity = Some(crate::activity::activity_responding());
}

async fn append_assistant_thinking(handle: &Arc<AcpSessionHandle>, text: &str) {
    append_assistant_thinking_in_block(handle, text, None).await;
}

async fn append_assistant_thinking_in_block(
    handle: &Arc<AcpSessionHandle>,
    text: &str,
    block: Option<(u64, i64)>,
) {
    let mut live = handle.live.lock().await;
    let idx = ensure_assistant_idx_locked(&mut live);
    if let Some(key) = block {
        let changed = live.active_thinking_block != Some(key);
        live.active_thinking_block = Some(key);
        if changed {
            let existing = live.messages[idx].thinking.get_or_insert_with(String::new);
            if !ends_with_break(existing) {
                existing.push_str(BLOCK_SEPARATOR);
            }
        }
    }
    let entry = live.messages[idx].thinking.get_or_insert_with(String::new);
    entry.push_str(text);
    live.activity = Some(crate::activity::activity_thinking());
}

async fn upsert_assistant_tool_call(
    handle: &Arc<AcpSessionHandle>,
    tc_id: &str,
    name: String,
    summary: String,
    args: Option<Value>,
    completed: bool,
) {
    let mut live = handle.live.lock().await;
    live.activity = if completed {
        Some(crate::activity::activity_thinking())
    } else {
        Some(crate::activity::activity_from_tool_call(
            &name,
            args.as_ref(),
            Some(&summary),
        ))
    };
    let idx = ensure_assistant_idx_locked(&mut live);
    if !tc_id.is_empty() {
        if let Some(&existing_idx) = live.tool_call_indices.get(tc_id) {
            if let Some(existing) = live.messages[idx].tool_calls.get_mut(existing_idx) {
                existing.name = name;
                existing.summary = summary;
                if args.is_some() {
                    existing.args = args;
                }
                return;
            }
        }
    }
    let new_idx = live.messages[idx].tool_calls.len();
    live.messages[idx].tool_calls.push(TranscriptToolCall {
        name,
        summary,
        args,
    });
    if !tc_id.is_empty() {
        live.tool_call_indices.insert(tc_id.to_string(), new_idx);
    }
}

async fn apply_standard_acp_update(handle: &Arc<AcpSessionHandle>, params: &Value) -> bool {
    let Some(update) = params.get("update") else {
        return false;
    };
    let kind = update
        .get("sessionUpdate")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    match kind {
        "agent_message_chunk" => {
            if let Some(text) = update
                .get("content")
                .and_then(|c| c.get("text"))
                .and_then(|v| v.as_str())
            {
                if !text.is_empty() {
                    append_assistant_text(handle, text).await;
                    return true;
                }
            }
            false
        }
        "agent_thought_chunk" => {
            if let Some(text) = update
                .get("content")
                .and_then(|c| c.get("text"))
                .and_then(|v| v.as_str())
            {
                if !text.is_empty() {
                    append_assistant_thinking(handle, text).await;
                    return true;
                }
            }
            false
        }
        "tool_call" | "tool_call_update" => {
            let tc_id = update
                .get("toolCallId")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let title = update
                .get("title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let tc_kind = update
                .get("kind")
                .and_then(|v| v.as_str())
                .map(String::from);
            let status = update
                .get("status")
                .and_then(|v| v.as_str())
                .map(String::from);
            let raw_input = update.get("rawInput").cloned();

            let name = title
                .clone()
                .or_else(|| tc_kind.clone())
                .unwrap_or_else(|| "tool".into());
            let mut summary = raw_input
                .as_ref()
                .and_then(format_tool_input_preview)
                .or_else(|| title.clone())
                .unwrap_or_else(|| name.clone());
            let is_terminal = status
                .as_deref()
                .map(|st| {
                    let s = st.trim().to_ascii_lowercase();
                    matches!(s.as_str(), "completed" | "failed" | "error" | "cancelled" | "canceled" | "done")
                })
                .unwrap_or(false);
            if let Some(ref st) = status {
                if !st.is_empty() && st != "in_progress" && st != "pending" {
                    summary = format!("{summary} ({st})");
                }
            }
            upsert_assistant_tool_call(handle, tc_id, name, summary, raw_input, is_terminal).await;
            true
        }
        _ => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ApprovalIntent {
    AllowOnce,
    AllowAlways,
    Deny,
}

fn classify_approval_intent(choice: &str, always_allow: bool) -> ApprovalIntent {
    let norm = choice.trim().to_ascii_lowercase();
    if always_allow
        || matches!(
            norm.as_str(),
            "2" | "always" | "allow_always" | "always_allow" | "allow for session" | "always allow"
        )
    {
        return ApprovalIntent::AllowAlways;
    }
    if matches!(
        norm.as_str(),
        "3" | "deny" | "no" | "n" | "reject" | "cancel" | "decline" | "reject_once" | "reject_always"
    ) {
        return ApprovalIntent::Deny;
    }
    ApprovalIntent::AllowOnce
}

fn build_codex_approval_result(
    method: &str,
    intent: ApprovalIntent,
    requested_permissions: Option<&Value>,
) -> Value {
    match method {
        "execCommandApproval" => {
            let decision = match intent {
                ApprovalIntent::AllowOnce => "approved",
                ApprovalIntent::AllowAlways => "approved_for_session",
                ApprovalIntent::Deny => "denied",
            };
            json!({ "decision": decision })
        }
        "item/permissions/requestApproval" => match intent {
            ApprovalIntent::AllowOnce => json!({
                "permissions": requested_permissions.cloned().unwrap_or_else(|| json!({})),
                "scope": "turn",
            }),
            ApprovalIntent::AllowAlways => json!({
                "permissions": requested_permissions.cloned().unwrap_or_else(|| json!({})),
                "scope": "session",
            }),
            ApprovalIntent::Deny => json!({
                "permissions": {},
                "scope": "turn",
            }),
        },
        _ => {
            let decision = match intent {
                ApprovalIntent::AllowOnce => "accept",
                ApprovalIntent::AllowAlways => "acceptForSession",
                ApprovalIntent::Deny => "decline",
            };
            json!({ "decision": decision })
        }
    }
}

fn format_tool_input_preview(val: &Value) -> Option<String> {
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return Some(truncate_chars(trimmed, 240));
        }
    }
    if let Some(obj) = val.as_object() {
        for key in ["command", "CommandLine", "path", "Path", "file_path", "url", "query"] {
            if let Some(s) = obj.get(key).and_then(|v| v.as_str()) {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    return Some(truncate_chars(trimmed, 240));
                }
            }
        }
        let compact = serde_json::to_string(obj).ok()?;
        if compact != "{}" {
            return Some(truncate_chars(&compact, 240));
        }
    }
    None
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max).collect();
        out.push('…');
        out
    }
}

/// Select the best matching ACP permission `optionId` for an operator's choice.
pub fn select_acp_permission_option(
    options: &[AcpPermissionOption],
    choice: &str,
    always_allow: bool,
) -> Option<String> {
    if options.is_empty() {
        return None;
    }
    let norm = choice.trim().to_ascii_lowercase();

    if let Ok(idx) = norm.parse::<usize>() {
        if idx >= 1 && idx <= options.len() {
            return Some(options[idx - 1].option_id.clone());
        }
    }

    if let Some(found) = options.iter().find(|o| {
        o.option_id.eq_ignore_ascii_case(choice.trim())
            || o.name.eq_ignore_ascii_case(choice.trim())
    }) {
        return Some(found.option_id.clone());
    }

    if always_allow || matches!(norm.as_str(), "always" | "allow_always" | "always_allow") {
        return options
            .iter()
            .find(|o| o.kind == "allow_always")
            .or_else(|| options.iter().find(|o| o.kind == "allow_once"))
            .map(|o| o.option_id.clone());
    }

    if matches!(norm.as_str(), "allow" | "yes" | "y" | "ok" | "approve" | "allow_once") {
        return options
            .iter()
            .find(|o| o.kind == "allow_once")
            .or_else(|| options.iter().find(|o| o.kind == "allow_always"))
            .map(|o| o.option_id.clone());
    }

    if matches!(
        norm.as_str(),
        "deny" | "no" | "n" | "reject" | "cancel" | "reject_once" | "reject_always"
    ) {
        return options
            .iter()
            .find(|o| o.kind == "reject_once")
            .or_else(|| options.iter().find(|o| o.kind == "reject_always"))
            .map(|o| o.option_id.clone());
    }

    options.first().map(|o| o.option_id.clone())
}

struct ParsedPrompt {
    clean_text: String,
    effective_text: String,
    image_paths: Vec<String>,
    image_entries: Vec<(String, String, String)>, // (path, mime, base64)
}

impl ParsedPrompt {
    fn to_standard_acp_blocks(&self) -> Vec<Value> {
        let mut blocks = vec![json!({ "type": "text", "text": self.effective_text })];
        for (_, mime, data) in &self.image_entries {
            blocks.push(json!({
                "type": "image",
                "mimeType": mime,
                "data": data,
            }));
        }
        blocks
    }

    fn to_claude_content_blocks(&self) -> Vec<Value> {
        let mut blocks = vec![json!({ "type": "text", "text": self.effective_text })];
        for (_, mime, data) in &self.image_entries {
            blocks.push(json!({
                "type": "image",
                "source": {
                    "type": "base64",
                    "media_type": mime,
                    "data": data,
                }
            }));
        }
        blocks
    }

    fn to_codex_input_items(&self) -> Vec<Value> {
        let mut items = vec![json!({ "type": "text", "text": self.effective_text })];
        for (path, _, _) in &self.image_entries {
            items.push(json!({
                "type": "localImage",
                "path": path,
            }));
        }
        items
    }
}

pub(crate) const MAX_ATTACHED_IMAGE_BYTES: u64 = 15 * 1024 * 1024;

#[cfg(all(target_os = "linux", any(target_arch = "arm", target_arch = "aarch64", target_arch = "powerpc", target_arch = "powerpc64")))]
const ACP_O_NOFOLLOW: i32 = 0x10000;
#[cfg(all(target_os = "linux", not(any(target_arch = "arm", target_arch = "aarch64", target_arch = "mips", target_arch = "mips64", target_arch = "powerpc", target_arch = "powerpc64", target_arch = "sparc", target_arch = "sparc64"))))]
const ACP_O_NOFOLLOW: i32 = 0x20000;
#[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd"))]
const ACP_O_NOFOLLOW: i32 = 0x0100;

fn check_no_symlinks_from_prefix(prefix: &Path, target: &Path) -> bool {
    let Ok(rel) = target.strip_prefix(prefix) else {
        return false;
    };
    let mut cur = prefix.to_path_buf();
    for comp in rel.components() {
        match comp {
            std::path::Component::Normal(part) => {
                cur.push(part);
                match std::fs::symlink_metadata(&cur) {
                    Ok(meta) if !meta.file_type().is_symlink() => {}
                    _ => return false,
                }
            }
            std::path::Component::CurDir => {}
            _ => return false,
        }
    }
    true
}

pub(crate) fn image_magic_matches_ext(ext: &str, bytes: &[u8]) -> bool {
    match ext {
        "png" => bytes.len() >= 8 && bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "jpg" | "jpeg" => bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF,
        "gif" => bytes.len() >= 6 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")),
        "webp" => bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
        _ => false,
    }
}

/// Security (SRV-R4-C1 & SRV-R5-L1): Strictly validate `[attached image: <path>]` directives
/// before reading any bytes from disk — rejects path traversal, symlinks on every component,
/// cross-agent upload reads (scoping uploads strictly to `uploads_root_dir/<safe_agent_id>`),
/// files outside that agent's upload dir or validated AGY `.user_uploaded` directories under
/// `credentials_dir`, non-image extensions/magic bytes, and payloads over 15 MiB.
fn validate_and_read_attached_image(
    state: &AppState,
    agent_id: &str,
    path_str: &str,
) -> Option<(String, &'static str, Vec<u8>)> {
    use std::io::Read as _;

    let trimmed = path_str.trim();
    if trimmed.is_empty() || trimmed.contains('\0') || trimmed.chars().any(|c| c.is_control()) {
        return None;
    }

    let candidate = Path::new(trimmed);
    if candidate
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return None;
    }

    let ext = candidate
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())?;
    let mime: &'static str = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return None,
    };

    let uploads_root = crate::routes::api::uploads_root_dir(state);
    let canon_uploads = std::fs::canonicalize(&uploads_root).ok();
    let creds_root = state.integrations.credentials_dir().to_path_buf();
    let canon_creds = std::fs::canonicalize(&creds_root).ok();

    // Reject symlinks on every component from the allowed root down to the leaf file
    // (or across every component if the path is not lexically prefixed by an allowed root).
    let no_symlinks = if candidate.starts_with(&uploads_root) {
        check_no_symlinks_from_prefix(&uploads_root, candidate)
    } else if canon_uploads
        .as_ref()
        .is_some_and(|r| candidate.starts_with(r))
    {
        check_no_symlinks_from_prefix(canon_uploads.as_ref().unwrap(), candidate)
    } else if candidate.starts_with(&creds_root) {
        check_no_symlinks_from_prefix(&creds_root, candidate)
    } else if canon_creds
        .as_ref()
        .is_some_and(|r| candidate.starts_with(r))
    {
        check_no_symlinks_from_prefix(canon_creds.as_ref().unwrap(), candidate)
    } else {
        let mut cur = PathBuf::new();
        let mut ok = true;
        for comp in candidate.components() {
            cur.push(comp.as_os_str());
            if let Ok(meta) = std::fs::symlink_metadata(&cur) {
                if meta.file_type().is_symlink() {
                    ok = false;
                    break;
                }
            } else {
                ok = false;
                break;
            }
        }
        ok
    };
    if !no_symlinks {
        return None;
    }

    let leaf_meta = std::fs::symlink_metadata(candidate).ok()?;
    if leaf_meta.file_type().is_symlink() || !leaf_meta.is_file() {
        return None;
    }

    let canonical = std::fs::canonicalize(candidate).ok()?;
    if !canonical.is_file() {
        return None;
    }

    let safe_agent_id = crate::routes::api::sanitize_path_segment(agent_id);
    let in_uploads = if !safe_agent_id.is_empty()
        && safe_agent_id == agent_id
        && !agent_id.contains("..")
    {
        canon_uploads
            .as_ref()
            .is_some_and(|root| canonical.starts_with(root.join(&safe_agent_id)))
    } else {
        false
    };
    let in_agy_uploaded = canon_creds.as_ref().is_some_and(|root| {
        canonical
            .strip_prefix(root)
            .ok()
            .and_then(|rel| rel.parent())
            .is_some_and(|parent| {
                parent
                    .components()
                    .any(|c| matches!(c, std::path::Component::Normal(os) if os == ".user_uploaded"))
            })
    });
    if !in_uploads && !in_agy_uploaded {
        return None;
    }

    let mut open_opts = std::fs::OpenOptions::new();
    open_opts.read(true);
    #[cfg(any(
        all(target_os = "linux", any(target_arch = "arm", target_arch = "aarch64", target_arch = "powerpc", target_arch = "powerpc64")),
        all(target_os = "linux", not(any(target_arch = "arm", target_arch = "aarch64", target_arch = "mips", target_arch = "mips64", target_arch = "powerpc", target_arch = "powerpc64", target_arch = "sparc", target_arch = "sparc64"))),
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    ))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open_opts.custom_flags(ACP_O_NOFOLLOW);
    }

    let file = open_opts.open(&canonical).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_ATTACHED_IMAGE_BYTES {
        return None;
    }

    let mut bytes = Vec::with_capacity(meta.len().min(MAX_ATTACHED_IMAGE_BYTES) as usize);
    file.take(MAX_ATTACHED_IMAGE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.is_empty() || (bytes.len() as u64) > MAX_ATTACHED_IMAGE_BYTES {
        return None;
    }
    if !image_magic_matches_ext(&ext, &bytes) {
        return None;
    }

    Some((canonical.to_string_lossy().into_owned(), mime, bytes))
}

fn strip_attached_image_marker(trimmed: &str) -> Option<&str> {
    const PREFIX: &str = "[attached image:";
    if trimmed.len() <= PREFIX.len() || !trimmed.ends_with(']') {
        return None;
    }
    let head = trimmed.get(..PREFIX.len())?;
    if !head.eq_ignore_ascii_case(PREFIX) {
        return None;
    }
    Some(trimmed[PREFIX.len()..trimmed.len() - 1].trim())
}

fn format_agent_media_url(agent_id: &str, path: &str) -> String {
    fn encode(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for b in s.bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    out.push(b as char);
                }
                _ => out.push_str(&format!("%{:02X}", b)),
            }
        }
        out
    }
    format!(
        "/api/v1/agents/{}/media?path={}",
        encode(agent_id),
        encode(path)
    )
}

fn parse_prompt_with_images(
    state: &AppState,
    agent_id: &str,
    prompt_text: &str,
) -> ParsedPrompt {
    let mut text_lines = Vec::new();
    let mut image_paths = Vec::new();
    let mut image_entries = Vec::new();

    for line in prompt_text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = strip_attached_image_marker(trimmed) {
            if let Some((canon_path, mime, bytes)) =
                validate_and_read_attached_image(state, agent_id, rest)
            {
                let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
                image_paths.push(format_agent_media_url(agent_id, &canon_path));
                image_entries.push((canon_path, mime.to_string(), data));
                continue;
            }
        }
        text_lines.push(line);
    }

    let clean_text = text_lines.join("\n").trim().to_string();
    let effective_text = if clean_text.is_empty() && !image_entries.is_empty() {
        "Please examine the attached image(s).".to_string()
    } else {
        clean_text.clone()
    };

    ParsedPrompt {
        clean_text,
        effective_text,
        image_paths,
        image_entries,
    }
}

struct AcpSpawnConfig {
    protocol: AcpProtocolKind,
    bin: String,
    args: Vec<String>,
    cwd: Option<String>,
    env_map: BTreeMap<String, String>,
    yolo_enabled: bool,
    preserve_host_env: bool,
}

fn wrap_acp_command_for_wsl(
    bin: &str,
    args: Vec<String>,
    cwd: Option<&str>,
    distro: Option<&str>,
    env_map: &mut BTreeMap<String, String>,
) -> (String, Vec<String>) {
    let wsl_bin = crate::interop::resolve_wsl_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "wsl.exe".to_string());
    let mut wsl_args: Vec<String> = Vec::new();
    if let Some(d) = distro.map(str::trim).filter(|s| !s.is_empty()) {
        wsl_args.push("-d".into());
        wsl_args.push(d.to_string());
    }
    if let Some(dir) = cwd.map(str::trim).filter(|s| !s.is_empty()) {
        wsl_args.push("--cd".into());
        wsl_args.push(crate::interop::windows_to_wsl_path(dir));
    }
    // Never leak Windows PATH/HOME into WSL; bootstrap WSL PATH cleanly and exec "$@" with zero quoting loss.
    env_map.remove("PATH");
    env_map.remove("HOME");
    let wslenv = crate::interop::build_wslenv_for_wsl_child(env_map);
    if !wslenv.is_empty() {
        env_map.insert("WSLENV".into(), wslenv);
    }
    let exec_script = format!("{}; exec \"$@\"", crate::interop::WSL_PATH_BOOTSTRAP);
    wsl_args.extend(["--exec".into(), "sh".into(), "-lc".into(), exec_script, "_".into()]);
    wsl_args.push(bin.to_string());
    wsl_args.extend(args);
    (wsl_bin, wsl_args)
}

fn claude_conversation_exists_on_disk(
    env_map: &BTreeMap<String, String>,
    cid: &str,
    preserve_host_env: bool,
) -> bool {
    let mut candidate_dirs: Vec<PathBuf> = Vec::new();
    if let Some(dir) = env_map
        .get("CLAUDE_CONFIG_DIR")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        candidate_dirs.push(PathBuf::from(dir));
    } else if preserve_host_env {
        if let Ok(dir) = std::env::var("CLAUDE_CONFIG_DIR") {
            if !dir.trim().is_empty() {
                candidate_dirs.push(PathBuf::from(dir.trim()));
            }
        }
        if let Some(home) = env_map
            .get("HOME")
            .cloned()
            .or_else(|| std::env::var("HOME").ok())
            .or_else(|| std::env::var("USERPROFILE").ok())
        {
            if !home.trim().is_empty() {
                candidate_dirs.push(PathBuf::from(home.trim()).join(".claude"));
            }
        }
    } else if let Some(home) = env_map
        .get("HOME")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        candidate_dirs.push(PathBuf::from(home).join(".claude"));
    }

    let target_file = format!("{cid}.jsonl");
    for claude_dir in candidate_dirs {
        let projects_dir = claude_dir.join("projects");
        let Ok(entries) = std::fs::read_dir(projects_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.path().join(&target_file).is_file() {
                return true;
            }
        }
    }
    false
}

async fn build_acp_spawn_config(
    state: &AppState,
    spec: &AgentSessionSpec,
    bin_override: Option<&str>,
) -> Result<AcpSpawnConfig, String> {
    let linked_project = spec
        .project_id
        .as_deref()
        .and_then(|pid| state.store.get_project(pid).ok());
    // Shared with the tmux spawner; see `resolve_session_cwd` for why the daemon's own directory
    // is never an acceptable fallback.
    let cwd = crate::project_fs::resolve_session_cwd(state, spec);

    let preferred_git_int = linked_project
        .as_ref()
        .and_then(|p| p.metadata.get("git_integration_id").map(|s| s.as_str()));
    state
        .integrations
        .warm_git_secrets(state, preferred_git_int)
        .await;
    let git_bundle = state
        .integrations
        .resolve_git_credentials(preferred_git_int, false)
        .ok()
        .flatten();

    let cross_to_wsl = crate::interop::is_cross_to_wsl(spec.execution_target);

    let (mut env_map, mut mcp_config_path, preserve_host_env) = match state
        .integrations
        .resolve_local_exec_env_for_target(
            &spec.runtime,
            spec.integration_id.as_deref(),
            spec.execution_target,
        )
    {
        Ok((int_id, m)) => {
            let host_native = int_id == "host-native";
            if !host_native {
                crate::tmux::seed_runtime_onboarding_defaults(state, spec, &m, cwd.as_deref());
            }
            let mcp_cfg = crate::tmux::seed_session_mcp_config(state, spec, &m);
            (m, mcp_cfg, host_native)
        }
        Err(_) => (BTreeMap::new(), None, false),
    };
    if mcp_config_path.is_none() {
        mcp_config_path = crate::tmux::seed_session_mcp_config(state, spec, &env_map);
    }

    if let Some(ref gb) = git_bundle {
        env_map.extend(gb.env.clone());
    }

    let daemon_url = crate::tmux::local_daemon_http_url(state);
    let pipeline_mode = linked_project
        .as_ref()
        .map(crate::code_review::project_git_pipeline_mode)
        .unwrap_or(crate::code_review::PIPELINE_MODE_BRANCH_APPROVAL);
    let pipeline_mode_file = spec.project_id.as_deref().and_then(|pid| {
        crate::code_review::write_pipeline_mode_file(
            &state.config.credentials_dir,
            pid,
            pipeline_mode,
        )
        .ok()
    });
    let shim_root = state
        .config
        .credentials_dir
        .canonicalize()
        .unwrap_or_else(|_| state.config.credentials_dir.clone())
        .join("_pipeline_shim");
    let git_shim_bin_dir = crate::code_review::ensure_git_pipeline_shim(&shim_root).ok();
    let real_git_bin = crate::code_review::find_real_git_binary();
    let base_path_env = std::env::var("PATH")
        .unwrap_or_else(|_| "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".into());

    let mcp_session_token = crate::mcp::sign_mcp_session_token(
        state,
        Some(&spec.entity_id),
        spec.project_id.as_deref(),
        Some(&spec.name),
        &spec.role,
    );
    env_map.insert("AE_DAEMON_URL".into(), daemon_url);
    env_map.insert("AE_AGENT_ID".into(), spec.entity_id.clone());
    env_map.insert("AE_AGENT_NAME".into(), spec.name.clone());
    env_map.insert("AE_AGENT_ROLE".into(), spec.role.clone());
    env_map.insert("AE_MCP_TOKEN".into(), mcp_session_token);
    env_map.insert("AE_GIT_PIPELINE_MODE".into(), pipeline_mode.to_string());
    env_map.insert(
        "AE_WORKTREE_MODE".into(),
        spec.worktree_mode.as_str().to_string(),
    );
    if let Some(ref wt_path) = spec.worktree_path {
        env_map.insert("AE_WORKTREE_PATH".into(), wt_path.clone());
    }
    if let Some(ref wt_branch) = spec.worktree_branch {
        env_map.insert("AE_WORKTREE_BRANCH".into(), wt_branch.clone());
    }
    env_map.insert("AE_REAL_GIT".into(), real_git_bin);
    if let Some(ref mode_file) = pipeline_mode_file {
        env_map.insert(
            "AE_PIPELINE_MODE_FILE".into(),
            mode_file.to_string_lossy().into_owned(),
        );
    }
    if let Some(ref pid) = spec.project_id {
        env_map.insert("AE_PROJECT_ID".into(), pid.clone());
    }
    if !cross_to_wsl {
        if let Some(ref bin_dir) = git_shim_bin_dir {
            let cur_path = env_map
                .get("PATH")
                .cloned()
                .unwrap_or_else(|| base_path_env.clone());
            env_map.insert(
                "PATH".into(),
                crate::integrations::prepend_dir_to_path_env(bin_dir, &cur_path),
            );
        }
    }

    let yolo_enabled = spec.yolo || spec.permission_mode.as_deref() == Some("yolo");
    let uploads_dir = crate::routes::api::uploads_root_dir(state);
    let _ = std::fs::create_dir_all(&uploads_dir);
    let uploads_arg = if cross_to_wsl {
        crate::interop::windows_to_wsl_path(&uploads_dir.to_string_lossy())
    } else {
        uploads_dir.to_string_lossy().into_owned()
    };

    let env_bin = |key: &str| -> Option<String> {
        std::env::var(key)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };

    let (protocol, bin, args) = match &spec.runtime {
        AgentRuntime::Agy => {
            let bin = bin_override
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .or_else(|| env_bin("METRODECK_ACP_BIN"))
                .unwrap_or_else(|| "agy".to_string());
            let mut args = vec!["acp".to_string(), "--stdio".to_string()];
            if yolo_enabled {
                args.push("--dangerously-skip-permissions".to_string());
            } else {
                args.push("--sandbox".to_string());
            }
            args.push("--add-dir".to_string());
            args.push(uploads_arg);
            (AcpProtocolKind::StandardAcp, bin, args)
        }
        AgentRuntime::Claude => {
            if let Some(ext_acp) = env_bin("METRODECK_CLAUDE_ACP_BIN") {
                (AcpProtocolKind::StandardAcp, ext_acp, Vec::new())
            } else {
                let bin = bin_override
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .unwrap_or_else(|| "claude".to_string());
                let mut args = vec![
                    "--print".into(),
                    "--verbose".into(),
                    "--input-format=stream-json".into(),
                    "--output-format=stream-json".into(),
                    "--include-partial-messages".into(),
                    "--add-dir".into(),
                    uploads_arg,
                ];
                if let Some(ref mcp_path) = mcp_config_path {
                    let mcp_arg = if cross_to_wsl {
                        crate::interop::windows_to_wsl_path(&mcp_path.to_string_lossy())
                    } else {
                        mcp_path.to_string_lossy().into_owned()
                    };
                    args.extend(["--mcp-config".into(), mcp_arg]);
                }
                if yolo_enabled {
                    args.push("--dangerously-skip-permissions".into());
                } else {
                    args.extend(["--permission-prompt-tool".into(), "stdio".into()]);
                    if let Some(mode) = spec.permission_mode.as_deref() {
                        match mode {
                            "auto" => args.extend(["--permission-mode".into(), "auto".into()]),
                            "plan" => args.extend(["--permission-mode".into(), "plan".into()]),
                            _ => {}
                        }
                    }
                }
                args.extend([
                    "--model".into(),
                    crate::tmux::claude_model_arg(spec.model.as_deref()).to_string(),
                ]);
                // Reasoning effort, matching what the tmux launcher passes. Claude accepts
                // `--effort <level>` as a global flag, so an ACP session honours the configured
                // level instead of silently running at the default.
                if let Some(effort) = spec.effort.as_deref().filter(|s| !s.trim().is_empty()) {
                    args.extend(["--effort".into(), effort.trim().to_string()]);
                }
                if let Some(cid) = spec
                    .conversation_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if cross_to_wsl
                        || claude_conversation_exists_on_disk(&env_map, cid, preserve_host_env)
                    {
                        args.extend(["--resume".into(), cid.to_string()]);
                    } else if uuid::Uuid::parse_str(cid).is_ok() {
                        args.extend(["--session-id".into(), cid.to_string()]);
                    }
                }
                (AcpProtocolKind::ClaudeStreamJson, bin, args)
            }
        }
        AgentRuntime::Codex => {
            if let Some(ext_acp) = env_bin("METRODECK_CODEX_ACP_BIN") {
                (AcpProtocolKind::StandardAcp, ext_acp, Vec::new())
            } else {
                let bin = bin_override
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .unwrap_or_else(|| "codex".to_string());
                let mut args = Vec::new();
                if let Some(effort) = spec.effort.as_deref().filter(|s| !s.trim().is_empty()) {
                    args.extend([
                        "-c".to_string(),
                        format!("model_reasoning_effort={}", effort.trim()),
                    ]);
                }
                args.push("app-server".to_string());
                (AcpProtocolKind::CodexAppServer, bin, args)
            }
        }
        AgentRuntime::Custom(raw_cmd) => {
            if let Some(ov) = bin_override.map(str::trim).filter(|s| !s.is_empty()) {
                (
                    AcpProtocolKind::StandardAcp,
                    ov.to_string(),
                    vec!["acp".into(), "--stdio".into()],
                )
            } else {
                let parts: Vec<String> = raw_cmd
                    .split_whitespace()
                    .map(String::from)
                    .collect();
                let bin = parts
                    .first()
                    .cloned()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "agy".into());
                let mut args: Vec<String> = parts.into_iter().skip(1).collect();
                let already_acp = args.iter().any(|a| a.contains("acp")) || bin.contains("acp");
                if !already_acp {
                    if bin == "gemini" {
                        args.push("--experimental-acp".into());
                    } else {
                        args.push("acp".into());
                        args.push("--stdio".into());
                    }
                }
                (AcpProtocolKind::StandardAcp, bin, args)
            }
        }
    };

    let (final_bin, final_args, final_cwd) = if cross_to_wsl {
        let (wsl_bin, wsl_args) = wrap_acp_command_for_wsl(
            &bin,
            args,
            cwd.as_deref(),
            spec.execution_distro.as_deref(),
            &mut env_map,
        );
        (wsl_bin, wsl_args, None)
    } else {
        let resolved_bin = crate::integrations::resolve_binary_in_path(
            &bin,
            env_map.get("PATH").map(String::as_str),
        )
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or(bin);
        (resolved_bin, args, cwd)
    };

    Ok(AcpSpawnConfig {
        protocol,
        bin: final_bin,
        args: final_args,
        cwd: final_cwd,
        env_map,
        yolo_enabled,
        preserve_host_env,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrodeck_protocol::{AgentTransport, SessionExecutionTarget};
    use metrodeck_store::Store;
    use std::os::unix::fs::PermissionsExt;

    fn write_exec_script(dir: &Path, name: &str, script: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, script).expect("write mock script");
        let mut perms = std::fs::metadata(&p).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&p, perms).unwrap();
        p
    }

    fn make_acp_spec(agent_id: &str, runtime: AgentRuntime) -> AgentSessionSpec {
        AgentSessionSpec {
            entity_id: agent_id.into(),
            name: format!("test-{agent_id}"),
            runtime,
            transport: AgentTransport::Acp,
            role: "worker".into(),
            host_id: "local-default".into(),
            infra_id: None,
            environment_id: None,
            sandbox_id: "sbx_test".into(),
            lockai_session_id: None,
            conversation_id: None,
            project_id: None,
            integration_id: None,
            mcp_ids: Vec::new(),
            clawtree_session: Some(agent_id.into()),
            worktree_mode: Default::default(),
            worktree_path: None,
            worktree_branch: None,
            shared_worktree_agent_id: None,
            execution_target: SessionExecutionTarget::Native,
            execution_distro: None,
            model: None,
            effort: None,
            yolo: false,
            permission_mode: Some("default".into()),
            active_goal: None,
            status: EntityStatus::Idle,
            created_at: Some(Utc::now()),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn select_acp_permission_option_handles_intents_indices_and_names() {
        let opts = vec![
            AcpPermissionOption {
                option_id: "allow_once".into(),
                name: "Allow once".into(),
                kind: "allow_once".into(),
            },
            AcpPermissionOption {
                option_id: "allow_always".into(),
                name: "Always allow".into(),
                kind: "allow_always".into(),
            },
            AcpPermissionOption {
                option_id: "reject_once".into(),
                name: "Deny".into(),
                kind: "reject_once".into(),
            },
        ];

        assert_eq!(
            select_acp_permission_option(&opts, "allow", false).as_deref(),
            Some("allow_once")
        );
        assert_eq!(
            select_acp_permission_option(&opts, "allow", true).as_deref(),
            Some("allow_always")
        );
        assert_eq!(
            select_acp_permission_option(&opts, "deny", false).as_deref(),
            Some("reject_once")
        );
        assert_eq!(
            select_acp_permission_option(&opts, "2", false).as_deref(),
            Some("allow_always")
        );
        assert_eq!(
            select_acp_permission_option(&opts, "Deny", false).as_deref(),
            Some("reject_once")
        );
    }

    #[tokio::test]
    async fn acp_streaming_and_native_permission_roundtrip_with_mock_server() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-agy-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        let mock_bin = write_exec_script(
            &tmp_dir,
            "mock-agy",
            r#"#!/usr/bin/env python3
import sys, json

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    m = msg.get("method")
    rid = msg.get("id")
    if m == "initialize":
        send({"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": 1, "agentCapabilities": {"loadSession": True}}})
    elif m == "session/new":
        send({"jsonrpc": "2.0", "id": rid, "result": {"sessionId": "conv-acp-test-001"}})
    elif m == "session/prompt":
        sid = msg["params"]["sessionId"]
        send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "Checking files..."}}}})
        send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "tool_call", "toolCallId": "tc1", "title": "Bash", "kind": "execute", "rawInput": {"command": "git status"}}}})
        send({
            "jsonrpc": "2.0",
            "id": 999,
            "method": "session/request_permission",
            "params": {
                "sessionId": sid,
                "toolCall": {"toolCallId": "tc1", "title": "Bash", "kind": "execute", "rawInput": {"command": "git status"}},
                "options": [
                    {"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"},
                    {"optionId": "reject_once", "name": "Deny", "kind": "reject_once"}
                ]
            }
        })
        ans = json.loads(sys.stdin.readline())
        selected = ans.get("result", {}).get("outcome", {}).get("optionId", "")
        send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f"Approved via {selected}!"}}}})
        send({"jsonrpc": "2.0", "id": rid, "result": {"stopReason": "end_turn"}})
    elif m == "session/close":
        send({"jsonrpc": "2.0", "id": rid, "result": {}})
        break
"#,
        );

        let store = Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;

        let agent_id = "agt_acp_agy_1";
        state
            .store
            .upsert_agent_session(make_acp_spec(agent_id, AgentRuntime::Agy))
            .unwrap();

        let state_prompt = state.clone();
        let prompt_task = tokio::spawn(async move {
            state_prompt
                .acp
                .run_prompt(&state_prompt, agent_id, "Run git status")
                .await
        });

        let mut saw_prompt = None;
        for _ in 0..40 {
            if let Some(snap) = state.acp.live_snapshot(agent_id).await {
                if let Some(p) = snap.interactive_prompt {
                    saw_prompt = Some(p);
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let prompt_info = saw_prompt.expect("expected native AGY ACP permission prompt");
        assert_eq!(prompt_info.tool_name.as_deref(), Some("Bash"));
        assert!(state
            .acp
            .respond_permission(&state, agent_id, "allow", false)
            .await
            .unwrap());

        let (reply, stop_reason) = prompt_task.await.unwrap().expect("prompt completed");
        assert_eq!(stop_reason, "end_turn");
        assert_eq!(reply, "Approved via allow_once!");
        assert_eq!(
            state
                .store
                .get_agent_session(agent_id)
                .unwrap()
                .conversation_id
                .as_deref(),
            Some("conv-acp-test-001")
        );

        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    /// Mock ACP agent that initializes, opens a session, then deliberately never answers
    /// `session/prompt` or `session/cancel` — the "agent ignores cancel" case.
    async fn start_hanging_acp_session(
        tmp_dir: &Path,
        agent_id: &'static str,
    ) -> (AppState, Arc<AcpSessionHandle>) {
        let mock_bin = write_exec_script(
            tmp_dir,
            "mock-agy-hang",
            r#"#!/usr/bin/env python3
import sys, json

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    m = msg.get("method")
    rid = msg.get("id")
    if m == "initialize":
        send({"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": 1}})
    elif m == "session/new":
        send({"jsonrpc": "2.0", "id": rid, "result": {"sessionId": "conv-hang-1"}})
    # session/prompt and session/cancel are intentionally never answered.
"#,
        );

        let store = Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;
        state
            .store
            .upsert_agent_session(make_acp_spec(agent_id, AgentRuntime::Agy))
            .unwrap();
        let handle = state
            .acp
            .ensure_session(&state, agent_id)
            .await
            .expect("session");
        (state, handle)
    }

    #[tokio::test]
    async fn cancel_watchdog_only_unwinds_the_turn_it_was_asked_to_cancel() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-watchdog-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        let agent_id = "agt_acp_watchdog";
        let (state, handle) = start_hanging_acp_session(&tmp_dir, agent_id).await;

        let state_prompt = state.clone();
        let turn = tokio::spawn(async move {
            state_prompt
                .acp
                .run_prompt(&state_prompt, agent_id, "hang please")
                .await
        });

        let mut rpc_id = None;
        for _ in 0..60 {
            if let Some(id) = handle.active_turn_rpc_id().await {
                rpc_id = Some(id);
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let rpc_id = rpc_id.expect("the in-flight session/prompt must be tracked");

        // A watchdog from an *earlier* cancel must never unwind the turn running now: by the
        // time its grace window elapses the agent may have recovered and moved on.
        assert!(
            !handle
                .force_fail_turn_rpc(rpc_id + 1000, "stale cancel")
                .await,
            "a watchdog for a different turn must be a no-op"
        );
        assert_eq!(
            handle.active_turn_rpc_id().await,
            Some(rpc_id),
            "the live turn must be left untouched"
        );
        assert!(!turn.is_finished(), "the live turn must still be running");

        // The watchdog for *this* turn does unwind it.
        assert!(
            handle
                .force_fail_turn_rpc(rpc_id, "ACP turn cancelled by operator")
                .await
        );
        let err = tokio::time::timeout(Duration::from_secs(5), turn)
            .await
            .expect("cancelled turn must unwind promptly")
            .unwrap()
            .expect_err("turn must fail");
        assert!(err.contains("cancelled by operator"), "error was: {err}");

        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn stale_turn_credits_are_consumed_once_and_expire() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-credit-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        let agent_id = "agt_acp_credit";
        let (state, handle) = start_hanging_acp_session(&tmp_dir, agent_id).await;

        // No cancel has happened: a completion frame must be honoured.
        assert!(!discard_stale_turn_completion(&handle).await);

        // A credit from a cancelled turn swallows exactly one completion frame.
        handle
            .stale_turn_results
            .lock()
            .await
            .push(Instant::now() + STALE_TURN_CREDIT_TTL);
        assert!(discard_stale_turn_completion(&handle).await);
        assert!(
            !discard_stale_turn_completion(&handle).await,
            "one cancel must not swallow two completions"
        );

        // A cancelled turn whose trailing frame never arrives must not leave a credit behind
        // that silently swallows a later turn's completion and hangs it.
        let expired = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        handle.stale_turn_results.lock().await.push(expired);
        assert!(
            !discard_stale_turn_completion(&handle).await,
            "an expired credit must not swallow a real completion"
        );
        assert!(
            handle.stale_turn_results.lock().await.is_empty(),
            "expired credits must be reaped"
        );

        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn standard_acp_session_new_hands_over_the_metrodeck_mcp_server() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-mcp-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        // The mock reports back what it was handed on `session/new`, so an empty list fails here.
        let mock_bin = write_exec_script(
            &tmp_dir,
            "mock-agy-mcp",
            r#"#!/usr/bin/env python3
import sys, json

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

servers = []
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    m = msg.get("method")
    rid = msg.get("id")
    if m == "initialize":
        send({"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": 1}})
    elif m == "session/new":
        servers = msg.get("params", {}).get("mcpServers", [])
        send({"jsonrpc": "2.0", "id": rid, "result": {"sessionId": "conv-mcp-1"}})
    elif m == "session/prompt":
        sid = msg["params"]["sessionId"]
        names = ",".join(s.get("name", "") for s in servers)
        argv = ",".join(a for s in servers for a in s.get("args", []))
        env_keys = ",".join(e.get("name", "") for s in servers for e in s.get("env", []))
        send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f"{names}|{argv}|{env_keys}"}}}})
        send({"jsonrpc": "2.0", "id": rid, "result": {"stopReason": "end_turn"}})
"#,
        );

        let store = Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;

        let agent_id = "agt_acp_mcp";
        state
            .store
            .upsert_agent_session(make_acp_spec(agent_id, AgentRuntime::Agy))
            .unwrap();

        let (reply, _) = tokio::time::timeout(
            Duration::from_secs(20),
            state.acp.run_prompt(&state, agent_id, "what tools do you have?"),
        )
        .await
        .expect("turn completed")
        .expect("prompt ok");

        let (names, rest) = reply.split_once('|').expect("mock reported server names");
        assert_eq!(names, "metrodeck", "ACP agents must be handed the MCP bridge");
        assert!(rest.contains("--mcp"), "server must launch the MCP bridge: {rest}");
        assert!(
            rest.contains("AE_MCP_TOKEN") && rest.contains("AE_AGENT_ID"),
            "server needs its session identity env: {rest}"
        );

        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn a_working_session_that_goes_silent_mid_turn_keeps_reporting_that_it_works() {
        // Measured on a live session: a prompt, one `Thinking` event, then 122 seconds of total
        // silence before the reply resumed. Claude's extended thinking emits `thinking_delta`
        // frames with empty strings, which change nothing and so emit nothing — leaving the
        // lead-in that last streamed on screen with no sign the turn is still running.
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-keepalive-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        // Streams a lead-in, then goes quiet the way a reasoning stretch does: empty thinking
        // deltas that the frame handler correctly drops, and no other frames at all.
        let mock_bin = write_exec_script(
            &tmp_dir,
            "mock-claude-silent",
            r#"#!/usr/bin/env python3
import sys, json, time

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

send({"type": "system", "subtype": "init", "session_id": "keepalive-1"})
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    if msg.get("type") != "user":
        continue
    send({"type": "stream_event", "event": {"type": "message_start", "message": {"id": "m"}}})
    send({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "we need to determine:"}}})
    for _ in range(8):
        time.sleep(1.0)
        send({"type": "stream_event", "event": {"type": "content_block_delta", "index": 1, "delta": {"type": "thinking_delta", "thinking": ""}}})
    send({"type": "stream_event", "event": {"type": "content_block_delta", "index": 2, "delta": {"type": "text_delta", "text": " the answer is 42."}}})
    send({"type": "result", "subtype": "success", "is_error": False, "result": ""})
"#,
        );

        let store = Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;

        let agent_id = "agt_acp_keepalive";
        state
            .store
            .upsert_agent_session(make_acp_spec(agent_id, AgentRuntime::Claude))
            .unwrap();
        state.acp.ensure_session(&state, agent_id).await.expect("session");

        let s1 = state.clone();
        let turn = tokio::spawn(async move { s1.acp.run_prompt(&s1, agent_id, "go").await });

        // Let the lead-in land, then subscribe to live SSE events and watch the silent stretch.
        tokio::time::sleep(Duration::from_millis(600)).await;
        let mut live_rx = state.store.subscribe_events();
        tokio::time::sleep(Duration::from_secs(6)).await;

        // The turn is still running and must still say so.
        let snap = state.acp.live_snapshot(agent_id).await.expect("snapshot");
        assert_eq!(
            snap.status,
            Some(EntityStatus::Working),
            "a silent reasoning stretch is still a running turn"
        );
        let mut fresh = Vec::new();
        while let Ok(ev) = live_rx.try_recv() {
            if ev.entity_id.as_deref() == Some(agent_id)
                && ev.event_type == "agent.transcript_updated"
            {
                fresh.push(ev);
            }
        }
        assert!(
            !fresh.is_empty(),
            "a working session silent for >5s must re-announce itself; chat has no other \
             liveness signal and reads the silence as a finished turn"
        );
        // The heartbeat reports what the stream established, inventing nothing.
        assert!(
            fresh.iter().any(|e| e.payload.get("keepalive")
                == Some(&serde_json::Value::Bool(true))),
            "the re-announcement should be marked as a keepalive"
        );
        for e in &fresh {
            assert_eq!(
                e.payload.get("streaming"),
                Some(&serde_json::Value::Bool(true)),
                "a keepalive means the turn is still streaming"
            );
        }
        // Bounded: a 2s tick against a 5s silence window, not a per-tick flood.
        assert!(
            fresh.len() <= 4,
            "keepalives must stay rare, got {} in ~6s",
            fresh.len()
        );

        let (text, _) = tokio::time::timeout(Duration::from_secs(30), turn)
            .await
            .expect("turn")
            .unwrap()
            .expect("prompt ok");
        assert!(
            text.contains("the answer is 42."),
            "the reply must still complete after the silence, got {text:?}"
        );
        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn a_prompt_queued_behind_a_running_turn_is_in_the_transcript_while_it_waits() {
        // Reported live: "my prompt I sent you just a second ago disappeared and then it took a
        // little bit for the system to sync properly." Chat's optimistic echo was the only copy
        // of a prompt waiting on the turn lock, so navigating away and back refetched a
        // transcript that did not contain it — and it reappeared only once the turn ahead ended.
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-queuedmsg-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        let mock_bin = write_exec_script(
            &tmp_dir,
            "mock-claude-slowturn",
            r#"#!/usr/bin/env python3
import sys, json, time

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

send({"type": "system", "subtype": "init", "session_id": "queuedmsg-1"})
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    if msg.get("type") != "user":
        continue
    text = ""
    content = msg.get("message", {}).get("content")
    if isinstance(content, list):
        text = "".join(b.get("text", "") for b in content if isinstance(b, dict))
    elif isinstance(content, str):
        text = content
    time.sleep(2.0)
    send({"type": "stream_event", "event": {"type": "message_start", "message": {"id": "m"}}})
    send({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "reply to " + text}}})
    send({"type": "result", "subtype": "success", "is_error": False, "result": ""})
"#,
        );

        let store = Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;

        let agent_id = "agt_acp_queuedmsg";
        state
            .store
            .upsert_agent_session(make_acp_spec(agent_id, AgentRuntime::Claude))
            .unwrap();
        state.acp.ensure_session(&state, agent_id).await.expect("session");

        let s1 = state.clone();
        let first = tokio::spawn(async move { s1.acp.run_prompt(&s1, agent_id, "first question").await });
        tokio::time::sleep(Duration::from_millis(400)).await;
        let s2 = state.clone();
        let second =
            tokio::spawn(async move { s2.acp.run_prompt(&s2, agent_id, "second question").await });

        // The second prompt is now blocked on the turn lock. This is the moment the operator
        // switches sessions and comes back: whatever the server serves here is the whole feed.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let snap = state.acp.live_snapshot(agent_id).await.expect("snapshot");
        let user_texts: Vec<&str> = snap
            .messages
            .iter()
            .filter(|m| m.role == "user")
            .map(|m| m.text.as_str())
            .collect();
        assert!(
            user_texts.contains(&"second question"),
            "a prompt waiting on the running turn must already be in the transcript, \
             otherwise a refetch drops it from chat; got {user_texts:?}"
        );
        assert_eq!(
            user_texts,
            vec!["first question", "second question"],
            "prompts must stay in the order they were sent"
        );

        let (t1, _) = tokio::time::timeout(Duration::from_secs(30), first)
            .await
            .expect("first")
            .unwrap()
            .expect("first ok");
        let (t2, _) = tokio::time::timeout(Duration::from_secs(30), second)
            .await
            .expect("second")
            .unwrap()
            .expect("second ok");
        assert!(t1.contains("first question"), "got {t1:?}");
        assert!(t2.contains("second question"), "got {t2:?}");

        // Both turns ran, and neither prompt was duplicated by being recorded up front.
        let snap = state.acp.live_snapshot(agent_id).await.expect("snapshot");
        let users: Vec<&str> = snap
            .messages
            .iter()
            .filter(|m| m.role == "user")
            .map(|m| m.text.as_str())
            .collect();
        assert_eq!(
            users,
            vec!["first question", "second question"],
            "each prompt must appear exactly once"
        );

        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn a_long_turn_that_keeps_streaming_is_not_killed_by_the_turn_timeout() {
        // Measured on a live session: 472 frames over 30 minutes, still emitting `Writing
        // response` in the very second it was killed, and the operator got "the reply above is
        // incomplete — the stream ended before the turn finished". The longest silence anywhere
        // in that turn was 26 seconds. Nothing was stuck; the turn was simply long, and the
        // timeout was a deadline on its whole duration.
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-longturn-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        // Streams steadily for well past the silence window, then finishes normally.
        let mock_bin = write_exec_script(
            &tmp_dir,
            "mock-claude-longturn",
            r#"#!/usr/bin/env python3
import sys, json, time

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

send({"type": "system", "subtype": "init", "session_id": "longturn-1"})
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    if json.loads(line).get("type") != "user":
        continue
    send({"type": "stream_event", "event": {"type": "message_start", "message": {"id": "m"}}})
    # 25 frames at 100ms = 2.5s of steady output, against a 600ms silence window.
    for i in range(25):
        time.sleep(0.1)
        send({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "tick "}}})
    send({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "done."}}})
    send({"type": "result", "subtype": "success", "is_error": False, "result": ""})
"#,
        );

        let store = Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;
        // A window far shorter than the turn: the turn outlives it four times over, and must
        // still complete because the child never stops talking.
        state
            .acp
            .set_turn_timeout_override(Some(Duration::from_millis(600)))
            .await;

        let agent_id = "agt_acp_longturn";
        state
            .store
            .upsert_agent_session(make_acp_spec(agent_id, AgentRuntime::Claude))
            .unwrap();
        state.acp.ensure_session(&state, agent_id).await.expect("session");

        let (text, _) = tokio::time::timeout(
            Duration::from_secs(30),
            state.acp.run_prompt(&state, agent_id, "take your time"),
        )
        .await
        .expect("run_prompt should not hang")
        .expect("a steadily streaming turn must not be cut off by the turn timeout");
        assert!(
            text.contains("done."),
            "the turn must reach its own ending, got {text:?}"
        );
        assert!(
            state.acp.has_live_handle(agent_id).await,
            "a healthy turn must not recycle the child"
        );
        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn a_turn_whose_child_goes_silent_still_times_out() {
        // The other half: the timeout must still fire for the case it exists for. Without this,
        // "don't kill long turns" could quietly become "never time out".
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-silentturn-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        // Emits one frame, then stops talking forever without exiting.
        let mock_bin = write_exec_script(
            &tmp_dir,
            "mock-claude-silentturn",
            r#"#!/usr/bin/env python3
import sys, json, time

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

send({"type": "system", "subtype": "init", "session_id": "silentturn-1"})
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    if json.loads(line).get("type") != "user":
        continue
    send({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "half an ans"}}})
    while True:
        time.sleep(5)
"#,
        );

        let store = Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;
        state
            .acp
            .set_turn_timeout_override(Some(Duration::from_millis(600)))
            .await;

        let agent_id = "agt_acp_silentturn";
        state
            .store
            .upsert_agent_session(make_acp_spec(agent_id, AgentRuntime::Claude))
            .unwrap();
        state.acp.ensure_session(&state, agent_id).await.expect("session");

        let err = tokio::time::timeout(
            Duration::from_secs(30),
            state.acp.run_prompt(&state, agent_id, "hello"),
        )
        .await
        .expect("run_prompt should not hang")
        .expect_err("a child that stopped talking must still time out");
        assert!(
            err.contains("timed out"),
            "the error must still read as a timeout, got {err}"
        );
        assert!(
            !state.acp.has_live_handle(agent_id).await,
            "a stalled child must still be recycled"
        );
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn standard_acp_long_streaming_turn_outlives_silence_window() {
        // Regression test for StandardAcp (`agy --acp`) `session/prompt` timing out after 1800s
        // even while actively streaming `session/update` frames every few seconds.
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-std-longturn-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        let mock_bin = write_exec_script(
            &tmp_dir,
            "mock-agy-longturn",
            r#"#!/usr/bin/env python3
import sys, json, time

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

sid = "std-long-1"
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    m = msg.get("method")
    rid = msg.get("id")
    if m == "initialize":
        send({"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": 1, "agentCapabilities": {"loadSession": True}}})
    elif m == "session/new":
        send({"jsonrpc": "2.0", "id": rid, "result": {"sessionId": sid}})
    elif m == "session/prompt":
        # 20 updates at 100ms = 2.0s of active streaming against a 600ms silence window.
        for i in range(20):
            time.sleep(0.1)
            send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "step "}}}})
        send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "finished."}}}})
        send({"jsonrpc": "2.0", "id": rid, "result": {"stopReason": "end_turn"}})
"#,
        );

        let store = Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;
        state
            .acp
            .set_turn_timeout_override(Some(Duration::from_millis(600)))
            .await;

        let agent_id = "agt_std_acp_longturn";
        state
            .store
            .upsert_agent_session(make_acp_spec(agent_id, AgentRuntime::Agy))
            .unwrap();
        state.acp.ensure_session(&state, agent_id).await.expect("session");

        let (text, stop) = tokio::time::timeout(
            Duration::from_secs(30),
            state.acp.run_prompt(&state, agent_id, "run a long multi-step job"),
        )
        .await
        .expect("run_prompt should not hang")
        .expect("actively streaming StandardAcp turn must not hit wall-clock timeout");
        assert_eq!(stop, "end_turn");
        assert!(text.contains("finished."), "got {text:?}");
        assert!(
            state.acp.has_live_handle(agent_id).await,
            "healthy StandardAcp turn must not recycle child"
        );
        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn standard_acp_silent_turn_still_times_out_and_recycles() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-std-silent-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        let mock_bin = write_exec_script(
            &tmp_dir,
            "mock-agy-silent",
            r#"#!/usr/bin/env python3
import sys, json, time

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

sid = "std-silent-1"
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    m = msg.get("method")
    rid = msg.get("id")
    if m == "initialize":
        send({"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": 1, "agentCapabilities": {"loadSession": True}}})
    elif m == "session/new":
        send({"jsonrpc": "2.0", "id": rid, "result": {"sessionId": sid}})
    elif m == "session/prompt":
        send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "partial "}}}})
        while True:
            time.sleep(5)
"#,
        );

        let store = Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;
        state
            .acp
            .set_turn_timeout_override(Some(Duration::from_millis(500)))
            .await;

        let agent_id = "agt_std_acp_silent";
        state
            .store
            .upsert_agent_session(make_acp_spec(agent_id, AgentRuntime::Agy))
            .unwrap();
        state.acp.ensure_session(&state, agent_id).await.expect("session");

        let err = tokio::time::timeout(
            Duration::from_secs(30),
            state.acp.run_prompt(&state, agent_id, "hang silently"),
        )
        .await
        .expect("run_prompt should not hang")
        .expect_err("truly silent StandardAcp child must still time out");
        assert!(
            err.contains("timed out") && err.contains("with no output"),
            "unexpected timeout error: {err}"
        );
        assert!(
            !state.acp.has_live_handle(agent_id).await,
            "stalled StandardAcp child must be recycled"
        );
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn idle_session_past_silence_window_does_not_insta_timeout_next_turn() {
        // Regression test: if a session sits idle longer than `silence_timeout` between Turn 1 and
        // Turn 2, Turn 2 must get a fresh silence window starting when Turn 2 is sent.
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-idle-gap-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        let mock_bin = write_exec_script(
            &tmp_dir,
            "mock-agy-idlegap",
            r#"#!/usr/bin/env python3
import sys, json, time

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

sid = "std-idle-1"
turn = 0
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    m = msg.get("method")
    rid = msg.get("id")
    if m == "initialize":
        send({"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": 1, "agentCapabilities": {"loadSession": True}}})
    elif m == "session/new":
        send({"jsonrpc": "2.0", "id": rid, "result": {"sessionId": sid}})
    elif m == "session/prompt":
        turn += 1
        # Pause briefly before first frame (> tick, < silence_timeout) to expose stale `last_frame_at`.
        time.sleep(0.18)
        send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f"reply-{turn}"}}}})
        send({"jsonrpc": "2.0", "id": rid, "result": {"stopReason": "end_turn"}})
"#,
        );

        let store = Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;
        state
            .acp
            .set_turn_timeout_override(Some(Duration::from_millis(500)))
            .await;

        let agent_id = "agt_std_acp_idlegap";
        state
            .store
            .upsert_agent_session(make_acp_spec(agent_id, AgentRuntime::Agy))
            .unwrap();
        state.acp.ensure_session(&state, agent_id).await.expect("session");

        let (t1, _) = state
            .acp
            .run_prompt(&state, agent_id, "first turn")
            .await
            .expect("turn 1 must succeed");
        assert!(t1.contains("reply-1"), "got {t1:?}");

        // Sit idle LONGER than the 500ms silence window before starting Turn 2.
        tokio::time::sleep(Duration::from_millis(700)).await;

        let (t2, _) = state
            .acp
            .run_prompt(&state, agent_id, "second turn after long idle")
            .await
            .expect("turn 2 after idle gap must not insta-timeout");
        assert!(t2.contains("reply-2"), "got {t2:?}");

        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn a_prompt_arriving_mid_turn_waits_instead_of_killing_the_running_turn() {
        // Observed live: typing while a turn was running killed that turn with
        // "Claude stream-json process exited mid-turn" — the child was healthy, but the second
        // prompt had replaced the first turn's completion waiter. Turns on one session must
        // serialise.
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-turnlock-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        // Answers each prompt with that prompt's own marker, after a pause wide enough for a
        // second prompt to land mid-turn.
        let mock_bin = write_exec_script(
            &tmp_dir,
            "mock-claude-slow",
            r#"#!/usr/bin/env python3
import sys, json, time

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

send({"type": "system", "subtype": "init", "session_id": "turnlock-1"})
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    if msg.get("type") != "user":
        continue
    text = "".join(
        b.get("text", "")
        for b in (msg.get("message") or {}).get("content", [])
        if isinstance(b, dict)
    )
    tag = "FIRST" if "first" in text else "SECOND"
    time.sleep(0.6)
    send({"type": "stream_event", "event": {"type": "message_start", "message": {"id": tag}}})
    send({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "answer for " + tag}}})
    send({"type": "result", "subtype": "success", "is_error": False, "result": ""})
"#,
        );

        let store = Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;

        let agent_id = "agt_acp_turnlock";
        state
            .store
            .upsert_agent_session(make_acp_spec(agent_id, AgentRuntime::Claude))
            .unwrap();
        // Spawn the child up front so both turns race the same live session.
        state.acp.ensure_session(&state, agent_id).await.expect("session");

        let s1 = state.clone();
        let first = tokio::spawn(async move { s1.acp.run_prompt(&s1, agent_id, "first prompt").await });
        tokio::time::sleep(Duration::from_millis(150)).await;
        let s2 = state.clone();
        let second = tokio::spawn(async move { s2.acp.run_prompt(&s2, agent_id, "second prompt").await });

        let r1 = tokio::time::timeout(Duration::from_secs(25), first)
            .await
            .expect("first turn must finish")
            .unwrap();
        let r2 = tokio::time::timeout(Duration::from_secs(25), second)
            .await
            .expect("second turn must finish")
            .unwrap();

        let (t1, _) = r1.expect("the running turn must NOT be killed by a prompt arriving mid-turn");
        let (t2, _) = r2.expect("the queued prompt must still run");
        assert!(t1.contains("FIRST"), "first turn got: {t1}");
        assert!(t2.contains("SECOND"), "second turn got: {t2}");

        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn each_assistant_message_in_a_turn_stays_its_own_transcript_message() {
        // A turn is narration, the tool calls it introduces, more narration, then the answer.
        // Folding all of it into one message buries the answer in working text and denies the
        // UI the structure it groups into a turn with a collapsible work log. The on-disk JSONL
        // keeps one record per assistant message; the live stream must match it.
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-msgsplit-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        let mock_bin = write_exec_script(
            &tmp_dir,
            "mock-claude-multimsg",
            r#"#!/usr/bin/env python3
import sys, json

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

sys.stdin.readline()
send({"type": "system", "subtype": "init", "session_id": "msgsplit-1"})
send({"type": "stream_event", "event": {"type": "message_start", "message": {"id": "m1"}}})
send({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Checking the config:"}}})
send({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "tu1", "name": "Bash", "input": {"command": "cat cfg"}}]}})
send({"type": "stream_event", "event": {"type": "message_start", "message": {"id": "m2"}}})
send({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Now the other file:"}}})
send({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "tu2", "name": "Read", "input": {"file_path": "x.rs"}}]}})
send({"type": "stream_event", "event": {"type": "message_start", "message": {"id": "m3"}}})
send({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "The answer is 42."}}})
send({"type": "result", "subtype": "success", "is_error": False, "result": ""})
"#,
        );

        let store = Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;

        let agent_id = "agt_acp_msgsplit";
        state
            .store
            .upsert_agent_session(make_acp_spec(agent_id, AgentRuntime::Claude))
            .unwrap();

        let _ = tokio::time::timeout(
            Duration::from_secs(20),
            state.acp.run_prompt(&state, agent_id, "do the thing"),
        )
        .await
        .expect("turn completed")
        .expect("prompt ok");

        let snap = state.acp.live_snapshot(agent_id).await.expect("snapshot");
        let assistants: Vec<_> = snap.messages.iter().filter(|m| m.role == "assistant").collect();
        assert_eq!(
            assistants.len(),
            3,
            "each assistant message must stay separate, got: {:?}",
            assistants.iter().map(|m| &m.text).collect::<Vec<_>>()
        );

        // Narration stays with the tool calls it introduced.
        assert_eq!(assistants[0].text, "Checking the config:");
        assert_eq!(assistants[0].tool_calls.len(), 1);
        assert_eq!(assistants[1].text, "Now the other file:");
        assert_eq!(assistants[1].tool_calls.len(), 1);

        // The answer stands alone, not buried behind the working text.
        assert_eq!(assistants[2].text, "The answer is 42.");
        assert!(assistants[2].tool_calls.is_empty());
        assert!(
            !assistants[2].text.contains("Checking the config"),
            "the final answer must not carry the working narration"
        );

        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn claude_stream_separates_text_blocks_across_tool_calls_and_messages() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-blocks-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        // One turn, two assistant messages either side of a tool call. Streamed naively the
        // prose runs together as "...first sentence.Second sentence...".
        let mock_bin = write_exec_script(
            &tmp_dir,
            "mock-claude-blocks",
            r#"#!/usr/bin/env python3
import sys, json

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    if msg.get("type") == "user":
        send({"type": "system", "subtype": "init", "session_id": "claude-blocks-1"})
        send({"type": "stream_event", "event": {"type": "message_start", "message": {"id": "m1"}}})
        send({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Checking the supervisor."}}})
        send({"type": "stream_event", "event": {"type": "message_start", "message": {"id": "m2"}}})
        send({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Confirmed the chain."}}})
        send({"type": "stream_event", "event": {"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "Third block."}}})
        send({"type": "result", "subtype": "success", "is_error": False, "result": ""})
"#,
        );

        let store = Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;

        let agent_id = "agt_acp_blocks";
        state
            .store
            .upsert_agent_session(make_acp_spec(agent_id, AgentRuntime::Claude))
            .unwrap();

        let (reply, _) = tokio::time::timeout(
            Duration::from_secs(20),
            state.acp.run_prompt(&state, agent_id, "go"),
        )
        .await
        .expect("turn completed")
        .expect("prompt ok");

        // `reply` is the LAST assistant message of the turn: each assistant message is its own
        // transcript message now, so narration does not get folded into the answer.
        assert_eq!(
            reply, "Confirmed the chain.\n\nThird block.",
            "blocks within one message are separated, and earlier messages are not merged in"
        );
        let snap = state.acp.live_snapshot(agent_id).await.expect("snapshot");
        let assistants: Vec<&str> = snap
            .messages
            .iter()
            .filter(|m| m.role == "assistant")
            .map(|m| m.text.as_str())
            .collect();
        assert_eq!(
            assistants,
            vec!["Checking the supervisor.", "Confirmed the chain.\n\nThird block."],
            "one transcript message per assistant message"
        );
        // The original point of this test: no sentence is ever glued to the previous period,
        // whether the blocks sit in one message or span two.
        assert!(
            !assistants.iter().any(|t| t.contains(".Confirmed") || t.contains(".Third")),
            "sentences must not be glued to the previous period: {assistants:?}"
        );

        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn standard_acp_declines_unsupported_client_requests_instead_of_hanging() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-unsupported-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        // The mock blocks on a reply to `fs/read_text_file`: if MetroDeck drops the request
        // (as it used to), this turn never completes and the test times out.
        let mock_bin = write_exec_script(
            &tmp_dir,
            "mock-acp-fs",
            r#"#!/usr/bin/env python3
import sys, json

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    m = msg.get("method")
    rid = msg.get("id")
    if m == "initialize":
        send({"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": 1}})
    elif m == "session/new":
        send({"jsonrpc": "2.0", "id": rid, "result": {"sessionId": "conv-unsupported-1"}})
    elif m == "session/prompt":
        sid = msg["params"]["sessionId"]
        send({"jsonrpc": "2.0", "id": 4242, "method": "fs/read_text_file", "params": {"path": "/etc/hostname"}})
        reply = json.loads(sys.stdin.readline())
        code = reply.get("error", {}).get("code")
        send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f"declined with {code}"}}}})
        send({"jsonrpc": "2.0", "id": rid, "result": {"stopReason": "end_turn"}})
"#,
        );

        let store = Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;

        let agent_id = "agt_acp_unsupported";
        state
            .store
            .upsert_agent_session(make_acp_spec(agent_id, AgentRuntime::Agy))
            .unwrap();

        let (reply, stop_reason) = tokio::time::timeout(
            Duration::from_secs(20),
            state.acp.run_prompt(&state, agent_id, "read a file"),
        )
        .await
        .expect("unanswered client request must not hang the turn")
        .expect("prompt completed");

        assert_eq!(stop_reason, "end_turn");
        assert_eq!(reply, "declined with -32601");

        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn claude_stream_json_declines_unsupported_control_requests() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-claude-control-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        let mock_bin = write_exec_script(
            &tmp_dir,
            "mock-claude-control",
            r#"#!/usr/bin/env python3
import sys, json

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    if msg.get("type") == "user":
        send({"type": "system", "subtype": "init", "session_id": "claude-control-1"})
        send({"type": "control_request", "request_id": "req_init", "request": {"subtype": "initialize", "hooks": {}}})
        reply = json.loads(sys.stdin.readline())
        subtype = reply.get("response", {}).get("subtype", "")
        send({"type": "stream_event", "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": f"control={subtype}"}}})
        send({"type": "result", "subtype": "success", "is_error": False, "result": f"control={subtype}"})
"#,
        );

        let store = Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;

        let agent_id = "agt_acp_claude_control";
        state
            .store
            .upsert_agent_session(make_acp_spec(agent_id, AgentRuntime::Claude))
            .unwrap();

        let (reply, _) = tokio::time::timeout(
            Duration::from_secs(20),
            state.acp.run_prompt(&state, agent_id, "hello"),
        )
        .await
        .expect("unanswered control_request must not hang the turn")
        .expect("prompt completed");

        assert_eq!(reply, "control=error");

        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn a_failed_turns_status_reaches_the_retained_transcript() {
        // Found by verifying the error path against the live daemon: chat reported `idle` while
        // SQLite said `error`. A failed turn kills the child, so by the time the turn runner
        // records the outcome there is no live handle left — only the retained transcript, which
        // `live_snapshot` serves from. If the decision does not reach it, chat and the sidebar
        // disagree about the same session.
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-retained-status-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        let mock_bin = write_exec_script(
            &tmp_dir,
            "mock-claude-dies-midreply",
            r#"#!/usr/bin/env python3
import sys, json

def send(obj):
    sys.stdout.write(json.dumps(obj) + "
")
    sys.stdout.flush()

sys.stdin.readline()
send({"type": "system", "subtype": "init", "session_id": "retained-status-1"})
send({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "partial"}}})
sys.exit(4)
"#,
        );

        let store = Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;

        let agent_id = "agt_retained_status";
        state
            .store
            .upsert_agent_session(make_acp_spec(agent_id, AgentRuntime::Claude))
            .unwrap();

        let _ = tokio::time::timeout(
            Duration::from_secs(20),
            state.acp.run_prompt(&state, agent_id, "go"),
        )
        .await
        .expect("turn settles")
        .expect_err("turn must fail");

        // The child is gone, so this is the retained transcript, not a live handle.
        assert!(
            !state.acp.has_live_handle(agent_id).await,
            "a dead child must not leave a live handle behind"
        );
        state
            .acp
            .set_live_status(agent_id, EntityStatus::Error)
            .await;
        let snap = state
            .acp
            .live_snapshot(agent_id)
            .await
            .expect("retained transcript should still be served");
        assert_eq!(
            snap.status,
            Some(EntityStatus::Error),
            "the turn runner's decision must reach the retained transcript, or chat and the \
             sidebar report different statuses for one session"
        );

        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn a_stream_cut_off_mid_reply_keeps_its_text_and_is_marked_incomplete() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-trunc-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        // Streams part of a reply, then dies without ever sending `result`. The partial text
        // must survive AND be visibly marked — otherwise a half-answer reads as a whole one.
        let mock_bin = write_exec_script(
            &tmp_dir,
            "mock-claude-cutoff",
            r#"#!/usr/bin/env python3
import sys, json

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

sys.stdin.readline()
send({"type": "system", "subtype": "init", "session_id": "claude-cutoff-1"})
send({"type": "stream_event", "event": {"type": "message_start", "message": {"id": "m1"}}})
send({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Here is half an ans"}}})
sys.stderr.write("upstream connection reset\n")
sys.stderr.flush()
sys.exit(7)
"#,
        );

        let store = Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;

        let agent_id = "agt_acp_cutoff";
        state
            .store
            .upsert_agent_session(make_acp_spec(agent_id, AgentRuntime::Claude))
            .unwrap();

        let state_prompt = state.clone();
        let turn = tokio::spawn(async move {
            state_prompt
                .acp
                .run_prompt(&state_prompt, agent_id, "explain something")
                .await
        });
        let err = tokio::time::timeout(Duration::from_secs(20), turn)
            .await
            .expect("a dead child must fail the turn promptly")
            .unwrap()
            .expect_err("turn must fail");
        assert!(err.contains("exit code 7"), "error should name the exit: {err}");

        let snap = state
            .acp
            .live_snapshot(agent_id)
            .await
            .expect("live transcript should survive the failure");
        let texts: Vec<String> = snap.messages.iter().map(|m| m.text.clone()).collect();
        assert!(
            texts.iter().any(|t| t.contains("Here is half an ans")),
            "partial reply must be kept, got: {texts:?}"
        );
        assert!(
            snap.messages
                .iter()
                .any(|m| m.role == "error" && m.text.contains("incomplete")),
            "a cut-off stream must be marked incomplete, got: {texts:?}"
        );

        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn acp_turn_failure_reports_exit_code_and_stderr_tail() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-stderr-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        let mock_bin = write_exec_script(
            &tmp_dir,
            "mock-claude-dies",
            r#"#!/usr/bin/env python3
import sys

sys.stdin.readline()
sys.stderr.write("FATAL: invalid API key\n")
sys.stderr.flush()
sys.exit(3)
"#,
        );

        let store = Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;

        let agent_id = "agt_acp_stderr";
        state
            .store
            .upsert_agent_session(make_acp_spec(agent_id, AgentRuntime::Claude))
            .unwrap();

        let err = tokio::time::timeout(
            Duration::from_secs(20),
            state.acp.run_prompt(&state, agent_id, "hello"),
        )
        .await
        .expect("a dead child must fail the turn promptly")
        .expect_err("turn must fail");

        assert!(
            err.contains("exit code 3"),
            "error should name the exit status: {err}"
        );
        assert!(
            err.contains("invalid API key"),
            "error should surface the stderr tail: {err}"
        );

        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn claude_stream_json_acp_streaming_and_control_permission_roundtrip() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-claude-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        let mock_bin = write_exec_script(
            &tmp_dir,
            "mock-claude",
            r#"#!/usr/bin/env python3
import sys, json

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    if msg.get("type") == "user":
        send({"type": "system", "subtype": "init", "session_id": "claude-sess-007"})
        send({"type": "stream_event", "event": {"type": "content_block_delta", "delta": {"type": "thinking_delta", "thinking": "Inspecting repo..."}}})
        send({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "tu_1", "name": "Bash", "input": {"command": "cargo test"}}]}})
        send({"type": "control_request", "request_id": "req_42", "request": {"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "cargo test"}}})
        ans = json.loads(sys.stdin.readline())
        behavior = ans["response"]["response"]["behavior"]
        send({"type": "stream_event", "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": f"Claude permission={behavior}"}}})
        send({"type": "result", "subtype": "success", "is_error": False, "result": f"Claude permission={behavior}"})
        break
"#,
        );

        let store = Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;

        let agent_id = "agt_acp_claude_1";
        state
            .store
            .upsert_agent_session(make_acp_spec(agent_id, AgentRuntime::Claude))
            .unwrap();

        let state_prompt = state.clone();
        let prompt_task = tokio::spawn(async move {
            state_prompt
                .acp
                .run_prompt(&state_prompt, agent_id, "Run tests")
                .await
        });

        let mut saw_prompt = None;
        for _ in 0..40 {
            if let Some(snap) = state.acp.live_snapshot(agent_id).await {
                if let Some(p) = snap.interactive_prompt {
                    saw_prompt = Some(p);
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let prompt_info = saw_prompt.expect("expected Claude control_request permission prompt");
        assert_eq!(prompt_info.tool_name.as_deref(), Some("Bash"));
        assert!(prompt_info.prompt_text.contains("cargo test"));
        assert!(state
            .acp
            .respond_permission(&state, agent_id, "allow", false)
            .await
            .unwrap());

        let (reply, subtype) = prompt_task.await.unwrap().expect("claude turn completed");
        assert_eq!(subtype, "success");
        assert_eq!(reply, "Claude permission=allow");
        assert_eq!(
            state
                .store
                .get_agent_session(agent_id)
                .unwrap()
                .conversation_id
                .as_deref(),
            Some("claude-sess-007")
        );

        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn codex_app_server_acp_streaming_and_approval_roundtrip() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-codex-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        let mock_bin = write_exec_script(
            &tmp_dir,
            "mock-codex",
            r#"#!/usr/bin/env python3
import sys, json

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    m = msg.get("method")
    rid = msg.get("id")
    if m == "initialize":
        send({"jsonrpc": "2.0", "id": rid, "result": {"userAgent": "codex-mock"}})
    elif m == "thread/start":
        send({"jsonrpc": "2.0", "id": rid, "result": {"thread": {"id": "codex-thread-99"}}})
    elif m == "turn/start":
        send({"jsonrpc": "2.0", "id": rid, "result": {"turn": {"id": "turn-1"}}})
        send({"jsonrpc": "2.0", "method": "item/reasoning/summaryTextDelta", "params": {"delta": "Planning patch..."}})
        send({"jsonrpc": "2.0", "method": "item/started", "params": {"item": {"id": "cmd-1", "type": "commandExecution", "command": "ls -la"}}})
        send({
            "jsonrpc": "2.0",
            "id": 777,
            "method": "item/commandExecution/requestApproval",
            "params": {"threadId": "codex-thread-99", "turnId": "turn-1", "itemId": "cmd-1", "command": "ls -la", "reason": "Inspect workspace"}
        })
        ans = json.loads(sys.stdin.readline())
        decision = ans["result"]["decision"]
        send({"jsonrpc": "2.0", "method": "item/agentMessage/delta", "params": {"delta": f"Codex decision={decision}"}})
        send({"jsonrpc": "2.0", "method": "turn/completed", "params": {"turn": {"id": "turn-1", "status": "completed"}}})
        break
"#,
        );

        let store = Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;

        let agent_id = "agt_acp_codex_1";
        state
            .store
            .upsert_agent_session(make_acp_spec(agent_id, AgentRuntime::Codex))
            .unwrap();

        let state_prompt = state.clone();
        let prompt_task = tokio::spawn(async move {
            state_prompt
                .acp
                .run_prompt(&state_prompt, agent_id, "List workspace")
                .await
        });

        let mut saw_prompt = None;
        for _ in 0..40 {
            if let Some(snap) = state.acp.live_snapshot(agent_id).await {
                if let Some(p) = snap.interactive_prompt {
                    saw_prompt = Some(p);
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let prompt_info = saw_prompt.expect("expected Codex command approval prompt");
        assert_eq!(prompt_info.tool_name.as_deref(), Some("Command"));
        assert!(prompt_info.prompt_text.contains("ls -la"));
        assert!(state
            .acp
            .respond_permission(&state, agent_id, "allow", false)
            .await
            .unwrap());

        let (reply, stop_reason) = prompt_task.await.unwrap().expect("codex turn completed");
        assert_eq!(stop_reason, "end_turn");
        assert_eq!(reply, "Codex decision=accept");
        assert_eq!(
            state
                .store
                .get_agent_session(agent_id)
                .unwrap()
                .conversation_id
                .as_deref(),
            Some("codex-thread-99")
        );

        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn claude_acp_spawn_config_uses_valid_permission_prompt_tool_flag_and_surfaces_stderr() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-claude-flags-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        let store = Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);

        // Non-YOLO Claude ACP uses `--permission-prompt-tool stdio`, NEVER unknown `--permission-prompts=host`,
        // AND passes `--mcp-config <path>` with a valid metrodeck MCP server config containing AE_MCP_TOKEN.
        let spec_std = make_acp_spec("agt_claude_std", AgentRuntime::Claude);
        let spawn_std = build_acp_spawn_config(&state, &spec_std, None).await.unwrap();
        assert!(!spawn_std.args.iter().any(|a| a.contains("--permission-prompts=")));
        assert!(spawn_std.args.windows(2).any(|w| w[0] == "--permission-prompt-tool" && w[1] == "stdio"));
        assert!(spawn_std.env_map.contains_key("AE_MCP_TOKEN"));
        let mcp_cfg_arg = spawn_std
            .args
            .windows(2)
            .find(|w| w[0] == "--mcp-config")
            .map(|w| w[1].clone())
            .expect("Claude ACP must pass --mcp-config so MetroDeck MCP server connects");
        let mcp_json: Value = serde_json::from_str(
            &std::fs::read_to_string(&mcp_cfg_arg).expect("read generated claude mcp config"),
        )
        .expect("parse claude mcp config json");
        let md_mcp = &mcp_json["mcpServers"]["metrodeck"];
        assert_eq!(md_mcp["args"], json!(["--mcp"]));
        assert_eq!(md_mcp["env"]["AE_AGENT_ID"], json!("agt_claude_std"));
        assert!(
            md_mcp["env"]["AE_MCP_TOKEN"]
                .as_str()
                .map(|s| !s.is_empty())
                .unwrap_or(false),
            "Claude ACP --mcp-config must include a signed AE_MCP_TOKEN"
        );

        // Reasoning effort reaches the child, matching the tmux launcher. Without this an ACP
        // session silently ignored the configured level.
        let mut spec_effort = make_acp_spec("agt_claude_effort", AgentRuntime::Claude);
        spec_effort.effort = Some("high".into());
        let spawn_effort = build_acp_spawn_config(&state, &spec_effort, None).await.unwrap();
        assert!(
            spawn_effort
                .args
                .windows(2)
                .any(|w| w[0] == "--effort" && w[1] == "high"),
            "Claude ACP must pass the configured effort: {:?}",
            spawn_effort.args
        );

        // Blank or unset effort must not produce a dangling flag.
        assert!(
            !spawn_std.args.iter().any(|a| a == "--effort"),
            "unset effort must not be passed at all"
        );
        let mut spec_blank = make_acp_spec("agt_claude_blank_effort", AgentRuntime::Claude);
        spec_blank.effort = Some("   ".into());
        let spawn_blank = build_acp_spawn_config(&state, &spec_blank, None).await.unwrap();
        assert!(
            !spawn_blank.args.iter().any(|a| a == "--effort"),
            "whitespace-only effort must be ignored, not passed as an empty value"
        );

        // Standard ACP (AGY) mcpServers payload includes metrodeck with --mcp and AE_MCP_TOKEN
        let agy_spec = make_acp_spec("agt_agy_mcp", AgentRuntime::Agy);
        let acp_mcp = crate::tmux::build_acp_mcp_servers_param(&state, &agy_spec);
        let servers = acp_mcp.as_array().expect("mcpServers array");
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0]["name"], json!("metrodeck"));
        assert_eq!(servers[0]["args"], json!(["--mcp"]));
        assert!(servers[0]["env"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["name"] == "AE_MCP_TOKEN" && !e["value"].as_str().unwrap_or("").is_empty()));

        // YOLO Claude ACP uses `--dangerously-skip-permissions` without `--permission-prompt-tool`
        let mut spec_yolo = make_acp_spec("agt_claude_yolo", AgentRuntime::Claude);
        spec_yolo.yolo = true;
        let spawn_yolo = build_acp_spawn_config(&state, &spec_yolo, None).await.unwrap();
        assert!(spawn_yolo.args.iter().any(|a| a == "--dangerously-skip-permissions"));
        assert!(!spawn_yolo.args.iter().any(|a| a == "--permission-prompt-tool"));
        assert!(!spawn_yolo.args.iter().any(|a| a.contains("--permission-prompts=")));

        // Failing child stderr is surfaced instead of bare "ACP stdio stream closed"
        let failing_bin = write_exec_script(
            &tmp_dir,
            "mock-fail-claude",
            "#!/usr/bin/env bash\necho 'error: simulated bad cli flag' >&2\nexit 1\n",
        );
        state
            .acp
            .set_bin_override(Some(failing_bin.to_string_lossy().into_owned()))
            .await;
        state.store.upsert_agent_session(spec_yolo.clone()).unwrap();
        let err = state
            .acp
            .run_prompt(&state, &spec_yolo.entity_id, "hello")
            .await
            .unwrap_err();
        assert!(
            err.contains("simulated bad cli flag"),
            "expected stderr details in ACP error, got: {err}"
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn claude_acp_turn_timeout_recycles_stuck_child_so_next_prompt_succeeds() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-timeout-recycle-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let marker_file = tmp_dir.join("first_run_pid.txt");
        let mock_script = format!(
            r#"#!/usr/bin/env python3
import json, os, sys, time

marker = {marker:?}
sid = "11111111-2222-3333-4444-555555555555"
first_run = not os.path.exists(marker)
if first_run:
    with open(marker, "w") as f:
        f.write(str(os.getpid()))

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    if msg.get("type") == "user":
        print(json.dumps({{"type": "system", "subtype": "init", "session_id": sid}}), flush=True)
        if first_run:
            # Simulate a deadlocked tool/MCP call that never completes this turn
            time.sleep(60)
        else:
            print(json.dumps({{"type": "result", "subtype": "success", "is_error": False, "result": "Recovered after recycle"}}), flush=True)
"#,
            marker = marker_file.to_string_lossy()
        );
        let mock_bin = write_exec_script(&tmp_dir, "mock-claude-timeout", &mock_script);

        let store = Store::open_in_memory().unwrap();
        let cfg = crate::AppConfig {
            credentials_dir: tmp_dir.join("creds"),
            workspaces_dir: tmp_dir.join("ws"),
            ..Default::default()
        };
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;
        state
            .acp
            .set_turn_timeout_override(Some(Duration::from_millis(300)))
            .await;

        let spec = make_acp_spec("agt_claude_timeout", AgentRuntime::Claude);
        state.store.upsert_agent_session(spec.clone()).unwrap();

        // Turn 1 hangs past timeout -> must fail with timeout AND recycle the stuck child
        let err = state
            .acp
            .run_prompt(&state, &spec.entity_id, "first prompt")
            .await
            .unwrap_err();
        assert!(
            err.contains("timed out"),
            "expected timeout error on first turn, got: {err}"
        );
        assert!(
            !state.acp.has_live_handle(&spec.entity_id).await,
            "timed-out ACP handle must be evicted from AcpManager.sessions"
        );
        // The transcript deliberately outlives the child so the failure stays visible, so
        // `live_snapshot` is no longer a proxy for eviction — check the handle directly.
        assert!(
            state
                .acp
                .live_snapshot(&spec.entity_id)
                .await
                .is_some_and(|s| s.interactive_prompt.is_none()),
            "retained transcript should survive the recycle, with no answerable prompt left"
        );

        // Turn 2 must spawn a fresh child and complete cleanly instead of queuing into the deadlocked process
        let (reply, stop) = state
            .acp
            .run_prompt(&state, &spec.entity_id, "second prompt")
            .await
            .expect("second turn should recover in a fresh ACP child");
        assert_eq!(reply, "Recovered after recycle");
        assert_eq!(stop, "success");

        state.acp.close_session(&spec.entity_id).await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn parse_prompt_with_images_enforces_containment_symlinks_magic_and_size_cap() {
        let tmp = std::env::temp_dir().join(format!(
            "ae-acp-img-sec-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let ws = tmp.join("workspaces");
        let creds = tmp.join("credentials");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&creds).unwrap();
        let cfg = crate::state::AppConfig {
            credentials_dir: creds.clone(),
            workspaces_dir: ws.clone(),
            db_path: tmp.join("test.db"),
            ..Default::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        // 1. Valid PNG inside uploads_root_dir succeeds
        let uploads_agent = crate::routes::api::uploads_root_dir(&state).join("agt-1");
        std::fs::create_dir_all(&uploads_agent).unwrap();
        let valid_png = uploads_agent.join("screenshot.png");
        let png_bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDRfake";
        std::fs::write(&valid_png, png_bytes).unwrap();
        let parsed = parse_prompt_with_images(
            &state,
            "agt-1",
            &format!("Look at this\n[attached image: {}]", valid_png.display()),
        );
        assert_eq!(parsed.image_entries.len(), 1);
        assert_eq!(parsed.image_entries[0].1, "image/png");

        // 1b. Security (SRV-R5-L1): Another agent ("agt-2") MUST NOT be able to read agt-1's uploads
        let parsed_cross_agent = parse_prompt_with_images(
            &state,
            "agt-2",
            &format!("[attached image: {}]", valid_png.display()),
        );
        assert!(
            parsed_cross_agent.image_entries.is_empty(),
            "cross-agent upload read must be blocked"
        );

        // 2. Valid JPEG inside AGY `.user_uploaded` under credentials_dir succeeds
        let agy_dir = creds.join("int_agy").join("home").join(".user_uploaded");
        std::fs::create_dir_all(&agy_dir).unwrap();
        let valid_jpg = agy_dir.join("uploaded_media_1.jpg");
        std::fs::write(&valid_jpg, &[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10]).unwrap();
        let parsed_agy = parse_prompt_with_images(
            &state,
            "agt-1",
            &format!("[attached image: {}]", valid_jpg.display()),
        );
        assert_eq!(parsed_agy.image_entries.len(), 1);
        assert_eq!(parsed_agy.image_entries[0].1, "image/jpeg");

        // 3. Outside file (e.g. arbitrary secret disguised with .png extension and PNG magic) is rejected
        let outside_png = tmp.join("outside.png");
        std::fs::write(&outside_png, png_bytes).unwrap();
        let parsed_out = parse_prompt_with_images(
            &state,
            "agt-1",
            &format!("[attached image: {}]", outside_png.display()),
        );
        assert!(parsed_out.image_entries.is_empty());

        // 4. File inside uploads with bad magic bytes (e.g. plaintext masquerading as .png) is rejected
        let fake_png = uploads_agent.join("secret.png");
        std::fs::write(&fake_png, b"NOT_A_PNG_SECRET_TOKEN").unwrap();
        let parsed_fake = parse_prompt_with_images(
            &state,
            "agt-1",
            &format!("[attached image: {}]", fake_png.display()),
        );
        assert!(parsed_fake.image_entries.is_empty());

        // 5. Substring `.user_uploaded` in filename outside `.user_uploaded/` dir under credentials is rejected
        let fake_agy = creds.join("foo.user_uploaded.png");
        std::fs::write(&fake_agy, png_bytes).unwrap();
        let parsed_sub = parse_prompt_with_images(
            &state,
            "agt-1",
            &format!("[attached image: {}]", fake_agy.display()),
        );
        assert!(parsed_sub.image_entries.is_empty());

        // 6. Symlink inside uploads pointing to outside file is rejected
        #[cfg(unix)]
        {
            let link_path = uploads_agent.join("link.png");
            std::os::unix::fs::symlink(&outside_png, &link_path).unwrap();
            let parsed_link = parse_prompt_with_images(
                &state,
                "agt-1",
                &format!("[attached image: {}]", link_path.display()),
            );
            assert!(parsed_link.image_entries.is_empty());
        }

        // 7. Oversized (> 15 MiB) PNG is rejected
        let big_png = uploads_agent.join("huge.png");
        let mut big = Vec::with_capacity((MAX_ATTACHED_IMAGE_BYTES as usize) + 16);
        big.extend_from_slice(png_bytes);
        big.resize((MAX_ATTACHED_IMAGE_BYTES as usize) + 1, 0u8);
        std::fs::write(&big_png, &big).unwrap();
        let parsed_big = parse_prompt_with_images(
            &state,
            "agt-1",
            &format!("[attached image: {}]", big_png.display()),
        );
        assert!(parsed_big.image_entries.is_empty());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn wraps_acp_command_for_wsl_with_path_translation_and_wslenv() {
        let mut env_map = BTreeMap::from([
            ("PATH".to_string(), r"C:\Windows\System32;C:\Users\dev\.local\bin".to_string()),
            ("HOME".to_string(), r"C:\Users\dev".to_string()),
            ("AE_DAEMON_URL".to_string(), "http://127.0.0.1:8420".to_string()),
            ("AE_AGENT_ID".to_string(), "agt-wsl-1".to_string()),
            ("CLAUDE_CONFIG_DIR".to_string(), r"C:\Users\dev\.metrodeck\creds\claude".to_string()),
        ]);
        let (bin, args) = wrap_acp_command_for_wsl(
            "claude",
            vec!["--print".into(), "--output-format=stream-json".into()],
            Some(r"M:\Development\home\metrodeck"),
            Some("Ubuntu"),
            &mut env_map,
        );
        assert!(
            bin.ends_with("wsl.exe"),
            "expected wsl.exe wrapper binary, got {bin}"
        );
        assert_eq!(args[0], "-d");
        assert_eq!(args[1], "Ubuntu");
        assert_eq!(args[2], "--cd");
        assert_eq!(args[3], "/mnt/m/Development/home/metrodeck");
        assert_eq!(args[4], "--exec");
        assert_eq!(args[5], "sh");
        assert_eq!(args[6], "-lc");
        assert!(args[7].contains("exec \"$@\""));
        assert_eq!(args[8], "_");
        assert_eq!(args[9], "claude");
        assert_eq!(args[10], "--print");
        assert!(!env_map.contains_key("PATH"));
        assert!(!env_map.contains_key("HOME"));
        let wslenv = env_map.get("WSLENV").expect("WSLENV should be set");
        assert_eq!(wslenv.contains("CLAUDE_CONFIG_DIR/p/u"), true);
        assert!(wslenv.contains("AE_AGENT_ID/u"));
    }

    #[test]
    fn claude_conversation_exists_on_disk_supports_host_home_fallback() {
        let tmp = std::env::temp_dir().join(format!("mdt-claude-home-{}", uuid::Uuid::new_v4()));
        let cid = "11111111-2222-3333-4444-555555555555";
        let proj = tmp.join(".claude").join("projects").join("demo");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join(format!("{cid}.jsonl")), "{}\n").unwrap();

        let mut env_with_home = BTreeMap::new();
        env_with_home.insert("HOME".into(), tmp.to_string_lossy().into_owned());
        assert!(
            claude_conversation_exists_on_disk(&env_with_home, cid, false),
            "should find conversation under HOME/.claude when CLAUDE_CONFIG_DIR is unset"
        );
        assert!(
            claude_conversation_exists_on_disk(&env_with_home, cid, true),
            "host-native mode should also find existing conversation under HOME/.claude"
        );
        assert!(!claude_conversation_exists_on_disk(
            &env_with_home,
            "99999999-9999-9999-9999-999999999999",
            true
        ));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn acp_trajectory_not_found_error_recycles_handle_and_recovers_on_next_turn() {
        let tmp = std::env::temp_dir().join(format!("mdt-acp-traj-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("test.db");
        let store = Store::open(&db_path).unwrap();
        let mut cfg = crate::AppConfig::default();
        cfg.db_path = db_path;
        cfg.credentials_dir = tmp.join("creds");
        cfg.enable_local_agent_exec = false;
        let state = AppState::new(cfg, store);

        // Mock ACP child that lazily accepts `session/load` for a dead trajectory ID, then fails
        // `session/prompt` with `not_found: trajectory not found` — and succeeds once MetroDeck
        // recycles the handle and starts a fresh `session/new`.
        let mock = write_exec_script(
            &tmp,
            "mock_acp_traj.py",
            r#"#!/usr/bin/env python3
import sys, json
cur_sid = None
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
        cur_sid = msg["params"]["sessionId"]
        print(json.dumps({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": cur_sid}}), flush=True)
    elif m == "session/new":
        cur_sid = "fresh-traj-999"
        print(json.dumps({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": cur_sid}}), flush=True)
    elif m == "session/prompt":
        sid = msg["params"]["sessionId"]
        if sid == "dead-traj-123":
            print(json.dumps({"jsonrpc": "2.0", "id": mid, "error": {"code": -32000, "message": "not_found: trajectory not found: dead-traj-123"}}), flush=True)
        else:
            print(json.dumps({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Recovered cleanly"}}}}), flush=True)
            print(json.dumps({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}}), flush=True)
"#,
        );
        state
            .acp
            .set_bin_override(Some(mock.to_string_lossy().into_owned()))
            .await;

        let agent_id = "agt-traj-recover";
        let mut spec = make_acp_spec(agent_id, AgentRuntime::Agy);
        spec.conversation_id = Some("dead-traj-123".into());
        state.store.upsert_agent_session(spec).unwrap();

        // Turn 1 hits `trajectory not found` -> must fail AND recycle the dead handle
        let err = state
            .acp
            .run_prompt(&state, agent_id, "hello")
            .await
            .expect_err("first turn against dead trajectory should return error");
        assert!(
            err.contains("trajectory not found"),
            "unexpected error: {err}"
        );
        assert!(
            !state.acp.has_live_handle(agent_id).await,
            "failed ACP child must be recycled instead of staying wedged"
        );

        // Retained transcript preserves the error message so the user sees what happened
        let snap = state
            .acp
            .live_snapshot(agent_id)
            .await
            .expect("retained transcript should survive recycle");
        assert!(
            snap.messages
                .iter()
                .any(|m| m.role == "error" && m.text.contains("trajectory not found")),
            "error message should remain in retained transcript"
        );

        // Turn 2 skips the known-stale `dead-traj-123`, opens `session/new`, and succeeds!
        let (reply, reason) = state
            .acp
            .run_prompt(&state, agent_id, "try again")
            .await
            .expect("second turn must recover automatically in a fresh ACP session");
        assert_eq!(reason, "end_turn");
        assert_eq!(reply, "Recovered cleanly");
        assert_eq!(
            state
                .store
                .get_agent_session(agent_id)
                .unwrap()
                .conversation_id
                .as_deref(),
            Some("fresh-traj-999")
        );

        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn ensure_session_recovers_with_fresh_child_when_session_load_crashes_child() {
        let tmp = std::env::temp_dir().join(format!("mdt-acp-load-crash-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("test.db");
        let store = Store::open(&db_path).unwrap();
        let mut cfg = crate::AppConfig::default();
        cfg.db_path = db_path;
        cfg.credentials_dir = tmp.join("creds");
        cfg.enable_local_agent_exec = false;
        let state = AppState::new(cfg, store);

        // Mock ACP child that immediately crashes/exits when asked to `session/load` a poisoned
        // trajectory ID, but succeeds cleanly when a fresh child calls `session/new`.
        let mock = write_exec_script(
            &tmp,
            "mock_acp_load_crash.py",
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
        sys.stderr.write("fatal: poisoned trajectory db\n")
        sys.stderr.flush()
        sys.exit(1)
    elif m == "session/new":
        print(json.dumps({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "recovered-fresh-777"}}), flush=True)
"#,
        );
        state
            .acp
            .set_bin_override(Some(mock.to_string_lossy().into_owned()))
            .await;

        let agent_id = "agt-load-crash";
        let mut spec = make_acp_spec(agent_id, AgentRuntime::Agy);
        spec.conversation_id = Some("poisoned-cid-001".into());
        spec.status = EntityStatus::Error;
        state.store.upsert_agent_session(spec).unwrap();

        let handle = state
            .acp
            .ensure_session(&state, agent_id)
            .await
            .expect("ensure_session must spawn a fresh child with session/new when session/load crashes the child");
        assert_eq!(handle.session_id.read().await.as_str(), "recovered-fresh-777");
        assert_eq!(
            state
                .store
                .get_agent_session(agent_id)
                .unwrap()
                .conversation_id
                .as_deref(),
            Some("recovered-fresh-777")
        );

        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parse_prompt_with_images_matches_case_insensitive_marker_and_emits_media_urls() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-acp-img-case-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let ws = tmp.join("workspaces");
        let creds = tmp.join("credentials");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&creds).unwrap();
        let cfg = crate::state::AppConfig {
            credentials_dir: creds,
            workspaces_dir: ws,
            db_path: tmp.join("test.db"),
            ..Default::default()
        };
        let state = AppState::new(cfg, Store::open_in_memory().unwrap());

        let uploads_agent = crate::routes::api::uploads_root_dir(&state).join("agt-case-1");
        std::fs::create_dir_all(&uploads_agent).unwrap();
        let valid_png = uploads_agent.join("diagram.png");
        let png_bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDRfake";
        std::fs::write(&valid_png, png_bytes).unwrap();
        let canon = std::fs::canonicalize(&valid_png).unwrap();

        for marker in [
            format!("Check this\n[Attached image: {}]", valid_png.display()),
            format!("Check this\n[attached image: {}]", valid_png.display()),
            format!("Check this\n[ATTACHED IMAGE: {}]", valid_png.display()),
        ] {
            let parsed = parse_prompt_with_images(&state, "agt-case-1", &marker);
            assert_eq!(parsed.clean_text, "Check this");
            assert_eq!(parsed.image_entries.len(), 1);
            assert_eq!(parsed.image_entries[0].0, canon.to_string_lossy());
            assert_eq!(parsed.image_paths.len(), 1);
            assert!(
                parsed.image_paths[0].starts_with("/api/v1/agents/agt-case-1/media?path="),
                "expected media API URL, got {}",
                parsed.image_paths[0]
            );
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn session_load_suppresses_replayed_session_updates() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-acp-load-replay-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("test.db");
        let store = Store::open(&db_path).unwrap();
        let mut cfg = crate::AppConfig::default();
        cfg.db_path = db_path;
        cfg.credentials_dir = tmp.join("creds");
        cfg.enable_local_agent_exec = false;
        let state = AppState::new(cfg, store);

        let mock = write_exec_script(
            &tmp,
            "mock_acp_load_replay.py",
            r#"#!/usr/bin/env python3
import sys, json, time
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
        sid = msg["params"]["sessionId"]
        # Replay historical update BEFORE answering session/load
        print(json.dumps({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "HISTORICAL REPLAY"}}}}), flush=True)
        time.sleep(0.05)
        print(json.dumps({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": sid}}), flush=True)
    elif m == "session/prompt":
        sid = msg["params"]["sessionId"]
        print(json.dumps({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "FRESH LIVE REPLY"}}}}), flush=True)
        print(json.dumps({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}}), flush=True)
"#,
        );
        state
            .acp
            .set_bin_override(Some(mock.to_string_lossy().into_owned()))
            .await;

        let agent_id = "agt-load-replay";
        let mut spec = make_acp_spec(agent_id, AgentRuntime::Agy);
        spec.conversation_id = Some("existing-cid-1".into());
        state.store.upsert_agent_session(spec).unwrap();

        let _ = state
            .acp
            .ensure_session(&state, agent_id)
            .await
            .expect("session/load succeeds");
        tokio::time::sleep(Duration::from_millis(40)).await;
        let snap_after_load = state.acp.live_snapshot(agent_id).await.expect("snapshot");
        assert!(
            snap_after_load
                .messages
                .iter()
                .all(|m| !m.text.contains("HISTORICAL REPLAY")),
            "replayed session/load updates must be ignored, got {:?}",
            snap_after_load.messages
        );

        let (reply, reason) = state
            .acp
            .run_prompt_with_command_id(&state, agent_id, "new question", Some("cmd-live-1"))
            .await
            .expect("prompt succeeds after load");
        assert_eq!(reason, "end_turn");
        assert_eq!(reply, "FRESH LIVE REPLY");

        let snap = state.acp.live_snapshot(agent_id).await.expect("snapshot");
        let user_msg = snap
            .messages
            .iter()
            .find(|m| m.role == "user" && m.text == "new question")
            .expect("user message present");
        assert_eq!(user_msg.command_id.as_deref(), Some("cmd-live-1"));
        assert!(
            snap.messages
                .iter()
                .all(|m| !m.text.contains("HISTORICAL REPLAY")),
            "historical replay must never appear in live messages"
        );

        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn concurrent_turn_serializes_across_recycle_and_clears_retained_on_session_new() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-acp-recycle-serial-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("test.db");
        let store = Store::open(&db_path).unwrap();
        let mut cfg = crate::AppConfig::default();
        cfg.db_path = db_path;
        cfg.credentials_dir = tmp.join("creds");
        cfg.enable_local_agent_exec = false;
        let state = AppState::new(cfg, store);

        let mock = write_exec_script(
            &tmp,
            "mock_acp_recycle_serial.py",
            r#"#!/usr/bin/env python3
import sys, json, time
cur_sid = None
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
        cur_sid = msg["params"]["sessionId"]
        print(json.dumps({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": cur_sid}}), flush=True)
    elif m == "session/new":
        cur_sid = "brand-new-sid-2"
        print(json.dumps({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": cur_sid}}), flush=True)
    elif m == "session/prompt":
        sid = msg["params"]["sessionId"]
        if sid == "stale-sid-1":
            time.sleep(0.25)
            print(json.dumps({"jsonrpc": "2.0", "id": mid, "error": {"code": -32000, "message": "not_found: trajectory not found: stale-sid-1"}}), flush=True)
        else:
            print(json.dumps({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Clean reply on fresh child"}}}}), flush=True)
            print(json.dumps({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}}), flush=True)
"#,
        );
        state
            .acp
            .set_bin_override(Some(mock.to_string_lossy().into_owned()))
            .await;

        let agent_id = "agt-recycle-serial";
        let mut spec = make_acp_spec(agent_id, AgentRuntime::Agy);
        spec.conversation_id = Some("stale-sid-1".into());
        state.store.upsert_agent_session(spec).unwrap();

        let s1 = state.clone();
        let t1 = tokio::spawn(async move {
            s1.acp
                .run_prompt_with_command_id(&s1, agent_id, "turn 1 fails", Some("cmd-t1"))
                .await
        });
        tokio::time::sleep(Duration::from_millis(60)).await;
        let s2 = state.clone();
        let t2 = tokio::spawn(async move {
            s2.acp
                .run_prompt_with_command_id(&s2, agent_id, "turn 2 succeeds", Some("cmd-t2"))
                .await
        });

        let r1 = t1.await.unwrap();
        assert!(r1.is_err(), "turn 1 must fail against stale trajectory");
        let (reply2, reason2) = t2
            .await
            .unwrap()
            .expect("turn 2 must wait for recycle, open session/new, and succeed");
        assert_eq!(reason2, "end_turn");
        assert_eq!(reply2, "Clean reply on fresh child");

        let snap = state.acp.live_snapshot(agent_id).await.expect("snapshot");
        assert!(
            snap.messages.iter().all(|m| m.role != "error"),
            "fresh session/new must clear stale retained errors; got {:?}",
            snap.messages
        );
        let u2 = snap
            .messages
            .iter()
            .find(|m| m.role == "user" && m.text == "turn 2 succeeds")
            .expect("turn 2 user message present");
        assert_eq!(u2.command_id.as_deref(), Some("cmd-t2"));

        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn claude_multistep_tool_then_answer_does_not_duplicate_result_text() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-claude-multistep-dedup-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        let mock_bin = write_exec_script(
            &tmp_dir,
            "mock-claude-multistep-dedup",
            r#"#!/usr/bin/env python3
import sys, json

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

sys.stdin.readline()
send({"type": "system", "subtype": "init", "session_id": "multistep-dedup-1"})
# Step 1: assistant emits ONLY tool_use (empty text!)
send({"type": "stream_event", "event": {"type": "message_start", "message": {"id": "m1"}}})
send({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "tu-1", "name": "Read", "input": {"file_path": "Cargo.toml"}}]}})
send({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "tu-1", "content": "ok"}]}})
# Step 2: new assistant message streams the final answer
send({"type": "stream_event", "event": {"type": "message_start", "message": {"id": "m2"}}})
send({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Here is the single final answer."}}})
# Delayed/whitespace-padded duplicate assistant frame should also be ignored
send({"type": "assistant", "message": {"content": [{"type": "text", "text": "  Here is the single final answer.\n"}]}})
# Result frame repeats the final answer text (standard Claude CLI stream-json behaviour)
send({"type": "result", "subtype": "success", "is_error": False, "result": "Here is the single final answer."})
"#,
        );

        let store = Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;

        let agent_id = "agt_claude_multistep_dedup";
        state
            .store
            .upsert_agent_session(make_acp_spec(agent_id, AgentRuntime::Claude))
            .unwrap();

        let (reply, subtype) = state
            .acp
            .run_prompt(&state, agent_id, "Read Cargo.toml and summarize")
            .await
            .expect("multistep turn succeeds");
        assert_eq!(subtype, "success");
        assert_eq!(reply, "Here is the single final answer.");

        let snap = state.acp.live_snapshot(agent_id).await.expect("snapshot");
        let answer_msgs: Vec<&TranscriptMessage> = snap
            .messages
            .iter()
            .filter(|m| m.role == "assistant" && m.text.contains("Here is the single final answer."))
            .collect();
        assert_eq!(
            answer_msgs.len(),
            1,
            "final answer must appear EXACTLY ONCE across live.messages (not backfilled into step-1 tool_use message); got {:?}",
            snap.messages
        );
        let tool_msg = snap
            .messages
            .iter()
            .find(|m| m.role == "assistant" && !m.tool_calls.is_empty())
            .expect("step-1 tool_use message must remain present");
        assert!(
            tool_msg.text.trim().is_empty(),
            "step-1 tool_use message must NOT have final answer copied into it; got {:?}",
            tool_msg.text
        );

        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn cancel_turn_skips_stray_cancel_when_idle_and_keeps_child_alive_on_graceful_cancel() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-cancel-subagents-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        let cancel_log = tmp_dir.join("cancels.log");
        let mock_bin = write_exec_script(
            &tmp_dir,
            "mock-agy-cancel",
            &format!(
                r#"#!/usr/bin/env python3
import sys, json

cancel_log = {cancel_log:?}
pending_prompt_id = None

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    m = msg.get("method")
    rid = msg.get("id")
    if m == "initialize":
        send({{"jsonrpc": "2.0", "id": rid, "result": {{"protocolVersion": 1}}}})
    elif m == "session/new":
        send({{"jsonrpc": "2.0", "id": rid, "result": {{"sessionId": "conv-cancel-1"}}}})
    elif m == "session/prompt":
        prompt_text = msg["params"]["prompt"][0].get("text", "")
        if "hold" in prompt_text:
            pending_prompt_id = rid
            send({{"jsonrpc": "2.0", "method": "session/update", "params": {{"sessionId": "conv-cancel-1", "update": {{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": "Working..."}}}}}}}})
        else:
            send({{"jsonrpc": "2.0", "method": "session/update", "params": {{"sessionId": "conv-cancel-1", "update": {{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": "Done: " + prompt_text}}}}}}}})
            send({{"jsonrpc": "2.0", "id": rid, "result": {{"stopReason": "end_turn"}}}})
    elif m == "session/cancel":
        with open(cancel_log, "a") as f:
            f.write("cancel\n")
        if pending_prompt_id is not None:
            send({{"jsonrpc": "2.0", "id": pending_prompt_id, "error": {{"code": -32800, "message": "Request cancelled"}}}})
            pending_prompt_id = None
"#,
                cancel_log = cancel_log.to_string_lossy()
            ),
        );

        let store = Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;
        let agent_id = "agt_acp_cancel_preserve";
        state
            .store
            .upsert_agent_session(make_acp_spec(agent_id, AgentRuntime::Agy))
            .unwrap();

        // 1. Complete a normal turn -> parent is now idle (e.g. WaitingOnSubagents).
        let (reply1, stop1) = state
            .acp
            .run_prompt(&state, agent_id, "spawn subagents")
            .await
            .expect("turn 1");
        assert_eq!(stop1, "end_turn");
        assert!(reply1.contains("Done: spawn subagents"));
        assert!(
            !state.acp.has_active_turn(agent_id).await,
            "idle parent must report has_active_turn == false"
        );
        let pid_before = state.acp.child_pid(agent_id).await.expect("live child pid");

        // Calling cancel_turn while idle must be a no-op and emit ZERO `session/cancel` frames.
        let cancelled_idle = state
            .acp
            .cancel_turn(&state, agent_id)
            .await
            .expect("idle cancel");
        assert!(!cancelled_idle, "idle cancel_turn must return Ok(false)");
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(
            !cancel_log.exists(),
            "idle cancel_turn must NOT send stray session/cancel that kills subagents"
        );
        assert_eq!(state.acp.child_pid(agent_id).await, Some(pid_before));

        // 2. Start a held turn, then cancel it cleanly via JSON-RPC -32800 -> child must stay alive!
        let state_bg = state.clone();
        let held_task = tokio::spawn(async move {
            state_bg.acp.run_prompt(&state_bg, agent_id, "hold turn").await
        });
        for _ in 0..60 {
            if state.acp.has_active_turn(agent_id).await {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(state.acp.has_active_turn(agent_id).await);

        let cancelled_live = state
            .acp
            .cancel_turn(&state, agent_id)
            .await
            .expect("live cancel");
        assert!(cancelled_live, "active cancel_turn must return Ok(true)");

        let (_, stop_cancelled) = held_task
            .await
            .expect("join held_task")
            .expect("graceful -32800 cancel must resolve as Ok(cancelled), not fatal Err");
        assert_eq!(stop_cancelled, "cancelled");
        assert_eq!(
            state.acp.child_pid(agent_id).await,
            Some(pid_before),
            "graceful cancel must NOT kill/recycle the ACP child process or its subagents"
        );

        // 3. Subsequent turn succeeds on the exact same ACP child PID.
        let (reply2, stop2) = state
            .acp
            .run_prompt(&state, agent_id, "follow up")
            .await
            .expect("turn 2 after cancel");
        assert_eq!(stop2, "end_turn");
        assert!(reply2.contains("Done: follow up"));
        assert_eq!(state.acp.child_pid(agent_id).await, Some(pid_before));

        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn set_session_model_updates_live_standard_acp_without_restarting_child() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "ae-acp-set-model-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let model_log = tmp_dir.join("models.log");
        let mock_bin = write_exec_script(
            &tmp_dir,
            "mock_acp_model.py",
            &format!(
                r#"#!/usr/bin/env python3
import json, sys

model_log = {model_log:?}

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    m = msg.get("method")
    rid = msg.get("id")
    if m == "initialize":
        send({{"jsonrpc": "2.0", "id": rid, "result": {{"protocolVersion": 1, "agentCapabilities": {{}}}}}})
    elif m == "session/new":
        send({{"jsonrpc": "2.0", "id": rid, "result": {{"sessionId": "conv-model-1"}}}})
    elif m == "session/set_model":
        with open(model_log, "a") as f:
            f.write(msg["params"]["modelId"] + "\n")
        send({{"jsonrpc": "2.0", "id": rid, "result": {{"ok": True}}}})
    elif m == "session/prompt":
        send({{"jsonrpc": "2.0", "method": "session/update", "params": {{"sessionId": "conv-model-1", "update": {{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": "ok"}}}}}}}})
        send({{"jsonrpc": "2.0", "id": rid, "result": {{"stopReason": "end_turn"}}}})
"#,
                model_log = model_log.to_string_lossy()
            ),
        );

        let store = Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;
        let agent_id = "agt_acp_live_model";
        state
            .store
            .upsert_agent_session(make_acp_spec(agent_id, AgentRuntime::Agy))
            .unwrap();

        let (_, stop) = state
            .acp
            .run_prompt(&state, agent_id, "hello")
            .await
            .expect("initial turn");
        assert_eq!(stop, "end_turn");
        let pid_before = state.acp.child_pid(agent_id).await.expect("live child pid");

        let applied = state
            .acp
            .set_session_model(agent_id, Some("gemini-4-neon-xhigh"))
            .await
            .expect("live set_model");
        assert!(applied, "StandardAcp must apply session/set_model live");
        assert_eq!(
            state.acp.child_pid(agent_id).await,
            Some(pid_before),
            "live set_model must keep the ACP child process alive"
        );
        let logged = std::fs::read_to_string(&model_log).expect("model log");
        assert_eq!(logged.trim(), "gemini-4-neon-xhigh");

        // Clearing back to None returns Ok(false) so caller knows to respawn for default model.
        let cleared = state
            .acp
            .set_session_model(agent_id, None)
            .await
            .expect("clear model");
        assert!(!cleared);

        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn steer_active_turn_standard_acp_transfers_turn_without_cancel() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-steer-std-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        let cancel_log = tmp_dir.join("cancels.log");
        let mock_bin = write_exec_script(
            &tmp_dir,
            "mock-agy-steer",
            &format!(
                r#"#!/usr/bin/env python3
import sys, json

cancel_log = {cancel_log:?}
active_prompt_id = None

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    m = msg.get("method")
    rid = msg.get("id")
    if m == "initialize":
        send({{"jsonrpc": "2.0", "id": rid, "result": {{"protocolVersion": 1}}}})
    elif m == "session/new":
        send({{"jsonrpc": "2.0", "id": rid, "result": {{"sessionId": "conv-steer-1"}}}})
    elif m == "session/cancel":
        with open(cancel_log, "a") as f:
            f.write("cancel\n")
    elif m == "session/prompt":
        prompt_text = msg["params"]["prompt"][0].get("text", "")
        if active_prompt_id is None:
            active_prompt_id = rid
            send({{"jsonrpc": "2.0", "method": "session/update", "params": {{"sessionId": "conv-steer-1", "update": {{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": "Part 1 working..."}}}}}}}})
        else:
            # Emulate agy acp Lease.Steer: supersede RPC #1 cleanly without session/cancel,
            # continue streaming under RPC #2, and resolve RPC #2 at the end of the turn.
            prev_id = active_prompt_id
            active_prompt_id = rid
            send({{"jsonrpc": "2.0", "id": prev_id, "result": {{"stopReason": "end_turn"}}}})
            send({{"jsonrpc": "2.0", "method": "session/update", "params": {{"sessionId": "conv-steer-1", "update": {{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": "Steered answer: " + prompt_text}}}}}}}})
            send({{"jsonrpc": "2.0", "id": rid, "result": {{"stopReason": "end_turn"}}}})
            active_prompt_id = None
"#,
                cancel_log = cancel_log.to_string_lossy()
            ),
        );

        let store = Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;
        let agent_id = "agt_acp_steer_std";
        state
            .store
            .upsert_agent_session(make_acp_spec(agent_id, AgentRuntime::Agy))
            .unwrap();

        let state_bg = state.clone();
        let turn_task = tokio::spawn(async move {
            state_bg
                .acp
                .run_prompt_with_command_id(&state_bg, agent_id, "initial task", Some("cmd-1"))
                .await
        });

        // Wait until Turn 1 is actively streaming on the child.
        for _ in 0..80 {
            if state.acp.has_active_turn(agent_id).await {
                if let Some(snap) = state.acp.live_snapshot(agent_id).await {
                    if snap.messages.iter().any(|m| m.text.contains("Part 1 working")) {
                        break;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(state.acp.has_active_turn(agent_id).await);
        let pid_before = state.acp.child_pid(agent_id).await.expect("child pid");

        let outcome = state
            .acp
            .steer_active_turn(&state, agent_id, "also check logs", Some("cmd-2"))
            .await
            .expect("steer call");
        assert_eq!(outcome, AcpMidTurnSteerOutcome::InjectedIntoActiveTurn);

        let (reply, stop_reason) = turn_task
            .await
            .expect("join turn_task")
            .expect("steered turn must succeed");
        assert_eq!(stop_reason, "end_turn");
        assert!(
            reply.contains("Steered answer: also check logs"),
            "unexpected final reply: {reply:?}"
        );
        assert!(
            !cancel_log.exists(),
            "StandardAcp steer must NOT emit session/cancel"
        );
        assert_eq!(state.acp.child_pid(agent_id).await, Some(pid_before));

        let snap = state.acp.live_snapshot(agent_id).await.expect("snapshot");
        let roles_and_texts: Vec<(&str, &str)> = snap
            .messages
            .iter()
            .map(|m| (m.role.as_str(), m.text.as_str()))
            .collect();
        assert_eq!(roles_and_texts.len(), 4, "messages: {roles_and_texts:?}");
        assert_eq!(roles_and_texts[0], ("user", "initial task"));
        assert_eq!(roles_and_texts[1], ("assistant", "Part 1 working..."));
        assert_eq!(roles_and_texts[2], ("user", "also check logs"));
        assert_eq!(snap.messages[2].command_id.as_deref(), Some("cmd-2"));
        assert_eq!(
            roles_and_texts[3],
            ("assistant", "Steered answer: also check logs")
        );

        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn steer_active_turn_standard_acp_rejects_strict_v1_without_disturbing_active_turn() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-steer-v1-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        let release_file = tmp_dir.join("release.flag");
        let mock_bin = write_exec_script(
            &tmp_dir,
            "mock-v1-acp",
            &format!(
                r#"#!/usr/bin/env python3
import sys, json, os, time, threading

release_file = {release_file:?}
busy = False

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def finish_later(rid):
    global busy
    while not os.path.exists(release_file):
        time.sleep(0.02)
    send({{"jsonrpc": "2.0", "method": "session/update", "params": {{"sessionId": "conv-v1", "update": {{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": "Finished original turn"}}}}}}}})
    send({{"jsonrpc": "2.0", "id": rid, "result": {{"stopReason": "end_turn"}}}})
    busy = False

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    m = msg.get("method")
    rid = msg.get("id")
    if m == "initialize":
        send({{"jsonrpc": "2.0", "id": rid, "result": {{"protocolVersion": 1}}}})
    elif m == "session/new":
        send({{"jsonrpc": "2.0", "id": rid, "result": {{"sessionId": "conv-v1"}}}})
    elif m == "session/prompt":
        if busy:
            send({{"jsonrpc": "2.0", "id": rid, "error": {{"code": -32000, "message": "turn already in progress"}}}})
        else:
            busy = True
            threading.Thread(target=finish_later, args=(rid,), daemon=True).start()
"#,
                release_file = release_file.to_string_lossy()
            ),
        );

        let store = Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;
        let agent_id = "agt_acp_steer_v1";
        state
            .store
            .upsert_agent_session(make_acp_spec(agent_id, AgentRuntime::Agy))
            .unwrap();

        let state_bg = state.clone();
        let turn_task = tokio::spawn(async move {
            state_bg.acp.run_prompt(&state_bg, agent_id, "turn 1").await
        });
        for _ in 0..80 {
            if state.acp.has_active_turn(agent_id).await {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(state.acp.has_active_turn(agent_id).await);

        let outcome = state
            .acp
            .steer_active_turn(&state, agent_id, "attempted steer", None)
            .await
            .expect("steer call");
        match outcome {
            AcpMidTurnSteerOutcome::Rejected(reason) => {
                assert!(reason.contains("turn already in progress"), "reason: {reason}");
            }
            other => panic!("expected Rejected, got {other:?}"),
        }

        // Original turn must still be alive and complete cleanly once released.
        assert!(state.acp.has_active_turn(agent_id).await);
        std::fs::write(&release_file, "go").unwrap();
        let (reply, stop) = turn_task.await.unwrap().expect("turn 1 finishes");
        assert_eq!(stop, "end_turn");
        assert_eq!(reply, "Finished original turn");

        let snap = state.acp.live_snapshot(agent_id).await.unwrap();
        assert!(
            !snap.messages.iter().any(|m| m.text.contains("attempted steer")),
            "rejected steer must not pollute live transcript"
        );

        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn steer_active_turn_claude_stream_json_handles_fold_and_followup_without_interrupt() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-steer-claude-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        let interrupt_log = tmp_dir.join("interrupts.log");
        let mock_bin = write_exec_script(
            &tmp_dir,
            "mock-claude-steer",
            &format!(
                r#"#!/usr/bin/env python3
import sys, json

interrupt_log = {interrupt_log:?}

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

send({{"type": "system", "subtype": "init", "session_id": "claude-steer-1"}})

mode = None
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    t = msg.get("type")
    if t == "control_request":
        with open(interrupt_log, "a") as f:
            f.write(json.dumps(msg) + "\n")
        continue
    if t == "user":
        blocks = msg["message"]["content"]
        text = blocks[0]["text"] if isinstance(blocks, list) else str(blocks)
        if text == "start-fold":
            mode = "fold"
            send({{"type": "stream_event", "event": {{"type": "message_start"}}}})
            send({{"type": "stream_event", "event": {{"type": "content_block_delta", "index": 0, "delta": {{"type": "text_delta", "text": "Step 1..."}}}}}})
        elif mode == "fold":
            # Mid-turn fold: streams steered reply and emits ONE result!
            send({{"type": "stream_event", "event": {{"type": "message_start"}}}})
            send({{"type": "stream_event", "event": {{"type": "content_block_delta", "index": 0, "delta": {{"type": "text_delta", "text": "Folded: " + text}}}}}})
            send({{"type": "result", "subtype": "end_turn", "is_error": False, "result": "Folded: " + text}})
            mode = None
        elif text == "start-two-results":
            mode = "two"
            send({{"type": "stream_event", "event": {{"type": "message_start"}}}})
            send({{"type": "stream_event", "event": {{"type": "content_block_delta", "index": 0, "delta": {{"type": "text_delta", "text": "Turn 1 finishing..."}}}}}})
        elif mode == "two":
            # End-of-turn race: Turn 1 emits result #1, then Claude immediately runs Turn 2 and emits result #2!
            send({{"type": "result", "subtype": "end_turn", "is_error": False, "result": "Turn 1 finishing..."}})
            send({{"type": "stream_event", "event": {{"type": "message_start"}}}})
            send({{"type": "stream_event", "event": {{"type": "content_block_delta", "index": 0, "delta": {{"type": "text_delta", "text": "Turn 2 reply: " + text}}}}}})
            send({{"type": "result", "subtype": "end_turn", "is_error": False, "result": "Turn 2 reply: " + text}})
            mode = None
"#,
                interrupt_log = interrupt_log.to_string_lossy()
            ),
        );

        let store = Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;
        let agent_id = "agt_acp_steer_claude";
        state
            .store
            .upsert_agent_session(make_acp_spec(agent_id, AgentRuntime::Claude))
            .unwrap();

        // Scenario A: mid-turn fold (single result)
        let state_a = state.clone();
        let task_a = tokio::spawn(async move {
            state_a.acp.run_prompt(&state_a, agent_id, "start-fold").await
        });
        for _ in 0..80 {
            if let Some(snap) = state.acp.live_snapshot(agent_id).await {
                if snap.messages.iter().any(|m| m.text.contains("Step 1...")) {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let outcome_a = state
            .acp
            .steer_active_turn(&state, agent_id, "focus on tests", Some("cmd-fold"))
            .await
            .expect("steer fold");
        assert_eq!(outcome_a, AcpMidTurnSteerOutcome::InjectedIntoActiveTurn);
        let (reply_a, stop_a) = task_a.await.unwrap().expect("fold turn");
        assert_eq!(stop_a, "end_turn");
        assert_eq!(reply_a, "Folded: focus on tests");

        // Scenario B: late arrival causing 2 consecutive results
        let state_b = state.clone();
        let task_b = tokio::spawn(async move {
            state_b
                .acp
                .run_prompt(&state_b, agent_id, "start-two-results")
                .await
        });
        for _ in 0..80 {
            if let Some(snap) = state.acp.live_snapshot(agent_id).await {
                if snap.messages.iter().any(|m| m.text.contains("Turn 1 finishing")) {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let outcome_b = state
            .acp
            .steer_active_turn(&state, agent_id, "second follow-up", Some("cmd-two"))
            .await
            .expect("steer two");
        assert_eq!(outcome_b, AcpMidTurnSteerOutcome::InjectedIntoActiveTurn);
        let (reply_b, stop_b) = task_b.await.unwrap().expect("two-result turn");
        assert_eq!(stop_b, "end_turn");
        assert_eq!(reply_b, "Turn 2 reply: second follow-up");

        assert!(
            !interrupt_log.exists(),
            "Claude stream-json steer must NOT emit interrupt control_request"
        );

        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn steer_active_turn_codex_app_server_uses_turn_steer_without_interrupt() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-steer-codex-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create tempdir");
        let interrupt_log = tmp_dir.join("interrupts.log");
        let steer_log = tmp_dir.join("steers.log");
        let mock_bin = write_exec_script(
            &tmp_dir,
            "mock-codex-steer",
            &format!(
                r#"#!/usr/bin/env python3
import sys, json

interrupt_log = {interrupt_log:?}
steer_log = {steer_log:?}

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    m = msg.get("method")
    rid = msg.get("id")
    if m == "initialize":
        send({{"jsonrpc": "2.0", "id": rid, "result": {{"serverInfo": {{"name": "mock-codex"}}}}}})
    elif m == "thread/start":
        send({{"jsonrpc": "2.0", "id": rid, "result": {{"thread": {{"id": "thr-steer-1"}}}}}})
    elif m == "turn/start":
        send({{"jsonrpc": "2.0", "id": rid, "result": {{"turn": {{"id": "turn-42"}}}}}})
        send({{"jsonrpc": "2.0", "method": "item/started", "params": {{"item": {{"id": "am-1", "type": "agentMessage"}}}}}})
        send({{"jsonrpc": "2.0", "method": "item/agentMessage/delta", "params": {{"delta": "Initial codex progress..."}}}})
    elif m == "turn/interrupt":
        with open(interrupt_log, "a") as f:
            f.write("interrupt\n")
        send({{"jsonrpc": "2.0", "id": rid, "result": {{}}}})
    elif m == "turn/steer":
        params = msg["params"]
        with open(steer_log, "a") as f:
            f.write(json.dumps(params) + "\n")
        assert params["threadId"] == "thr-steer-1"
        assert params["expectedTurnId"] == "turn-42"
        steer_text = params["input"][0]["text"]
        send({{"jsonrpc": "2.0", "id": rid, "result": {{"turnId": "turn-42"}}}})
        send({{"jsonrpc": "2.0", "method": "item/started", "params": {{"item": {{"id": "am-2", "type": "agentMessage"}}}}}})
        send({{"jsonrpc": "2.0", "method": "item/agentMessage/delta", "params": {{"delta": "Codex steered: " + steer_text}}}})
        send({{"jsonrpc": "2.0", "method": "turn/completed", "params": {{"turn": {{"id": "turn-42", "status": "completed"}}}}}})
"#,
                interrupt_log = interrupt_log.to_string_lossy(),
                steer_log = steer_log.to_string_lossy()
            ),
        );

        let store = Store::open_in_memory().expect("store");
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp_dir.join("creds");
        cfg.workspaces_dir = tmp_dir.join("ws");
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;
        let agent_id = "agt_acp_steer_codex";
        state
            .store
            .upsert_agent_session(make_acp_spec(agent_id, AgentRuntime::Codex))
            .unwrap();

        let state_bg = state.clone();
        let turn_task = tokio::spawn(async move {
            state_bg.acp.run_prompt(&state_bg, agent_id, "build feature").await
        });

        for _ in 0..80 {
            if let Some(snap) = state.acp.live_snapshot(agent_id).await {
                if snap
                    .messages
                    .iter()
                    .any(|m| m.text.contains("Initial codex progress"))
                {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let outcome = state
            .acp
            .steer_active_turn(&state, agent_id, "use rust not python", Some("cmd-cdx"))
            .await
            .expect("codex steer");
        assert_eq!(outcome, AcpMidTurnSteerOutcome::InjectedIntoActiveTurn);

        let (reply, stop) = turn_task.await.unwrap().expect("codex steered turn");
        assert_eq!(stop, "end_turn");
        assert_eq!(reply, "Codex steered: use rust not python");
        assert!(
            !interrupt_log.exists(),
            "Codex steer must NOT emit turn/interrupt"
        );
        assert!(steer_log.exists(), "Codex must receive turn/steer RPC");

        let snap = state.acp.live_snapshot(agent_id).await.unwrap();
        assert_eq!(snap.messages.len(), 4);
        assert_eq!(snap.messages[2].role, "user");
        assert_eq!(snap.messages[2].text, "use rust not python");
        assert_eq!(snap.messages[2].command_id.as_deref(), Some("cmd-cdx"));
        assert_eq!(snap.messages[3].text, "Codex steered: use rust not python");

        state.acp.close_session(agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reap_orphaned_acp_processes_kills_surviving_process_group_and_guards_pid_reuse() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-orphan-reap-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let creds_dir = tmp_dir.join("creds");
        std::fs::create_dir_all(&creds_dir).unwrap();

        let cfg = crate::state::AppConfig {
            credentials_dir: creds_dir.clone(),
            workspaces_dir: tmp_dir.join("ws"),
            db_path: tmp_dir.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        // 1. Spawn a real process group that spawns a grandchild (`sleep 60 & wait`) to simulate
        //    an orphaned ACP child + active tool subprocess left alive after a daemon restart.
        let mut cmd = tokio::process::Command::new("sh");
        cmd.args(["-c", "sleep 60 & wait"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        unsafe {
            cmd.pre_exec(|| {
                let _ = libc::setpgid(0, 0);
                Ok(())
            });
        }
        let mut orphan_child = cmd.spawn().expect("spawn simulated orphan ACP child");
        let orphan_pid = orphan_child.id().expect("orphan child pid");
        // Give `sh` a moment to spawn its grandchild `sleep 60`
        tokio::time::sleep(Duration::from_millis(80)).await;

        let orphan_entry = PersistedAcpChildPid {
            agent_id: "agt-orphan-1".into(),
            pid: orphan_pid,
            daemon_pid: std::process::id().wrapping_add(100_000),
            proc_start_ticks: read_linux_proc_start_ticks(orphan_pid),
            proc_start_token: read_proc_start_token(orphan_pid),
            started_at: Utc::now(),
        };
        std::fs::create_dir_all(acp_pids_dir(&creds_dir)).unwrap();
        std::fs::write(
            acp_pid_file_path(&creds_dir, "agt-orphan-1"),
            serde_json::to_string(&orphan_entry).unwrap(),
        )
        .unwrap();

        // 2. Spawn a second unrelated process and write a PID file with a MISMATCHED start-tick
        //    value (Linux) to verify PID-reuse protection never kills an unrelated process!
        #[cfg(target_os = "linux")]
        let mut unrelated_child = {
            let mut c = tokio::process::Command::new("sleep");
            c.arg("60")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let ch = c.spawn().expect("spawn unrelated process");
            let upid = ch.id().unwrap();
            let real_ticks = read_linux_proc_start_ticks(upid).unwrap();
            let mismatched = PersistedAcpChildPid {
                agent_id: "agt-reused-pid".into(),
                pid: upid,
                daemon_pid: std::process::id().wrapping_add(100_001),
                proc_start_ticks: Some(real_ticks.wrapping_add(9999)),
                proc_start_token: None,
                started_at: Utc::now(),
            };
            std::fs::write(
                acp_pid_file_path(&creds_dir, "agt-reused-pid"),
                serde_json::to_string(&mismatched).unwrap(),
            )
            .unwrap();
            ch
        };

        let reaped = reap_orphaned_acp_processes(&state).await;
        assert_eq!(reaped, 1, "only the genuine orphaned ACP process should be reaped");

        // Reap our own child wait handle so Linux clears any zombie entry
        let status = tokio::time::timeout(Duration::from_secs(2), orphan_child.wait())
            .await
            .expect("orphan ACP child must exit promptly when reaped")
            .expect("wait on orphan child");
        assert!(!status.success(), "orphan child must have been terminated");
        assert!(
            !acp_pid_file_path(&creds_dir, "agt-orphan-1").exists(),
            "orphan PID marker must be cleaned up"
        );

        #[cfg(target_os = "linux")]
        {
            assert!(
                unrelated_child.try_wait().unwrap().is_none(),
                "PID-reuse guard must NOT kill an unrelated process with mismatched start ticks"
            );
            let _ = unrelated_child.kill().await;
            let _ = unrelated_child.wait().await;
            assert!(
                !acp_pid_file_path(&creds_dir, "agt-reused-pid").exists(),
                "stale mismatched PID marker must still be removed"
            );
        }

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn close_all_sessions_terminates_live_children_and_clears_pid_markers() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "mdt-acp-close-all-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let creds_dir = tmp_dir.join("creds");
        let ws_dir = tmp_dir.join("ws");
        std::fs::create_dir_all(&creds_dir).unwrap();
        std::fs::create_dir_all(&ws_dir).unwrap();

        let fake_script = tmp_dir.join("fake-acp-close-all.sh");
        std::fs::write(
            &fake_script,
            "#!/bin/sh\nwhile IFS= read -r line; do\n  case \"$line\" in\n    *\"\\\"initialize\\\"\"*) printf '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":1}}\\n' ;;\n    *\"\\\"session/new\\\"\"*) printf '{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"sessionId\":\"sess-close-all\"}}\\n' ;;\n  esac\ndone\n",
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&fake_script).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&fake_script, perms).unwrap();
        }

        let cfg = crate::state::AppConfig {
            credentials_dir: creds_dir.clone(),
            workspaces_dir: ws_dir.clone(),
            db_path: tmp_dir.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());
        state
            .acp
            .set_bin_override(Some(fake_script.to_string_lossy().into_owned()))
            .await;

        let agent_id = "agt-close-all-1";
        state
            .store
            .upsert_agent_session(make_acp_spec(agent_id, AgentRuntime::Agy))
            .unwrap();

        let _handle = state
            .acp
            .ensure_session(&state, agent_id)
            .await
            .expect("spawn fake ACP session");
        let pid_path = acp_pid_file_path(&creds_dir, agent_id);
        assert!(pid_path.exists(), "PID marker must be recorded on ACP spawn");

        let closed = state.acp.close_all_sessions().await;
        assert_eq!(closed, 1);
        assert!(
            !state.acp.has_live_handle(agent_id).await,
            "session handle must be removed after close_all_sessions"
        );
        assert!(
            !pid_path.exists(),
            "PID marker must be removed after graceful close_all_sessions"
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn orphan_reaper_rejects_unsafe_pids_and_fails_closed_when_start_time_missing() {
        assert!(!is_safe_signalable_pid(0));
        assert!(!is_safe_signalable_pid(1));
        assert!(!is_safe_signalable_pid((i32::MAX as u32) + 1));
        assert!(!is_safe_signalable_pid(u32::MAX));
        assert!(!is_safe_signalable_pid(std::process::id()));
        let my_pgid = unsafe { libc::getpgrp() };
        if my_pgid > 0 {
            assert!(!is_safe_signalable_pid(my_pgid as u32));
        }

        // Spawn a live process and create a PID record with NO start-time ticks/token -> MUST fail closed
        let mut child = tokio::process::Command::new("sleep")
            .arg("60")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep");
        let pid = child.id().unwrap();
        let entry_missing_start = PersistedAcpChildPid {
            agent_id: "agt-no-start-ticks".into(),
            pid,
            daemon_pid: std::process::id().wrapping_add(50_000),
            proc_start_ticks: None,
            proc_start_token: None,
            started_at: Utc::now(),
        };
        assert!(
            !is_persisted_acp_pid_alive(&entry_missing_start),
            "reaper MUST fail closed when persisted start time is None"
        );
        assert!(
            !terminate_persisted_acp_pid(&entry_missing_start).await,
            "terminate_persisted_acp_pid MUST NOT kill PID when start time is None"
        );
        // Verify child is still running untouched
        assert!(child.try_wait().unwrap().is_none());

        // Unsafe PID 1 must never be considered alive or terminated
        let pid1 = PersistedAcpChildPid {
            agent_id: "agt-pid1".into(),
            pid: 1,
            daemon_pid: std::process::id().wrapping_add(50_001),
            proc_start_ticks: Some(1),
            proc_start_token: Some("fake".into()),
            started_at: Utc::now(),
        };
        assert!(!is_persisted_acp_pid_alive(&pid1));
        assert!(!terminate_persisted_acp_pid(&pid1).await);

        let _ = child.kill().await;
        let _ = child.wait().await;
    }
}
