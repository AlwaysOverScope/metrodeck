//! Structured conversation transcript reader for live AGY & Claude tmux sessions.
//!
//! Instead of scraping raw terminal cells (`tmux capture-pane`) which suffers from hard column
//! wrapping, TUI chrome, and duplicate snapshots, this module reads the canonical structured
//! JSONL transcripts written directly by `agy` and `claude` inside their isolated MetroDeck
//! profile directories (`HOME/.gemini/antigravity-cli/brain/.../transcript.jsonl` and
//! `CLAUDE_CONFIG_DIR/projects/.../*.jsonl`).

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use metrodeck_protocol::AgentRuntime;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::state::AppState;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct TranscriptQuery {
    /// Max number of messages to return (newest window, chronological order).
    /// When omitted, returns the entire transcript for backward compatibility.
    #[serde(default)]
    pub limit: Option<usize>,
    /// Load messages strictly older than this 0-based index into the full transcript.
    #[serde(default)]
    pub before_index: Option<usize>,
    /// Optional anchor message ID when paging older history from a lazy tail-only slice
    /// (`partial: true`, `start_index: 0`). Triggers on-demand full transcript hydration and
    /// resolves to the canonical index of this message in the full transcript.
    #[serde(default)]
    pub before_id: Option<String>,
}

const MAX_CACHED_TRANSCRIPTS: usize = 24;
const MAX_CACHED_TAIL_TRANSCRIPTS: usize = 32;
const HEAD_FINGERPRINT_LEN: usize = 64;
/// Uncached Claude/AGY JSONL files larger than this use an instant tail-first read on initial
/// `limit`-only opens (cached in `parsed_tail_cache()`). Full-file parsing is deferred lazily
/// until the user pages older history (`before_index` / `before_id`) or requests the full log.
const TAIL_COLD_LOAD_MIN_BYTES: u64 = 512 * 1024;
const TAIL_COLD_LOAD_INITIAL_WINDOW_BYTES: u64 = 512 * 1024;
const TAIL_COLD_LOAD_WINDOW_BYTES: u64 = 1_536 * 1024;
const TAIL_COLD_LOAD_EXPANDED_WINDOW_BYTES: u64 = 4 * 1024 * 1024;
const MAX_TOOL_ARG_STRING_BYTES: usize = 4_000;
const MAX_TOOL_ARG_ARRAY_LEN: usize = 64;
const STARTUP_PREWARM_MAX_SESSIONS: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
enum TranscriptCacheKind {
    Agy { agent_id: String },
    Claude,
    Codex { agent_id: String },
}

struct CachedParsedTranscript {
    kind: TranscriptCacheKind,
    len: u64,
    mtime: SystemTime,
    /// Byte offset up to (and including) the last `\n` committed into `base_messages`.
    parsed_bytes: u64,
    /// First up to `HEAD_FINGERPRINT_LEN` bytes of the file so truncation/replacement is detected.
    head_fingerprint: Vec<u8>,
    /// Next 0-based line index for Claude JSONL IDs (`claude-{idx}`).
    next_line_idx: usize,
    /// Committed messages parsed from `0..parsed_bytes` (excludes Claude's trailing `live_queue`).
    base_messages: Vec<TranscriptMessage>,
    /// Claude pending `queue-operation` entries at `parsed_bytes`.
    claude_live_queue: Vec<(usize, String, Option<String>)>,
    /// Materialized full message vector (including any trailing partial line + `claude_live_queue`).
    materialized: Arc<Vec<TranscriptMessage>>,
    last_hit: Instant,
}

struct TranscriptCacheSlot {
    entry: Arc<Mutex<Option<CachedParsedTranscript>>>,
    last_touched: Instant,
}

struct CachedTailTranscript {
    kind: TranscriptCacheKind,
    len: u64,
    mtime: SystemTime,
    min_msgs: usize,
    messages: Arc<Vec<TranscriptMessage>>,
    last_used: Instant,
}

fn parsed_tail_cache() -> &'static Mutex<HashMap<PathBuf, CachedTailTranscript>> {
    static TAIL_CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedTailTranscript>>> = OnceLock::new();
    TAIL_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn parsed_transcript_cache() -> &'static Mutex<HashMap<PathBuf, TranscriptCacheSlot>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, TranscriptCacheSlot>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn transcript_slot_for(path: &Path) -> Arc<Mutex<Option<CachedParsedTranscript>>> {
    let mut guard = parsed_transcript_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    if let Some(slot) = guard.get_mut(path) {
        slot.last_touched = now;
        return Arc::clone(&slot.entry);
    }
    if guard.len() >= MAX_CACHED_TRANSCRIPTS {
        if let Some(oldest_key) = guard
            .iter()
            .min_by_key(|(_, v)| v.last_touched)
            .map(|(k, _)| k.clone())
        {
            guard.remove(&oldest_key);
        }
    }
    let entry = Arc::new(Mutex::new(None));
    guard.insert(
        path.to_path_buf(),
        TranscriptCacheSlot {
            entry: Arc::clone(&entry),
            last_touched: now,
        },
    );
    entry
}

fn split_complete_lines(bytes: &[u8]) -> (&[u8], &[u8]) {
    match bytes.iter().rposition(|&b| b == b'\n') {
        Some(pos) => (&bytes[..=pos], &bytes[pos + 1..]),
        None => (&[], bytes),
    }
}

fn read_head_fingerprint(file: &mut std::fs::File, file_len: u64) -> Result<Vec<u8>, String> {
    let take = (file_len as usize).min(HEAD_FINGERPRINT_LEN);
    let mut buf = vec![0u8; take];
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    if take > 0 {
        file.read_exact(&mut buf).map_err(|e| e.to_string())?;
    }
    Ok(buf)
}

fn materialize_claude_messages(
    base: &[TranscriptMessage],
    live_queue: &[(usize, String, Option<String>)],
) -> Vec<TranscriptMessage> {
    let mut out = Vec::with_capacity(base.len() + live_queue.len());
    out.extend_from_slice(base);
    for (q_idx, q_text, q_ts) in live_queue {
        out.push(TranscriptMessage {
            id: format!("claude-q-{q_idx}"),
            role: "user".into(),
            text: q_text.clone(),
            thinking: None,
            tool_calls: vec![],
            model: None,
            created_at: q_ts.clone(),
            queued: true,
            images: vec![],
            command_id: None,
        });
    }
    out
}

fn parse_transcript_cached_sync(
    path: &Path,
    kind: TranscriptCacheKind,
) -> Result<Arc<Vec<TranscriptMessage>>, String> {
    let slot = transcript_slot_for(path);
    let mut entry_guard = slot.lock().unwrap_or_else(|e| e.into_inner());

    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    let len = meta.len();
    let mtime = meta.modified().unwrap_or(UNIX_EPOCH);

    // 1. Exact cache hit (unchanged len + mtime): zero file reads, zero JSON parsing.
    if let Some(entry) = entry_guard.as_mut() {
        if entry.kind == kind && entry.len == len && entry.mtime == mtime {
            entry.last_hit = Instant::now();
            return Ok(Arc::clone(&entry.materialized));
        }
    }

    // 2. Incremental append fast path for append-only Claude / AGY JSONL files:
    //    seek straight to `entry.parsed_bytes` and parse ONLY newly appended bytes.
    if matches!(
        kind,
        TranscriptCacheKind::Claude | TranscriptCacheKind::Agy { .. }
    ) {
        if let Some(entry) = entry_guard.as_mut() {
            if entry.kind == kind && entry.parsed_bytes > 0 && len >= entry.parsed_bytes {
                if let Ok(mut file) = std::fs::File::open(path) {
                    if let Ok(head) = read_head_fingerprint(&mut file, len) {
                        if head == entry.head_fingerprint {
                            if file.seek(SeekFrom::Start(entry.parsed_bytes)).is_ok() {
                                let delta_cap = (len - entry.parsed_bytes) as usize;
                                let mut delta = Vec::with_capacity(delta_cap);
                                if file.read_to_end(&mut delta).is_ok() {
                                    let (committed, partial) = split_complete_lines(&delta);
                                    if !committed.is_empty() {
                                        let committed_str = String::from_utf8_lossy(committed);
                                        match &kind {
                                            TranscriptCacheKind::Agy { agent_id } => {
                                                parse_agy_jsonl_lines(
                                                    &committed_str,
                                                    agent_id,
                                                    &mut entry.base_messages,
                                                );
                                            }
                                            TranscriptCacheKind::Claude => {
                                                entry.next_line_idx = parse_claude_jsonl_lines(
                                                    &committed_str,
                                                    entry.next_line_idx,
                                                    &mut entry.base_messages,
                                                    &mut entry.claude_live_queue,
                                                );
                                            }
                                            TranscriptCacheKind::Codex { .. } => {}
                                        }
                                        entry.parsed_bytes += committed.len() as u64;
                                    }

                                    let materialized_vec = if partial.is_empty() {
                                        match &kind {
                                            TranscriptCacheKind::Claude => {
                                                materialize_claude_messages(
                                                    &entry.base_messages,
                                                    &entry.claude_live_queue,
                                                )
                                            }
                                            _ => entry.base_messages.clone(),
                                        }
                                    } else {
                                        let partial_str = String::from_utf8_lossy(partial);
                                        match &kind {
                                            TranscriptCacheKind::Agy { agent_id } => {
                                                let mut tmp = entry.base_messages.clone();
                                                parse_agy_jsonl_lines(&partial_str, agent_id, &mut tmp);
                                                tmp
                                            }
                                            TranscriptCacheKind::Claude => {
                                                let mut tmp_msgs = entry.base_messages.clone();
                                                let mut tmp_queue = entry.claude_live_queue.clone();
                                                let _ = parse_claude_jsonl_lines(
                                                    &partial_str,
                                                    entry.next_line_idx,
                                                    &mut tmp_msgs,
                                                    &mut tmp_queue,
                                                );
                                                materialize_claude_messages(&tmp_msgs, &tmp_queue)
                                            }
                                            TranscriptCacheKind::Codex { .. } => {
                                                entry.base_messages.clone()
                                            }
                                        }
                                    };

                                    entry.len = len;
                                    entry.mtime = mtime;
                                    entry.materialized = Arc::new(materialized_vec);
                                    entry.last_hit = Instant::now();
                                    return Ok(Arc::clone(&entry.materialized));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 3. Full parse fallback (cold cache, file truncated/replaced, or Codex rollout).
    let (parsed_bytes, head_fingerprint, next_line_idx, base_messages, claude_live_queue, materialized_vec) =
        match &kind {
            TranscriptCacheKind::Agy { agent_id } => {
                let raw_bytes = std::fs::read(path).map_err(|e| e.to_string())?;
                let head = raw_bytes[..raw_bytes.len().min(HEAD_FINGERPRINT_LEN)].to_vec();
                let (committed, partial) = split_complete_lines(&raw_bytes);
                let mut base = Vec::new();
                if !committed.is_empty() {
                    parse_agy_jsonl_lines(
                        &String::from_utf8_lossy(committed),
                        agent_id,
                        &mut base,
                    );
                }
                let mat = if partial.is_empty() {
                    base.clone()
                } else {
                    let mut tmp = base.clone();
                    parse_agy_jsonl_lines(&String::from_utf8_lossy(partial), agent_id, &mut tmp);
                    tmp
                };
                (committed.len() as u64, head, 0, base, Vec::new(), mat)
            }
            TranscriptCacheKind::Claude => {
                let raw_bytes = std::fs::read(path).map_err(|e| e.to_string())?;
                let head = raw_bytes[..raw_bytes.len().min(HEAD_FINGERPRINT_LEN)].to_vec();
                let (committed, partial) = split_complete_lines(&raw_bytes);
                let mut base = Vec::new();
                let mut live_queue = Vec::new();
                let next_idx = if !committed.is_empty() {
                    parse_claude_jsonl_lines(
                        &String::from_utf8_lossy(committed),
                        0,
                        &mut base,
                        &mut live_queue,
                    )
                } else {
                    0
                };
                let mat = if partial.is_empty() {
                    materialize_claude_messages(&base, &live_queue)
                } else {
                    let mut tmp_msgs = base.clone();
                    let mut tmp_queue = live_queue.clone();
                    let _ = parse_claude_jsonl_lines(
                        &String::from_utf8_lossy(partial),
                        next_idx,
                        &mut tmp_msgs,
                        &mut tmp_queue,
                    );
                    materialize_claude_messages(&tmp_msgs, &tmp_queue)
                };
                (committed.len() as u64, head, next_idx, base, live_queue, mat)
            }
            TranscriptCacheKind::Codex { agent_id } => {
                let msgs = parse_codex_transcript(path, agent_id)?;
                (0, Vec::new(), 0, Vec::new(), Vec::new(), msgs)
            }
        };

    let arc_msgs = Arc::new(materialized_vec);
    *entry_guard = Some(CachedParsedTranscript {
        kind,
        len,
        mtime,
        parsed_bytes,
        head_fingerprint,
        next_line_idx,
        base_messages,
        claude_live_queue,
        materialized: Arc::clone(&arc_msgs),
        last_hit: Instant::now(),
    });
    if let Ok(mut tail_guard) = parsed_tail_cache().lock() {
        tail_guard.remove(path);
    }
    Ok(arc_msgs)
}

/// Fast substring pre-filter for Claude JSONL lines before invoking `serde_json::from_str`.
/// Skips high-frequency metadata rows (`atis-latch`, `permission-mode`, `ai-title`, `mode`,
/// `cost-state`, `last-prompt`, `pr-link`, `file-history-snapshot`, `system`, etc.).
pub(crate) fn claude_line_may_be_relevant(trimmed: &str) -> bool {
    trimmed.contains("\"user\"")
        || trimmed.contains("\"assistant\"")
        || trimmed.contains("\"queue-operation\"")
        || trimmed.contains("\"attachment\"")
}

/// Fast substring pre-filter for AGY JSONL lines before invoking `serde_json::from_str`.
pub(crate) fn agy_line_may_be_relevant(trimmed: &str) -> bool {
    trimmed.contains("USER_INPUT") || trimmed.contains("PLANNER_RESPONSE")
}

/// Cap oversized string/array payloads inside `TranscriptToolCall.args` so huge `write_file` /
/// `edit_file` tool arguments don't bloat in-memory transcript cache RAM or stall WebView JSON parsing.
pub(crate) fn cap_tool_arg_value(val: Value) -> Value {
    match val {
        Value::String(s) => {
            if s.len() <= MAX_TOOL_ARG_STRING_BYTES {
                Value::String(s)
            } else {
                let mut cut = MAX_TOOL_ARG_STRING_BYTES;
                while cut > 0 && !s.is_char_boundary(cut) {
                    cut -= 1;
                }
                let omitted = s.len().saturating_sub(cut);
                Value::String(format!("{}\n… [truncated {} bytes]", &s[..cut], omitted))
            }
        }
        Value::Array(arr) => {
            let orig_len = arr.len();
            let mut out: Vec<Value> = arr
                .into_iter()
                .take(MAX_TOOL_ARG_ARRAY_LEN)
                .map(cap_tool_arg_value)
                .collect();
            if orig_len > MAX_TOOL_ARG_ARRAY_LEN {
                out.push(Value::String(format!(
                    "… [{} more items omitted]",
                    orig_len - MAX_TOOL_ARG_ARRAY_LEN
                )));
            }
            Value::Array(out)
        }
        Value::Object(map) => {
            let capped = map
                .into_iter()
                .map(|(k, v)| (k, cap_tool_arg_value(v)))
                .collect();
            Value::Object(capped)
        }
        other => other,
    }
}

fn parse_tail_window_sync(
    path: &Path,
    len: u64,
    window_bytes: u64,
    kind: &TranscriptCacheKind,
) -> Option<Vec<TranscriptMessage>> {
    let seek_pos = len.saturating_sub(window_bytes);
    let mut file = std::fs::File::open(path).ok()?;
    file.seek(SeekFrom::Start(seek_pos)).ok()?;
    let mut buf = Vec::with_capacity((len - seek_pos) as usize);
    file.read_to_end(&mut buf).ok()?;
    // Drop the first partial line when seeking into the middle of the file.
    let slice = if seek_pos > 0 {
        match buf.iter().position(|&b| b == b'\n') {
            Some(pos) => &buf[pos + 1..],
            None => return None,
        }
    } else {
        &buf[..]
    };
    let text = String::from_utf8_lossy(slice);
    let msgs = match kind {
        TranscriptCacheKind::Agy { agent_id } => {
            let mut out = Vec::new();
            parse_agy_jsonl_lines(&text, agent_id, &mut out);
            out
        }
        TranscriptCacheKind::Claude => {
            let mut base = Vec::new();
            let mut live_queue = Vec::new();
            let _ = parse_claude_jsonl_lines_impl(
                &text,
                0,
                &mut base,
                &mut live_queue,
                seek_pos > 0,
            );
            materialize_claude_messages(&base, &live_queue)
        }
        TranscriptCacheKind::Codex { .. } => return None,
    };
    Some(msgs)
}

fn parse_tail_slice_cold_sync(
    path: &Path,
    kind: &TranscriptCacheKind,
    min_messages: usize,
) -> Option<Vec<TranscriptMessage>> {
    if !matches!(
        kind,
        TranscriptCacheKind::Claude | TranscriptCacheKind::Agy { .. }
    ) {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    let len = meta.len();
    if len < TAIL_COLD_LOAD_MIN_BYTES {
        return None;
    }
    // 3-tier tail read window (512 KiB -> 1.5 MiB -> 4 MiB): start small for instant open and
    // low RAM/CPU overhead, expanding only when a tool-heavy tail yields fewer than
    // `min_messages.clamp(10, 20)` messages. Never reject a non-empty slice at 4 MiB to fall
    // back to blocking full-file parsing on huge multi-megabyte JSONL files!
    let expand_threshold = min_messages.clamp(10, 20);
    let mut best = parse_tail_window_sync(path, len, TAIL_COLD_LOAD_INITIAL_WINDOW_BYTES, kind)
        .unwrap_or_default();
    if best.len() < expand_threshold && len > TAIL_COLD_LOAD_INITIAL_WINDOW_BYTES {
        if let Some(mid) =
            parse_tail_window_sync(path, len, TAIL_COLD_LOAD_WINDOW_BYTES, kind)
        {
            if mid.len() > best.len() {
                best = mid;
            }
        }
    }
    if best.len() < expand_threshold && len > TAIL_COLD_LOAD_WINDOW_BYTES {
        if let Some(expanded) =
            parse_tail_window_sync(path, len, TAIL_COLD_LOAD_EXPANDED_WINDOW_BYTES, kind)
        {
            if expanded.len() > best.len() {
                best = expanded;
            }
        }
    }
    if best.is_empty() {
        return None;
    }
    Some(best)
}

fn parse_tail_slice_cached_sync(
    path: &Path,
    kind: &TranscriptCacheKind,
    min_msgs: usize,
) -> Option<Arc<Vec<TranscriptMessage>>> {
    if !matches!(
        kind,
        TranscriptCacheKind::Claude | TranscriptCacheKind::Agy { .. }
    ) {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    let len = meta.len();
    if len < TAIL_COLD_LOAD_MIN_BYTES {
        return None;
    }
    let mtime = meta.modified().unwrap_or(UNIX_EPOCH);

    {
        let mut guard = parsed_tail_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = guard.get_mut(path) {
            if &cached.kind == kind
                && cached.len == len
                && cached.mtime == mtime
                && cached.min_msgs >= min_msgs
            {
                cached.last_used = Instant::now();
                return Some(Arc::clone(&cached.messages));
            }
        }
    }

    let msgs = parse_tail_slice_cold_sync(path, kind, min_msgs)?;
    let arc = Arc::new(msgs);
    {
        let mut guard = parsed_tail_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if !guard.contains_key(path) && guard.len() >= MAX_CACHED_TAIL_TRANSCRIPTS {
            if let Some(oldest_key) = guard
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest_key);
            }
        }
        guard.insert(
            path.to_path_buf(),
            CachedTailTranscript {
                kind: kind.clone(),
                len,
                mtime,
                min_msgs,
                messages: Arc::clone(&arc),
                last_used: now,
            },
        );
    }
    Some(arc)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TranscriptCacheProbe {
    /// No cached entry yet and no background hydration currently holds the per-file lock.
    ColdIdle,
    /// Another task (e.g. background full hydration) is actively populating this file's cache.
    /// Tail-limited callers should serve an instant tail slice without blocking or spawning a
    /// duplicate hydration task.
    Hydrating,
    /// Full transcript is already warm in cache for this `kind`.
    Warm,
}

fn probe_transcript_cache(path: &Path, kind: &TranscriptCacheKind) -> TranscriptCacheProbe {
    let entry_arc = {
        let guard = parsed_transcript_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.get(path).map(|slot| Arc::clone(&slot.entry))
    };
    let Some(entry_arc) = entry_arc else {
        return TranscriptCacheProbe::ColdIdle;
    };
    match entry_arc.try_lock() {
        Ok(entry_guard) => {
            if entry_guard.as_ref().is_some_and(|e| &e.kind == kind) {
                TranscriptCacheProbe::Warm
            } else {
                TranscriptCacheProbe::ColdIdle
            }
        }
        Err(std::sync::TryLockError::WouldBlock) => TranscriptCacheProbe::Hydrating,
        Err(std::sync::TryLockError::Poisoned(poisoned)) => {
            if poisoned.into_inner().as_ref().is_some_and(|e| &e.kind == kind) {
                TranscriptCacheProbe::Warm
            } else {
                TranscriptCacheProbe::ColdIdle
            }
        }
    }
}

async fn load_cached_or_tail_transcript(
    path: PathBuf,
    runtime: AgentRuntime,
    agent_id: String,
    tail_limit: Option<usize>,
) -> Result<(Arc<Vec<TranscriptMessage>>, bool), String> {
    let kind = match runtime {
        AgentRuntime::Agy => TranscriptCacheKind::Agy { agent_id },
        AgentRuntime::Claude => TranscriptCacheKind::Claude,
        AgentRuntime::Codex => TranscriptCacheKind::Codex { agent_id },
        AgentRuntime::Custom(_) => return Err("unsupported".into()),
    };

    if let Some(lim) = tail_limit {
        let min_msgs = lim.clamp(1, 500);
        let path_tail = path.clone();
        let kind_tail = kind.clone();
        let tail_hit = tokio::task::spawn_blocking(move || {
            let probe = probe_transcript_cache(&path_tail, &kind_tail);
            if probe == TranscriptCacheProbe::Warm {
                return None;
            }
            parse_tail_slice_cached_sync(&path_tail, &kind_tail, min_msgs)
        })
        .await
        .ok()
        .flatten();

        if let Some(tail_arc) = tail_hit {
            // Lazy on-demand hydration: do NOT spawn a background full-file parse on tail opens.
            // Full parsing only happens when the user scrolls up (`before_index` / `before_id`)
            // or requests an unpaginated transcript (`limit: None`).
            return Ok((tail_arc, true));
        }
    }

    let arc = tokio::task::spawn_blocking(move || parse_transcript_cached_sync(&path, kind))
        .await
        .map_err(|e| format!("transcript parse join error: {e}"))??;
    Ok((arc, false))
}

fn resolve_pinned_transcript_path(
    state: &AppState,
    spec: &metrodeck_protocol::AgentSessionSpec,
    resolved_env: Option<&std::collections::BTreeMap<String, String>>,
) -> Option<(String, PathBuf)> {
    let cid = spec
        .conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let claimed = HashSet::new();
    let path = match &spec.runtime {
        AgentRuntime::Agy => resolved_env
            .and_then(|m| m.get("HOME"))
            .and_then(|home| {
                find_agy_transcript(Path::new(home), Some(cid), &claimed, None).map(|(_, p)| p)
            })
            .or_else(|| find_pinned_across_profiles(state, &spec.runtime, cid)),
        AgentRuntime::Claude => resolved_env
            .and_then(|m| m.get("CLAUDE_CONFIG_DIR"))
            .and_then(|dir| {
                find_claude_transcript(Path::new(dir), Some(cid), &claimed, None).map(|(_, p)| p)
            })
            .or_else(|| find_pinned_across_profiles(state, &spec.runtime, cid)),
        AgentRuntime::Codex => resolved_env
            .and_then(|m| {
                m.get("CODEX_HOME")
                    .map(PathBuf::from)
                    .or_else(|| m.get("HOME").map(|h| Path::new(h).join(".codex")))
            })
            .and_then(|dir| {
                find_codex_transcript(&dir, Some(cid), &claimed, None).map(|(_, p)| p)
            })
            .or_else(|| find_pinned_across_profiles(state, &spec.runtime, cid)),
        AgentRuntime::Custom(_) => None,
    }?;
    Some((cid.to_string(), path))
}

/// Low-priority background task run at daemon startup to pre-warm the parsed transcript cache
/// for the most recently active sessions so the very first click after a restart is instant.
pub fn spawn_startup_transcript_prewarmer(state: AppState) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let mut sessions = match state.store.list_agent_sessions() {
            Ok(list) => list,
            Err(_) => return,
        };
        sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        let mut targets: Vec<(PathBuf, TranscriptCacheKind)> = Vec::new();
        for spec in sessions.into_iter().take(STARTUP_PREWARM_MAX_SESSIONS) {
            let resolved_env = state
                .integrations
                .resolve_local_exec_env_readonly(&spec.runtime, spec.integration_id.as_deref())
                .ok()
                .map(|(_, m)| m);
            let Some((_, path)) =
                resolve_pinned_transcript_path(&state, &spec, resolved_env.as_ref())
            else {
                continue;
            };
            let kind = match spec.runtime {
                AgentRuntime::Agy => TranscriptCacheKind::Agy {
                    agent_id: spec.entity_id,
                },
                AgentRuntime::Claude => TranscriptCacheKind::Claude,
                AgentRuntime::Codex => TranscriptCacheKind::Codex {
                    agent_id: spec.entity_id,
                },
                AgentRuntime::Custom(_) => continue,
            };
            targets.push((path, kind));
        }

        if targets.is_empty() {
            return;
        }
        let _ = tokio::task::spawn_blocking(move || {
            for (path, kind) in targets {
                let is_large_tail_eligible = matches!(
                    kind,
                    TranscriptCacheKind::Claude | TranscriptCacheKind::Agy { .. }
                ) && std::fs::metadata(&path)
                    .map(|m| m.len() >= TAIL_COLD_LOAD_MIN_BYTES)
                    .unwrap_or(false);
                if is_large_tail_eligible {
                    let _ = parse_tail_slice_cached_sync(&path, &kind, 75);
                } else {
                    let _ = parse_transcript_cached_sync(&path, kind);
                }
            }
        })
        .await;
    });
}

/// Slice a chronological transcript for fast recent-first paginated loading.
///
/// - `limit = None`: returns `[0 .. before_index.min(total)]` (100% backward compatible).
/// - `limit = Some(n)`: returns the newest `n` messages strictly before `before_index` (or tail
///   when `before_index` is `None`), preserving chronological order within the returned page.
/// `paginate_messages_recent_first`, with prompt identity stamped on first.
///
/// Order matters: the receipts are matched against the *whole* transcript and only then is the
/// window cut. Annotating after the cut would reintroduce the bug this fixes — an echo outside the
/// loaded page would go unstamped, and the client would be back to guessing from text.
fn resolve_before_index(
    all: &[TranscriptMessage],
    before_index: Option<usize>,
    before_id: Option<&str>,
    limit: Option<usize>,
) -> Option<usize> {
    if before_index.is_some() {
        return before_index;
    }
    let anchor = before_id.map(str::trim).filter(|s| !s.is_empty())?;
    if let Some(idx) = all.iter().position(|m| m.id == anchor) {
        Some(idx)
    } else {
        let lim = limit.unwrap_or(75).clamp(1, 500);
        Some(all.len().saturating_sub(lim))
    }
}

fn paginate_with_prompt_identity(
    state: &AppState,
    agent_id: &str,
    mut all: Vec<TranscriptMessage>,
    limit: Option<usize>,
    before_index: Option<usize>,
    before_id: Option<&str>,
) -> (Vec<TranscriptMessage>, usize, usize, bool) {
    annotate_prompt_receipts(&mut all, &receipts_for_agent(&state.store, agent_id));
    let effective_before = resolve_before_index(&all, before_index, before_id, limit);
    paginate_messages_recent_first(all, limit, effective_before)
}

/// Slice an `Arc<Vec<TranscriptMessage>>` to the requested page + 64-message receipt context window
/// BEFORE cloning, overlay unconsumed `agent.prompted` events (which runs `annotate_prompt_receipts`
/// exactly ONCE), and return `(page, total_count, start_index, has_more)`.
fn paginate_arc_with_overlay(
    state: &AppState,
    spec: &metrodeck_protocol::AgentSessionSpec,
    all: Arc<Vec<TranscriptMessage>>,
    limit: Option<usize>,
    before_index: Option<usize>,
    before_id: Option<&str>,
) -> (Vec<TranscriptMessage>, usize, usize, bool) {
    let base_len = all.len();
    let effective_before = resolve_before_index(all.as_slice(), before_index, before_id, limit);
    match (limit, effective_before) {
        (Some(raw_lim), None) => {
            let lim = raw_lim.clamp(1, 500);
            let window_start = base_len.saturating_sub(lim.saturating_add(64));
            let mut window = all[window_start..].to_vec();
            let prior = if window_start > 0 {
                Some(&all[..window_start])
            } else {
                None
            };
            overlay_unconsumed_prompted_events_with_prior(state, spec, &mut window, prior);
            let total_count = window_start + window.len();
            let start = total_count.saturating_sub(lim);
            let rel_start = start.saturating_sub(window_start);
            let slice = if rel_start == 0 {
                window
            } else if rel_start >= window.len() {
                Vec::new()
            } else {
                window.into_iter().skip(rel_start).collect()
            };
            (slice, total_count, start, start > 0)
        }
        (Some(raw_lim), Some(bi)) if bi <= base_len => {
            let lim = raw_lim.clamp(1, 500);
            let end = bi;
            let start = end.saturating_sub(lim);
            let window_start = start.saturating_sub(64);
            let mut window = all[window_start..end].to_vec();
            let receipts = receipts_for_agent(&state.store, &spec.entity_id);
            annotate_prompt_receipts(&mut window, &receipts);
            let rel_start = start.saturating_sub(window_start);
            let slice = if rel_start == 0 {
                window
            } else if rel_start >= window.len() {
                Vec::new()
            } else {
                window.into_iter().skip(rel_start).collect()
            };
            (slice, base_len, start, start > 0)
        }
        _ => {
            let mut owned = (*all).clone();
            overlay_unconsumed_prompted_events(state, spec, &mut owned);
            let eff = resolve_before_index(&owned, before_index, before_id, limit);
            paginate_messages_recent_first(owned, limit, eff)
        }
    }
}

pub fn paginate_messages_recent_first(
    all: Vec<TranscriptMessage>,
    limit: Option<usize>,
    before_index: Option<usize>,
) -> (Vec<TranscriptMessage>, usize, usize, bool) {
    let total_count = all.len();
    let end = before_index.map(|b| b.min(total_count)).unwrap_or(total_count);
    let start = match limit {
        Some(raw_lim) => {
            let lim = raw_lim.clamp(1, 500);
            end.saturating_sub(lim)
        }
        None => 0,
    };
    let has_more = start > 0;
    let slice = if start == 0 && end == total_count {
        all
    } else if start >= end {
        Vec::new()
    } else {
        all.into_iter().skip(start).take(end - start).collect()
    };
    (slice, total_count, start, has_more)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscriptToolCall {
    pub name: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscriptMessage {
    pub id: String,
    /// `"user" | "assistant" | "error" | "system"`
    pub role: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<TranscriptToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub queued: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<String>,
    /// The client command that delivered this prompt, when the daemon can say which one did.
    ///
    /// Clients hold an optimistic copy of a prompt until a durable one shows up, and until now the
    /// only way to recognise that durable copy was to match its *text* inside a time window. Text
    /// is not an identity: it failed when an echo arrived late, when the window slid, when the
    /// same words were sent twice. Every failure left the local copy on screen beside the real
    /// message, or warned that a delivered message had been lost.
    ///
    /// The daemon is the only party that can answer this honestly. It knows which command it
    /// delivered, with what text, at what time, and it reads the whole transcript rather than a
    /// paginated window. So it resolves the question once, here, and clients stop guessing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_id: Option<String>,
}

/// Which client command delivered which prompt.
///
/// A client holds an optimistic copy of a prompt from the moment you press Enter until a durable
/// copy appears in the transcript. Deciding when that has happened used to be the client's job,
/// and the only tool it had was matching the prompt *text* inside a sliding time window. Text is
/// not an identity. It failed when the echo arrived after the window moved on, when the transcript
/// was paginated so the echo was not in the loaded page, and whenever the same words were sent
/// twice — and each failure left a duplicate bubble on screen, or warned that a delivered message
/// had never been acknowledged.
///
/// The daemon can answer the question properly. It knows exactly which command it delivered, with
/// what text, at what moment, and it reads the whole transcript rather than a window of it. So the
/// match happens once, here, and the answer travels with the message.
///
/// Receipts live in memory and are bounded per agent: they are only interesting for the few
/// minutes between sending a prompt and seeing it echoed. A daemon restart drops them, and the
/// client falls back to the old text match, which is no worse than before.
const MAX_RECEIPTS_PER_AGENT: usize = 64;

#[derive(Debug, Clone)]
pub(crate) struct PromptReceipt {
    pub command_id: String,
    pub prompt_norm: String,
    pub delivered_at: DateTime<Utc>,
    /// The `agent.prompted` event this prompt produced.
    ///
    /// Ties an event to the transcript entry it became without comparing text: the event is known
    /// by its seq, the entry by the `command_id` stamped on it, and this is the link between them.
    pub event_seq: Option<i64>,
}

fn prompt_receipts() -> &'static std::sync::Mutex<HashMap<String, Vec<PromptReceipt>>> {
    static RECEIPTS: OnceLock<std::sync::Mutex<HashMap<String, Vec<PromptReceipt>>>> =
        OnceLock::new();
    RECEIPTS.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

/// How long a receipt is worth keeping.
///
/// It answers "which transcript entry is this prompt", which stops mattering once the entry has
/// been read — minutes, normally. A day is generously past that and bounds the table for a session
/// whose transcript is never reloaded.
const RECEIPT_RETENTION_HOURS: i64 = 24;

/// Load an agent's receipts from the store the first time it is asked about after a restart.
///
/// The store is passed in rather than held in a `static`. A process can hold more than one — the
/// daemon builds short-lived states, and tests build one each — and a global binding silently
/// serves whichever got there first, so a lookup reads a database that never saw the write.
fn hydrate_receipts_if_missing(store: &metrodeck_store::Store, agent_id: &str) {
    {
        let guard = prompt_receipts().lock().unwrap_or_else(|e| e.into_inner());
        if guard.contains_key(agent_id) {
            return;
        }
    }
    let rows = store.list_agent_prompt_receipts(agent_id).unwrap_or_default();
    let loaded: Vec<PromptReceipt> = rows
        .into_iter()
        .filter_map(|(command_id, prompt_norm, delivered_at, event_seq)| {
            Some(PromptReceipt {
                command_id,
                prompt_norm,
                delivered_at: DateTime::parse_from_rfc3339(&delivered_at)
                    .ok()?
                    .with_timezone(&Utc),
                event_seq,
            })
        })
        .collect();
    let mut guard = prompt_receipts().lock().unwrap_or_else(|e| e.into_inner());
    // An empty vec is still an answer: it stops every later lookup re-reading the table.
    guard.entry(agent_id.to_string()).or_insert(loaded);
}

/// Remember that `command_id` carried `prompt` to `agent_id`.
pub fn record_prompt_receipt(
    store: &metrodeck_store::Store,
    agent_id: &str,
    command_id: &str,
    prompt: &str,
    event_seq: Option<i64>,
) {
    let prompt_norm = prompt_match_key(prompt);
    if prompt_norm.is_empty() || command_id.is_empty() {
        return;
    }
    hydrate_receipts_if_missing(store, agent_id);

    let now = Utc::now();
    {
        let mut guard = prompt_receipts().lock().unwrap_or_else(|e| e.into_inner());
        let list = guard.entry(agent_id.to_string()).or_default();
        if list.iter().any(|r| r.command_id == command_id) {
            return;
        }
        list.push(PromptReceipt {
            command_id: command_id.to_string(),
            prompt_norm: prompt_norm.clone(),
            delivered_at: now,
            event_seq,
        });
        // Oldest first, so trimming from the front drops the ones least likely to still be awaited.
        if list.len() > MAX_RECEIPTS_PER_AGENT {
            let overflow = list.len() - MAX_RECEIPTS_PER_AGENT;
            list.drain(0..overflow);
        }
    }

    let cutoff = (now - chrono::Duration::hours(RECEIPT_RETENTION_HOURS)).to_rfc3339();
    let _ = store.insert_agent_prompt_receipt(
        command_id,
        agent_id,
        &prompt_norm,
        &now.to_rfc3339(),
        event_seq,
    );
    let _ = store.prune_agent_prompt_receipts(agent_id, &cutoff, MAX_RECEIPTS_PER_AGENT);
}

pub(crate) fn receipts_for_agent(
    store: &metrodeck_store::Store,
    agent_id: &str,
) -> Vec<PromptReceipt> {
    hydrate_receipts_if_missing(store, agent_id);
    prompt_receipts()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(agent_id)
        .cloned()
        .unwrap_or_default()
}

/// How far before a receipt's delivery time a transcript entry may be stamped and still be its
/// echo. Agent CLIs write their own timestamps, and a clock a little behind the daemon's must not
/// cost a message its identity.
pub(crate) const RECEIPT_CLOCK_SLACK_SECS: i64 = 30;

/// Stamp `command_id` onto the transcript messages those commands produced.
///
/// Oldest receipt first, each claiming the earliest unclaimed user message that matches it, so two
/// sends of identical text get the two echoes in the order they were sent rather than both
/// landing on the first one.
pub(crate) fn annotate_prompt_receipts(
    messages: &mut [TranscriptMessage],
    receipts: &[PromptReceipt],
) {
    if receipts.is_empty() {
        return;
    }
    // Already-stamped entries keep what they have, and their receipts are spent — so running this
    // twice over the same transcript is a no-op rather than a reshuffle.
    let mut claimed: HashSet<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.command_id.is_some())
        .map(|(i, _)| i)
        .collect();
    let already: HashSet<&str> = messages
        .iter()
        .filter_map(|m| m.command_id.as_deref())
        .collect();
    let mut ordered: Vec<&PromptReceipt> = receipts
        .iter()
        .filter(|r| !already.contains(r.command_id.as_str()))
        .collect();
    ordered.sort_by_key(|r| r.delivered_at);

    // For messages lacking `created_at`, compute the nearest subsequent message's timestamp as an
    // upper bound so a brand-new receipt from a later turn can never falsely claim an old
    // timestamp-less user message that was already followed by an earlier assistant reply.
    let mut next_known_ts: Vec<Option<DateTime<Utc>>> = vec![None; messages.len()];
    let mut running_next: Option<DateTime<Utc>> = None;
    for i in (0..messages.len()).rev() {
        next_known_ts[i] = running_next;
        if let Some(ts) = messages[i]
            .created_at
            .as_deref()
            .and_then(parse_transcript_timestamp)
        {
            running_next = Some(ts);
        }
    }

    for receipt in ordered {
        let floor = receipt.delivered_at - chrono::Duration::seconds(RECEIPT_CLOCK_SLACK_SECS);
        let found = messages.iter().enumerate().position(|(i, m)| {
            if claimed.contains(&i) || m.role != "user" || m.queued {
                return false;
            }
            if message_prompt_match_key(m) != receipt.prompt_norm {
                return false;
            }
            // An entry written before the command was even sent cannot be its echo. When a
            // message has no timestamp of its own, bound it by the nearest subsequent timestamped
            // message if one exists; otherwise keep it claimable rather than falling back to
            // client-side text guessing.
            match m.created_at.as_deref().and_then(parse_transcript_timestamp) {
                Some(at) => at >= floor,
                None => match next_known_ts[i] {
                    Some(upper_bound) => upper_bound >= floor,
                    None => true,
                },
            }
        });
        if let Some(idx) = found {
            claimed.insert(idx);
            messages[idx].command_id = Some(receipt.command_id.clone());
        }
    }
}

fn parse_transcript_timestamp(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscriptResponse {
    pub ok: bool,
    pub source: String, // "agy_jsonl" | "claude_jsonl" | "events"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    pub messages: Vec<TranscriptMessage>,
    #[serde(default)]
    pub total_count: usize,
    #[serde(default)]
    pub start_index: usize,
    #[serde(default)]
    pub has_more: bool,
    /// True when this response came from a fast tail-only read of a large uncached transcript
    /// while full-file cache hydration runs in the background. Clients render immediately and
    /// schedule a quiet follow-up refresh to pick up canonical `total_count`/`start_index`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
    #[serde(default)]
    pub queued_prompts: Vec<crate::engine::QueuedPromptItem>,
    /// Server event log sequence captured right before reading `queued_prompts` so mobile/desktop
    /// clients can discard stale out-of-order `/transcript` queue snapshots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_seq: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<metrodeck_protocol::EntityStatus>,
    /// Live interactive permission/choice dialog detected directly in the agent's tmux pane.
    /// Explicitly serialized as `null` when absent so clients clear resolved prompts immediately.
    #[serde(default)]
    pub interactive_prompt: Option<metrodeck_protocol::InteractivePromptInfo>,
    /// Live descriptive activity while the agent is actively working (e.g. `Running shell · cargo test`).
    /// Explicitly serialized as `null` when idle so clients clear stale activity immediately.
    #[serde(default)]
    pub activity: Option<metrodeck_protocol::AgentActivityInfo>,
}

/// Discover or confirm the canonical `conversation_id` for `spec` inside its isolated profile
/// directory (excluding conversations already owned by other agents). Used by BOTH
/// `api_agent_transcript` and `tmux::ensure_tmux_session` so a dying/reconnecting tmux session
/// ALWAYS resumes the exact same conversation as Chat!
pub fn discover_conversation_id_for_agent(
    state: &AppState,
    spec: &metrodeck_protocol::AgentSessionSpec,
    env_map: &std::collections::BTreeMap<String, String>,
) -> Option<String> {
    if let Some(existing) = spec
        .conversation_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        return Some(existing.to_string());
    }

    let claimed_by_others: HashSet<String> = state
        .store
        .list_agent_sessions()
        .unwrap_or_default()
        .into_iter()
        .filter(|other| other.entity_id != spec.entity_id)
        .filter_map(|other| other.conversation_id)
        .collect();

    let created_cutoff = state.store.get_entity(&spec.entity_id).ok().map(|e| {
        let secs = e.created_at.timestamp().saturating_sub(2).max(0) as u64;
        UNIX_EPOCH + Duration::from_secs(secs)
    });

    match &spec.runtime {
        AgentRuntime::Agy => {
            let home = env_map.get("HOME")?;
            let (cid, _) = find_agy_transcript(
                Path::new(home),
                None,
                &claimed_by_others,
                created_cutoff,
            )?;
            Some(cid)
        }
        AgentRuntime::Claude => {
            let claude_dir = env_map.get("CLAUDE_CONFIG_DIR")?;
            let (cid, _) = find_claude_transcript(
                Path::new(claude_dir),
                None,
                &claimed_by_others,
                created_cutoff,
            )?;
            Some(cid)
        }
        AgentRuntime::Codex => {
            let codex_dir = env_map
                .get("CODEX_HOME")
                .map(PathBuf::from)
                .or_else(|| env_map.get("HOME").map(|h| Path::new(h).join(".codex")))?;
            let (cid, _) = find_codex_transcript(
                &codex_dir,
                None,
                &claimed_by_others,
                created_cutoff,
            )?;
            Some(cid)
        }
        _ => None,
    }
}

/// If a pinned `conversation_id` wasn't in the primary profile dir (e.g. tmux died right after
/// switching accounts), search sibling isolated profiles of the same provider for that exact UUID
/// so Chat NEVER drops its transcript during a reconnect or account switch.
fn find_pinned_across_profiles(
    state: &AppState,
    runtime: &AgentRuntime,
    pinned_cid: &str,
) -> Option<PathBuf> {
    let pinned_cid = crate::net_security::validate_conversation_id(pinned_cid).ok()?;
    let creds_root = state.integrations.credentials_dir();
    let entries = std::fs::read_dir(creds_root).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        match runtime {
            AgentRuntime::Agy => {
                let candidate = p
                    .join("home")
                    .join(".gemini")
                    .join("antigravity-cli")
                    .join("brain")
                    .join(pinned_cid)
                    .join(".system_generated")
                    .join("logs")
                    .join("transcript.jsonl");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
            AgentRuntime::Claude => {
                let projects = p.join("claude").join("projects");
                if let Ok(projs) = std::fs::read_dir(&projects) {
                    let fname = format!("{pinned_cid}.jsonl");
                    for proj in projs.flatten() {
                        let candidate = proj.path().join(&fname);
                        if candidate.is_file() {
                            return Some(candidate);
                        }
                    }
                }
            }
            AgentRuntime::Codex => {
                let codex_dir = p.join("codex");
                if let Some((_, path)) =
                    find_codex_transcript(&codex_dir, Some(pinned_cid), &HashSet::new(), None)
                {
                    return Some(path);
                }
            }
            _ => {}
        }
    }
    None
}

async fn tmux_env_var(spec: &metrodeck_protocol::AgentSessionSpec, key: &str) -> Option<String> {
    let sess = crate::tmux::tmux_session_name(&spec.entity_id, spec.clawtree_session.as_deref());
    let exact = format!("={sess}");
    let mut cmd =
        crate::tmux::tmux_command_for(spec.execution_target, spec.execution_distro.as_deref());
    cmd.args(["show-environment", "-t", &exact, key]);
    let out = crate::tmux::run_tmux_output_with_timeout(&mut cmd, Duration::from_millis(1500))
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&out.stdout).trim().to_string();
    line.strip_prefix(&format!("{key}="))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// `GET /api/v1/agents/{id}/transcript`
pub async fn api_agent_transcript(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<TranscriptQuery>,
) -> Result<Json<TranscriptResponse>, (StatusCode, Json<Value>)> {
    if state.store.get_agent_session(&id).is_err() {
        if let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(&state, &id).await {
            let mut qs_parts: Vec<String> = Vec::new();
            if let Some(lim) = query.limit {
                qs_parts.push(format!("limit={lim}"));
            }
            if let Some(bi) = query.before_index {
                qs_parts.push(format!("before_index={bi}"));
            }
            if let Some(ref bid) = query.before_id {
                let trimmed = bid.trim();
                if !trimmed.is_empty() {
                    qs_parts.push(format!("before_id={}", url_encode_query_component(trimmed)));
                }
            }
            let suffix = if qs_parts.is_empty() {
                String::new()
            } else {
                format!("?{}", qs_parts.join("&"))
            };
            let val = crate::peer_federation::proxy_peer_get_with_timeout(
                &state,
                &peer,
                &format!("/api/v1/agents/{id}/transcript{suffix}"),
                std::time::Duration::from_secs(15),
            )
            .await
            .map_err(|e| (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e }))))?;
            let mut resp: TranscriptResponse = serde_json::from_value(val).map_err(|e| {
                (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({ "ok": false, "error": format!("peer transcript decode: {e}") })),
                )
            })?;
            // Backward-compatible pagination fallback if the remote peer daemon predates `limit`/`before_index`.
            if resp.total_count == 0 && !resp.messages.is_empty() {
                let (sliced, total_count, start_index, has_more) = paginate_with_prompt_identity(
                    &state,
                    &id,
                    resp.messages,
                    query.limit,
                    query.before_index,
                    query.before_id.as_deref(),
                );
                resp.messages = sliced;
                resp.total_count = total_count;
                resp.start_index = start_index;
                resp.has_more = has_more;
            }
            // Merge any local `waiting_for_infra` queued prompts parked on this hub daemon
            // alongside the peer's own queue items (deduplicated by queue id).
            let local_items = crate::engine::list_queued_prompts(&id);
            if !local_items.is_empty() {
                let mut seen_ids: HashSet<String> =
                    resp.queued_prompts.iter().map(|q| q.id.clone()).collect();
                for local in local_items {
                    if seen_ids.insert(local.id.clone()) {
                        resp.queued_prompts.push(local);
                    }
                }
            }
            // Peer's event sequence space is distinct from the hub daemon's sequence space.
            resp.queue_seq = None;
            return Ok(Json(resp));
        }
    }

    let mut spec = state.store.get_agent_session(&id).map_err(|e| {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
    })?;

    // Fast path for native ACP sessions: never touch tmux! Merge canonical AGY disk transcript
    // (when present) with live streaming ACP chunks, tool calls, and native permission prompts.
    if spec.transport == metrodeck_protocol::AgentTransport::Acp {
        let live_snap = state.acp.live_snapshot(&id).await;
        let effective_cid = live_snap
            .as_ref()
            .and_then(|s| s.session_id.clone())
            .or_else(|| spec.conversation_id.clone());

        let resolved_env = state
            .integrations
            .resolve_local_exec_env_readonly(&spec.runtime, spec.integration_id.as_deref())
            .ok()
            .map(|(_, m)| m);

        let mut disk_messages_arc: Option<Arc<Vec<TranscriptMessage>>> = None;
        let mut acp_partial = false;
        if let Some(ref cid) = effective_cid {
            // Offload filesystem directory scans (`read_dir`/`stat` across workspaces/profiles)
            // onto Tokio's blocking pool so slow storage never stalls HTTP/health worker threads.
            let state_c = state.clone();
            let runtime_c = spec.runtime.clone();
            let cid_c = cid.clone();
            let resolved_env_c = resolved_env.clone();
            let disk_path = tokio::task::spawn_blocking(move || {
                let claimed = HashSet::new();
                match &runtime_c {
                    AgentRuntime::Agy => resolved_env_c
                        .as_ref()
                        .and_then(|m| m.get("HOME"))
                        .and_then(|home| {
                            find_agy_transcript(Path::new(home), Some(cid_c.as_str()), &claimed, None)
                                .map(|(_, p)| p)
                        })
                        .or_else(|| find_pinned_across_profiles(&state_c, &runtime_c, &cid_c)),
                    AgentRuntime::Claude => resolved_env_c
                        .as_ref()
                        .and_then(|m| m.get("CLAUDE_CONFIG_DIR"))
                        .and_then(|dir| {
                            find_claude_transcript(
                                Path::new(dir),
                                Some(cid_c.as_str()),
                                &claimed,
                                None,
                            )
                            .map(|(_, p)| p)
                        })
                        .or_else(|| find_pinned_across_profiles(&state_c, &runtime_c, &cid_c)),
                    AgentRuntime::Codex => resolved_env_c
                        .as_ref()
                        .and_then(|m| {
                            m.get("CODEX_HOME")
                                .map(PathBuf::from)
                                .or_else(|| m.get("HOME").map(|h| Path::new(h).join(".codex")))
                        })
                        .and_then(|dir| {
                            find_codex_transcript(&dir, Some(cid_c.as_str()), &claimed, None)
                                .map(|(_, p)| p)
                        })
                        .or_else(|| find_pinned_across_profiles(&state_c, &runtime_c, &cid_c)),
                    AgentRuntime::Custom(_) => None,
                }
            })
            .await
            .ok()
            .flatten();
            let has_before_id = query
                .before_id
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
            let tail_fast_limit = if query.before_index.is_none() && !has_before_id {
                query.limit
            } else {
                None
            };
            if let Some(path) = disk_path {
                if let Ok((msgs, is_partial)) = load_cached_or_tail_transcript(
                    path,
                    spec.runtime.clone(),
                    id.clone(),
                    tail_fast_limit,
                )
                .await
                {
                    disk_messages_arc = Some(msgs);
                    acp_partial = is_partial;
                }
            }
        }

        let live_messages = live_snap
            .as_ref()
            .map(|s| s.messages.clone())
            .unwrap_or_default();

        let status = live_snap
            .as_ref()
            .and_then(|s| s.status)
            .unwrap_or(spec.status);
        spec.status = status;
        let activity = if status == metrodeck_protocol::EntityStatus::Working {
            live_snap.as_ref().and_then(|s| s.activity.clone())
        } else {
            None
        };
        let interactive_prompt = live_snap.and_then(|s| s.interactive_prompt);

        let queue_seq = state.store.latest_seq().ok();
        let queued_prompts = crate::engine::list_queued_prompts(&id);

        // Slice cached disk transcript BEFORE cloning on tail-only polls and offload the SQLite
        // receipt/event overlay onto the blocking pool so Tokio workers stay non-blocking.
        let (messages, total_count, start_index, mut has_more) = {
            let state_c = state.clone();
            let spec_c = spec.clone();
            let q_limit = query.limit;
            let q_before = query.before_index;
            let q_before_id = query.before_id.clone();
            let q_has_before_id = q_before_id
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
            tokio::task::spawn_blocking(move || {
                if let (Some(disk_arc), Some(raw_lim), None, false) =
                    (disk_messages_arc.as_ref(), q_limit, q_before, q_has_before_id)
                {
                    let lim = raw_lim.clamp(1, 500);
                    let window_start = acp_tail_window_start(disk_arc.as_slice(), &live_messages, lim);
                    let disk_tail = disk_arc[window_start..].to_vec();
                    let mut merged = merge_acp_disk_and_live_messages(disk_tail, live_messages);
                    let prior = if window_start > 0 {
                        Some(&disk_arc[..window_start])
                    } else {
                        None
                    };
                    overlay_unconsumed_prompted_events_with_prior(
                        &state_c,
                        &spec_c,
                        &mut merged,
                        prior,
                    );
                    let total_count = window_start + merged.len();
                    let start = total_count.saturating_sub(lim);
                    let rel_start = start.saturating_sub(window_start);
                    let slice = if rel_start == 0 {
                        merged
                    } else if rel_start >= merged.len() {
                        Vec::new()
                    } else {
                        merged.into_iter().skip(rel_start).collect()
                    };
                    (slice, total_count, start, start > 0)
                } else {
                    let disk_messages = disk_messages_arc
                        .map(|arc| (*arc).clone())
                        .unwrap_or_default();
                    let mut messages = merge_acp_disk_and_live_messages(disk_messages, live_messages);
                    overlay_unconsumed_prompted_events(&state_c, &spec_c, &mut messages);
                    let effective_before = resolve_before_index(
                        &messages,
                        q_before,
                        q_before_id.as_deref(),
                        q_limit,
                    );
                    paginate_messages_recent_first(messages, q_limit, effective_before)
                }
            })
            .await
            .unwrap_or_else(|_| (Vec::new(), 0, 0, false))
        };
        if acp_partial {
            has_more = true;
        }

        return Ok(Json(TranscriptResponse {
            ok: true,
            source: "acp".into(),
            conversation_id: effective_cid,
            messages,
            total_count,
            start_index,
            has_more,
            partial: acp_partial,
            queued_prompts,
            queue_seq,
            status: Some(status),
            interactive_prompt,
            activity,
        }));
    }

    let has_before_id = query
        .before_id
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let tail_fast_limit = if query.before_index.is_none() && !has_before_id {
        query.limit
    } else {
        None
    };

    let resolved_env = state
        .integrations
        .resolve_local_exec_env_readonly(&spec.runtime, spec.integration_id.as_deref())
        .ok()
        .map(|(_, m)| m);

    // Small sidebar/rail prefetches (`limit <= 12`) for already-`Idle` sessions skip tmux
    // capture-pane completely so switching projects or loading the rail never spawns tmux floods.
    let skip_tmux_reconcile = spec.status == metrodeck_protocol::EntityStatus::Idle
        && query.before_index.is_none()
        && !has_before_id
        && query.limit.is_some_and(|lim| lim <= 12);

    // Fast concurrent path: when `spec` already has a pinned conversation_id and transcript file
    // on disk (the common case for every established session), run `reconcile_live_state_from_tmux`
    // AND disk/cache transcript loading concurrently via `tokio::join!` instead of waiting for
    // `tmux capture-pane` before starting the transcript read.
    let pinned_fast = {
        let state_c = state.clone();
        let spec_c = spec.clone();
        let env_c = resolved_env.clone();
        tokio::task::spawn_blocking(move || {
            resolve_pinned_transcript_path(&state_c, &spec_c, env_c.as_ref())
        })
        .await
        .ok()
        .flatten()
    };
    let ((reconciled_status, interactive_prompt, live_activity), fast_loaded) =
        if let Some((cid, path)) = pinned_fast {
            let runtime_clone = spec.runtime.clone();
            let id_clone = id.clone();
            if skip_tmux_reconcile {
                let loaded =
                    load_cached_or_tail_transcript(path, runtime_clone, id_clone, tail_fast_limit)
                        .await;
                ((spec.status, None, None), loaded.ok().map(|(m, p)| (cid, m, p)))
            } else {
                let (reconciled, loaded) = tokio::join!(
                    crate::engine::reconcile_live_state_from_tmux(&state, &spec),
                    load_cached_or_tail_transcript(path, runtime_clone, id_clone, tail_fast_limit),
                );
                (reconciled, loaded.ok().map(|(m, p)| (cid, m, p)))
            }
        } else if skip_tmux_reconcile {
            ((spec.status, None, None), None)
        } else {
            (
                crate::engine::reconcile_live_state_from_tmux(&state, &spec).await,
                None,
            )
        };
    spec.status = reconciled_status;

    let queue_seq = state.store.latest_seq().ok();
    let queued_prompts = crate::engine::list_queued_prompts(&id);

    let build_response = |source: &str,
                          conversation_id: Option<String>,
                          messages: Vec<TranscriptMessage>,
                          total_count: usize,
                          start_index: usize,
                          mut has_more: bool,
                          partial: bool| {
        if partial {
            has_more = true;
        }
        Ok(Json(TranscriptResponse {
            ok: true,
            source: source.into(),
            conversation_id,
            messages,
            total_count,
            start_index,
            has_more,
            partial,
            queued_prompts: queued_prompts.clone(),
            queue_seq,
            status: Some(spec.status),
            interactive_prompt: interactive_prompt.clone(),
            activity: live_activity.clone(),
        }))
    };

    let make_paginated_arc_response = |source: &'static str,
                                       conversation_id: Option<String>,
                                       all_messages: Arc<Vec<TranscriptMessage>>,
                                       partial: bool| {
        let state_bg = state.clone();
        let spec_bg = spec.clone();
        let limit = query.limit;
        let before_index = query.before_index;
        let before_id = query.before_id.clone();
        let queued_prompts_bg = queued_prompts.clone();
        let interactive_prompt_bg = interactive_prompt.clone();
        let live_activity_bg = live_activity.clone();
        async move {
            let (messages, total_count, start_index, mut has_more) =
                tokio::task::spawn_blocking(move || {
                    paginate_arc_with_overlay(
                        &state_bg,
                        &spec_bg,
                        all_messages,
                        limit,
                        before_index,
                        before_id.as_deref(),
                    )
                })
                .await
                .unwrap_or_else(|_| (Vec::new(), 0, 0, false));
            if partial {
                has_more = true;
            }
            Ok(Json(TranscriptResponse {
                ok: true,
                source: source.into(),
                conversation_id,
                messages,
                total_count,
                start_index,
                has_more,
                partial,
                queued_prompts: queued_prompts_bg,
                queue_seq,
                status: Some(spec.status),
                interactive_prompt: interactive_prompt_bg,
                activity: live_activity_bg,
            }))
        }
    };

    let make_paginated_annotated_response = |source: &str,
                                             conversation_id: Option<String>,
                                             all_messages: Vec<TranscriptMessage>,
                                             partial: bool| {
        let effective_before = resolve_before_index(
            &all_messages,
            query.before_index,
            query.before_id.as_deref(),
            query.limit,
        );
        let (messages, total_count, start_index, has_more) =
            paginate_messages_recent_first(all_messages, query.limit, effective_before);
        build_response(
            source,
            conversation_id,
            messages,
            total_count,
            start_index,
            has_more,
            partial,
        )
    };

    let make_paginated_response = |source: &str,
                                   conversation_id: Option<String>,
                                   all_messages: Vec<TranscriptMessage>,
                                   partial: bool| {
        let (messages, total_count, start_index, has_more) = paginate_with_prompt_identity(
            &state,
            &id,
            all_messages,
            query.limit,
            query.before_index,
            query.before_id.as_deref(),
        );
        build_response(
            source,
            conversation_id,
            messages,
            total_count,
            start_index,
            has_more,
            partial,
        )
    };

    if let Some((conv_id, messages_arc, is_partial)) = fast_loaded {
        let src = match &spec.runtime {
            AgentRuntime::Agy => Some("agy_jsonl"),
            AgentRuntime::Claude => Some("claude_jsonl"),
            AgentRuntime::Codex if !messages_arc.is_empty() => Some("codex_jsonl"),
            _ => None,
        };
        if let Some(source) = src {
            return make_paginated_arc_response(source, Some(conv_id), messages_arc, is_partial).await;
        }
    }

    // Collect conversation IDs already owned by OTHER agent sessions so a brand-new session
    // sharing the same isolated provider account can NEVER hijack another session's transcript!
    let claimed_by_others: HashSet<String> = state
        .store
        .list_agent_sessions()
        .unwrap_or_default()
        .into_iter()
        .filter(|other| other.entity_id != spec.entity_id)
        .filter_map(|other| other.conversation_id)
        .collect();

    let created_cutoff = state
        .store
        .get_entity(&id)
        .ok()
        .and_then(|e| {
            let secs = e.created_at.timestamp().saturating_sub(2).max(0) as u64;
            Some(UNIX_EPOCH + Duration::from_secs(secs))
        });

    match &spec.runtime {
        AgentRuntime::Agy => {
            // Prefer fast in-process `resolved_env` before spawning a `tmux show-environment` subprocess
            let mut home_dir = resolved_env.as_ref().and_then(|m| m.get("HOME").cloned());
            if home_dir.is_none() {
                home_dir = tmux_env_var(&spec, "HOME").await;
            }
            // Before falling back to newest-mtime AGY discovery, inspect live tmux `/proc/<pid>/fd`
            // so a freshly spawned AGY session binds its true UUID immediately instead of colliding!
            let mut effective_conv_id = spec
                .conversation_id
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(String::from);
            if effective_conv_id.is_none() {
                if let Some(ref home) = home_dir {
                    let sess_name = crate::tmux::tmux_session_name(
                        &spec.entity_id,
                        spec.clawtree_session.as_deref(),
                    );
                    if let Some(live_cid) = crate::recovery::discover_agy_conversation_id_from_tmux(
                        &sess_name,
                        Path::new(home),
                        None,
                    )
                    .await
                    {
                        if !claimed_by_others.contains(&live_cid) {
                            let mut updated = spec.clone();
                            updated.conversation_id = Some(live_cid.clone());
                            let _ = state.store.upsert_agent_session(updated);
                            effective_conv_id = Some(live_cid);
                        }
                    }
                }
            }
            let mut found = home_dir
                .as_deref()
                .and_then(|home| {
                    find_agy_transcript(
                        Path::new(home),
                        effective_conv_id.as_deref(),
                        &claimed_by_others,
                        created_cutoff,
                    )
                })
                .or_else(|| {
                    let cid = effective_conv_id.as_deref()?;
                    let path = find_pinned_across_profiles(&state, &spec.runtime, cid)?;
                    Some((cid.to_string(), path))
                });
            if found.is_none() {
                if let Some(tmux_home) = tmux_env_var(&spec, "HOME").await {
                    if home_dir.as_deref() != Some(tmux_home.as_str()) {
                        found = find_agy_transcript(
                            Path::new(&tmux_home),
                            effective_conv_id.as_deref(),
                            &claimed_by_others,
                            created_cutoff,
                        );
                        home_dir = Some(tmux_home);
                    }
                }
            }
            if let Some((conv_id, path)) = found {
                if let Ok((messages_arc, is_partial)) =
                    load_cached_or_tail_transcript(path, AgentRuntime::Agy, id.clone(), tail_fast_limit).await
                {
                    if spec.conversation_id.as_deref() != Some(conv_id.as_str()) {
                        let mut updated = spec.clone();
                        updated.conversation_id = Some(conv_id.clone());
                        let _ = state.store.upsert_agent_session(updated);
                    }
                    return make_paginated_arc_response("agy_jsonl", Some(conv_id), messages_arc, is_partial).await;
                }
            } else if home_dir.is_some() {
                let mut messages = vec![];
                overlay_unconsumed_prompted_events(&state, &spec, &mut messages);
                return make_paginated_annotated_response(
                    "agy_jsonl",
                    effective_conv_id.or(spec.conversation_id),
                    messages,
                    false,
                );
            }
        }
        AgentRuntime::Claude => {
            let mut claude_dir = resolved_env
                .as_ref()
                .and_then(|m| m.get("CLAUDE_CONFIG_DIR").cloned());
            if claude_dir.is_none() {
                claude_dir = tmux_env_var(&spec, "CLAUDE_CONFIG_DIR").await;
            }
            let mut found = claude_dir
                .as_deref()
                .and_then(|dir| {
                    find_claude_transcript(
                        Path::new(dir),
                        spec.conversation_id.as_deref(),
                        &claimed_by_others,
                        created_cutoff,
                    )
                })
                .or_else(|| {
                    let cid = spec.conversation_id.as_deref()?;
                    let path = find_pinned_across_profiles(&state, &spec.runtime, cid)?;
                    Some((cid.to_string(), path))
                });
            if found.is_none() {
                if let Some(tmux_dir) = tmux_env_var(&spec, "CLAUDE_CONFIG_DIR").await {
                    if claude_dir.as_deref() != Some(tmux_dir.as_str()) {
                        found = find_claude_transcript(
                            Path::new(&tmux_dir),
                            spec.conversation_id.as_deref(),
                            &claimed_by_others,
                            created_cutoff,
                        );
                    }
                }
            }
            if let Some((conv_id, path)) = found {
                if let Ok((messages_arc, is_partial)) =
                    load_cached_or_tail_transcript(path, AgentRuntime::Claude, id.clone(), tail_fast_limit).await
                {
                    if spec.conversation_id.as_deref() != Some(conv_id.as_str()) {
                        let mut updated = spec.clone();
                        updated.conversation_id = Some(conv_id.clone());
                        let _ = state.store.upsert_agent_session(updated);
                    }
                    return make_paginated_arc_response("claude_jsonl", Some(conv_id), messages_arc, is_partial).await;
                }
            } else if spec.conversation_id.is_some() {
                let mut messages = vec![];
                overlay_unconsumed_prompted_events(&state, &spec, &mut messages);
                return make_paginated_annotated_response("claude_jsonl", spec.conversation_id, messages, false);
            }
        }
        AgentRuntime::Codex => {
            let mut codex_dir = resolved_env
                .as_ref()
                .and_then(|m| m.get("CODEX_HOME").cloned())
                .or_else(|| {
                    resolved_env
                        .as_ref()
                        .and_then(|m| m.get("HOME"))
                        .map(|h| Path::new(h).join(".codex").to_string_lossy().into_owned())
                });
            if codex_dir.is_none() {
                codex_dir = tmux_env_var(&spec, "CODEX_HOME").await;
            }
            let mut found = codex_dir
                .as_deref()
                .and_then(|dir| {
                    find_codex_transcript(
                        Path::new(dir),
                        spec.conversation_id.as_deref(),
                        &claimed_by_others,
                        created_cutoff,
                    )
                })
                .or_else(|| {
                    let cid = spec.conversation_id.as_deref()?;
                    let path = find_pinned_across_profiles(&state, &spec.runtime, cid)?;
                    Some((cid.to_string(), path))
                });
            if found.is_none() {
                if let Some(tmux_dir) = tmux_env_var(&spec, "CODEX_HOME").await {
                    if codex_dir.as_deref() != Some(tmux_dir.as_str()) {
                        found = find_codex_transcript(
                            Path::new(&tmux_dir),
                            spec.conversation_id.as_deref(),
                            &claimed_by_others,
                            created_cutoff,
                        );
                    }
                }
            }
            if let Some((conv_id, path)) = found {
                if let Ok((messages_arc, is_partial)) =
                    load_cached_or_tail_transcript(path, AgentRuntime::Codex, id.clone(), tail_fast_limit).await
                {
                    if !messages_arc.is_empty() {
                        if spec.conversation_id.as_deref() != Some(conv_id.as_str()) {
                            let mut updated = spec.clone();
                            updated.conversation_id = Some(conv_id.clone());
                            let _ = state.store.upsert_agent_session(updated);
                        }
                        return make_paginated_arc_response("codex_jsonl", Some(conv_id), messages_arc, is_partial).await;
                    }
                }
            }
        }
        _ => {}
    }

    // Fallback to durable SQLite event log for Codex / custom / remote lock-ai sessions
    let messages = build_event_fallback(&state, &id);
    make_paginated_response("events", spec.conversation_id, messages, false)
}

fn file_mtime(p: &Path) -> SystemTime {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

fn resolve_agy_transcript_file(logs_dir: &Path) -> Option<PathBuf> {
    let full = logs_dir.join("transcript_full.jsonl");
    if full.is_file() {
        return Some(full);
    }
    let compact = logs_dir.join("transcript.jsonl");
    if compact.is_file() {
        return Some(compact);
    }
    None
}

/// Locate THIS agent's AGY transcript (`transcript_full.jsonl` preferred so long assistant
/// messages never display compact `<truncated N bytes>` placeholders; falls back to
/// `transcript.jsonl`) inside `<home>/.gemini/antigravity-cli/brain/`.
/// Strictly respects `pinned_conv_id` when present; otherwise only binds to an UNCLAIMED
/// transcript created/modified at or after this agent was spawned so two sessions never collide.
fn find_agy_transcript(
    home: &Path,
    pinned_conv_id: Option<&str>,
    claimed_by_others: &HashSet<String>,
    created_cutoff: Option<SystemTime>,
) -> Option<(String, PathBuf)> {
    let brain_dir = home.join(".gemini").join("antigravity-cli").join("brain");

    if let Some(cid) = pinned_conv_id.filter(|s| !s.trim().is_empty()) {
        let cid = crate::net_security::validate_conversation_id(cid.trim()).ok()?;
        let logs_dir = brain_dir
            .join(cid)
            .join(".system_generated")
            .join("logs");
        if let Some(p) = resolve_agy_transcript_file(&logs_dir) {
            return Some((cid.to_string(), p));
        }
        // Dedicated pinned conversation hasn't written its transcript yet — NEVER fall through
        // to newest-mtime discovery and steal another session's history!
        return None;
    }

    let mut best: Option<(SystemTime, String, PathBuf)> = None;
    if let Ok(entries) = std::fs::read_dir(&brain_dir) {
        for entry in entries.flatten() {
            let cid = entry.file_name().to_string_lossy().to_string();
            if claimed_by_others.contains(&cid) {
                continue;
            }
            let logs_dir = entry
                .path()
                .join(".system_generated")
                .join("logs");
            if let Some(p) = resolve_agy_transcript_file(&logs_dir) {
                let mtime = file_mtime(&p);
                if let Some(cutoff) = created_cutoff {
                    if mtime < cutoff {
                        continue;
                    }
                }
                if best.as_ref().map(|b| mtime > b.0).unwrap_or(true) {
                    best = Some((mtime, cid, p));
                }
            }
        }
    }

    best.map(|(_, cid, p)| (cid, p))
}

/// Locate THIS agent's Claude `.jsonl` inside `<claude_dir>/projects/<slug>/`.
/// When `pinned_conv_id` is set (every Claude session spawned with `--session-id <uuid>`),
/// ONLY returns that exact `<uuid>.jsonl` and NEVER falls back to another session's file.
fn find_claude_transcript(
    claude_dir: &Path,
    pinned_conv_id: Option<&str>,
    claimed_by_others: &HashSet<String>,
    created_cutoff: Option<SystemTime>,
) -> Option<(String, PathBuf)> {
    let projects_dir = claude_dir.join("projects");
    let proj_entries = std::fs::read_dir(&projects_dir).ok()?;

    if let Some(cid) = pinned_conv_id.filter(|s| !s.trim().is_empty()) {
        let cid = crate::net_security::validate_conversation_id(cid.trim()).ok()?;
        let target = format!("{cid}.jsonl");
        for proj in proj_entries.flatten() {
            if !proj.path().is_dir() {
                continue;
            }
            let pinned_file = proj.path().join(&target);
            if pinned_file.is_file() {
                return Some((cid.to_string(), pinned_file));
            }
        }
        // Dedicated session ID hasn't written its first turn yet — NEVER steal another session's file!
        return None;
    }

    let mut best: Option<(SystemTime, String, PathBuf)> = None;
    for proj in proj_entries.flatten() {
        if !proj.path().is_dir() {
            continue;
        }
        if let Ok(files) = std::fs::read_dir(proj.path()) {
            for f in files.flatten() {
                let p = f.path();
                if p.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                    continue;
                }
                let stem = p
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_string();
                if stem.is_empty() || claimed_by_others.contains(&stem) {
                    continue;
                }
                let mtime = file_mtime(&p);
                if let Some(cutoff) = created_cutoff {
                    if mtime < cutoff {
                        continue;
                    }
                }
                if best.as_ref().map(|b| mtime > b.0).unwrap_or(true) {
                    best = Some((mtime, stem, p));
                }
            }
        }
    }
    best.map(|(_, cid, p)| (cid, p))
}

fn collect_jsonl_files_recursive(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_jsonl_files_recursive(&p, out);
        } else if p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("jsonl") {
            out.push(p);
        }
    }
}

fn extract_codex_session_id(path: &Path) -> String {
    if let Ok(mut f) = std::fs::File::open(path) {
        let mut buf = [0u8; 4096];
        if let Ok(n) = f.read(&mut buf) {
            let head = String::from_utf8_lossy(&buf[..n]);
            if let Some(first_line) = head.lines().find(|l| !l.trim().is_empty()) {
                if let Ok(v) = serde_json::from_str::<Value>(first_line) {
                    if let Some(id) = v
                        .get("payload")
                        .and_then(|p| p.get("id"))
                        .and_then(|x| x.as_str())
                        .or_else(|| v.get("id").and_then(|x| x.as_str()))
                        .or_else(|| v.get("session_id").and_then(|x| x.as_str()))
                    {
                        let t = id.trim();
                        if !t.is_empty() {
                            return t.to_string();
                        }
                    }
                }
            }
        }
    }
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string()
}

fn codex_transcript_path_cache() -> &'static Mutex<HashMap<String, PathBuf>> {
    static CACHE: OnceLock<Mutex<HashMap<String, PathBuf>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn codex_cache_key(codex_dir: &Path, cid: &str) -> String {
    format!("{}::{}", codex_dir.display(), cid)
}

fn remember_codex_transcript_path(codex_dir: &Path, cid: &str, path: &Path) {
    if let Ok(mut guard) = codex_transcript_path_cache().lock() {
        if guard.len() >= 512 {
            guard.clear();
        }
        guard.insert(codex_cache_key(codex_dir, cid), path.to_path_buf());
    }
}

/// Locate THIS agent's Codex `.jsonl` rollout transcript under `<codex_dir>/sessions/**/*.jsonl`.
/// When `pinned_conv_id` is set, ONLY matches that exact session and NEVER falls back to another
/// session's transcript.
fn find_codex_transcript(
    codex_dir: &Path,
    pinned_conv_id: Option<&str>,
    claimed_by_others: &HashSet<String>,
    created_cutoff: Option<SystemTime>,
) -> Option<(String, PathBuf)> {
    if let Some(cid) = pinned_conv_id.filter(|s| !s.trim().is_empty()) {
        let cid = crate::net_security::validate_conversation_id(cid.trim()).ok()?;
        let key = codex_cache_key(codex_dir, cid);
        if let Ok(mut guard) = codex_transcript_path_cache().lock() {
            if let Some(cached) = guard.get(&key).cloned() {
                if cached.is_file() {
                    return Some((cid.to_string(), cached));
                }
                guard.remove(&key);
            }
        }
    }

    let sessions_dir = codex_dir.join("sessions");
    if !sessions_dir.is_dir() {
        return None;
    }
    let mut files = Vec::new();
    collect_jsonl_files_recursive(&sessions_dir, &mut files);

    if let Some(cid) = pinned_conv_id.filter(|s| !s.trim().is_empty()) {
        for p in files {
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            if stem == cid || stem.ends_with(&format!("-{cid}")) || extract_codex_session_id(&p) == cid {
                remember_codex_transcript_path(codex_dir, cid, &p);
                return Some((cid.to_string(), p));
            }
        }
        return None;
    }

    let mut best: Option<(SystemTime, String, PathBuf)> = None;
    for p in files {
        let cid = extract_codex_session_id(&p);
        if cid.is_empty() || claimed_by_others.contains(&cid) {
            continue;
        }
        let mtime = file_mtime(&p);
        if let Some(cutoff) = created_cutoff {
            if mtime < cutoff {
                continue;
            }
        }
        if best.as_ref().map(|b| mtime > b.0).unwrap_or(true) {
            best = Some((mtime, cid, p));
        }
    }
    if let Some((_, cid, p)) = best {
        remember_codex_transcript_path(codex_dir, &cid, &p);
        Some((cid, p))
    } else {
        None
    }
}

#[derive(Debug, Clone)]
pub struct ClaudeJsonlTurnState {
    pub awaiting_tool_result: bool,
    pub last_stop_reason: Option<String>,
    pub mtime_age_ms: u64,
    pub active_activity: Option<metrodeck_protocol::AgentActivityInfo>,
}

pub(crate) fn is_terminal_claude_stop_reason(reason: Option<&str>) -> bool {
    matches!(
        reason,
        Some("end_turn" | "max_tokens" | "stop_sequence" | "refusal" | "interrupted")
    )
}

fn parse_claude_jsonl_turn_state_str(raw: &str, mtime_age_ms: u64) -> ClaudeJsonlTurnState {
    let mut pending_tool_uses: Vec<(String, metrodeck_protocol::AgentActivityInfo)> = Vec::new();
    let mut last_assistant_msg_id: Option<String> = None;
    let mut last_stop_reason: Option<String> = None;
    let mut last_record_was_tool_result = false;
    let mut last_assistant_in_flight = false;
    let mut last_assistant_block_activity: Option<metrodeck_protocol::AgentActivityInfo> = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let kind = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
        let msg = v.get("message");
        match kind {
            "assistant" => {
                last_record_was_tool_result = false;
                let msg_id = msg.and_then(|m| m.get("id")).and_then(|x| x.as_str());
                if msg_id.is_some() && msg_id != last_assistant_msg_id.as_deref() {
                    last_assistant_msg_id = msg_id.map(String::from);
                    last_stop_reason = None;
                    last_assistant_block_activity = None;
                }
                if let Some(sr) = msg
                    .and_then(|m| m.get("stop_reason"))
                    .and_then(|x| x.as_str())
                    .filter(|s| !s.is_empty())
                {
                    last_stop_reason = Some(sr.to_string());
                }
                if let Some(Value::Array(blocks)) = msg.and_then(|m| m.get("content")) {
                    for b in blocks {
                        match b.get("type").and_then(|t| t.as_str()) {
                            Some("tool_use") => {
                                if let Some(id) = b
                                    .get("id")
                                    .and_then(|x| x.as_str())
                                    .filter(|s| !s.is_empty())
                                {
                                    let tool_name = b
                                        .get("name")
                                        .and_then(|x| x.as_str())
                                        .unwrap_or("tool");
                                    let input = b.get("input");
                                    let act = crate::activity::activity_from_tool_call(
                                        tool_name, input, None,
                                    );
                                    if let Some(existing) =
                                        pending_tool_uses.iter_mut().find(|(pid, _)| pid == id)
                                    {
                                        existing.1 = act;
                                    } else {
                                        pending_tool_uses.push((id.to_string(), act));
                                    }
                                }
                            }
                            Some("thinking") => {
                                last_assistant_block_activity =
                                    Some(crate::activity::activity_thinking());
                            }
                            Some("text") => {
                                if b.get("text")
                                    .and_then(|t| t.as_str())
                                    .map(|s| !s.trim().is_empty())
                                    .unwrap_or(false)
                                {
                                    last_assistant_block_activity =
                                        Some(crate::activity::activity_responding());
                                }
                            }
                            _ => {}
                        }
                    }
                }
                if is_terminal_claude_stop_reason(last_stop_reason.as_deref()) {
                    // Once an assistant turn finishes cleanly, any older unmatched tool_use IDs
                    // from prior interrupted turns or truncated tails are no longer active.
                    pending_tool_uses.clear();
                    last_assistant_in_flight = false;
                    last_assistant_block_activity = None;
                } else {
                    last_assistant_in_flight =
                        last_assistant_msg_id.is_some() && last_stop_reason.is_none();
                }
            }
            "user" => {
                let mut saw_tool_result = false;
                let mut saw_interrupted = false;
                if let Some(content) = msg.and_then(|m| m.get("content")) {
                    match content {
                        Value::Array(blocks) => {
                            for b in blocks {
                                if b.get("type").and_then(|t| t.as_str()) == Some("tool_result") {
                                    saw_tool_result = true;
                                    if let Some(id) = b
                                        .get("tool_use_id")
                                        .and_then(|x| x.as_str())
                                        .filter(|s| !s.is_empty())
                                    {
                                        pending_tool_uses.retain(|(pid, _)| pid != id);
                                    }
                                } else if let Some(txt) = b.get("text").and_then(|t| t.as_str()) {
                                    if txt.contains("[Request interrupted by user") {
                                        saw_interrupted = true;
                                    }
                                }
                            }
                        }
                        Value::String(txt) => {
                            if txt.contains("[Request interrupted by user") {
                                saw_interrupted = true;
                            }
                        }
                        _ => {}
                    }
                }
                last_record_was_tool_result = saw_tool_result;
                if saw_tool_result {
                    last_assistant_in_flight = false;
                } else {
                    // A new human prompt or user interrupt ends any previous turn's pending tool_use.
                    pending_tool_uses.clear();
                    last_assistant_in_flight = false;
                    last_assistant_block_activity = None;
                    last_stop_reason = if saw_interrupted {
                        Some("interrupted".into())
                    } else {
                        None
                    };
                }
            }
            "system" => {
                let subtype = v.get("subtype").and_then(|x| x.as_str()).unwrap_or("");
                if matches!(subtype, "turn_duration" | "stop_hook_summary") {
                    pending_tool_uses.clear();
                    last_record_was_tool_result = false;
                    last_assistant_in_flight = false;
                    last_assistant_block_activity = None;
                    last_stop_reason = Some("end_turn".into());
                }
            }
            _ => {}
        }
    }

    let awaiting_tool_result = last_stop_reason.as_deref() == Some("tool_use")
        || !pending_tool_uses.is_empty()
        || last_record_was_tool_result
        || last_assistant_in_flight;
    let active_activity = if let Some((_, act)) = pending_tool_uses.last() {
        Some(act.clone())
    } else if last_record_was_tool_result {
        Some(crate::activity::activity_thinking())
    } else if last_assistant_in_flight {
        last_assistant_block_activity.or_else(|| Some(crate::activity::activity_thinking()))
    } else {
        None
    };
    ClaudeJsonlTurnState {
        awaiting_tool_result,
        last_stop_reason,
        mtime_age_ms,
        active_activity,
    }
}

/// Inspect a pinned Claude session's JSONL transcript tail to determine whether the turn is
/// actively awaiting a tool/subagent result (`stop_reason == "tool_use"` or unmatched `tool_use`
/// IDs) along with the file's mtime age in milliseconds.
pub fn claude_jsonl_turn_state(
    state: &AppState,
    spec: &metrodeck_protocol::AgentSessionSpec,
) -> Option<ClaudeJsonlTurnState> {
    if spec.runtime != AgentRuntime::Claude {
        return None;
    }
    let cid = spec
        .conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;

    let resolved_env = state
        .integrations
        .resolve_local_exec_env_readonly(&spec.runtime, spec.integration_id.as_deref())
        .ok()
        .map(|(_, m)| m);

    let path = resolved_env
        .as_ref()
        .and_then(|m| m.get("CLAUDE_CONFIG_DIR"))
        .and_then(|dir| {
            find_claude_transcript(Path::new(dir), Some(cid), &HashSet::new(), None)
                .map(|(_, p)| p)
        })
        .or_else(|| find_pinned_across_profiles(state, &spec.runtime, cid))?;

    let meta = std::fs::metadata(&path).ok()?;
    let mtime = meta.modified().ok()?;
    let mtime_age_ms = SystemTime::now()
        .duration_since(mtime)
        .unwrap_or_default()
        .as_millis() as u64;

    const TAIL_BYTES: u64 = 256 * 1024;
    let mut f = std::fs::File::open(&path).ok()?;
    let len = meta.len();
    let raw = if len > TAIL_BYTES {
        f.seek(SeekFrom::Start(len - TAIL_BYTES)).ok()?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).ok()?;
        let text = String::from_utf8_lossy(&buf);
        // Drop the first potentially partial line after seeking into the middle of the file.
        match text.find('\n') {
            Some(pos) => text[pos + 1..].to_string(),
            None => text.into_owned(),
        }
    } else {
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).ok()?;
        String::from_utf8_lossy(&buf).into_owned()
    };

    Some(parse_claude_jsonl_turn_state_str(&raw, mtime_age_ms))
}

fn parse_agy_jsonl_turn_state_str(raw: &str, mtime_age_ms: u64) -> ClaudeJsonlTurnState {
    let mut awaiting = false;
    let mut last_stop_reason: Option<String> = None;
    let mut saw_any = false;
    let mut active_activity: Option<metrodeck_protocol::AgentActivityInfo> = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let kind = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
        let status = v.get("status").and_then(|x| x.as_str()).unwrap_or("");
        match kind {
            "PLANNER_RESPONSE" => {
                saw_any = true;
                let tool_calls = v.get("tool_calls").and_then(|x| x.as_array());
                let has_tool_calls = tool_calls.map(|arr| !arr.is_empty()).unwrap_or(false);
                if has_tool_calls || !status.eq_ignore_ascii_case("DONE") {
                    awaiting = true;
                    last_stop_reason = Some(if has_tool_calls {
                        "tool_use".into()
                    } else {
                        "streaming".into()
                    });
                    if let Some(last_tc) = tool_calls.and_then(|arr| arr.last()) {
                        let name = last_tc
                            .get("name")
                            .or_else(|| last_tc.get("tool"))
                            .and_then(|x| x.as_str())
                            .unwrap_or("tool");
                        let args_val = last_tc
                            .get("args")
                            .or_else(|| last_tc.get("arguments"))
                            .or_else(|| last_tc.get("input"))
                            .cloned()
                            .and_then(|val| match val {
                                Value::String(s) => serde_json::from_str::<Value>(&s).ok(),
                                other => Some(other),
                            });
                        active_activity = Some(crate::activity::activity_from_tool_call(
                            name,
                            args_val.as_ref(),
                            None,
                        ));
                    } else {
                        let has_text = v
                            .get("response")
                            .or_else(|| v.get("text"))
                            .and_then(|x| x.as_str())
                            .map(|s| !s.trim().is_empty())
                            .unwrap_or(false);
                        active_activity = Some(if has_text {
                            crate::activity::activity_responding()
                        } else {
                            crate::activity::activity_thinking()
                        });
                    }
                } else {
                    awaiting = false;
                    last_stop_reason = Some("end_turn".into());
                    active_activity = None;
                }
            }
            "USER_INPUT" | "GENERIC" | "SYSTEM_MESSAGE" => {
                saw_any = true;
                awaiting = true;
                last_stop_reason = Some("tool_use".into());
                active_activity = Some(crate::activity::activity_thinking());
            }
            _ => {}
        }
    }

    ClaudeJsonlTurnState {
        awaiting_tool_result: saw_any && awaiting,
        last_stop_reason,
        mtime_age_ms,
        active_activity: if saw_any && awaiting {
            active_activity
        } else {
            None
        },
    }
}

/// Inspect a pinned AGY session's `transcript.jsonl` tail to determine whether the turn is
/// actively executing tools / streaming or cleanly finished (`PLANNER_RESPONSE` with `DONE`
/// and no pending `tool_calls`).
pub fn agy_jsonl_turn_state(
    state: &AppState,
    spec: &metrodeck_protocol::AgentSessionSpec,
) -> Option<ClaudeJsonlTurnState> {
    if spec.runtime != AgentRuntime::Agy {
        return None;
    }
    let cid = spec
        .conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;

    let resolved_env = state
        .integrations
        .resolve_local_exec_env_readonly(&spec.runtime, spec.integration_id.as_deref())
        .ok()
        .map(|(_, m)| m);

    let path = resolved_env
        .as_ref()
        .and_then(|m| m.get("HOME"))
        .and_then(|home| {
            find_agy_transcript(Path::new(home), Some(cid), &HashSet::new(), None).map(|(_, p)| p)
        })
        .or_else(|| find_pinned_across_profiles(state, &spec.runtime, cid))?;

    let meta = std::fs::metadata(&path).ok()?;
    let mtime = meta.modified().ok()?;
    let mtime_age_ms = SystemTime::now()
        .duration_since(mtime)
        .unwrap_or_default()
        .as_millis() as u64;

    const TAIL_BYTES: u64 = 256 * 1024;
    let mut f = std::fs::File::open(&path).ok()?;
    let len = meta.len();
    let raw = if len > TAIL_BYTES {
        f.seek(SeekFrom::Start(len - TAIL_BYTES)).ok()?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).ok()?;
        let text = String::from_utf8_lossy(&buf);
        match text.find('\n') {
            Some(pos) => text[pos + 1..].to_string(),
            None => text.into_owned(),
        }
    } else {
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).ok()?;
        String::from_utf8_lossy(&buf).into_owned()
    };

    Some(parse_agy_jsonl_turn_state_str(&raw, mtime_age_ms))
}

/// Lightweight metadata-only `(byte_len, mtime_ms)` probe for a session's pinned JSONL
/// transcript. Used by the turn watcher to push `agent.transcript_updated` to Chat the instant
/// Claude/AGY flushes a new record to disk without re-reading or parsing the file.
pub fn runtime_jsonl_file_stamp(
    state: &AppState,
    spec: &metrodeck_protocol::AgentSessionSpec,
) -> Option<(u64, u128)> {
    if !matches!(
        spec.runtime,
        AgentRuntime::Claude | AgentRuntime::Agy | AgentRuntime::Codex
    ) {
        return None;
    }
    let resolved_env = state
        .integrations
        .resolve_local_exec_env_readonly(&spec.runtime, spec.integration_id.as_deref())
        .ok()
        .map(|(_, m)| m);
    let (_, path) = resolve_pinned_transcript_path(state, spec, resolved_env.as_ref())?;
    let meta = std::fs::metadata(&path).ok()?;
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis())
        .unwrap_or(0);
    Some((meta.len(), mtime_ms))
}

/// Async wrapper for `runtime_jsonl_file_stamp` that runs disk stat/lookup off Tokio workers.
pub async fn runtime_jsonl_file_stamp_async(
    state: &AppState,
    spec: &metrodeck_protocol::AgentSessionSpec,
) -> Option<(u64, u128)> {
    if !matches!(
        spec.runtime,
        AgentRuntime::Claude | AgentRuntime::Agy | AgentRuntime::Codex
    ) {
        return None;
    }
    let state_bg = state.clone();
    let spec_bg = spec.clone();
    tokio::task::spawn_blocking(move || runtime_jsonl_file_stamp(&state_bg, &spec_bg))
        .await
        .ok()
        .flatten()
}

/// Unified structured JSONL turn-state probe for both Claude and Gemini Antigravity (AGY).
pub fn runtime_jsonl_turn_state(
    state: &AppState,
    spec: &metrodeck_protocol::AgentSessionSpec,
) -> Option<ClaudeJsonlTurnState> {
    match spec.runtime {
        AgentRuntime::Claude => claude_jsonl_turn_state(state, spec),
        AgentRuntime::Agy => agy_jsonl_turn_state(state, spec),
        _ => None,
    }
}

/// Async wrapper for `runtime_jsonl_turn_state` that runs profile path lookup and 256 KiB tail
/// reads on Tokio's blocking thread pool instead of stalling async worker threads.
pub async fn runtime_jsonl_turn_state_async(
    state: &AppState,
    spec: &metrodeck_protocol::AgentSessionSpec,
) -> Option<ClaudeJsonlTurnState> {
    if !matches!(spec.runtime, AgentRuntime::Claude | AgentRuntime::Agy) {
        return None;
    }
    let state_bg = state.clone();
    let spec_bg = spec.clone();
    tokio::task::spawn_blocking(move || runtime_jsonl_turn_state(&state_bg, &spec_bg))
        .await
        .ok()
        .flatten()
}

/// Extract clean user request text from AGY's `<USER_REQUEST>...</USER_REQUEST>` wrapper.
fn extract_agy_user_request(raw: &str) -> String {
    if let Some(start) = raw.find("<USER_REQUEST>") {
        let after = &raw[start + "<USER_REQUEST>".len()..];
        if let Some(end) = after.find("</USER_REQUEST>") {
            return after[..end].trim().to_string();
        }
    }
    raw.trim().to_string()
}

fn summarize_tool_call(name: &str, args: Option<&Value>) -> String {
    let Some(obj) = args.and_then(|v| v.as_object()) else {
        return String::new();
    };
    for key in [
        "toolSummary",
        "DurationSeconds",
        "CommandLine",
        "command",
        "Path",
        "file_path",
        "path",
        "query",
        "pattern",
        "Prompt",
        "prompt",
        "description",
    ] {
        if let Some(v) = obj.get(key) {
            let raw = match v {
                Value::String(s) => s.trim_matches('"').trim().to_string(),
                other => other.to_string(),
            };
            if !raw.is_empty() {
                let clipped: String = raw.chars().take(72).collect();
                return if key == "DurationSeconds" {
                    format!("{clipped}s")
                } else {
                    clipped
                };
            }
        }
    }
    let _ = name;
    String::new()
}

fn url_encode_query_component(s: &str) -> String {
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

/// Remove `[Attached image: ...]` marker lines cleanly from a prompt string.
pub fn strip_attached_image_markers(text: &str) -> String {
    text.replace("\r\n", "\n")
        .lines()
        .filter(|line| {
            let t = line.trim();
            !(t.starts_with("[Attached image:") && t.ends_with(']'))
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// Parse `[Attached image: /path/to/img.png]` lines into deduplicated media API URLs.
fn extract_attached_image_urls(text: &str, agent_id: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let mut seen = HashSet::new();
    for line in text.replace("\r\n", "\n").lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("[Attached image:")
            .and_then(|s| s.strip_suffix(']'))
        {
            let p = rest.trim();
            if !p.is_empty() {
                let url = format!(
                    "/api/v1/agents/{}/media?path={}",
                    url_encode_query_component(agent_id),
                    url_encode_query_component(p)
                );
                if seen.insert(url.clone()) {
                    urls.push(url);
                }
            }
        }
    }
    urls
}

/// Extract AGY natively uploaded image paths from `<ADDITIONAL_METADATA>` blocks
/// (`The user has uploaded N image(s):\n- /path/to/uploaded_media_....bmp`).
fn extract_agy_uploaded_images(raw: &str, agent_id: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let mut seen = HashSet::new();
    let Some(meta_start) = raw.find("<ADDITIONAL_METADATA>") else {
        return urls;
    };
    let meta = &raw[meta_start..];
    for line in meta.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("- ") {
            let p = rest.trim();
            if p.starts_with('/')
                && (p.contains(".user_uploaded/") || p.contains("/uploads/"))
            {
                let url = format!(
                    "/api/v1/agents/{}/media?path={}",
                    url_encode_query_component(agent_id),
                    url_encode_query_component(p)
                );
                if seen.insert(url.clone()) {
                    urls.push(url);
                }
            }
        }
    }
    urls
}

/// Parse AGY's structured `transcript.jsonl` into clean chat messages & collapsible tool calls.
pub fn parse_agy_transcript(path: &Path, agent_id: &str) -> Result<Vec<TranscriptMessage>, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let mut messages: Vec<TranscriptMessage> = Vec::new();
    parse_agy_jsonl_lines(&raw, agent_id, &mut messages);
    Ok(messages)
}

fn parse_agy_jsonl_lines(raw: &str, agent_id: &str, messages: &mut Vec<TranscriptMessage>) {
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || !agy_line_may_be_relevant(trimmed) {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        let step_idx = v
            .get("step_index")
            .and_then(|x| x.as_u64())
            .unwrap_or(messages.len() as u64);
        let step_type = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
        let created_at = v
            .get("created_at")
            .and_then(|x| x.as_str())
            .map(String::from);

        match step_type {
            "USER_INPUT" => {
                let content = v.get("content").and_then(|x| x.as_str()).unwrap_or("");
                let clean = extract_agy_user_request(content);
                let images = extract_agy_uploaded_images(content, agent_id);
                if !clean.is_empty() || !images.is_empty() {
                    messages.push(TranscriptMessage {
                        id: format!("agy-{step_idx}"),
                        role: "user".into(),
                        text: clean,
                        thinking: None,
                        tool_calls: vec![],
                        model: None,
                        created_at,
                        queued: false,
                        images,
                        command_id: None,
                    });
                }
            }
            "PLANNER_RESPONSE" => {
                let text = v
                    .get("content")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let thinking = v
                    .get("thinking")
                    .and_then(|x| x.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let model = v.get("model").and_then(|x| x.as_str()).map(String::from);
                let mut calls = Vec::new();
                if let Some(arr) = v.get("tool_calls").and_then(|x| x.as_array()) {
                    for tc in arr {
                        let name = tc
                            .get("name")
                            .and_then(|x| x.as_str())
                            .unwrap_or("tool")
                            .to_string();
                        let args = tc.get("args").cloned();
                        let summary = summarize_tool_call(&name, args.as_ref());
                        calls.push(TranscriptToolCall {
                            name,
                            summary,
                            args: args.map(cap_tool_arg_value),
                        });
                    }
                }
                if !text.is_empty() || !calls.is_empty() || thinking.is_some() {
                    messages.push(TranscriptMessage {
                        id: format!("agy-{step_idx}"),
                        role: "assistant".into(),
                        text,
                        thinking,
                        tool_calls: calls,
                        model,
                        created_at,
                        queued: false,
                        images: vec![],
                        command_id: None,
                    });
                }
            }
            _ => {}
        }
    }
}

/// Unwraps Claude Code's `<pasted_content id="c103">...</pasted_content id="c103">` (and
/// `<pasted_content ...>...</pasted_content>` / unclosed trailing `<pasted_content ...>`)
/// wrappers that Claude Code writes around bracketed-pasted user messages in its `.jsonl`
/// transcripts, returning clean human-readable prompt text.
pub(crate) fn unwrap_claude_pasted_content_tags(text: &str) -> String {
    if !text.contains("<pasted_content") {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    let bytes = text.as_bytes();
    while cursor < text.len() {
        let Some(rel_start) = text[cursor..].find("<pasted_content") else {
            out.push_str(&text[cursor..]);
            break;
        };
        let tag_start = cursor + rel_start;
        let after_name = tag_start + "<pasted_content".len();
        let next_byte = bytes.get(after_name).copied();
        let valid_delim = matches!(next_byte, Some(b'>' | b' ' | b'\t' | b'\n' | b'\r'));
        if !valid_delim {
            out.push_str(&text[cursor..after_name]);
            cursor = after_name;
            continue;
        }
        let search_limit = (after_name + 256).min(text.len());
        let Some(rel_gt) = text[after_name..search_limit].find('>') else {
            out.push_str(&text[cursor..after_name]);
            cursor = after_name;
            continue;
        };
        let open_end = after_name + rel_gt;
        let open_inner = &text[tag_start + 1..open_end];
        if open_inner.contains('<') || open_inner.contains('\n') {
            out.push_str(&text[cursor..after_name]);
            cursor = after_name;
            continue;
        }

        out.push_str(&text[cursor..tag_start]);
        let body_start = open_end + 1;
        let exact_close = format!("</{open_inner}>");
        if let Some(rel_close) = text[body_start..].find(&exact_close) {
            out.push_str(&text[body_start..body_start + rel_close]);
            cursor = body_start + rel_close + exact_close.len();
        } else if open_inner != "pasted_content" {
            if let Some(rel_close) = text[body_start..].find("</pasted_content>") {
                out.push_str(&text[body_start..body_start + rel_close]);
                cursor = body_start + rel_close + "</pasted_content>".len();
            } else {
                // Unclosed `<pasted_content ...>` extending to EOF
                out.push_str(&text[body_start..]);
                cursor = text.len();
            }
        } else {
            out.push_str(&text[body_start..]);
            cursor = text.len();
        }
    }
    out
}

/// Returns `true` when a Claude Code JSONL user/attachment text payload is an internal runtime
/// XML envelope (background task notifications, system reminders, local slash-command noise)
/// that should never be rendered as a user chat bubble.
fn is_internal_claude_xml_envelope(text: &str) -> bool {
    let t = text.trim_start();
    t.starts_with("<task-notification>")
        || t.starts_with("<system-reminder>")
        || t.starts_with("<local-command")
        || t.starts_with("<command-name>")
        || t.starts_with("<command-message>")
        || t.starts_with("<command-stdout>")
        || t.starts_with("<command-stderr>")
}

/// Parse Claude Code's structured `.jsonl` session transcript into clean unwrapped prose & tool calls.
pub fn parse_claude_transcript(path: &Path) -> Result<Vec<TranscriptMessage>, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    parse_claude_transcript_str(&raw)
}

fn parse_claude_transcript_str(raw: &str) -> Result<Vec<TranscriptMessage>, String> {
    let mut messages: Vec<TranscriptMessage> = Vec::new();
    let mut live_queue: Vec<(usize, String, Option<String>)> = Vec::new();
    let _ = parse_claude_jsonl_lines(raw, 0, &mut messages, &mut live_queue);
    Ok(materialize_claude_messages(&messages, &live_queue))
}

fn parse_claude_jsonl_lines(
    raw: &str,
    start_line_idx: usize,
    messages: &mut Vec<TranscriptMessage>,
    live_queue: &mut Vec<(usize, String, Option<String>)>,
) -> usize {
    parse_claude_jsonl_lines_impl(raw, start_line_idx, messages, live_queue, false)
}

fn parse_claude_jsonl_lines_impl(
    raw: &str,
    start_line_idx: usize,
    messages: &mut Vec<TranscriptMessage>,
    live_queue: &mut Vec<(usize, String, Option<String>)>,
    tail_slice: bool,
) -> usize {
    let mut next_idx = start_line_idx;
    for (offset, line) in raw.lines().enumerate() {
        let idx = start_line_idx + offset;
        next_idx = idx + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || !claude_line_may_be_relevant(trimmed) {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        let kind = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
        let row_uuid = v
            .get("uuid")
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let created_at = v
            .get("timestamp")
            .and_then(|x| x.as_str())
            .map(String::from);
        let msg = v.get("message");

        match kind {
            "queue-operation" => {
                let op = v.get("operation").and_then(|x| x.as_str()).unwrap_or("");
                let content = v
                    .get("content")
                    .and_then(|x| x.as_str())
                    .map(|s| unwrap_claude_pasted_content_tags(s).trim().to_string())
                    .unwrap_or_default();
                match op {
                    "enqueue" if !content.is_empty() && !is_internal_claude_xml_envelope(&content) => {
                        live_queue.push((idx, content, created_at));
                    }
                    "remove" | "dequeue" => {
                        // Skip internal Claude XML envelopes (e.g. `<task-notification>`) just
                        // like `"enqueue"` does, so their removals never fall through to FIFO and
                        // steal a real queued user prompt.
                        if is_internal_claude_xml_envelope(&content) {
                            continue;
                        }
                        // With content, drop that prompt. Without it (or on a mismatch) fall back
                        // to FIFO, which is the order Claude drains its own queue in.
                        let matched = if content.is_empty() {
                            None
                        } else {
                            let key = prompt_match_key(&content);
                            live_queue
                                .iter()
                                .position(|(_, c, _)| prompt_match_key(c) == key)
                        };
                        match matched {
                            Some(pos) => {
                                live_queue.remove(pos);
                            }
                            None if !live_queue.is_empty() => {
                                live_queue.remove(0);
                            }
                            None => {}
                        }
                    }
                    "popAll" | "clear" => {
                        live_queue.clear();
                    }
                    _ => {}
                }
            }
            "attachment" => {
                if let Some(att) = v.get("attachment").and_then(|x| x.as_object()) {
                    if att.get("type").and_then(|x| x.as_str()) == Some("queued_command") {
                        let prompt = att
                            .get("prompt")
                            .and_then(|x| x.as_str())
                            .map(|s| unwrap_claude_pasted_content_tags(s).trim().to_string())
                            .unwrap_or_default();
                        if !prompt.is_empty() && !is_internal_claude_xml_envelope(&prompt) {
                            let att_ts = att
                                .get("timestamp")
                                .and_then(|x| x.as_str())
                                .map(String::from);
                            let prompt_key = prompt_match_key(&prompt);
                            if let Some(pos) = live_queue.iter().position(|(_, c, q_ts)| {
                                (!prompt_key.is_empty() && prompt_match_key(c) == prompt_key)
                                    || (att_ts.is_some() && q_ts.as_deref() == att_ts.as_deref())
                            }) {
                                live_queue.remove(pos);
                            }
                            let ts = att_ts.or(created_at);
                            let msg_id = match row_uuid {
                                Some(u) => format!("claude-att-{u}"),
                                None if tail_slice => format!("claude-att-tail-{idx}"),
                                None => format!("claude-att-{idx}"),
                            };
                            messages.push(TranscriptMessage {
                                id: msg_id,
                                role: "user".into(),
                                text: prompt,
                                thinking: None,
                                tool_calls: vec![],
                                model: None,
                                created_at: ts,
                                queued: false,
                                images: vec![],
                                command_id: None,
                            });
                        }
                    }
                }
            }
            "user" => {
                if v.get("isMeta").and_then(|b| b.as_bool()) == Some(true) {
                    continue;
                }
                let content = msg.and_then(|m| m.get("content"));
                let mut user_images: Vec<String> = Vec::new();
                let raw_text = match content {
                    Some(Value::String(s)) => s.trim().to_string(),
                    Some(Value::Array(blocks)) => {
                        for b in blocks {
                            if b.get("type").and_then(|t| t.as_str()) == Some("image") {
                                if let Some(src) = b.get("source").and_then(|s| s.as_object()) {
                                    if src.get("type").and_then(|t| t.as_str()) == Some("base64") {
                                        if let Some(data) = src.get("data").and_then(|d| d.as_str()) {
                                            let mt = src
                                                .get("media_type")
                                                .and_then(|m| m.as_str())
                                                .unwrap_or("image/png");
                                            user_images.push(format!("data:{mt};base64,{data}"));
                                        }
                                    }
                                }
                            }
                        }
                        blocks
                            .iter()
                            .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
                            .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
                            .collect::<Vec<_>>()
                            .join("\n")
                            .trim()
                            .to_string()
                    }
                    _ => String::new(),
                };
                let text = unwrap_claude_pasted_content_tags(&raw_text)
                    .trim()
                    .to_string();
                if text.contains("[Request interrupted by user") {
                    // User interrupted the active turn — any prior `live_queue` entries were
                    // aborted and must not remain pinned at the bottom of the transcript.
                    live_queue.retain(|(q_idx, _, _)| *q_idx >= idx);
                }
                if (!text.is_empty() || !user_images.is_empty())
                    && !is_internal_claude_xml_envelope(&text)
                {
                    // A prompt that has been delivered is no longer queued, whether or not Claude
                    // logged a matching `remove`. Without this the entry survives in `live_queue`
                    // and is emitted below as a `queued: true` overlay sitting next to the very
                    // message that consumed it — the same prompt rendered twice, permanently.
                    // Only the earliest match goes, so sending identical text twice still shows
                    // one delivered copy and one still waiting.
                    let user_key = {
                        let norm = normalize_prompt_text(&text);
                        if !norm.is_empty() {
                            norm
                        } else if !user_images.is_empty() || prompt_has_attached_image_marker(&text) {
                            IMAGE_ONLY_PROMPT_KEY.to_string()
                        } else {
                            String::new()
                        }
                    };
                    if !user_key.is_empty() {
                        if let Some(pos) = live_queue
                            .iter()
                            .position(|(_, c, _)| prompt_match_key(c) == user_key)
                        {
                            live_queue.remove(pos);
                        }
                    }
                    let msg_id = match row_uuid {
                        Some(u) => format!("claude-{u}"),
                        None if tail_slice => format!("claude-tail-{idx}"),
                        None => format!("claude-{idx}"),
                    };
                    messages.push(TranscriptMessage {
                        id: msg_id,
                        role: "user".into(),
                        text,
                        thinking: None,
                        tool_calls: vec![],
                        model: None,
                        created_at,
                        queued: false,
                        images: user_images,
                        command_id: None,
                    });
                }
            }
            "assistant" => {
                let model = msg
                    .and_then(|m| m.get("model"))
                    .and_then(|x| x.as_str())
                    .map(String::from);
                let mut text_parts: Vec<String> = Vec::new();
                let mut thinking_parts: Vec<String> = Vec::new();
                let mut calls: Vec<TranscriptToolCall> = Vec::new();

                if let Some(Value::Array(blocks)) = msg.and_then(|m| m.get("content")) {
                    for b in blocks {
                        match b.get("type").and_then(|t| t.as_str()) {
                            Some("text") => {
                                if let Some(t) = b.get("text").and_then(|x| x.as_str()) {
                                    let trimmed_t = t.trim();
                                    if !trimmed_t.is_empty() {
                                        text_parts.push(trimmed_t.to_string());
                                    }
                                }
                            }
                            Some("thinking") => {
                                if let Some(t) = b.get("thinking").and_then(|x| x.as_str()) {
                                    let trimmed_t = t.trim();
                                    if !trimmed_t.is_empty() {
                                        thinking_parts.push(trimmed_t.to_string());
                                    }
                                }
                            }
                            Some("tool_use") => {
                                let name = b
                                    .get("name")
                                    .and_then(|x| x.as_str())
                                    .unwrap_or("tool")
                                    .to_string();
                                let input = b.get("input").cloned();
                                let summary = summarize_tool_call(&name, input.as_ref());
                                calls.push(TranscriptToolCall {
                                    name,
                                    summary,
                                    args: input.map(cap_tool_arg_value),
                                });
                            }
                            _ => {}
                        }
                    }
                } else if let Some(Value::String(s)) = msg.and_then(|m| m.get("content")) {
                    let trimmed_s = s.trim();
                    if !trimmed_s.is_empty() {
                        text_parts.push(trimmed_s.to_string());
                    }
                }

                let combined = text_parts.join("\n\n");
                let thinking = if thinking_parts.is_empty() {
                    None
                } else {
                    Some(thinking_parts.join("\n\n"))
                };
                let stop_reason_val = msg.and_then(|m| m.get("stop_reason"));
                let stop_reason = stop_reason_val.and_then(|x| x.as_str());
                let is_completed_assistant_turn = is_terminal_claude_stop_reason(stop_reason)
                    || (stop_reason_val.is_none() && calls.is_empty() && !combined.is_empty());
                if is_completed_assistant_turn {
                    // Evict any stale `live_queue` entries enqueued before a completed assistant
                    // turn so missed `remove` ops never pin old queued prompts at the bottom.
                    live_queue.retain(|(q_idx, _, _)| *q_idx >= idx);
                }
                if !combined.is_empty() || !calls.is_empty() || thinking.is_some() {
                    if let Some(prev) = messages.last_mut() {
                        if prev.role == "assistant"
                            && !prev.tool_calls.is_empty()
                            && prev.text.is_empty()
                            && calls.is_empty()
                            && !combined.is_empty()
                        {
                            prev.text = combined;
                            if prev.thinking.is_none() {
                                prev.thinking = thinking;
                            }
                            if prev.model.is_none() {
                                prev.model = model;
                            }
                            continue;
                        }
                    }
                    let msg_id = match row_uuid {
                        Some(u) => format!("claude-{u}"),
                        None if tail_slice => format!("claude-tail-{idx}"),
                        None => format!("claude-{idx}"),
                    };
                    messages.push(TranscriptMessage {
                        id: msg_id,
                        role: "assistant".into(),
                        text: combined,
                        thinking,
                        tool_calls: calls,
                        model,
                        created_at,
                        queued: false,
                        images: vec![],
                        command_id: None,
                    });
                }
            }
            _ => {}
        }
    }

    next_idx
}

fn is_internal_codex_user_boilerplate(text: &str) -> bool {
    let t = text.trim_start();
    t.starts_with("<environment_context>")
        || t.starts_with("<INSTRUCTIONS>")
        || t.starts_with("<permissions instructions>")
        || t.starts_with("<collaboration_mode>")
        || t.starts_with("<user_instructions>")
        || t.starts_with("# AGENTS.md instructions")
}

/// Parse Codex's structured rollout `.jsonl` transcript (`CODEX_HOME/sessions/**/*.jsonl`)
/// into user/assistant messages and tool calls.
pub fn parse_codex_transcript(path: &Path, agent_id: &str) -> Result<Vec<TranscriptMessage>, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    parse_codex_transcript_str(&raw, agent_id)
}

fn parse_codex_transcript_str(raw: &str, agent_id: &str) -> Result<Vec<TranscriptMessage>, String> {
    let mut messages: Vec<TranscriptMessage> = Vec::new();
    let mut session_model: Option<String> = None;

    let push_user = |messages: &mut Vec<TranscriptMessage>,
                     idx: usize,
                     raw_text: &str,
                     extra_images: Vec<String>,
                     created_at: Option<String>| {
        let mut images = extract_attached_image_urls(raw_text, agent_id);
        let mut seen: HashSet<String> = images.iter().cloned().collect();
        for img in extra_images {
            if seen.insert(img.clone()) {
                images.push(img);
            }
        }
        let text = strip_attached_image_markers(raw_text);
        if text.is_empty() && images.is_empty() {
            return;
        }
        if is_internal_codex_user_boilerplate(&text) && images.is_empty() {
            return;
        }
        if let Some(last) = messages.last() {
            if last.role == "user"
                && normalize_prompt_text(&last.text) == normalize_prompt_text(&text)
                && last.images.len() == images.len()
            {
                return;
            }
        }
        messages.push(TranscriptMessage {
            id: format!("codex-{idx}"),
            role: "user".into(),
            text,
            thinking: None,
            tool_calls: vec![],
            model: None,
            created_at,
            queued: false,
            images,
            command_id: None,
        });
    };

    let push_assistant_text = |messages: &mut Vec<TranscriptMessage>,
                               idx: usize,
                               text: String,
                               thinking: Option<String>,
                               model: Option<String>,
                               created_at: Option<String>| {
        let trimmed = text.trim().to_string();
        if trimmed.is_empty() && thinking.is_none() {
            return;
        }
        if let Some(last) = messages.last_mut() {
            if last.role == "assistant" {
                if !trimmed.is_empty()
                    && normalize_prompt_text(&last.text) == normalize_prompt_text(&trimmed)
                {
                    return;
                }
                if last.text.is_empty() && !trimmed.is_empty() {
                    last.text = trimmed;
                    if last.thinking.is_none() {
                        last.thinking = thinking;
                    }
                    if last.model.is_none() {
                        last.model = model;
                    }
                    return;
                }
            }
        }
        messages.push(TranscriptMessage {
            id: format!("codex-{idx}"),
            role: "assistant".into(),
            text: trimmed,
            thinking,
            tool_calls: vec![],
            model,
            created_at,
            queued: false,
            images: vec![],
            command_id: None,
        });
    };

    let push_tool_call = |messages: &mut Vec<TranscriptMessage>,
                          idx: usize,
                          call: TranscriptToolCall,
                          model: Option<String>,
                          created_at: Option<String>| {
        if let Some(last) = messages.last_mut() {
            if last.role == "assistant" && last.text.is_empty() {
                last.tool_calls.push(call);
                return;
            }
        }
        messages.push(TranscriptMessage {
            id: format!("codex-tc-{idx}"),
            role: "assistant".into(),
            text: String::new(),
            thinking: None,
            tool_calls: vec![call],
            model,
            created_at,
            queued: false,
            images: vec![],
            command_id: None,
        });
    };

    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        let created_at = v
            .get("timestamp")
            .and_then(|x| x.as_str())
            .map(String::from);
        let top_type = v.get("type").and_then(|x| x.as_str()).unwrap_or("");

        match top_type {
            "session_meta" | "turn_context" => {
                if let Some(m) = v
                    .get("payload")
                    .and_then(|p| p.get("model"))
                    .and_then(|x| x.as_str())
                    .filter(|s| !s.is_empty())
                {
                    session_model = Some(m.to_string());
                }
            }
            "response_item" => {
                let Some(payload) = v.get("payload") else {
                    continue;
                };
                let ptype = payload.get("type").and_then(|x| x.as_str()).unwrap_or("");
                match ptype {
                    "message" => {
                        let role = payload.get("role").and_then(|x| x.as_str()).unwrap_or("");
                        if role != "user" && role != "assistant" {
                            continue;
                        }
                        let mut text_parts: Vec<String> = Vec::new();
                        let mut extra_images: Vec<String> = Vec::new();
                        match payload.get("content") {
                            Some(Value::String(s)) => {
                                if !s.trim().is_empty() {
                                    text_parts.push(s.trim().to_string());
                                }
                            }
                            Some(Value::Array(blocks)) => {
                                for b in blocks {
                                    let bt = b.get("type").and_then(|t| t.as_str()).unwrap_or("");
                                    match bt {
                                        "input_text" | "output_text" | "text" => {
                                            if let Some(t) = b.get("text").and_then(|x| x.as_str()) {
                                                let st = t.trim();
                                                if !st.is_empty()
                                                    && (role != "user"
                                                        || !is_internal_codex_user_boilerplate(st))
                                                {
                                                    text_parts.push(st.to_string());
                                                }
                                            }
                                        }
                                        "input_image" | "image" => {
                                            if let Some(u) = b
                                                .get("image_url")
                                                .or_else(|| b.get("url"))
                                                .and_then(|x| x.as_str())
                                                .filter(|s| !s.is_empty())
                                            {
                                                extra_images.push(u.to_string());
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            _ => {}
                        }
                        let combined = text_parts.join("\n\n");
                        if role == "user" {
                            push_user(&mut messages, idx, &combined, extra_images, created_at);
                        } else {
                            push_assistant_text(
                                &mut messages,
                                idx,
                                combined,
                                None,
                                session_model.clone(),
                                created_at,
                            );
                        }
                    }
                    "function_call" | "custom_tool_call" | "local_shell_call" => {
                        let name = payload
                            .get("name")
                            .and_then(|x| x.as_str())
                            .unwrap_or(if ptype == "local_shell_call" {
                                "shell"
                            } else {
                                "tool"
                            })
                            .to_string();
                        let args: Option<Value> = payload
                            .get("arguments")
                            .or_else(|| payload.get("input"))
                            .or_else(|| payload.get("action"))
                            .map(|val| match val {
                                Value::String(s) => {
                                    serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({ "command": s }))
                                }
                                other => other.clone(),
                            });
                        let summary = summarize_tool_call(&name, args.as_ref());
                        push_tool_call(
                            &mut messages,
                            idx,
                            TranscriptToolCall {
                                name,
                                summary,
                                args: args.map(cap_tool_arg_value),
                            },
                            session_model.clone(),
                            created_at,
                        );
                    }
                    "reasoning" => {
                        let mut parts = Vec::new();
                        if let Some(arr) = payload.get("summary").and_then(|x| x.as_array()) {
                            for item in arr {
                                if let Some(t) = item.get("text").and_then(|x| x.as_str()) {
                                    let st = t.trim();
                                    if !st.is_empty() {
                                        parts.push(st.to_string());
                                    }
                                }
                            }
                        }
                        if !parts.is_empty() {
                            push_assistant_text(
                                &mut messages,
                                idx,
                                String::new(),
                                Some(parts.join("\n")),
                                session_model.clone(),
                                created_at,
                            );
                        }
                    }
                    _ => {}
                }
            }
            "event_msg" => {
                let Some(payload) = v.get("payload") else {
                    continue;
                };
                let ptype = payload.get("type").and_then(|x| x.as_str()).unwrap_or("");
                match ptype {
                    "user_message" => {
                        if let Some(msg_txt) = payload.get("message").and_then(|x| x.as_str()) {
                            push_user(&mut messages, idx, msg_txt, vec![], created_at);
                        }
                    }
                    "agent_message" => {
                        if let Some(msg_txt) = payload.get("message").and_then(|x| x.as_str()) {
                            push_assistant_text(
                                &mut messages,
                                idx,
                                msg_txt.to_string(),
                                None,
                                session_model.clone(),
                                created_at,
                            );
                        }
                    }
                    _ => {}
                }
            }
            "message" | "" => {
                let role = v.get("role").and_then(|x| x.as_str()).unwrap_or("");
                if role == "user" || role == "assistant" {
                    let text = match v.get("content") {
                        Some(Value::String(s)) => s.trim().to_string(),
                        Some(Value::Array(blocks)) => blocks
                            .iter()
                            .filter_map(|b| b.get("text").and_then(|x| x.as_str()))
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join("\n"),
                        _ => String::new(),
                    };
                    if role == "user" {
                        push_user(&mut messages, idx, &text, vec![], created_at);
                    } else {
                        push_assistant_text(
                            &mut messages,
                            idx,
                            text,
                            None,
                            session_model.clone(),
                            created_at,
                        );
                    }
                }
            }
            "function_call" => {
                let name = v
                    .get("name")
                    .and_then(|x| x.as_str())
                    .unwrap_or("tool")
                    .to_string();
                let args = v.get("arguments").map(|val| match val {
                    Value::String(s) => {
                        serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({ "command": s }))
                    }
                    other => other.clone(),
                });
                let summary = summarize_tool_call(&name, args.as_ref());
                push_tool_call(
                    &mut messages,
                    idx,
                    TranscriptToolCall {
                        name,
                        summary,
                        args: args.map(cap_tool_arg_value),
                    },
                    session_model.clone(),
                    created_at,
                );
            }
            _ => {}
        }
    }

    Ok(messages)
}

const IMAGE_ONLY_PROMPT_KEY: &str = "[image-only]";
/// Hard upper age bound (seconds) for overlaying an unconsumed `agent.prompted` event even while
/// the agent is active, preventing stale unmatched events from ever resurrecting at the bottom.
const MAX_PENDING_OVERLAY_AGE_SECS: i64 = 180;
/// Clock-skew tolerance (seconds) when comparing an `agent.prompted` timestamp against a
/// subsequent assistant reply timestamp.
const ASSISTANT_REPLY_CLOCK_SKEW_SECS: i64 = 2;

const OVERLAY_EVENT_TYPES: &[&str] = &[
    "agent.prompted",
    "agent.prompt_retracted",
    "agent.integration_updated",
    "agent.session_restarted",
    "agent.session_reset",
    "agent.restarted",
    "agent.status_changed",
];

fn strip_metrodeck_system_notices(mut s: &str) -> &str {
    loop {
        let trimmed = s.trim_start();
        if !trimmed.starts_with("[MetroDeck System Notice:") {
            return trimmed;
        }
        let next = match (trimmed.find(']'), trimmed.find("\n\n")) {
            (Some(c), Some(b)) => {
                if c < b {
                    &trimmed[c + 1..]
                } else {
                    &trimmed[b + 2..]
                }
            }
            (Some(c), None) => &trimmed[c + 1..],
            (None, Some(b)) => &trimmed[b + 2..],
            (None, None) => return "",
        };
        s = next;
    }
}

fn prompt_has_attached_image_marker(raw: &str) -> bool {
    raw.contains("[Attached image:")
}

fn normalize_prompt_text(s: &str) -> String {
    let unwrapped = unwrap_claude_pasted_content_tags(s);
    let stripped = strip_attached_image_markers(&unwrapped);
    strip_metrodeck_system_notices(&stripped)
        .replace("\r\n", "\n")
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Canonical match key for a raw prompt string (used by receipts, `agent.prompted` overlays, and
/// Claude `live_queue` matching). Falls back to `IMAGE_ONLY_PROMPT_KEY` when an image-only prompt
/// carries `[Attached image: ...]` markers with no caption text.
fn prompt_match_key(raw: &str) -> String {
    let norm = normalize_prompt_text(raw);
    if !norm.is_empty() {
        norm
    } else if prompt_has_attached_image_marker(raw) {
        IMAGE_ONLY_PROMPT_KEY.to_string()
    } else {
        String::new()
    }
}

/// Canonical match key for a parsed user `TranscriptMessage`. Falls back to
/// `IMAGE_ONLY_PROMPT_KEY` when the message carries attached images with no caption text.
fn message_prompt_match_key(msg: &TranscriptMessage) -> String {
    let norm = normalize_prompt_text(&msg.text);
    if !norm.is_empty() {
        norm
    } else if !msg.images.is_empty() || prompt_has_attached_image_marker(&msg.text) {
        IMAGE_ONLY_PROMPT_KEY.to_string()
    } else {
        String::new()
    }
}

/// Returns `true` for local/meta slash commands that do not echo as normal user turns and should
/// never be synthesized as `pending-ev-*` bubbles at the bottom of the transcript.
fn is_local_slash_command(text: &str) -> bool {
    let cleaned = strip_metrodeck_system_notices(text);
    let Some(first_token) = cleaned.split_whitespace().next() else {
        return false;
    };
    matches!(
        first_token.to_ascii_lowercase().as_str(),
        "/compact" | "/clear" | "/model" | "/status" | "/help" | "/goal"
    )
}

#[derive(Debug, Clone)]
pub(crate) struct PromptEventEntry {
    seq: i64,
    text: String,
    created_at: chrono::DateTime<chrono::Utc>,
}

/// Pure reconciliation helper: given the transcript's existing user messages and the daemon's
/// chronological `agent.prompted` events (since the last interrupt/reset), return the trailing
/// prompts that have NOT yet been flushed into the runtime's `transcript.jsonl`.
///
/// Handles AGY's behavior of combining multiple queued messages into a single newline-joined
/// `USER_INPUT` block (e.g., `"Test"` + `"What"` -> `"Test\nWhat"`), and strips `[Attached image: ...]`
/// and `[MetroDeck System Notice: ...]` markers before comparing so image+caption, image-only,
/// and system-notice-prefixed prompts never duplicate.
fn compute_unconsumed_queued_prompts(
    existing_messages: &[TranscriptMessage],
    prompted: &[PromptEventEntry],
    is_active: bool,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<TranscriptMessage> {
    if prompted.is_empty() {
        return vec![];
    }

    let user_entries: Vec<(String, Option<DateTime<Utc>>)> = existing_messages
        .iter()
        .filter(|m| m.role == "user")
        .map(|m| {
            (
                message_prompt_match_key(m),
                m.created_at.as_deref().and_then(parse_transcript_timestamp),
            )
        })
        .filter(|(k, _)| !k.is_empty())
        .collect();

    let latest_assistant_ts: Option<DateTime<Utc>> = existing_messages
        .iter()
        .filter(|m| m.role == "assistant")
        .filter_map(|m| m.created_at.as_deref().and_then(parse_transcript_timestamp))
        .max();

    let mut u_cursor = 0usize;
    let mut p_idx = 0usize;
    let mut last_matched_end = 0usize; // exclusive index in `prompted`

    while p_idx < prompted.len() {
        let raw_p = &prompted[p_idx].text;
        if is_local_slash_command(raw_p) {
            if last_matched_end == p_idx {
                last_matched_end = p_idx + 1;
            }
            p_idx += 1;
            continue;
        }
        let p_key = prompt_match_key(raw_p);
        let p_ts = prompted[p_idx].created_at;

        if p_key.is_empty() {
            if last_matched_end == p_idx {
                last_matched_end = p_idx + 1;
            }
            p_idx += 1;
            continue;
        }

        let mut matched_u: Option<(usize, usize)> = None; // (u_index, consumed_count)
        for (offset, (u_key, u_ts)) in user_entries[u_cursor..].iter().enumerate() {
            let uj = u_cursor + offset;
            // A transcript message stamped strictly earlier than this prompt (beyond 10s clock
            // slack) cannot be its echo.
            if let Some(u_at) = *u_ts {
                if u_at + chrono::Duration::seconds(10) < p_ts {
                    continue;
                }
            }
            if *u_key == p_key {
                // Prevent an older repeated prompt (e.g. `"yes"` from 20 minutes ago) from
                // greedily stealing a newer `"yes"` echo and stranding the newer identical prompt.
                if let Some(u_at) = *u_ts {
                    let gap_secs = (u_at - p_ts).num_seconds();
                    if gap_secs > 60 {
                        let has_closer_later_same = prompted[p_idx + 1..].iter().any(|later| {
                            !is_local_slash_command(&later.text)
                                && prompt_match_key(&later.text) == p_key
                                && later.created_at <= u_at + chrono::Duration::seconds(10)
                                && (u_at - later.created_at).num_seconds().abs() < gap_secs
                        });
                        if has_closer_later_same {
                            continue;
                        }
                    }
                }
                matched_u = Some((uj, 1));
                break;
            }
            // Check AGY combined multi-message USER_INPUT (consecutive prompts joined by '\n')
            if p_key != IMAGE_ONLY_PROMPT_KEY
                && u_key.starts_with(&p_key)
                && u_key.as_bytes().get(p_key.len()) == Some(&b'\n')
            {
                let mut combined = p_key.clone();
                let mut count = 1usize;
                while p_idx + count < prompted.len() {
                    let next_raw = &prompted[p_idx + count].text;
                    if is_local_slash_command(next_raw) {
                        count += 1;
                        continue;
                    }
                    let next_norm = normalize_prompt_text(next_raw);
                    if next_norm.is_empty() {
                        count += 1;
                        continue;
                    }
                    let candidate = format!("{combined}\n{next_norm}");
                    if *u_key == candidate {
                        combined = candidate;
                        count += 1;
                        break;
                    } else if u_key.starts_with(&candidate)
                        && u_key.as_bytes().get(candidate.len()) == Some(&b'\n')
                    {
                        combined = candidate;
                        count += 1;
                    } else {
                        break;
                    }
                }
                if *u_key == combined {
                    matched_u = Some((uj, count));
                    break;
                }
            }
        }

        if let Some((uj, consumed)) = matched_u {
            u_cursor = uj + 1;
            p_idx += consumed;
            last_matched_end = p_idx;
        } else {
            p_idx += 1;
        }
    }

    let mut queued_out = Vec::new();
    for ev in &prompted[last_matched_end..] {
        if is_local_slash_command(&ev.text) {
            continue;
        }
        let cleaned = strip_attached_image_markers(&ev.text);
        let has_img_marker = prompt_has_attached_image_marker(&ev.text);
        if cleaned.is_empty() && !has_img_marker {
            continue;
        }
        let age_sec = (now - ev.created_at).num_seconds();
        // Hard upper age cap even while active so an ancient unmatched prompt never resurrects.
        if age_sec > MAX_PENDING_OVERLAY_AGE_SECS {
            continue;
        }
        // Once an assistant reply has already been recorded after this prompt was sent (with a
        // small clock-skew tolerance), this prompt can no longer be "unconsumed pending at bottom".
        if let Some(last_asst_ts) = latest_assistant_ts {
            if ev.created_at
                < last_asst_ts - chrono::Duration::seconds(ASSISTANT_REPLY_CLOCK_SKEW_SECS)
            {
                continue;
            }
        }
        // Keep showing while agent is actively working/provisioning, or within a 10s grace window
        // for newly submitted prompts before the runtime picks them up.
        if is_active || age_sec <= 10 {
            queued_out.push(TranscriptMessage {
                id: format!("pending-ev-{}", ev.seq),
                role: "user".into(),
                text: cleaned,
                thinking: None,
                tool_calls: vec![],
                model: None,
                created_at: Some(ev.created_at.to_rfc3339()),
                queued: false,
                images: vec![],
                command_id: None,
            });
        }
    }
    queued_out
}

/// Overlay prompts sent through MetroDeck that are queued in the live CLI (not yet written to
/// AGY's `transcript.jsonl` or Claude's `.jsonl`) so Chat immediately displays queued turns.
/// Event seqs whose prompt is already present in `messages`, known by identity.
///
/// A receipt names both the `agent.prompted` event a prompt produced and the `command_id` stamped
/// on the transcript entry it became. Where both are known, "has this been echoed yet?" has an
/// exact answer and nobody has to compare prompt text to guess at it.
pub(crate) fn echoed_prompt_event_seqs(
    messages: &[TranscriptMessage],
    receipts: &[PromptReceipt],
) -> HashSet<i64> {
    let present: HashSet<&str> = messages
        .iter()
        .filter_map(|m| m.command_id.as_deref())
        .collect();
    receipts
        .iter()
        .filter(|r| present.contains(r.command_id.as_str()))
        .filter_map(|r| r.event_seq)
        .collect()
}

/// Drop the prompt events whose transcript entry is already on screen — and every earlier prompt
/// event up to `max_echoed_seq`.
///
/// Once a newer prompt has already appeared in the transcript, no earlier unmatched `agent.prompted`
/// event can still be "unconsumed pending at the bottom"; retaining it would leave it as the sole
/// survivor for `compute_unconsumed_queued_prompts` and resurrect it at the end of the thread.
pub(crate) fn drop_echoed_prompts(prompted: &mut Vec<PromptEventEntry>, echoed: &HashSet<i64>) {
    let Some(&max_echoed_seq) = echoed.iter().max() else {
        return;
    };
    prompted.retain(|p| p.seq > max_echoed_seq);
}

fn overlay_unconsumed_prompted_events(
    state: &AppState,
    spec: &metrodeck_protocol::AgentSessionSpec,
    messages: &mut Vec<TranscriptMessage>,
) {
    overlay_unconsumed_prompted_events_with_prior(state, spec, messages, None);
}

fn overlay_unconsumed_prompted_events_with_prior(
    state: &AppState,
    spec: &metrodeck_protocol::AgentSessionSpec,
    messages: &mut Vec<TranscriptMessage>,
    prior_messages: Option<&[TranscriptMessage]>,
) {
    // When the session is Idle / Stopped / Error, never pin stale Claude `live_queue` overlays
    // (`claude-q-*`, `queued: true`) from a cached transcript parse at the bottom.
    if matches!(
        spec.status,
        metrodeck_protocol::EntityStatus::Idle
            | metrodeck_protocol::EntityStatus::Stopped
            | metrodeck_protocol::EntityStatus::Error
    ) {
        messages.retain(|m| !(m.queued && m.id.starts_with("claude-q-")));
    }

    let Ok(events) = state.store.list_events_for_entity_by_types(
        &spec.entity_id,
        OVERLAY_EVENT_TYPES,
        500,
    ) else {
        return;
    };

    // Stamp identity before deciding anything: the question below is "has this prompt been echoed
    // yet", and that is only answerable exactly once the entries carry their command ids.
    let receipts = receipts_for_agent(&state.store, &spec.entity_id);
    annotate_prompt_receipts(messages, &receipts);
    let mut echoed_seqs = echoed_prompt_event_seqs(messages, &receipts);

    let mut reset_seq: i64 = 0;
    let mut retracted_seqs: HashSet<i64> = HashSet::new();
    for ev in &events {
        if ev.entity_id.as_deref() != Some(spec.entity_id.as_str()) {
            continue;
        }
        match ev.event_type.as_str() {
            "agent.prompt_retracted" => {
                if let Some(seq) = ev.payload.get("retracted_seq").and_then(|v| v.as_i64()) {
                    retracted_seqs.insert(seq);
                }
            }
            "agent.integration_updated"
            | "agent.session_restarted"
            | "agent.session_reset"
            | "agent.restarted" => {
                reset_seq = reset_seq.max(ev.seq);
            }
            "agent.status_changed" => {
                let is_interrupted = ev
                    .payload
                    .get("interrupted")
                    .and_then(|v| v.as_bool())
                    == Some(true);
                let is_idle = ev
                    .payload
                    .get("status")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| s.eq_ignore_ascii_case("idle"));
                if is_interrupted || is_idle {
                    reset_seq = reset_seq.max(ev.seq);
                }
            }
            _ => {}
        }
    }

    let mut prompted: Vec<PromptEventEntry> = Vec::new();
    for ev in events {
        if ev.seq <= reset_seq
            || ev.entity_id.as_deref() != Some(spec.entity_id.as_str())
            || retracted_seqs.contains(&ev.seq)
        {
            continue;
        }
        if ev.event_type == "agent.prompted" {
            if let Some(p) = ev.payload.get("prompt").and_then(|x| x.as_str()) {
                let trimmed = p.trim();
                if !trimmed.is_empty() && !is_local_slash_command(trimmed) {
                    prompted.push(PromptEventEntry {
                        seq: ev.seq,
                        text: trimmed.to_string(),
                        created_at: ev.created_at,
                    });
                }
            }
        }
    }

    // Anything already echoed (and anything older than the newest echoed prompt) is dropped
    // before the text matching below ever sees it.
    drop_echoed_prompts(&mut prompted, &echoed_seqs);

    // When `messages` is a tail slice (`prior_messages` is `Some`), prevent prompts that scrolled
    // past the tail window (`limit + 64`) from ever resurrecting as unechoed `pending-ev-*` items.
    if !prompted.is_empty() {
        if let Some(prior) = prior_messages {
            if !prior.is_empty() {
                let window_floor_ts = messages
                    .iter()
                    .filter_map(|m| m.created_at.as_deref().and_then(parse_transcript_timestamp))
                    .min()
                    .or_else(|| {
                        prior
                            .iter()
                            .rev()
                            .filter_map(|m| {
                                m.created_at.as_deref().and_then(parse_transcript_timestamp)
                            })
                            .next()
                    });
                if let Some(floor) = window_floor_ts {
                    prompted.retain(|p| p.created_at >= floor);
                }
                // Handle prompts near the tail-slice boundary (within clock slack) or transcripts
                // lacking timestamps by checking whether they already echoed inside `prior`.
                let check_prior_keys = !prompted.is_empty()
                    && (window_floor_ts.is_none()
                        || window_floor_ts.is_some_and(|floor| {
                            let boundary =
                                floor + chrono::Duration::seconds(RECEIPT_CLOCK_SLACK_SECS);
                            prompted.iter().any(|p| p.created_at <= boundary)
                        }));
                if check_prior_keys {
                    let prior_user_keys: HashSet<String> = prior
                        .iter()
                        .filter(|m| m.role == "user")
                        .map(message_prompt_match_key)
                        .filter(|k| !k.is_empty())
                        .collect();
                    for p in &prompted {
                        let eligible = match window_floor_ts {
                            None => true,
                            Some(floor) => {
                                p.created_at
                                    <= floor + chrono::Duration::seconds(RECEIPT_CLOCK_SLACK_SECS)
                            }
                        };
                        if eligible {
                            let pk = prompt_match_key(&p.text);
                            if !pk.is_empty() && prior_user_keys.contains(&pk) {
                                echoed_seqs.insert(p.seq);
                            }
                        }
                    }
                    drop_echoed_prompts(&mut prompted, &echoed_seqs);
                }
            }
        }
    }

    let is_active = spec.status.is_busy();
    let mut queued =
        compute_unconsumed_queued_prompts(messages, &prompted, is_active, chrono::Utc::now());
    // Attach parsed image URLs AND exact `command_id` receipts onto overlaid pending prompts
    // so both tmux and ACP clients settle optimistic bubbles by identity on the very first poll
    // (eliminating the text-matching ambiguity window and preventing duplicate bubbles).
    for msg in &mut queued {
        if let Some(seq_str) = msg.id.strip_prefix("pending-ev-") {
            if let Ok(seq) = seq_str.parse::<i64>() {
                if let Some(raw) = prompted.iter().find(|p| p.seq == seq) {
                    let imgs = extract_attached_image_urls(&raw.text, &spec.entity_id);
                    if !imgs.is_empty() {
                        msg.images = imgs;
                    }
                }
                if msg.command_id.is_none() {
                    if let Some(rcpt) = receipts.iter().find(|r| r.event_seq == Some(seq)) {
                        msg.command_id = Some(rcpt.command_id.clone());
                    }
                }
            }
        }
    }
    messages.extend(queued);
}

fn build_event_fallback(state: &AppState, agent_id: &str) -> Vec<TranscriptMessage> {
    let Ok(events) = state.store.list_events_for_entity(agent_id, 500) else {
        return vec![];
    };
    let receipts = receipts_for_agent(&state.store, agent_id);
    let mut out = Vec::new();
    for ev in events {
        if ev.entity_id.as_deref() != Some(agent_id) {
            continue;
        }
        match ev.event_type.as_str() {
            "agent.prompted" => {
                if let Some(p) = ev.payload.get("prompt").and_then(|x| x.as_str()) {
                    let images = extract_attached_image_urls(p, agent_id);
                    let text = strip_attached_image_markers(p);
                    let command_id = receipts
                        .iter()
                        .find(|r| r.event_seq == Some(ev.seq))
                        .map(|r| r.command_id.clone());
                    if !text.is_empty() || !images.is_empty() {
                        out.push(TranscriptMessage {
                            id: format!("ev-{}", ev.seq),
                            role: "user".into(),
                            text,
                            thinking: None,
                            tool_calls: vec![],
                            model: None,
                            created_at: Some(ev.created_at.to_rfc3339()),
                            queued: false,
                            images,
                            command_id,
                        });
                    }
                }
            }
            "agent.output" => {
                if let Some(t) = ev.payload.get("output").and_then(|x| x.as_str()) {
                    let ok = ev.payload.get("ok").and_then(|x| x.as_bool()).unwrap_or(true);
                    out.push(TranscriptMessage {
                        id: format!("ev-{}", ev.seq),
                        role: if ok { "assistant" } else { "error" }.into(),
                        text: t.to_string(),
                        thinking: None,
                        tool_calls: vec![],
                        model: None,
                        created_at: Some(ev.created_at.to_rfc3339()),
                        queued: false,
                        images: vec![],
                        command_id: None,
                    });
                }
            }
            _ => {}
        }
    }
    out
}

const ACP_SEAM_CLOCK_SLACK_SECS: i64 = 30;

/// Compute the starting index on `disk` for tail-only ACP transcript reads so we never slice past
/// the live ACP session's anchor timestamp (which would corrupt `total_count` and hide disk blocks
/// belonging to the live-owned turn).
fn acp_tail_window_start(
    disk: &[TranscriptMessage],
    live: &[TranscriptMessage],
    lim: usize,
) -> usize {
    let disk_len = disk.len();
    let mut window_start =
        disk_len.saturating_sub(lim.saturating_add(live.len()).saturating_add(64));
    if window_start == 0 || live.is_empty() {
        return window_start;
    }
    let live_first_ts = live
        .first()
        .and_then(|m| m.created_at.as_deref())
        .and_then(parse_transcript_timestamp)
        .or_else(|| {
            live.iter()
                .filter_map(|m| m.created_at.as_deref().and_then(parse_transcript_timestamp))
                .next()
        });
    if let Some(anchor_ts) = live_first_ts {
        let safe_floor = anchor_ts - chrono::Duration::seconds(ACP_SEAM_CLOCK_SLACK_SECS);
        if let Some(first_overlap_idx) = disk.iter().position(|m| {
            m.created_at
                .as_deref()
                .and_then(parse_transcript_timestamp)
                .is_some_and(|ts| ts >= safe_floor)
        }) {
            window_start = window_start.min(first_overlap_idx.saturating_sub(1));
        }
    }
    window_start
}

fn same_acp_seam_msg(a: &TranscriptMessage, b: &TranscriptMessage) -> bool {
    if a.role != b.role {
        return false;
    }
    if let (Some(ts_a), Some(ts_b)) = (
        a.created_at.as_deref().and_then(parse_transcript_timestamp),
        b.created_at.as_deref().and_then(parse_transcript_timestamp),
    ) {
        let max_skew = if a.role == "user" {
            ACP_SEAM_CLOCK_SLACK_SECS
        } else {
            300
        };
        if (ts_b - ts_a).num_seconds().abs() > max_skew {
            return false;
        }
    }
    if a.role == "user" {
        let ka = message_prompt_match_key(a);
        let kb = message_prompt_match_key(b);
        !ka.is_empty() && ka == kb
    } else {
        a.text.trim() == b.text.trim()
    }
}

fn same_acp_anchor_msg(disk_msg: &TranscriptMessage, anchor: &TranscriptMessage) -> bool {
    if disk_msg.role != anchor.role {
        return false;
    }
    if anchor.role == "user" {
        let ka = message_prompt_match_key(anchor);
        let kd = message_prompt_match_key(disk_msg);
        !ka.is_empty() && ka == kd
    } else {
        let ta = anchor.text.trim();
        let td = disk_msg.text.trim();
        !ta.is_empty() && !td.is_empty() && ta == td
    }
}

/// Merge the canonical on-disk runtime transcript with the live in-memory ACP stream.
///
/// The two sources describe the same turns at different granularity: the live ACP handle
/// accumulates an entire turn into ONE assistant message, while the on-disk JSONL splits that
/// same turn into one message per content-block group (text, tool_use, post-tool text, ...).
/// Overlaying the live aggregate onto the disk tail therefore rendered every assistant text
/// block emitted *before* a tool call twice.
///
/// Instead, pick a single owner per turn: live is authoritative from the first message it owns
/// onward (it is the streaming source of truth), disk is authoritative for everything before.
/// The cut point anchors on `live.first()` — matching disk's copy of that message within ±30s
/// using normalized prompt text (for user messages) or trimmed text (for assistant messages) so
/// slight disk/live timestamp skew never leaves split assistant blocks duplicated across the seam.
pub(crate) fn merge_acp_disk_and_live_messages(
    disk: Vec<TranscriptMessage>,
    live: Vec<TranscriptMessage>,
) -> Vec<TranscriptMessage> {
    if live.is_empty() {
        return disk;
    }
    if disk.is_empty() {
        return live;
    }

    let parse_ts = |m: &TranscriptMessage| -> Option<chrono::DateTime<chrono::Utc>> {
        m.created_at
            .as_deref()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&chrono::Utc))
    };

    // Anchor on `live.first()` so leading assistant messages (e.g. when `retained` was sliced by
    // `RETAINED_MAX_MESSAGES`) never get prepended on top of disk's copy of the same messages.
    let Some(anchor) = live.first() else {
        return disk;
    };

    let slack = chrono::Duration::seconds(ACP_SEAM_CLOCK_SLACK_SECS);
    let cut = match parse_ts(anchor) {
        Some(anchor_ts) => {
            let min_ts = anchor_ts - slack;
            let max_ts = anchor_ts + slack;
            // 1. Prefer an exact role + normalized-content match within ±30s of `anchor_ts`
            //    (latest match with `ts <= anchor_ts`, else earliest match with `ts > anchor_ts`).
            //    Cutting right AT disk's copy of the anchoring message drops the entire live-owned
            //    turn (including any differently-split multi-step assistant blocks) in one shot.
            let near_exact = disk
                .iter()
                .rposition(|m| {
                    same_acp_anchor_msg(m, anchor)
                        && parse_ts(m).is_some_and(|ts| ts >= min_ts && ts <= anchor_ts)
                })
                .or_else(|| {
                    disk.iter().position(|m| {
                        same_acp_anchor_msg(m, anchor)
                            && parse_ts(m).is_some_and(|ts| ts > anchor_ts && ts <= max_ts)
                    })
                });
            // 2. If `live` starts with an accumulated `assistant` message whose text starts with
            //    an earlier disk split block within `[anchor_ts - 30s, anchor_ts]`, cut there too.
            let near_assistant_prefix = if near_exact.is_none() && anchor.role == "assistant" {
                let anchor_t = anchor.text.trim();
                if anchor_t.is_empty() {
                    None
                } else {
                    disk.iter().rposition(|m| {
                        m.role == "assistant"
                            && !m.text.trim().is_empty()
                            && anchor_t.starts_with(m.text.trim())
                            && parse_ts(m).is_some_and(|ts| ts >= min_ts && ts <= anchor_ts)
                    })
                }
            } else {
                None
            };
            near_exact
                .or(near_assistant_prefix)
                .or_else(|| {
                    // 3. Fall back to the first disk entry stamped at or after `anchor_ts`.
                    disk.iter()
                        .position(|m| parse_ts(m).is_some_and(|ts| ts >= anchor_ts))
                })
                .or_else(|| {
                    // 4. Only fall back to timestamp-less text anchor when disk carries no
                    //    timestamps at all; otherwise all of `disk` strictly predates `live`.
                    if disk.iter().all(|m| parse_ts(m).is_none()) {
                        disk.iter().rposition(|m| same_acp_anchor_msg(m, anchor))
                    } else {
                        None
                    }
                })
        }
        None => disk.iter().rposition(|m| same_acp_anchor_msg(m, anchor)),
    };

    let mut merged = match cut {
        Some(idx) => disk[..idx].to_vec(),
        None => disk,
    };

    // Remove any overlap at the seam before joining.
    //
    // Deliberately a seam operation rather than a global dedup: it only ever drops a run of disk
    // entries that the live side is about to restate, so a genuinely repeated prompt earlier in
    // the conversation cannot be swallowed. It also fixes the `cut == None` case, where every
    // live turn was appended on top of a full disk history.
    let overlap = seam_overlap_len(&merged, &live);
    merged.truncate(merged.len() - overlap);

    merged.extend(live);
    merged
}

/// Length of the longest suffix of `head` that is also a prefix of `tail`, comparing role and
/// normalized prompt text (for user messages) or trimmed text (for other roles).
fn seam_overlap_len(head: &[TranscriptMessage], tail: &[TranscriptMessage]) -> usize {
    let max = head.len().min(tail.len());
    // Longest first: a two-turn overlap must not be reported as a one-turn overlap.
    (1..=max)
        .rev()
        .find(|&n| {
            let h = &head[head.len() - n..];
            h.iter().zip(tail.iter()).all(|(a, b)| same_acp_seam_msg(a, b))
        })
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(role: &str, text: &str, ts: &str) -> TranscriptMessage {
        TranscriptMessage {
            id: format!("{role}-{text}-{ts}"),
            role: role.into(),
            text: text.into(),
            thinking: None,
            tool_calls: Vec::new(),
            model: None,
            created_at: Some(ts.into()),
            queued: false,
            images: Vec::new(),
            command_id: None,
        }
    }



    /// The operator saw their own prompt twice, with no reply under the second copy.
    ///
    /// Claude writes its own JSONL record for a prompt and the ACP layer stamps its in-memory
    /// copy separately. When the ACP stamp is the later of the two, the cut — "first disk entry
    /// at or after the live session's first message" — steps over the disk copy of that prompt
    /// and lands on the assistant reply, so the disk copy is kept AND the live copy appended.
    #[test]
    fn acp_merge_does_not_double_a_prompt_when_the_live_stamp_is_later_than_disk() {
        let disk = vec![
            msg("user", "old question", "2026-12-11T09:00:00Z"),
            msg("assistant", "old answer", "2026-12-11T09:00:05Z"),
            msg("user", "live question", "2026-12-11T10:00:00Z"),
            msg("assistant", "live answer", "2026-12-11T10:00:09Z"),
        ];
        let live = vec![
            msg("user", "live question", "2026-12-11T10:00:01Z"),
            msg("assistant", "live answer", "2026-12-11T10:00:09Z"),
        ];
        let merged = merge_acp_disk_and_live_messages(disk, live);
        assert_eq!(
            merged.iter().filter(|m| m.text.trim() == "live question").count(),
            1,
            "the prompt must appear once, got: {merged:#?}"
        );
        assert_eq!(merged.len(), 4);
        assert_eq!(merged[0].text, "old question", "history before the live session is kept");
    }

    #[test]
    fn acp_merge_does_not_double_turns_when_no_cut_can_be_found() {
        // With neither a timestamp nor a text match for the anchor, the cut is `None` and the
        // whole disk history used to be kept with every live turn appended on top of it.
        let disk = vec![
            msg("user", "old question", "2026-12-11T09:00:00Z"),
            msg("assistant", "old answer", "2026-12-11T09:00:05Z"),
            msg("user", "live question", "2026-12-11T10:00:00Z"),
            msg("assistant", "live answer", "2026-12-11T10:00:09Z"),
        ];
        let live = vec![
            TranscriptMessage {
                created_at: None,
                ..msg("user", "live question", "ignored")
            },
            TranscriptMessage {
                created_at: None,
                ..msg("assistant", "live answer", "ignored")
            },
        ];
        let merged = merge_acp_disk_and_live_messages(disk, live);
        assert_eq!(merged.len(), 4, "no turn should be doubled: {merged:#?}");
        assert_eq!(
            merged.iter().filter(|m| m.text.trim() == "live question").count(),
            1
        );
    }

    #[test]
    fn acp_merge_removes_a_multi_turn_overlap_not_just_the_last_message() {
        // Two whole turns restated by the live side. Removing only the final message would leave
        // the earlier one doubled, which is why the overlap search runs longest-first.
        let disk = vec![
            msg("user", "q1", "2026-12-11T10:00:00Z"),
            msg("assistant", "a1", "2026-12-11T10:00:05Z"),
            msg("user", "q2", "2026-12-11T10:01:00Z"),
            msg("assistant", "a2", "2026-12-11T10:01:05Z"),
        ];
        let live = vec![
            msg("user", "q1", "2026-12-11T10:00:01Z"),
            msg("assistant", "a1", "2026-12-11T10:00:05Z"),
            msg("user", "q2", "2026-12-11T10:01:01Z"),
            msg("assistant", "a2", "2026-12-11T10:01:05Z"),
        ];
        let merged = merge_acp_disk_and_live_messages(disk, live);
        assert_eq!(merged.len(), 4, "each turn once: {merged:#?}");
        assert_eq!(merged.iter().filter(|m| m.text.trim() == "q1").count(), 1);
        assert_eq!(merged.iter().filter(|m| m.text.trim() == "q2").count(), 1);
    }

    #[test]
    fn acp_merge_takes_the_longest_overlap_when_several_lengths_match() {
        // Back-to-back identical prompts make a 1-long and a 2-long overlap both valid. Taking
        // the shorter one leaves the earlier copy doubled, so the search runs longest-first.
        let disk = vec![
            msg("assistant", "ready", "2026-12-11T09:59:00Z"),
            msg("user", "go", "2026-12-11T10:00:00Z"),
            msg("user", "go", "2026-12-11T10:00:02Z"),
        ];
        let live = vec![
            msg("user", "go", "2026-12-11T10:00:01Z"),
            msg("user", "go", "2026-12-11T10:00:03Z"),
        ];
        let merged = merge_acp_disk_and_live_messages(disk, live);
        assert_eq!(
            merged.iter().filter(|m| m.text.trim() == "go").count(),
            2,
            "two prompts were sent, so two must survive — not three: {merged:#?}"
        );
    }

    #[test]
    fn acp_merge_seam_matching_requires_the_same_role() {
        // Same text from different speakers is not the same turn. The disk tail ends with the
        // assistant saying "ok" and the live side opens with the operator saying "ok" — matching
        // on text alone would treat that as a restated turn and delete the agent's reply.
        //
        // Shaped so the seam is what decides: the anchor matches no disk timestamp and no disk
        // USER text, so the cut keeps all of disk and the overlap check is the only thing left.
        let disk = vec![
            msg("user", "what now", "2026-12-11T10:00:00Z"),
            msg("assistant", "ok", "2026-12-11T10:00:05Z"),
        ];
        let live = vec![
            msg("user", "ok", "2026-12-11T10:00:06Z"),
            msg("assistant", "done", "2026-12-11T10:00:10Z"),
        ];
        let merged = merge_acp_disk_and_live_messages(disk, live);
        assert!(
            merged.iter().any(|m| m.role == "assistant" && m.text.trim() == "ok"),
            "the agent's reply is not an overlap with a user message: {merged:#?}"
        );
        assert_eq!(merged.len(), 4, "nothing should be dropped: {merged:#?}");
    }

    #[test]
    fn acp_merge_keeps_a_genuinely_repeated_prompt_from_earlier_in_the_conversation() {
        // The counterweight. Asking the same thing twice is normal, and the seam removal must only
        // ever drop entries the live side is about to restate — never an earlier identical turn.
        let disk = vec![
            msg("user", "run the tests", "2026-12-11T09:00:00Z"),
            msg("assistant", "all green", "2026-12-11T09:00:05Z"),
            msg("user", "run the tests", "2026-12-11T10:00:00Z"),
            msg("assistant", "all green", "2026-12-11T10:00:05Z"),
        ];
        let live = vec![
            msg("user", "run the tests", "2026-12-11T10:00:01Z"),
            msg("assistant", "all green", "2026-12-11T10:00:05Z"),
        ];
        let merged = merge_acp_disk_and_live_messages(disk, live);
        assert_eq!(
            merged.iter().filter(|m| m.text.trim() == "run the tests").count(),
            2,
            "the earlier identical turn is history and must survive: {merged:#?}"
        );
        assert_eq!(merged.len(), 4);
    }

    #[test]
    fn acp_merge_never_duplicates_assistant_text_emitted_before_a_tool_call() {
        // Disk splits the turn: pre-tool text lands in its own assistant message.
        let disk = vec![
            msg("user", "so whats next?", "2026-12-06T14:18:00Z"),
            msg("assistant", "Next is the ACP guard.", "2026-12-06T14:18:01Z"),
            msg("assistant", "Confirmed the chain.", "2026-12-06T14:18:09Z"),
        ];
        // Live accumulates the whole turn into one assistant message.
        let live = vec![
            msg("user", "so whats next?", "2026-12-06T14:18:00Z"),
            msg(
                "assistant",
                "Next is the ACP guard.Confirmed the chain.",
                "2026-12-06T14:18:00Z",
            ),
        ];

        let merged = merge_acp_disk_and_live_messages(disk, live);
        assert_eq!(merged.len(), 2, "merged: {merged:#?}");
        assert_eq!(merged[0].role, "user");
        assert_eq!(merged[1].text, "Next is the ACP guard.Confirmed the chain.");
        assert_eq!(
            merged
                .iter()
                .filter(|m| m.text.contains("Next is the ACP guard."))
                .count(),
            1,
            "pre-tool assistant text must appear exactly once"
        );
    }

    #[test]
    fn acp_merge_keeps_history_before_the_live_session_and_handles_repeated_prompts() {
        let disk = vec![
            msg("user", "continue", "2026-12-06T10:00:00Z"),
            msg("assistant", "first answer", "2026-12-06T10:00:01Z"),
            msg("user", "continue", "2026-12-06T14:00:00Z"),
            msg("assistant", "second answer", "2026-12-06T14:00:01Z"),
        ];
        let live = vec![
            msg("user", "continue", "2026-12-06T14:00:00Z"),
            msg("assistant", "second answer streamed", "2026-12-06T14:00:00Z"),
        ];

        let merged = merge_acp_disk_and_live_messages(disk, live);
        assert_eq!(merged.len(), 4, "merged: {merged:#?}");
        assert_eq!(merged[1].text, "first answer");
        assert_eq!(merged[3].text, "second answer streamed");
        assert_eq!(
            merged.iter().filter(|m| m.role == "user").count(),
            2,
            "the repeated prompt must not be duplicated"
        );
    }

    #[test]
    fn acp_merge_falls_back_to_text_anchor_without_timestamps() {
        let mut disk = vec![
            msg("user", "hello", "2026-12-06T09:00:00Z"),
            msg("assistant", "hi", "2026-12-06T09:00:01Z"),
        ];
        for m in disk.iter_mut() {
            m.created_at = None;
        }
        let mut live = vec![
            msg("user", "hello", "2026-12-06T09:00:00Z"),
            msg("assistant", "hi there", "2026-12-06T09:00:00Z"),
        ];
        for m in live.iter_mut() {
            m.created_at = None;
        }

        let merged = merge_acp_disk_and_live_messages(disk, live);
        assert_eq!(merged.len(), 2, "merged: {merged:#?}");
        assert_eq!(merged[1].text, "hi there");
    }

    #[test]
    fn acp_merge_passes_through_when_either_side_is_empty() {
        let disk = vec![msg("user", "only disk", "2026-12-06T09:00:00Z")];
        let live = vec![msg("user", "only live", "2026-12-06T09:00:00Z")];

        assert_eq!(
            merge_acp_disk_and_live_messages(disk.clone(), Vec::new()).len(),
            1
        );
        assert_eq!(
            merge_acp_disk_and_live_messages(Vec::new(), live.clone())[0].text,
            "only live"
        );
    }

    #[test]
    fn extracts_clean_agy_user_request_without_metadata() {
        let raw = "<USER_REQUEST>\ndo a 10 second timer\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-11-29\n</ADDITIONAL_METADATA>";
        assert_eq!(extract_agy_user_request(raw), "do a 10 second timer");
    }

    #[test]
    fn overlays_queued_agy_prompts_and_clears_when_dequeued_as_combined_batch() {
        let now = chrono::Utc::now();
        let prompted = vec![
            PromptEventEntry { seq: 1, text: "How are things".into(), created_at: now },
            PromptEventEntry { seq: 2, text: "Test".into(), created_at: now },
            PromptEventEntry { seq: 3, text: "What".into(), created_at: now },
        ];

        // While AGY is still working on turn 1, "Test" and "What" aren't in transcript.jsonl yet.
        let mid_turn = vec![TranscriptMessage {
            id: "agy-0".into(),
            role: "user".into(),
            text: "How are things".into(),
            thinking: None,
            tool_calls: vec![],
            model: None,
            created_at: None,
            queued: false,
            images: vec![],
            command_id: None,
        }];
        let queued = compute_unconsumed_queued_prompts(&mid_turn, &prompted, true, now);
        assert_eq!(queued.len(), 2);
        assert_eq!(queued[0].text, "Test");
        assert!(!queued[0].queued);
        assert_eq!(queued[1].text, "What");
        assert!(!queued[1].queued);

        // Once AGY dequeues both into a single newline-joined USER_INPUT, zero duplicates remain.
        let after_dequeue = vec![
            mid_turn[0].clone(),
            TranscriptMessage {
                id: "agy-2".into(),
                role: "user".into(),
                text: "Test\nWhat".into(),
                thinking: None,
                tool_calls: vec![],
                model: None,
                created_at: None,
                queued: false,
                images: vec![],
                command_id: None,
            },
        ];
        let queued_after = compute_unconsumed_queued_prompts(&after_dequeue, &prompted, true, now);
        assert!(queued_after.is_empty());
    }

    #[test]
    fn parses_claude_live_queue_and_absorbed_queued_attachments() {
        let jsonl = r#"
{"type":"user","timestamp":"2026-11-29T10:43:50Z","message":{"role":"user","content":"first"}}
{"type":"queue-operation","operation":"enqueue","timestamp":"2026-11-29T10:43:51Z","content":"second"}
{"type":"queue-operation","operation":"enqueue","timestamp":"2026-11-29T10:43:52Z","content":"third"}
{"type":"queue-operation","operation":"remove","timestamp":"2026-11-29T10:43:53Z","content":"second"}
{"type":"attachment","timestamp":"2026-11-29T10:43:53Z","attachment":{"type":"queued_command","prompt":"second","timestamp":"2026-11-29T10:43:51Z"}}
"#;
        let msgs = parse_claude_transcript_str(jsonl).unwrap();
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[0].text, "first");
        assert!(!msgs[0].queued);
        assert_eq!(msgs[1].text, "second");
        assert!(!msgs[1].queued);
        assert_eq!(msgs[2].text, "third");
        assert!(msgs[2].queued);
    }

    #[test]
    fn delivered_prompt_drops_its_queue_entry_even_without_a_remove_op() {
        // Claude does not always log a `remove` that matches the prompt it just consumed. When it
        // does not, the stale `live_queue` entry used to be emitted as a `queued: true` overlay
        // beside the delivered message — the same prompt on screen twice, and not transiently.
        let jsonl = r#"
{"type":"user","timestamp":"2026-12-10T10:00:00Z","message":{"role":"user","content":"first"}}
{"type":"queue-operation","operation":"enqueue","timestamp":"2026-12-10T10:00:01Z","content":"second"}
{"type":"user","timestamp":"2026-12-10T10:00:02Z","message":{"role":"user","content":"second"}}
"#;
        let msgs = parse_claude_transcript_str(jsonl).unwrap();
        assert_eq!(
            msgs.len(),
            2,
            "delivered prompt must not also appear as a queued overlay, got: {msgs:#?}"
        );
        assert_eq!(msgs[1].text, "second");
        assert!(!msgs[1].queued);
    }

    #[test]
    fn identical_prompt_sent_twice_keeps_the_copy_that_is_still_waiting() {
        // Only the earliest matching entry is consumed, so the second send stays in the queue.
        let jsonl = r#"
{"type":"queue-operation","operation":"enqueue","timestamp":"2026-12-10T10:00:01Z","content":"ping"}
{"type":"queue-operation","operation":"enqueue","timestamp":"2026-12-10T10:00:02Z","content":"ping"}
{"type":"user","timestamp":"2026-12-10T10:00:03Z","message":{"role":"user","content":"ping"}}
"#;
        let msgs = parse_claude_transcript_str(jsonl).unwrap();
        assert_eq!(msgs.len(), 2, "one delivered, one still queued, got: {msgs:#?}");
        assert!(!msgs[0].queued);
        assert!(msgs[1].queued);
        assert_eq!(msgs[1].text, "ping");
    }

    #[test]
    fn a_remove_for_an_unknown_prompt_still_drains_fifo() {
        // The `remove` content does not match anything queued (its enqueue was filtered as an
        // internal envelope), so the oldest entry is dropped rather than nothing at all.
        let jsonl = r#"
{"type":"queue-operation","operation":"enqueue","timestamp":"2026-12-10T10:00:01Z","content":"alpha"}
{"type":"queue-operation","operation":"enqueue","timestamp":"2026-12-10T10:00:02Z","content":"beta"}
{"type":"queue-operation","operation":"remove","timestamp":"2026-12-10T10:00:03Z","content":"never-enqueued"}
"#;
        let msgs = parse_claude_transcript_str(jsonl).unwrap();
        assert_eq!(msgs.len(), 1, "expected only beta still queued, got: {msgs:#?}");
        assert_eq!(msgs[0].text, "beta");
        assert!(msgs[0].queued);
    }

    #[test]
    fn filters_internal_task_notification_and_system_reminder_xml_envelopes() {
        let jsonl = r#"
{"type":"user","timestamp":"2026-11-30T17:45:00Z","message":{"role":"user","content":"Check tools"}}
{"type":"assistant","timestamp":"2026-11-30T17:45:05Z","message":{"role":"assistant","model":"claude-opus-5","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"echo hi"}}]}}
{"type":"queue-operation","operation":"enqueue","timestamp":"2026-11-30T17:45:06Z","content":"<task-notification>\n<task-id>abc</task-id>\n<summary>tick 1</summary>\n</task-notification>"}
{"type":"attachment","timestamp":"2026-11-30T17:45:07Z","attachment":{"type":"queued_command","prompt":"<task-notification>\n<task-id>abc</task-id>\n<summary>tick 1</summary>\n</task-notification>","timestamp":"2026-11-30T17:45:06Z"}}
{"type":"user","timestamp":"2026-11-30T17:45:08Z","message":{"role":"user","content":"<system-reminder>internal note</system-reminder>"}}
{"type":"assistant","timestamp":"2026-11-30T17:45:10Z","message":{"role":"assistant","model":"claude-opus-5","content":[{"type":"text","text":"All checks passed."}]}}
"#;
        let msgs = parse_claude_transcript_str(jsonl).unwrap();
        assert_eq!(
            msgs.len(),
            2,
            "expected real user + 1 unified assistant message (with tool call & reply), got: {msgs:#?}"
        );
        assert_eq!(msgs[0].role, "user");
        assert_eq!(msgs[0].text, "Check tools");
        assert_eq!(msgs[1].role, "assistant");
        assert_eq!(msgs[1].tool_calls.len(), 1);
        assert_eq!(msgs[1].text, "All checks passed.");
    }

    #[test]
    fn agy_pinned_conv_id_never_falls_back_to_other_session_transcript() {
        let dir = std::env::temp_dir().join(format!("ae-tr-agy-pin-{}", uuid::Uuid::new_v4()));
        let other_log = dir
            .join(".gemini")
            .join("antigravity-cli")
            .join("brain")
            .join("other-session-uuid")
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        std::fs::create_dir_all(other_log.parent().unwrap()).unwrap();
        std::fs::write(&other_log, "{\"type\":\"USER_INPUT\",\"content\":\"secret\"}\n").unwrap();

        // Pinned conversation ID that hasn't written a transcript yet MUST return None
        // rather than falling back to `other-session-uuid`!
        let found = find_agy_transcript(&dir, Some("my-pinned-uuid"), &HashSet::new(), None);
        assert!(
            found.is_none(),
            "pinned AGY conv_id must never steal another session's transcript, got: {found:?}"
        );

        // Once the pinned transcript exists, it resolves to that exact UUID.
        let pinned_log = dir
            .join(".gemini")
            .join("antigravity-cli")
            .join("brain")
            .join("my-pinned-uuid")
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        std::fs::create_dir_all(pinned_log.parent().unwrap()).unwrap();
        std::fs::write(&pinned_log, "{\"type\":\"USER_INPUT\",\"content\":\"hello\"}\n").unwrap();

        let found_pinned =
            find_agy_transcript(&dir, Some("my-pinned-uuid"), &HashSet::new(), None);
        assert_eq!(
            found_pinned.as_ref().map(|(cid, _)| cid.as_str()),
            Some("my-pinned-uuid")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn strips_image_markers_dedups_urls_and_prevents_duplicate_pending_bubbles() {
        assert_eq!(
            strip_attached_image_markers("[Attached image: /tmp/uploads/a.png]\nLook at this UI"),
            "Look at this UI"
        );
        assert_eq!(
            strip_attached_image_markers("[Attached image: /tmp/uploads/a.png]"),
            ""
        );

        // Deduplicate AGY uploaded image URLs when the same path appears twice in metadata
        let raw_meta = "<USER_REQUEST>\ncheck\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\n- /home/x/.user_uploaded/img1.png\n- /home/x/.user_uploaded/img1.png\n- /home/x/.user_uploaded/img2.png\n</ADDITIONAL_METADATA>";
        let urls = extract_agy_uploaded_images(raw_meta, "agent-1");
        assert_eq!(urls.len(), 2);

        // Matching an image+caption `agent.prompted` event against a parsed JSONL user message
        // (which has stripped caption + uploaded image URL) must NOT emit a duplicate pending bubble.
        let now = chrono::Utc::now();
        let prompted = vec![
            PromptEventEntry {
                seq: 10,
                text: "[Attached image: /tmp/uploads/screen.png]\nFix this layout".into(),
                created_at: now,
            },
            PromptEventEntry {
                seq: 11,
                text: "[Attached image: /tmp/uploads/only.png]".into(),
                created_at: now,
            },
        ];
        let parsed_from_jsonl = vec![
            TranscriptMessage {
                id: "agy-0".into(),
                role: "user".into(),
                text: "Fix this layout".into(),
                thinking: None,
                tool_calls: vec![],
                model: None,
                created_at: None,
                queued: false,
                images: vec!["/api/v1/agents/a1/media?path=%2Ftmp%2Fuploads%2Fscreen.png".into()],
                command_id: None,
            },
            TranscriptMessage {
                id: "agy-1".into(),
                role: "user".into(),
                text: String::new(),
                thinking: None,
                tool_calls: vec![],
                model: None,
                created_at: None,
                queued: false,
                images: vec!["/api/v1/agents/a1/media?path=%2Ftmp%2Fuploads%2Fonly.png".into()],
                command_id: None,
            },
        ];
        let pending = compute_unconsumed_queued_prompts(&parsed_from_jsonl, &prompted, true, now);
        assert!(
            pending.is_empty(),
            "expected zero duplicate pending bubbles for consumed image prompts, got: {pending:#?}"
        );
    }

    #[test]
    fn parses_codex_jsonl_messages_and_tool_calls() {
        let jsonl = r#"
{"timestamp":"2026-12-01T10:00:00Z","type":"session_meta","payload":{"id":"codex-uuid-1","model":"gpt-5-codex"}}
{"timestamp":"2026-12-01T10:00:01Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>ignored</environment_context>"},{"type":"input_text","text":"Run cargo test"}]}}
{"timestamp":"2026-12-01T10:00:02Z","type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"{\"command\":\"cargo test\"}"}}
{"timestamp":"2026-12-01T10:00:05Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"All tests passed."}]}}
"#;
        let msgs = parse_codex_transcript_str(jsonl, "codex-1").unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].role, "user");
        assert_eq!(msgs[0].text, "Run cargo test");
        assert_eq!(msgs[1].role, "assistant");
        assert_eq!(msgs[1].tool_calls.len(), 1);
        assert_eq!(msgs[1].tool_calls[0].name, "shell");
        assert_eq!(msgs[1].text, "All tests passed.");
    }

    #[test]
    fn detects_claude_jsonl_turn_state_awaiting_tool_result() {
        let awaiting = r#"
{"type":"assistant","message":{"id":"m1","stop_reason":"tool_use","content":[{"type":"tool_use","id":"tu_1","name":"Agent","input":{"prompt":"work"}}]}}
"#;
        let st1 = parse_claude_jsonl_turn_state_str(awaiting, 120);
        assert!(st1.awaiting_tool_result);
        assert_eq!(st1.last_stop_reason.as_deref(), Some("tool_use"));
        assert_eq!(st1.mtime_age_ms, 120);

        let done = r#"
{"type":"assistant","message":{"id":"m1","stop_reason":"tool_use","content":[{"type":"tool_use","id":"tu_1","name":"Agent","input":{"prompt":"work"}}]}}
{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu_1","content":"done"}]}}
{"type":"assistant","message":{"id":"m2","stop_reason":"end_turn","content":[{"type":"text","text":"Finished!"}]}}
"#;
        let st2 = parse_claude_jsonl_turn_state_str(done, 500);
        assert!(!st2.awaiting_tool_result);
        assert_eq!(st2.last_stop_reason.as_deref(), Some("end_turn"));

        let mid_stream = r#"
{"type":"assistant","message":{"id":"m1","stop_reason":"tool_use","content":[{"type":"tool_use","id":"tu_1","name":"Bash","input":{"command":"ls"}}]}}
{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu_1","content":"ok"}]}}
{"type":"assistant","message":{"id":"m2","stop_reason":null,"content":[{"type":"text","text":"Let me check one more thing:"}]}}
"#;
        let st3 = parse_claude_jsonl_turn_state_str(mid_stream, 200);
        assert!(st3.awaiting_tool_result);
        assert_eq!(st3.last_stop_reason, None);

        let after_tool_result = r#"
{"type":"assistant","message":{"id":"m1","stop_reason":"tool_use","content":[{"type":"tool_use","id":"tu_1","name":"Bash","input":{"command":"ls"}}]}}
{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu_1","content":"ok"}]}}
{"type":"attachment"}
"#;
        let st4 = parse_claude_jsonl_turn_state_str(after_tool_result, 300);
        assert!(st4.awaiting_tool_result);

        // An earlier orphaned tool_use must NOT keep a subsequent completed turn stuck in Working.
        let orphaned_then_done = r#"
{"type":"assistant","message":{"id":"m0","stop_reason":"tool_use","content":[{"type":"tool_use","id":"tu_old","name":"Bash","input":{"command":"sleep 10"}}]}}
{"type":"user","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user for tool use]"}]}}
{"type":"assistant","message":{"id":"m2","stop_reason":"end_turn","content":[{"type":"text","text":"Stopped."}]}}
{"type":"system","subtype":"turn_duration","durationMs":1400}
"#;
        let st5 = parse_claude_jsonl_turn_state_str(orphaned_then_done, 200);
        assert!(!st5.awaiting_tool_result);
        assert_eq!(st5.last_stop_reason.as_deref(), Some("end_turn"));

        // Interrupting mid-tool directly leaves the session NOT awaiting a tool result.
        let interrupted_directly = r#"
{"type":"assistant","message":{"id":"m1","stop_reason":"tool_use","content":[{"type":"tool_use","id":"tu_1","name":"Bash","input":{"command":"sleep 30"}}]}}
{"type":"user","message":{"role":"user","content":"[Request interrupted by user]"}}
"#;
        let st6 = parse_claude_jsonl_turn_state_str(interrupted_directly, 400);
        assert!(!st6.awaiting_tool_result);
        assert_eq!(st6.last_stop_reason.as_deref(), Some("interrupted"));
    }

    #[test]
    fn detects_agy_jsonl_turn_state_across_tools_and_completion() {
        let running_tool = r#"
{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","content":"check tests"}
{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[{"name":"run_command"}]}
"#;
        let st1 = parse_agy_jsonl_turn_state_str(running_tool, 100);
        assert!(st1.awaiting_tool_result);
        assert_eq!(st1.last_stop_reason.as_deref(), Some("tool_use"));

        let after_tool_output = r#"
{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[{"name":"run_command"}]}
{"step_index":3,"source":"MODEL","type":"GENERIC","status":"DONE","content":"ok"}
"#;
        let st2 = parse_agy_jsonl_turn_state_str(after_tool_output, 150);
        assert!(st2.awaiting_tool_result);

        let done_after_daemon = r#"
{"step_index":4,"source":"MODEL","type":"GENERIC","status":"RUNNING","content":"daemon started"}
{"step_index":5,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":"All tests passed!"}
"#;
        let st3 = parse_agy_jsonl_turn_state_str(done_after_daemon, 400);
        assert!(!st3.awaiting_tool_result);
        assert_eq!(st3.last_stop_reason.as_deref(), Some("end_turn"));
    }

    #[test]
    fn paginate_messages_recent_first_pages_newest_then_older_cleanly() {
        let mk = |n: usize| -> Vec<TranscriptMessage> {
            (0..n)
                .map(|i| TranscriptMessage {
                    id: format!("m-{i}"),
                    role: if i % 2 == 0 { "user" } else { "assistant" }.into(),
                    text: format!("msg {i}"),
                    thinking: None,
                    tool_calls: vec![],
                    model: None,
                    created_at: None,
                    queued: false,
                    images: vec![],
                    command_id: None,
                })
                .collect()
        };

        // Initial recent-first page of 30 out of 100 -> indices 70..100
        let (p1, total, start1, more1) = paginate_messages_recent_first(mk(100), Some(30), None);
        assert_eq!(total, 100);
        assert_eq!(start1, 70);
        assert!(more1);
        assert_eq!(p1.len(), 30);
        assert_eq!(p1.first().unwrap().id, "m-70");
        assert_eq!(p1.last().unwrap().id, "m-99");

        // Second older page using before_index=70 -> indices 40..70
        let (p2, _, start2, more2) = paginate_messages_recent_first(mk(100), Some(30), Some(start1));
        assert_eq!(start2, 40);
        assert!(more2);
        assert_eq!(p2.first().unwrap().id, "m-40");
        assert_eq!(p2.last().unwrap().id, "m-69");

        // Final older page reaching index 0 -> has_more = false
        let (p3, _, start3, more3) = paginate_messages_recent_first(mk(100), Some(50), Some(start2));
        assert_eq!(start3, 0);
        assert!(!more3);
        assert_eq!(p3.len(), 40);
        assert_eq!(p3.first().unwrap().id, "m-0");
        assert_eq!(p3.last().unwrap().id, "m-39");

        // Backward compatible when limit is omitted -> full transcript
        let (full, full_total, full_start, full_more) =
            paginate_messages_recent_first(mk(100), None, None);
        assert_eq!(full.len(), 100);
        assert_eq!(full_total, 100);
        assert_eq!(full_start, 0);
        assert!(!full_more);
    }

    #[test]
    fn find_agy_transcript_prefers_full_untruncated_jsonl_over_compact() {
        let dir = std::env::temp_dir().join(format!("ae-tr-agy-full-{}", uuid::Uuid::new_v4()));
        let logs = dir
            .join(".gemini")
            .join("antigravity-cli")
            .join("brain")
            .join("conv-full-test")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&logs).unwrap();

        let compact = logs.join("transcript.jsonl");
        let full = logs.join("transcript_full.jsonl");
        std::fs::write(
            &compact,
            "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"content\":\"<truncated 1055 bytes>\"}\n",
        )
        .unwrap();

        // Falls back to transcript.jsonl when transcript_full.jsonl does not exist
        let (_, p_compact) = find_agy_transcript(&dir, Some("conv-full-test"), &HashSet::new(), None)
            .expect("should find compact transcript");
        assert_eq!(p_compact, compact);

        // Prefers transcript_full.jsonl once present so messages are never truncated
        std::fs::write(
            &full,
            "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"content\":\"Complete untruncated response\"}\n",
        )
        .unwrap();
        let (_, p_full) = find_agy_transcript(&dir, Some("conv-full-test"), &HashSet::new(), None)
            .expect("should find full transcript");
        assert_eq!(p_full, full);

        let msgs = parse_agy_transcript(&p_full, "agent-1").unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].text, "Complete untruncated response");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn jsonl_turn_state_extracts_live_activity_for_claude_and_agy() {
        // 1. Claude pending Bash tool_use -> Running shell · cargo test
        let claude_running = r#"{"type":"assistant","message":{"id":"m1","stop_reason":"tool_use","content":[{"type":"tool_use","id":"tu_1","name":"Bash","input":{"command":"cargo test --workspace"}}]}}"#;
        let st1 = parse_claude_jsonl_turn_state_str(claude_running, 200);
        let act1 = st1.active_activity.expect("bash activity");
        assert_eq!(act1.kind, "shell");
        assert_eq!(act1.label, "Running shell");
        assert_eq!(act1.detail.as_deref(), Some("cargo test --workspace"));

        // 2. Claude after tool_result arrives -> Thinking while processing output
        let claude_post_tool = format!(
            "{claude_running}\n{}",
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu_1","content":"ok"}]}}"#
        );
        let st2 = parse_claude_jsonl_turn_state_str(&claude_post_tool, 100);
        let act2 = st2.active_activity.expect("thinking after tool result");
        assert_eq!(act2.kind, "thinking");

        // 3. Claude end_turn -> None
        let claude_done = format!(
            "{claude_post_tool}\n{}",
            r#"{"type":"assistant","message":{"id":"m2","stop_reason":"end_turn","content":[{"type":"text","text":"All done."}]}}"#
        );
        let st3 = parse_claude_jsonl_turn_state_str(&claude_done, 100);
        assert!(st3.active_activity.is_none());

        // 4. AGY PLANNER_RESPONSE with pending tool_calls -> Editing file
        let agy_running = r#"{"type":"PLANNER_RESPONSE","status":"RUNNING","tool_calls":[{"name":"default_api:edit_file","args":{"Path":"/repo/ui/src/views/WorkView.vue"}}]}"#;
        let st4 = parse_agy_jsonl_turn_state_str(agy_running, 100);
        let act4 = st4.active_activity.expect("agy edit activity");
        assert_eq!(act4.kind, "edit");
        assert_eq!(act4.label, "Editing file");
        assert_eq!(act4.detail.as_deref(), Some("views/WorkView.vue"));

        // 5. AGY DONE without tool_calls -> None
        let agy_done = r#"{"type":"PLANNER_RESPONSE","status":"DONE","response":"Finished."}"#;
        let st5 = parse_agy_jsonl_turn_state_str(agy_done, 100);
        assert!(st5.active_activity.is_none());
    }

    #[tokio::test]
    async fn cold_tail_accepts_non_empty_tool_heavy_slice_without_full_file_fallback() {
        let dir = std::env::temp_dir().join(format!("ae-cold-tail-heavy-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tool-heavy-session.jsonl");

        // Write a >5 MB Claude JSONL file where each message is ~600 KB (tool-heavy logs),
        // so even the 4 MB expanded tail only holds ~6 messages (well below a requested `limit=50`).
        // Cold tail loading MUST accept this non-empty slice instead of rejecting to a full-file scan.
        let big_payload = "T".repeat(600_000);
        let mut buf = String::with_capacity(6_200_000);
        for i in 0..10 {
            buf.push_str(&format!(
                "{{\"type\":\"user\",\"timestamp\":\"2026-12-15T00:00:01Z\",\"message\":{{\"content\":\"heavy-turn-{i} {big_payload}\"}}}}\n"
            ));
        }
        assert!(buf.len() as u64 > TAIL_COLD_LOAD_EXPANDED_WINDOW_BYTES);
        std::fs::write(&path, &buf).unwrap();

        let direct_tail = parse_tail_slice_cold_sync(&path, &TranscriptCacheKind::Claude, 50)
            .expect("non-empty tool-heavy tail slice must NOT be rejected when msgs.len() < min_messages");
        assert!(!direct_tail.is_empty());
        assert!(direct_tail.len() < 50);
        assert!(direct_tail.last().unwrap().text.starts_with("heavy-turn-9"));

        let (tail_msgs, is_partial) = load_cached_or_tail_transcript(
            path.clone(),
            AgentRuntime::Claude,
            "agt-tool-heavy".into(),
            Some(50),
        )
        .await
        .unwrap();
        assert!(is_partial, "expected fast tail-only cold response even with <50 messages in tail");
        assert!(!tail_msgs.is_empty());
        assert!(tail_msgs.last().unwrap().text.starts_with("heavy-turn-9"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod prompt_identity_tests {
    use super::*;

    /// Resolving which transcript message a client's prompt became.
    ///
    /// Taken from a real failure: the same 150-character message was sent at 04:28 and again at
    /// 04:51, 22 minutes apart. Both echoes were in the transcript, byte-identical, and the client
    /// — which could only match on text inside a window — kept the first optimistic copy on screen
    /// for the whole 22 minutes, warned it had never been acknowledged, and so provoked the second
    /// send that produced the duplicate.
    fn user(id: &str, text: &str, created_at: &str) -> TranscriptMessage {
        TranscriptMessage {
            id: id.into(),
            role: "user".into(),
            text: text.into(),
            thinking: None,
            tool_calls: vec![],
            model: None,
            created_at: Some(created_at.into()),
            queued: false,
            images: vec![],
            command_id: None,
        }
    }

    fn receipt(command_id: &str, prompt: &str, delivered_at: &str) -> PromptReceipt {
        PromptReceipt {
            command_id: command_id.into(),
            prompt_norm: normalize_prompt_text(prompt),
            delivered_at: DateTime::parse_from_rfc3339(delivered_at)
                .unwrap()
                .with_timezone(&Utc),
            event_seq: None,
        }
    }

    const TMUX_MSG: &str = "Also we have a weird issue with tmux where sometimes the first message i send after a few minutes idle shows sent, but never ends up in the tmux chat.";

    #[test]
    fn a_prompt_is_stamped_with_the_command_that_delivered_it() {
        let mut msgs = vec![
            user("claude-1", "earlier thing", "2026-12-14T04:00:00Z"),
            user("claude-13413", TMUX_MSG, "2026-12-14T04:28:36Z"),
        ];
        annotate_prompt_receipts(
            &mut msgs,
            &[receipt("cmd-a", TMUX_MSG, "2026-12-14T04:28:36Z")],
        );
        assert_eq!(msgs[1].command_id.as_deref(), Some("cmd-a"));
        assert_eq!(msgs[0].command_id, None, "an unrelated message was claimed");
    }

    #[test]
    fn two_sends_of_identical_text_claim_their_own_echoes_in_order() {
        // THE regression. Text alone cannot tell these apart — that is why the client kept both a
        // stale optimistic copy and the real message on screen.
        let mut msgs = vec![
            user("claude-13413", TMUX_MSG, "2026-12-14T04:28:36Z"),
            user("claude-13721", TMUX_MSG, "2026-12-14T04:51:00Z"),
        ];
        annotate_prompt_receipts(
            &mut msgs,
            &[
                receipt("cmd-second", TMUX_MSG, "2026-12-14T04:51:00Z"),
                receipt("cmd-first", TMUX_MSG, "2026-12-14T04:28:36Z"),
            ],
        );
        // Oldest receipt claims the oldest matching echo, whatever order they arrive in.
        assert_eq!(msgs[0].command_id.as_deref(), Some("cmd-first"));
        assert_eq!(msgs[1].command_id.as_deref(), Some("cmd-second"));
    }

    #[test]
    fn a_receipt_never_claims_a_message_that_predates_it() {
        // The 22-minute-old echo of an earlier send must not satisfy a prompt sent just now, or
        // the new copy would vanish while its own message was still on its way.
        let mut msgs = vec![user("claude-13413", TMUX_MSG, "2026-12-14T04:28:36Z")];
        annotate_prompt_receipts(
            &mut msgs,
            &[receipt("cmd-late", TMUX_MSG, "2026-12-14T04:51:00Z")],
        );
        assert_eq!(msgs[0].command_id, None);
    }

    #[test]
    fn a_slightly_lagging_cli_clock_does_not_cost_a_message_its_identity() {
        // Agent CLIs stamp their own timestamps; a few seconds behind the daemon is normal and
        // must not drop the message back to text matching.
        let mut msgs = vec![user("claude-1", TMUX_MSG, "2026-12-14T04:28:30Z")];
        annotate_prompt_receipts(
            &mut msgs,
            &[receipt("cmd-a", TMUX_MSG, "2026-12-14T04:28:36Z")],
        );
        assert_eq!(msgs[0].command_id.as_deref(), Some("cmd-a"));
    }

    #[test]
    fn a_wildly_early_entry_is_still_refused() {
        // The slack is a clock allowance, not an open door.
        let mut msgs = vec![user("claude-1", TMUX_MSG, "2026-12-14T04:00:00Z")];
        annotate_prompt_receipts(
            &mut msgs,
            &[receipt("cmd-a", TMUX_MSG, "2026-12-14T04:28:36Z")],
        );
        assert_eq!(msgs[0].command_id, None);
    }

    #[test]
    fn a_message_with_no_timestamp_is_still_claimable() {
        // Not every source stamps one. Refusing these would hand them straight back to the text
        // matching this replaces.
        let mut msgs = vec![TranscriptMessage {
            created_at: None,
            ..user("ev-7", TMUX_MSG, "2026-12-14T04:28:36Z")
        }];
        annotate_prompt_receipts(
            &mut msgs,
            &[receipt("cmd-a", TMUX_MSG, "2026-12-14T04:28:36Z")],
        );
        assert_eq!(msgs[0].command_id.as_deref(), Some("cmd-a"));
    }

    #[test]
    fn queued_overlays_and_assistant_turns_are_never_claimed() {
        // A queued overlay lives in the tray, not the conversation, and an assistant turn is not
        // anybody's prompt. Stamping either would make the client drop a copy it still needs.
        let mut msgs = vec![
            TranscriptMessage { queued: true, ..user("q-1", TMUX_MSG, "2026-12-14T04:28:36Z") },
            TranscriptMessage {
                role: "assistant".into(),
                ..user("a-1", TMUX_MSG, "2026-12-14T04:28:37Z")
            },
        ];
        annotate_prompt_receipts(
            &mut msgs,
            &[receipt("cmd-a", TMUX_MSG, "2026-12-14T04:28:36Z")],
        );
        assert!(msgs.iter().all(|m| m.command_id.is_none()));
    }

    #[test]
    fn no_receipts_leaves_every_message_untouched() {
        // Receipts live in memory, so a daemon restart drops them. The transcript must come back
        // unchanged rather than mis-stamped, leaving the client on its old text fallback.
        let mut msgs = vec![user("claude-1", TMUX_MSG, "2026-12-14T04:28:36Z")];
        annotate_prompt_receipts(&mut msgs, &[]);
        assert_eq!(msgs[0].command_id, None);
    }

    #[test]
    fn one_receipt_cannot_claim_two_messages() {
        // Otherwise a repeated prompt would settle copies that were never sent.
        let mut msgs = vec![
            user("claude-1", TMUX_MSG, "2026-12-14T04:28:36Z"),
            user("claude-2", TMUX_MSG, "2026-12-14T04:29:00Z"),
        ];
        annotate_prompt_receipts(
            &mut msgs,
            &[receipt("cmd-a", TMUX_MSG, "2026-12-14T04:28:36Z")],
        );
        assert_eq!(msgs[0].command_id.as_deref(), Some("cmd-a"));
        assert_eq!(msgs[1].command_id, None);
    }

    #[test]
    fn two_receipts_cannot_both_claim_the_one_echo() {
        // The second send's echo has not arrived yet. Without exclusive claims both receipts land
        // on the same message, the later one overwrites the earlier, and the first prompt's copy
        // is settled by a message that is not its own.
        let mut msgs = vec![user("claude-13413", TMUX_MSG, "2026-12-14T04:28:36Z")];
        annotate_prompt_receipts(
            &mut msgs,
            &[
                receipt("cmd-first", TMUX_MSG, "2026-12-14T04:28:36Z"),
                receipt("cmd-second", TMUX_MSG, "2026-12-14T04:28:40Z"),
            ],
        );
        assert_eq!(
            msgs[0].command_id.as_deref(),
            Some("cmd-first"),
            "the later receipt stole the earlier prompt's echo"
        );
    }

    #[test]
    fn near_simultaneous_sends_are_matched_in_the_order_they_were_sent() {
        // Two sends seconds apart, both inside each other's clock slack, so timestamps alone
        // cannot separate them — only processing receipts oldest-first does.
        let mut msgs = vec![
            user("claude-1", TMUX_MSG, "2026-12-14T04:28:36Z"),
            user("claude-2", TMUX_MSG, "2026-12-14T04:28:38Z"),
        ];
        annotate_prompt_receipts(
            &mut msgs,
            &[
                receipt("cmd-second", TMUX_MSG, "2026-12-14T04:28:38Z"),
                receipt("cmd-first", TMUX_MSG, "2026-12-14T04:28:36Z"),
            ],
        );
        assert_eq!(msgs[0].command_id.as_deref(), Some("cmd-first"));
        assert_eq!(msgs[1].command_id.as_deref(), Some("cmd-second"));
    }

    #[test]
    fn a_receipt_never_claims_a_message_with_different_text() {
        // A newer, unrelated message must not be adopted just because it falls inside the window.
        // Settling a prompt against someone else's message loses it as surely as dropping it.
        let mut msgs = vec![user("claude-9", "something else entirely", "2026-12-14T04:29:00Z")];
        annotate_prompt_receipts(
            &mut msgs,
            &[receipt("cmd-a", TMUX_MSG, "2026-12-14T04:28:36Z")],
        );
        assert_eq!(msgs[0].command_id, None);
    }

    #[test]
    fn receipts_are_bounded_per_agent() {
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        // A long-lived session must not accumulate receipts forever.
        let agent = "agent-receipt-bound";
        for i in 0..(MAX_RECEIPTS_PER_AGENT + 25) {
            record_prompt_receipt(&store, agent, &format!("cmd-{i}"), &format!("prompt number {i}"), None);
        }
        let kept = receipts_for_agent(&store, agent);
        assert!(kept.len() <= MAX_RECEIPTS_PER_AGENT, "kept {}", kept.len());
        // The newest survive, because those are the ones still awaiting an echo.
        assert!(kept.iter().any(|r| r.command_id
            == format!("cmd-{}", MAX_RECEIPTS_PER_AGENT + 24)));
    }

    #[test]
    fn recording_the_same_command_twice_is_a_no_op() {
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        // Retries replay the same `command_id`; a second receipt would let one send claim two echoes.
        let agent = "agent-receipt-replay";
        record_prompt_receipt(&store, agent, "cmd-x", "hello there", None);
        record_prompt_receipt(&store, agent, "cmd-x", "hello there", None);
        assert_eq!(
            receipts_for_agent(&store, agent).iter().filter(|r| r.command_id == "cmd-x").count(),
            1
        );
    }

    #[test]
    fn an_empty_prompt_or_command_records_nothing() {
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let agent = "agent-receipt-empty";
        record_prompt_receipt(&store, agent, "cmd-y", "   ", None);
        record_prompt_receipt(&store, agent, "", "real text", None);
        assert!(receipts_for_agent(&store, agent).is_empty());
    }
}

#[cfg(test)]
mod receipt_persistence_tests {
    use super::*;

    /// Receipts have to survive a daemon restart.
    ///
    /// They answer "which transcript entry is this prompt", and the window where that matters is
    /// the seconds between sending a prompt and its echo appearing — which is exactly when a
    /// restart is most damaging. In memory only, a restart there drops the answer and the client
    /// falls back to matching on text, the guessing the receipt exists to replace.
    fn fresh_agent(tag: &str) -> String {
        format!("agent-{tag}-{}", uuid::Uuid::now_v7())
    }

    #[test]
    fn a_receipt_outlives_the_process_that_recorded_it() {
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let agent = fresh_agent("persist");
        record_prompt_receipt(&store, &agent, "cmd-persist-1", "ship the queue supervisor", None);

        let rows = store.list_agent_prompt_receipts(&agent).unwrap();
        assert_eq!(rows.len(), 1, "the receipt never reached the store");
        assert_eq!(rows[0].0, "cmd-persist-1");
        assert_eq!(rows[0].1, normalize_prompt_text("ship the queue supervisor"));
    }

    #[test]
    fn a_restart_rebuilds_the_ledger_from_the_store() {
        // Simulated by recording through one store, clearing the in-memory map as a restart would,
        // and asking again.
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let agent = fresh_agent("rehydrate");
        record_prompt_receipt(&store, &agent, "cmd-rehydrate-1", "a prompt worth finding", None);

        prompt_receipts()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&agent);

        let recovered = receipts_for_agent(&store, &agent);
        assert_eq!(recovered.len(), 1, "receipts were lost across the restart");
        assert_eq!(recovered[0].command_id, "cmd-rehydrate-1");
    }

    #[test]
    fn a_rehydrated_receipt_still_identifies_its_message() {
        // The point of persisting them: the whole chain has to work after a restart, not just the
        // row survive.
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let agent = fresh_agent("endtoend");
        let text = "Also we have a weird issue with tmux";
        record_prompt_receipt(&store, &agent, "cmd-e2e-1", text, None);
        prompt_receipts()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&agent);

        let mut msgs = vec![TranscriptMessage {
            id: "claude-1".into(),
            role: "user".into(),
            text: text.into(),
            thinking: None,
            tool_calls: vec![],
            model: None,
            created_at: Some(Utc::now().to_rfc3339()),
            queued: false,
            images: vec![],
            command_id: None,
        }];
        annotate_prompt_receipts(&mut msgs, &receipts_for_agent(&store, &agent));
        assert_eq!(msgs[0].command_id.as_deref(), Some("cmd-e2e-1"));
    }

    #[test]
    fn replaying_a_command_does_not_add_a_second_row() {
        // Retries replay the same `command_id`; two rows would let one send claim two echoes.
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let agent = fresh_agent("replay");
        record_prompt_receipt(&store, &agent, "cmd-replay-1", "same words", None);
        prompt_receipts()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&agent);
        record_prompt_receipt(&store, &agent, "cmd-replay-1", "same words", None);

        assert_eq!(store.list_agent_prompt_receipts(&agent).unwrap().len(), 1);
    }

    #[test]
    fn the_stored_table_is_bounded_too() {
        // The in-memory cap meant nothing if the table grew without limit.
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let agent = fresh_agent("bounded");
        for i in 0..(MAX_RECEIPTS_PER_AGENT + 30) {
            record_prompt_receipt(&store, &agent, &format!("cmd-b-{i}"), &format!("prompt {i}"), None);
        }
        let rows = store.list_agent_prompt_receipts(&agent).unwrap();
        assert!(rows.len() <= MAX_RECEIPTS_PER_AGENT, "stored {}", rows.len());
        // The newest survive: those are the ones still awaiting an echo.
        assert!(rows.iter().any(|(id, _, _, _)| id
            == &format!("cmd-b-{}", MAX_RECEIPTS_PER_AGENT + 29)));
    }

    #[test]
    fn an_agent_with_no_receipts_is_cached_as_such() {
        // Transcript reads poll, so "this agent has none" has to be an answer the map remembers.
        // Caching only non-empty results would send every poll back to SQLite for the common case
        // of a session nobody has prompted since the last restart.
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let agent = fresh_agent("emptycache");
        assert!(receipts_for_agent(&store, &agent).is_empty());
        assert!(
            prompt_receipts()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(&agent),
            "an empty result was not cached, so every later read re-queries the table"
        );
    }

    #[test]
    fn receipts_are_scoped_to_their_agent() {
        // A rehydrate must not hand one session's receipts to another.
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let a = fresh_agent("scope-a");
        let b = fresh_agent("scope-b");
        record_prompt_receipt(&store, &a, "cmd-scope-a", "for a", None);
        record_prompt_receipt(&store, &b, "cmd-scope-b", "for b", None);

        let rows_a = store.list_agent_prompt_receipts(&a).unwrap();
        assert_eq!(rows_a.len(), 1);
        assert_eq!(rows_a[0].0, "cmd-scope-a");
    }

    #[test]
    fn stale_receipts_are_pruned_by_age() {
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let agent = fresh_agent("stale");
        let old = (Utc::now() - chrono::Duration::hours(RECEIPT_RETENTION_HOURS + 2)).to_rfc3339();
        store
            .insert_agent_prompt_receipt("cmd-ancient", &agent, "ancient prompt", &old, None)
            .unwrap();
        store
            .prune_agent_prompt_receipts(&agent, &Utc::now().to_rfc3339(), MAX_RECEIPTS_PER_AGENT)
            .unwrap();
        assert!(store.list_agent_prompt_receipts(&agent).unwrap().is_empty());
    }
}

#[cfg(test)]
mod prompted_overlay_identity_tests {
    use super::*;

    /// A prompt rendered twice: once in its right place, once again at the end of the thread.
    ///
    /// Reported against ACP. `overlay_unconsumed_prompted_events` re-emits any `agent.prompted`
    /// event it cannot find in the transcript, and `messages.extend(queued)` appends those at the
    /// end — so a prompt whose echo *is* present but unrecognised shows up a second time, after
    /// everything else. Recognition was normalized-text matching behind a forward-only cursor,
    /// which is the same guessing that duplicated the client's own optimistic copy.
    ///
    /// A receipt knows both halves exactly: the `agent.prompted` seq a prompt produced, and the
    /// `command_id` stamped on the entry it became.
    fn msg(id: &str, text: &str, command_id: Option<&str>) -> TranscriptMessage {
        TranscriptMessage {
            id: id.into(),
            role: "user".into(),
            text: text.into(),
            thinking: None,
            tool_calls: vec![],
            model: None,
            created_at: Some(Utc::now().to_rfc3339()),
            queued: false,
            images: vec![],
            command_id: command_id.map(String::from),
        }
    }

    fn receipt(command_id: &str, prompt: &str, event_seq: Option<i64>) -> PromptReceipt {
        PromptReceipt {
            command_id: command_id.into(),
            prompt_norm: normalize_prompt_text(prompt),
            delivered_at: Utc::now(),
            event_seq,
        }
    }

    #[test]
    fn an_echoed_prompt_is_recognised_by_identity() {
        // THE regression: the entry is present and carries the command id, so its event must not
        // be re-emitted at the end of the thread.
        let msgs = vec![msg("acp-1", "ship the queue supervisor", Some("cmd-1"))];
        let seqs = echoed_prompt_event_seqs(&msgs, &[receipt("cmd-1", "ship it", Some(42))]);
        assert!(seqs.contains(&42));
    }

    #[test]
    fn identity_does_not_depend_on_the_text_matching() {
        // The entry's text and the receipt's differ here — exactly the case text matching gets
        // wrong. Identity is unaffected, which is the whole point of carrying it.
        let msgs = vec![msg("acp-1", "a notice\n\nship it", Some("cmd-1"))];
        let seqs = echoed_prompt_event_seqs(&msgs, &[receipt("cmd-1", "ship it", Some(42))]);
        assert!(seqs.contains(&42), "identity should not care that the text differs");
    }

    #[test]
    fn a_prompt_with_no_echo_yet_is_still_overlaid() {
        // The overlay exists for genuinely pending prompts — ACP appends no user echo until the
        // turn finishes, so suppressing these would make a sent message vanish mid-turn.
        let msgs = vec![msg("acp-1", "something else", Some("cmd-other"))];
        let seqs = echoed_prompt_event_seqs(&msgs, &[receipt("cmd-1", "ship it", Some(42))]);
        assert!(seqs.is_empty());
    }

    #[test]
    fn a_receipt_without_an_event_seq_claims_nothing() {
        // Receipts predating this change, and prompts that never went through the sync command
        // path, have no seq — those fall through to the text matching rather than silently
        // suppressing an unrelated event.
        let msgs = vec![msg("acp-1", "ship it", Some("cmd-1"))];
        let seqs = echoed_prompt_event_seqs(&msgs, &[receipt("cmd-1", "ship it", None)]);
        assert!(seqs.is_empty());
    }

    #[test]
    fn an_unstamped_transcript_suppresses_nothing() {
        // Before any receipt exists — an older daemon's data, or a restart — every event must
        // still be considered, or a pending prompt would disappear from the thread.
        let msgs = vec![msg("acp-1", "ship it", None)];
        let seqs = echoed_prompt_event_seqs(&msgs, &[receipt("cmd-1", "ship it", Some(42))]);
        assert!(seqs.is_empty());
    }

    #[test]
    fn two_sends_of_the_same_text_suppress_their_own_events() {
        // The case text matching cannot resolve at all: identical prompts, each echoed, each with
        // its own event. Both must be suppressed, and neither may stand in for the other.
        let msgs = vec![
            msg("acp-1", "same words", Some("cmd-a")),
            msg("acp-2", "same words", Some("cmd-b")),
        ];
        let seqs = echoed_prompt_event_seqs(
            &msgs,
            &[
                receipt("cmd-a", "same words", Some(10)),
                receipt("cmd-b", "same words", Some(20)),
            ],
        );
        assert_eq!(seqs.len(), 2);
        assert!(seqs.contains(&10) && seqs.contains(&20));
    }

    #[test]
    fn only_the_echoed_one_of_two_identical_sends_is_suppressed() {
        // The first has landed, the second has not. Suppressing both would lose the pending one.
        let msgs = vec![msg("acp-1", "same words", Some("cmd-a"))];
        let seqs = echoed_prompt_event_seqs(
            &msgs,
            &[
                receipt("cmd-a", "same words", Some(10)),
                receipt("cmd-b", "same words", Some(20)),
            ],
        );
        assert_eq!(seqs, HashSet::from([10]));
    }

    fn ev(seq: i64, text: &str) -> PromptEventEntry {
        PromptEventEntry { seq, text: text.into(), created_at: Utc::now() }
    }

    #[test]
    fn an_echoed_event_is_dropped_before_the_overlay_sees_it() {
        // The step that actually prevents the duplicate. Without it the echoed prompt reaches the
        // text matching, fails to be recognised, and gets appended to the end of the thread.
        let mut prompted = vec![ev(10, "ship it"), ev(20, "and this")];
        drop_echoed_prompts(&mut prompted, &HashSet::from([10]));
        assert_eq!(prompted.iter().map(|p| p.seq).collect::<Vec<_>>(), vec![20]);
    }

    #[test]
    fn nothing_echoed_leaves_every_event_for_the_text_matching() {
        // Before receipts exist — an older daemon's data, or right after a restart — every event
        // must still reach the fallback, or a pending prompt would vanish from the thread.
        let mut prompted = vec![ev(10, "ship it"), ev(20, "and this")];
        drop_echoed_prompts(&mut prompted, &HashSet::new());
        assert_eq!(prompted.len(), 2);
    }

    #[test]
    fn an_entry_whose_receipt_is_gone_keeps_its_command_id() {
        // Receipts are pruned by age and count, so an older entry can carry an id no receipt
        // explains. Reassigning it to whichever newer receipt happens to match the text would
        // settle the wrong copy on the client.
        let mut msgs = vec![msg("acp-1", "same words", Some("cmd-gone"))];
        annotate_prompt_receipts(&mut msgs, &[receipt("cmd-new", "same words", Some(10))]);
        assert_eq!(msgs[0].command_id.as_deref(), Some("cmd-gone"));
    }

    #[test]
    fn a_receipt_already_on_an_entry_does_not_claim_a_second_one() {
        // Otherwise one send would own two entries, and either could settle its local copy.
        let mut msgs = vec![
            msg("acp-1", "same words", Some("cmd-a")),
            msg("acp-2", "same words", None),
        ];
        annotate_prompt_receipts(&mut msgs, &[receipt("cmd-a", "same words", Some(10))]);
        assert_eq!(msgs[1].command_id, None, "one receipt claimed two entries");
    }

    #[test]
    fn annotating_twice_changes_nothing() {
        // The overlay stamps identity, and the pagination step stamps again afterwards. The second
        // pass must not reassign ids — an entry that changed hands would settle the wrong copy.
        let mut msgs = vec![
            msg("acp-1", "same words", None),
            msg("acp-2", "same words", None),
        ];
        let receipts = vec![
            receipt("cmd-a", "same words", Some(10)),
            receipt("cmd-b", "same words", Some(20)),
        ];
        annotate_prompt_receipts(&mut msgs, &receipts);
        let first: Vec<_> = msgs.iter().map(|m| m.command_id.clone()).collect();
        annotate_prompt_receipts(&mut msgs, &receipts);
        let second: Vec<_> = msgs.iter().map(|m| m.command_id.clone()).collect();
        assert_eq!(first, second, "a second annotation pass reshuffled the ids");
    }
}

#[cfg(test)]
mod overlay_wiring_tests {
    use super::*;
    use metrodeck_protocol::{AgentRuntime, AgentSessionSpec, EntityStatus};

    /// The duplicate, end to end over the real overlay.
    ///
    /// The unit tests above cover whether identity is computed correctly. This covers whether the
    /// overlay acts on it — the wiring that actually stops a prompt being re-emitted at the end of
    /// the thread, and the part a passing unit test cannot vouch for.
    const PROMPT: &str = "Right now in acp mode messages are sent and there are positioned";

    fn state_with_agent(tag: &str) -> (AppState, AgentSessionSpec) {
        let tmp = std::env::temp_dir().join(format!("ae-overlay-{tag}-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("test.db");
        let store = metrodeck_store::Store::open(&db_path).unwrap();
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path,
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, store);
        let spec = AgentSessionSpec {
            entity_id: format!("agent-overlay-{}", uuid::Uuid::now_v7()),
            name: "Overlay Agent".into(),
            project_id: None,
            host_id: "local-pc".into(),
            infra_id: None,
            environment_id: None,
            sandbox_id: "local".into(),
            runtime: AgentRuntime::Claude,
            transport: metrodeck_protocol::AgentTransport::Acp,
            model: None,
            effort: None,
            role: "worker".into(),
            status: EntityStatus::Idle,
            conversation_id: None,
            clawtree_session: None,
            worktree_mode: Default::default(),
            worktree_path: None,
            worktree_branch: None,
            shared_worktree_agent_id: None,
            lockai_session_id: None,
            integration_id: None,
            mcp_ids: Vec::new(),
            execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
            execution_distro: None,
            yolo: false,
            permission_mode: None,
            active_goal: None,
            created_at: None,
            updated_at: Utc::now(),
        };
        state.store.upsert_agent_session(spec.clone()).unwrap();
        (state, spec)
    }

    /// Append the `agent.prompted` event a sent prompt produces, returning its seq.
    fn prompted_event(state: &AppState, spec: &AgentSessionSpec) -> i64 {
        state
            .store
            .append_event(
                "agent.prompted",
                Some(spec.entity_id.clone()),
                None,
                serde_json::json!({ "agent_id": spec.entity_id, "prompt": PROMPT }),
            )
            .unwrap()
            .seq
    }

    fn echo() -> Vec<TranscriptMessage> {
        vec![TranscriptMessage {
            id: "acp-1".into(),
            role: "user".into(),
            text: PROMPT.into(),
            thinking: None,
            tool_calls: vec![],
            model: None,
            created_at: Some(Utc::now().to_rfc3339()),
            queued: false,
            images: vec![],
            command_id: None,
        }]
    }

    #[test]
    fn an_echoed_prompt_is_not_re_emitted_at_the_end_of_the_thread() {
        // THE regression, over the real overlay: the echo is present, a receipt ties it to the
        // event, and nothing may be appended after it.
        let (state, spec) = state_with_agent("echoed");
        let seq = prompted_event(&state, &spec);
        record_prompt_receipt(&state.store, &spec.entity_id, "cmd-1", PROMPT, Some(seq));

        let mut messages = echo();
        overlay_unconsumed_prompted_events(&state, &spec, &mut messages);

        assert_eq!(
            messages.len(),
            1,
            "the prompt was duplicated at the end of the thread: {:?}",
            messages.iter().map(|m| &m.id).collect::<Vec<_>>()
        );
        assert_eq!(messages[0].command_id.as_deref(), Some("cmd-1"));
    }

    #[test]
    fn a_prompt_with_no_echo_is_still_shown() {
        // The control, and the reason the overlay exists: ACP appends no user echo until the turn
        // ends, so a sent prompt must still appear while it is running.
        let (state, spec) = state_with_agent("pending");
        let seq = prompted_event(&state, &spec);
        record_prompt_receipt(&state.store, &spec.entity_id, "cmd-1", PROMPT, Some(seq));

        let mut messages: Vec<TranscriptMessage> = vec![];
        overlay_unconsumed_prompted_events(&state, &spec, &mut messages);

        assert_eq!(messages.len(), 1, "a sent prompt vanished from the thread");
        assert!(messages[0].id.starts_with("pending-ev-"));
    }

    #[test]
    fn without_a_receipt_the_text_fallback_still_recognises_the_echo() {
        // Receipts are pruned, and older events never had one. The previous behaviour has to keep
        // working for those rather than duplicating every historical prompt.
        let (state, spec) = state_with_agent("fallback");
        prompted_event(&state, &spec);

        let mut messages = echo();
        overlay_unconsumed_prompted_events(&state, &spec, &mut messages);

        assert_eq!(messages.len(), 1, "the text fallback stopped recognising an echo");
    }

    #[test]
    fn incremental_claude_transcript_cache_appends_and_handles_partial_and_truncation() {
        use std::io::Write;

        let dir = std::env::temp_dir().join(format!("ae-inc-claude-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sess.jsonl");

        let line1 = r#"{"type":"user","timestamp":"2026-12-15T00:00:01Z","message":{"content":"hello world"}}"#;
        let line2 = r#"{"type":"assistant","timestamp":"2026-12-15T00:00:02Z","message":{"model":"claude-sonnet","content":[{"type":"text","text":"hi there"}]}}"#;
        std::fs::write(&path, format!("{line1}\n{line2}\n")).unwrap();

        let first = parse_transcript_cached_sync(&path, TranscriptCacheKind::Claude).unwrap();
        let full1 = parse_claude_transcript(&path).unwrap();
        assert_eq!(first.len(), full1.len());
        assert_eq!(first[0].id, full1[0].id);
        assert_eq!(first[1].text, "hi there");

        // Append queued op + delivered user + assistant (no trailing newline yet on last line)
        let line3 = r#"{"type":"queue-operation","operation":"enqueue","content":"next step","timestamp":"2026-12-15T00:00:03Z"}"#;
        let line4 = r#"{"type":"user","timestamp":"2026-12-15T00:00:04Z","message":{"content":"next step"}}"#;
        let line5 = r#"{"type":"assistant","timestamp":"2026-12-15T00:00:05Z","message":{"content":[{"type":"text","text":"all done"}]}}"#;
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
            write!(f, "{line3}\n{line4}\n{line5}").unwrap();
        }
        let second = parse_transcript_cached_sync(&path, TranscriptCacheKind::Claude).unwrap();
        let full2 = parse_claude_transcript(&path).unwrap();
        assert_eq!(
            second.iter().map(|m| (&m.id, &m.role, &m.text, m.queued)).collect::<Vec<_>>(),
            full2.iter().map(|m| (&m.id, &m.role, &m.text, m.queued)).collect::<Vec<_>>(),
            "incremental append with trailing partial line must match full parse identically"
        );

        // Finish line5 with newline + append a 6th line
        let line6 = r#"{"type":"user","timestamp":"2026-12-15T00:00:06Z","message":{"content":"thanks"}}"#;
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
            writeln!(f, "\n{line6}").unwrap();
        }
        let third = parse_transcript_cached_sync(&path, TranscriptCacheKind::Claude).unwrap();
        let full3 = parse_claude_transcript(&path).unwrap();
        assert_eq!(
            third.iter().map(|m| (&m.id, &m.role, &m.text, m.queued)).collect::<Vec<_>>(),
            full3.iter().map(|m| (&m.id, &m.role, &m.text, m.queued)).collect::<Vec<_>>(),
            "subsequent incremental append after partial line must match full parse identically"
        );

        // Truncate and rewrite with brand-new content: cache must detect prefix change & re-parse
        let fresh_line = r#"{"type":"user","timestamp":"2026-12-15T00:01:00Z","message":{"content":"brand new file"}}"#;
        std::fs::write(&path, format!("{fresh_line}\n")).unwrap();
        let fourth = parse_transcript_cached_sync(&path, TranscriptCacheKind::Claude).unwrap();
        assert_eq!(fourth.len(), 1);
        assert_eq!(fourth[0].text, "brand new file");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn incremental_agy_transcript_cache_appends_cleanly() {
        use std::io::Write;

        let dir = std::env::temp_dir().join(format!("ae-inc-agy-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("transcript_full.jsonl");

        let line1 = r#"{"step_index":0,"type":"USER_INPUT","content":"<USER_REQUEST>start</USER_REQUEST>"}"#;
        std::fs::write(&path, format!("{line1}\n")).unwrap();

        let kind = TranscriptCacheKind::Agy {
            agent_id: "agt-test".into(),
        };
        let first = parse_transcript_cached_sync(&path, kind.clone()).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].text, "start");

        let line2 = r#"{"step_index":1,"type":"PLANNER_RESPONSE","content":"working on it"}"#;
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
            writeln!(f, "{line2}").unwrap();
        }
        let second = parse_transcript_cached_sync(&path, kind).unwrap();
        let full = parse_agy_transcript(&path, "agt-test").unwrap();
        assert_eq!(
            second.iter().map(|m| (&m.id, &m.role, &m.text)).collect::<Vec<_>>(),
            full.iter().map(|m| (&m.id, &m.role, &m.text)).collect::<Vec<_>>()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pre_filters_skip_irrelevant_jsonl_metadata_and_keep_chat_lines() {
        assert!(!claude_line_may_be_relevant(
            r#"{"type":"atis-latch","timestamp":"2026-12-15T00:00:00Z"}"#
        ));
        assert!(!claude_line_may_be_relevant(
            r#"{"type":"permission-mode","mode":"yolo"}"#
        ));
        assert!(!claude_line_may_be_relevant(
            r#"{"type":"ai-title","title":"foo"}"#
        ));
        assert!(claude_line_may_be_relevant(
            r#"{"type":"user","message":{"content":"hi"}}"#
        ));
        assert!(claude_line_may_be_relevant(
            r#"{"type":"assistant","message":{"content":[]}}"#
        ));
        assert!(claude_line_may_be_relevant(
            r#"{"type":"queue-operation","operation":"enqueue"}"#
        ));
        assert!(claude_line_may_be_relevant(
            r#"{"type":"attachment","attachment":{"type":"queued_command"}}"#
        ));

        assert!(!agy_line_may_be_relevant(
            r#"{"step_index":3,"type":"TOOL_RESULT","content":"ok"}"#
        ));
        assert!(agy_line_may_be_relevant(
            r#"{"step_index":0,"type":"USER_INPUT","content":"hi"}"#
        ));
        assert!(agy_line_may_be_relevant(
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","content":"hello"}"#
        ));
    }

    #[test]
    fn cap_tool_arg_value_truncates_huge_strings_and_arrays_preserving_utf8() {
        // Build a >4KB string with multibyte UTF-8 characters spanning the boundary
        let big = "é".repeat(3_000); // 6,000 bytes
        let capped = cap_tool_arg_value(json!({
            "path": "/tmp/file.rs",
            "content": big,
            "items": (0..100).collect::<Vec<i32>>(),
        }));
        assert_eq!(capped["path"].as_str(), Some("/tmp/file.rs"));
        let content_str = capped["content"].as_str().unwrap();
        assert!(content_str.contains("truncated"), "expected truncation notice");
        assert!(content_str.len() < 4_200, "capped string should stay compact");
        let items = capped["items"].as_array().unwrap();
        assert_eq!(items.len(), MAX_TOOL_ARG_ARRAY_LEN + 1);
        assert!(items.last().unwrap().as_str().unwrap().contains("36 more items omitted"));
    }

    #[tokio::test]
    async fn tail_cold_load_returns_partial_slice_lazily_and_hydrates_on_demand() {
        let dir = std::env::temp_dir().join(format!("ae-cold-tail-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("huge-session.jsonl");

        // Write a >2.2 MB synthetic Claude JSONL file with 600 chat turns.
        let pad = "x".repeat(3_800);
        let mut buf = String::with_capacity(2_500_000);
        for i in 0..600 {
            buf.push_str(&format!(
                "{{\"type\":\"user\",\"uuid\":\"u-{i}\",\"timestamp\":\"2026-12-15T00:00:01Z\",\"message\":{{\"content\":\"turn-{i} {pad}\"}}}}\n"
            ));
        }
        assert!(buf.len() as u64 > TAIL_COLD_LOAD_MIN_BYTES);
        std::fs::write(&path, &buf).unwrap();

        // First cold open with a tail limit should return immediately with `is_partial = true`
        // and include the very latest turn (`turn-599`), WITHOUT eagerly populating the full cache.
        let (tail_msgs, is_partial) = load_cached_or_tail_transcript(
            path.clone(),
            AgentRuntime::Claude,
            "agt-huge".into(),
            Some(25),
        )
        .await
        .unwrap();
        assert!(is_partial, "expected fast tail-only cold response for >512KiB uncached file");
        assert!(tail_msgs.len() >= 25);
        assert!(tail_msgs.last().unwrap().text.starts_with("turn-599"));
        assert!(
            probe_transcript_cache(&path, &TranscriptCacheKind::Claude)
                == TranscriptCacheProbe::ColdIdle,
            "tail-only open must NOT populate parsed_transcript_cache()"
        );

        // Requesting full hydration (`tail_limit = None`, e.g. on scroll-up / `before_id`)
        // populates `parsed_transcript_cache()`, after which subsequent tail-limited calls hit
        // the warm full cache (`is_partial = false`, 600 messages).
        let (full_msgs, full_partial) = load_cached_or_tail_transcript(
            path.clone(),
            AgentRuntime::Claude,
            "agt-huge".into(),
            None,
        )
        .await
        .unwrap();
        assert!(!full_partial);
        assert_eq!(full_msgs.len(), 600);
        assert!(full_msgs.first().unwrap().text.starts_with("turn-0 "));
        assert!(full_msgs.last().unwrap().text.starts_with("turn-599 "));

        let (warm_msgs, warm_partial) = load_cached_or_tail_transcript(
            path.clone(),
            AgentRuntime::Claude,
            "agt-huge".into(),
            Some(25),
        )
        .await
        .unwrap();
        assert!(!warm_partial, "subsequent tail open should serve warm full cache");
        assert!(Arc::ptr_eq(&full_msgs, &warm_msgs));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn lazy_tail_cache_skips_full_hydration_hits_lru_and_invalidates_on_append() {
        let dir = std::env::temp_dir().join(format!("ae-tail-lru-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("lazy-600k.jsonl");

        // Write a >= 512 KiB (~650 KiB) Claude JSONL file with 200 turns.
        let pad = "y".repeat(3_200);
        let mut buf = String::with_capacity(700_000);
        for i in 0..200 {
            buf.push_str(&format!(
                "{{\"type\":\"user\",\"uuid\":\"msg-{i}\",\"timestamp\":\"2026-12-16T00:00:01Z\",\"message\":{{\"content\":\"turn-{i} {pad}\"}}}}\n"
            ));
        }
        assert!(buf.len() as u64 >= TAIL_COLD_LOAD_MIN_BYTES);
        std::fs::write(&path, &buf).unwrap();

        // 1. First open with tail_limit=Some(75) returns partial=true WITHOUT populating full cache.
        let (first_tail, first_partial) = load_cached_or_tail_transcript(
            path.clone(),
            AgentRuntime::Claude,
            "agt-lazy".into(),
            Some(75),
        )
        .await
        .unwrap();
        assert!(first_partial, "expected partial=true on >= 512 KiB file");
        assert!(first_tail.last().unwrap().text.starts_with("turn-199 "));

        // Wait briefly to confirm no background task populates `parsed_transcript_cache()`.
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(
            probe_transcript_cache(&path, &TranscriptCacheKind::Claude)
                == TranscriptCacheProbe::ColdIdle,
            "full parsed_transcript_cache() must remain cold after tail-only load"
        );

        // 2. Second tail_limit=Some(75) call on unchanged file hits parsed_tail_cache() (same Arc).
        let (second_tail, second_partial) = load_cached_or_tail_transcript(
            path.clone(),
            AgentRuntime::Claude,
            "agt-lazy".into(),
            Some(75),
        )
        .await
        .unwrap();
        assert!(second_partial);
        assert!(
            Arc::ptr_eq(&first_tail, &second_tail),
            "expected identical Arc from parsed_tail_cache() hit"
        );

        // 3. Appending a new line invalidates the tail cache entry and returns the updated tail.
        use std::io::Write;
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
            writeln!(
                f,
                "{{\"type\":\"user\",\"uuid\":\"msg-200\",\"timestamp\":\"2026-12-16T00:01:00Z\",\"message\":{{\"content\":\"turn-200 appended\"}}}}"
            )
            .unwrap();
        }
        let (third_tail, third_partial) = load_cached_or_tail_transcript(
            path.clone(),
            AgentRuntime::Claude,
            "agt-lazy".into(),
            Some(75),
        )
        .await
        .unwrap();
        assert!(third_partial);
        assert!(
            !Arc::ptr_eq(&first_tail, &third_tail),
            "appending to file must invalidate parsed_tail_cache() entry"
        );
        assert_eq!(third_tail.last().unwrap().id, "claude-msg-200");
        assert_eq!(third_tail.last().unwrap().text, "turn-200 appended");

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod messaging_hardening_tests {
    use super::*;
    use metrodeck_protocol::{AgentRuntime, AgentSessionSpec, EntityStatus};

    fn test_state_and_spec(tag: &str, status: EntityStatus) -> (AppState, AgentSessionSpec) {
        let tmp = std::env::temp_dir().join(format!("ae-hardening-{tag}-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("test.db");
        let store = metrodeck_store::Store::open(&db_path).unwrap();
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path,
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, store);
        let spec = AgentSessionSpec {
            entity_id: format!("agent-hardening-{tag}-{}", uuid::Uuid::now_v7()),
            name: "Hardening Agent".into(),
            project_id: None,
            host_id: "local-pc".into(),
            infra_id: None,
            environment_id: None,
            sandbox_id: "local".into(),
            runtime: AgentRuntime::Claude,
            transport: metrodeck_protocol::AgentTransport::Acp,
            model: None,
            effort: None,
            role: "worker".into(),
            status,
            conversation_id: None,
            clawtree_session: None,
            worktree_mode: Default::default(),
            worktree_path: None,
            worktree_branch: None,
            shared_worktree_agent_id: None,
            lockai_session_id: None,
            integration_id: None,
            mcp_ids: Vec::new(),
            execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
            execution_distro: None,
            yolo: false,
            permission_mode: None,
            active_goal: None,
            created_at: None,
            updated_at: Utc::now(),
        };
        state.store.upsert_agent_session(spec.clone()).unwrap();
        (state, spec)
    }

    fn mk_msg(id: &str, role: &str, text: &str, created_at: Option<String>) -> TranscriptMessage {
        TranscriptMessage {
            id: id.into(),
            role: role.into(),
            text: text.into(),
            thinking: None,
            tool_calls: vec![],
            model: None,
            created_at,
            queued: false,
            images: vec![],
            command_id: None,
        }
    }

    fn ts_iso(ts: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(ts)
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn drop_echoed_prompts_retires_all_earlier_unmatched_events_up_to_max_echoed_seq() {
        let now = Utc::now();
        let mut prompted = vec![
            PromptEventEntry { seq: 10, text: "ancient unmatched".into(), created_at: now },
            PromptEventEntry { seq: 20, text: "newer echoed".into(), created_at: now },
            PromptEventEntry { seq: 30, text: "genuinely pending".into(), created_at: now },
        ];
        drop_echoed_prompts(&mut prompted, &HashSet::from([20]));
        let remaining: Vec<i64> = prompted.iter().map(|p| p.seq).collect();
        assert_eq!(
            remaining,
            vec![30],
            "earlier unmatched seq 10 must be retired once seq 20 is echoed"
        );
    }

    #[test]
    fn overlay_skips_local_slash_commands_retracted_and_older_unmatched_even_behind_noise() {
        let (state, spec) = test_state_and_spec("watermark-noise", EntityStatus::Working);

        let _compact_seq = state
            .store
            .append_event(
                "agent.prompted",
                Some(spec.entity_id.clone()),
                None,
                json!({ "agent_id": spec.entity_id, "prompt": "/compact" }),
            )
            .unwrap()
            .seq;
        let _goal_seq = state
            .store
            .append_event(
                "agent.prompted",
                Some(spec.entity_id.clone()),
                None,
                json!({ "agent_id": spec.entity_id, "prompt": "/GOAL finish audit" }),
            )
            .unwrap()
            .seq;
        let _older_unmatched_seq = state
            .store
            .append_event(
                "agent.prompted",
                Some(spec.entity_id.clone()),
                None,
                json!({ "agent_id": spec.entity_id, "prompt": "old never echoed prompt" }),
            )
            .unwrap()
            .seq;
        let echoed_seq = state
            .store
            .append_event(
                "agent.prompted",
                Some(spec.entity_id.clone()),
                None,
                json!({ "agent_id": spec.entity_id, "prompt": "latest echoed prompt" }),
            )
            .unwrap()
            .seq;
        record_prompt_receipt(
            &state.store,
            &spec.entity_id,
            "cmd-latest",
            "latest echoed prompt",
            Some(echoed_seq),
        );
        let retracted_seq = state
            .store
            .append_event(
                "agent.prompted",
                Some(spec.entity_id.clone()),
                None,
                json!({ "agent_id": spec.entity_id, "prompt": "retracted prompt" }),
            )
            .unwrap()
            .seq;
        state
            .store
            .append_event(
                "agent.prompt_retracted",
                Some(spec.entity_id.clone()),
                None,
                json!({ "retracted_seq": retracted_seq }),
            )
            .unwrap();

        // Flood with 600 noisy transcript update events so unfiltered 500-event reads would miss
        // the earlier lifecycle events.
        for i in 0..600 {
            state
                .store
                .append_event(
                    "agent.transcript_updated",
                    Some(spec.entity_id.clone()),
                    None,
                    json!({ "tick": i }),
                )
                .unwrap();
        }

        let mut messages = vec![mk_msg(
            "m-latest",
            "user",
            "latest echoed prompt",
            Some(Utc::now().to_rfc3339()),
        )];
        overlay_unconsumed_prompted_events(&state, &spec, &mut messages);

        assert_eq!(
            messages.len(),
            1,
            "no stale, slash-command, or retracted pending-ev-* should resurrect: {messages:#?}"
        );
        assert_eq!(messages[0].command_id.as_deref(), Some("cmd-latest"));
    }

    #[test]
    fn paginate_arc_with_overlay_does_not_resurrect_prompt_scrolled_past_tail_window() {
        let (state, spec) = test_state_and_spec("tail-floor", EntityStatus::Working);
        let base = Utc::now();

        // Prompted event stamped at `base`.
        state
            .store
            .append_event(
                "agent.prompted",
                Some(spec.entity_id.clone()),
                None,
                json!({ "agent_id": spec.entity_id, "prompt": "scrolled off prompt" }),
            )
            .unwrap();

        // Build an 80-message transcript where message 0 is the scrolled-off prompt and the
        // tail window (`limit=10` -> `window_start = 80 - 74 = 6`) starts strictly after `base`.
        let mut all = Vec::new();
        all.push(mk_msg(
            "u-0",
            "user",
            "scrolled off prompt",
            Some((base + chrono::Duration::seconds(1)).to_rfc3339()),
        ));
        for i in 1..80 {
            let role = if i % 2 == 1 { "assistant" } else { "user" };
            all.push(mk_msg(
                &format!("m-{i}"),
                role,
                &format!("turn {i}"),
                Some((base + chrono::Duration::seconds(10 + i as i64)).to_rfc3339()),
            ));
        }

        let (page, total_count, _start, has_more) =
            paginate_arc_with_overlay(&state, &spec, Arc::new(all), Some(10), None, None);
        assert!(has_more);
        assert_eq!(total_count, 80);
        assert!(
            page.iter().all(|m| !m.id.starts_with("pending-ev-")),
            "scrolled-off prompt must not resurrect at the bottom: {page:#?}"
        );
    }

    #[test]
    fn compute_unconsumed_enforces_max_age_assistant_cutoff_and_repeated_yes_timestamps() {
        let now = Utc::now();

        // 1. Prompt older than MAX_PENDING_OVERLAY_AGE_SECS (180s) must never resurrect even when active.
        let ancient = vec![PromptEventEntry {
            seq: 1,
            text: "ancient prompt".into(),
            created_at: now - chrono::Duration::seconds(240),
        }];
        let out_ancient = compute_unconsumed_queued_prompts(&[], &ancient, true, now);
        assert!(out_ancient.is_empty(), "ancient prompt resurrected: {out_ancient:#?}");

        // 2. Prompt predating a subsequent assistant reply must not stay overlaid even when active.
        let replied_msgs = vec![mk_msg(
            "a-1",
            "assistant",
            "done",
            Some((now - chrono::Duration::seconds(5)).to_rfc3339()),
        )];
        let older_than_reply = vec![PromptEventEntry {
            seq: 2,
            text: "already answered".into(),
            created_at: now - chrono::Duration::seconds(20),
        }];
        let out_replied =
            compute_unconsumed_queued_prompts(&replied_msgs, &older_than_reply, true, now);
        assert!(
            out_replied.is_empty(),
            "prompt predating assistant reply resurrected: {out_replied:#?}"
        );

        // 3. Repeated "yes": an older "yes" from 20 minutes ago must not greedily steal the
        //    echo of a newer "yes" and leave the newer one stranded as pending.
        let repeated_prompted = vec![
            PromptEventEntry {
                seq: 10,
                text: "yes".into(),
                created_at: now - chrono::Duration::seconds(1200),
            },
            PromptEventEntry {
                seq: 20,
                text: "yes".into(),
                created_at: now - chrono::Duration::seconds(5),
            },
        ];
        let recent_echo = vec![mk_msg(
            "u-new",
            "user",
            "yes",
            Some((now - chrono::Duration::seconds(4)).to_rfc3339()),
        )];
        let out_repeated =
            compute_unconsumed_queued_prompts(&recent_echo, &repeated_prompted, true, now);
        assert!(
            out_repeated.is_empty(),
            "older 'yes' stole newer 'yes' echo and stranded pending-ev-20: {out_repeated:#?}"
        );

        // 4. Reverse: a brand-new "yes" must NOT falsely match a 20-minute-old "yes" echo.
        let old_echo = vec![mk_msg(
            "u-old",
            "user",
            "yes",
            Some((now - chrono::Duration::seconds(1200)).to_rfc3339()),
        )];
        let fresh_prompted = vec![PromptEventEntry {
            seq: 30,
            text: "yes".into(),
            created_at: now - chrono::Duration::seconds(2),
        }];
        let out_fresh = compute_unconsumed_queued_prompts(&old_echo, &fresh_prompted, true, now);
        assert_eq!(out_fresh.len(), 1);
        assert_eq!(out_fresh[0].id, "pending-ev-30");
    }

    #[test]
    fn overlay_suppresses_retracted_seq_while_preserving_unretracted_prompt() {
        let (state, spec) = test_state_and_spec("retract", EntityStatus::Working);

        let seq1 = state
            .store
            .append_event(
                "agent.prompted",
                Some(spec.entity_id.clone()),
                None,
                json!({ "agent_id": spec.entity_id, "prompt": "aborted send" }),
            )
            .unwrap()
            .seq;
        let seq2 = state
            .store
            .append_event(
                "agent.prompted",
                Some(spec.entity_id.clone()),
                None,
                json!({ "agent_id": spec.entity_id, "prompt": "live send" }),
            )
            .unwrap()
            .seq;
        state
            .store
            .append_event(
                "agent.prompt_retracted",
                Some(spec.entity_id.clone()),
                None,
                json!({ "retracted_seq": seq1 }),
            )
            .unwrap();

        let mut messages = vec![];
        overlay_unconsumed_prompted_events(&state, &spec, &mut messages);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].id, format!("pending-ev-{seq2}"));
        assert_eq!(messages[0].text, "live send");
    }

    #[test]
    fn overlay_advances_reset_seq_on_idle_status_change_and_keeps_post_idle_prompts() {
        let (state, mut spec) = test_state_and_spec("idle-reset", EntityStatus::Working);

        let _seq1 = state
            .store
            .append_event(
                "agent.prompted",
                Some(spec.entity_id.clone()),
                None,
                json!({ "agent_id": spec.entity_id, "prompt": "finished turn prompt" }),
            )
            .unwrap()
            .seq;
        state
            .store
            .append_event(
                "agent.status_changed",
                Some(spec.entity_id.clone()),
                None,
                json!({ "status": EntityStatus::Idle }),
            )
            .unwrap();

        // Finished turn prompt before `status: idle` is retired even if polled shortly after.
        spec.status = EntityStatus::Idle;
        let mut messages = vec![];
        overlay_unconsumed_prompted_events(&state, &spec, &mut messages);
        assert!(
            messages.is_empty(),
            "prompt before idle transition must be retired: {messages:#?}"
        );

        // A new prompt sent AFTER the idle transition is still shown during the 10s grace window.
        let seq_post = state
            .store
            .append_event(
                "agent.prompted",
                Some(spec.entity_id.clone()),
                None,
                json!({ "agent_id": spec.entity_id, "prompt": "fresh post-idle prompt" }),
            )
            .unwrap()
            .seq;
        let mut after_msgs = vec![];
        overlay_unconsumed_prompted_events(&state, &spec, &mut after_msgs);
        assert_eq!(after_msgs.len(), 1);
        assert_eq!(after_msgs[0].id, format!("pending-ev-{seq_post}"));
        assert_eq!(after_msgs[0].text, "fresh post-idle prompt");
    }

    #[test]
    fn claude_live_queue_handles_attachments_xml_removals_completion_interrupt_and_idle() {
        // 1. `attachment` `queued_command` without a preceding `remove` clears `live_queue`.
        let jsonl_att = r#"
{"type":"queue-operation","operation":"enqueue","timestamp":"2026-12-16T10:00:01Z","content":"alpha"}
{"type":"attachment","timestamp":"2026-12-16T10:00:02Z","attachment":{"type":"queued_command","prompt":"alpha","timestamp":"2026-12-16T10:00:01Z"}}
"#;
        let msgs_att = parse_claude_transcript_str(jsonl_att).unwrap();
        assert_eq!(msgs_att.len(), 1, "expected single absorbed message: {msgs_att:#?}");
        assert!(!msgs_att[0].queued);
        assert_eq!(msgs_att[0].text, "alpha");

        // 2. `<task-notification>` `remove`/`dequeue` must NOT fall through to FIFO and steal a real prompt.
        let jsonl_xml = r#"
{"type":"queue-operation","operation":"enqueue","timestamp":"2026-12-16T10:00:01Z","content":"real user prompt"}
{"type":"queue-operation","operation":"enqueue","timestamp":"2026-12-16T10:00:02Z","content":"<task-notification>bg done</task-notification>"}
{"type":"queue-operation","operation":"remove","timestamp":"2026-12-16T10:00:03Z","content":"<task-notification>bg done</task-notification>"}
"#;
        let msgs_xml = parse_claude_transcript_str(jsonl_xml).unwrap();
        assert_eq!(msgs_xml.len(), 1, "xml remove stole real queued prompt: {msgs_xml:#?}");
        assert!(msgs_xml[0].queued);
        assert_eq!(msgs_xml[0].text, "real user prompt");

        // 3. Stale `enqueue` followed by a completed assistant turn (`end_turn`) is evicted.
        let jsonl_done = r#"
{"type":"user","timestamp":"2026-12-16T10:00:00Z","message":{"role":"user","content":"start"}}
{"type":"queue-operation","operation":"enqueue","timestamp":"2026-12-16T10:00:01Z","content":"stale queued"}
{"type":"assistant","timestamp":"2026-12-16T10:00:02Z","message":{"id":"m1","stop_reason":"tool_use","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]}}
{"type":"assistant","timestamp":"2026-12-16T10:00:05Z","message":{"id":"m2","stop_reason":"end_turn","content":[{"type":"text","text":"All done."}]}}
"#;
        let msgs_done = parse_claude_transcript_str(jsonl_done).unwrap();
        assert!(
            msgs_done.iter().all(|m| !m.queued),
            "stale queue entry survived completed assistant turn: {msgs_done:#?}"
        );

        // 4. Mid-turn `tool_use` keeps genuinely in-flight queued prompt intact.
        let jsonl_mid = r#"
{"type":"user","timestamp":"2026-12-16T10:00:00Z","message":{"role":"user","content":"start"}}
{"type":"queue-operation","operation":"enqueue","timestamp":"2026-12-16T10:00:01Z","content":"in flight"}
{"type":"assistant","timestamp":"2026-12-16T10:00:02Z","message":{"id":"m1","stop_reason":"tool_use","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]}}
"#;
        let msgs_mid = parse_claude_transcript_str(jsonl_mid).unwrap();
        assert_eq!(msgs_mid.iter().filter(|m| m.queued).count(), 1);
        assert_eq!(msgs_mid.last().unwrap().text, "in flight");

        // 5. `[Request interrupted by user]` evicts prior `live_queue` entries.
        let jsonl_int = r#"
{"type":"user","timestamp":"2026-12-16T10:00:00Z","message":{"role":"user","content":"start"}}
{"type":"queue-operation","operation":"enqueue","timestamp":"2026-12-16T10:00:01Z","content":"aborted queued"}
{"type":"user","timestamp":"2026-12-16T10:00:03Z","message":{"role":"user","content":"[Request interrupted by user]"}}
"#;
        let msgs_int = parse_claude_transcript_str(jsonl_int).unwrap();
        assert!(
            msgs_int.iter().all(|m| !m.queued),
            "queued prompt survived user interrupt: {msgs_int:#?}"
        );

        // 6. Overlay strips cached `claude-q-*` entries when session status is Idle.
        let (state, spec_idle) = test_state_and_spec("claude-idle-q", EntityStatus::Idle);
        let mut cached_with_q = msgs_mid;
        overlay_unconsumed_prompted_events(&state, &spec_idle, &mut cached_with_q);
        assert!(
            cached_with_q.iter().all(|m| !(m.queued && m.id.starts_with("claude-q-"))),
            "cached claude-q-* entry must not render while agent is Idle: {cached_with_q:#?}"
        );
    }

    #[test]
    fn normalize_strips_system_notices_image_only_receipts_work_and_timeless_messages_are_bounded() {
        assert_eq!(
            normalize_prompt_text(
                "[MetroDeck System Notice: Project Git Pipeline was switched to DIRECT mode.]\n\nship it"
            ),
            "ship it"
        );

        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let agent = format!("agent-img-rcpt-{}", uuid::Uuid::now_v7());

        // Image-only prompt must still record a receipt and match an image-only echo.
        record_prompt_receipt(
            &store,
            &agent,
            "cmd-img-only",
            "[Attached image: /tmp/uploads/only.png]",
            Some(101),
        );
        // System-notice-prefixed prompt must match its stripped echo.
        record_prompt_receipt(
            &store,
            &agent,
            "cmd-notice",
            "[MetroDeck System Notice: switched to DIRECT.]\n\nrun build",
            Some(102),
        );

        let receipts = receipts_for_agent(&store, &agent);
        assert_eq!(receipts.len(), 2, "image-only prompt receipt must not be dropped");

        let now_str = Utc::now().to_rfc3339();
        let mut msgs = vec![
            TranscriptMessage {
                images: vec!["data:image/png;base64,AAAA".into()],
                ..mk_msg("u-img", "user", "", Some(now_str.clone()))
            },
            mk_msg("u-txt", "user", "run build", Some(now_str)),
        ];
        annotate_prompt_receipts(&mut msgs, &receipts);
        assert_eq!(msgs[0].command_id.as_deref(), Some("cmd-img-only"));
        assert_eq!(msgs[1].command_id.as_deref(), Some("cmd-notice"));

        // `created_at: None` user message followed by an earlier assistant reply must NOT be
        // hijacked by a brand-new receipt from 30 minutes later.
        let mut old_timeless = vec![
            mk_msg("u-old-none", "user", "yes", None),
            mk_msg("a-old", "assistant", "done", Some("2026-12-16T10:00:05Z".into())),
        ];
        let new_rcpt = PromptReceipt {
            command_id: "cmd-new-yes".into(),
            prompt_norm: "yes".into(),
            delivered_at: ts_iso("2026-12-16T10:30:00Z"),
            event_seq: Some(200),
        };
        annotate_prompt_receipts(&mut old_timeless, &[new_rcpt.clone()]);
        assert_eq!(
            old_timeless[0].command_id, None,
            "new receipt hijacked an old created_at: None message followed by an earlier reply"
        );

        // When the subsequent message is at or after `delivered_at - slack`, claiming still works.
        let mut recent_timeless = vec![
            mk_msg("u-recent-none", "user", "yes", None),
            mk_msg(
                "a-recent",
                "assistant",
                "working",
                Some("2026-12-16T10:30:02Z".into()),
            ),
        ];
        annotate_prompt_receipts(&mut recent_timeless, &[new_rcpt]);
        assert_eq!(recent_timeless[0].command_id.as_deref(), Some("cmd-new-yes"));
    }

    #[test]
    fn acp_merge_deduplicates_multi_step_turn_leading_assistant_system_notice_and_tail_slice() {
        // 1. Multi-step turn where disk stamped prompt earlier than live AND split assistant blocks.
        let disk_multi = vec![
            mk_msg("d-0", "user", "old", Some("2026-12-16T09:00:00Z".into())),
            mk_msg("d-1", "assistant", "old reply", Some("2026-12-16T09:00:05Z".into())),
            mk_msg("d-2", "user", "Q", Some("2026-12-16T10:00:00Z".into())),
            mk_msg("d-3", "assistant", "step 1", Some("2026-12-16T10:00:01Z".into())),
            mk_msg("d-4", "assistant", "step 2", Some("2026-12-16T10:00:05Z".into())),
        ];
        let live_multi = vec![
            mk_msg("l-0", "user", "Q", Some("2026-12-16T10:00:02Z".into())),
            mk_msg("l-1", "assistant", "step 1\n\nstep 2", Some("2026-12-16T10:00:02Z".into())),
        ];
        let merged_multi = merge_acp_disk_and_live_messages(disk_multi, live_multi);
        assert_eq!(merged_multi.len(), 4, "multi-step turn duplicated: {merged_multi:#?}");
        assert_eq!(merged_multi.iter().filter(|m| m.text == "Q").count(), 1);
        assert_eq!(merged_multi[3].text, "step 1\n\nstep 2");

        // 2. Leading assistant message in `live` does not duplicate disk's assistant message.
        let disk_lead = vec![
            mk_msg("d-0", "user", "Q1", Some("2026-12-16T10:00:00Z".into())),
            mk_msg("d-1", "assistant", "A1", Some("2026-12-16T10:00:05Z".into())),
            mk_msg("d-2", "user", "Q2", Some("2026-12-16T10:01:00Z".into())),
            mk_msg("d-3", "assistant", "A2", Some("2026-12-16T10:01:05Z".into())),
        ];
        let live_lead = vec![
            mk_msg("l-0", "assistant", "A1", Some("2026-12-16T10:00:06Z".into())),
            mk_msg("l-1", "user", "Q2", Some("2026-12-16T10:01:01Z".into())),
            mk_msg("l-2", "assistant", "A2", Some("2026-12-16T10:01:05Z".into())),
        ];
        let merged_lead = merge_acp_disk_and_live_messages(disk_lead, live_lead);
        assert_eq!(merged_lead.len(), 4, "leading live assistant duplicated: {merged_lead:#?}");
        assert_eq!(merged_lead.iter().filter(|m| m.text == "A1").count(), 1);

        // 3. System-notice normalization across disk/live seam prevents duplicate user bubbles.
        let disk_notice = vec![
            mk_msg(
                "d-n0",
                "user",
                "[MetroDeck System Notice: Project Git Pipeline was switched to DIRECT mode.]\n\nship it",
                Some("2026-12-16T10:00:00Z".into()),
            ),
            mk_msg("d-n1", "assistant", "shipped", Some("2026-12-16T10:00:05Z".into())),
        ];
        let live_notice = vec![
            mk_msg("l-n0", "user", "ship it", Some("2026-12-16T10:00:01Z".into())),
            mk_msg("l-n1", "assistant", "shipped", Some("2026-12-16T10:00:05Z".into())),
        ];
        let merged_notice = merge_acp_disk_and_live_messages(disk_notice, live_notice);
        assert_eq!(merged_notice.len(), 2, "system-notice seam duplicated: {merged_notice:#?}");

        // 4. ACP tail-slice never slices past `live_first_ts` and preserves exact `total_count`.
        let base_old = ts_iso("2026-12-16T09:00:00Z");
        let base_live = ts_iso("2026-12-16T10:00:00Z");
        let mut big_disk = Vec::new();
        for i in 0..40 {
            let role = if i % 2 == 0 { "user" } else { "assistant" };
            big_disk.push(mk_msg(
                &format!("old-{i}"),
                role,
                &format!("old msg {i}"),
                Some((base_old + chrono::Duration::seconds(i as i64)).to_rfc3339()),
            ));
        }
        big_disk.push(mk_msg(
            "live-u",
            "user",
            "big turn",
            Some(base_live.to_rfc3339()),
        ));
        for i in 0..109 {
            big_disk.push(mk_msg(
                &format!("split-{i}"),
                "assistant",
                &format!("tool block {i}"),
                Some((base_live + chrono::Duration::seconds(1 + i as i64)).to_rfc3339()),
            ));
        }
        let live_tail = vec![
            mk_msg(
                "l-u",
                "user",
                "big turn",
                Some((base_live + chrono::Duration::seconds(2)).to_rfc3339()),
            ),
            mk_msg(
                "l-a",
                "assistant",
                "final aggregated answer",
                Some((base_live + chrono::Duration::seconds(120)).to_rfc3339()),
            ),
        ];

        let ws = acp_tail_window_start(&big_disk, &live_tail, 25);
        assert!(
            ws <= 40,
            "window_start ({ws}) sliced past live turn start (index 40)"
        );
        let tail_merged = merge_acp_disk_and_live_messages(big_disk[ws..].to_vec(), live_tail.clone());
        let full_merged = merge_acp_disk_and_live_messages(big_disk, live_tail);
        assert_eq!(
            ws + tail_merged.len(),
            full_merged.len(),
            "ACP tail-slice corrupted total_count"
        );
        assert_eq!(tail_merged.last().unwrap().text, "final aggregated answer");
    }

    #[test]
    fn paginate_before_id_resolves_canonical_index_and_returns_preceding_page() {
        let (state, spec) = test_state_and_spec("before-id", EntityStatus::Idle);
        let base = ts_iso("2026-12-16T10:00:00Z");
        let mut all = Vec::new();
        for i in 0..120 {
            let role = if i % 2 == 0 { "user" } else { "assistant" };
            all.push(mk_msg(
                &format!("agy-{i}"),
                role,
                &format!("message {i}"),
                Some((base + chrono::Duration::seconds(i as i64)).to_rfc3339()),
            ));
        }
        let all_arc = Arc::new(all);

        // Anchor at message index 85 (`agy-85`), limit 30 -> indices 55..85
        let (page, total_count, start_index, has_more) = paginate_arc_with_overlay(
            &state,
            &spec,
            Arc::clone(&all_arc),
            Some(30),
            None,
            Some("agy-85"),
        );
        assert_eq!(total_count, 120);
        assert_eq!(start_index, 55);
        assert!(has_more);
        assert_eq!(page.len(), 30);
        assert_eq!(page.first().unwrap().id, "agy-55");
        assert_eq!(page.last().unwrap().id, "agy-84");

        // Anchor near beginning (`agy-12`), limit 30 -> indices 0..12, has_more = false
        let (head_page, head_total, head_start, head_more) = paginate_arc_with_overlay(
            &state,
            &spec,
            Arc::clone(&all_arc),
            Some(30),
            None,
            Some("agy-12"),
        );
        assert_eq!(head_total, 120);
        assert_eq!(head_start, 0);
        assert!(!head_more);
        assert_eq!(head_page.len(), 12);
        assert_eq!(head_page.first().unwrap().id, "agy-0");
        assert_eq!(head_page.last().unwrap().id, "agy-11");

        // Missing anchor falls back gracefully to `len - limit` (120 - 30 = 90) -> indices 60..90
        let (fb_page, fb_total, fb_start, fb_more) = paginate_arc_with_overlay(
            &state,
            &spec,
            Arc::clone(&all_arc),
            Some(30),
            None,
            Some("nonexistent-tail-id"),
        );
        assert_eq!(fb_total, 120);
        assert_eq!(fb_start, 60);
        assert!(fb_more);
        assert_eq!(fb_page.len(), 30);
        assert_eq!(fb_page.first().unwrap().id, "agy-60");
        assert_eq!(fb_page.last().unwrap().id, "agy-89");
    }

    #[test]
    fn unwrap_claude_pasted_content_tags_handles_id_closing_standard_and_mixed_text() {
        // Exact Claude Code tmux bracketed-paste format with id repeated on closing tag
        assert_eq!(
            unwrap_claude_pasted_content_tags(
                r#"<pasted_content id="c103">fix the login bug</pasted_content id="c103">"#
            ),
            "fix the login bug"
        );
        // Standard XML closing tag
        assert_eq!(
            unwrap_claude_pasted_content_tags(
                r#"<pasted_content id="a1b2">multi\nline\npaste</pasted_content>"#
            ),
            r#"multi\nline\npaste"#
        );
        // Mixed prose + multiple pasted blocks
        assert_eq!(
            unwrap_claude_pasted_content_tags(
                r#"Check this: <pasted_content id="c103">first block</pasted_content id="c103"> and <pasted_content id="d404">second block</pasted_content id="d404">!"#
            ),
            "Check this: first block and second block!"
        );
        // Unclosed tag at EOF
        assert_eq!(
            unwrap_claude_pasted_content_tags(r#"<pasted_content id="f900">unclosed text"#),
            "unclosed text"
        );
        // Plain text untouched
        assert_eq!(
            unwrap_claude_pasted_content_tags("normal user message"),
            "normal user message"
        );
        // Full Claude JSONL transcript parsing + prompt_match_key dedup
        let jsonl = concat!(
            r#"{"type":"user","uuid":"u1","timestamp":"2026-12-26T10:00:00Z","message":{"role":"user","content":"<pasted_content id=\"c103\">hello from tmux paste</pasted_content id=\"c103\">"}}"#,
            "\n",
            r#"{"type":"queue-operation","operation":"enqueue","timestamp":"2026-12-26T10:00:05Z","content":"<pasted_content id=\"b202\">queued follow up</pasted_content id=\"b202\">"}"#,
            "\n"
        );
        let msgs = parse_claude_transcript_str(jsonl).expect("parse claude jsonl");
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].role, "user");
        assert_eq!(msgs[0].text, "hello from tmux paste");
        assert!(!msgs[0].queued);
        assert_eq!(msgs[1].role, "user");
        assert_eq!(msgs[1].text, "queued follow up");
        assert!(msgs[1].queued);
        assert_eq!(
            prompt_match_key(r#"<pasted_content id="c103">hello from tmux paste</pasted_content id="c103">"#),
            prompt_match_key("hello from tmux paste")
        );
    }

    #[test]
    fn transcript_discovery_rejects_traversal_conversation_ids() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-transcript-cid-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let brain = tmp.join(".gemini").join("antigravity-cli").join("brain");
        std::fs::create_dir_all(&brain).unwrap();
        let claude_projs = tmp.join("projects").join("p1");
        std::fs::create_dir_all(&claude_projs).unwrap();
        // Plant an out-of-tree target file that traversal `../secret` would hit if unvalidated
        std::fs::write(tmp.join("projects").join("secret.jsonl"), "{}\n").unwrap();

        let empty_claimed = HashSet::new();
        for bad in ["../secret", "..", "a/b", r"a\b", "bad\0id"] {
            assert!(
                find_claude_transcript(&tmp, Some(bad), &empty_claimed, None).is_none(),
                "claude discovery must reject traversal cid '{bad}'"
            );
            assert!(
                find_agy_transcript(&tmp, Some(bad), &empty_claimed, None).is_none(),
                "agy discovery must reject traversal cid '{bad}'"
            );
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
