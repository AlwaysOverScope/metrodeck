use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    CreateProjectRequest, CreateTaskRequest, DecideApprovalRequest, LinkProjectResourceRequest,
    PromptAgentRequest, SpawnAgentRequest, UpdateTaskRequest, UpsertEntityRequest,
};

/// Durable, strictly-ordered server event stored in SQLite WAL with monotonic `seq`.
///
/// Mobile (Android) and dashboard clients persist their `last_seen_seq` locally.
/// After any subway tunnel drop, NAT reset, or network switch, clients resume from
/// `after_seq = last_seen_seq` via `POST /api/v1/sync` or `GET /api/v1/events/stream`
/// (`Last-Event-ID`) with zero missed events.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerEvent {
    pub seq: i64,
    pub event_id: String,
    pub event_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub payload: Value,
    pub created_at: DateTime<Utc>,
}

/// Client-generated idempotent command queued in the client's local offline outbox.
///
/// Even on ambiguous signal (e.g., NYC train enters a tunnel mid-HTTP-POST), the client
/// safely retries with the exact same `command_id`. The server guarantees at-most-once
/// side effects and returns the original cached outcome on retries.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientCommand {
    /// Client-generated globally unique idempotency key (recommended: UUIDv7).
    pub command_id: String,
    /// Client/device identifier (e.g., `android-pixel-9`, `web-dashboard`, `ae-cli`).
    #[serde(default)]
    pub client_id: String,
    /// Client-side timestamp when the user queued the action (may be minutes earlier if offline).
    pub queued_at: DateTime<Utc>,
    pub action: CommandAction,
}

/// Supported offline-queueable command actions.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CommandAction {
    UpsertEntity(UpsertEntityRequest),
    CreateProject(CreateProjectRequest),
    LinkProjectResource {
        project_id: String,
        resource: LinkProjectResourceRequest,
    },
    UnlinkProjectResource {
        project_id: String,
        resource_id: String,
    },
    CreateTask(CreateTaskRequest),
    UpdateTask {
        task_id: String,
        patch: UpdateTaskRequest,
    },
    SpawnAgent(SpawnAgentRequest),
    PromptAgent {
        agent_id: String,
        request: PromptAgentRequest,
    },
    DecideApproval {
        approval_id: String,
        decision: DecideApprovalRequest,
    },
    InvokeTool {
        tool_name: String,
        #[serde(default)]
        requester_entity_id: Option<String>,
        #[serde(default)]
        project_id: Option<String>,
        args: Value,
    },
    ClawtreeSend {
        to: String,
        message: String,
    },
}

/// Execution result of a single `ClientCommand` inside a batch sync or direct call.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandAck {
    pub command_id: String,
    pub ok: bool,
    /// True when this `command_id` was already processed previously (duplicate retry safely deduplicated).
    pub deduplicated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Server event sequence number associated with this command's mutation (if any).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_seq: Option<i64>,
    pub processed_at: DateTime<Utc>,
}

/// Single-roundtrip bidirectional sync request optimized for flaky/high-latency mobile networks.
///
/// Uploads queued client outbox commands AND pulls missed server events in one HTTP call.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncRequest {
    pub client_id: String,
    /// Pull all events strictly greater than `after_seq`.
    #[serde(default)]
    pub after_seq: i64,
    /// Maximum number of events to return in this page (default 200, max 1000).
    #[serde(default = "default_event_limit")]
    pub limit: usize,
    /// Outbox commands queued on the client while offline or retrying after ambiguous signal.
    #[serde(default)]
    pub commands: Vec<ClientCommand>,
}

fn default_event_limit() -> usize {
    200
}

/// Response to `POST /api/v1/sync`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncResponse {
    pub server_time: DateTime<Utc>,
    /// Acknowledgements for every submitted command in order (safe to remove from client outbox).
    pub acks: Vec<CommandAck>,
    /// Server events strictly after the requested `after_seq`.
    pub events: Vec<ServerEvent>,
    /// Highest sequence number currently in the server's durable event log.
    pub latest_seq: i64,
    /// True if there are more events beyond `events.last().seq`; client should call sync again.
    pub has_more: bool,
}

/// Durable notification record pushed to mobile devices (Android push gateway / webhook / SSE).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationRecord {
    pub id: String,
    pub channel: String, // "android_push", "webhook", "inbox"
    pub title: String,
    pub body: String,
    pub priority: String, // "normal", "high", "urgent"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<String>,
    #[serde(default)]
    pub data: Value,
    pub delivered: bool,
    pub created_at: DateTime<Utc>,
}
