use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Core policy decision for any capability or action evaluation.
///
/// `metrodeck` is strictly least-permissible by default (`Deny`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyEffect {
    Deny,
    RequireApproval,
    Allow,
}

impl Default for PolicyEffect {
    fn default() -> Self {
        Self::Deny
    }
}

/// Scoped permission rule in `metrodeck`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionRule {
    pub id: String,
    /// Subject pattern: `"*"`, `"entity:<id>"`, `"project:<id>"`, `"role:<name>"`, `"kind:<kind>"`.
    pub subject: String,
    /// Capability pattern with glob support, e.g. `"invoice.create_draft"`, `"invoice.send"`, `"stt.*"`.
    pub capability: String,
    pub effect: PolicyEffect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub reason: String,
}

/// Result returned by the Policy Prover.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyDecision {
    pub effect: PolicyEffect,
    pub matched_rule_id: Option<String>,
    pub reason: String,
}

/// Kind of human-in-the-loop approval or review item surfaced to Android / Dashboard clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalKind {
    /// A `lock-ai` sandbox agent requested a temporary permission/domain/capability grant.
    LockAiPermission,
    /// A `lock-ai` agent requested a new tool or feature from external tooling repos.
    LockAiFeatureOrTool,
    /// A custom tool produced a reviewable artifact before final execution
    /// (e.g., an invoice draft ready for phone review & "Approve & Send").
    ToolActionReview,
    /// Enabling a newly registered external tool's declared permissions.
    ToolPermissionGrant,
    /// An agent session committed changes on a feature branch and submitted them for code review
    /// & merge/push/PR approval instead of pushing directly to git.
    CodeReview,
    /// An agent asked the user a structured question via MetroDeck's unified Q&A MCP tool.
    UserQuestion,
    /// An agent submitted a product/code suggestion to the Suggestion Box (approve to open PR).
    Suggestion,
    /// An agent requested elevated access to a tool, lock-ai capability, secret, or station.
    AccessRequest,
    /// An agent searched the extension catalog and requested installing & approving an extension.
    ExtensionInstall,
    /// An agent requested compute catalog discovery, isolated VM/build offload, or elevated Direct SSH access.
    ComputeAccess,
    /// Generic operator confirmation gate.
    Custom(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    Pending,
    Approved,
    Denied,
    Fulfilled,
    Expired,
}

impl ApprovalStatus {
    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Pending)
    }
}

/// Durable human-in-the-loop review/approval item.
///
/// Survives restarts and offline mobile disconnects; synced via the monotonic event log
/// and optionally pushed to Android phones.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalItem {
    pub id: String,
    pub kind: ApprovalKind,
    pub title: String,
    pub summary: String,
    pub status: ApprovalStatus,
    /// Entity that requested or produced this item (e.g., agent entity ID).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester_entity_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Capability or target being gated (e.g., `invoice.send`, `docs.rs`, `git.push`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// Rich preview payload rendered on the Android app / dashboard
    /// (e.g., invoice line items, recipient, total amount, diff preview).
    #[serde(default)]
    pub preview: Value,
    /// Structured continuation action to run automatically upon approval
    /// (e.g., call tool `invoice.send` with `{draft_id}` or grant `lock-ai` request ID).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_approve_action: Option<ApprovalContinuation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_result: Option<Value>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
}

/// Action executed on the trusted host side once the operator approves an `ApprovalItem`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ApprovalContinuation {
    /// Invoke a registered host-side tool capability (e.g., `invoice.send`).
    InvokeTool {
        tool_name: String,
        args: Value,
    },
    /// Call back into a `lock-ai` daemon to approve a pending sandbox request.
    ApproveLockAiRequest {
        host_id: String,
        #[serde(default)]
        sandbox_id: String,
        request_id: String,
        #[serde(default)]
        ttl_seconds: Option<u64>,
    },
    /// Activate a temporary permission rule in `metrodeck`.
    GrantPermission {
        subject: String,
        capability: String,
        #[serde(default)]
        ttl_seconds: Option<u64>,
    },
    /// Execute the approved Git code-review pipeline action on the trusted host
    /// (`"create_pr"` | `"merge_and_push"` | `"push_branch"` | `"merge_local"`).
    CompleteCodeReview {
        project_id: String,
        repo_path: String,
        branch: String,
        base_branch: String,
        #[serde(default)]
        action: String,
        #[serde(default)]
        title: String,
        #[serde(default)]
        summary: String,
    },
    /// Deliver the user's answer to a pending `ask_user` Q&A item back into the requesting session.
    AnswerUserQuestion {
        agent_id: String,
    },
    /// Turn an approved Suggestion Box item into a GitHub PR / branch via trusted host credentials.
    CreateSuggestionPr {
        #[serde(default)]
        project_id: Option<String>,
        #[serde(default)]
        repo_url: Option<String>,
        title: String,
        body: String,
        #[serde(default)]
        branch_name: Option<String>,
        #[serde(default)]
        file_path: Option<String>,
        #[serde(default)]
        patch_or_script: Option<String>,
    },
    /// Grant an approved tool / lock-ai / secret / station access request.
    GrantResourceAccess {
        resource_kind: String,
        target: String,
        #[serde(default)]
        scope: Option<String>,
        #[serde(default)]
        runtime: Option<String>,
        #[serde(default)]
        ttl_seconds: Option<u64>,
    },
    /// Install and approve an extension requested by an agent from the catalog.
    InstallExtension {
        #[serde(default)]
        catalog_id: Option<String>,
        #[serde(default)]
        manifest_url: Option<String>,
        #[serde(default)]
        name: Option<String>,
    },
    /// Grant an approved compute infrastructure access request (`catalog`, `isolated_build`, or `direct_ssh`).
    GrantComputeAccess {
        access_tier: crate::ComputeAccessTier,
        #[serde(default)]
        infra_id: Option<String>,
        #[serde(default)]
        isolation: Option<crate::ComputeIsolationMode>,
        #[serde(default)]
        ttl_seconds: Option<u64>,
    },
}

/// Persistent always-allow tool rule projected into Claude, AGY, and Codex isolated configs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolAllowRule {
    pub id: String,
    /// `"global"` or `"project:<project_id>"`
    #[serde(default = "default_tool_rule_scope")]
    pub scope: String,
    /// `"all"`, `"claude"`, `"agy"`, or `"codex"`
    #[serde(default = "default_tool_rule_runtime")]
    pub runtime: String,
    /// Tool/command pattern (e.g. `"Bash(git *)"`, `"Edit"`, `"mcp__metrodeck__*"`).
    pub tool_pattern: String,
    pub created_at: DateTime<Utc>,
}

fn default_tool_rule_scope() -> String {
    "global".to_string()
}

fn default_tool_rule_runtime() -> String {
    "all".to_string()
}

/// Request from Android / Dashboard / CLI to decide a pending approval.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecideApprovalRequest {
    pub approve: bool,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub decided_by: Option<String>,
    /// Optional edited arguments (e.g., operator tweaks invoice memo before sending).
    #[serde(default)]
    pub override_args: Option<Value>,
}
