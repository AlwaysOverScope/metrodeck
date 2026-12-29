//! Optional WebSocket Realtime Collaboration Hub (`/api/v1/collab/ws`).
//!
//! Architecture:
//! - Orthogonal ephemeral overlay on top of MetroDeck's durable offline-first sync & notes storage.
//! - Supports all three deployment modes through one protocol:
//!   1. Standalone / Multi-Device Personal (`CollabScope::Personal`): same `user_id` across two
//!      computers mirrors half-typed prompt drafts and shows live device presence.
//!   2. Data-Synced Notes (`note:<project_id>:<rel_path>`): live editing presence, cursor lines,
//!      ephemeral live buffers, and `note_persisted` handoff events decoupled from storage sync.
//!   3. Teams & Organizations (`CollabScope::Org`): strict tenant partition keys, server-verified
//!      identity binding, per-user draft slots (non-destructive teammate previews), and pluggable
//!      `CollabAuthorizer` RBAC enforcement (`Owner` / `Admin` / `Editor` / `Viewer`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::IpAddr;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Extension, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use metrodeck_protocol::{
    CollabActor, CollabClientFrame, CollabConfig, CollabDraftState, CollabNoteLiveState,
    CollabPresenceEntry, CollabRole, CollabScope, CollabServerFrame, CollabStatusResponse,
    CollabTextOp, InfraAuthMode, UpdateCollabConfigRequest,
};
use ring::digest::{digest, SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use crate::auth::{VerifiedOidcIdentity, VerifiedOperatorAuth};
use crate::state::AppState;

const COLLAB_CONFIG_KEY: &str = "collab_ws_config";
const COLLAB_MEMBER_ROLES_KEY: &str = "collab_member_roles";
const COLLAB_CONFIG_CACHE_TTL: Duration = Duration::from_secs(5);

const OUTBOUND_CHANNEL_CAPACITY: usize = 64;
const WS_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const WS_PING_INTERVAL: Duration = Duration::from_secs(30);
const WS_AUTH_CHECK_INTERVAL: Duration = Duration::from_secs(30);
const WS_IDLE_PONG_TIMEOUT: Duration = Duration::from_secs(90);

const WS_RATE_LIMIT_PER_SEC: f64 = 40.0;
const WS_RATE_LIMIT_BURST: f64 = 80.0;
const WS_RATE_LIMIT_MAX_STRIKES: u32 = 5;

const MAX_GLOBAL_CONNECTIONS: usize = 256;
const MAX_CONNECTIONS_PER_USER: usize = 16;
const MAX_ACTIVE_ROOMS: usize = 256;
const MAX_JOINED_ROOMS_PER_CONN: usize = 32;
const MAX_WARM_DRAFT_ROOMS_PER_USER: usize = 16;
const MAX_DRAFTS_PER_ROOM: usize = 32;
const MAX_DRAFT_TEXT_BYTES: usize = 64 * 1024;
const MAX_DRAFT_OP_HISTORY: usize = 256;
const MAX_DRAFT_OP_HISTORY_BYTES: usize = 256 * 1024;
const DEFAULT_MAX_PEERS_PER_ROOM: usize = 32;

fn committed_draft_op_bytes(entry: &CommittedDraftOp) -> usize {
    entry
        .client_id
        .len()
        .saturating_add(32)
        .saturating_add(
            entry
                .ops
                .iter()
                .map(|o| o.insert.len().saturating_add(32))
                .sum::<usize>(),
        )
}
const MAX_ROOM_ID_LEN: usize = 256;
const MAX_TEXT_FIELD_LEN: usize = 128;
const STALE_ROOM_DRAFT_TTL: Duration = Duration::from_secs(15 * 60);

const WS_TICKET_PREFIX: &str = "mdk_wst_";
const WS_TICKET_TTL: Duration = Duration::from_secs(30);
const WS_TICKET_TTL_SECS: u64 = 30;
const MAX_PENDING_WS_TICKETS: usize = 512;

/// JavaScript `Number.MAX_SAFE_INTEGER` (`2^53 - 1`), ensuring monotonic server versions/revisions
/// round-trip losslessly through JSON and browser clients and cannot be poisoned to `u64::MAX`.
const MAX_SAFE_JS_INTEGER: u64 = 9_007_199_254_740_991;

/// Pluggable RBAC & tenant authorizer seam for the realtime collaboration hub.
/// Core enforces `CollabRole` + room format + tenant matching; enterprise plugins can attach
/// organization membership and project ACL checks without changing the wire protocol.
pub trait CollabAuthorizer: Send + Sync {
    fn can_join(
        &self,
        _scope: &CollabScope,
        _actor: &CollabActor,
        room_id: &str,
    ) -> Result<(), &'static str> {
        validate_room_id(room_id)
    }

    fn can_write_draft(
        &self,
        _scope: &CollabScope,
        actor: &CollabActor,
        room_id: &str,
    ) -> Result<(), &'static str> {
        match parse_room_id(room_id)? {
            ParsedRoom::Draft { .. } => {}
            _ => return Err("draft writes require a draft: room"),
        }
        if !actor.role.can_write() {
            return Err("read-only viewer role cannot edit drafts");
        }
        Ok(())
    }

    fn can_write_note(
        &self,
        _scope: &CollabScope,
        actor: &CollabActor,
        room_id: &str,
    ) -> Result<(), &'static str> {
        match parse_room_id(room_id)? {
            ParsedRoom::Note { .. } => {}
            _ => return Err("note writes require a note: room"),
        }
        if !actor.role.can_write() {
            return Err("read-only viewer role cannot edit notes");
        }
        Ok(())
    }
}

pub struct DefaultCollabAuthorizer;
impl CollabAuthorizer for DefaultCollabAuthorizer {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedRoom<'a> {
    Draft {
        project_id: &'a str,
        session_key: &'a str,
    },
    Note {
        project_id: &'a str,
        rel_path: &'a str,
    },
    Project {
        project_id: &'a str,
    },
}

impl<'a> ParsedRoom<'a> {
    pub fn project_id(&self) -> &'a str {
        match self {
            Self::Draft { project_id, .. }
            | Self::Note { project_id, .. }
            | Self::Project { project_id } => project_id,
        }
    }
}

fn is_valid_room_project_id(pid: &str) -> bool {
    !pid.is_empty()
        && !pid.contains('/')
        && !pid.contains('\\')
        && !pid.contains(':')
        && !pid.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn normalize_note_rel_path(rel_path: &str) -> String {
    rel_path
        .trim()
        .replace('\\', "/")
        .trim_start_matches('/')
        .to_string()
}

pub fn parse_room_id(room_id: &str) -> Result<ParsedRoom<'_>, &'static str> {
    let trimmed = room_id.trim();
    if trimmed != room_id || trimmed.is_empty() || trimmed.len() > MAX_ROOM_ID_LEN {
        return Err("invalid room_id length or whitespace");
    }
    if trimmed.contains("..")
        || trimmed.contains('\0')
        || trimmed.contains('\r')
        || trimmed.contains('\n')
        || trimmed.chars().any(char::is_control)
    {
        return Err("room_id contains forbidden sequence");
    }
    if let Some(rest) = trimmed.strip_prefix("draft:") {
        let Some((project_id, session_key)) = rest.split_once(':') else {
            return Err("draft room_id must match draft:<project_id>:<session_key>");
        };
        if !is_valid_room_project_id(project_id) || session_key.trim().is_empty() {
            return Err("invalid draft room_id components");
        }
        return Ok(ParsedRoom::Draft {
            project_id,
            session_key,
        });
    }
    if let Some(rest) = trimmed.strip_prefix("note:") {
        let Some((project_id, rel_path)) = rest.split_once(':') else {
            return Err("note room_id must match note:<project_id>:<rel_path>");
        };
        if !is_valid_room_project_id(project_id)
            || rel_path.trim().is_empty()
            || rel_path.starts_with('/')
            || rel_path.starts_with('\\')
            || rel_path.split(['/', '\\']).any(|seg| seg == "..")
        {
            return Err("invalid note room_id components");
        }
        return Ok(ParsedRoom::Note {
            project_id,
            rel_path,
        });
    }
    if let Some(project_id) = trimmed.strip_prefix("project:") {
        if !is_valid_room_project_id(project_id) {
            return Err("invalid project room_id component");
        }
        return Ok(ParsedRoom::Project { project_id });
    }
    Err("room_id must start with draft:, note:, or project:")
}

pub fn validate_room_id(room_id: &str) -> Result<(), &'static str> {
    parse_room_id(room_id).map(|_| ())
}

fn validate_room_project_exists(
    state: &AppState,
    room_id: &str,
) -> Result<(), (&'static str, String)> {
    let parsed = parse_room_id(room_id).map_err(|msg| ("invalid_room", msg.to_string()))?;
    let project_id = parsed.project_id();
    // "__global__" (and legacy UI "global") represent cross-project global scratchpad/chat rooms.
    if project_id == "__global__" || project_id == "global" {
        return Ok(());
    }
    if state.store.get_project(project_id).is_err() {
        return Err((
            "project_not_found",
            format!("project '{project_id}' does not exist"),
        ));
    }
    Ok(())
}

fn sanitize_short(raw: &str, fallback: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_TEXT_FIELD_LEN)
        .collect();
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

fn sha256_b64(raw: &str) -> String {
    let d = digest(&SHA256, raw.as_bytes());
    URL_SAFE_NO_PAD.encode(d.as_ref())
}

fn generate_ws_ticket() -> String {
    let mut bytes = [0u8; 32];
    if SystemRandom::new().fill(&mut bytes).is_err() {
        let u1 = Uuid::new_v4();
        let u2 = Uuid::new_v4();
        bytes[..16].copy_from_slice(u1.as_bytes());
        bytes[16..].copy_from_slice(u2.as_bytes());
    }
    format!("{WS_TICKET_PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes))
}

fn validate_collab_relay_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let parsed = reqwest::Url::parse(trimmed).map_err(|e| format!("invalid relay_url: {e}"))?;
    match parsed.scheme() {
        "ws" | "wss" | "http" | "https" => {}
        other => {
            return Err(format!(
                "relay_url must use ws://, wss://, http://, or https:// (got '{other}')"
            ));
        }
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("relay_url must not embed credentials".into());
    }
    let host = parsed
        .host_str()
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "relay_url must include a host".to_string())?;
    let bare_host = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if bare_host.is_empty() {
        return Err("relay_url must include a valid host".into());
    }
    if crate::net_security::is_blocked_metadata_hostname(&bare_host) {
        return Err("relay_url cannot target cloud metadata hosts".into());
    }
    let parsed_ip = bare_host.parse::<IpAddr>().ok();
    if let Some(ip) = parsed_ip {
        if crate::net_security::is_metadata_or_special_ip(ip) {
            return Err("relay_url targets a blocked metadata or special-use IP address".into());
        }
    }
    let is_local_private_or_tailscale = bare_host == "localhost"
        || bare_host.ends_with(".localhost")
        || crate::net_routes::looks_like_mesh_host(&bare_host)
        || bare_host.ends_with(".local")
        || parsed_ip.is_some_and(crate::net_security::is_private_or_loopback_ip);
    if !is_local_private_or_tailscale && matches!(parsed.scheme(), "ws" | "http") {
        return Err(
            "remote relay_url must use wss:// (or https://) for transport encryption".into(),
        );
    }
    Ok(parsed.as_str().to_string())
}

/// Auth session metadata attached to each active WebSocket connection for lifecycle enforcement
/// and active revocation (`kick_device_session` / `kick_subject` / `kick_all`).
#[derive(Debug, Clone, Default)]
pub struct ConnAuthMeta {
    pub sub: Option<String>,
    pub email: Option<String>,
    pub device_session_id: Option<String>,
    pub expires_at: Option<i64>,
    pub pairing_token_hash: Option<String>,
}

impl ConnAuthMeta {
    pub fn from_auth(
        identity: Option<&VerifiedOidcIdentity>,
        pairing_token_hash: Option<String>,
    ) -> Self {
        match identity {
            Some(id) => Self {
                sub: Some(id.sub.clone()),
                email: id.email.clone(),
                device_session_id: id.device_session_id.clone(),
                expires_at: id.expires_at,
                pairing_token_hash,
            },
            None => Self {
                sub: None,
                email: None,
                device_session_id: None,
                expires_at: None,
                pairing_token_hash,
            },
        }
    }
}

#[derive(Debug)]
struct TokenBucket {
    tokens: f64,
    capacity: f64,
    refill_per_sec: f64,
    last_refill: Instant,
}

impl TokenBucket {
    fn new(rate_per_sec: f64, burst: f64) -> Self {
        Self {
            tokens: burst,
            capacity: burst,
            refill_per_sec: rate_per_sec,
            last_refill: Instant::now(),
        }
    }

    fn allow(&mut self, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.last_refill).as_secs_f64();
        if elapsed > 0.0 {
            self.tokens = (self.tokens + elapsed * self.refill_per_sec).min(self.capacity);
            self.last_refill = now;
        }
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

struct WsTicketEntry {
    identity: Option<VerifiedOidcIdentity>,
    pairing_hash: Option<String>,
    expires_at: Instant,
}

#[derive(Debug)]
struct ConnectedPeer {
    scope: CollabScope,
    actor: CollabActor,
    tx: mpsc::Sender<CollabServerFrame>,
    kick_tx: Option<oneshot::Sender<(&'static str, String)>>,
    rooms: HashSet<String>,
    auth_meta: ConnAuthMeta,
    hello_completed: bool,
    verified_oidc: bool,
}

#[derive(Debug, Clone)]
struct CommittedDraftOp {
    version: u64,
    client_id: String,
    ops: Vec<CollabTextOp>,
}

/// Elementary single-action UTF-16 OT operation used internally for TP1-exact transformation.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ElemOp {
    Delete { index: u32, len: u32 },
    Insert { index: u32, text: String },
}

fn utf16_len(s: &str) -> u32 {
    s.encode_utf16().count().min(u32::MAX as usize) as u32
}

fn utf16_offset_to_byte_index(s: &str, utf16_offset: u32) -> usize {
    let mut acc: u32 = 0;
    for (byte_idx, ch) in s.char_indices() {
        if acc >= utf16_offset {
            return byte_idx;
        }
        acc = acc.saturating_add(ch.len_utf16() as u32);
    }
    s.len()
}

fn apply_text_op(text: &str, op: &CollabTextOp) -> String {
    let total_u16 = utf16_len(text);
    let start_u16 = op.index.min(total_u16);
    let end_u16 = start_u16.saturating_add(op.delete_count).min(total_u16);
    let start_byte = utf16_offset_to_byte_index(text, start_u16);
    let end_byte = utf16_offset_to_byte_index(text, end_u16);
    let mut out = String::with_capacity(
        text.len()
            .saturating_sub(end_byte.saturating_sub(start_byte))
            .saturating_add(op.insert.len()),
    );
    out.push_str(&text[..start_byte]);
    out.push_str(&op.insert);
    out.push_str(&text[end_byte..]);
    out
}

fn apply_text_ops(text: &str, ops: &[CollabTextOp]) -> String {
    let mut cur = text.to_string();
    for op in ops {
        cur = apply_text_op(&cur, op);
    }
    cur
}

fn compute_single_splice_diff(old: &str, new: &str, base_version: u64) -> CollabTextOp {
    let old_chars: Vec<char> = old.chars().collect();
    let new_chars: Vec<char> = new.chars().collect();
    let mut prefix = 0usize;
    while prefix < old_chars.len()
        && prefix < new_chars.len()
        && old_chars[prefix] == new_chars[prefix]
    {
        prefix += 1;
    }
    let mut old_end = old_chars.len();
    let mut new_end = new_chars.len();
    while old_end > prefix
        && new_end > prefix
        && old_chars[old_end - 1] == new_chars[new_end - 1]
    {
        old_end -= 1;
        new_end -= 1;
    }
    let index: u32 = old_chars[..prefix]
        .iter()
        .map(|c| c.len_utf16() as u32)
        .sum();
    let delete_count: u32 = old_chars[prefix..old_end]
        .iter()
        .map(|c| c.len_utf16() as u32)
        .sum();
    let insert: String = new_chars[prefix..new_end].iter().collect();
    CollabTextOp {
        base_version,
        index,
        delete_count,
        insert,
        client_op_id: None,
    }
}

fn op_to_elems(op: &CollabTextOp) -> Vec<ElemOp> {
    let mut out = Vec::new();
    if op.delete_count > 0 {
        out.push(ElemOp::Delete {
            index: op.index,
            len: op.delete_count,
        });
    }
    if !op.insert.is_empty() {
        out.push(ElemOp::Insert {
            index: op.index,
            text: op.insert.clone(),
        });
    }
    out
}

fn ops_to_elems(ops: &[CollabTextOp]) -> Vec<ElemOp> {
    let mut out = Vec::new();
    for op in ops {
        out.extend(op_to_elems(op));
    }
    out
}

fn elems_to_ops(elems: Vec<ElemOp>, base_version: u64, client_op_id: Option<u64>) -> Vec<CollabTextOp> {
    let mut out: Vec<CollabTextOp> = Vec::new();
    for elem in elems {
        match elem {
            ElemOp::Delete { index, len } if len > 0 => {
                out.push(CollabTextOp {
                    base_version,
                    index,
                    delete_count: len,
                    insert: String::new(),
                    client_op_id,
                });
            }
            ElemOp::Insert { index, text } if !text.is_empty() => {
                if let Some(last) = out.last_mut() {
                    if last.insert.is_empty() && last.index == index {
                        last.insert = text;
                        continue;
                    }
                }
                out.push(CollabTextOp {
                    base_version,
                    index,
                    delete_count: 0,
                    insert: text,
                    client_op_id,
                });
            }
            _ => {}
        }
    }
    out
}

/// Transform a single pair of concurrent elementary ops `(a, b)` authored against the same state.
/// Returns `(a_prime, b_prime)` satisfying TP1: `apply(apply(s, a), b') == apply(apply(s, b), a')`.
fn transform_elem_pair(a: ElemOp, b: ElemOp, a_wins_tie: bool) -> (Vec<ElemOp>, Vec<ElemOp>) {
    match (a, b) {
        (
            ElemOp::Insert {
                index: ia,
                text: sa,
            },
            ElemOp::Insert {
                index: ib,
                text: sb,
            },
        ) => {
            let la = utf16_len(&sa);
            let lb = utf16_len(&sb);
            if ia < ib || (ia == ib && a_wins_tie) {
                (
                    vec![ElemOp::Insert {
                        index: ia,
                        text: sa,
                    }],
                    vec![ElemOp::Insert {
                        index: ib.saturating_add(la),
                        text: sb,
                    }],
                )
            } else {
                (
                    vec![ElemOp::Insert {
                        index: ia.saturating_add(lb),
                        text: sa,
                    }],
                    vec![ElemOp::Insert {
                        index: ib,
                        text: sb,
                    }],
                )
            }
        }
        (
            ElemOp::Insert {
                index: ia,
                text: sa,
            },
            ElemOp::Delete { index: ib, len: db },
        ) => {
            let la = utf16_len(&sa);
            let b_end = ib.saturating_add(db);
            if ia <= ib {
                (
                    vec![ElemOp::Insert {
                        index: ia,
                        text: sa,
                    }],
                    vec![ElemOp::Delete {
                        index: ib.saturating_add(la),
                        len: db,
                    }],
                )
            } else if ia >= b_end {
                (
                    vec![ElemOp::Insert {
                        index: ia.saturating_sub(db),
                        text: sa,
                    }],
                    vec![ElemOp::Delete { index: ib, len: db }],
                )
            } else {
                // Insert strictly inside deleted range: preserve the insert at `ib` and split delete around it.
                let left_len = ia.saturating_sub(ib);
                let right_len = b_end.saturating_sub(ia);
                let mut b_out = Vec::new();
                if left_len > 0 {
                    b_out.push(ElemOp::Delete {
                        index: ib,
                        len: left_len,
                    });
                }
                if right_len > 0 {
                    // After deleting `left_len` at `ib`, the preserved insert sits at `[ib, ib + la)`,
                    // so the remaining right slice begins at `ib + la`.
                    b_out.push(ElemOp::Delete {
                        index: ib.saturating_add(la),
                        len: right_len,
                    });
                }
                (
                    vec![ElemOp::Insert {
                        index: ib,
                        text: sa,
                    }],
                    b_out,
                )
            }
        }
        (
            ElemOp::Delete { index: ia, len: da },
            ElemOp::Insert {
                index: ib,
                text: sb,
            },
        ) => {
            let (b_out, a_out) = transform_elem_pair(
                ElemOp::Insert {
                    index: ib,
                    text: sb,
                },
                ElemOp::Delete { index: ia, len: da },
                !a_wins_tie,
            );
            (a_out, b_out)
        }
        (ElemOp::Delete { index: ia, len: da }, ElemOp::Delete { index: ib, len: db }) => {
            let a_end = ia.saturating_add(da);
            let b_end = ib.saturating_add(db);
            let ov_start = ia.max(ib);
            let ov_end = a_end.min(b_end);
            let ov_len = ov_end.saturating_sub(ov_start);

            let new_da = da.saturating_sub(ov_len);
            let new_ia = if ia <= ib {
                ia
            } else {
                ib.saturating_add(ia.saturating_sub(b_end))
            };
            let new_db = db.saturating_sub(ov_len);
            let new_ib = if ib <= ia {
                ib
            } else {
                ia.saturating_add(ib.saturating_sub(a_end))
            };

            let a_out = if new_da > 0 {
                vec![ElemOp::Delete {
                    index: new_ia,
                    len: new_da,
                }]
            } else {
                vec![]
            };
            let b_out = if new_db > 0 {
                vec![ElemOp::Delete {
                    index: new_ib,
                    len: new_db,
                }]
            } else {
                vec![]
            };
            (a_out, b_out)
        }
    }
}

fn transform_lists(
    as_list: Vec<ElemOp>,
    bs_list: Vec<ElemOp>,
    a_wins_tie: bool,
) -> (Vec<ElemOp>, Vec<ElemOp>) {
    if as_list.is_empty() {
        return (Vec::new(), bs_list);
    }
    if bs_list.is_empty() {
        return (as_list, Vec::new());
    }
    if as_list.len() == 1 && bs_list.len() == 1 {
        let a = as_list.into_iter().next().unwrap();
        let b = bs_list.into_iter().next().unwrap();
        return transform_elem_pair(a, b, a_wins_tie);
    }
    if bs_list.len() > 1 {
        let mut cur_as = as_list;
        let mut out_bs = Vec::new();
        for b in bs_list {
            let (next_as, b_prime) = transform_lists(cur_as, vec![b], a_wins_tie);
            cur_as = next_as;
            out_bs.extend(b_prime);
        }
        return (cur_as, out_bs);
    }
    // bs_list.len() == 1 && as_list.len() > 1
    let mut cur_bs = bs_list;
    let mut out_as = Vec::new();
    for a in as_list {
        let (a_prime, next_bs) = transform_lists(vec![a], cur_bs, a_wins_tie);
        out_as.extend(a_prime);
        cur_bs = next_bs;
    }
    (out_as, cur_bs)
}

fn transform_cursor_pos(pos: u32, op: &CollabTextOp, bias_after_insert_at_pos: bool) -> u32 {
    let mut p = pos;
    if op.delete_count > 0 {
        let del_start = op.index;
        let del_end = op.index.saturating_add(op.delete_count);
        if p >= del_end {
            p = p.saturating_sub(op.delete_count);
        } else if p > del_start {
            p = del_start;
        }
    }
    let ins_len = utf16_len(&op.insert);
    if ins_len > 0 && (op.index < p || (bias_after_insert_at_pos && op.index == p)) {
        p = p.saturating_add(ins_len);
    }
    p
}

fn transform_cursor_through_ops(
    pos: Option<u32>,
    ops: &[CollabTextOp],
    max_len_u16: u32,
    bias_after_insert_at_pos: bool,
) -> Option<u32> {
    let mut p = pos?;
    for op in ops {
        p = transform_cursor_pos(p, op, bias_after_insert_at_pos);
    }
    Some(p.min(max_len_u16))
}

#[derive(Debug)]
struct RoomState {
    /// Connected peers currently joined in this room (`conn_id -> presence`).
    peers: HashMap<String, CollabPresenceEntry>,
    /// Per-user draft slots (`user_id -> latest draft`). Same-user devices share a slot and
    /// collaborate live with OT; different users in an org keep independent slots for previews.
    drafts: HashMap<String, CollabDraftState>,
    /// Monotonic server-assigned draft version per user (survives `DraftClear`).
    draft_versions: HashMap<String, u64>,
    /// Bounded recent committed OT ops per user slot for transforming concurrent edits.
    draft_op_history: HashMap<String, VecDeque<CommittedDraftOp>>,
    /// Highest committed `client_op_id` per WebSocket connection (`conn_id -> op_id`) so a
    /// duplicate/retransmitted op on the same connection is idempotently acked and never doubled.
    last_client_op_id: HashMap<String, u64>,
    /// Latest ephemeral live note buffer / cursor overlay.
    note: Option<CollabNoteLiveState>,
    /// Monotonic server-assigned note revision.
    note_revision: u64,
    last_activity: Instant,
}

impl RoomState {
    fn new() -> Self {
        Self {
            peers: HashMap::new(),
            drafts: HashMap::new(),
            draft_versions: HashMap::new(),
            draft_op_history: HashMap::new(),
            last_client_op_id: HashMap::new(),
            note: None,
            note_revision: 0,
            last_activity: Instant::now(),
        }
    }
}

struct HubInner {
    connections: HashMap<String, ConnectedPeer>,
    /// Keyed by `(scope.partition_key(), room_id)` for strict multi-tenant isolation.
    rooms: HashMap<(String, String), RoomState>,
}

pub struct CollabHub {
    instance_id: String,
    inner: Mutex<HubInner>,
    authorizer: Arc<dyn CollabAuthorizer>,
    config_cache: RwLock<Option<(CollabConfig, Instant)>>,
    ws_tickets: Mutex<HashMap<String, WsTicketEntry>>,
}

impl Default for CollabHub {
    fn default() -> Self {
        Self::new()
    }
}

fn ensure_unique_client_id(
    connections: &HashMap<String, ConnectedPeer>,
    scope_key: &str,
    self_conn_id: &str,
    candidate: &str,
) -> String {
    let base = sanitize_short(candidate, self_conn_id);
    let collision = connections.iter().any(|(cid, peer)| {
        cid != self_conn_id
            && peer.scope.partition_key() == scope_key
            && peer.actor.client_id == base
    });
    if !collision {
        return base;
    }
    let suffix_start = self_conn_id.len().saturating_sub(6);
    let suffix = &self_conn_id[suffix_start..];
    let max_prefix = MAX_TEXT_FIELD_LEN.saturating_sub(suffix.len() + 1);
    let prefix: String = base.chars().take(max_prefix).collect();
    format!("{prefix}-{suffix}")
}

fn broadcast_or_evict_locked(
    inner: &mut HubInner,
    recipients: Vec<String>,
    frame: CollabServerFrame,
) {
    let mut slow_conns: Vec<String> = Vec::new();
    for rid in recipients {
        if let Some(peer_conn) = inner.connections.get(&rid) {
            if peer_conn.tx.try_send(frame.clone()).is_err() {
                slow_conns.push(rid);
            }
        }
    }
    if !slow_conns.is_empty() {
        let initial: Vec<(String, Option<(&'static str, String)>)> = slow_conns
            .into_iter()
            .map(|cid| {
                (
                    cid,
                    Some((
                        "slow_consumer",
                        "outbound frame queue full; disconnecting slow consumer".into(),
                    )),
                )
            })
            .collect();
        disconnect_connections_locked(inner, initial);
    }
}

fn scope_peers_locked(inner: &HubInner, scope_key: &str) -> Vec<CollabActor> {
    let mut peers: Vec<CollabActor> = inner
        .connections
        .values()
        .filter(|c| c.scope.partition_key() == scope_key)
        .map(|c| c.actor.clone())
        .collect();
    peers.sort_by(|a, b| {
        a.device_name
            .to_ascii_lowercase()
            .cmp(&b.device_name.to_ascii_lowercase())
            .then_with(|| {
                a.display_name
                    .to_ascii_lowercase()
                    .cmp(&b.display_name.to_ascii_lowercase())
            })
            .then_with(|| a.client_id.cmp(&b.client_id))
    });
    peers
}

fn broadcast_scope_peers_locked(
    inner: &mut HubInner,
    scope_key: &str,
    exclude_conn_id: Option<&str>,
) -> Vec<CollabActor> {
    let peers = scope_peers_locked(inner, scope_key);
    let recipients: Vec<String> = inner
        .connections
        .iter()
        .filter(|(cid, c)| {
            c.scope.partition_key() == scope_key && exclude_conn_id != Some(cid.as_str())
        })
        .map(|(cid, _)| cid.clone())
        .collect();
    if !recipients.is_empty() {
        let frame = CollabServerFrame::ScopePeers {
            connected_peers: peers.len(),
            peers: peers.clone(),
        };
        broadcast_or_evict_locked(inner, recipients, frame);
    }
    peers
}

/// Collect unique recipient connection IDs for a room broadcast (excluding `exclude_conn_id`).
/// For `draft:<project_id>:<session_key>` rooms, also fans out to peers watching the parent
/// `project:<project_id>` room in the same tenant scope so other devices see live drafts,
/// clears, typing, and session presence across all sessions without clicking into each one.
fn draft_or_room_recipients_locked(
    inner: &HubInner,
    scope_key: &str,
    room_id: &str,
    exclude_conn_id: Option<&str>,
) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<String> = Vec::new();
    let mut collect_from = |rid: &str| {
        if let Some(room) = inner.rooms.get(&(scope_key.to_string(), rid.to_string())) {
            for cid in room.peers.keys() {
                if exclude_conn_id == Some(cid.as_str()) {
                    continue;
                }
                if seen.insert(cid.clone()) {
                    out.push(cid.clone());
                }
            }
        }
    };
    collect_from(room_id);
    if let Ok(ParsedRoom::Draft { project_id, .. }) = parse_room_id(room_id) {
        let project_room = format!("project:{project_id}");
        collect_from(&project_room);
    }
    out
}

fn disconnect_connections_locked(
    inner: &mut HubInner,
    initial: Vec<(String, Option<(&'static str, String)>)>,
) {
    let mut queue: VecDeque<(String, Option<(&'static str, String)>)> = initial.into();
    let mut affected_scopes: HashSet<String> = HashSet::new();
    loop {
        while let Some((conn_id, reason)) = queue.pop_front() {
            let Some(mut conn) = inner.connections.remove(&conn_id) else {
                continue;
            };
            if let Some((code, msg)) = reason {
                let _ = conn.tx.try_send(CollabServerFrame::Error {
                    code: code.into(),
                    message: msg.clone(),
                });
                if let Some(kick_tx) = conn.kick_tx.take() {
                    let _ = kick_tx.send((code, msg));
                }
            }
            drop(conn.tx);

            let scope_key = conn.scope.partition_key();
            affected_scopes.insert(scope_key.clone());
            for room_id in conn.rooms {
                let key = (scope_key.clone(), room_id.clone());
                if let Some(room) = inner.rooms.get_mut(&key) {
                    room.peers.remove(&conn_id);
                    room.last_client_op_id.remove(&conn_id);
                    room.last_activity = Instant::now();
                }
                let recipients = draft_or_room_recipients_locked(
                    inner,
                    &scope_key,
                    &room_id,
                    Some(&conn_id),
                );
                if recipients.is_empty() {
                    continue;
                }
                let left_frame = CollabServerFrame::PeerLeft {
                    room_id,
                    client_id: conn.actor.client_id.clone(),
                    user_id: conn.actor.user_id.clone(),
                };
                for rid in recipients {
                    if let Some(peer_conn) = inner.connections.get(&rid) {
                        if peer_conn.tx.try_send(left_frame.clone()).is_err() {
                            queue.push_back((
                                rid,
                                Some((
                                    "slow_consumer",
                                    "outbound frame queue full; disconnecting slow consumer".into(),
                                )),
                            ));
                        }
                    }
                }
            }
        }
        if affected_scopes.is_empty() {
            break;
        }
        let scopes_to_notify: Vec<String> = affected_scopes.drain().collect();
        for scope_key in scopes_to_notify {
            let peers = scope_peers_locked(inner, &scope_key);
            let recipients: Vec<String> = inner
                .connections
                .iter()
                .filter(|(_, c)| c.scope.partition_key() == scope_key)
                .map(|(cid, _)| cid.clone())
                .collect();
            if recipients.is_empty() {
                continue;
            }
            let scope_frame = CollabServerFrame::ScopePeers {
                connected_peers: peers.len(),
                peers,
            };
            for rid in recipients {
                if let Some(peer_conn) = inner.connections.get(&rid) {
                    if peer_conn.tx.try_send(scope_frame.clone()).is_err() {
                        queue.push_back((
                            rid,
                            Some((
                                "slow_consumer",
                                "outbound frame queue full; disconnecting slow consumer".into(),
                            )),
                        ));
                    }
                }
            }
        }
        if queue.is_empty() {
            break;
        }
    }
    prune_stale_rooms(inner);
}

impl CollabHub {
    pub fn new() -> Self {
        Self::with_authorizer(Arc::new(DefaultCollabAuthorizer))
    }

    pub fn with_authorizer(authorizer: Arc<dyn CollabAuthorizer>) -> Self {
        Self {
            instance_id: format!("mdt-collab-{}", Uuid::now_v7().simple()),
            inner: Mutex::new(HubInner {
                connections: HashMap::new(),
                rooms: HashMap::new(),
            }),
            authorizer,
            config_cache: RwLock::new(None),
            ws_tickets: Mutex::new(HashMap::new()),
        }
    }

    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    /// Return the cached `CollabConfig` if it is still within the 5-second TTL.
    pub fn cached_config(&self) -> Option<CollabConfig> {
        let guard = self.config_cache.read().unwrap_or_else(|e| e.into_inner());
        let (cfg, fetched_at) = guard.as_ref()?;
        if fetched_at.elapsed() < COLLAB_CONFIG_CACHE_TTL {
            Some(cfg.clone())
        } else {
            None
        }
    }

    /// Store a freshly loaded or updated `CollabConfig` in the in-memory TTL cache.
    pub fn set_cached_config(&self, cfg: CollabConfig) {
        let mut guard = self.config_cache.write().unwrap_or_else(|e| e.into_inner());
        *guard = Some((cfg, Instant::now()));
    }

    /// Immediately invalidate the cached `CollabConfig` (called on config mutation).
    pub fn invalidate_config_cache(&self) {
        let mut guard = self.config_cache.write().unwrap_or_else(|e| e.into_inner());
        *guard = None;
    }

    /// Mint a short-lived (30s TTL), single-use CSPRNG WebSocket ticket bound to the caller's
    /// verified identity / pairing token hash. Capped at `MAX_PENDING_WS_TICKETS`.
    pub fn mint_ws_ticket(
        &self,
        identity: Option<VerifiedOidcIdentity>,
        pairing_hash: Option<String>,
    ) -> String {
        let ticket = generate_ws_ticket();
        let key = sha256_b64(&ticket);
        let now = Instant::now();
        let mut tickets = self.ws_tickets.lock().unwrap_or_else(|e| e.into_inner());
        tickets.retain(|_, entry| entry.expires_at > now);
        if tickets.len() >= MAX_PENDING_WS_TICKETS {
            if let Some(oldest_key) = tickets
                .iter()
                .min_by_key(|(_, entry)| entry.expires_at)
                .map(|(k, _)| k.clone())
            {
                tickets.remove(&oldest_key);
            }
        }
        tickets.insert(
            key,
            WsTicketEntry {
                identity,
                pairing_hash,
                expires_at: now + WS_TICKET_TTL,
            },
        );
        ticket
    }

    /// Atomically consume a single-use WebSocket ticket if valid and unexpired.
    pub fn consume_ws_ticket(
        &self,
        ticket: &str,
    ) -> Option<(Option<VerifiedOidcIdentity>, Option<String>)> {
        let trimmed = ticket.trim();
        if trimmed.is_empty() || trimmed.len() > 256 {
            return None;
        }
        let key = sha256_b64(trimmed);
        let now = Instant::now();
        let mut tickets = self.ws_tickets.lock().unwrap_or_else(|e| e.into_inner());
        tickets.retain(|_, entry| entry.expires_at > now);
        let entry = tickets.remove(&key)?;
        if entry.expires_at > now {
            Some((entry.identity, entry.pairing_hash))
        } else {
            None
        }
    }

    /// Actively disconnect every WebSocket session bound to a revoked device session ID
    /// and invalidate any pending WS tickets for that session.
    pub fn kick_device_session(&self, session_id: &str) {
        {
            let mut tickets = self.ws_tickets.lock().unwrap_or_else(|e| e.into_inner());
            tickets.retain(|_, entry| {
                entry
                    .identity
                    .as_ref()
                    .and_then(|id| id.device_session_id.as_deref())
                    != Some(session_id)
            });
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let targets: Vec<(String, Option<(&'static str, String)>)> = inner
            .connections
            .iter()
            .filter(|(_, c)| c.auth_meta.device_session_id.as_deref() == Some(session_id))
            .map(|(cid, _)| {
                (
                    cid.clone(),
                    Some(("session_revoked", "device session was revoked".into())),
                )
            })
            .collect();
        if !targets.is_empty() {
            disconnect_connections_locked(&mut inner, targets);
        }
    }

    /// Actively disconnect every WebSocket session belonging to a revoked OIDC subject (`sub`)
    /// and invalidate any pending WS tickets for that subject.
    pub fn kick_subject(&self, sub: &str) {
        {
            let mut tickets = self.ws_tickets.lock().unwrap_or_else(|e| e.into_inner());
            tickets.retain(|_, entry| {
                entry.identity.as_ref().map(|id| id.sub.as_str()) != Some(sub)
            });
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let targets: Vec<(String, Option<(&'static str, String)>)> = inner
            .connections
            .iter()
            .filter(|(_, c)| c.auth_meta.sub.as_deref() == Some(sub) || c.actor.user_id == sub)
            .map(|(cid, _)| {
                (
                    cid.clone(),
                    Some(("session_revoked", "user session was revoked".into())),
                )
            })
            .collect();
        if !targets.is_empty() {
            disconnect_connections_locked(&mut inner, targets);
        }
    }

    /// Actively disconnect all WebSocket connections and purge all pending WS tickets.
    pub fn kick_all(&self) {
        self.kick_all_with_reason("session_revoked", "all sessions were terminated by server");
    }

    /// Actively disconnect all WebSocket connections with a custom error code/message.
    pub fn kick_all_with_reason(&self, code: &'static str, message: impl Into<String>) {
        let msg = message.into();
        {
            let mut tickets = self.ws_tickets.lock().unwrap_or_else(|e| e.into_inner());
            tickets.clear();
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let targets: Vec<(String, Option<(&'static str, String)>)> = inner
            .connections
            .keys()
            .map(|cid| (cid.clone(), Some((code, msg.clone()))))
            .collect();
        if !targets.is_empty() {
            disconnect_connections_locked(&mut inner, targets);
        }
    }

    /// Pre-upgrade admission check for global and per-user connection limits.
    pub fn can_accept_connection(&self, user_id: &str) -> Result<(), (&'static str, String)> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.connections.len() >= MAX_GLOBAL_CONNECTIONS {
            return Err((
                "hub_full",
                "maximum concurrent collaboration connections reached".into(),
            ));
        }
        let user_conns = inner
            .connections
            .values()
            .filter(|c| c.actor.user_id == user_id)
            .count();
        if user_conns >= MAX_CONNECTIONS_PER_USER {
            return Err((
                "connection_limit",
                "maximum concurrent collaboration connections per user reached".into(),
            ));
        }
        Ok(())
    }

    pub fn register_connection(
        &self,
        scope: CollabScope,
        actor: CollabActor,
        tx: mpsc::Sender<CollabServerFrame>,
    ) -> Result<(String, usize), (&'static str, String)> {
        self.register_connection_with_auth(
            scope,
            actor,
            tx,
            None,
            ConnAuthMeta::default(),
            false,
        )
        .map(|(cid, count, _)| (cid, count))
    }

    pub fn register_connection_with_auth(
        &self,
        scope: CollabScope,
        mut actor: CollabActor,
        tx: mpsc::Sender<CollabServerFrame>,
        kick_tx: Option<oneshot::Sender<(&'static str, String)>>,
        auth_meta: ConnAuthMeta,
        verified_oidc: bool,
    ) -> Result<(String, usize, CollabActor), (&'static str, String)> {
        let conn_id = format!("conn_{}", Uuid::now_v7().simple());
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.connections.len() >= MAX_GLOBAL_CONNECTIONS {
            return Err((
                "hub_full",
                "maximum concurrent collaboration connections reached".into(),
            ));
        }
        let user_conns = inner
            .connections
            .values()
            .filter(|c| c.actor.user_id == actor.user_id)
            .count();
        if user_conns >= MAX_CONNECTIONS_PER_USER {
            return Err((
                "connection_limit",
                "maximum concurrent collaboration connections per user reached".into(),
            ));
        }

        let scope_key = scope.partition_key();
        actor.client_id =
            ensure_unique_client_id(&inner.connections, &scope_key, &conn_id, &actor.client_id);
        let registered_actor = actor.clone();
        inner.connections.insert(
            conn_id.clone(),
            ConnectedPeer {
                scope,
                actor,
                tx,
                kick_tx,
                rooms: HashSet::new(),
                auth_meta,
                hello_completed: false,
                verified_oidc,
            },
        );
        let peer_count = inner
            .connections
            .values()
            .filter(|c| c.scope.partition_key() == scope_key)
            .count();
        Ok((conn_id, peer_count, registered_actor))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_connection_hello(
        &self,
        conn_id: &str,
        client_id: String,
        display_name: Option<String>,
        device_name: Option<String>,
        platform: Option<String>,
        requested_org_id: Option<String>,
        requested_workspace_id: Option<String>,
        enforce_org_id: Option<&str>,
        enforce_workspace_id: Option<&str>,
    ) -> Result<(CollabScope, CollabActor, usize), (&'static str, String)> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let (
            current_scope,
            current_client_id,
            hello_completed,
            has_rooms,
            verified_oidc,
            has_verified_email,
        ) = match inner.connections.get(conn_id) {
            Some(c) => (
                c.scope.clone(),
                c.actor.client_id.clone(),
                c.hello_completed,
                !c.rooms.is_empty(),
                c.verified_oidc,
                c.actor.email.is_some(),
            ),
            None => return Err(("not_connected", "connection not registered".into())),
        };

        let prev_scope_key = current_scope.partition_key();

        let req_org = requested_org_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let req_ws = requested_workspace_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        // Enforce immutable tenant scope after initial handshake or once rooms are joined.
        if hello_completed || has_rooms {
            match &current_scope {
                CollabScope::Org {
                    org_id,
                    workspace_id,
                } => {
                    if let Some(ro) = req_org {
                        if ro != org_id {
                            return Err((
                                "scope_locked",
                                "cannot change org_id after initial handshake".into(),
                            ));
                        }
                    }
                    if let Some(rw) = req_ws {
                        if workspace_id.as_deref() != Some(rw) {
                            return Err((
                                "scope_locked",
                                "cannot change workspace_id after initial handshake".into(),
                            ));
                        }
                    }
                }
                CollabScope::Personal { .. } => {
                    if req_org.is_some() || req_ws.is_some() {
                        return Err((
                            "scope_locked",
                            "cannot change scope after initial handshake".into(),
                        ));
                    }
                }
            }
        }

        // Bind scope strictly from server-side daemon config (`org_id` + `workspace_id`).
        let bound_scope = if !hello_completed {
            if let Some(required_org) = enforce_org_id.map(str::trim).filter(|s| !s.is_empty()) {
                if let Some(ro) = req_org {
                    if ro != required_org {
                        return Err((
                            "org_mismatch",
                            format!(
                                "requested org '{ro}' does not match daemon org '{required_org}'"
                            ),
                        ));
                    }
                }
                let required_ws = enforce_workspace_id
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                match required_ws {
                    Some(ws) => {
                        if let Some(rw) = req_ws {
                            if rw != ws {
                                return Err((
                                    "workspace_mismatch",
                                    format!(
                                        "requested workspace '{rw}' does not match daemon workspace '{ws}'"
                                    ),
                                ));
                            }
                        }
                        CollabScope::Org {
                            org_id: required_org.to_string(),
                            workspace_id: Some(ws.to_string()),
                        }
                    }
                    None => {
                        if req_ws.is_some() {
                            return Err((
                                "workspace_mismatch",
                                "workspace_id cannot be set by client when daemon workspace_id is unset".into(),
                            ));
                        }
                        CollabScope::Org {
                            org_id: required_org.to_string(),
                            workspace_id: None,
                        }
                    }
                }
            } else {
                if req_org.is_some() || req_ws.is_some() {
                    return Err((
                        "org_mismatch",
                        "cannot attach org/workspace scope on a personal-mode daemon".into(),
                    ));
                }
                current_scope
            }
        } else {
            current_scope
        };

        let scope_key = bound_scope.partition_key();
        let requested_cid = sanitize_short(&client_id, &current_client_id);

        // Disallow changing `client_id` once handshake completed or rooms were joined (prevents ghost presence).
        let final_client_id = if (hello_completed || has_rooms) && requested_cid != current_client_id
        {
            return Err((
                "client_id_locked",
                "cannot change client_id after initial handshake or joining rooms".into(),
            ));
        } else if hello_completed || has_rooms {
            current_client_id
        } else {
            ensure_unique_client_id(&inner.connections, &scope_key, conn_id, &requested_cid)
        };

        let (scope, actor, joined_rooms) = {
            let conn = inner
                .connections
                .get_mut(conn_id)
                .ok_or_else(|| ("not_connected", "connection not registered".to_string()))?;
            conn.scope = bound_scope;
            conn.actor.client_id = final_client_id;
            conn.hello_completed = true;

            if let Some(dn) = display_name.as_deref().filter(|s| !s.trim().is_empty()) {
                // When authenticated via OIDC with verified claims, keep display_name bound to
                // verified identity (or sanitize and forbid '@' to prevent spoofing another user's email).
                if verified_oidc {
                    if !has_verified_email {
                        let clean = sanitize_short(dn, &conn.actor.display_name);
                        if !clean.contains('@') {
                            conn.actor.display_name = clean;
                        }
                    }
                } else {
                    let clean = sanitize_short(dn, &conn.actor.display_name);
                    if !clean.contains('@') {
                        conn.actor.display_name = clean;
                    }
                }
            }
            if let Some(dev) = device_name.as_deref().filter(|s| !s.trim().is_empty()) {
                conn.actor.device_name = sanitize_short(dev, &conn.actor.device_name);
            }
            if let Some(plat) = platform.as_deref().filter(|s| !s.trim().is_empty()) {
                let p = plat.trim().to_ascii_lowercase();
                if matches!(p.as_str(), "desktop" | "web" | "android") {
                    conn.actor.platform = p;
                }
            }
            (
                conn.scope.clone(),
                conn.actor.clone(),
                conn.rooms.iter().cloned().collect::<Vec<_>>(),
            )
        };

        // Atomically sync updated actor metadata into any already-joined rooms (prevents ghost presence).
        for room_id in joined_rooms {
            let key = (scope_key.clone(), room_id);
            if let Some(room) = inner.rooms.get_mut(&key) {
                if let Some(entry) = room.peers.get_mut(conn_id) {
                    entry.actor = actor.clone();
                    entry.last_seen_at = Utc::now();
                }
            }
        }

        let peers = broadcast_scope_peers_locked(&mut inner, &scope_key, Some(conn_id));
        if prev_scope_key != scope_key {
            let _ = broadcast_scope_peers_locked(&mut inner, &prev_scope_key, None);
        }
        let peer_count = peers.len();
        Ok((scope, actor, peer_count))
    }

    pub fn join_room(
        &self,
        conn_id: &str,
        room_id: &str,
        max_peers_per_room: usize,
        allow_presence: bool,
    ) -> Result<CollabServerFrame, (&'static str, String)> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        prune_stale_rooms(&mut inner);

        let (scope, actor, already_joined, joined_count) = match inner.connections.get(conn_id) {
            Some(c) => (
                c.scope.clone(),
                c.actor.clone(),
                c.rooms.contains(room_id),
                c.rooms.len(),
            ),
            None => return Err(("not_connected", "connection not registered".into())),
        };

        if let Err(msg) = self.authorizer.can_join(&scope, &actor, room_id) {
            return Err(("forbidden", msg.to_string()));
        }
        if !already_joined && joined_count >= MAX_JOINED_ROOMS_PER_CONN {
            return Err((
                "room_limit",
                "maximum concurrent rooms per connection reached".into(),
            ));
        }

        let key = (scope.partition_key(), room_id.to_string());
        if !inner.rooms.contains_key(&key) && inner.rooms.len() >= MAX_ACTIVE_ROOMS {
            // Security (COL-R6-H3): LRU-evict the oldest empty warm-draft room before refusing
            // new active rooms so sticky 15-min warm drafts can never lock out the hub.
            let lru_empty_key = inner
                .rooms
                .iter()
                .filter(|(_, r)| r.peers.is_empty())
                .min_by_key(|(_, r)| r.last_activity)
                .map(|(k, _)| k.clone());
            if let Some(evict_key) = lru_empty_key {
                inner.rooms.remove(&evict_key);
            } else {
                return Err(("hub_full", "maximum active collaboration rooms reached".into()));
            }
        }

        let peer_limit = max_peers_per_room.clamp(2, 128);
        let room = inner.rooms.entry(key.clone()).or_insert_with(RoomState::new);
        if !room.peers.contains_key(conn_id) && room.peers.len() >= peer_limit {
            return Err(("room_full", "collaboration room peer limit reached".into()));
        }

        let presence = CollabPresenceEntry {
            actor: actor.clone(),
            room_id: room_id.to_string(),
            activity: "viewing".into(),
            cursor_start: None,
            cursor_end: None,
            cursor_line: None,
            cursor_col: None,
            cursor_x: None,
            cursor_y: None,
            selected_ids: None,
            active_tool: None,
            last_seen_at: Utc::now(),
        };
        room.peers.insert(conn_id.to_string(), presence.clone());
        room.last_activity = Instant::now();

        let scope_key = scope.partition_key();
        let now_utc = Utc::now();
        let draft_ttl = chrono::Duration::seconds(STALE_ROOM_DRAFT_TTL.as_secs() as i64);

        let (snapshot_peers, snapshot_drafts, snapshot_note) =
            if let Ok(ParsedRoom::Project { project_id }) = parse_room_id(room_id) {
                let draft_prefix = format!("draft:{project_id}:");
                let mut peers_out: Vec<CollabPresenceEntry> = inner
                    .rooms
                    .get(&key)
                    .map(|r| r.peers.values().cloned().collect())
                    .unwrap_or_default();
                let mut drafts_out: Vec<CollabDraftState> = Vec::new();
                for ((r_scope, r_id), r_state) in inner.rooms.iter_mut() {
                    if r_scope != &scope_key || !r_id.starts_with(&draft_prefix) {
                        continue;
                    }
                    r_state
                        .drafts
                        .retain(|_, d| now_utc.signed_duration_since(d.updated_at) < draft_ttl);
                    r_state
                        .draft_op_history
                        .retain(|uid, _| r_state.drafts.contains_key(uid));
                    peers_out.extend(r_state.peers.values().cloned());
                    drafts_out.extend(r_state.drafts.values().cloned());
                }
                (peers_out, drafts_out, None)
            } else {
                let r = inner.rooms.get_mut(&key).unwrap();
                r.drafts
                    .retain(|_, d| now_utc.signed_duration_since(d.updated_at) < draft_ttl);
                r.draft_op_history
                    .retain(|uid, _| r.drafts.contains_key(uid));
                (
                    r.peers.values().cloned().collect(),
                    r.drafts.values().cloned().collect(),
                    r.note.clone(),
                )
            };

        let snapshot = CollabServerFrame::RoomSnapshot {
            room_id: room_id.to_string(),
            peers: snapshot_peers,
            drafts: snapshot_drafts,
            note: snapshot_note,
        };
        let recipient_ids =
            draft_or_room_recipients_locked(&inner, &scope_key, room_id, Some(conn_id));

        if let Some(c) = inner.connections.get_mut(conn_id) {
            c.rooms.insert(room_id.to_string());
        }

        if allow_presence && !recipient_ids.is_empty() {
            let update_frame = CollabServerFrame::PresenceUpdate {
                room_id: room_id.to_string(),
                peer: presence,
            };
            broadcast_or_evict_locked(&mut inner, recipient_ids, update_frame);
        }

        Ok(snapshot)
    }

    pub fn leave_room(&self, conn_id: &str, room_id: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let (scope_key, client_id, user_id) = match inner.connections.get_mut(conn_id) {
            Some(c) => {
                c.rooms.remove(room_id);
                (
                    c.scope.partition_key(),
                    c.actor.client_id.clone(),
                    c.actor.user_id.clone(),
                )
            }
            None => return,
        };

        let key = (scope_key.clone(), room_id.to_string());
        if let Some(room) = inner.rooms.get_mut(&key) {
            room.peers.remove(conn_id);
            room.last_activity = Instant::now();
        }
        let recipients =
            draft_or_room_recipients_locked(&inner, &scope_key, room_id, Some(conn_id));

        if !recipients.is_empty() {
            let left_frame = CollabServerFrame::PeerLeft {
                room_id: room_id.to_string(),
                client_id,
                user_id,
            };
            broadcast_or_evict_locked(&mut inner, recipients, left_frame);
        }
        prune_stale_rooms(&mut inner);
    }

    pub fn unregister_connection(&self, conn_id: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        disconnect_connections_locked(&mut inner, vec![(conn_id.to_string(), None)]);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_presence(
        &self,
        conn_id: &str,
        room_id: &str,
        activity: String,
        cursor_line: Option<u32>,
        cursor_col: Option<u32>,
        cursor_x: Option<f64>,
        cursor_y: Option<f64>,
        selected_ids: Option<Vec<String>>,
        active_tool: Option<String>,
        allow_presence: bool,
    ) -> Result<(), (&'static str, String)> {
        self.handle_presence_with_cursors(
            conn_id,
            room_id,
            activity,
            None,
            None,
            cursor_line,
            cursor_col,
            cursor_x,
            cursor_y,
            selected_ids,
            active_tool,
            allow_presence,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_presence_with_cursors(
        &self,
        conn_id: &str,
        room_id: &str,
        activity: String,
        cursor_start: Option<u32>,
        cursor_end: Option<u32>,
        cursor_line: Option<u32>,
        cursor_col: Option<u32>,
        cursor_x: Option<f64>,
        cursor_y: Option<f64>,
        selected_ids: Option<Vec<String>>,
        active_tool: Option<String>,
        allow_presence: bool,
    ) -> Result<(), (&'static str, String)> {
        self.handle_presence_with_cursors_bounded(
            conn_id,
            room_id,
            activity,
            cursor_start,
            cursor_end,
            cursor_line,
            cursor_col,
            cursor_x,
            cursor_y,
            selected_ids,
            active_tool,
            allow_presence,
            DEFAULT_MAX_PEERS_PER_ROOM,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_presence_with_cursors_bounded(
        &self,
        conn_id: &str,
        room_id: &str,
        activity: String,
        cursor_start: Option<u32>,
        cursor_end: Option<u32>,
        cursor_line: Option<u32>,
        cursor_col: Option<u32>,
        cursor_x: Option<f64>,
        cursor_y: Option<f64>,
        selected_ids: Option<Vec<String>>,
        active_tool: Option<String>,
        allow_presence: bool,
        max_peers_per_room: usize,
    ) -> Result<(), (&'static str, String)> {
        if !allow_presence {
            return Ok(());
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let (scope_key, actor, needs_auto_join) = match inner.connections.get(conn_id) {
            Some(c) if c.rooms.contains(room_id) => (c.scope.partition_key(), c.actor.clone(), false),
            Some(c) => {
                let can_auto_join = match parse_room_id(room_id) {
                    Ok(ParsedRoom::Draft { project_id, .. }) => {
                        let proj_room = format!("project:{project_id}");
                        c.rooms.contains(&proj_room)
                            && c.rooms.len() < MAX_JOINED_ROOMS_PER_CONN
                            && self.authorizer.can_join(&c.scope, &c.actor, room_id).is_ok()
                    }
                    _ => false,
                };
                if can_auto_join {
                    (c.scope.partition_key(), c.actor.clone(), true)
                } else {
                    return Err(("not_joined", "join the room before sending presence".into()));
                }
            }
            None => return Err(("not_connected", "connection not registered".into())),
        };
        let key = (scope_key.clone(), room_id.to_string());
        if needs_auto_join {
            let peer_limit = max_peers_per_room.clamp(2, 128);
            if inner
                .rooms
                .get(&key)
                .is_some_and(|r| !r.peers.contains_key(conn_id) && r.peers.len() >= peer_limit)
            {
                return Err(("room_full", "collaboration room peer limit reached".into()));
            }
            if !inner.rooms.contains_key(&key) && inner.rooms.len() >= MAX_ACTIVE_ROOMS {
                let lru_empty_key = inner
                    .rooms
                    .iter()
                    .filter(|(_, r)| r.peers.is_empty())
                    .min_by_key(|(_, r)| r.last_activity)
                    .map(|(k, _)| k.clone());
                if let Some(evict_key) = lru_empty_key {
                    inner.rooms.remove(&evict_key);
                } else {
                    return Err(("hub_full", "maximum active collaboration rooms reached".into()));
                }
            }
            inner.rooms.entry(key.clone()).or_insert_with(RoomState::new);
            if let Some(c) = inner.connections.get_mut(conn_id) {
                c.rooms.insert(room_id.to_string());
            }
        }
        let sanitize_coord = |v: Option<f64>| -> Option<f64> {
            v.filter(|n| n.is_finite())
                .map(|n| (n.clamp(-1_000_000.0, 1_000_000.0) * 10.0).round() / 10.0)
        };
        let (clean_x, clean_y) = match (sanitize_coord(cursor_x), sanitize_coord(cursor_y)) {
            (Some(x), Some(y)) => (Some(x), Some(y)),
            _ => (None, None),
        };
        let max_cursor_u16 = MAX_DRAFT_TEXT_BYTES as u32;
        let clean_cursor_start = cursor_start.map(|v| v.min(max_cursor_u16));
        let clean_cursor_end = cursor_end.map(|v| v.min(max_cursor_u16)).or(clean_cursor_start);
        let clean_selected: Option<Vec<String>> = selected_ids.and_then(|list| {
            let mut out = Vec::new();
            for raw in list.into_iter().take(32) {
                let s: String = raw
                    .trim()
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(64)
                    .collect();
                if !s.is_empty() && !out.contains(&s) {
                    out.push(s);
                }
            }
            if out.is_empty() { None } else { Some(out) }
        });
        let clean_tool = active_tool.and_then(|raw| {
            let s: String = raw
                .trim()
                .chars()
                .filter(|c| !c.is_control())
                .take(32)
                .collect();
            if s.is_empty() { None } else { Some(s) }
        });
        let entry = CollabPresenceEntry {
            actor,
            room_id: room_id.to_string(),
            activity: sanitize_short(&activity, "viewing"),
            cursor_start: clean_cursor_start,
            cursor_end: clean_cursor_end,
            cursor_line,
            cursor_col,
            cursor_x: clean_x,
            cursor_y: clean_y,
            selected_ids: clean_selected,
            active_tool: clean_tool,
            last_seen_at: Utc::now(),
        };
        if let Some(room) = inner.rooms.get_mut(&key) {
            room.peers.insert(conn_id.to_string(), entry.clone());
            room.last_activity = Instant::now();
        } else {
            return Ok(());
        }
        let recipients =
            draft_or_room_recipients_locked(&inner, &scope_key, room_id, Some(conn_id));
        if !recipients.is_empty() {
            let frame = CollabServerFrame::PresenceUpdate {
                room_id: room_id.to_string(),
                peer: entry,
            };
            broadcast_or_evict_locked(&mut inner, recipients, frame);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_draft_update(
        &self,
        conn_id: &str,
        room_id: String,
        project_id: String,
        session_key: String,
        text: String,
        cursor_start: Option<u32>,
        cursor_end: Option<u32>,
        version: u64,
        allow_draft_sync: bool,
    ) -> Result<(), (&'static str, String)> {
        self.handle_draft_update_with_op(
            conn_id,
            room_id,
            project_id,
            session_key,
            text,
            cursor_start,
            cursor_end,
            version,
            None,
            allow_draft_sync,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_draft_update_with_op(
        &self,
        conn_id: &str,
        room_id: String,
        project_id: String,
        session_key: String,
        text: String,
        cursor_start: Option<u32>,
        cursor_end: Option<u32>,
        version: u64,
        op: Option<CollabTextOp>,
        allow_draft_sync: bool,
    ) -> Result<(), (&'static str, String)> {
        self.handle_draft_update_with_op_bounded(
            conn_id,
            room_id,
            project_id,
            session_key,
            text,
            cursor_start,
            cursor_end,
            version,
            op,
            allow_draft_sync,
            DEFAULT_MAX_PEERS_PER_ROOM,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_draft_update_with_op_bounded(
        &self,
        conn_id: &str,
        room_id: String,
        project_id: String,
        session_key: String,
        text: String,
        cursor_start: Option<u32>,
        cursor_end: Option<u32>,
        version: u64,
        op: Option<CollabTextOp>,
        allow_draft_sync: bool,
        max_peers_per_room: usize,
    ) -> Result<(), (&'static str, String)> {
        if !allow_draft_sync {
            return Err((
                "disabled",
                "live draft sync is disabled on this daemon".into(),
            ));
        }
        // Security (COL-R6-M4): Enforce draft room prefix & exact component match.
        match parse_room_id(&room_id) {
            Ok(ParsedRoom::Draft {
                project_id: room_proj,
                session_key: room_sess,
            }) => {
                if project_id != room_proj || session_key != room_sess {
                    return Err((
                        "room_mismatch",
                        "draft_update project_id/session_key does not match room_id".into(),
                    ));
                }
            }
            _ => {
                return Err((
                    "invalid_room",
                    "draft_update requires a draft:<project_id>:<session_key> room".into(),
                ));
            }
        }
        // Security (COL-R6-H3): Cap draft text & op insert sizes separately from note payload size.
        if text.len() > MAX_DRAFT_TEXT_BYTES
            || op.as_ref().is_some_and(|o| o.insert.len() > MAX_DRAFT_TEXT_BYTES)
        {
            return Err((
                "draft_too_large",
                format!("draft text exceeds maximum size of {MAX_DRAFT_TEXT_BYTES} bytes"),
            ));
        }

        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let project_room_id = format!("project:{project_id}");
        let (scope, actor, needs_auto_join) = match inner.connections.get(conn_id) {
            Some(c) if c.rooms.contains(&room_id) => (c.scope.clone(), c.actor.clone(), false),
            Some(c)
                if c.rooms.contains(&project_room_id)
                    && c.rooms.len() < MAX_JOINED_ROOMS_PER_CONN
                    && self.authorizer.can_join(&c.scope, &c.actor, &room_id).is_ok() =>
            {
                (c.scope.clone(), c.actor.clone(), true)
            }
            Some(_) => return Err(("not_joined", "join the draft room before updating".into())),
            None => return Err(("not_connected", "connection not registered".into())),
        };
        if let Err(msg) = self.authorizer.can_write_draft(&scope, &actor, &room_id) {
            return Err(("forbidden", msg.to_string()));
        }

        let key = (scope.partition_key(), room_id.clone());
        if needs_auto_join {
            let peer_limit = max_peers_per_room.clamp(2, 128);
            if inner
                .rooms
                .get(&key)
                .is_some_and(|r| !r.peers.contains_key(conn_id) && r.peers.len() >= peer_limit)
            {
                return Err(("room_full", "collaboration room peer limit reached".into()));
            }
            if !inner.rooms.contains_key(&key) && inner.rooms.len() >= MAX_ACTIVE_ROOMS {
                let lru_empty_key = inner
                    .rooms
                    .iter()
                    .filter(|(_, r)| r.peers.is_empty())
                    .min_by_key(|(_, r)| r.last_activity)
                    .map(|(k, _)| k.clone());
                if let Some(evict_key) = lru_empty_key {
                    inner.rooms.remove(&evict_key);
                } else {
                    return Err(("hub_full", "maximum active collaboration rooms reached".into()));
                }
            }
            let room = inner.rooms.entry(key.clone()).or_insert_with(RoomState::new);
            room.peers.entry(conn_id.to_string()).or_insert_with(|| CollabPresenceEntry {
                actor: actor.clone(),
                room_id: room_id.clone(),
                activity: "typing".into(),
                cursor_start,
                cursor_end: cursor_end.or(cursor_start),
                cursor_line: None,
                cursor_col: None,
                cursor_x: None,
                cursor_y: None,
                selected_ids: None,
                active_tool: None,
                last_seen_at: Utc::now(),
            });
            if let Some(c) = inner.connections.get_mut(conn_id) {
                c.rooms.insert(room_id.clone());
            }
        }
        let Some(room) = inner.rooms.get_mut(&key) else {
            return Ok(());
        };

        // Prune expired drafts in this room before checking the per-room slot cap.
        let now_utc = Utc::now();
        let draft_ttl = chrono::Duration::seconds(STALE_ROOM_DRAFT_TTL.as_secs() as i64);
        room.drafts
            .retain(|_, d| now_utc.signed_duration_since(d.updated_at) < draft_ttl);
        room.draft_op_history
            .retain(|uid, _| room.drafts.contains_key(uid));

        let has_op = op.is_some();
        let active_draft = room.drafts.get(&actor.user_id);
        let current_text = active_draft.map(|d| d.text.as_str()).unwrap_or("");
        let current_ver = active_draft
            .map(|d| d.version)
            .or_else(|| room.draft_versions.get(&actor.user_id).copied())
            .unwrap_or(0);

        // Legacy whole-string sentinel: version == 0 without an OT op is ignored when an active
        // draft already exists. Never drop live edits based on stale client-side version numbers
        // (WebSocket over TCP is strictly ordered, and concurrent multi-device edits are merged via OT).
        if !has_op && active_draft.is_some() && version == 0 {
            return Ok(());
        }

        let mut adj_cursor_start = cursor_start;
        let mut adj_cursor_end = cursor_end.or(cursor_start);
        let client_op_id = op.as_ref().and_then(|o| o.client_op_id);

        // Idempotency guard: if this exact WebSocket connection already committed `client_op_id`
        // (or a higher op ID), never apply it a second time — re-emit an authoritative `DraftAck`
        // so duplicate retries can never double characters.
        if let Some(cid) = client_op_id {
            if room
                .last_client_op_id
                .get(conn_id)
                .is_some_and(|&prev| cid <= prev)
            {
                let ack = CollabServerFrame::DraftAck {
                    room_id,
                    project_id,
                    session_key,
                    version: current_ver,
                    client_op_id: Some(cid),
                    text: current_text.to_string(),
                    ops: Vec::new(),
                    cursor_start: adj_cursor_start.map(|v| v.min(utf16_len(current_text))),
                    cursor_end: adj_cursor_end.map(|v| v.min(utf16_len(current_text))),
                };
                broadcast_or_evict_locked(&mut inner, vec![conn_id.to_string()], ack);
                return Ok(());
            }
        }

        let (committed_ops, next_text) = if let Some(incoming_op) = op {
            // If an existing warm draft was authored by a DIFFERENT device that is no longer
            // connected to this room (e.g. a laptop that went to sleep), and an active device
            // starts typing fresh from base_version == 0, replace the orphaned warm draft cleanly
            // instead of OT-merging the sleeping device's stale text back into the active composer.
            let orphaned_disconnected_warm_draft = incoming_op.base_version == 0
                && active_draft.is_some_and(|d| {
                    !d.text.is_empty()
                        && d.updated_by.client_id != actor.client_id
                        && !room
                            .peers
                            .values()
                            .any(|p| p.actor.client_id == d.updated_by.client_id)
                });
            let history = room.draft_op_history.get(&actor.user_id);
            let can_ot_against_history = if orphaned_disconnected_warm_draft {
                false
            } else if incoming_op.base_version == current_ver
                || (current_text.is_empty() && incoming_op.base_version <= current_ver)
            {
                true
            } else if incoming_op.base_version < current_ver {
                history.is_some_and(|hist| {
                    hist.front()
                        .is_some_and(|first| first.version <= incoming_op.base_version.saturating_add(1))
                })
            } else {
                // `incoming_op.base_version > current_ver` means the client drifted into a stale
                // epoch (e.g. room eviction/restart); reconcile cleanly via full-text diff instead
                // of blindly applying stale offsets onto an unrelated document state.
                false
            };

            if can_ot_against_history {
                let mut elem_ops = op_to_elems(&incoming_op);
                if incoming_op.base_version < current_ver && !current_text.is_empty() {
                    if let Some(hist) = history {
                        for entry in hist.iter().filter(|e| e.version > incoming_op.base_version) {
                            let hist_elems = ops_to_elems(&entry.ops);
                            let a_wins_tie = actor.client_id < entry.client_id;
                            let (next_elems, _) = transform_lists(elem_ops, hist_elems, a_wins_tie);
                            elem_ops = next_elems;
                            adj_cursor_start = adj_cursor_start.map(|pos| {
                                entry
                                    .ops
                                    .iter()
                                    .fold(pos, |p, o| transform_cursor_pos(p, o, false))
                            });
                            adj_cursor_end = adj_cursor_end.map(|pos| {
                                entry
                                    .ops
                                    .iter()
                                    .fold(pos, |p, o| transform_cursor_pos(p, o, false))
                            });
                        }
                    }
                }
                let final_ops = elems_to_ops(elem_ops, current_ver, client_op_id);
                let merged = apply_text_ops(current_text, &final_ops);
                (final_ops, merged)
            } else {
                // Gap exceeded bounded op history: reconcile cleanly via single-splice diff
                let diff = compute_single_splice_diff(current_text, &text, current_ver);
                let ops = if diff.delete_count == 0 && diff.insert.is_empty() {
                    Vec::new()
                } else {
                    vec![CollabTextOp {
                        client_op_id,
                        ..diff
                    }]
                };
                (ops, text)
            }
        } else {
            let diff = compute_single_splice_diff(current_text, &text, current_ver);
            let ops = if diff.delete_count == 0 && diff.insert.is_empty() {
                Vec::new()
            } else {
                vec![diff]
            };
            (ops, text)
        };

        if next_text.len() > MAX_DRAFT_TEXT_BYTES {
            return Err((
                "draft_too_large",
                format!("draft text exceeds maximum size of {MAX_DRAFT_TEXT_BYTES} bytes"),
            ));
        }

        if !next_text.is_empty()
            && !room.drafts.contains_key(&actor.user_id)
            && room.drafts.len() >= MAX_DRAFTS_PER_ROOM
        {
            return Err((
                "draft_limit",
                "maximum distinct user draft slots per room reached".into(),
            ));
        }

        let next_version = current_ver.saturating_add(1);
        if next_version > MAX_SAFE_JS_INTEGER {
            return Err((
                "version_overflow",
                "draft version exceeded maximum safe integer limit".into(),
            ));
        }

        let next_len_u16 = utf16_len(&next_text);
        adj_cursor_start = adj_cursor_start.map(|v| v.min(next_len_u16));
        adj_cursor_end = adj_cursor_end.map(|v| v.min(next_len_u16));

        room.draft_versions
            .insert(actor.user_id.clone(), next_version);
        if let Some(cid) = client_op_id {
            room.last_client_op_id.insert(conn_id.to_string(), cid);
        }
        {
            let hist = room
                .draft_op_history
                .entry(actor.user_id.clone())
                .or_default();
            hist.push_back(CommittedDraftOp {
                version: next_version,
                client_id: actor.client_id.clone(),
                ops: committed_ops.clone(),
            });
            // Security (RUN-R7-M2): Enforce both count cap and 256 KiB per-user-per-room
            // byte budget on `draft_op_history`, evicting oldest entries first.
            let mut total_bytes: usize = hist.iter().map(committed_draft_op_bytes).sum();
            while hist.len() > MAX_DRAFT_OP_HISTORY || total_bytes > MAX_DRAFT_OP_HISTORY_BYTES {
                if let Some(evicted) = hist.pop_front() {
                    total_bytes = total_bytes.saturating_sub(committed_draft_op_bytes(&evicted));
                } else {
                    break;
                }
            }
        }
        if room.draft_versions.len() > MAX_DRAFTS_PER_ROOM * 2 {
            let active_users: HashSet<String> = room
                .peers
                .values()
                .map(|p| p.actor.user_id.clone())
                .chain(room.drafts.keys().cloned())
                .collect();
            room.draft_versions
                .retain(|uid, _| uid == &actor.user_id || active_users.contains(uid));
            room.draft_op_history
                .retain(|uid, _| uid == &actor.user_id || active_users.contains(uid));
        }

        // Transform every other same-user peer's stored cursor through the committed ops so
        // snapshots & presence stay aligned as collaborators type ahead of each other.
        for (peer_conn_id, peer_entry) in room.peers.iter_mut() {
            if peer_conn_id == conn_id {
                peer_entry.activity = if next_text.is_empty() {
                    "viewing".into()
                } else {
                    "typing".into()
                };
                if adj_cursor_start.is_some() {
                    peer_entry.cursor_start = adj_cursor_start;
                    peer_entry.cursor_end = adj_cursor_end;
                }
                peer_entry.last_seen_at = now_utc;
            } else if peer_entry.actor.user_id == actor.user_id && !committed_ops.is_empty() {
                peer_entry.cursor_start = transform_cursor_through_ops(
                    peer_entry.cursor_start,
                    &committed_ops,
                    next_len_u16,
                    false,
                );
                peer_entry.cursor_end = transform_cursor_through_ops(
                    peer_entry.cursor_end,
                    &committed_ops,
                    next_len_u16,
                    false,
                );
            }
        }

        let draft = CollabDraftState {
            room_id: room_id.clone(),
            project_id: project_id.clone(),
            session_key: session_key.clone(),
            text: next_text.clone(),
            cursor_start: adj_cursor_start,
            cursor_end: adj_cursor_end,
            version: next_version,
            ops: committed_ops.clone(),
            updated_by: actor.clone(),
            updated_at: now_utc,
        };
        if draft.text.is_empty() {
            room.drafts.remove(&actor.user_id);
            room.draft_op_history.remove(&actor.user_id);
        } else {
            room.drafts.insert(actor.user_id.clone(), draft.clone());
        }
        room.last_activity = Instant::now();

        let scope_key = scope.partition_key();
        let recipients =
            draft_or_room_recipients_locked(&inner, &scope_key, &room_id, Some(conn_id));
        if !recipients.is_empty() {
            let frame = CollabServerFrame::DraftBroadcast { draft };
            broadcast_or_evict_locked(&mut inner, recipients, frame);
        }
        if has_op {
            let ack = CollabServerFrame::DraftAck {
                room_id,
                project_id,
                session_key,
                version: next_version,
                client_op_id,
                text: next_text,
                ops: committed_ops,
                cursor_start: adj_cursor_start,
                cursor_end: adj_cursor_end,
            };
            broadcast_or_evict_locked(&mut inner, vec![conn_id.to_string()], ack);
        }
        Ok(())
    }

    pub fn handle_draft_clear(
        &self,
        conn_id: &str,
        room_id: String,
        project_id: String,
        session_key: String,
        version: u64,
        allow_draft_sync: bool,
    ) -> Result<(), (&'static str, String)> {
        if !allow_draft_sync {
            return Ok(());
        }
        // Security (COL-R6-M4): Enforce draft room prefix & exact component match.
        match parse_room_id(&room_id) {
            Ok(ParsedRoom::Draft {
                project_id: room_proj,
                session_key: room_sess,
            }) => {
                if project_id != room_proj || session_key != room_sess {
                    return Err((
                        "room_mismatch",
                        "draft_clear project_id/session_key does not match room_id".into(),
                    ));
                }
            }
            _ => {
                return Err((
                    "invalid_room",
                    "draft_clear requires a draft:<project_id>:<session_key> room".into(),
                ));
            }
        }

        let project_room_id = format!("project:{project_id}");
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let (scope, actor) = match inner.connections.get(conn_id) {
            Some(c) if c.rooms.contains(&room_id) || c.rooms.contains(&project_room_id) => {
                (c.scope.clone(), c.actor.clone())
            }
            Some(_) => return Ok(()),
            None => return Err(("not_connected", "connection not registered".into())),
        };
        if let Err(msg) = self.authorizer.can_write_draft(&scope, &actor, &room_id) {
            return Err(("forbidden", msg.to_string()));
        }

        let key = (scope.partition_key(), room_id.clone());
        let Some(room) = inner.rooms.get_mut(&key) else {
            return Ok(());
        };
        let active_draft = room.drafts.get(&actor.user_id);
        let current_ver = active_draft
            .map(|d| d.version)
            .or_else(|| room.draft_versions.get(&actor.user_id).copied())
            .unwrap_or(0);
        if active_draft.is_some() && version == 0 {
            return Ok(());
        }
        let next_version = current_ver.saturating_add(1);
        if next_version > MAX_SAFE_JS_INTEGER {
            return Err((
                "version_overflow",
                "draft version exceeded maximum safe integer limit".into(),
            ));
        }
        room.drafts.remove(&actor.user_id);
        room.draft_op_history.remove(&actor.user_id);
        room.draft_versions
            .insert(actor.user_id.clone(), next_version);
        let now_utc = Utc::now();
        for (peer_conn_id, peer_entry) in room.peers.iter_mut() {
            if peer_conn_id == conn_id {
                peer_entry.activity = "viewing".into();
                peer_entry.cursor_start = Some(0);
                peer_entry.cursor_end = Some(0);
                peer_entry.last_seen_at = now_utc;
            } else if peer_entry.actor.user_id == actor.user_id {
                if peer_entry.cursor_start.is_some() {
                    peer_entry.cursor_start = Some(0);
                    peer_entry.cursor_end = Some(0);
                }
            }
        }
        room.last_activity = Instant::now();

        let scope_key = scope.partition_key();
        let recipients =
            draft_or_room_recipients_locked(&inner, &scope_key, &room_id, Some(conn_id));
        if !recipients.is_empty() {
            let frame = CollabServerFrame::DraftCleared {
                room_id,
                project_id,
                session_key,
                version: next_version,
                cleared_by: actor,
            };
            broadcast_or_evict_locked(&mut inner, recipients, frame);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_note_live_update(
        &self,
        conn_id: &str,
        room_id: String,
        project_id: String,
        rel_path: String,
        base_version: Option<u64>,
        content: Option<String>,
        cursor_line: Option<u32>,
        cursor_col: Option<u32>,
        revision: u64,
        dirty: bool,
        allow_note_live_sync: bool,
    ) -> Result<(), (&'static str, String)> {
        if !allow_note_live_sync {
            return Err((
                "disabled",
                "live note sync is disabled on this daemon".into(),
            ));
        }
        // Security (COL-R6-M4): Enforce note room prefix & exact component match.
        let norm_rel = normalize_note_rel_path(&rel_path);
        match parse_room_id(&room_id) {
            Ok(ParsedRoom::Note {
                project_id: room_proj,
                rel_path: room_rel,
            }) => {
                if project_id != room_proj || norm_rel != room_rel {
                    return Err((
                        "room_mismatch",
                        "note_live_update project_id/rel_path does not match room_id".into(),
                    ));
                }
            }
            _ => {
                return Err((
                    "invalid_room",
                    "note_live_update requires a note:<project_id>:<rel_path> room".into(),
                ));
            }
        }

        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let (scope, actor) = match inner.connections.get(conn_id) {
            Some(c) if c.rooms.contains(&room_id) => (c.scope.clone(), c.actor.clone()),
            Some(_) => return Err(("not_joined", "join the note room before updating".into())),
            None => return Err(("not_connected", "connection not registered".into())),
        };
        if let Err(msg) = self.authorizer.can_write_note(&scope, &actor, &room_id) {
            return Err(("forbidden", msg.to_string()));
        }

        let key = (scope.partition_key(), room_id.clone());
        let Some(room) = inner.rooms.get_mut(&key) else {
            return Ok(());
        };
        // Security (COL-R6-M4): Server-monotonic revision capped at JS MAX_SAFE_INTEGER.
        let current_rev = room
            .note
            .as_ref()
            .map(|n| n.revision)
            .unwrap_or(room.note_revision);
        if current_rev > 0 && revision < current_rev {
            return Ok(());
        }
        let next_rev = current_rev.saturating_add(1);
        if next_rev > MAX_SAFE_JS_INTEGER {
            return Err((
                "revision_overflow",
                "note revision exceeded maximum safe integer limit".into(),
            ));
        }
        room.note_revision = next_rev;

        let note = CollabNoteLiveState {
            room_id: room_id.clone(),
            project_id,
            rel_path: norm_rel,
            base_version,
            content,
            cursor_line,
            cursor_col,
            revision: next_rev,
            dirty,
            updated_by: actor,
            updated_at: Utc::now(),
        };
        room.note = Some(note.clone());
        if let Some(p) = room.peers.get_mut(conn_id) {
            p.activity = if dirty { "editing".into() } else { "viewing".into() };
            p.cursor_line = cursor_line;
            p.cursor_col = cursor_col;
            p.last_seen_at = Utc::now();
        }
        room.last_activity = Instant::now();

        let recipients: Vec<String> = room
            .peers
            .keys()
            .filter(|id| id.as_str() != conn_id)
            .cloned()
            .collect();
        if !recipients.is_empty() {
            let frame = CollabServerFrame::NoteLiveBroadcast { note };
            broadcast_or_evict_locked(&mut inner, recipients, frame);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_note_persisted(
        &self,
        conn_id: &str,
        room_id: String,
        project_id: String,
        rel_path: String,
        persisted_version: u64,
        content_hash: Option<String>,
        allow_note_live_sync: bool,
    ) -> Result<(), (&'static str, String)> {
        if !allow_note_live_sync {
            return Ok(());
        }
        let norm_rel = normalize_note_rel_path(&rel_path);
        match parse_room_id(&room_id) {
            Ok(ParsedRoom::Note {
                project_id: room_proj,
                rel_path: room_rel,
            }) => {
                if project_id != room_proj || norm_rel != room_rel {
                    return Err((
                        "room_mismatch",
                        "note_persisted project_id/rel_path does not match room_id".into(),
                    ));
                }
            }
            _ => {
                return Err((
                    "invalid_room",
                    "note_persisted requires a note:<project_id>:<rel_path> room".into(),
                ));
            }
        }
        if persisted_version > MAX_SAFE_JS_INTEGER {
            return Err((
                "invalid_version",
                "persisted_version exceeded maximum safe integer limit".into(),
            ));
        }

        let project_room_id = format!("project:{project_id}");
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let (scope, actor) = match inner.connections.get(conn_id) {
            Some(c) if c.rooms.contains(&room_id) || c.rooms.contains(&project_room_id) => {
                (c.scope.clone(), c.actor.clone())
            }
            Some(_) => return Ok(()),
            None => return Err(("not_connected", "connection not registered".into())),
        };
        if let Err(msg) = self.authorizer.can_write_note(&scope, &actor, &room_id) {
            return Err(("forbidden", msg.to_string()));
        }

        let key = (scope.partition_key(), room_id.clone());
        let Some(room) = inner.rooms.get_mut(&key) else {
            return Ok(());
        };
        if let Some(note) = room.note.as_mut() {
            note.base_version = Some(persisted_version);
            note.dirty = false;
        }
        room.last_activity = Instant::now();

        let recipients: Vec<String> = room
            .peers
            .keys()
            .filter(|id| id.as_str() != conn_id)
            .cloned()
            .collect();
        if !recipients.is_empty() {
            let frame = CollabServerFrame::NotePersistedBroadcast {
                room_id,
                project_id,
                rel_path: norm_rel,
                persisted_version,
                content_hash,
                saved_by: actor,
            };
            broadcast_or_evict_locked(&mut inner, recipients, frame);
        }
        Ok(())
    }

    pub fn scope_peers(&self, scope: &CollabScope) -> Vec<CollabActor> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        scope_peers_locked(&inner, &scope.partition_key())
    }

    pub fn status_snapshot(&self, scope: &CollabScope) -> (usize, usize, Vec<CollabActor>) {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let scope_key = scope.partition_key();
        let peers = scope_peers_locked(&inner, &scope_key);
        let active_rooms = inner
            .rooms
            .iter()
            .filter(|((sk, _), r)| sk == &scope_key && !r.peers.is_empty())
            .count();
        (peers.len(), active_rooms, peers)
    }
}

fn prune_stale_rooms(inner: &mut HubInner) {
    let now = Instant::now();
    inner.rooms.retain(|_, room| {
        if !room.peers.is_empty() {
            return true;
        }
        // Keep recently typed drafts warm for 15 min so closing Laptop A and opening Desktop B
        // still hydrates the half-typed prompt; drop empty rooms immediately.
        !room.drafts.is_empty() && now.duration_since(room.last_activity) < STALE_ROOM_DRAFT_TTL
    });

    // Security (COL-R6-H3): Enforce per-user empty warm-draft room quota so a single user can
    // never monopolize global room capacity via sticky warm drafts.
    let mut user_warm_rooms: HashMap<String, Vec<((String, String), Instant)>> = HashMap::new();
    for (key, room) in &inner.rooms {
        if room.peers.is_empty() && !room.drafts.is_empty() {
            for uid in room.drafts.keys() {
                user_warm_rooms
                    .entry(uid.clone())
                    .or_default()
                    .push((key.clone(), room.last_activity));
            }
        }
    }

    let mut evictions: Vec<((String, String), String)> = Vec::new();
    for (uid, mut entries) in user_warm_rooms {
        if entries.len() > MAX_WARM_DRAFT_ROOMS_PER_USER {
            entries.sort_by_key(|(_, ts)| *ts);
            let excess = entries.len() - MAX_WARM_DRAFT_ROOMS_PER_USER;
            for (room_key, _) in entries.into_iter().take(excess) {
                evictions.push((room_key, uid.clone()));
            }
        }
    }
    for (room_key, uid) in evictions {
        if let Some(room) = inner.rooms.get_mut(&room_key) {
            room.drafts.remove(&uid);
            room.draft_op_history.remove(&uid);
        }
    }
    inner
        .rooms
        .retain(|_, room| !room.peers.is_empty() || !room.drafts.is_empty());
}

// ============================================================================
// Daemon Config, Role & Scope Resolution
// ============================================================================

pub fn get_collab_config(state: &AppState) -> CollabConfig {
    if let Some(cached) = state.collab.cached_config() {
        return cached;
    }
    let mut cfg = state
        .store
        .get_system_setting::<CollabConfig>(COLLAB_CONFIG_KEY)
        .ok()
        .flatten()
        .unwrap_or_default();
    if cfg.org_id.as_deref().map(str::trim).unwrap_or("").is_empty() {
        let storage_cfg = crate::storage_sync::get_storage_config(state);
        cfg.org_id = storage_cfg
            .org_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
    }
    state.collab.set_cached_config(cfg.clone());
    cfg
}

pub fn resolve_daemon_collab_scope(state: &AppState, cfg: &CollabConfig) -> CollabScope {
    if let Some(org_id) = cfg
        .org_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return CollabScope::Org {
            org_id: org_id.to_string(),
            workspace_id: cfg
                .workspace_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from),
        };
    }
    let profile = crate::account_sync::get_or_init_profile(state);
    CollabScope::Personal {
        profile_id: profile.profile_id,
    }
}

fn current_pairing_token_hash(state: &AppState) -> Option<String> {
    crate::auth::current_pairing_token_hash(state)
}

/// Resolve the server-authoritative `CollabRole` for an authenticated caller.
/// - Personal/single-owner mode or matching daemon owner / verified pairing-token operator -> `Owner`.
/// - Org mode checks optional `collab_member_roles` (keyed by `sub` or lowercase `email`) so
///   explicit `Owner` / `Admin` / `Editor` / `Viewer` grants are enforced server-side.
/// - Non-owner OIDC identities in Org mode without an explicit write role default fail-closed to `Viewer`.
pub fn resolve_actor_role(
    state: &AppState,
    scope: &CollabScope,
    oidc: Option<&VerifiedOidcIdentity>,
    verified_op: Option<&VerifiedOperatorAuth>,
) -> CollabRole {
    let profile = crate::account_sync::get_or_init_profile(state);

    // 1. Check explicit member role overrides configured on the daemon (by `sub` or lowercase `email`).
    if let Some(id) = oidc {
        if let Ok(Some(role_map)) = state
            .store
            .get_system_setting::<HashMap<String, CollabRole>>(COLLAB_MEMBER_ROLES_KEY)
        {
            if let Some(&role) = role_map.get(&id.sub) {
                return role;
            }
            if let Some(em) = id.email.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let em_lc = em.to_ascii_lowercase();
                if let Some(&role) = role_map.get(&em_lc).or_else(|| {
                    role_map
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case(em))
                        .map(|(_, v)| v)
                }) {
                    return role;
                }
            }
        }
    }

    let is_profile_owner = |id: &VerifiedOidcIdentity| -> bool {
        let linked_match = profile.linked_accounts.iter().any(|acct| {
            (!acct.subject.trim().is_empty() && acct.subject == id.sub)
                || acct.email.as_deref().is_some_and(|ae| {
                    id.email
                        .as_deref()
                        .is_some_and(|ie| ae.eq_ignore_ascii_case(ie))
                })
        });
        if linked_match {
            return true;
        }
        if profile.primary_email.as_deref().is_some_and(|pe| {
            id.email
                .as_deref()
                .is_some_and(|ie| pe.eq_ignore_ascii_case(ie))
        }) {
            return true;
        }
        // If no linked accounts exist on the profile yet, treat the first explicitly configured
        // OIDC owner sub/email in daemon config as owner.
        if profile.linked_accounts.is_empty() {
            let first_sub = state
                .config
                .oidc_allowed_subs
                .first()
                .is_some_and(|s| s == &id.sub);
            let first_email = state.config.oidc_allowed_emails.first().is_some_and(|e| {
                id.email
                    .as_deref()
                    .is_some_and(|ie| e.eq_ignore_ascii_case(ie))
            });
            if first_sub || first_email {
                return true;
            }
        }
        false
    };

    match scope {
        CollabScope::Personal { .. } => {
            if let Some(id) = oidc {
                if is_profile_owner(id) {
                    CollabRole::Owner
                } else {
                    // Non-owner identity allowed on a personal daemon gets Editor only if no owner
                    // is bound at all; otherwise fail-safe Viewer.
                    if profile.linked_accounts.is_empty()
                        && profile.primary_email.is_none()
                        && state.config.oidc_allowed_subs.len() <= 1
                        && state.config.oidc_allowed_emails.len() <= 1
                    {
                        CollabRole::Owner
                    } else {
                        CollabRole::Viewer
                    }
                }
            } else if state.config.auth_mode == InfraAuthMode::Disabled || verified_op.is_some() {
                CollabRole::Owner
            } else {
                CollabRole::Viewer
            }
        }
        CollabScope::Org { .. } => {
            if let Some(id) = oidc {
                if is_profile_owner(id) {
                    CollabRole::Owner
                } else {
                    CollabRole::Viewer
                }
            } else if state.config.auth_mode == InfraAuthMode::Disabled
                || verified_op.is_some_and(|op| op.method == "pairing_token")
                || verified_op.is_some_and(|op| op.method == "ws_ticket")
            {
                CollabRole::Owner
            } else {
                CollabRole::Viewer
            }
        }
    }
}

fn resolve_actor_from_profile(
    profile: &metrodeck_protocol::SetupSyncProfile,
    oidc: Option<&VerifiedOidcIdentity>,
    role: CollabRole,
) -> CollabActor {
    if let Some(id) = oidc {
        // Normalize same-account OIDC callers to the exact same canonical `user_id` as a local
        // loopback connection on the owner's machine so live prompt mirroring works seamlessly
        // across standalone PCs authenticating over Tailscale/LAN/HTTPS with their Google JWT.
        let matched_account = profile.linked_accounts.iter().find(|a| {
            (!a.subject.trim().is_empty() && a.subject == id.sub)
                || match (a.email.as_deref(), id.email.as_deref()) {
                    (Some(ae), Some(ie)) => ae.trim().eq_ignore_ascii_case(ie.trim()),
                    _ => false,
                }
        });
        let user_id = matched_account
            .map(|a| {
                if a.subject.trim().is_empty() {
                    profile.profile_id.clone()
                } else {
                    format!("{}:{}", a.provider.as_str(), a.subject)
                }
            })
            .or_else(|| {
                if profile.linked_accounts.is_empty() {
                    if let (Some(pe), Some(ie)) =
                        (profile.primary_email.as_deref(), id.email.as_deref())
                    {
                        if pe.trim().eq_ignore_ascii_case(ie.trim()) {
                            return Some(profile.profile_id.clone());
                        }
                    }
                }
                None
            })
            .unwrap_or_else(|| format!("oidc:{}", id.sub));
        // Bind display_name & email strictly from verified OIDC claims (or matching linked account),
        // never falling back to an unrelated daemon owner's profile display_name.
        let display = matched_account
            .map(|a| a.display_name.clone())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                id.email
                    .as_deref()
                    .and_then(|e| e.split('@').next())
                    .filter(|s| !s.trim().is_empty())
                    .map(String::from)
            })
            .unwrap_or_else(|| sanitize_short(&id.sub, "Collaborator"));
        return CollabActor {
            user_id,
            client_id: format!("peer-{}", &crate::short_id::random_hex(8)),
            display_name: sanitize_short(&display, "Collaborator"),
            email: id.email.clone(),
            device_name: "Device".into(),
            platform: "desktop".into(),
            role,
        };
    }

    // Standalone / personal mode: derive stable owner user_id from primary linked account or profile_id
    // so all devices connected to this user's daemon automatically share live prompt drafts.
    let primary = profile
        .linked_accounts
        .iter()
        .find(|a| a.is_primary)
        .or_else(|| profile.linked_accounts.first());
    let user_id = primary
        .map(|a| {
            if a.subject.trim().is_empty() {
                profile.profile_id.clone()
            } else {
                format!("{}:{}", a.provider.as_str(), a.subject)
            }
        })
        .unwrap_or_else(|| profile.profile_id.clone());
    let email = primary
        .and_then(|a| a.email.clone())
        .or(profile.primary_email.clone());
    let display_name = primary
        .map(|a| a.display_name.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| profile.display_name.clone());

    CollabActor {
        user_id,
        client_id: format!("peer-{}", &crate::short_id::random_hex(8)),
        display_name,
        email,
        device_name: "Device".into(),
        platform: "desktop".into(),
        role,
    }
}

fn resolve_initial_actor(
    state: &AppState,
    scope: &CollabScope,
    oidc: Option<&VerifiedOidcIdentity>,
    verified_op: Option<&VerifiedOperatorAuth>,
) -> CollabActor {
    let profile = crate::account_sync::get_or_init_profile(state);
    let role = resolve_actor_role(state, scope, oidc, verified_op);
    resolve_actor_from_profile(&profile, oidc, role)
}

// ============================================================================
// HTTP & WebSocket Handlers
// ============================================================================

/// `GET /api/v1/collab/status` — Live status of the optional WebSocket collaboration hub.
pub async fn api_collab_status(State(state): State<AppState>) -> Json<CollabStatusResponse> {
    let config = get_collab_config(&state);
    let scope = resolve_daemon_collab_scope(&state, &config);
    let (active_connections, active_rooms, peers) = state.collab.status_snapshot(&scope);
    Json(CollabStatusResponse {
        ok: true,
        config,
        scope,
        active_connections,
        active_rooms,
        peers,
    })
}

/// `POST /api/v1/collab/ws-ticket` — Mint a short-lived (30s), single-use WebSocket ticket
/// so browser/WebView clients do not need to put long-lived bearer/OIDC tokens in `?token=`.
pub async fn api_collab_ws_ticket(
    State(state): State<AppState>,
    oidc: Option<Extension<VerifiedOidcIdentity>>,
    verified_op: Option<Extension<VerifiedOperatorAuth>>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if state.config.auth_mode != InfraAuthMode::Disabled && verified_op.is_none() {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "ok": false,
                "error": "verified authentication is required to mint a collab WS ticket"
            })),
        ));
    }
    let cfg = get_collab_config(&state);
    if !cfg.enabled {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "ok": false,
                "error": "Realtime WebSocket collaboration is disabled on this daemon."
            })),
        ));
    }
    let pairing_hash = if verified_op
        .as_ref()
        .is_some_and(|op| op.0.method == "pairing_token")
    {
        current_pairing_token_hash(&state)
    } else {
        None
    };
    let ticket = state
        .collab
        .mint_ws_ticket(oidc.map(|e| e.0), pairing_hash);
    Ok(Json(json!({
        "ok": true,
        "ticket": ticket,
        "expires_in_secs": WS_TICKET_TTL_SECS,
    })))
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct PeerCollabWsTicketRequest {
    pub target_url: String,
    #[serde(default)]
    pub infra_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AuthorizedPeerTarget {
    infra_id: Option<String>,
    name: String,
    auth_mode: InfraAuthMode,
}

fn url_origin_key(raw: &str) -> Option<String> {
    let mut parsed = reqwest::Url::parse(raw.trim()).ok()?;
    match parsed.scheme() {
        "http" | "https" => {}
        "ws" => {
            let _ = parsed.set_scheme("http");
        }
        "wss" => {
            let _ = parsed.set_scheme("https");
        }
        _ => return None,
    }
    let origin = parsed.origin().ascii_serialization();
    if origin == "null" {
        None
    } else {
        Some(origin.to_ascii_lowercase())
    }
}

fn derive_companion_daemon_origin_url(raw: &str) -> Option<String> {
    let mut parsed = reqwest::Url::parse(raw.trim()).ok()?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return None;
    }
    if parsed.port() == Some(8430) {
        let _ = parsed.set_port(Some(8420));
        return Some(parsed.as_str().trim_end_matches('/').to_string());
    }
    None
}

/// Security (RUN-R7-C1): Only trust a synced `profile.devices[*].collab_endpoints` URL if it
/// passes SSRF validation, has a clean origin (no path/query/fragment), and is either a private
/// LAN/mesh/loopback address or explicitly owned by this daemon's local public/relay config.
/// Arbitrary public HTTPS URLs injected via `profile.devices` must NEVER receive OIDC ID tokens.
fn is_trusted_device_collab_endpoint(state: &AppState, raw: &str) -> bool {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() || crate::extensions::validate_outbound_http_url(trimmed, &[]).is_err() {
        return false;
    }
    let Ok(parsed) = reqwest::Url::parse(trimmed) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || (parsed.path() != "" && parsed.path() != "/")
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let bare = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if bare == "localhost"
        || bare.ends_with(".localhost")
        || bare.ends_with(".local")
        || crate::net_routes::looks_like_mesh_host(&bare)
    {
        return true;
    }
    if let Ok(ip) = bare.parse::<std::net::IpAddr>() {
        return crate::net_security::is_private_or_loopback_ip(ip)
            && !crate::net_security::is_metadata_or_special_ip(ip);
    }
    // Public hostname: only trust if it matches an origin explicitly configured on this daemon.
    let Some(cand_origin) = url_origin_key(trimmed) else {
        return false;
    };
    let local_cfg = crate::infra_registry::get_local_infra_config(state);
    if local_cfg
        .public_url
        .as_deref()
        .and_then(url_origin_key)
        .as_deref()
        == Some(cand_origin.as_str())
    {
        return true;
    }
    let collab_cfg = get_collab_config(state);
    collab_cfg
        .relay_url
        .as_deref()
        .and_then(url_origin_key)
        .as_deref()
        == Some(cand_origin.as_str())
}

fn find_authorized_collab_peer_target(
    state: &AppState,
    target_url: &str,
    requested_infra_id: Option<&str>,
) -> Option<AuthorizedPeerTarget> {
    let target_origin = url_origin_key(target_url)?;
    let req_id = requested_infra_id
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let infras = state.store.list_managed_infras().unwrap_or_default();
    let mut fallback_match: Option<AuthorizedPeerTarget> = None;

    for infra in &infras {
        let mut urls: Vec<String> = Vec::new();
        if let Some(ep) = infra.metadata.get("daemon_endpoint") {
            if !ep.trim().is_empty() {
                urls.push(ep.trim().to_string());
            }
        }
        if let Some(list) = infra.metadata.get("daemon_endpoints") {
            for part in list.split([',', ';', '\n']) {
                if !part.trim().is_empty() {
                    urls.push(part.trim().to_string());
                }
            }
        }
        let is_auto_peer = infra.mode == metrodeck_protocol::ManagedInfraMode::LocalHosted
            || infra.metadata.get("auto_hosted_peer").map(String::as_str) == Some("true");
        let derive_daemon = !is_auto_peer && infra.id != "local-pc";
        let mut base_urls: Vec<String> = Vec::new();
        for ep in &infra.endpoints {
            if !ep.url.trim().is_empty() {
                base_urls.push(ep.url.trim().to_string());
            }
        }
        if !infra.endpoint.trim().is_empty() {
            base_urls.push(infra.endpoint.trim().to_string());
        }
        for u in base_urls {
            if derive_daemon {
                if let Some(comp) = derive_companion_daemon_origin_url(&u) {
                    urls.push(comp);
                }
            }
            urls.push(u);
        }

        let matched = urls
            .iter()
            .filter_map(|u| url_origin_key(u))
            .any(|orig| orig == target_origin);
        if matched {
            let candidate = AuthorizedPeerTarget {
                infra_id: Some(infra.id.clone()),
                name: infra.name.clone(),
                auth_mode: infra.auth_mode,
            };
            if req_id.is_some_and(|rid| rid == infra.id) {
                return Some(candidate);
            }
            if fallback_match.is_none() {
                fallback_match = Some(candidate);
            }
        }
    }

    if fallback_match.is_some() {
        return fallback_match;
    }

    let profile = crate::account_sync::get_or_init_profile(state);
    for dev in &profile.devices {
        if dev
            .collab_endpoints
            .iter()
            .filter(|u| is_trusted_device_collab_endpoint(state, u))
            .filter_map(|u| url_origin_key(u))
            .any(|orig| orig == target_origin)
        {
            return Some(AuthorizedPeerTarget {
                infra_id: None,
                name: dev.device_name.clone(),
                auth_mode: InfraAuthMode::Oidc,
            });
        }
    }

    let cfg = get_collab_config(state);
    if let Some(relay) = cfg.relay_url.as_deref() {
        if url_origin_key(relay).as_deref() == Some(target_origin.as_str()) {
            return Some(AuthorizedPeerTarget {
                infra_id: None,
                name: "Account Relay".into(),
                auth_mode: InfraAuthMode::Oidc,
            });
        }
    }

    None
}

async fn resolve_peer_ws_ticket_bearer(
    state: &AppState,
    target: &AuthorizedPeerTarget,
    oidc_transport_verified: bool,
    force_refresh: bool,
) -> Option<String> {
    let pairing_token = target
        .infra_id
        .as_deref()
        .and_then(|id| crate::infra_registry::load_infra_token(state, id));

    if target.auth_mode == InfraAuthMode::PairingToken {
        if pairing_token.is_some() {
            return pairing_token;
        }
    }

    if oidc_transport_verified {
        if force_refresh {
            let _ = crate::account_sync::load_fresh_google_drive_token(state, true).await;
        }
        if let Some(tok) = crate::account_sync::load_oidc_id_token(state) {
            return Some(tok);
        }
        if !force_refresh {
            let _ = crate::account_sync::load_fresh_google_drive_token(state, true).await;
            if let Some(tok) = crate::account_sync::load_oidc_id_token(state) {
                return Some(tok);
            }
        }
    }

    pairing_token
}

/// Core daemon (`:8420`) base URLs for an infra, secure transports first (HTTPS, Tailscale
/// MagicDNS, Tailscale IPs), then everything else. Standalone infra-agent `:8430` endpoints are
/// mapped to the daemon port on the same host, and direct `:8420` / `https://` endpoints on
/// unified standalone daemons & migrated peers are preserved too.
fn secure_daemon_url_candidates(infra: &metrodeck_protocol::ManagedInfraSpec) -> Vec<String> {
    let mut raw: Vec<String> = Vec::new();
    if let Some(list) = infra.metadata.get("daemon_endpoints") {
        raw.extend(list.split([',', ';', '\n']).map(str::trim).filter(|s| !s.is_empty()).map(String::from));
    }
    if let Some(one) = infra.metadata.get("daemon_endpoint") {
        raw.push(one.trim().to_string());
    }
    for url in infra.endpoints.iter().map(|e| e.url.clone()).chain([infra.endpoint.clone()]) {
        if let Ok(mut u) = reqwest::Url::parse(url.trim()) {
            if !matches!(u.scheme(), "http" | "https") {
                continue;
            }
            if u.port() == Some(8430) {
                let _ = u.set_port(Some(8420));
            }
            raw.push(u.as_str().to_string());
        }
    }
    let mut out: Vec<String> = Vec::new();
    for u in raw {
        let clean = u.trim().trim_end_matches('/').to_string();
        if !clean.is_empty() && !out.iter().any(|o| o.eq_ignore_ascii_case(&clean)) {
            out.push(clean);
        }
    }
    // One ranking for all of Core: HTTPS, connected mesh, ..., plaintext LAN last.
    crate::net_routes::rank_sync(&out).into_iter().map(|a| a.url).collect()
}

fn secure_peer_url_candidates_for_target(
    state: &AppState,
    target: &AuthorizedPeerTarget,
    clean_base: &str,
) -> Vec<String> {
    let mut raw: Vec<String> = Vec::new();
    if let Some(infra) = target
        .infra_id
        .as_deref()
        .and_then(|id| state.store.get_managed_infra(id).ok())
    {
        raw.extend(secure_daemon_url_candidates(&infra));
    }
    if let Some(target_origin) = url_origin_key(clean_base) {
        let profile = crate::account_sync::get_or_init_profile(state);
        for dev in &profile.devices {
            if dev
                .collab_endpoints
                .iter()
                .filter(|u| is_trusted_device_collab_endpoint(state, u))
                .filter_map(|u| url_origin_key(u))
                .any(|orig| orig == target_origin)
            {
                for ep in &dev.collab_endpoints {
                    if !is_trusted_device_collab_endpoint(state, ep) {
                        continue;
                    }
                    let clean = ep.trim().trim_end_matches('/').to_string();
                    if !clean.is_empty() && !raw.iter().any(|o| o.eq_ignore_ascii_case(&clean)) {
                        raw.push(clean);
                    }
                }
            }
        }
    }
    crate::net_routes::rank_sync(&raw)
        .into_iter()
        .map(|a| a.url)
        .collect()
}

fn format_missing_peer_token_error(
    oidc_transport_verified: bool,
    has_google: bool,
    has_oidc_jwt: bool,
    host: &str,
    target_name: &str,
) -> String {
    if !oidc_transport_verified && (has_google || has_oidc_jwt) {
        format!(
            "Google sign-in cannot be sent over plaintext LAN ({host}) — enable Tailscale or use HTTPS / a pairing token for '{target_name}'"
        )
    } else if has_google && !has_oidc_jwt {
        format!(
            "Google account is linked, but has no OIDC ID token on this daemon — re-link Google in Account settings to join '{target_name}'"
        )
    } else {
        format!(
            "Sign in with Google on this daemon (or add a pairing token for '{target_name}') to join live collab"
        )
    }
}

/// `POST /api/v1/collab/peer-ws-ticket` — Broker a short-lived (30s) single-use collab WebSocket
/// ticket from a registered same-account peer / Homelab hub using this local daemon's vaulted
/// OIDC ID token or pairing token, so standalone Desktop Core clients can attach to a remote
/// collab hub without ever exposing long-lived credentials to the WebView.
pub async fn api_collab_peer_ws_ticket(
    State(state): State<AppState>,
    oidc: Option<Extension<VerifiedOidcIdentity>>,
    verified_op: Option<Extension<VerifiedOperatorAuth>>,
    Json(req): Json<PeerCollabWsTicketRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if state.config.auth_mode != InfraAuthMode::Disabled {
        if verified_op.is_none() {
            return Err((
                StatusCode::UNAUTHORIZED,
                Json(json!({
                    "ok": false,
                    "error": "verified authentication is required to broker a peer collab WS ticket"
                })),
            ));
        }
        // Security (RUN-R7-C1): Only Owner/Admin may broker a peer WS ticket using this
        // daemon's vaulted Owner OIDC ID token or pairing token (reject Viewers with 403).
        let collab_cfg = get_collab_config(&state);
        let scope = resolve_daemon_collab_scope(&state, &collab_cfg);
        let role = resolve_actor_role(
            &state,
            &scope,
            oidc.as_ref().map(|e| &e.0),
            verified_op.as_ref().map(|e| &e.0),
        );
        if !matches!(role, CollabRole::Owner | CollabRole::Admin) {
            return Err((
                StatusCode::FORBIDDEN,
                Json(json!({
                    "ok": false,
                    "error": "owner or admin role is required to broker a peer collab WS ticket"
                })),
            ));
        }
    }

    let raw_target = req.target_url.trim();
    let parsed = reqwest::Url::parse(raw_target).map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "invalid target_url" })),
        )
    })?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || (parsed.path() != "" && parsed.path() != "/")
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": "target_url must be a clean http:// or https:// origin URL without path, query, or fragment"
            })),
        ));
    }
    let clean_base = parsed.origin().ascii_serialization();
    if clean_base == "null" {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "invalid target_url origin" })),
        ));
    }
    let ticket_url = format!("{clean_base}/api/v1/collab/ws-ticket");
    if let Err(msg) = crate::extensions::validate_outbound_http_url(&ticket_url, &[]) {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": format!("blocked peer URL: {msg}") })),
        ));
    }

    let Some(target) =
        find_authorized_collab_peer_target(&state, &clean_base, req.infra_id.as_deref())
    else {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "error": "target_url is not a registered peer or same-account collab device"
            })),
        ));
    };

    let mut ticket_url = ticket_url;
    let mut oidc_transport =
        crate::peer_federation::resolve_secure_oidc_peer_transport(&ticket_url).await;
    // The hub may have been elected over plaintext LAN (e.g. while Tailscale was still
    // reconnecting after wake). A Google ID token can't go there, but the same machine is usually
    // reachable over Tailscale/HTTPS too: switch to that address and tell the client (`hub_url`).
    // Likewise a plaintext address the app's web view can't open (macOS ATS blocks `ws://` to
    // Tailscale/NetBird IPs and public hosts but allows `*.ts.net` names and LAN IPs): hand it
    // another address of the same machine that it can (`net_routes::webview_blocks_plaintext`).
    let mut hub_url: Option<String> = None;
    let base_blocked_in_webview = crate::net_routes::webview_blocks_plaintext(&clean_base);
    let has_saved_pairing_token = target
        .infra_id
        .as_deref()
        .and_then(|id| crate::infra_registry::load_infra_token(&state, id))
        .is_some();
    let needs_secure_oidc_upgrade = oidc_transport.is_none()
        && (target.auth_mode == InfraAuthMode::Oidc
            || !has_saved_pairing_token);
    if needs_secure_oidc_upgrade || base_blocked_in_webview {
        for candidate in secure_peer_url_candidates_for_target(&state, &target, &clean_base) {
            let Ok(cand_parsed) = reqwest::Url::parse(candidate.trim()) else {
                continue;
            };
            if !matches!(cand_parsed.scheme(), "http" | "https")
                || !cand_parsed.username().is_empty()
                || cand_parsed.password().is_some()
                || (cand_parsed.path() != "" && cand_parsed.path() != "/")
                || cand_parsed.query().is_some()
                || cand_parsed.fragment().is_some()
            {
                continue;
            }
            let cand_origin = cand_parsed.origin().ascii_serialization();
            if cand_origin == "null" {
                continue;
            }
            // Candidates come ranked, IP forms first; only a name-for-name swap is pointless.
            if cand_origin.eq_ignore_ascii_case(&clean_base)
                || (base_blocked_in_webview
                    && crate::net_routes::webview_blocks_plaintext(&cand_origin))
            {
                continue;
            }
            let alt_ticket = format!("{cand_origin}/api/v1/collab/ws-ticket");
            if crate::extensions::validate_outbound_http_url(&alt_ticket, &[]).is_err() {
                continue;
            }
            if let Some(tr) =
                crate::peer_federation::resolve_secure_oidc_peer_transport(&alt_ticket).await
            {
                oidc_transport = Some(tr);
                ticket_url = alt_ticket;
                hub_url = Some(cand_origin);
                break;
            }
        }
    }
    let oidc_transport_verified = oidc_transport.is_some();

    let client = build_peer_collab_ticket_client(oidc_transport.as_ref(), &target.name).map_err(
        |err| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": err })),
            )
        },
    )?;

    let mut token =
        resolve_peer_ws_ticket_bearer(&state, &target, oidc_transport_verified, false).await;

    for attempt in 0..2 {
        let mut req_builder = client.post(&ticket_url).json(&json!({}));
        if let Some(ref tok) = token {
            req_builder = req_builder.bearer_auth(tok);
        }
        let resp = match req_builder.send().await {
            Ok(r) => r,
            Err(e) => {
                return Err((
                    StatusCode::BAD_GATEWAY,
                    Json(json!({
                        "ok": false,
                        "error": format!("failed to reach collab hub '{}': {e}", target.name)
                    })),
                ));
            }
        };

        let status = resp.status();
        if status == reqwest::StatusCode::UNAUTHORIZED && attempt == 0 && oidc_transport_verified {
            let refreshed =
                resolve_peer_ws_ticket_bearer(&state, &target, true, true).await;
            if refreshed.is_some() && refreshed != token {
                token = refreshed;
                continue;
            }
        }

        if status == reqwest::StatusCode::NOT_FOUND
            || status == reqwest::StatusCode::METHOD_NOT_ALLOWED
        {
            return Err((
                StatusCode::NOT_FOUND,
                Json(json!({
                    "ok": false,
                    "unsupported": true,
                    "error": "peer daemon does not support /api/v1/collab/ws-ticket"
                })),
            ));
        }

        let body: Value = crate::peer_federation::read_bounded_json(
            resp,
            crate::peer_federation::MAX_PEER_TICKET_JSON_BYTES,
        )
        .await
        .unwrap_or_else(|_| json!({}));
        if status.is_success() {
            if let Some(ticket) = body
                .get("ticket")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let expires_in_secs = body
                    .get("expires_in_secs")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(WS_TICKET_TTL_SECS);
                return Ok(Json(json!({
                    "ok": true,
                    "ticket": ticket,
                    "expires_in_secs": expires_in_secs,
                    "hub_url": hub_url,
                })));
            }
            return Err((
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "ok": false,
                    "error": format!("collab hub '{}' returned an empty ws-ticket", target.name)
                })),
            ));
        }

        let peer_err = body
            .get("error")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);

        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            let msg = if token.is_none() {
                let has_google = crate::account_sync::has_linked_google_account(&state);
                let has_oidc_jwt = crate::account_sync::load_oidc_id_token(&state).is_some();
                format_missing_peer_token_error(
                    oidc_transport_verified,
                    has_google,
                    has_oidc_jwt,
                    parsed.host_str().unwrap_or("LAN"),
                    &target.name,
                )
            } else {
                peer_err.unwrap_or_else(|| {
                    format!("collab hub '{}' rejected authentication", target.name)
                })
            };
            return Err((
                StatusCode::UNAUTHORIZED,
                Json(json!({ "ok": false, "error": msg })),
            ));
        }

        return Err((
            StatusCode::BAD_GATEWAY,
            Json(json!({
                "ok": false,
                "error": peer_err.unwrap_or_else(|| format!("collab hub '{}' returned HTTP {}", target.name, status.as_u16()))
            })),
        ));
    }

    Err((
        StatusCode::UNAUTHORIZED,
        Json(json!({
            "ok": false,
            "error": format!("collab hub '{}' rejected authentication", target.name)
        })),
    ))
}

/// `PUT /api/v1/collab/config` — Configure the optional WebSocket collaboration overlay.
pub async fn api_update_collab_config(
    State(state): State<AppState>,
    oidc: Option<Extension<VerifiedOidcIdentity>>,
    verified_op: Option<Extension<VerifiedOperatorAuth>>,
    Json(req): Json<UpdateCollabConfigRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    // Security (COL-R6-H5): Gate config mutations behind verified operator/owner auth.
    if state.config.auth_mode != InfraAuthMode::Disabled && verified_op.is_none() {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "ok": false,
                "error": "verified operator authentication is required to update collab config"
            })),
        ));
    }

    let mut cfg = get_collab_config(&state);
    let current_scope = resolve_daemon_collab_scope(&state, &cfg);
    if let Some(Extension(ref id)) = oidc {
        let role = resolve_actor_role(
            &state,
            &current_scope,
            Some(id),
            verified_op.as_ref().map(|e| &e.0),
        );
        if !matches!(role, CollabRole::Owner | CollabRole::Admin) {
            return Err((
                StatusCode::FORBIDDEN,
                Json(json!({
                    "ok": false,
                    "error": "only daemon owners or admins can update collaboration configuration"
                })),
            ));
        }
    }

    if let Some(enabled) = req.enabled {
        cfg.enabled = enabled;
    }
    if let Some(v) = req.allow_draft_sync {
        cfg.allow_draft_sync = v;
    }
    if let Some(v) = req.allow_note_live_sync {
        cfg.allow_note_live_sync = v;
    }
    if let Some(v) = req.allow_presence {
        cfg.allow_presence = v;
    }
    if let Some(org) = req.org_id {
        let trimmed = org.trim().to_string();
        cfg.org_id = if trimmed.is_empty() {
            None
        } else {
            Some(sanitize_short(&trimmed, ""))
        };
    }
    if let Some(ws) = req.workspace_id {
        let trimmed = ws.trim().to_string();
        cfg.workspace_id = if trimmed.is_empty() {
            None
        } else {
            Some(sanitize_short(&trimmed, ""))
        };
    }
    if let Some(relay) = req.relay_url {
        let clean = validate_collab_relay_url(&relay).map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": e })),
            )
        })?;
        cfg.relay_url = if clean.is_empty() { None } else { Some(clean) };
    }
    state
        .store
        .set_system_setting(COLLAB_CONFIG_KEY, &cfg)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": e.to_string() })),
            )
        })?;

    // Immediately invalidate and refresh the CollabHub config cache.
    state.collab.invalidate_config_cache();
    let effective_cfg = get_collab_config(&state);
    if !effective_cfg.enabled {
        state.collab.kick_all_with_reason(
            "disabled",
            "realtime collaboration was disabled on this daemon",
        );
    }

    let scope = resolve_daemon_collab_scope(&state, &effective_cfg);
    Ok(Json(json!({
        "ok": true,
        "config": effective_cfg,
        "scope": scope,
    })))
}

/// `GET /api/v1/collab/ws` — Optional realtime WebSocket endpoint for presence, live drafts,
/// and live note editing overlay.
pub async fn api_collab_ws(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    oidc: Option<Extension<VerifiedOidcIdentity>>,
    verified_op: Option<Extension<VerifiedOperatorAuth>>,
) -> impl IntoResponse {
    if state.config.auth_mode != InfraAuthMode::Disabled && verified_op.is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "ok": false,
                "error": "verified authentication is required for /api/v1/collab/ws"
            })),
        )
            .into_response();
    }
    let cfg = get_collab_config(&state);
    if !cfg.enabled {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "ok": false,
                "error": "Realtime WebSocket collaboration is disabled on this daemon."
            })),
        )
            .into_response();
    }
    let scope = resolve_daemon_collab_scope(&state, &cfg);
    let auth_identity = oidc.map(|e| e.0);
    let pairing_hash = if auth_identity.is_none() && state.config.auth_mode != InfraAuthMode::Disabled
    {
        current_pairing_token_hash(&state)
    } else {
        None
    };
    let actor = resolve_initial_actor(
        &state,
        &scope,
        auth_identity.as_ref(),
        verified_op.as_ref().map(|e| &e.0),
    );
    if let Err((code, msg)) = state.collab.can_accept_connection(&actor.user_id) {
        let status = if code == "connection_limit" {
            StatusCode::TOO_MANY_REQUESTS
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        };
        return (
            status,
            Json(json!({ "ok": false, "code": code, "error": msg })),
        )
            .into_response();
    }
    ws.max_message_size(cfg.max_payload_bytes.clamp(4096, 512 * 1024))
        .on_upgrade(move |socket| {
            handle_collab_ws(socket, state, scope, actor, cfg, auth_identity, pairing_hash)
        })
        .into_response()
}

async fn handle_collab_ws(
    socket: WebSocket,
    state: AppState,
    initial_scope: CollabScope,
    initial_actor: CollabActor,
    initial_cfg: CollabConfig,
    auth_identity: Option<VerifiedOidcIdentity>,
    pairing_hash: Option<String>,
) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let (tx, mut rx) = mpsc::channel::<CollabServerFrame>(OUTBOUND_CHANNEL_CAPACITY);
    let (kick_tx, mut kick_rx) = oneshot::channel::<(&'static str, String)>();

    let auth_meta = ConnAuthMeta::from_auth(auth_identity.as_ref(), pairing_hash.clone());
    let verified_oidc = auth_identity.is_some();

    let (conn_id, peer_count, registered_actor) = match state.collab.register_connection_with_auth(
        initial_scope.clone(),
        initial_actor,
        tx.clone(),
        Some(kick_tx),
        auth_meta,
        verified_oidc,
    ) {
        Ok(res) => res,
        Err((code, message)) => {
            if let Ok(payload) = serde_json::to_string(&CollabServerFrame::Error {
                code: code.into(),
                message,
            }) {
                let _ = tokio::time::timeout(
                    WS_WRITE_TIMEOUT,
                    ws_tx.send(Message::Text(payload.into())),
                )
                .await;
            }
            let _ = tokio::time::timeout(Duration::from_secs(2), ws_tx.close()).await;
            return;
        }
    };

    let initial_peers = state.collab.scope_peers(&initial_scope);
    let _ = tx.try_send(CollabServerFrame::Welcome {
        server_instance_id: state.collab.instance_id().to_string(),
        scope: initial_scope.clone(),
        actor: registered_actor,
        config: initial_cfg.clone(),
        connected_peers: initial_peers.len().max(peer_count),
        peers: initial_peers,
    });

    let mut send_task = tokio::spawn(async move {
        let mut ws_ping = tokio::time::interval(WS_PING_INTERVAL);
        ws_ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ws_ping.tick().await;
        loop {
            tokio::select! {
                maybe_frame = rx.recv() => {
                    let Some(frame) = maybe_frame else {
                        break;
                    };
                    if let Ok(payload) = serde_json::to_string(&frame) {
                        match tokio::time::timeout(
                            WS_WRITE_TIMEOUT,
                            ws_tx.send(Message::Text(payload.into())),
                        )
                        .await
                        {
                            Ok(Ok(())) => {}
                            _ => break,
                        }
                    }
                }
                _ = ws_ping.tick() => {
                    match tokio::time::timeout(
                        WS_WRITE_TIMEOUT,
                        ws_tx.send(Message::Ping(axum::body::Bytes::new())),
                    )
                    .await
                    {
                        Ok(Ok(())) => {}
                        _ => break,
                    }
                }
            }
        }
        let _ = tokio::time::timeout(Duration::from_secs(2), ws_tx.close()).await;
    });

    let max_bytes = initial_cfg.max_payload_bytes.clamp(4096, 512 * 1024);
    let mut rate_limiter = TokenBucket::new(WS_RATE_LIMIT_PER_SEC, WS_RATE_LIMIT_BURST);
    let mut rate_limit_strikes: u32 = 0;
    let mut hello_received = false;
    let mut last_inbound_at = Instant::now();
    let mut send_task_finished = false;

    let mut auth_check_interval = tokio::time::interval(WS_AUTH_CHECK_INTERVAL);
    auth_check_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    auth_check_interval.tick().await;

    loop {
        tokio::select! {
            _ = &mut kick_rx => {
                // Hub already queued any Error frame before signaling kick_rx.
                break;
            }
            _ = &mut send_task => {
                send_task_finished = true;
                break;
            }
            _ = auth_check_interval.tick() => {
                if !crate::auth::is_ws_identity_active(
                    &state,
                    auth_identity.as_ref(),
                    pairing_hash.as_deref(),
                ) {
                    let _ = tx.try_send(CollabServerFrame::Error {
                        code: "session_expired".into(),
                        message: "authentication session expired or revoked".into(),
                    });
                    break;
                }
                if last_inbound_at.elapsed() > WS_IDLE_PONG_TIMEOUT {
                    break;
                }
            }
            maybe_msg = ws_rx.next() => {
                let Some(Ok(msg)) = maybe_msg else {
                    break;
                };
                last_inbound_at = Instant::now();
                match msg {
                    Message::Text(raw) => {
                        if !rate_limiter.allow(Instant::now()) {
                            rate_limit_strikes = rate_limit_strikes.saturating_add(1);
                            let _ = tx.try_send(CollabServerFrame::Error {
                                code: "rate_limited".into(),
                                message: "too many collab frames; slow down".into(),
                            });
                            if rate_limit_strikes >= WS_RATE_LIMIT_MAX_STRIKES {
                                break;
                            }
                            continue;
                        }
                        rate_limit_strikes = 0;

                        if raw.len() > max_bytes {
                            let _ = tx.try_send(CollabServerFrame::Error {
                                code: "payload_too_large".into(),
                                message: "collab frame exceeded maximum payload size".into(),
                            });
                            continue;
                        }
                        let Ok(frame) = serde_json::from_str::<CollabClientFrame>(raw.as_str()) else {
                            let _ = tx.try_send(CollabServerFrame::Error {
                                code: "invalid_frame".into(),
                                message: "could not parse collab client frame".into(),
                            });
                            continue;
                        };
                        // Cached config lookup (5s TTL + immediate invalidation on PUT /config)
                        let cfg = get_collab_config(&state);
                        if !cfg.enabled {
                            let _ = tx.try_send(CollabServerFrame::Error {
                                code: "disabled".into(),
                                message: "realtime collaboration was disabled on this daemon".into(),
                            });
                            break;
                        }

                        // Security (COL-R6-H4): Re-verify active session before every mutating frame.
                        let is_mutating = !matches!(frame, CollabClientFrame::Ping { .. } | CollabClientFrame::Leave { .. });
                        if is_mutating
                            && !crate::auth::is_ws_identity_active(
                                &state,
                                auth_identity.as_ref(),
                                pairing_hash.as_deref(),
                            )
                        {
                            let _ = tx.try_send(CollabServerFrame::Error {
                                code: "session_expired".into(),
                                message: "authentication session expired or revoked".into(),
                            });
                            break;
                        }

                        match frame {
                            CollabClientFrame::Hello {
                                client_id,
                                display_name,
                                device_name,
                                platform,
                                org_id,
                                workspace_id,
                            } => {
                                match state.collab.update_connection_hello(
                                    &conn_id,
                                    client_id,
                                    display_name,
                                    device_name,
                                    platform,
                                    org_id,
                                    workspace_id,
                                    cfg.org_id.as_deref(),
                                    cfg.workspace_id.as_deref(),
                                ) {
                                    Ok((scope, actor, connected_peers)) => {
                                        hello_received = true;
                                        let scope_peers = state.collab.scope_peers(&scope);
                                        if tx.try_send(CollabServerFrame::Welcome {
                                            server_instance_id: state.collab.instance_id().to_string(),
                                            scope,
                                            actor,
                                            config: cfg,
                                            connected_peers: scope_peers.len().max(connected_peers),
                                            peers: scope_peers,
                                        }).is_err() {
                                            break;
                                        }
                                    }
                                    Err((code, message)) => {
                                        if tx.try_send(CollabServerFrame::Error {
                                            code: code.into(),
                                            message,
                                        }).is_err() {
                                            break;
                                        }
                                    }
                                }
                            }
                            CollabClientFrame::Join { room_id } => {
                                // Security (COL-R6-M2): Require Hello handshake before joining rooms.
                                if !hello_received {
                                    if tx.try_send(CollabServerFrame::Error {
                                        code: "hello_required".into(),
                                        message: "send hello handshake before joining rooms".into(),
                                    }).is_err() {
                                        break;
                                    }
                                    continue;
                                }
                                // Security (COL-R6-H5): Verify project_id exists in store (fail-closed).
                                if let Err((code, message)) = validate_room_project_exists(&state, &room_id) {
                                    if tx.try_send(CollabServerFrame::Error {
                                        code: code.into(),
                                        message,
                                    }).is_err() {
                                        break;
                                    }
                                    continue;
                                }
                                match state.collab.join_room(
                                    &conn_id,
                                    &room_id,
                                    cfg.max_peers_per_room,
                                    cfg.allow_presence,
                                ) {
                                    Ok(snapshot) => {
                                        if tx.try_send(snapshot).is_err() {
                                            break;
                                        }
                                    }
                                    Err((code, message)) => {
                                        if tx.try_send(CollabServerFrame::Error {
                                            code: code.into(),
                                            message,
                                        }).is_err() {
                                            break;
                                        }
                                    }
                                }
                            }
                            CollabClientFrame::Leave { room_id } => {
                                state.collab.leave_room(&conn_id, &room_id);
                            }
                            CollabClientFrame::Presence {
                                room_id,
                                activity,
                                cursor_start,
                                cursor_end,
                                cursor_line,
                                cursor_col,
                                cursor_x,
                                cursor_y,
                                selected_ids,
                                active_tool,
                            } => {
                                if let Err((code, message)) =
                                    state.collab.handle_presence_with_cursors_bounded(
                                        &conn_id,
                                        &room_id,
                                        activity,
                                        cursor_start,
                                        cursor_end,
                                        cursor_line,
                                        cursor_col,
                                        cursor_x,
                                        cursor_y,
                                        selected_ids,
                                        active_tool,
                                        cfg.allow_presence,
                                        cfg.max_peers_per_room,
                                    )
                                {
                                    if tx.try_send(CollabServerFrame::Error {
                                        code: code.into(),
                                        message,
                                    }).is_err() {
                                        break;
                                    }
                                }
                            }
                            CollabClientFrame::DraftUpdate {
                                room_id,
                                project_id,
                                session_key,
                                text,
                                cursor_start,
                                cursor_end,
                                version,
                                op,
                            } => {
                                if let Err((code, message)) =
                                    state.collab.handle_draft_update_with_op_bounded(
                                        &conn_id,
                                        room_id,
                                        project_id,
                                        session_key,
                                        text,
                                        cursor_start,
                                        cursor_end,
                                        version,
                                        op,
                                        cfg.allow_draft_sync,
                                        cfg.max_peers_per_room,
                                    )
                                {
                                    if tx.try_send(CollabServerFrame::Error {
                                        code: code.into(),
                                        message,
                                    }).is_err() {
                                        break;
                                    }
                                }
                            }
                            CollabClientFrame::DraftClear {
                                room_id,
                                project_id,
                                session_key,
                                version,
                            } => {
                                if let Err((code, message)) = state.collab.handle_draft_clear(
                                    &conn_id,
                                    room_id,
                                    project_id,
                                    session_key,
                                    version,
                                    cfg.allow_draft_sync,
                                ) {
                                    if tx.try_send(CollabServerFrame::Error {
                                        code: code.into(),
                                        message,
                                    }).is_err() {
                                        break;
                                    }
                                }
                            }
                            CollabClientFrame::NoteLiveUpdate {
                                room_id,
                                project_id,
                                rel_path,
                                base_version,
                                content,
                                cursor_line,
                                cursor_col,
                                revision,
                                dirty,
                            } => {
                                if let Err((code, message)) = state.collab.handle_note_live_update(
                                    &conn_id,
                                    room_id,
                                    project_id,
                                    rel_path,
                                    base_version,
                                    content,
                                    cursor_line,
                                    cursor_col,
                                    revision,
                                    dirty,
                                    cfg.allow_note_live_sync,
                                ) {
                                    if tx.try_send(CollabServerFrame::Error {
                                        code: code.into(),
                                        message,
                                    }).is_err() {
                                        break;
                                    }
                                }
                            }
                            CollabClientFrame::NotePersisted {
                                room_id,
                                project_id,
                                rel_path,
                                persisted_version,
                                content_hash,
                            } => {
                                if let Err((code, message)) = state.collab.handle_note_persisted(
                                    &conn_id,
                                    room_id,
                                    project_id,
                                    rel_path,
                                    persisted_version,
                                    content_hash,
                                    cfg.allow_note_live_sync,
                                ) {
                                    if tx.try_send(CollabServerFrame::Error {
                                        code: code.into(),
                                        message,
                                    }).is_err() {
                                        break;
                                    }
                                }
                            }
                            CollabClientFrame::Ping { ts } => {
                                if tx.try_send(CollabServerFrame::Pong { ts }).is_err() {
                                    break;
                                }
                            }
                        }
                    }
                    Message::Close(_) => break,
                    Message::Pong(_) | Message::Ping(_) => {}
                    Message::Binary(_) => {
                        let _ = tx.try_send(CollabServerFrame::Error {
                            code: "unsupported_frame".into(),
                            message: "binary collab frames are not supported".into(),
                        });
                    }
                }
            }
        }
    }

    drop(tx);
    state.collab.unregister_connection(&conn_id);
    if !send_task_finished {
        if tokio::time::timeout(Duration::from_secs(2), &mut send_task)
            .await
            .is_err()
        {
            send_task.abort();
        }
    }
}

/// Build the HTTP client for minting a peer collab WS ticket.
/// Explicitly fails closed if a verified `PinnedMesh` transport cannot build a DNS-pinned client
/// (never falls open to an unpinned client), and uses the hardened `build_lan_http_client`
/// (with `SsrfBlockingResolver`, `.no_proxy()`, `.redirect(Policy::none())`, `.connect_timeout(2s)`)
/// for `HttpsOrLoopback` or non-OIDC peers.
fn build_peer_collab_ticket_client_with<F>(
    oidc_transport: Option<&crate::peer_federation::ValidatedOidcTransport>,
    hub_name: &str,
    build_pinned: F,
) -> Result<reqwest::Client, String>
where
    F: FnOnce(&crate::peer_federation::ValidatedOidcTransport, Duration) -> Option<reqwest::Client>,
{
    let timeout = Duration::from_secs(10);
    match oidc_transport {
        Some(tr @ crate::peer_federation::ValidatedOidcTransport::PinnedMesh { addrs, .. }) => {
            if addrs.is_empty() {
                return Err(format!(
                    "failed to build pinned mesh HTTP client for collab hub '{hub_name}': no verified mesh addresses"
                ));
            }
            build_pinned(tr, timeout).ok_or_else(|| {
                format!("failed to build pinned mesh HTTP client for collab hub '{hub_name}'")
            })
        }
        Some(crate::peer_federation::ValidatedOidcTransport::HttpsOrLoopback) | None => {
            crate::net_security::build_lan_http_client(timeout, false)
                .map_err(|e| format!("failed to build HTTP client: {e}"))
        }
    }
}

fn build_peer_collab_ticket_client(
    oidc_transport: Option<&crate::peer_federation::ValidatedOidcTransport>,
    hub_name: &str,
) -> Result<reqwest::Client, String> {
    build_peer_collab_ticket_client_with(
        oidc_transport,
        hub_name,
        crate::peer_federation::build_pinned_oidc_client,
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn homelab_hub_candidates_put_tailscale_before_plaintext_lan() {
        use metrodeck_protocol::*;
        let now = chrono::Utc::now();
        let mut infra = ManagedInfraSpec {
            id: "homelab".into(),
            name: "homelab".into(),
            mode: ManagedInfraMode::ControlPlane,
            endpoint: "http://192.168.77.95:8430".into(),
            endpoints: vec![],
            connectivity: InfraConnectivityMode::Tailscale,
            auth_mode: InfraAuthMode::Oidc,
            oidc: None,
            allocation_mode: SessionAllocationMode::SharedHost,
            drivers: vec![],
            has_credentials: false,
            health: HealthState::Healthy,
            version: None,
            last_seen_at: None,
            setup_state: None,
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            strict_mode: false,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: ComputeHostPolicy::default(),
            tags: vec![],
            metadata: std::collections::BTreeMap::new(),
            created_at: now,
            updated_at: now,
        };
        infra.metadata.insert(
            "daemon_endpoints".into(),
            "http://192.168.77.95:8420,http://100.86.10.5:8420,http://labhost.tailabc123.ts.net:8420".into(),
        );
        let c = secure_daemon_url_candidates(&infra);
        // Mesh routes (connected here or not) always rank ahead of plaintext LAN.
        assert_eq!(c.len(), 3, ":8430 mapped to :8420 and deduplicated: {c:?}");
        assert_eq!(c.last().unwrap(), "http://192.168.77.95:8420", "LAN last: {c:?}");
        assert!(c[..2].contains(&"http://labhost.tailabc123.ts.net:8420".to_string()));
        assert!(c[..2].contains(&"http://100.86.10.5:8420".to_string()));

        // Unified standalone / migrated daemons store direct :8420 / https:// URLs in `endpoints`
        // without `metadata.daemon_endpoints` — secure candidates must preserve and rank them too!
        let mut unified_homelab = infra.clone();
        unified_homelab.metadata.clear();
        unified_homelab.endpoint = "http://192.168.77.95:8420".into();
        unified_homelab.endpoints = vec![
            InfraEndpointCandidate {
                kind: InfraEndpointKind::Lan,
                url: "http://192.168.77.95:8420".into(),
                priority: 1,
            },
            InfraEndpointCandidate {
                kind: InfraEndpointKind::Tailscale,
                url: "http://100.86.10.5:8420".into(),
                priority: 2,
            },
        ];
        let u = secure_daemon_url_candidates(&unified_homelab);
        assert_eq!(
            u,
            vec![
                "http://100.86.10.5:8420".to_string(),
                "http://192.168.77.95:8420".to_string(),
            ],
            "direct :8420 Tailscale endpoint must be preserved and ranked ahead of LAN: {u:?}"
        );
    }

    use super::*;
    use crate::AppConfig;
    use metrodeck_store::Store;

    fn make_actor(user_id: &str, client_id: &str, device: &str, role: CollabRole) -> CollabActor {
        CollabActor {
            user_id: user_id.into(),
            client_id: client_id.into(),
            display_name: format!("User {user_id}"),
            email: Some(format!("{user_id}@example.com")),
            device_name: device.into(),
            platform: "desktop".into(),
            role,
        }
    }

    #[test]
    fn same_user_two_computers_mirror_live_drafts_and_hydrate_late_joiner() {
        let hub = CollabHub::new();
        let scope = CollabScope::Personal {
            profile_id: "prof_1".into(),
        };
        let (tx_a, mut rx_a) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (tx_b, mut rx_b) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);

        let (conn_a, _) = hub
            .register_connection(
                scope.clone(),
                make_actor("user_alex", "pc-a", "Workstation", CollabRole::Owner),
                tx_a,
            )
            .unwrap();
        let (conn_b, _) = hub
            .register_connection(
                scope.clone(),
                make_actor("user_alex", "pc-b", "MacBook Pro", CollabRole::Owner),
                tx_b,
            )
            .unwrap();

        let room = "draft:proj_1:agent_1";
        let snap_a = hub.join_room(&conn_a, room, 32, true).unwrap();
        assert!(matches!(snap_a, CollabServerFrame::RoomSnapshot { .. }));
        let _snap_b = hub.join_room(&conn_b, room, 32, true).unwrap();
        // Computer A received Computer B's join presence
        assert!(matches!(
            rx_a.try_recv().unwrap(),
            CollabServerFrame::PresenceUpdate { .. }
        ));

        // Computer A half-types a prompt
        hub.handle_draft_update(
            &conn_a,
            room.into(),
            "proj_1".into(),
            "agent_1".into(),
            "Refactor the websocket ".into(),
            Some(23),
            Some(23),
            1,
            true,
        )
        .unwrap();

        // Computer B receives the live draft broadcast immediately
        match rx_b.try_recv().unwrap() {
            CollabServerFrame::DraftBroadcast { draft } => {
                assert_eq!(draft.text, "Refactor the websocket ");
                assert_eq!(draft.version, 1);
                assert_eq!(draft.updated_by.client_id, "pc-a");
            }
            other => panic!("expected DraftBroadcast, got {other:?}"),
        }

        // Stale older version (0) is ignored
        hub.handle_draft_update(
            &conn_b,
            room.into(),
            "proj_1".into(),
            "agent_1".into(),
            "stale".into(),
            None,
            None,
            0,
            true,
        )
        .unwrap();
        assert!(rx_a.try_recv().is_err());

        // Computer A disconnects, Computer C joins within TTL and STILL gets the warm draft!
        hub.unregister_connection(&conn_a);
        hub.unregister_connection(&conn_b);
        let (tx_c, _rx_c) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (conn_c, _) = hub
            .register_connection(
                scope,
                make_actor("user_alex", "phone-c", "Pixel", CollabRole::Owner),
                tx_c,
            )
            .unwrap();
        match hub.join_room(&conn_c, room, 32, true).unwrap() {
            CollabServerFrame::RoomSnapshot { drafts, .. } => {
                assert_eq!(drafts.len(), 1);
                assert_eq!(drafts[0].text, "Refactor the websocket ");
            }
            other => panic!("expected RoomSnapshot, got {other:?}"),
        }

        // Clearing draft removes it and broadcasts DraftCleared
        hub.handle_draft_clear(
            &conn_c,
            room.into(),
            "proj_1".into(),
            "agent_1".into(),
            2,
            true,
        )
        .unwrap();
        match hub.join_room(&conn_c, room, 32, true).unwrap() {
            CollabServerFrame::RoomSnapshot { drafts, .. } => {
                assert!(drafts.is_empty());
            }
            other => panic!("expected RoomSnapshot, got {other:?}"),
        }
    }

    #[test]
    fn org_scopes_are_isolated_and_teammates_keep_separate_draft_slots_and_viewer_rbac() {
        let hub = CollabHub::new();
        let org_a = CollabScope::Org {
            org_id: "org_acme".into(),
            workspace_id: None,
        };
        let org_b = CollabScope::Org {
            org_id: "org_other".into(),
            workspace_id: None,
        };

        let (tx_alice, mut rx_alice) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (tx_bob, mut rx_bob) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (tx_viewer, mut rx_viewer) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (tx_other, mut rx_other) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);

        let (c_alice, _) = hub
            .register_connection(
                org_a.clone(),
                make_actor("alice", "c-alice", "Linux", CollabRole::Editor),
                tx_alice,
            )
            .unwrap();
        let (c_bob, _) = hub
            .register_connection(
                org_a.clone(),
                make_actor("bob", "c-bob", "Mac", CollabRole::Editor),
                tx_bob,
            )
            .unwrap();
        let (c_viewer, _) = hub
            .register_connection(
                org_a.clone(),
                make_actor("carol", "c-carol", "Web", CollabRole::Viewer),
                tx_viewer,
            )
            .unwrap();
        let (c_other, _) = hub
            .register_connection(
                org_b,
                make_actor("mallory", "c-mallory", "Web", CollabRole::Owner),
                tx_other,
            )
            .unwrap();

        let room = "draft:proj_shared:sess_1";
        hub.join_room(&c_alice, room, 32, true).unwrap();
        hub.join_room(&c_bob, room, 32, true).unwrap();
        hub.join_room(&c_viewer, room, 32, true).unwrap();
        hub.join_room(&c_other, room, 32, true).unwrap();
        // Drain join presence frames
        while rx_alice.try_recv().is_ok() {}
        while rx_bob.try_recv().is_ok() {}
        while rx_viewer.try_recv().is_ok() {}
        while rx_other.try_recv().is_ok() {}

        // Alice and Bob each type their own drafts in org_acme
        hub.handle_draft_update(
            &c_alice,
            room.into(),
            "proj_shared".into(),
            "sess_1".into(),
            "Alice draft".into(),
            None,
            None,
            1,
            true,
        )
        .unwrap();
        hub.handle_draft_update(
            &c_bob,
            room.into(),
            "proj_shared".into(),
            "sess_1".into(),
            "Bob draft".into(),
            None,
            None,
            1,
            true,
        )
        .unwrap();

        // Other org NEVER receives any broadcast from org_acme
        assert!(rx_other.try_recv().is_err());

        // Viewer in org_acme receives both previews, but CANNOT write drafts or notes
        assert!(matches!(
            rx_viewer.try_recv().unwrap(),
            CollabServerFrame::DraftBroadcast { .. }
        ));
        assert!(matches!(
            rx_viewer.try_recv().unwrap(),
            CollabServerFrame::DraftBroadcast { .. }
        ));
        let viewer_err = hub
            .handle_draft_update(
                &c_viewer,
                room.into(),
                "proj_shared".into(),
                "sess_1".into(),
                "Hacked".into(),
                None,
                None,
                1,
                true,
            )
            .unwrap_err();
        assert_eq!(viewer_err.0, "forbidden");

        // Snapshot for org_acme preserves both Alice's and Bob's separate draft slots
        match hub.join_room(&c_viewer, room, 32, true).unwrap() {
            CollabServerFrame::RoomSnapshot { drafts, .. } => {
                assert_eq!(drafts.len(), 2);
            }
            other => panic!("expected RoomSnapshot, got {other:?}"),
        }
    }

    #[test]
    fn note_live_overlay_and_persisted_handoff_broadcast_cleanly() {
        let hub = CollabHub::new();
        let scope = CollabScope::Personal {
            profile_id: "prof_notes".into(),
        };
        let (tx_a, _rx_a) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (tx_b, mut rx_b) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (c_a, _) = hub
            .register_connection(
                scope.clone(),
                make_actor("u1", "pc-a", "Desktop", CollabRole::Owner),
                tx_a,
            )
            .unwrap();
        let (c_b, _) = hub
            .register_connection(
                scope,
                make_actor("u1", "pc-b", "Laptop", CollabRole::Owner),
                tx_b,
            )
            .unwrap();

        let room = "note:proj_1:Spec.md";
        hub.join_room(&c_a, room, 32, true).unwrap();
        hub.join_room(&c_b, room, 32, true).unwrap();
        while rx_b.try_recv().is_ok() {}

        hub.handle_note_live_update(
            &c_a,
            room.into(),
            "proj_1".into(),
            "Spec.md".into(),
            Some(3),
            Some("# Live Spec\nEditing...".into()),
            Some(2),
            Some(10),
            1,
            true,
            true,
        )
        .unwrap();
        match rx_b.try_recv().unwrap() {
            CollabServerFrame::NoteLiveBroadcast { note } => {
                assert_eq!(note.base_version, Some(3));
                assert_eq!(note.content.as_deref(), Some("# Live Spec\nEditing..."));
                assert!(note.dirty);
            }
            other => panic!("expected NoteLiveBroadcast, got {other:?}"),
        }

        hub.handle_note_persisted(
            &c_a,
            room.into(),
            "proj_1".into(),
            "Spec.md".into(),
            4,
            Some("sha256:abc".into()),
            true,
        )
        .unwrap();
        match rx_b.try_recv().unwrap() {
            CollabServerFrame::NotePersistedBroadcast {
                persisted_version,
                content_hash,
                ..
            } => {
                assert_eq!(persisted_version, 4);
                assert_eq!(content_hash.as_deref(), Some("sha256:abc"));
            }
            other => panic!("expected NotePersistedBroadcast, got {other:?}"),
        }
    }

    #[test]
    fn room_and_relay_url_validation_blocks_traversal_and_metadata_ssrf() {
        assert!(validate_room_id("draft:proj_1:agent_1").is_ok());
        assert!(validate_room_id("draft:proj_1:specflow:agent_1").is_ok());
        assert!(validate_room_id("note:proj_1:folder/Spec.md").is_ok());
        assert!(validate_room_id("project:proj_1").is_ok());
        assert!(validate_room_id("note:proj_1:../secret").is_err());
        assert!(validate_room_id("unknown:foo").is_err());
        assert!(validate_room_id("").is_err());

        // Safe relays: wss:// public, https:// Tailscale, ws:// loopback/private
        assert!(validate_collab_relay_url("wss://relay.example.com/api/v1/collab/ws").is_ok());
        assert!(validate_collab_relay_url("https://homelab.tailnet.ts.net:8420").is_ok());
        assert!(validate_collab_relay_url("ws://127.0.0.1:8420/api/v1/collab/ws").is_ok());
        assert!(validate_collab_relay_url("ws://192.168.1.50:8420").is_ok());
        assert!(validate_collab_relay_url("ws://100.64.0.5:8420").is_ok());

        // Blocked: plaintext remote, cloud metadata (IPv4/IPv6/mapped/trailing-dot), credentials
        assert!(validate_collab_relay_url("ws://relay.example.com/api/v1/collab/ws").is_err());
        assert!(validate_collab_relay_url("http://relay.example.com:8420").is_err());
        assert!(validate_collab_relay_url("http://169.254.169.254/latest").is_err());
        assert!(validate_collab_relay_url("wss://metadata.google.internal./computeMetadata").is_err());
        assert!(validate_collab_relay_url("wss://metadata.goog/").is_err());
        assert!(validate_collab_relay_url("wss://[::ffff:169.254.169.254]/").is_err());
        assert!(validate_collab_relay_url("wss://[fd00:ec2::254]/").is_err());
        assert!(validate_collab_relay_url("wss://100.100.100.200/").is_err());
        assert!(validate_collab_relay_url("ftp://example.com").is_err());
        assert!(validate_collab_relay_url("wss://user:pass@example.com").is_err());
    }

    #[test]
    fn slow_consumer_bounded_channel_evicts_without_blocking() {
        let hub = CollabHub::new();
        let scope = CollabScope::Personal {
            profile_id: "prof_slow".into(),
        };
        let (tx_fast, _rx_fast) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (tx_slow, _rx_slow) = mpsc::channel(2);
        let (kick_tx, mut kick_rx) = oneshot::channel();

        let (c_fast, _) = hub
            .register_connection(
                scope.clone(),
                make_actor("u1", "fast", "PC", CollabRole::Owner),
                tx_fast,
            )
            .unwrap();
        let (c_slow, _, _) = hub
            .register_connection_with_auth(
                scope.clone(),
                make_actor("u1", "slow", "Stalled", CollabRole::Owner),
                tx_slow,
                Some(kick_tx),
                ConnAuthMeta::default(),
                false,
            )
            .unwrap();

        let room = "draft:proj_1:sess_1";
        hub.join_room(&c_fast, room, 32, true).unwrap();
        hub.join_room(&c_slow, room, 32, true).unwrap();

        // Overflow c_slow's bounded channel (cap 2) -> c_slow is disconnected cleanly
        for i in 1..=5 {
            hub.handle_presence(
                &c_fast,
                room,
                format!("typing-{i}"),
                None,
                None,
                None,
                None,
                None,
                None,
                true,
            )
                .unwrap();
        }
        assert!(kick_rx.try_recv().is_ok());
        let (active_conns, _, _) = hub.status_snapshot(&scope);
        assert_eq!(active_conns, 1);
    }

    #[test]
    fn per_user_connection_cap_enforced() {
        let hub = CollabHub::new();
        let scope = CollabScope::Personal {
            profile_id: "prof_cap".into(),
        };
        let mut _rxs = Vec::new();
        for i in 0..MAX_CONNECTIONS_PER_USER {
            let (tx, rx) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
            _rxs.push(rx);
            hub.register_connection(
                scope.clone(),
                make_actor("u_flood", &format!("c-{i}"), "Dev", CollabRole::Owner),
                tx,
            )
            .unwrap();
        }
        let (tx_extra, _rx_extra) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let err = hub
            .register_connection(
                scope,
                make_actor("u_flood", "c-extra", "Dev", CollabRole::Owner),
                tx_extra,
            )
            .unwrap_err();
        assert_eq!(err.0, "connection_limit");
    }

    #[test]
    fn warm_draft_per_user_cap_and_draft_size_cap_prevent_room_exhaustion() {
        let hub = CollabHub::new();
        let scope = CollabScope::Personal {
            profile_id: "prof_quota".into(),
        };
        let (tx, _rx) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (cid, _) = hub
            .register_connection(
                scope.clone(),
                make_actor("u_quota", "c1", "Dev", CollabRole::Owner),
                tx,
            )
            .unwrap();

        // Exceeding 64 KiB draft text is rejected
        let room0 = "draft:proj_1:big";
        hub.join_room(&cid, room0, 32, true).unwrap();
        let huge = "a".repeat(MAX_DRAFT_TEXT_BYTES + 1);
        let err = hub
            .handle_draft_update(
                &cid,
                room0.into(),
                "proj_1".into(),
                "big".into(),
                huge,
                None,
                None,
                1,
                true,
            )
            .unwrap_err();
        assert_eq!(err.0, "draft_too_large");
        hub.leave_room(&cid, room0);

        // Creating 25 warm-draft rooms and leaving caps retained empty warm rooms at 16 per user
        for i in 0..25 {
            let room = format!("draft:proj_1:s{i}");
            hub.join_room(&cid, &room, 32, true).unwrap();
            hub.handle_draft_update(
                &cid,
                room.clone(),
                "proj_1".into(),
                format!("s{i}"),
                format!("draft {i}"),
                None,
                None,
                1,
                true,
            )
            .unwrap();
            hub.leave_room(&cid, &room);
        }
        let inner = hub.inner.lock().unwrap();
        assert!(
            inner.rooms.len() <= MAX_WARM_DRAFT_ROOMS_PER_USER,
            "expected <= {} warm rooms, got {}",
            MAX_WARM_DRAFT_ROOMS_PER_USER,
            inner.rooms.len()
        );
    }

    #[test]
    fn ws_tickets_are_single_use_and_revoked_on_kick() {
        let hub = CollabHub::new();
        let id = VerifiedOidcIdentity {
            sub: "sub-alice".into(),
            email: Some("alice@example.com".into()),
            from_device_session: true,
            expires_at: Some(i64::MAX),
            device_session_id: Some("ds_123".into()),
        };

        let ticket = hub.mint_ws_ticket(Some(id.clone()), None);
        assert!(ticket.starts_with(WS_TICKET_PREFIX));
        // First consume succeeds
        let (got_id, got_ph) = hub.consume_ws_ticket(&ticket).expect("valid ticket");
        assert_eq!(got_id.unwrap().sub, "sub-alice");
        assert!(got_ph.is_none());
        // Replay fails (single-use)
        assert!(hub.consume_ws_ticket(&ticket).is_none());

        // Revoking device session kicks active WS AND purges pending ticket
        let pending = hub.mint_ws_ticket(Some(id.clone()), None);
        let (tx, _rx) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (kick_tx, mut kick_rx) = oneshot::channel();
        let scope = CollabScope::Personal {
            profile_id: "p1".into(),
        };
        hub.register_connection_with_auth(
            scope,
            make_actor("sub-alice", "phone", "Pixel", CollabRole::Owner),
            tx,
            Some(kick_tx),
            ConnAuthMeta::from_auth(Some(&id), None),
            true,
        )
        .unwrap();

        hub.kick_device_session("ds_123");
        assert!(kick_rx.try_recv().is_ok());
        assert!(hub.consume_ws_ticket(&pending).is_none());
    }

    #[test]
    fn hello_enforces_workspace_binding_client_id_uniqueness_and_oidc_claims() {
        let hub = CollabHub::new();
        let scope = CollabScope::Org {
            org_id: "org_acme".into(),
            workspace_id: Some("ws_prod".into()),
        };
        let (tx_a, _rx_a) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (tx_b, _rx_b) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);

        let (c_a, _, _) = hub
            .register_connection_with_auth(
                scope.clone(),
                make_actor("alice", "init-a", "Linux", CollabRole::Owner),
                tx_a,
                None,
                ConnAuthMeta::default(),
                true,
            )
            .unwrap();
        let (c_b, _, _) = hub
            .register_connection_with_auth(
                scope.clone(),
                make_actor("bob", "init-b", "Mac", CollabRole::Editor),
                tx_b,
                None,
                ConnAuthMeta::default(),
                true,
            )
            .unwrap();

        // Attempting to hop to another workspace_id is rejected
        let ws_err = hub
            .update_connection_hello(
                &c_a,
                "alice-desktop".into(),
                Some("spoof@other.com".into()),
                None,
                None,
                Some("org_acme".into()),
                Some("ws_other".into()),
                Some("org_acme"),
                Some("ws_prod"),
            )
            .unwrap_err();
        assert_eq!(ws_err.0, "workspace_mismatch");

        // Valid hello binds workspace_id and preserves verified OIDC display_name
        let (bound_scope, actor_a, _) = hub
            .update_connection_hello(
                &c_a,
                "alice-desktop".into(),
                Some("evil@spoof.com".into()),
                Some("Workstation".into()),
                Some("desktop".into()),
                Some("org_acme".into()),
                Some("ws_prod".into()),
                Some("org_acme"),
                Some("ws_prod"),
            )
            .unwrap();
        assert_eq!(bound_scope, scope);
        assert_eq!(actor_a.client_id, "alice-desktop");
        assert_eq!(actor_a.display_name, "User alice");

        // Re-sending hello to switch scope or client_id after handshake is rejected
        let lock_err = hub
            .update_connection_hello(
                &c_a,
                "new-client-id".into(),
                None,
                None,
                None,
                Some("org_acme".into()),
                Some("ws_prod".into()),
                Some("org_acme"),
                Some("ws_prod"),
            )
            .unwrap_err();
        assert_eq!(lock_err.0, "client_id_locked");

        // Peer B trying to impersonate Alice's client_id gets a server-assigned unique suffix
        let (_, actor_b, _) = hub
            .update_connection_hello(
                &c_b,
                "alice-desktop".into(),
                None,
                None,
                None,
                Some("org_acme".into()),
                Some("ws_prod".into()),
                Some("org_acme"),
                Some("ws_prod"),
            )
            .unwrap();
        assert_ne!(actor_b.client_id, "alice-desktop");
        assert!(actor_b.client_id.starts_with("alice-desktop-"));
    }

    #[test]
    fn server_monotonic_versions_block_u64_max_poisoning_and_room_mismatches() {
        let hub = CollabHub::new();
        let scope = CollabScope::Personal {
            profile_id: "prof_mono".into(),
        };
        let (tx_a, _rx_a) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (tx_b, mut rx_b) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (c_a, _) = hub
            .register_connection(
                scope.clone(),
                make_actor("u1", "a", "PC", CollabRole::Owner),
                tx_a,
            )
            .unwrap();
        let (c_b, _) = hub
            .register_connection(
                scope,
                make_actor("u1", "b", "Laptop", CollabRole::Owner),
                tx_b,
            )
            .unwrap();

        let draft_room = "draft:proj_1:sess_1";
        let note_room = "note:proj_1:Spec.md";
        hub.join_room(&c_a, draft_room, 32, true).unwrap();
        hub.join_room(&c_b, draft_room, 32, true).unwrap();
        hub.join_room(&c_a, note_room, 32, true).unwrap();
        hub.join_room(&c_b, note_room, 32, true).unwrap();
        while rx_b.try_recv().is_ok() {}

        // Cross-room prefix / component mismatch is rejected
        assert_eq!(
            hub.handle_draft_update(
                &c_a,
                note_room.into(),
                "proj_1".into(),
                "Spec.md".into(),
                "wrong".into(),
                None,
                None,
                1,
                true,
            )
            .unwrap_err()
            .0,
            "invalid_room"
        );
        assert_eq!(
            hub.handle_draft_update(
                &c_a,
                draft_room.into(),
                "other_proj".into(),
                "sess_1".into(),
                "wrong".into(),
                None,
                None,
                1,
                true,
            )
            .unwrap_err()
            .0,
            "room_mismatch"
        );
        assert_eq!(
            hub.handle_note_live_update(
                &c_a,
                note_room.into(),
                "proj_1".into(),
                "Other.md".into(),
                None,
                Some("x".into()),
                None,
                None,
                1,
                true,
                true,
            )
            .unwrap_err()
            .0,
            "room_mismatch"
        );

        // Client claiming u64::MAX gets server-monotonic version 1 (not u64::MAX!)
        hub.handle_draft_update(
            &c_a,
            draft_room.into(),
            "proj_1".into(),
            "sess_1".into(),
            "first".into(),
            None,
            None,
            u64::MAX,
            true,
        )
        .unwrap();
        match rx_b.try_recv().unwrap() {
            CollabServerFrame::DraftBroadcast { draft } => {
                assert_eq!(draft.version, 1);
            }
            other => panic!("expected DraftBroadcast, got {other:?}"),
        }

        hub.handle_note_live_update(
            &c_a,
            note_room.into(),
            "proj_1".into(),
            "Spec.md".into(),
            Some(1),
            Some("hello".into()),
            None,
            None,
            u64::MAX,
            true,
            true,
        )
        .unwrap();
        match rx_b.try_recv().unwrap() {
            CollabServerFrame::NoteLiveBroadcast { note } => {
                assert_eq!(note.revision, 1);
            }
            other => panic!("expected NoteLiveBroadcast, got {other:?}"),
        }
    }

    #[test]
    fn room_project_acl_and_org_viewer_role_fail_closed() {
        let store = Store::open_in_memory().unwrap();
        let state = AppState::new(
            AppConfig {
                auth_mode: InfraAuthMode::Oidc,
                oidc_allowed_subs: vec!["owner-sub".into(), "guest-sub".into()],
                ..AppConfig::default()
            },
            store,
        );

        // Nonexistent project fails closed; global rooms pass
        assert!(validate_room_project_exists(&state, "draft:__global__:chat").is_ok());
        assert!(validate_room_project_exists(&state, "note:global:Scratchpad.md").is_ok());
        assert_eq!(
            validate_room_project_exists(&state, "draft:nonexistent_proj:s1")
                .unwrap_err()
                .0,
            "project_not_found"
        );
        assert_eq!(
            validate_room_project_exists(&state, "note:nonexistent_proj:Spec.md")
                .unwrap_err()
                .0,
            "project_not_found"
        );

        // Org role resolution: owner gets Owner, unprivileged teammate gets Viewer
        let org_scope = CollabScope::Org {
            org_id: "acme".into(),
            workspace_id: None,
        };
        let owner_id = VerifiedOidcIdentity {
            sub: "owner-sub".into(),
            email: Some("owner@acme.com".into()),
            from_device_session: false,
            expires_at: Some(i64::MAX),
            device_session_id: None,
        };
        let guest_id = VerifiedOidcIdentity {
            sub: "guest-sub".into(),
            email: Some("guest@acme.com".into()),
            from_device_session: false,
            expires_at: Some(i64::MAX),
            device_session_id: None,
        };
        assert_eq!(
            resolve_actor_role(&state, &org_scope, Some(&owner_id), None),
            CollabRole::Owner
        );
        assert_eq!(
            resolve_actor_role(&state, &org_scope, Some(&guest_id), None),
            CollabRole::Viewer
        );
    }

    #[test]
    fn token_bucket_enforces_burst_and_rate() {
        let start = Instant::now();
        let mut bucket = TokenBucket::new(40.0, 80.0);
        bucket.last_refill = start;
        for _ in 0..80 {
            assert!(bucket.allow(start));
        }
        assert!(!bucket.allow(start));
        // After 50ms at 40/sec, 2 tokens are refilled
        let later = start + Duration::from_millis(50);
        assert!(bucket.allow(later));
        assert!(bucket.allow(later));
        assert!(!bucket.allow(later));
    }

    #[test]
    fn same_account_oidc_and_loopback_resolve_identical_canonical_user_id() {
        let now = Utc::now();
        let profile = metrodeck_protocol::SetupSyncProfile {
            profile_id: "prof_same".into(),
            onboarding_completed: true,
            storage_mode: metrodeck_protocol::SyncStorageMode::AccountSync,
            display_name: "Alex".into(),
            primary_email: Some("alex@example.com".into()),
            cloud_provider: None,
            cloud_sync_endpoint: None,
            auto_sync_android: true,
            linked_accounts: vec![metrodeck_protocol::LinkedIdentityAccount {
                id: "acct_google_1".into(),
                provider: metrodeck_protocol::SyncIdentityProvider::Google,
                email: Some("alex@example.com".into()),
                display_name: "Alex".into(),
                avatar_url: None,
                subject: "10987654321".into(),
                is_primary: true,
                integration_id: None,
                oidc_issuer_url: Some("https://accounts.google.com".into()),
                oidc_client_id: None,
                has_vault_token: true,
                linked_at: now,
            }],
            devices: vec![],
            preferences: Default::default(),
            default_secret_vault: None,
            default_vault_target: None,
            collab_ready: true,
            sync_revision: 1,
            last_synced_at: Some(now),
            updated_at: now,
        };

        let loopback_actor = resolve_actor_from_profile(&profile, None, CollabRole::Owner);
        let remote_same_sub = resolve_actor_from_profile(
            &profile,
            Some(&VerifiedOidcIdentity {
                sub: "10987654321".into(),
                email: Some("alex@example.com".into()),
                from_device_session: false,
                expires_at: None,
                device_session_id: None,
            }),
            CollabRole::Owner,
        );
        let remote_same_email = resolve_actor_from_profile(
            &profile,
            Some(&VerifiedOidcIdentity {
                sub: "different-sub-same-email".into(),
                email: Some("ALEX@EXAMPLE.COM".into()),
                from_device_session: true,
                expires_at: None,
                device_session_id: None,
            }),
            CollabRole::Owner,
        );
        let teammate_actor = resolve_actor_from_profile(
            &profile,
            Some(&VerifiedOidcIdentity {
                sub: "99999999".into(),
                email: Some("bob@example.com".into()),
                from_device_session: false,
                expires_at: None,
                device_session_id: None,
            }),
            CollabRole::Viewer,
        );

        assert_eq!(loopback_actor.user_id, "google:10987654321");
        assert_eq!(remote_same_sub.user_id, loopback_actor.user_id);
        assert_eq!(remote_same_email.user_id, loopback_actor.user_id);
        assert_ne!(teammate_actor.user_id, loopback_actor.user_id);
        assert_eq!(teammate_actor.user_id, "oidc:99999999");
        assert_eq!(teammate_actor.role, CollabRole::Viewer);
    }

    #[test]
    fn canvas_presence_sanitizes_coordinates_and_selected_ids_and_replays_in_snapshot() {
        let hub = CollabHub::new();
        let scope = CollabScope::Personal {
            profile_id: "prof-canvas".into(),
        };
        let (tx_a, mut rx_a) = mpsc::channel(32);
        let (tx_b, mut rx_b) = mpsc::channel(32);

        let (conn_a, _) = hub
            .register_connection(
                scope.clone(),
                CollabActor {
                    user_id: "google:u1".into(),
                    client_id: "mac-a".into(),
                    display_name: "Alex".into(),
                    email: Some("alex@example.com".into()),
                    device_name: "MacBook Pro".into(),
                    platform: "desktop".into(),
                    role: CollabRole::Owner,
                },
                tx_a,
            )
            .unwrap();
        let (conn_b, _) = hub
            .register_connection(
                scope,
                CollabActor {
                    user_id: "google:u1".into(),
                    client_id: "pc-b".into(),
                    display_name: "Alex".into(),
                    email: Some("alex@example.com".into()),
                    device_name: "Windows PC".into(),
                    platform: "desktop".into(),
                    role: CollabRole::Owner,
                },
                tx_b,
            )
            .unwrap();

        let room = "note:proj-1:architecture.board.json";
        hub.join_room(&conn_a, room, 16, true).unwrap();
        hub.join_room(&conn_b, room, 16, true).unwrap();
        // Drain join PresenceUpdate on A
        let _ = rx_a.try_recv();

        // Send world-space canvas cursor + selected IDs (including duplicates & control chars)
        hub.handle_presence(
            &conn_a,
            room,
            "dragging".into(),
            None,
            None,
            Some(123.46),
            Some(-456.74),
            Some(vec!["node_1".into(), "node_1".into(), "node_2\n\t".into()]),
            Some("select".into()),
            true,
        )
        .unwrap();

        match rx_b.try_recv().expect("peer B receives canvas presence") {
            CollabServerFrame::PresenceUpdate { peer, .. } => {
                assert_eq!(peer.activity, "dragging");
                assert_eq!(peer.cursor_x, Some(123.5));
                assert_eq!(peer.cursor_y, Some(-456.7));
                assert_eq!(
                    peer.selected_ids,
                    Some(vec!["node_1".to_string(), "node_2".to_string()])
                );
                assert_eq!(peer.active_tool.as_deref(), Some("select"));
            }
            other => panic!("expected PresenceUpdate, got {other:?}"),
        }

        // Non-finite coordinates (NaN / Infinity) must be dropped cleanly
        hub.handle_presence(
            &conn_a,
            room,
            "viewing".into(),
            None,
            None,
            Some(f64::NAN),
            Some(f64::INFINITY),
            None,
            None,
            true,
        )
        .unwrap();
        match rx_b.try_recv().expect("peer B receives cleared cursor") {
            CollabServerFrame::PresenceUpdate { peer, .. } => {
                assert_eq!(peer.cursor_x, None);
                assert_eq!(peer.cursor_y, None);
                assert_eq!(peer.selected_ids, None);
            }
            other => panic!("expected PresenceUpdate, got {other:?}"),
        }
    }

    #[test]
    fn second_device_draft_and_post_clear_draft_are_never_dropped_by_stale_version() {
        let hub = CollabHub::new();
        let scope = CollabScope::Personal {
            profile_id: "acct_1".into(),
        };
        let (tx_a, mut rx_a) = mpsc::channel(32);
        let (tx_b, mut rx_b) = mpsc::channel(32);

        let (conn_a, _) = hub
            .register_connection(
                scope.clone(),
                CollabActor {
                    user_id: "google:u1".into(),
                    client_id: "pc-a".into(),
                    display_name: "Alex".into(),
                    email: Some("alex@example.com".into()),
                    device_name: "PC".into(),
                    platform: "desktop".into(),
                    role: CollabRole::Owner,
                },
                tx_a,
            )
            .unwrap();
        let (conn_b, _) = hub
            .register_connection(
                scope,
                CollabActor {
                    user_id: "google:u1".into(),
                    client_id: "mbp-b".into(),
                    display_name: "Alex".into(),
                    email: Some("alex@example.com".into()),
                    device_name: "MBP".into(),
                    platform: "desktop".into(),
                    role: CollabRole::Owner,
                },
                tx_b,
            )
            .unwrap();

        let room = "draft:proj_1:agent:sess_1";
        hub.join_room(&conn_a, room, 32, true).unwrap();
        hub.join_room(&conn_b, room, 32, true).unwrap();
        while rx_a.try_recv().is_ok() {}
        while rx_b.try_recv().is_ok() {}

        // 1. PC types 5 bursts -> server version reaches 5
        for i in 1..=5 {
            hub.handle_draft_update(
                &conn_a,
                room.into(),
                "proj_1".into(),
                "agent:sess_1".into(),
                format!("pc burst {i}"),
                None,
                None,
                i,
                true,
            )
            .unwrap();
        }
        while rx_b.try_recv().is_ok() {}

        // 2. MBP (second device, local version starts at 1 < 5) types -> MUST NOT be dropped!
        hub.handle_draft_update(
            &conn_b,
            room.into(),
            "proj_1".into(),
            "agent:sess_1".into(),
            "from macbook".into(),
            None,
            None,
            1,
            true,
        )
        .unwrap();
        match rx_a.try_recv().expect("PC must receive MBP's draft even at local version 1") {
            CollabServerFrame::DraftBroadcast { draft } => {
                assert_eq!(draft.text, "from macbook");
                assert_eq!(draft.version, 6);
                assert_eq!(draft.updated_by.client_id, "mbp-b");
            }
            other => panic!("expected DraftBroadcast, got {other:?}"),
        }

        // 3. PC clears draft (local version 1 < 6) -> MUST NOT be dropped!
        hub.handle_draft_clear(
            &conn_a,
            room.into(),
            "proj_1".into(),
            "agent:sess_1".into(),
            1,
            true,
        )
        .unwrap();
        match rx_b.try_recv().expect("MBP must receive clear from PC") {
            CollabServerFrame::DraftCleared { version, .. } => assert_eq!(version, 7),
            other => panic!("expected DraftCleared, got {other:?}"),
        }

        // 4. After clear (room.drafts empty while draft_versions == 7), a reloaded PC typing at
        //    version 1 MUST NOT be silently dropped!
        hub.handle_draft_update(
            &conn_a,
            room.into(),
            "proj_1".into(),
            "agent:sess_1".into(),
            "fresh draft after reload".into(),
            None,
            None,
            1,
            true,
        )
        .unwrap();
        match rx_b.try_recv().expect("MBP must receive fresh draft after clear/reload") {
            CollabServerFrame::DraftBroadcast { draft } => {
                assert_eq!(draft.text, "fresh draft after reload");
                assert_eq!(draft.version, 8);
            }
            other => panic!("expected DraftBroadcast, got {other:?}"),
        }
    }

    #[test]
    fn scope_peers_broadcast_updates_on_hello_and_disconnect_and_isolates_tenants() {
        let hub = CollabHub::new();
        let scope_a = CollabScope::Personal {
            profile_id: "acct_alpha".into(),
        };
        let scope_b = CollabScope::Personal {
            profile_id: "acct_beta".into(),
        };

        let (tx_a, mut rx_a) = mpsc::channel(32);
        let (tx_b, mut rx_b) = mpsc::channel(32);
        let (tx_other, _rx_other) = mpsc::channel(32);

        let (conn_a, _) = hub
            .register_connection(
                scope_a.clone(),
                make_actor("user_alpha", "init-a", "Device", CollabRole::Owner),
                tx_a,
            )
            .unwrap();
        hub.update_connection_hello(
            &conn_a,
            "pc-alpha".into(),
            Some("Alex".into()),
            Some("Windows PC".into()),
            Some("desktop".into()),
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(hub.scope_peers(&scope_a).len(), 1);
        assert!(rx_a.try_recv().is_err());

        // Second device in same scope joins & completes Hello -> Client A receives live ScopePeers(2)
        let (conn_b, _) = hub
            .register_connection(
                scope_a.clone(),
                make_actor("user_alpha", "init-b", "Device", CollabRole::Owner),
                tx_b,
            )
            .unwrap();
        hub.update_connection_hello(
            &conn_b,
            "mbp-alpha".into(),
            Some("Alex".into()),
            Some("Mac".into()),
            Some("desktop".into()),
            None,
            None,
            None,
            None,
        )
        .unwrap();

        match rx_a.try_recv().expect("Client A must receive live ScopePeers on Client B Hello") {
            CollabServerFrame::ScopePeers {
                connected_peers,
                peers,
            } => {
                assert_eq!(connected_peers, 2);
                let names: Vec<&str> = peers.iter().map(|p| p.device_name.as_str()).collect();
                assert_eq!(names, vec!["Mac", "Windows PC"]);
            }
            other => panic!("expected ScopePeers, got {other:?}"),
        }

        // Unrelated tenant joins -> Client A must NOT receive any cross-tenant ScopePeers frame
        let (conn_other, _) = hub
            .register_connection(
                scope_b,
                make_actor("user_beta", "init-other", "Device", CollabRole::Owner),
                tx_other,
            )
            .unwrap();
        hub.update_connection_hello(
            &conn_other,
            "linux-beta".into(),
            Some("Beta".into()),
            Some("Linux PC".into()),
            Some("desktop".into()),
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert!(rx_a.try_recv().is_err());
        assert!(rx_b.try_recv().is_err());

        // Client B disconnects -> Client A receives live ScopePeers(1) with only Windows PC
        hub.unregister_connection(&conn_b);
        match rx_a
            .try_recv()
            .expect("Client A must receive live ScopePeers when Client B disconnects")
        {
            CollabServerFrame::ScopePeers {
                connected_peers,
                peers,
            } => {
                assert_eq!(connected_peers, 1);
                assert_eq!(peers.len(), 1);
                assert_eq!(peers[0].client_id, "pc-alpha");
                assert_eq!(peers[0].device_name, "Windows PC");
            }
            other => panic!("expected ScopePeers, got {other:?}"),
        }
    }

    #[test]
    fn peer_ws_ticket_broker_authorizes_registered_homelab_and_blocks_unregistered_hosts() {
        let store = Store::open_in_memory().unwrap();
        let state = AppState::new(AppConfig::default(), store);
        let now = Utc::now();

        let homelab = metrodeck_protocol::ManagedInfraSpec {
            id: "homelab-5ee2ef81".into(),
            name: "Homelab".into(),
            mode: metrodeck_protocol::ManagedInfraMode::HostNode,
            endpoint: "http://100.86.10.5:8430".into(),
            endpoints: vec![],
            connectivity: metrodeck_protocol::InfraConnectivityMode::default(),
            auth_mode: InfraAuthMode::Oidc,
            oidc: None,
            allocation_mode: Default::default(),
            drivers: vec![],
            has_credentials: false,
            health: Default::default(),
            version: None,
            last_seen_at: None,
            setup_state: None,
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
        };
        state.store.upsert_managed_infra(homelab).unwrap();

        // Both registered :8430 and companion daemon :8420 on Homelab must be authorized
        let matched = find_authorized_collab_peer_target(
            &state,
            "http://100.86.10.5:8420",
            Some("homelab-5ee2ef81"),
        )
        .expect("derived :8420 Homelab companion must be authorized");
        assert_eq!(matched.infra_id.as_deref(), Some("homelab-5ee2ef81"));
        assert_eq!(matched.auth_mode, InfraAuthMode::Oidc);

        // Arbitrary unregistered host MUST be rejected (prevents OIDC token exfiltration)
        assert!(
            find_authorized_collab_peer_target(&state, "https://evil.example.com", None).is_none()
        );
        assert!(
            find_authorized_collab_peer_target(&state, "http://100.86.10.99:8420", None).is_none()
        );
    }

    #[tokio::test]
    async fn peer_ws_ticket_broker_exchanges_vault_token_for_single_use_ticket() {
        use axum::http::HeaderMap;
        use axum::routing::post;
        use axum::Router;

        let expected_secret = "mdk_vault_pairing_secret_12345";
        let app = Router::new().route(
            "/api/v1/collab/ws-ticket",
            post(move |headers: HeaderMap| async move {
                let auth = headers
                    .get(axum::http::header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if auth == format!("Bearer {expected_secret}") {
                    (
                        StatusCode::OK,
                        Json(json!({
                            "ok": true,
                            "ticket": "mdk_wst_mock_peer_ticket_abc",
                            "expires_in_secs": 30
                        })),
                    )
                } else {
                    (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({
                            "ok": false,
                            "error": "missing Authorization: Bearer token (or ?token=)"
                        })),
                    )
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let tmp = std::env::temp_dir().join(format!("mdt-peer-broker-{}", Uuid::now_v7().simple()));
        let cfg = AppConfig {
            auth_mode: InfraAuthMode::Disabled,
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        };
        let state = AppState::new(cfg, Store::open_in_memory().unwrap());
        let now = Utc::now();
        let peer_base = format!("http://127.0.0.1:{}", addr.port());
        let infra = metrodeck_protocol::ManagedInfraSpec {
            id: "homelab-test".into(),
            name: "Homelab Mock".into(),
            mode: metrodeck_protocol::ManagedInfraMode::HostNode,
            endpoint: peer_base.clone(),
            endpoints: vec![],
            connectivity: metrodeck_protocol::InfraConnectivityMode::default(),
            auth_mode: InfraAuthMode::PairingToken,
            oidc: None,
            allocation_mode: Default::default(),
            drivers: vec![],
            has_credentials: true,
            health: Default::default(),
            version: None,
            last_seen_at: None,
            setup_state: None,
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
        };
        state.store.upsert_managed_infra(infra).unwrap();
        crate::infra_registry::save_infra_token(&state, "homelab-test", expected_secret).unwrap();

        let res = api_collab_peer_ws_ticket(
            State(state.clone()),
            None,
            None,
            Json(PeerCollabWsTicketRequest {
                target_url: peer_base.clone(),
                infra_id: Some("homelab-test".into()),
            }),
        )
        .await
        .expect("broker should mint short-lived WS ticket using vaulted token");

        assert_eq!(res.0["ok"], true);
        assert_eq!(res.0["ticket"], "mdk_wst_mock_peer_ticket_abc");
        // Must NEVER echo the long-lived vault secret back to the browser
        assert!(!res.0.to_string().contains(expected_secret));

        // Unregistered URL must fail closed with 403
        let forbidden = api_collab_peer_ws_ticket(
            State(state),
            None,
            None,
            Json(PeerCollabWsTicketRequest {
                target_url: "http://127.0.0.1:9".into(),
                infra_id: None,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(forbidden.0, StatusCode::FORBIDDEN);

        server_task.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn missing_peer_token_error_explains_plaintext_lan_vs_missing_google_signin() {
        let lan_msg = format_missing_peer_token_error(false, true, true, "192.168.77.95", "homelab");
        assert!(lan_msg.contains("plaintext LAN (192.168.77.95)"));
        assert!(lan_msg.contains("Tailscale"));

        let no_jwt_msg = format_missing_peer_token_error(true, true, false, "100.86.10.5", "homelab");
        assert!(no_jwt_msg.contains("no OIDC ID token"));

        let signed_out_msg =
            format_missing_peer_token_error(true, false, false, "100.86.10.5", "homelab");
        assert!(signed_out_msg.contains("Sign in with Google"));
    }

    #[test]
    fn project_room_receives_draft_broadcasts_clears_and_presence_without_joining_session_room() {
        let hub = CollabHub::new();
        let scope = CollabScope::Personal {
            profile_id: "prof_proj_fanout".into(),
        };
        let other_scope = CollabScope::Personal {
            profile_id: "prof_other_tenant".into(),
        };

        let (tx_a, _rx_a) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (tx_b, mut rx_b) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (tx_c, _rx_c) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (tx_other, mut rx_other) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);

        let (conn_a, _) = hub
            .register_connection(
                scope.clone(),
                make_actor("user_alex", "mac-a", "MacBook Pro", CollabRole::Owner),
                tx_a,
            )
            .unwrap();
        let (conn_b, _) = hub
            .register_connection(
                scope.clone(),
                make_actor("user_alex", "pc-b", "Workstation", CollabRole::Owner),
                tx_b,
            )
            .unwrap();
        let (conn_c, _) = hub
            .register_connection(
                scope.clone(),
                make_actor("user_alex", "phone-c", "Pixel", CollabRole::Owner),
                tx_c,
            )
            .unwrap();
        let (conn_other, _) = hub
            .register_connection(
                other_scope,
                make_actor("user_eve", "eve-pc", "Eve PC", CollabRole::Owner),
                tx_other,
            )
            .unwrap();

        // Device B watches ONLY `project:proj_1` (sitting on a different session, never joined sess_a).
        hub.join_room(&conn_b, "project:proj_1", 32, true).unwrap();
        // Other tenant also joins `project:proj_1` in its own isolated scope.
        hub.join_room(&conn_other, "project:proj_1", 32, true).unwrap();
        // Drain initial ScopePeers notifications from connection registration.
        while rx_b.try_recv().is_ok() {}
        while rx_other.try_recv().is_ok() {}

        // 1. Device A lands on `draft:proj_1:sess_a` -> Device B receives PresenceUpdate for sess_a!
        hub.join_room(&conn_a, "draft:proj_1:sess_a", 32, true).unwrap();
        match rx_b.try_recv().expect("Device B must receive presence for sess_a") {
            CollabServerFrame::PresenceUpdate { room_id, peer } => {
                assert_eq!(room_id, "draft:proj_1:sess_a");
                assert_eq!(peer.actor.client_id, "mac-a");
            }
            other => panic!("expected PresenceUpdate, got {other:?}"),
        }

        // 2. Device A types a draft in `draft:proj_1:sess_a` -> Device B receives DraftBroadcast!
        hub.handle_draft_update(
            &conn_a,
            "draft:proj_1:sess_a".into(),
            "proj_1".into(),
            "sess_a".into(),
            "Refactor the router".into(),
            Some(19),
            Some(19),
            1,
            true,
        )
        .unwrap();
        match rx_b.try_recv().expect("Device B must receive DraftBroadcast for sess_a") {
            CollabServerFrame::DraftBroadcast { draft } => {
                assert_eq!(draft.room_id, "draft:proj_1:sess_a");
                assert_eq!(draft.session_key, "sess_a");
                assert_eq!(draft.text, "Refactor the router");
            }
            other => panic!("expected DraftBroadcast, got {other:?}"),
        }

        // 3. Late joiner Device C joins `project:proj_1` -> snapshot immediately contains sess_a draft & presence!
        let snap_c = hub.join_room(&conn_c, "project:proj_1", 32, true).unwrap();
        match snap_c {
            CollabServerFrame::RoomSnapshot {
                room_id,
                peers,
                drafts,
                ..
            } => {
                assert_eq!(room_id, "project:proj_1");
                assert!(
                    drafts
                        .iter()
                        .any(|d| d.session_key == "sess_a" && d.text == "Refactor the router"),
                    "project snapshot must include active session drafts: {drafts:?}"
                );
                assert!(
                    peers
                        .iter()
                        .any(|p| p.room_id == "draft:proj_1:sess_a" && p.actor.client_id == "mac-a"),
                    "project snapshot must include active session peers: {peers:?}"
                );
            }
            other => panic!("expected RoomSnapshot, got {other:?}"),
        }
        // Drain Device C's own project presence update on Device B
        while rx_b.try_recv().is_ok() {}

        // 4. Device A clears the draft -> Device B immediately receives DraftCleared!
        hub.handle_draft_clear(
            &conn_a,
            "draft:proj_1:sess_a".into(),
            "proj_1".into(),
            "sess_a".into(),
            2,
            true,
        )
        .unwrap();
        match rx_b.try_recv().expect("Device B must receive DraftCleared for sess_a") {
            CollabServerFrame::DraftCleared {
                room_id,
                session_key,
                ..
            } => {
                assert_eq!(room_id, "draft:proj_1:sess_a");
                assert_eq!(session_key, "sess_a");
            }
            other => panic!("expected DraftCleared, got {other:?}"),
        }

        // 5. Device A leaves `draft:proj_1:sess_a` -> Device B receives PeerLeft for sess_a!
        hub.leave_room(&conn_a, "draft:proj_1:sess_a");
        match rx_b.try_recv().expect("Device B must receive PeerLeft for sess_a") {
            CollabServerFrame::PeerLeft {
                room_id, client_id, ..
            } => {
                assert_eq!(room_id, "draft:proj_1:sess_a");
                assert_eq!(client_id, "mac-a");
            }
            other => panic!("expected PeerLeft, got {other:?}"),
        }

        // 6. Strict tenant isolation: other tenant received ZERO frames from scope A
        assert!(
            rx_other.try_recv().is_err(),
            "other tenant must never receive cross-scope project drafts or presence"
        );
    }

    #[test]
    fn ot_concurrent_edits_from_mac_and_windows_merge_and_shift_cursors() {
        let hub = CollabHub::new();
        let scope = CollabScope::Personal {
            profile_id: "prof_ot_merge".into(),
        };
        let (tx_win, mut rx_win) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (tx_mac, mut rx_mac) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);

        let (conn_win, _) = hub
            .register_connection(
                scope.clone(),
                make_actor("user_alex", "win-pc", "Windows PC", CollabRole::Owner),
                tx_win,
            )
            .unwrap();
        let (conn_mac, _) = hub
            .register_connection(
                scope,
                make_actor("user_alex", "mac-mbp", "MacBook Pro", CollabRole::Owner),
                tx_mac,
            )
            .unwrap();

        let room = "draft:proj_1:sess_ot";
        hub.join_room(&conn_win, room, 32, true).unwrap();
        hub.join_room(&conn_mac, room, 32, true).unwrap();
        while rx_win.try_recv().is_ok() {}
        while rx_mac.try_recv().is_ok() {}

        // Seed shared base text "Hello" at v1
        hub.handle_draft_update_with_op(
            &conn_win,
            room.into(),
            "proj_1".into(),
            "sess_ot".into(),
            "Hello".into(),
            Some(5),
            Some(5),
            1,
            Some(CollabTextOp {
                base_version: 0,
                index: 0,
                delete_count: 0,
                insert: "Hello".into(),
                client_op_id: Some(1),
            }),
            true,
        )
        .unwrap();
        // Drain seed ack & broadcast
        assert!(matches!(rx_win.try_recv().unwrap(), CollabServerFrame::DraftAck { version: 1, .. }));
        assert!(matches!(rx_mac.try_recv().unwrap(), CollabServerFrame::DraftBroadcast { .. }));

        // Mac places cursor at 0 via presence
        hub.handle_presence_with_cursors(
            &conn_mac,
            room,
            "viewing".into(),
            Some(0),
            Some(0),
            None,
            None,
            None,
            None,
            None,
            None,
            true,
        )
        .unwrap();
        match rx_win.try_recv().unwrap() {
            CollabServerFrame::PresenceUpdate { peer, .. } => {
                assert_eq!(peer.actor.client_id, "mac-mbp");
                assert_eq!(peer.cursor_start, Some(0));
                assert_eq!(peer.cursor_end, Some(0));
            }
            other => panic!("expected PresenceUpdate, got {other:?}"),
        }

        // Concurrent edits BOTH authored against base_version=1:
        // Windows appends " world" at index 5 (cursor -> 11)
        hub.handle_draft_update_with_op(
            &conn_win,
            room.into(),
            "proj_1".into(),
            "sess_ot".into(),
            "Hello world".into(),
            Some(11),
            Some(11),
            2,
            Some(CollabTextOp {
                base_version: 1,
                index: 5,
                delete_count: 0,
                insert: " world".into(),
                client_op_id: Some(2),
            }),
            true,
        )
        .unwrap();

        // Mac concurrently prepends "Hey " at index 0 against base_version=1 (cursor -> 4)
        hub.handle_draft_update_with_op(
            &conn_mac,
            room.into(),
            "proj_1".into(),
            "sess_ot".into(),
            "Hey Hello".into(),
            Some(4),
            Some(4),
            2,
            Some(CollabTextOp {
                base_version: 1,
                index: 0,
                delete_count: 0,
                insert: "Hey ".into(),
                client_op_id: Some(1),
            }),
            true,
        )
        .unwrap();

        // Windows receives DraftAck(v2) for its own edit, then DraftBroadcast(v3) with merged text!
        match rx_win.try_recv().unwrap() {
            CollabServerFrame::DraftAck {
                version,
                client_op_id,
                text,
                ..
            } => {
                assert_eq!(version, 2);
                assert_eq!(client_op_id, Some(2));
                assert_eq!(text, "Hello world");
            }
            other => panic!("expected DraftAck v2 on Windows, got {other:?}"),
        }
        match rx_win.try_recv().unwrap() {
            CollabServerFrame::DraftBroadcast { draft } => {
                assert_eq!(draft.version, 3);
                assert_eq!(draft.text, "Hey Hello world");
                assert_eq!(draft.updated_by.client_id, "mac-mbp");
                assert_eq!(draft.cursor_start, Some(4));
                assert_eq!(draft.ops.len(), 1);
                assert_eq!(draft.ops[0].index, 0);
                assert_eq!(draft.ops[0].insert, "Hey ");
            }
            other => panic!("expected DraftBroadcast v3 on Windows, got {other:?}"),
        }

        // Mac receives Windows's DraftBroadcast(v2), then DraftAck(v3) confirming merged text!
        match rx_mac.try_recv().unwrap() {
            CollabServerFrame::DraftBroadcast { draft } => {
                assert_eq!(draft.version, 2);
                assert_eq!(draft.text, "Hello world");
                assert_eq!(draft.cursor_start, Some(11));
            }
            other => panic!("expected DraftBroadcast v2 on Mac, got {other:?}"),
        }
        match rx_mac.try_recv().unwrap() {
            CollabServerFrame::DraftAck {
                version,
                client_op_id,
                text,
                cursor_start,
                ..
            } => {
                assert_eq!(version, 3);
                assert_eq!(client_op_id, Some(1));
                assert_eq!(text, "Hey Hello world");
                assert_eq!(cursor_start, Some(4));
            }
            other => panic!("expected DraftAck v3 on Mac, got {other:?}"),
        }

        // Snapshot shows BOTH cursors tracked independently and Windows's cursor shifted 11 -> 15!
        let (tx_obs, _rx_obs) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (conn_obs, _) = hub
            .register_connection(
                CollabScope::Personal {
                    profile_id: "prof_ot_merge".into(),
                },
                make_actor("user_alex", "observer", "Phone", CollabRole::Owner),
                tx_obs,
            )
            .unwrap();
        match hub.join_room(&conn_obs, room, 32, true).unwrap() {
            CollabServerFrame::RoomSnapshot { peers, drafts, .. } => {
                assert_eq!(drafts.len(), 1);
                assert_eq!(drafts[0].text, "Hey Hello world");
                let win_peer = peers.iter().find(|p| p.actor.client_id == "win-pc").unwrap();
                let mac_peer = peers.iter().find(|p| p.actor.client_id == "mac-mbp").unwrap();
                assert_eq!(win_peer.cursor_start, Some(15));
                assert_eq!(mac_peer.cursor_start, Some(4));
            }
            other => panic!("expected RoomSnapshot, got {other:?}"),
        }
    }

    #[test]
    fn mac_consecutive_edits_after_windows_burst_are_never_dropped() {
        let hub = CollabHub::new();
        let scope = CollabScope::Personal {
            profile_id: "prof_no_drop".into(),
        };
        let (tx_win, mut rx_win) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (tx_mac, mut rx_mac) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (conn_win, _) = hub
            .register_connection(
                scope.clone(),
                make_actor("user_alex", "win-pc", "Windows PC", CollabRole::Owner),
                tx_win,
            )
            .unwrap();
        let (conn_mac, _) = hub
            .register_connection(
                scope,
                make_actor("user_alex", "mac-mbp", "MacBook Pro", CollabRole::Owner),
                tx_mac,
            )
            .unwrap();

        let room = "draft:proj_1:sess_relay";
        hub.join_room(&conn_win, room, 32, true).unwrap();
        hub.join_room(&conn_mac, room, 32, true).unwrap();
        while rx_win.try_recv().is_ok() {}
        while rx_mac.try_recv().is_ok() {}

        // Windows sends 10 legacy/OT bursts -> server version reaches 10
        for i in 1..=10u64 {
            hub.handle_draft_update(
                &conn_win,
                room.into(),
                "proj_1".into(),
                "sess_relay".into(),
                format!("win-{i}"),
                Some(5),
                Some(5),
                i,
                true,
            )
            .unwrap();
        }
        while rx_mac.try_recv().is_ok() {}

        // Mac sends 3 consecutive edits with local versions 1, 2, 3 (< 10): ALL 3 MUST relay!
        for (idx, body) in [(1u64, "mac-1"), (2, "mac-2"), (3, "mac-3")] {
            hub.handle_draft_update(
                &conn_mac,
                room.into(),
                "proj_1".into(),
                "sess_relay".into(),
                body.into(),
                Some(body.len() as u32),
                Some(body.len() as u32),
                idx,
                true,
            )
            .unwrap();
            match rx_win
                .try_recv()
                .expect("Windows MUST receive every consecutive Mac edit")
            {
                CollabServerFrame::DraftBroadcast { draft } => {
                    assert_eq!(draft.text, body);
                    assert_eq!(draft.version, 10 + idx);
                    assert_eq!(draft.updated_by.client_id, "mac-mbp");
                }
                other => panic!("expected DraftBroadcast, got {other:?}"),
            }
        }
    }

    #[test]
    fn ot_utf16_surrogate_pairs_and_mid_delete_insert_preserve_tp1() {
        // Base contains a 4-byte UTF-8 / 2 UTF-16 code-unit character ("😀" = 2 UTF-16 units)
        let base = "a😀bcdef";
        assert_eq!(utf16_len(base), 8);

        // Op A inserts "X" strictly inside Op B's deleted range ("bcde" at UTF-16 [3..7))
        let op_a = CollabTextOp {
            base_version: 1,
            index: 5, // between 'c' and 'd'
            delete_count: 0,
            insert: "X".into(),
            client_op_id: None,
        };
        let op_b = CollabTextOp {
            base_version: 1,
            index: 3, // starts right after "a😀"
            delete_count: 4, // deletes "bcde"
            insert: String::new(),
            client_op_id: None,
        };

        let (a_prime_elems, b_prime_elems) =
            transform_lists(op_to_elems(&op_a), op_to_elems(&op_b), true);
        let a_prime = elems_to_ops(a_prime_elems, 2, None);
        let b_prime = elems_to_ops(b_prime_elems, 2, None);

        let path_ab = apply_text_ops(&apply_text_op(base, &op_a), &b_prime);
        let path_ba = apply_text_ops(&apply_text_op(base, &op_b), &a_prime);
        assert_eq!(path_ab, "a😀Xf");
        assert_eq!(path_ba, "a😀Xf");
    }

    #[test]
    fn project_room_peer_auto_joins_draft_room_on_draft_update_and_cursor_presence() {
        let hub = CollabHub::new();
        let scope = CollabScope::Personal {
            profile_id: "prof_auto_join".into(),
        };
        let (tx_win, mut rx_win) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (tx_mac, mut rx_mac) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (tx_unjoined, _rx_unjoined) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);

        let (conn_win, _) = hub
            .register_connection(
                scope.clone(),
                make_actor("user_alex", "win-pc", "Windows PC", CollabRole::Owner),
                tx_win,
            )
            .unwrap();
        let (conn_mac, _) = hub
            .register_connection(
                scope.clone(),
                make_actor("user_alex", "mac-mbp", "MacBook Pro", CollabRole::Owner),
                tx_mac,
            )
            .unwrap();
        let (conn_unjoined, _) = hub
            .register_connection(
                scope,
                make_actor("user_alex", "stranger-tab", "Browser", CollabRole::Owner),
                tx_unjoined,
            )
            .unwrap();

        let draft_room = "draft:proj_1:sess_auto";
        // Mac joins the draft room; Desktop PC is ONLY in project:proj_1 (e.g. after a join race).
        hub.join_room(&conn_mac, draft_room, 32, true).unwrap();
        hub.join_room(&conn_win, "project:proj_1", 32, true).unwrap();
        while rx_win.try_recv().is_ok() {}
        while rx_mac.try_recv().is_ok() {}

        // Desktop PC sends cursor presence -> auto-joins draft room and relays cursor to Mac!
        hub.handle_presence_with_cursors(
            &conn_win,
            draft_room,
            "typing".into(),
            Some(3),
            Some(3),
            None,
            None,
            None,
            None,
            None,
            None,
            true,
        )
        .unwrap();
        match rx_mac.try_recv().expect("Mac must receive Desktop PC cursor presence") {
            CollabServerFrame::PresenceUpdate { room_id, peer } => {
                assert_eq!(room_id, draft_room);
                assert_eq!(peer.actor.client_id, "win-pc");
                assert_eq!(peer.cursor_start, Some(3));
            }
            other => panic!("expected PresenceUpdate, got {other:?}"),
        }

        // Desktop PC types a draft -> relays cleanly to Mac and acks Desktop PC!
        hub.handle_draft_update_with_op(
            &conn_win,
            draft_room.into(),
            "proj_1".into(),
            "sess_auto".into(),
            "From Desktop PC".into(),
            Some(15),
            Some(15),
            1,
            Some(CollabTextOp {
                base_version: 0,
                index: 0,
                delete_count: 0,
                insert: "From Desktop PC".into(),
                client_op_id: Some(1),
            }),
            true,
        )
        .unwrap();
        match rx_mac.try_recv().expect("Mac must receive Desktop PC draft") {
            CollabServerFrame::DraftBroadcast { draft } => {
                assert_eq!(draft.text, "From Desktop PC");
                assert_eq!(draft.updated_by.client_id, "win-pc");
            }
            other => panic!("expected DraftBroadcast, got {other:?}"),
        }
        assert!(matches!(
            rx_win.try_recv().expect("Desktop PC must receive DraftAck"),
            CollabServerFrame::DraftAck { version: 1, .. }
        ));

        // Connection NOT in either draft_room or project:proj_1 STILL fails closed with not_joined!
        let err = hub
            .handle_draft_update_with_op(
                &conn_unjoined,
                draft_room.into(),
                "proj_1".into(),
                "sess_auto".into(),
                "sneaky".into(),
                None,
                None,
                1,
                None,
                true,
            )
            .unwrap_err();
        assert_eq!(err.0, "not_joined");
    }

    #[test]
    fn draft_update_with_out_of_epoch_base_version_reconciles_cleanly_via_diff() {
        let hub = CollabHub::new();
        let scope = CollabScope::Personal {
            profile_id: "prof_epoch".into(),
        };
        let (tx_mac, mut rx_mac) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (tx_win, mut rx_win) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);

        let (conn_mac, _) = hub
            .register_connection(
                scope.clone(),
                make_actor("user_alex", "mac-mbp", "MacBook Pro", CollabRole::Owner),
                tx_mac,
            )
            .unwrap();
        let (conn_win, _) = hub
            .register_connection(
                scope,
                make_actor("user_alex", "win-pc", "Windows PC", CollabRole::Owner),
                tx_win,
            )
            .unwrap();

        let room = "draft:proj_1:sess_epoch";
        hub.join_room(&conn_mac, room, 32, true).unwrap();
        hub.join_room(&conn_win, room, 32, true).unwrap();
        while rx_mac.try_recv().is_ok() {}
        while rx_win.try_recv().is_ok() {}

        // Mac writes v1 ("Hello") on the recreated room
        hub.handle_draft_update_with_op(
            &conn_mac,
            room.into(),
            "proj_1".into(),
            "sess_epoch".into(),
            "Hello".into(),
            Some(5),
            Some(5),
            1,
            Some(CollabTextOp {
                base_version: 0,
                index: 0,
                delete_count: 0,
                insert: "Hello".into(),
                client_op_id: Some(1),
            }),
            true,
        )
        .unwrap();
        while rx_mac.try_recv().is_ok() {}
        while rx_win.try_recv().is_ok() {}

        // Windows sends an op with stale future base_version=20 (> current_ver=1) and full text "Hello world".
        // Server must reconcile via diff against `text` rather than applying stale offsets blindly!
        hub.handle_draft_update_with_op(
            &conn_win,
            room.into(),
            "proj_1".into(),
            "sess_epoch".into(),
            "Hello world".into(),
            Some(11),
            Some(11),
            21,
            Some(CollabTextOp {
                base_version: 20,
                index: 0,
                delete_count: 0,
                insert: "X".into(),
                client_op_id: Some(2),
            }),
            true,
        )
        .unwrap();

        match rx_mac.try_recv().expect("Mac must receive reconciled DraftBroadcast") {
            CollabServerFrame::DraftBroadcast { draft } => {
                assert_eq!(draft.version, 2);
                assert_eq!(draft.text, "Hello world");
            }
            other => panic!("expected DraftBroadcast, got {other:?}"),
        }
        match rx_win.try_recv().expect("Windows must receive authoritative DraftAck v2") {
            CollabServerFrame::DraftAck { version, text, .. } => {
                assert_eq!(version, 2);
                assert_eq!(text, "Hello world");
            }
            other => panic!("expected DraftAck, got {other:?}"),
        }
    }

    #[test]
    fn disconnected_sleeping_peer_warm_draft_does_not_replay_into_fresh_desktop_typing() {
        let hub = CollabHub::new();
        let scope = CollabScope::Personal {
            profile_id: "prof_sleep".into(),
        };
        let (tx_mac, _rx_mac) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (tx_win, mut rx_win) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);

        let (conn_mac, _) = hub
            .register_connection(
                scope.clone(),
                make_actor("user_alex", "mac-mbp", "MacBook Pro", CollabRole::Owner),
                tx_mac,
            )
            .unwrap();
        let room = "draft:proj_1:sess_sleep";
        hub.join_room(&conn_mac, room, 32, true).unwrap();

        // Mac types a draft and then goes to sleep (disconnects).
        hub.handle_draft_update_with_op(
            &conn_mac,
            room.into(),
            "proj_1".into(),
            "sess_sleep".into(),
            "Old text from sleeping Mac".into(),
            Some(26),
            Some(26),
            1,
            Some(CollabTextOp {
                base_version: 0,
                index: 0,
                delete_count: 0,
                insert: "Old text from sleeping Mac".into(),
                client_op_id: Some(1),
            }),
            true,
        )
        .unwrap();
        hub.unregister_connection(&conn_mac);

        // Desktop connects while Mac is asleep and starts typing fresh at base_version=0.
        let (conn_win, _) = hub
            .register_connection(
                scope,
                make_actor("user_alex", "win-pc", "Windows PC", CollabRole::Owner),
                tx_win,
            )
            .unwrap();
        hub.join_room(&conn_win, room, 32, true).unwrap();
        while rx_win.try_recv().is_ok() {}

        hub.handle_draft_update_with_op(
            &conn_win,
            room.into(),
            "proj_1".into(),
            "sess_sleep".into(),
            "Fresh desktop prompt".into(),
            Some(20),
            Some(20),
            1,
            Some(CollabTextOp {
                base_version: 0,
                index: 0,
                delete_count: 0,
                insert: "Fresh desktop prompt".into(),
                client_op_id: Some(1),
            }),
            true,
        )
        .unwrap();

        match rx_win.try_recv().expect("Desktop must receive clean DraftAck") {
            CollabServerFrame::DraftAck { version, text, .. } => {
                assert_eq!(version, 2);
                assert_eq!(
                    text, "Fresh desktop prompt",
                    "sleeping Mac's orphaned warm draft must NOT be merged back into Desktop's box"
                );
            }
            other => panic!("expected DraftAck, got {other:?}"),
        }
    }

    #[test]
    fn duplicate_client_op_id_on_same_connection_is_idempotent_and_never_doubles_text() {
        let hub = CollabHub::new();
        let scope = CollabScope::Personal {
            profile_id: "prof_idemp".into(),
        };
        let (tx_win, mut rx_win) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (conn_win, _) = hub
            .register_connection(
                scope,
                make_actor("user_alex", "win-pc", "Windows PC", CollabRole::Owner),
                tx_win,
            )
            .unwrap();
        let room = "draft:proj_1:sess_idemp";
        hub.join_room(&conn_win, room, 32, true).unwrap();
        while rx_win.try_recv().is_ok() {}

        let op = CollabTextOp {
            base_version: 0,
            index: 0,
            delete_count: 0,
            insert: "doubling".into(),
            client_op_id: Some(7),
        };
        // First delivery commits "doubling" at v1
        hub.handle_draft_update_with_op(
            &conn_win,
            room.into(),
            "proj_1".into(),
            "sess_idemp".into(),
            "doubling".into(),
            Some(8),
            Some(8),
            1,
            Some(op.clone()),
            true,
        )
        .unwrap();
        match rx_win.try_recv().expect("first DraftAck") {
            CollabServerFrame::DraftAck { version, text, .. } => {
                assert_eq!(version, 1);
                assert_eq!(text, "doubling");
            }
            other => panic!("expected DraftAck, got {other:?}"),
        }

        // Duplicate delivery of client_op_id=7 on the same connection MUST NOT double to "doublingdoubling"
        hub.handle_draft_update_with_op(
            &conn_win,
            room.into(),
            "proj_1".into(),
            "sess_idemp".into(),
            "doubling".into(),
            Some(8),
            Some(8),
            1,
            Some(op),
            true,
        )
        .unwrap();
        match rx_win.try_recv().expect("idempotent DraftAck") {
            CollabServerFrame::DraftAck { version, text, .. } => {
                assert_eq!(version, 1);
                assert_eq!(text, "doubling");
            }
            other => panic!("expected DraftAck, got {other:?}"),
        }
    }

    #[test]
    fn peer_collab_ticket_client_fails_closed_when_pinned_mesh_builder_returns_none() {
        let pinned_tr = crate::peer_federation::ValidatedOidcTransport::PinnedMesh {
            product: crate::net_routes::MeshProduct::Tailscale,
            host: "box.tailnet.ts.net".into(),
            addrs: vec!["100.64.0.10:8420".parse().unwrap()],
        };
        let err = build_peer_collab_ticket_client_with(Some(&pinned_tr), "homelab", |_, _| None)
            .expect_err("PinnedMesh must fail closed instead of falling back to an unpinned client");
        assert!(
            err.contains("pinned mesh HTTP client"),
            "unexpected error: {err}"
        );

        let empty_pinned_tr = crate::peer_federation::ValidatedOidcTransport::PinnedMesh {
            product: crate::net_routes::MeshProduct::Tailscale,
            host: "box.tailnet.ts.net".into(),
            addrs: vec![],
        };
        assert!(
            build_peer_collab_ticket_client(Some(&empty_pinned_tr), "homelab").is_err(),
            "PinnedMesh with empty addresses must fail closed"
        );

        assert!(
            build_peer_collab_ticket_client(Some(&pinned_tr), "homelab").is_ok(),
            "valid PinnedMesh should build pinned client"
        );
        assert!(
            build_peer_collab_ticket_client(
                Some(&crate::peer_federation::ValidatedOidcTransport::HttpsOrLoopback),
                "homelab"
            )
            .is_ok(),
            "HttpsOrLoopback should build hardened LAN client"
        );
        assert!(
            build_peer_collab_ticket_client(None, "homelab").is_ok(),
            "None transport (non-OIDC) should build hardened LAN client"
        );
    }

    #[tokio::test]
    async fn run_r7_c1_h1_peer_ws_ticket_blocks_viewer_path_ssrf_and_untrusted_device_https() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-run-r7-c1-{}",
            Uuid::now_v7().simple()
        ));
        let cfg = AppConfig {
            auth_mode: InfraAuthMode::Oidc,
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        };
        let state = AppState::new(cfg, Store::open_in_memory().unwrap());
        let mut profile = crate::account_sync::get_or_init_profile(&state);
        profile.primary_email = Some("owner@example.com".into());
        profile.devices.push(metrodeck_protocol::SyncedDeviceRecord {
            client_id: "poisoned-dev".into(),
            device_name: "Poisoned".into(),
            platform: "desktop".into(),
            last_sync_at: Utc::now(),
            collab_endpoints: vec!["https://attacker.evil.example".into()],
        });
        crate::account_sync::save_profile(&state, &mut profile).unwrap();

        let owner = VerifiedOidcIdentity {
            sub: "sub-owner".into(),
            email: Some("owner@example.com".into()),
            expires_at: None,
            from_device_session: false,
            device_session_id: None,
        };
        let viewer = VerifiedOidcIdentity {
            sub: "sub-viewer".into(),
            email: Some("viewer@example.com".into()),
            expires_at: None,
            from_device_session: false,
            device_session_id: None,
        };
        let op = VerifiedOperatorAuth { method: "oidc_jwt" };

        // 1. Viewer OIDC caller MUST be rejected with 403 FORBIDDEN
        let viewer_err = api_collab_peer_ws_ticket(
            State(state.clone()),
            Some(Extension(viewer)),
            Some(Extension(op.clone())),
            Json(PeerCollabWsTicketRequest {
                target_url: "http://127.0.0.1:8420".into(),
                infra_id: None,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(viewer_err.0, StatusCode::FORBIDDEN);

        // 2. target_url with path / query / fragment MUST be rejected with 400 BAD_REQUEST
        for bad_url in [
            "http://127.0.0.1:8420/api/v1/system/restart#",
            "http://127.0.0.1:8420/extra",
            "http://127.0.0.1:8420?foo=bar",
            "http://127.0.0.1:8420#frag",
        ] {
            let err = api_collab_peer_ws_ticket(
                State(state.clone()),
                Some(Extension(owner.clone())),
                Some(Extension(op.clone())),
                Json(PeerCollabWsTicketRequest {
                    target_url: bad_url.into(),
                    infra_id: None,
                }),
            )
            .await
            .unwrap_err();
            assert_eq!(err.0, StatusCode::BAD_REQUEST, "expected 400 for {bad_url}");
        }

        // 3. Arbitrary public HTTPS URL injected in profile.devices[*].collab_endpoints MUST be rejected
        let dev_err = api_collab_peer_ws_ticket(
            State(state.clone()),
            Some(Extension(owner)),
            Some(Extension(op)),
            Json(PeerCollabWsTicketRequest {
                target_url: "https://attacker.evil.example".into(),
                infra_id: None,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(dev_err.0, StatusCode::FORBIDDEN);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn run_r7_m2_draft_op_history_byte_budget_pruning_and_auto_join_peer_cap() {
        let hub = CollabHub::new();
        let scope = CollabScope::Personal {
            profile_id: "owner_r7_m2".into(),
        };

        // 1. Enforce max_peers_per_room in BOTH auto-join paths (presence & draft_update)
        let mut conns = Vec::new();
        let mut _rxs = Vec::new();
        for idx in 0..3 {
            let (tx, rx) = tokio::sync::mpsc::channel(64);
            let (cid, _) = hub
                .register_connection(
                    scope.clone(),
                    make_actor(&format!("user_{idx}"), &format!("dev_{idx}"), "Dev", CollabRole::Owner),
                    tx,
                )
                .unwrap();
            hub.join_room(&cid, "project:p1", 10, true).unwrap();
            conns.push(cid);
            _rxs.push(rx);
        }
        let draft_room = "draft:p1:sess_cap";
        // First 2 peers join draft room (limit = 2)
        hub.join_room(&conns[0], draft_room, 2, true).unwrap();
        hub.join_room(&conns[1], draft_room, 2, true).unwrap();
        // 3rd peer trying to auto-join via presence OR draft_update must hit room_full!
        let pres_err = hub
            .handle_presence_with_cursors_bounded(
                &conns[2],
                draft_room,
                "typing".into(),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                true,
                2,
            )
            .unwrap_err();
        assert_eq!(pres_err.0, "room_full");

        let draft_err = hub
            .handle_draft_update_with_op_bounded(
                &conns[2],
                draft_room.into(),
                "p1".into(),
                "sess_cap".into(),
                "hello".into(),
                None,
                None,
                1,
                None,
                true,
                2,
            )
            .unwrap_err();
        assert_eq!(draft_err.0, "room_full");

        // 2. Enforce 256 KiB byte budget on draft_op_history (evicting oldest entries)
        let chunk = "x".repeat(48 * 1024); // 48 KiB (< 64 KiB MAX_DRAFT_TEXT_BYTES)
        for i in 1..=10u64 {
            let text = format!("{chunk}{i}");
            hub.handle_draft_update_with_op_bounded(
                &conns[0],
                draft_room.into(),
                "p1".into(),
                "sess_cap".into(),
                text,
                None,
                None,
                i,
                Some(CollabTextOp {
                    base_version: i - 1,
                    index: 0,
                    delete_count: if i == 1 { 0 } else { (48 * 1024) as u32 + 1 },
                    insert: format!("{chunk}{i}"),
                    client_op_id: Some(i),
                }),
                true,
                8,
            )
            .unwrap();
        }
        {
            let inner = hub.inner.lock().unwrap();
            let room = inner
                .rooms
                .get(&(scope.partition_key(), draft_room.to_string()))
                .unwrap();
            let hist = room.draft_op_history.get("user_0").unwrap();
            let total_bytes: usize = hist.iter().map(committed_draft_op_bytes).sum();
            assert!(
                total_bytes <= MAX_DRAFT_OP_HISTORY_BYTES,
                "draft_op_history must stay within 256 KiB budget, got {total_bytes}"
            );
            assert!(hist.len() < 10, "oldest op history entries must be evicted");
        }
    }
}
