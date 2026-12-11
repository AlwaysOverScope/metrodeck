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

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Extension, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use metrodeck_protocol::{
    CollabActor, CollabClientFrame, CollabConfig, CollabDraftState, CollabNoteLiveState,
    CollabPresenceEntry, CollabRole, CollabScope, CollabServerFrame, CollabStatusResponse,
    UpdateCollabConfigRequest,
};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::auth::VerifiedOidcIdentity;
use crate::state::AppState;

const COLLAB_CONFIG_KEY: &str = "collab_ws_config";
const MAX_ACTIVE_ROOMS: usize = 256;
const MAX_JOINED_ROOMS_PER_CONN: usize = 32;
const MAX_ROOM_ID_LEN: usize = 256;
const MAX_TEXT_FIELD_LEN: usize = 128;
const STALE_ROOM_DRAFT_TTL: Duration = Duration::from_secs(15 * 60);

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
        validate_room_id(room_id)?;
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
        validate_room_id(room_id)?;
        if !actor.role.can_write() {
            return Err("read-only viewer role cannot edit notes");
        }
        Ok(())
    }
}

pub struct DefaultCollabAuthorizer;
impl CollabAuthorizer for DefaultCollabAuthorizer {}

pub fn validate_room_id(room_id: &str) -> Result<(), &'static str> {
    let trimmed = room_id.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_ROOM_ID_LEN {
        return Err("invalid room_id length");
    }
    if !(trimmed.starts_with("draft:")
        || trimmed.starts_with("note:")
        || trimmed.starts_with("project:"))
    {
        return Err("room_id must start with draft:, note:, or project:");
    }
    if trimmed.contains("..")
        || trimmed.contains('\0')
        || trimmed.contains('\r')
        || trimmed.contains('\n')
    {
        return Err("room_id contains forbidden sequence");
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

fn validate_collab_relay_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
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
    let host_lc = host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    if host_lc == "169.254.169.254" || host_lc == "metadata.google.internal" || host_lc == "fd00:ec2::254" {
        return Err("relay_url cannot target cloud metadata hosts".into());
    }
    if let Ok(ip) = host_lc.parse::<std::net::Ipv4Addr>() {
        if crate::net_security::is_metadata_or_special_v4(ip) && !ip.is_loopback() {
            return Err("relay_url targets a blocked IP address".into());
        }
    }
    Ok(trimmed.to_string())
}

#[derive(Debug, Clone)]
struct ConnectedPeer {
    scope: CollabScope,
    actor: CollabActor,
    tx: mpsc::UnboundedSender<CollabServerFrame>,
    rooms: HashSet<String>,
}

#[derive(Debug)]
struct RoomState {
    /// Connected peers currently joined in this room (`conn_id -> presence`).
    peers: HashMap<String, CollabPresenceEntry>,
    /// Per-user draft slots (`user_id -> latest draft`). Same-user devices share a slot and
    /// mirror live; different users in an org keep independent slots for non-destructive previews.
    drafts: HashMap<String, CollabDraftState>,
    /// Latest ephemeral live note buffer / cursor overlay.
    note: Option<CollabNoteLiveState>,
    last_activity: Instant,
}

impl RoomState {
    fn new() -> Self {
        Self {
            peers: HashMap::new(),
            drafts: HashMap::new(),
            note: None,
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
}

impl Default for CollabHub {
    fn default() -> Self {
        Self::new()
    }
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
        }
    }

    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    pub fn register_connection(
        &self,
        scope: CollabScope,
        actor: CollabActor,
        tx: mpsc::UnboundedSender<CollabServerFrame>,
    ) -> (String, usize) {
        let conn_id = format!("conn_{}", Uuid::now_v7().simple());
        let mut inner = self.inner.lock().unwrap();
        let scope_key = scope.partition_key();
        inner.connections.insert(
            conn_id.clone(),
            ConnectedPeer {
                scope,
                actor,
                tx,
                rooms: HashSet::new(),
            },
        );
        let peer_count = inner
            .connections
            .values()
            .filter(|c| c.scope.partition_key() == scope_key)
            .count();
        (conn_id, peer_count)
    }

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
    ) -> Result<(CollabScope, CollabActor, usize), (&'static str, String)> {
        let mut inner = self.inner.lock().unwrap();
        let Some(conn) = inner.connections.get_mut(conn_id) else {
            return Err(("not_connected", "connection not registered".into()));
        };

        if let Some(required_org) = enforce_org_id.filter(|s| !s.trim().is_empty()) {
            if let Some(req_org) = requested_org_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                if req_org != required_org {
                    return Err((
                        "org_mismatch",
                        format!("requested org '{req_org}' does not match daemon org '{required_org}'"),
                    ));
                }
            }
            if let Some(ws) = requested_workspace_id
                .as_deref()
                .map(|s| sanitize_short(s, ""))
                .filter(|s| !s.is_empty())
            {
                if conn.rooms.is_empty() {
                    conn.scope = CollabScope::Org {
                        org_id: required_org.to_string(),
                        workspace_id: Some(ws),
                    };
                }
            }
        }

        conn.actor.client_id = sanitize_short(&client_id, &conn.actor.client_id);
        if let Some(dn) = display_name.as_deref().filter(|s| !s.trim().is_empty()) {
            conn.actor.display_name = sanitize_short(dn, &conn.actor.display_name);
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

        let scope = conn.scope.clone();
        let actor = conn.actor.clone();
        let scope_key = scope.partition_key();
        let peer_count = inner
            .connections
            .values()
            .filter(|c| c.scope.partition_key() == scope_key)
            .count();
        Ok((scope, actor, peer_count))
    }

    pub fn join_room(
        &self,
        conn_id: &str,
        room_id: &str,
        max_peers_per_room: usize,
        allow_presence: bool,
    ) -> Result<CollabServerFrame, (&'static str, String)> {
        let mut inner = self.inner.lock().unwrap();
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
            return Err(("room_limit", "maximum concurrent rooms per connection reached".into()));
        }

        let key = (scope.partition_key(), room_id.to_string());
        if !inner.rooms.contains_key(&key) && inner.rooms.len() >= MAX_ACTIVE_ROOMS {
            return Err(("hub_full", "maximum active collaboration rooms reached".into()));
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
            cursor_line: None,
            cursor_col: None,
            last_seen_at: Utc::now(),
        };
        room.peers.insert(conn_id.to_string(), presence.clone());
        room.last_activity = Instant::now();

        let snapshot = CollabServerFrame::RoomSnapshot {
            room_id: room_id.to_string(),
            peers: room.peers.values().cloned().collect(),
            drafts: room.drafts.values().cloned().collect(),
            note: room.note.clone(),
        };
        let recipient_ids: Vec<String> = room
            .peers
            .keys()
            .filter(|id| id.as_str() != conn_id)
            .cloned()
            .collect();

        if let Some(c) = inner.connections.get_mut(conn_id) {
            c.rooms.insert(room_id.to_string());
        }

        if allow_presence {
            let update_frame = CollabServerFrame::PresenceUpdate {
                room_id: room_id.to_string(),
                peer: presence,
            };
            for rid in recipient_ids {
                if let Some(peer_conn) = inner.connections.get(&rid) {
                    let _ = peer_conn.tx.send(update_frame.clone());
                }
            }
        }

        Ok(snapshot)
    }

    pub fn leave_room(&self, conn_id: &str, room_id: &str) {
        let mut inner = self.inner.lock().unwrap();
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

        let key = (scope_key, room_id.to_string());
        let recipients: Vec<String> = if let Some(room) = inner.rooms.get_mut(&key) {
            room.peers.remove(conn_id);
            room.last_activity = Instant::now();
            room.peers.keys().cloned().collect()
        } else {
            Vec::new()
        };

        let left_frame = CollabServerFrame::PeerLeft {
            room_id: room_id.to_string(),
            client_id,
            user_id,
        };
        for rid in recipients {
            if let Some(peer_conn) = inner.connections.get(&rid) {
                let _ = peer_conn.tx.send(left_frame.clone());
            }
        }
        prune_stale_rooms(&mut inner);
    }

    pub fn unregister_connection(&self, conn_id: &str) {
        let mut inner = self.inner.lock().unwrap();
        let Some(conn) = inner.connections.remove(conn_id) else {
            return;
        };
        let scope_key = conn.scope.partition_key();
        for room_id in conn.rooms {
            let key = (scope_key.clone(), room_id.clone());
            let recipients: Vec<String> = if let Some(room) = inner.rooms.get_mut(&key) {
                room.peers.remove(conn_id);
                room.last_activity = Instant::now();
                room.peers.keys().cloned().collect()
            } else {
                Vec::new()
            };
            let left_frame = CollabServerFrame::PeerLeft {
                room_id,
                client_id: conn.actor.client_id.clone(),
                user_id: conn.actor.user_id.clone(),
            };
            for rid in recipients {
                if let Some(peer_conn) = inner.connections.get(&rid) {
                    let _ = peer_conn.tx.send(left_frame.clone());
                }
            }
        }
        prune_stale_rooms(&mut inner);
    }

    pub fn handle_presence(
        &self,
        conn_id: &str,
        room_id: &str,
        activity: String,
        cursor_line: Option<u32>,
        cursor_col: Option<u32>,
        allow_presence: bool,
    ) -> Result<(), (&'static str, String)> {
        if !allow_presence {
            return Ok(());
        }
        let mut inner = self.inner.lock().unwrap();
        let (scope_key, actor) = match inner.connections.get(conn_id) {
            Some(c) if c.rooms.contains(room_id) => (c.scope.partition_key(), c.actor.clone()),
            Some(_) => return Err(("not_joined", "join the room before sending presence".into())),
            None => return Err(("not_connected", "connection not registered".into())),
        };
        let key = (scope_key, room_id.to_string());
        let entry = CollabPresenceEntry {
            actor,
            room_id: room_id.to_string(),
            activity: sanitize_short(&activity, "viewing"),
            cursor_line,
            cursor_col,
            last_seen_at: Utc::now(),
        };
        let recipients: Vec<String> = if let Some(room) = inner.rooms.get_mut(&key) {
            room.peers.insert(conn_id.to_string(), entry.clone());
            room.last_activity = Instant::now();
            room.peers
                .keys()
                .filter(|id| id.as_str() != conn_id)
                .cloned()
                .collect()
        } else {
            return Ok(());
        };
        let frame = CollabServerFrame::PresenceUpdate {
            room_id: room_id.to_string(),
            peer: entry,
        };
        for rid in recipients {
            if let Some(peer_conn) = inner.connections.get(&rid) {
                let _ = peer_conn.tx.send(frame.clone());
            }
        }
        Ok(())
    }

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
        if !allow_draft_sync {
            return Err(("disabled", "live draft sync is disabled on this daemon".into()));
        }
        let mut inner = self.inner.lock().unwrap();
        let (scope, actor) = match inner.connections.get(conn_id) {
            Some(c) if c.rooms.contains(&room_id) => (c.scope.clone(), c.actor.clone()),
            Some(_) => return Err(("not_joined", "join the draft room before updating".into())),
            None => return Err(("not_connected", "connection not registered".into())),
        };
        if let Err(msg) = self.authorizer.can_write_draft(&scope, &actor, &room_id) {
            return Err(("forbidden", msg.to_string()));
        }

        let key = (scope.partition_key(), room_id.clone());
        let Some(room) = inner.rooms.get_mut(&key) else {
            return Ok(());
        };

        // Lamport ordering: reject strictly older revisions for the same user slot
        let next_version = match room.drafts.get(&actor.user_id) {
            Some(existing) if version < existing.version => return Ok(()),
            Some(existing) if version == existing.version => existing.version.saturating_add(1),
            _ => version.max(1),
        };

        let draft = CollabDraftState {
            room_id: room_id.clone(),
            project_id,
            session_key,
            text,
            cursor_start,
            cursor_end,
            version: next_version,
            updated_by: actor.clone(),
            updated_at: Utc::now(),
        };
        if draft.text.is_empty() {
            room.drafts.remove(&actor.user_id);
        } else {
            room.drafts.insert(actor.user_id.clone(), draft.clone());
        }
        if let Some(p) = room.peers.get_mut(conn_id) {
            p.activity = if draft.text.is_empty() {
                "viewing".into()
            } else {
                "typing".into()
            };
            p.last_seen_at = Utc::now();
        }
        room.last_activity = Instant::now();

        let recipients: Vec<String> = room
            .peers
            .keys()
            .filter(|id| id.as_str() != conn_id)
            .cloned()
            .collect();
        let frame = CollabServerFrame::DraftBroadcast { draft };
        for rid in recipients {
            if let Some(peer_conn) = inner.connections.get(&rid) {
                let _ = peer_conn.tx.send(frame.clone());
            }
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
        let mut inner = self.inner.lock().unwrap();
        let (scope, actor) = match inner.connections.get(conn_id) {
            Some(c) if c.rooms.contains(&room_id) => (c.scope.clone(), c.actor.clone()),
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
        let next_version = room
            .drafts
            .remove(&actor.user_id)
            .map(|d| d.version.max(version).saturating_add(1))
            .unwrap_or_else(|| version.max(1));
        if let Some(p) = room.peers.get_mut(conn_id) {
            p.activity = "viewing".into();
            p.last_seen_at = Utc::now();
        }
        room.last_activity = Instant::now();

        let recipients: Vec<String> = room
            .peers
            .keys()
            .filter(|id| id.as_str() != conn_id)
            .cloned()
            .collect();
        let frame = CollabServerFrame::DraftCleared {
            room_id,
            project_id,
            session_key,
            version: next_version,
            cleared_by: actor,
        };
        for rid in recipients {
            if let Some(peer_conn) = inner.connections.get(&rid) {
                let _ = peer_conn.tx.send(frame.clone());
            }
        }
        Ok(())
    }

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
            return Err(("disabled", "live note sync is disabled on this daemon".into()));
        }
        let mut inner = self.inner.lock().unwrap();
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
        let next_rev = match room.note.as_ref() {
            Some(existing) if revision < existing.revision => return Ok(()),
            Some(existing) if revision == existing.revision => existing.revision.saturating_add(1),
            _ => revision.max(1),
        };

        let note = CollabNoteLiveState {
            room_id: room_id.clone(),
            project_id,
            rel_path,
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
        let frame = CollabServerFrame::NoteLiveBroadcast { note };
        for rid in recipients {
            if let Some(peer_conn) = inner.connections.get(&rid) {
                let _ = peer_conn.tx.send(frame.clone());
            }
        }
        Ok(())
    }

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
        let mut inner = self.inner.lock().unwrap();
        let (scope, actor) = match inner.connections.get(conn_id) {
            Some(c) if c.rooms.contains(&room_id) => (c.scope.clone(), c.actor.clone()),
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
        let frame = CollabServerFrame::NotePersistedBroadcast {
            room_id,
            project_id,
            rel_path,
            persisted_version,
            content_hash,
            saved_by: actor,
        };
        for rid in recipients {
            if let Some(peer_conn) = inner.connections.get(&rid) {
                let _ = peer_conn.tx.send(frame.clone());
            }
        }
        Ok(())
    }

    pub fn status_snapshot(&self, scope: &CollabScope) -> (usize, usize, Vec<CollabActor>) {
        let inner = self.inner.lock().unwrap();
        let scope_key = scope.partition_key();
        let peers: Vec<CollabActor> = inner
            .connections
            .values()
            .filter(|c| c.scope.partition_key() == scope_key)
            .map(|c| c.actor.clone())
            .collect();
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
}

// ============================================================================
// Daemon Config & Scope Resolution
// ============================================================================

pub fn get_collab_config(state: &AppState) -> CollabConfig {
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

fn resolve_actor_from_profile(
    profile: &metrodeck_protocol::SetupSyncProfile,
    oidc: Option<&VerifiedOidcIdentity>,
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
            .map(|a| format!("{}:{}", a.provider.as_str(), a.subject))
            .unwrap_or_else(|| format!("oidc:{}", id.sub));
        let display = matched_account
            .map(|a| a.display_name.clone())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                id.email
                    .as_deref()
                    .and_then(|e| e.split('@').next())
                    .map(String::from)
            })
            .unwrap_or_else(|| profile.display_name.clone());
        return CollabActor {
            user_id,
            client_id: format!("peer-{}", &Uuid::now_v7().simple().to_string()[..8]),
            display_name: display,
            email: id.email.clone(),
            device_name: "Device".into(),
            platform: "desktop".into(),
            role: CollabRole::Owner,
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
        .map(|a| format!("{}:{}", a.provider.as_str(), a.subject))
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
        client_id: format!("peer-{}", &Uuid::now_v7().simple().to_string()[..8]),
        display_name,
        email,
        device_name: "Device".into(),
        platform: "desktop".into(),
        role: CollabRole::Owner,
    }
}

fn resolve_initial_actor(state: &AppState, oidc: Option<&VerifiedOidcIdentity>) -> CollabActor {
    let profile = crate::account_sync::get_or_init_profile(state);
    resolve_actor_from_profile(&profile, oidc)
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

/// `PUT /api/v1/collab/config` — Configure the optional WebSocket collaboration overlay.
pub async fn api_update_collab_config(
    State(state): State<AppState>,
    Json(req): Json<UpdateCollabConfigRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let mut cfg = get_collab_config(&state);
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
    let scope = resolve_daemon_collab_scope(&state, &cfg);
    Ok(Json(json!({
        "ok": true,
        "config": cfg,
        "scope": scope,
    })))
}

/// `GET /api/v1/collab/ws` — Optional realtime WebSocket endpoint for presence, live drafts,
/// and live note editing overlay.
pub async fn api_collab_ws(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    oidc: Option<Extension<VerifiedOidcIdentity>>,
) -> impl IntoResponse {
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
    let actor = resolve_initial_actor(&state, oidc.as_ref().map(|e| &e.0));
    ws.max_message_size(cfg.max_payload_bytes.clamp(4096, 512 * 1024))
        .on_upgrade(move |socket| handle_collab_ws(socket, state, scope, actor, cfg))
        .into_response()
}

async fn handle_collab_ws(
    socket: WebSocket,
    state: AppState,
    initial_scope: CollabScope,
    initial_actor: CollabActor,
    initial_cfg: CollabConfig,
) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<CollabServerFrame>();

    let (conn_id, peer_count) = state
        .collab
        .register_connection(initial_scope.clone(), initial_actor.clone(), tx.clone());

    let _ = tx.send(CollabServerFrame::Welcome {
        server_instance_id: state.collab.instance_id().to_string(),
        scope: initial_scope.clone(),
        actor: initial_actor,
        config: initial_cfg.clone(),
        connected_peers: peer_count,
    });

    let send_task = tokio::spawn(async move {
        while let Some(frame) = rx.recv().await {
            if let Ok(payload) = serde_json::to_string(&frame) {
                if ws_tx.send(Message::Text(payload.into())).await.is_err() {
                    break;
                }
            }
        }
    });

    let max_bytes = initial_cfg.max_payload_bytes.clamp(4096, 512 * 1024);

    while let Some(Ok(msg)) = ws_rx.next().await {
        match msg {
            Message::Text(raw) => {
                if raw.len() > max_bytes {
                    let _ = tx.send(CollabServerFrame::Error {
                        code: "payload_too_large".into(),
                        message: "collab frame exceeded maximum payload size".into(),
                    });
                    continue;
                }
                let Ok(frame) = serde_json::from_str::<CollabClientFrame>(raw.as_str()) else {
                    let _ = tx.send(CollabServerFrame::Error {
                        code: "invalid_frame".into(),
                        message: "could not parse collab client frame".into(),
                    });
                    continue;
                };
                // Re-read config cheaply so daemon toggles take effect without forcing restarts
                let cfg = get_collab_config(&state);
                if !cfg.enabled {
                    let _ = tx.send(CollabServerFrame::Error {
                        code: "disabled".into(),
                        message: "realtime collaboration was disabled on this daemon".into(),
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
                        ) {
                            Ok((scope, actor, connected_peers)) => {
                                let _ = tx.send(CollabServerFrame::Welcome {
                                    server_instance_id: state.collab.instance_id().to_string(),
                                    scope,
                                    actor,
                                    config: cfg,
                                    connected_peers,
                                });
                            }
                            Err((code, message)) => {
                                let _ = tx.send(CollabServerFrame::Error {
                                    code: code.into(),
                                    message,
                                });
                            }
                        }
                    }
                    CollabClientFrame::Join { room_id } => {
                        match state.collab.join_room(
                            &conn_id,
                            &room_id,
                            cfg.max_peers_per_room,
                            cfg.allow_presence,
                        ) {
                            Ok(snapshot) => {
                                let _ = tx.send(snapshot);
                            }
                            Err((code, message)) => {
                                let _ = tx.send(CollabServerFrame::Error {
                                    code: code.into(),
                                    message,
                                });
                            }
                        }
                    }
                    CollabClientFrame::Leave { room_id } => {
                        state.collab.leave_room(&conn_id, &room_id);
                    }
                    CollabClientFrame::Presence {
                        room_id,
                        activity,
                        cursor_line,
                        cursor_col,
                    } => {
                        if let Err((code, message)) = state.collab.handle_presence(
                            &conn_id,
                            &room_id,
                            activity,
                            cursor_line,
                            cursor_col,
                            cfg.allow_presence,
                        ) {
                            let _ = tx.send(CollabServerFrame::Error {
                                code: code.into(),
                                message,
                            });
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
                    } => {
                        if let Err((code, message)) = state.collab.handle_draft_update(
                            &conn_id,
                            room_id,
                            project_id,
                            session_key,
                            text,
                            cursor_start,
                            cursor_end,
                            version,
                            cfg.allow_draft_sync,
                        ) {
                            let _ = tx.send(CollabServerFrame::Error {
                                code: code.into(),
                                message,
                            });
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
                            let _ = tx.send(CollabServerFrame::Error {
                                code: code.into(),
                                message,
                            });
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
                            let _ = tx.send(CollabServerFrame::Error {
                                code: code.into(),
                                message,
                            });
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
                            let _ = tx.send(CollabServerFrame::Error {
                                code: code.into(),
                                message,
                            });
                        }
                    }
                    CollabClientFrame::Ping { ts } => {
                        let _ = tx.send(CollabServerFrame::Pong { ts });
                    }
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    state.collab.unregister_connection(&conn_id);
    send_task.abort();
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let (tx_a, mut rx_a) = mpsc::unbounded_channel();
        let (tx_b, mut rx_b) = mpsc::unbounded_channel();

        let (conn_a, _) = hub.register_connection(
            scope.clone(),
            make_actor("user_alex", "pc-a", "Workstation", CollabRole::Owner),
            tx_a,
        );
        let (conn_b, _) = hub.register_connection(
            scope.clone(),
            make_actor("user_alex", "pc-b", "MacBook Pro", CollabRole::Owner),
            tx_b,
        );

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
        let (tx_c, _rx_c) = mpsc::unbounded_channel();
        let (conn_c, _) = hub.register_connection(
            scope,
            make_actor("user_alex", "phone-c", "Pixel", CollabRole::Owner),
            tx_c,
        );
        match hub.join_room(&conn_c, room, 32, true).unwrap() {
            CollabServerFrame::RoomSnapshot { drafts, .. } => {
                assert_eq!(drafts.len(), 1);
                assert_eq!(drafts[0].text, "Refactor the websocket ");
            }
            other => panic!("expected RoomSnapshot, got {other:?}"),
        }

        // Clearing draft removes it and broadcasts DraftCleared
        hub.handle_draft_clear(&conn_c, room.into(), "proj_1".into(), "agent_1".into(), 2, true)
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

        let (tx_alice, mut rx_alice) = mpsc::unbounded_channel();
        let (tx_bob, mut rx_bob) = mpsc::unbounded_channel();
        let (tx_viewer, mut rx_viewer) = mpsc::unbounded_channel();
        let (tx_other, mut rx_other) = mpsc::unbounded_channel();

        let (c_alice, _) = hub.register_connection(
            org_a.clone(),
            make_actor("alice", "c-alice", "Linux", CollabRole::Editor),
            tx_alice,
        );
        let (c_bob, _) = hub.register_connection(
            org_a.clone(),
            make_actor("bob", "c-bob", "Mac", CollabRole::Editor),
            tx_bob,
        );
        let (c_viewer, _) = hub.register_connection(
            org_a.clone(),
            make_actor("carol", "c-carol", "Web", CollabRole::Viewer),
            tx_viewer,
        );
        let (c_other, _) = hub.register_connection(
            org_b,
            make_actor("mallory", "c-mallory", "Web", CollabRole::Owner),
            tx_other,
        );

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
        hub.handle_draft_update(&c_alice, room.into(), "proj_shared".into(), "sess_1".into(), "Alice draft".into(), None, None, 1, true).unwrap();
        hub.handle_draft_update(&c_bob, room.into(), "proj_shared".into(), "sess_1".into(), "Bob draft".into(), None, None, 1, true).unwrap();

        // Other org NEVER receives any broadcast from org_acme
        assert!(rx_other.try_recv().is_err());

        // Viewer in org_acme receives both previews, but CANNOT write drafts or notes
        assert!(matches!(rx_viewer.try_recv().unwrap(), CollabServerFrame::DraftBroadcast { .. }));
        assert!(matches!(rx_viewer.try_recv().unwrap(), CollabServerFrame::DraftBroadcast { .. }));
        let viewer_err = hub
            .handle_draft_update(&c_viewer, room.into(), "proj_shared".into(), "sess_1".into(), "Hacked".into(), None, None, 1, true)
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
        let (tx_a, _rx_a) = mpsc::unbounded_channel();
        let (tx_b, mut rx_b) = mpsc::unbounded_channel();
        let (c_a, _) = hub.register_connection(
            scope.clone(),
            make_actor("u1", "pc-a", "Desktop", CollabRole::Owner),
            tx_a,
        );
        let (c_b, _) = hub.register_connection(
            scope,
            make_actor("u1", "pc-b", "Laptop", CollabRole::Owner),
            tx_b,
        );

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
        assert!(validate_room_id("note:proj_1:folder/Spec.md").is_ok());
        assert!(validate_room_id("project:proj_1").is_ok());
        assert!(validate_room_id("note:proj_1:../secret").is_err());
        assert!(validate_room_id("unknown:foo").is_err());
        assert!(validate_room_id("").is_err());

        assert!(validate_collab_relay_url("wss://relay.example.com/api/v1/collab/ws").is_ok());
        assert!(validate_collab_relay_url("https://homelab.tailnet.ts.net:8420").is_ok());
        assert!(validate_collab_relay_url("http://169.254.169.254/latest").is_err());
        assert!(validate_collab_relay_url("ftp://example.com").is_err());
        assert!(validate_collab_relay_url("wss://user:pass@example.com").is_err());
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

        let loopback_actor = resolve_actor_from_profile(&profile, None);
        let remote_same_sub = resolve_actor_from_profile(
            &profile,
            Some(&VerifiedOidcIdentity {
                sub: "10987654321".into(),
                email: Some("alex@example.com".into()),
                from_device_session: false,
            }),
        );
        let remote_same_email = resolve_actor_from_profile(
            &profile,
            Some(&VerifiedOidcIdentity {
                sub: "different-sub-same-email".into(),
                email: Some("ALEX@EXAMPLE.COM".into()),
                from_device_session: true,
            }),
        );
        let teammate_actor = resolve_actor_from_profile(
            &profile,
            Some(&VerifiedOidcIdentity {
                sub: "99999999".into(),
                email: Some("bob@example.com".into()),
                from_device_session: false,
            }),
        );

        assert_eq!(loopback_actor.user_id, "google:10987654321");
        assert_eq!(remote_same_sub.user_id, loopback_actor.user_id);
        assert_eq!(remote_same_email.user_id, loopback_actor.user_id);
        assert_ne!(teammate_actor.user_id, loopback_actor.user_id);
        assert_eq!(teammate_actor.user_id, "oidc:99999999");
    }
}
