use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

use crate::PolicyEffect;

/// Transport used by `auto-entity` to invoke external tool providers (from `auto-entity-tools`
/// or user-defined custom scripts/services). Mirrors `lock-ai`'s clean 3-transport SPI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolTransport {
    Http,
    Unix,
    Exec,
    /// Built-in / synthetic handler (useful for declarative workflows and tests).
    Builtin,
}

/// Permissions a tool declares it needs in `lock-ai` or `auto-entity` to function.
///
/// Because `auto-entity` starts least-permissible, registering a tool does NOT automatically
/// grant these permissions—operators explicitly approve or policy-allow them.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeclaredToolPermissions {
    /// Capabilities to expose inside `lock-ai` sandboxes when enabled.
    #[serde(default)]
    pub lockai_capabilities: Vec<String>,
    /// Domains the tool's host-side process or sandbox needs allowlisted (e.g. `api.stripe.com`).
    #[serde(default)]
    pub required_domains: Vec<String>,
    /// Named host-side secrets referenced by the tool (never exposed to sandboxes).
    #[serde(default)]
    pub required_secrets: Vec<String>,
    /// Whether enabling these permissions requires human approval (defaults to true).
    #[serde(default = "default_true")]
    pub requires_operator_opt_in: bool,
}

fn default_true() -> bool {
    true
}

/// Optional 2-phase human-review contract for high-impact custom tools.
///
/// Example ("create an invoice for XYZ"):
/// 1. Agent invokes `invoice.create_draft` -> tool returns `{draft_id, preview, summary}`.
/// 2. `auto-entity` automatically creates a durable `ApprovalItem` and pings the user's Android phone.
/// 3. User reviews the invoice on their phone and taps Approve -> `auto-entity` invokes
///    `follow_up_tool` (`invoice.send`) on the trusted host side!
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewWorkflowSpec {
    /// The follow-up tool to execute on the trusted host after human approval (e.g. `invoice.send`).
    pub follow_up_tool: String,
    /// Title template for the mobile review card (e.g. `"Review & Send Invoice"`).
    pub review_title: String,
    /// Notification priority (`normal`, `high`, `urgent`).
    #[serde(default = "default_high")]
    pub notify_priority: String,
}

fn default_high() -> String {
    "high".to_string()
}

/// Definition of an external or user-defined tool registered with `auto-entity`
/// (typically supplied by `auto-entity-tools` such as STT, invoicing, home automation bridges).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDefinition {
    /// Canonical tool name, e.g. `"invoice.create_draft"`, `"invoice.send"`, `"stt.transcribe"`.
    pub name: String,
    /// Owning provider/package ID, e.g. `"auto-entity-tools-invoice"`, `"auto-entity-tools-stt"`.
    pub provider_id: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub args_hint: String,
    pub transport: ToolTransport,
    /// HTTP URL, Unix socket path, or executable path (or empty for `builtin`).
    #[serde(default)]
    pub endpoint: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_token: Option<String>,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    /// Default policy effect for invoking this tool (`Deny` or `RequireApproval` recommended).
    #[serde(default)]
    pub default_effect: PolicyEffect,
    /// Whether this tool should be exposed to `lock-ai` sandboxes via the `auto-entity` SPI bridge.
    #[serde(default)]
    pub expose_to_lockai: bool,
    /// Required permissions declared by this tool.
    #[serde(default)]
    pub declared_permissions: DeclaredToolPermissions,
    /// Optional 2-phase review workflow (e.g. draft -> phone review -> send).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_workflow: Option<ReviewWorkflowSpec>,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    #[serde(default = "Utc::now")]
    pub registered_at: DateTime<Utc>,
}

fn default_timeout_ms() -> u64 {
    15_000
}

/// Request to invoke a registered tool through `auto-entity`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolInvokeRequest {
    pub tool_name: String,
    #[serde(default)]
    pub requester_entity_id: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub args: Value,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

/// Result of a tool invocation (either completed immediately or queued for human approval/review).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolInvokeResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<String>,
    #[serde(default)]
    pub awaiting_review: bool,
}
