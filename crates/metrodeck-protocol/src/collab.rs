use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Role of a participant inside a realtime collaboration scope.
/// Enforced server-side via `CollabAuthorizer` (read-only `Viewer` cannot mutate drafts or notes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollabRole {
    Owner,
    Admin,
    Editor,
    Viewer,
}

impl Default for CollabRole {
    fn default() -> Self {
        Self::Owner
    }
}

impl CollabRole {
    pub fn can_write(self) -> bool {
        matches!(self, Self::Owner | Self::Admin | Self::Editor)
    }
}

/// Tenant boundary isolating rooms across Personal single-user setups and multi-user Teams/Orgs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CollabScope {
    Personal {
        profile_id: String,
    },
    Org {
        org_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_id: Option<String>,
    },
}

impl CollabScope {
    /// Canonical, collision-free partition key used by the hub so rooms can never cross
    /// tenant boundaries even if `org_id` or `workspace_id` contain `:`.
    pub fn partition_key(&self) -> String {
        match self {
            Self::Personal { profile_id } => format!("p:{}:{}", profile_id.len(), profile_id),
            Self::Org {
                org_id,
                workspace_id,
            } => match workspace_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(ws) => format!("ow:{}:{}:{}:{}", org_id.len(), org_id, ws.len(), ws),
                None => format!("o:{}:{}", org_id.len(), org_id),
            },
        }
    }
}

/// Verified participant descriptor attached to presence, live drafts, and note updates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollabActor {
    /// Stable user identity (OIDC `sub` when authenticated, or `profile_id` in personal mode).
    /// Same `user_id` across two devices enables live prompt mirroring; different `user_id`s
    /// render non-destructive teammate previews.
    pub user_id: String,
    /// Per-device / per-tab client identifier.
    pub client_id: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub device_name: String,
    /// `"desktop"` | `"web"` | `"android"`
    pub platform: String,
    #[serde(default)]
    pub role: CollabRole,
}

/// Daemon-side configuration for the optional WebSocket collaboration overlay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollabConfig {
    /// Master switch allowing clients to attach to `/api/v1/collab/ws`.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Sync half-typed prompt drafts across the user's devices (and preview teammate drafts in orgs).
    #[serde(default = "default_true")]
    pub allow_draft_sync: bool,
    /// Broadcast live note presence, cursors, buffers, and durable save notifications.
    #[serde(default = "default_true")]
    pub allow_note_live_sync: bool,
    /// Broadcast workspace/session/note viewing presence.
    #[serde(default = "default_true")]
    pub allow_presence: bool,
    /// Optional organization tenant ID (inherits `StorageBackendConfig.org_id` when unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<String>,
    /// Optional workspace sub-scope inside an organization.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    /// Optional peer daemon or realtime relay URL (`ws://`, `wss://`, `http://`, `https://`)
    /// recommended to standalone clients that want cross-machine live collaboration without
    /// sharing a single daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    /// Upper bound on concurrent peers per room.
    #[serde(default = "default_max_peers")]
    pub max_peers_per_room: usize,
    /// Maximum serialized byte size of an incoming collab frame.
    #[serde(default = "default_max_payload_bytes")]
    pub max_payload_bytes: usize,
}

fn default_true() -> bool {
    true
}

fn default_max_peers() -> usize {
    32
}

fn default_max_payload_bytes() -> usize {
    262_144
}

impl Default for CollabConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            allow_draft_sync: true,
            allow_note_live_sync: true,
            allow_presence: true,
            org_id: None,
            workspace_id: None,
            relay_url: None,
            max_peers_per_room: default_max_peers(),
            max_payload_bytes: default_max_payload_bytes(),
        }
    }
}

/// Request payload for `PUT /api/v1/collab/config`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateCollabConfigRequest {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub allow_draft_sync: Option<bool>,
    #[serde(default)]
    pub allow_note_live_sync: Option<bool>,
    #[serde(default)]
    pub allow_presence: Option<bool>,
    #[serde(default)]
    pub org_id: Option<String>,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub relay_url: Option<String>,
}

/// Active presence of a single connected device inside a room.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CollabPresenceEntry {
    pub actor: CollabActor,
    pub room_id: String,
    /// `"viewing"` | `"typing"` | `"editing"` | `"dragging"` | `"drawing"` | `"idle"`
    pub activity: String,
    /// Optional UTF-16 character selection start inside a `draft:` prompt composer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_start: Option<u32>,
    /// Optional UTF-16 character selection end inside a `draft:` prompt composer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_end: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_col: Option<u32>,
    /// Optional world-space X coordinate on an infinite canvas board (`.board.json`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_x: Option<f64>,
    /// Optional world-space Y coordinate on an infinite canvas board (`.board.json`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_y: Option<f64>,
    /// Optional IDs of canvas nodes/connectors currently selected or dragged by this peer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_ids: Option<Vec<String>>,
    /// Optional active canvas tool (e.g. `"select"`, `"sticky"`, `"pen"`, `"connector"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_tool: Option<String>,
    pub last_seen_at: DateTime<Utc>,
}

/// Atomic UTF-16 code-unit text splice operation for Google-Docs-style collaborative editing
/// (Operational Transformation). Offsets match JavaScript `String` / `<textarea>` UTF-16 indices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollabTextOp {
    /// Canonical server draft version this edit was authored against.
    pub base_version: u64,
    /// Zero-based UTF-16 code-unit offset where the splice begins.
    pub index: u32,
    /// Number of UTF-16 code units deleted starting at `index`.
    #[serde(default)]
    pub delete_count: u32,
    /// Replacement text inserted at `index`.
    #[serde(default)]
    pub insert: String,
    /// Optional client-generated monotonic op ID echoed in `DraftAck` so the author can
    /// acknowledge its own in-flight edit without double-applying it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_op_id: Option<u64>,
}

/// Ephemeral prompt composer draft state synced inside a `draft:<project_id>:<session_key>` room.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollabDraftState {
    pub room_id: String,
    pub project_id: String,
    pub session_key: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_start: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_end: Option<u32>,
    /// Monotonic server-assigned version per room/user for OT ordering and convergence.
    pub version: u64,
    /// Canonical transformed edit op(s) that produced this `version` (empty for legacy snapshots).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ops: Vec<CollabTextOp>,
    pub updated_by: CollabActor,
    pub updated_at: DateTime<Utc>,
}

/// Ephemeral live editing overlay for a data-synced note (`note:<project_id>:<rel_path>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollabNoteLiveState {
    pub room_id: String,
    pub project_id: String,
    pub rel_path: String,
    /// Durable note version that this live buffer is derived from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_col: Option<u32>,
    pub revision: u64,
    #[serde(default)]
    pub dirty: bool,
    pub updated_by: CollabActor,
    pub updated_at: DateTime<Utc>,
}

/// Summary returned by `GET /api/v1/collab/status`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollabStatusResponse {
    pub ok: bool,
    pub config: CollabConfig,
    pub scope: CollabScope,
    pub active_connections: usize,
    pub active_rooms: usize,
    pub peers: Vec<CollabActor>,
}

/// Client -> Server WebSocket frames on `/api/v1/collab/ws`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CollabClientFrame {
    Hello {
        client_id: String,
        #[serde(default)]
        display_name: Option<String>,
        #[serde(default)]
        device_name: Option<String>,
        #[serde(default)]
        platform: Option<String>,
        #[serde(default)]
        org_id: Option<String>,
        #[serde(default)]
        workspace_id: Option<String>,
    },
    Join {
        room_id: String,
    },
    Leave {
        room_id: String,
    },
    Presence {
        room_id: String,
        activity: String,
        #[serde(default)]
        cursor_start: Option<u32>,
        #[serde(default)]
        cursor_end: Option<u32>,
        #[serde(default)]
        cursor_line: Option<u32>,
        #[serde(default)]
        cursor_col: Option<u32>,
        #[serde(default)]
        cursor_x: Option<f64>,
        #[serde(default)]
        cursor_y: Option<f64>,
        #[serde(default)]
        selected_ids: Option<Vec<String>>,
        #[serde(default)]
        active_tool: Option<String>,
    },
    DraftUpdate {
        room_id: String,
        project_id: String,
        session_key: String,
        text: String,
        #[serde(default)]
        cursor_start: Option<u32>,
        #[serde(default)]
        cursor_end: Option<u32>,
        version: u64,
        #[serde(default)]
        op: Option<CollabTextOp>,
    },
    DraftClear {
        room_id: String,
        project_id: String,
        session_key: String,
        version: u64,
    },
    NoteLiveUpdate {
        room_id: String,
        project_id: String,
        rel_path: String,
        #[serde(default)]
        base_version: Option<u64>,
        #[serde(default)]
        content: Option<String>,
        #[serde(default)]
        cursor_line: Option<u32>,
        #[serde(default)]
        cursor_col: Option<u32>,
        revision: u64,
        #[serde(default)]
        dirty: bool,
    },
    NotePersisted {
        room_id: String,
        project_id: String,
        rel_path: String,
        persisted_version: u64,
        #[serde(default)]
        content_hash: Option<String>,
    },
    Ping {
        ts: i64,
    },
}

/// Server -> Client WebSocket frames on `/api/v1/collab/ws`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CollabServerFrame {
    Welcome {
        server_instance_id: String,
        scope: CollabScope,
        actor: CollabActor,
        config: CollabConfig,
        connected_peers: usize,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        peers: Vec<CollabActor>,
    },
    /// Broadcast to all peers in the same tenant scope whenever a device completes `Hello`
    /// or disconnects, keeping connected device counts and client rosters live without polling.
    ScopePeers {
        connected_peers: usize,
        peers: Vec<CollabActor>,
    },
    RoomSnapshot {
        room_id: String,
        peers: Vec<CollabPresenceEntry>,
        drafts: Vec<CollabDraftState>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<CollabNoteLiveState>,
    },
    PresenceUpdate {
        room_id: String,
        peer: CollabPresenceEntry,
    },
    PeerLeft {
        room_id: String,
        client_id: String,
        user_id: String,
    },
    DraftBroadcast {
        draft: CollabDraftState,
    },
    /// Authoritative acknowledgement sent back to the author of a `DraftUpdate` carrying an OT
    /// `op`, confirming the committed canonical `version`, transformed `ops`, and canonical `text`.
    DraftAck {
        room_id: String,
        project_id: String,
        session_key: String,
        version: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_op_id: Option<u64>,
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ops: Vec<CollabTextOp>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor_start: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor_end: Option<u32>,
    },
    DraftCleared {
        room_id: String,
        project_id: String,
        session_key: String,
        version: u64,
        cleared_by: CollabActor,
    },
    NoteLiveBroadcast {
        note: CollabNoteLiveState,
    },
    NotePersistedBroadcast {
        room_id: String,
        project_id: String,
        rel_path: String,
        persisted_version: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content_hash: Option<String>,
        saved_by: CollabActor,
    },
    Pong {
        ts: i64,
    },
    Error {
        code: String,
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partition_key_is_collision_free_with_colons() {
        let a = CollabScope::Org {
            org_id: "acme:ws:prod".into(),
            workspace_id: None,
        };
        let b = CollabScope::Org {
            org_id: "acme".into(),
            workspace_id: Some("prod".into()),
        };
        assert_ne!(a.partition_key(), b.partition_key());

        let c = CollabScope::Org {
            org_id: "a:1:b".into(),
            workspace_id: Some("c".into()),
        };
        let d = CollabScope::Org {
            org_id: "a".into(),
            workspace_id: Some("b:1:c".into()),
        };
        assert_ne!(c.partition_key(), d.partition_key());

        let personal = CollabScope::Personal {
            profile_id: "o:4:acme".into(),
        };
        let org = CollabScope::Org {
            org_id: "acme".into(),
            workspace_id: None,
        };
        assert_ne!(personal.partition_key(), org.partition_key());

        let blank_ws = CollabScope::Org {
            org_id: "acme".into(),
            workspace_id: Some("   ".into()),
        };
        assert_eq!(blank_ws.partition_key(), org.partition_key());
    }
}
