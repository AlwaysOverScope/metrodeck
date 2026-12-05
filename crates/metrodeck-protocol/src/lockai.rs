//! Wire-compatible types for sibling repository `lock-ai` (`pkg/requests/types.go` & `pkg/protocol/types.go`).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Mirrors `lock-ai` `requests.PluginKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LockAiPluginKind {
    Http,
    Unix,
    Exec,
}

/// Mirrors `lock-ai` `requests.PluginToolDef`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LockAiPluginToolDef {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub category: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub args_hint: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
}

/// Mirrors `lock-ai` `requests.PluginManifest` (`POST /api/plugins`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LockAiPluginManifest {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub version: String,
    pub kind: LockAiPluginKind,
    pub endpoint: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub auth_token: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handles_requests: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<LockAiPluginToolDef>,
    #[serde(default)]
    pub timeout_ms: u64,
    pub enabled: bool,
}

/// Mirrors `lock-ai` `requests.PluginInvokeRequest` sent to `POST /invoke`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LockAiInvokeRequest {
    #[serde(alias = "capability")]
    pub tool: String,
    #[serde(default)]
    pub sandbox_id: String,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub agent_name: String,
    #[serde(default)]
    pub args: Value,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

/// Mirrors `lock-ai` `requests.PluginInvokeResponse` returned from `POST /invoke`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LockAiInvokeResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
}

/// Mirrors `lock-ai` `requests.AgentRequest`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LockAiAgentRequest {
    #[serde(alias = "request_id")]
    pub id: String,
    #[serde(default)]
    pub sandbox_id: String,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub agent_name: String,
    pub kind: String, // "permission" | "feature" | "tool"
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub justification: String,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub ttl_seconds: u64,
    #[serde(default)]
    pub spec: Option<Value>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub created_at: Option<DateTime<Utc>>,
}

/// Mirrors `lock-ai` `requests.PluginRequestEvent` sent to `POST /request`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LockAiPluginRequestEvent {
    #[serde(default)]
    pub event: String,
    pub request: LockAiAgentRequest,
}

/// Mirrors `lock-ai` `requests.PluginRequestDecision` returned from `POST /request`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LockAiPluginRequestDecision {
    /// `"approve" | "deny" | "fulfill" | "defer"`
    pub action: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub register_plugin: Option<LockAiPluginManifest>,
}

/// Hosting backend kind for spinning up and managing `lock-ai` hosts/VMs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostProviderKind {
    /// Local bare-metal or systemd host (no Docker required).
    Local,
    /// Optional Docker / Podman container-hosted `lock-ai` instance.
    Docker,
    /// Proxmox VE hypervisor (clones VM template like VMID 9100 or LXC, manages lifecycle via PVE API).
    Proxmox,
    /// Remote Linux host reachable over SSH / WireGuard / Tailscale.
    Ssh,
    /// DigitalOcean Droplet managed via DigitalOcean REST API v2.
    DigitalOcean,
    /// Generic external Cloud VM provider (Hetzner, Vultr, Linode, AWS, GCP, or custom lifecycle webhook).
    CloudVm,
}

/// Spec describing a managed `lock-ai` host environment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostSpec {
    #[serde(default)]
    pub id: String,
    pub name: String,
    pub provider: HostProviderKind,
    /// Base URL of the `lockai` control API (e.g. `http://127.0.0.1:7700`).
    pub lockai_endpoint: String,
    /// Optional per-host bearer token authenticating `/api/*` requests to `lockai`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_token: Option<String>,
    /// Isolation driver inside `lock-ai`: `"bwrap"`, `"firecracker"`, or `"qemu"`.
    #[serde(default = "default_driver")]
    pub default_driver: String,
    /// Whether multiple agents share one VM/pod or each gets an isolated VM/sandbox.
    #[serde(default)]
    pub multi_tenant_vm: bool,
    /// Provider-specific settings (Proxmox node/template_vmid/storage, Docker image, SSH target, etc.).
    #[serde(default)]
    pub config: Value,
}

impl HostSpec {
    /// Resolve the effective `lock-ai` bearer token from `api_token` or `config["api_token"]`.
    pub fn resolved_api_token(&self) -> Option<&str> {
        self.api_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.config
                    .get("api_token")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
    }
}

fn default_driver() -> String {
    "bwrap".to_string()
}

/// Runtime status of a managed `lock-ai` host.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostRuntimeStatus {
    pub host_id: String,
    pub provider: HostProviderKind,
    pub running: bool,
    pub lockai_healthy: bool,
    pub endpoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub checked_at: DateTime<Utc>,
}
