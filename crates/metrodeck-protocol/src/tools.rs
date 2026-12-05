use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

use crate::PolicyEffect;

/// Transport used by `metrodeck` to invoke external tool providers (from `metrodeck-tools`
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

/// Permissions a tool declares it needs in `lock-ai` or `metrodeck` to function.
///
/// Because `metrodeck` starts least-permissible, registering a tool does NOT automatically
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
/// 2. `metrodeck` automatically creates a durable `ApprovalItem` and pings the user's Android phone.
/// 3. User reviews the invoice on their phone and taps Approve -> `metrodeck` invokes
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

/// Explicit compatibility contract declared by an Extension or Tool stating which
/// MetroDeck daemon versions, protocol version, and daemon APIs/capabilities it uses.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompatibilityRequirements {
    /// Minimum compatible MetroDeck daemon version (inclusive SemVer, e.g. `"0.2.0"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_daemon_version: Option<String>,
    /// Maximum compatible MetroDeck daemon version (inclusive SemVer, e.g. `"0.9.99"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_daemon_version: Option<String>,
    /// Expected MetroDeck daemon protocol version (e.g. `1`). `None` matches current v1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<u32>,
    /// Explicit list of MetroDeck daemon APIs / runtime contracts this tool or extension uses
    /// (e.g. `"daemon.protocol.v1"`, `"api.vault.extensions.v1"`, `"runtime.script.json_stdin.v1"`).
    #[serde(default)]
    pub uses_apis: Vec<String>,
    /// Optional minimum `mdt-sdk` / tool bridge version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_sdk_version: Option<String>,
}

/// Resolution outcome when evaluating a tool or extension against a target daemon profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompatibilityState {
    /// Compatible with the target daemon version, protocol, and APIs.
    Compatible,
    /// Current version is incompatible with the target daemon, but a compatible newer version
    /// is available and will be installed automatically on update.
    AutoUpgradeAvailable,
    /// Current version is incompatible with the target daemon and no compatible update exists;
    /// it will be (or has been) automatically disabled.
    Incompatible,
}

impl Default for CompatibilityState {
    fn default() -> Self {
        Self::Compatible
    }
}

/// Evaluated compatibility status computed against a target MetroDeck daemon profile.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompatibilityReport {
    pub state: CompatibilityState,
    pub compatible: bool,
    pub target_daemon_version: String,
    pub target_protocol_version: u32,
    #[serde(default)]
    pub reasons: Vec<String>,
    #[serde(default)]
    pub missing_apis: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_upgrade_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_upgrade_source: Option<String>,
}

/// Definition of an external or user-defined tool registered with `metrodeck`
/// (typically supplied by `metrodeck-tools` such as STT, invoicing, home automation bridges).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDefinition {
    /// Canonical tool name, e.g. `"invoice.create_draft"`, `"invoice.send"`, `"stt.transcribe"`.
    pub name: String,
    /// Owning provider/package ID, e.g. `"metrodeck-tools-invoice"`, `"metrodeck-tools-stt"`.
    pub provider_id: String,
    #[serde(default = "default_tool_version")]
    pub version: String,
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
    /// Whether this tool should be exposed to `lock-ai` sandboxes via the `metrodeck` SPI bridge.
    #[serde(default)]
    pub expose_to_lockai: bool,
    /// Required permissions declared by this tool.
    #[serde(default)]
    pub declared_permissions: DeclaredToolPermissions,
    /// Optional 2-phase review workflow (e.g. draft -> phone review -> send).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_workflow: Option<ReviewWorkflowSpec>,
    /// Declared MetroDeck daemon version, protocol, and API surface requirements.
    #[serde(default)]
    pub compatibility: CompatibilityRequirements,
    /// Computed compatibility report against the active daemon (populated on read).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compatibility_report: Option<CompatibilityReport>,
    /// Set when the daemon automatically disabled this tool due to broken compatibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_disabled_reason: Option<String>,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    #[serde(default = "Utc::now")]
    pub registered_at: DateTime<Utc>,
}

fn default_tool_version() -> String {
    "0.1.0".to_string()
}

fn default_timeout_ms() -> u64 {
    15_000
}

/// Request to invoke a registered tool through `metrodeck`.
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
