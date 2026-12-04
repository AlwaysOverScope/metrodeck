use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::HostProviderKind;

/// Underlying transport used by `ae-daemon` to open an interactive PTY into a VM/host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VmTerminalTransport {
    LocalShell,
    Ssh,
    DockerExec,
    ProxmoxConsole,
    WindowsHost,
    WslDistro,
}

/// How a VM/host is associated with a specific project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectVmRelation {
    DefaultHost,
    LinkedResource,
    ActiveAgent,
    LocalWorkspace,
    RegisteredHost,
}

/// Lifecycle state of a live server-managed VM terminal session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VmTerminalStatus {
    Running,
    Exited,
}

/// A VM, host, container, or local workspace that can be opened in the Terminals view for a project.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectVmTarget {
    /// Target host ID (`HostSpec.id`, or `"local-workspace"` for a direct workspace shell).
    pub host_id: String,
    pub name: String,
    pub provider: HostProviderKind,
    pub relation: ProjectVmRelation,
    pub transport: VmTerminalTransport,
    /// Human-readable command or address summary (e.g. `ssh operator@10.20.0.50`, `docker exec -it lockai-01`).
    pub connect_hint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lockai_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_driver: Option<String>,
    /// Sandbox IDs actively used by agents or linked to this project on this host.
    #[serde(default)]
    pub sandbox_ids: Vec<String>,
    /// Number of project agents currently attached to this host.
    #[serde(default)]
    pub agent_count: usize,
    /// Number of live VM terminal tabs currently open to this host for this project.
    #[serde(default)]
    pub active_terminals: usize,
    /// Whether the backend has enough connection metadata to connect immediately without extra SSH input.
    pub can_connect: bool,
    /// Optional guidance if connection metadata (such as `ssh_target`) still needs to be provided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_hint: Option<String>,
}

/// Metadata for an active server-managed interactive VM terminal PTY.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VmTerminalSession {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub host_id: String,
    pub host_name: String,
    pub provider: HostProviderKind,
    pub transport: VmTerminalTransport,
    pub target_summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub status: VmTerminalStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub cols: u16,
    pub rows: u16,
    pub created_at: DateTime<Utc>,
}

/// Request to spawn a new persistent interactive terminal into a project's VM / host.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateVmTerminalRequest {
    #[serde(default)]
    pub project_id: Option<String>,
    /// Target `HostSpec.id` (or `"local-workspace"` for a local project shell).
    #[serde(default)]
    pub host_id: Option<String>,
    #[serde(default)]
    pub sandbox_id: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    /// Optional explicit SSH target override (e.g. `"root@10.20.0.50"`).
    #[serde(default)]
    pub ssh_target: Option<String>,
    /// If true and `ssh_target` is provided for a registered host, persist it into `host.config.ssh_target`.
    #[serde(default)]
    pub save_ssh_target: bool,
    /// Optional initial working directory (for local shells or remote `cd`).
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub cols: Option<u16>,
    #[serde(default)]
    pub rows: Option<u16>,
}
