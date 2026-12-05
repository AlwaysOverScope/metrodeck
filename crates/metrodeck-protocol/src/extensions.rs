use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

use crate::{
    CompatibilityReport, CompatibilityRequirements, HealthState, PolicyEffect, ReviewWorkflowSpec,
};

/// Whether an Extension is a built-in MetroDeck Core extension (GitHub, GitLab, Local Git, Invoicing, STT, WoL)
/// or a user-installed / custom extension built against Core extensions, MCP, scripts, or HTTP webhooks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionKind {
    Core,
    Custom,
}

impl Default for ExtensionKind {
    fn default() -> Self {
        Self::Custom
    }
}

/// Execution runtime for an Extension package.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionRuntime {
    /// MetroDeck handler built directly into `metrodeck-daemon` (e.g. GitHub, GitLab, Local Git, Invoicing, STT, WoL).
    Builtin,
    /// Local executable / script (bash, python, node, binary) speaking JSON stdin/stdout with Vault env secrets.
    Script,
    /// HTTP/REST or Webhook service (`POST <endpoint>/invoke` or direct webhook) with Vault headers/auth.
    Http,
    /// Standard Model Context Protocol (MCP) server launched via stdio (`npx`, `uvx`, local binary).
    McpStdio,
    /// Standard Model Context Protocol (MCP) Streamable HTTP / JSON-RPC endpoint.
    McpHttp,
}

impl Default for ExtensionRuntime {
    fn default() -> Self {
        Self::Script
    }
}

/// High-level human-friendly permission posture for an Extension package.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionPermissionMode {
    /// Extension actions are blocked for agents (manual Test Run still works for operators).
    Off,
    /// Every agent invocation pauses for operator approval on Desktop/Android.
    AskApproval,
    /// Agents within scope may invoke actions directly (2-phase review workflows still prompt on commit).
    AutoAllow,
}

impl Default for ExtensionPermissionMode {
    fn default() -> Self {
        Self::AskApproval
    }
}

/// Project scope for an Extension package.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionScope {
    AllProjects,
    SelectedProjects,
}

impl Default for ExtensionScope {
    fn default() -> Self {
        Self::AllProjects
    }
}

/// Metadata descriptor for a host-only Vault secret required by an Extension.
/// Raw secret values are NEVER stored here or exported to `portable/`; they live strictly in `vault/extensions/`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtensionSecretField {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub description: String,
    /// Computed at read time from local `vault/extensions/<id>/secrets.json` (never exports secret value).
    #[serde(default)]
    pub is_set: bool,
}

/// Non-secret configuration field for an Extension (safe to store in SQLite & `portable/`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtensionConfigField {
    pub key: String,
    pub label: String,
    /// `"text"` | `"url"` | `"number"` | `"boolean"` | `"select"`
    #[serde(default = "default_field_type")]
    pub field_type: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_value: Option<Value>,
    #[serde(default)]
    pub options: Vec<String>,
}

fn default_field_type() -> String {
    "text".into()
}

/// A single invocable action exposed by an Extension package.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtensionActionSpec {
    /// Canonical tool action name, e.g. `"github.list_repos"` or `"my_ext.deploy_preview"`.
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub args_hint: String,
    /// Optional per-action override over the Extension's package-level `permission_mode`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effect: Option<PolicyEffect>,
    #[serde(default = "default_true_bool")]
    pub expose_to_lockai: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_workflow: Option<ReviewWorkflowSpec>,
}

fn default_true_bool() -> bool {
    true
}

/// Portable, secret-free specification of an installed MetroDeck Extension package.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtensionPackage {
    pub id: String,
    pub name: String,
    #[serde(default = "default_ext_version")]
    pub version: String,
    /// Latest version available from the Core Catalog or remote manifest (computed on read).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_version: Option<String>,
    /// True when `available_version` is newer than the installed `version`.
    #[serde(default)]
    pub update_available: bool,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub kind: ExtensionKind,
    #[serde(default)]
    pub runtime: ExtensionRuntime,
    /// Optional Core extension IDs this custom extension builds against (e.g. `["core.github"]`, `["core.gitlab"]`).
    #[serde(default)]
    pub extends_core: Vec<String>,
    /// Optional Git / HTTP manifest URL if installed from a remote source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    /// Command binary/script path (for `script`/`mcp_stdio`) or base HTTP URL (for `http`/`mcp_http`).
    #[serde(default)]
    pub endpoint: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Optional `ManagedInfra` ID to execute this extension on (`None` = local `ae-daemon` host).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_infra_id: Option<String>,
    #[serde(default = "default_true_bool")]
    pub enabled: bool,
    #[serde(default)]
    pub permission_mode: ExtensionPermissionMode,
    #[serde(default)]
    pub scope: ExtensionScope,
    #[serde(default)]
    pub project_ids: Vec<String>,
    #[serde(default)]
    pub config_schema: Vec<ExtensionConfigField>,
    #[serde(default)]
    pub config_values: BTreeMap<String, Value>,
    #[serde(default)]
    pub secret_fields: Vec<ExtensionSecretField>,
    #[serde(default)]
    pub actions: Vec<ExtensionActionSpec>,
    #[serde(default)]
    pub required_domains: Vec<String>,
    /// Declared MetroDeck daemon version, protocol, and API surface requirements.
    #[serde(default)]
    pub compatibility: CompatibilityRequirements,
    /// Live compatibility report evaluated against the running daemon (computed on read).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compatibility_report: Option<CompatibilityReport>,
    /// Set when MetroDeck automatically disabled this extension because of broken compatibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_disabled_reason: Option<String>,
    #[serde(default)]
    pub health: HealthState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_detail: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default = "Utc::now")]
    pub installed_at: DateTime<Utc>,
    #[serde(default = "Utc::now")]
    pub updated_at: DateTime<Utc>,
}

fn default_ext_version() -> String {
    "0.1.0".into()
}

/// Entry in the built-in 1-click Extension Catalog.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtensionCatalogItem {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub kind: ExtensionKind,
    pub runtime: ExtensionRuntime,
    #[serde(default)]
    pub extends_core: Vec<String>,
    #[serde(default)]
    pub default_permission_mode: ExtensionPermissionMode,
    #[serde(default)]
    pub actions: Vec<ExtensionActionSpec>,
    #[serde(default)]
    pub config_schema: Vec<ExtensionConfigField>,
    #[serde(default)]
    pub secret_fields: Vec<ExtensionSecretField>,
    /// Declared MetroDeck daemon version, protocol, and API surface requirements.
    #[serde(default)]
    pub compatibility: CompatibilityRequirements,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub installed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_version: Option<String>,
    #[serde(default)]
    pub update_available: bool,
}

/// Request to install a Core catalog extension, import a remote manifest URL, connect an MCP server,
/// or create a custom extension via the guided builder.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InstallExtensionRequest {
    /// Set to install a built-in catalog item in 1 click (e.g. `"core.github"`, `"core.invoicing"`).
    #[serde(default)]
    pub catalog_id: Option<String>,
    /// Remote JSON manifest URL (`http://` or `https://`).
    #[serde(default)]
    pub manifest_url: Option<String>,
    /// Git repository URL (`https://github.com/org/repo`, `ssh://...`, etc.) containing `metrodeck-extension.json`.
    #[serde(default)]
    pub git_repo_url: Option<String>,
    /// Optional Git branch or tag to check out when installing from `git_repo_url`.
    #[serde(default)]
    pub git_ref: Option<String>,
    /// Optional relative path to the manifest inside a Git repo (defaults to `metrodeck-extension.json`).
    #[serde(default)]
    pub manifest_subpath: Option<String>,
    /// Optional local file or folder path on the daemon host containing `metrodeck-extension.json`.
    #[serde(default)]
    pub local_manifest_path: Option<String>,
    /// Explicit operator trust confirmation required when installing a `script` or `mcp_stdio`
    /// extension from an external Git repo, remote URL, or local manifest file.
    #[serde(default)]
    pub trust_local_exec: bool,
    /// Custom or overridden extension fields (used by Guided Builder or manifest import).
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub runtime: Option<ExtensionRuntime>,
    #[serde(default)]
    pub extends_core: Vec<String>,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub target_infra_id: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub permission_mode: Option<ExtensionPermissionMode>,
    #[serde(default)]
    pub scope: Option<ExtensionScope>,
    #[serde(default)]
    pub project_ids: Vec<String>,
    #[serde(default)]
    pub config_schema: Vec<ExtensionConfigField>,
    #[serde(default)]
    pub config_values: BTreeMap<String, Value>,
    #[serde(default)]
    pub secret_fields: Vec<ExtensionSecretField>,
    /// Initial secret values stored strictly in local `vault/extensions/<id>/secrets.json`.
    #[serde(default)]
    pub secrets: BTreeMap<String, String>,
    #[serde(default)]
    pub actions: Vec<ExtensionActionSpec>,
    #[serde(default)]
    pub required_domains: Vec<String>,
    #[serde(default)]
    pub compatibility: Option<CompatibilityRequirements>,
    #[serde(default)]
    pub tags: Vec<String>,
}

/// Partial update for an installed Extension (toggles, permissions, scope, target Infra, config, and Vault secrets).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateExtensionRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub permission_mode: Option<ExtensionPermissionMode>,
    #[serde(default)]
    pub scope: Option<ExtensionScope>,
    #[serde(default)]
    pub project_ids: Option<Vec<String>>,
    /// Use `Some("")` to reset back to Local Daemon; `Some("<infra_id>")` to route to an Infra.
    #[serde(default)]
    pub target_infra_id: Option<String>,
    #[serde(default)]
    pub extends_core: Option<Vec<String>>,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub args: Option<Vec<String>>,
    #[serde(default)]
    pub config_values: Option<BTreeMap<String, Value>>,
    #[serde(default)]
    pub actions: Option<Vec<ExtensionActionSpec>>,
    #[serde(default)]
    pub compatibility: Option<CompatibilityRequirements>,
    /// Secret updates stored strictly in local `vault/extensions/<id>/secrets.json`. Empty string clears a key.
    #[serde(default)]
    pub secrets: Option<BTreeMap<String, String>>,
}

/// Preview an external extension manifest (Git repo, local path, or URL) before trusting & installing.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PreviewExtensionSourceRequest {
    #[serde(default)]
    pub git_repo_url: Option<String>,
    #[serde(default)]
    pub git_ref: Option<String>,
    #[serde(default)]
    pub manifest_subpath: Option<String>,
    #[serde(default)]
    pub local_manifest_path: Option<String>,
    #[serde(default)]
    pub manifest_url: Option<String>,
}

/// Request to live-test an Extension action from the UI drawer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestExtensionActionRequest {
    pub action_name: String,
    #[serde(default)]
    pub args: Value,
    #[serde(default)]
    pub project_id: Option<String>,
    /// When true (default for operator Test Run), bypasses policy gate and runs directly so operator can verify output.
    #[serde(default = "default_true_bool")]
    pub direct_operator_test: bool,
}
