use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Broad classification of any managed Entity in `metrodeck`.
///
/// Designed to go far beyond "home devices" and "persons": every infrastructure node,
/// sandbox, AI agent shell, project, task, custom tool, or physical sensor is a first-class
/// entity governed by least-privilege permissions.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntityKind {
    Host,
    Infra,
    Ups,
    Sandbox,
    Agent,
    Project,
    Task,
    Tool,
    Person,
    Device,
    Custom(String),
}

impl EntityKind {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Host => "host",
            Self::Infra => "infra",
            Self::Ups => "ups",
            Self::Sandbox => "sandbox",
            Self::Agent => "agent",
            Self::Project => "project",
            Self::Task => "task",
            Self::Tool => "tool",
            Self::Person => "person",
            Self::Device => "device",
            Self::Custom(s) => s.as_str(),
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "host" => Self::Host,
            "infra" => Self::Infra,
            "ups" => Self::Ups,
            "sandbox" => Self::Sandbox,
            "agent" => Self::Agent,
            "project" => Self::Project,
            "task" => Self::Task,
            "tool" => Self::Tool,
            "person" => Self::Person,
            "device" => Self::Device,
            other => Self::Custom(other.to_string()),
        }
    }
}

/// Lifecycle / operational health status of an Entity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntityStatus {
    Unknown,
    Provisioning,
    Active,
    Idle,
    Working,
    WaitingOnSubagents,
    NeedsInput,
    Degraded,
    Stopped,
    Error,
}

impl Default for EntityStatus {
    fn default() -> Self {
        Self::Unknown
    }
}

impl EntityStatus {
    /// Busy: a session in one of these must not be written to directly.
    ///
    /// Pasting into a session that is mid-execution loses the text — the TUI discards keystrokes
    /// it is not accepting and `send-keys` still succeeds, so nothing downstream can detect it.
    /// Callers queue instead and let the drain watcher deliver when the pane is ready.
    pub fn is_busy(self) -> bool {
        matches!(
            self,
            Self::Working | Self::Provisioning | Self::WaitingOnSubagents
        )
    }

    /// A turn was in flight. Narrower than [`Self::is_busy`]: provisioning is not a turn.
    ///
    /// Used where the question is "was this session running something", such as honouring a
    /// settle window after a prompt, detecting the busy -> idle transition, or resetting turns
    /// stranded by a daemon exit.
    pub fn is_mid_turn(self) -> bool {
        matches!(self, Self::Working | Self::WaitingOnSubagents)
    }

    /// A status that can go stale and should be reconciled back to the truth.
    ///
    /// `NeedsInput` belongs here because a permission request whose child is gone can never be
    /// answered by the operator. `Error` deliberately does not: that signal should persist until
    /// somebody looks at it.
    pub fn heals_when_stale(self) -> bool {
        matches!(
            self,
            Self::Working | Self::WaitingOnSubagents | Self::NeedsInput
        )
    }
}

/// Core Entity record in the `metrodeck` graph.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entity {
    pub id: String,
    pub kind: EntityKind,
    pub name: String,
    #[serde(default)]
    pub status: EntityStatus,
    /// Optional parent entity ID (e.g., an Agent inside a Sandbox, or a Task inside a Project).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// Arbitrary tags for filtering and policy matching (e.g. `env=homelab`, `trust=untrusted`).
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    /// Kind-specific structured attributes (e.g., agent runtime type, host provider, UPS model).
    #[serde(default)]
    pub attributes: Value,
    /// Explicit capabilities granted to this entity (empty by default: least-permissible).
    #[serde(default)]
    pub granted_capabilities: Vec<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Request payload to create or upsert a generic Entity.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpsertEntityRequest {
    #[serde(default)]
    pub id: Option<String>,
    pub kind: EntityKind,
    pub name: String,
    #[serde(default)]
    pub status: EntityStatus,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub attributes: Value,
}

/// Supported agent shell harnesses hosted inside `lock-ai` sandboxes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRuntime {
    Agy,
    Claude,
    Codex,
    Custom(String),
}

impl AgentRuntime {
    pub fn default_command(&self) -> &str {
        match self {
            Self::Agy => "agy",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Custom(cmd) => cmd.as_str(),
        }
    }
}

/// Cross-boundary execution target for an agent session.
///
/// Allows an operator running `ae-daemon` inside WSL to launch a session natively on the
/// Windows host (`windows`), or running `ae-daemon` on Windows to launch a session inside
/// WSL Linux (`wsl`), while preserving isolated MetroDeck credentials & MCP tooling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionExecutionTarget {
    /// Run natively in the daemon's own OS environment (default).
    #[default]
    Native,
    /// Run natively on the Windows host (via WSL <-> Windows interop when daemon is in WSL).
    Windows,
    /// Run inside WSL Linux (via `wsl.exe -d <distro>` when daemon is on Windows).
    Wsl,
}

impl SessionExecutionTarget {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Windows => "windows",
            Self::Wsl => "wsl",
        }
    }
}

/// Runtime capabilities of the host machine & cross-boundary WSL <-> Windows bridge.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostEnvironmentCapabilities {
    /// `"wsl" | "windows" | "linux" | "macos"`
    pub daemon_os: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_wsl_distro: Option<String>,
    pub windows_interop_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows_shell: Option<String>,
    /// Detected Windows CLI binary paths (`claude`, `agy`, `codex`, `git`, `pwsh`, `powershell`).
    #[serde(default)]
    pub windows_clis: BTreeMap<String, Option<String>>,
    /// Detected WSL CLI binary paths (`claude`, `agy`, `codex`, `git`) inside the default WSL distro.
    #[serde(default)]
    pub wsl_clis: BTreeMap<String, Option<String>>,
    /// Whether native Windows host CLI login credentials exist (`claude`, `agy`, `codex`).
    #[serde(default)]
    pub windows_cli_auth: BTreeMap<String, bool>,
    /// Whether native WSL host CLI login credentials exist (`claude`, `agy`, `codex`).
    #[serde(default)]
    pub wsl_cli_auth: BTreeMap<String, bool>,
    /// Whether native host CLI login credentials exist on the daemon's own OS (`claude`, `agy`, `codex`).
    #[serde(default)]
    pub local_cli_auth: BTreeMap<String, bool>,
    pub wsl_available: bool,
    #[serde(default)]
    pub wsl_distros: Vec<String>,
    #[serde(default)]
    pub supported_targets: Vec<SessionExecutionTarget>,
}

/// Lifecycle state of an active `/goal` autonomous continuation loop on an agent session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentGoalStatus {
    Active,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

impl Default for AgentGoalStatus {
    fn default() -> Self {
        Self::Active
    }
}

/// Persistent `/goal` objective attached to an agent session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentGoalState {
    pub id: String,
    pub objective: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criteria: Option<String>,
    #[serde(default)]
    pub status: AgentGoalStatus,
    #[serde(default)]
    pub iteration: u32,
    #[serde(default = "default_goal_max_iterations")]
    pub max_iterations: u32,
    #[serde(default = "default_goal_delay_secs")]
    pub delay_secs: u64,
    pub started_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_summary: Option<String>,
}

fn default_goal_max_iterations() -> u32 {
    25
}

fn default_goal_delay_secs() -> u64 {
    3
}

/// Live background shell process spawned under an agent's tmux session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentBackgroundShell {
    pub id: String,
    pub pid: u32,
    pub command: String,
    #[serde(default)]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tmux_window: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_preview: Option<String>,
}

/// Live or recent subagent tracked inside an agent session (Claude Agent/Task, AGY subagent, or spawned worker).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSubagentInfo {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    /// Last `stop_reason` seen in the subagent's transcript.
    ///
    /// `end_turn` is the only authoritative "it finished" signal: a subagent abandoned mid
    /// tool-use keeps `tool_use` here forever, so recency alone cannot tell the two apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_stop_reason: Option<String>,
    /// Whether the session is still waiting on this subagent.
    ///
    /// `status` cannot answer this. For a transcript-derived subagent it means "written to
    /// recently", which stays `running` for one that finished moments ago — useful for a
    /// disclosure panel, wrong for a count. Deciding properly needs the `end_turn` marker and a
    /// silence bound, so the daemon decides once and says so here rather than leaving every
    /// caller to re-derive it from `status` and get it wrong.
    #[serde(default)]
    pub outstanding: bool,
}

/// Combined background shells & subagents snapshot for an agent session.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentBackgroundActivity {
    pub agent_id: String,
    #[serde(default)]
    pub shells: Vec<AgentBackgroundShell>,
    #[serde(default)]
    pub subagents: Vec<AgentSubagentInfo>,
    #[serde(default)]
    pub active_count: usize,
}

/// Detected live interactive confirmation / permission prompt inside an agent's tmux pane.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InteractivePromptInfo {
    pub kind: String,
    pub prompt_text: String,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
}

/// Live, human-readable description of what a working agent is currently doing
/// (for example: `Running shell · cargo test`, `Editing file · WorkView.vue`, `Thinking`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentActivityInfo {
    /// Coarse category for UI styling:
    /// `"shell" | "edit" | "read" | "search" | "web" | "subagent" | "mcp" | "tool" | "thinking" | "responding" | "working"`
    pub kind: String,
    /// Concise action label, e.g. `"Running shell"`, `"Editing file"`, `"Reading file"`, `"Thinking"`.
    pub label: String,
    /// Optional concise target/command snippet, e.g. `"cargo test --workspace"` or `"WorkView.vue"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Execution transport used to drive a local/managed coding agent session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentTransport {
    /// Traditional interactive PTY hosted inside detached `tmux`.
    #[default]
    Tmux,
    /// Structured Agent Client Protocol (ACP) JSON-RPC stdio transport (e.g. `agy acp`).
    Acp,
}

impl AgentTransport {
    pub fn as_str(&self) -> &'static str {
        match self {
            AgentTransport::Tmux => "tmux",
            AgentTransport::Acp => "acp",
        }
    }
}

/// How an agent session isolates its Git working tree inside a repository project.
///
/// - `Isolated` (opinionated default): MetroDeck automatically provisions a dedicated per-session
///   git worktree and feature branch (`ae/<session>-<hash>`) so agents never clobber `main` or
///   each other's edits. Non-git projects fall back cleanly to the project directory.
/// - `Shared`: The user explicitly opted into sharing a single worktree — either the project's
///   primary workspace (`main/`) or another session's worktree (`shared_worktree_agent_id`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeMode {
    #[default]
    Isolated,
    Shared,
}

impl WorktreeMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            WorktreeMode::Isolated => "isolated",
            WorktreeMode::Shared => "shared",
        }
    }
}

/// Metadata describing an active or managed AI Agent shell entity.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSessionSpec {
    pub entity_id: String,
    /// Human-readable display name (purely descriptive; never used as an ID).
    #[serde(default)]
    pub name: String,
    pub runtime: AgentRuntime,
    /// Underlying agent transport (`tmux` default, or `acp` for direct JSON-RPC streaming).
    #[serde(default)]
    pub transport: AgentTransport,
    pub role: String,
    pub host_id: String,
    /// Optional target Managed Infra ID (when running on a specific bound Infra).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub infra_id: Option<String>,
    /// Optional remote compute environment ID (e.g. per-session or per-tenant VM on a control-plane Infra).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment_id: Option<String>,
    pub sandbox_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lockai_session_id: Option<String>,
    /// Resumable conversation ID for local agent runtimes (`agy --resume`, `claude --resume`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// ID of the isolated AI Provider Integration whose credentials power this agent session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration_id: Option<String>,
    /// Explicit external MCP Server integration IDs attached to this session (in addition to `all_agents` MCPs).
    #[serde(default)]
    pub mcp_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clawtree_session: Option<String>,
    /// Git worktree isolation policy for this session (`isolated` default, or `shared`).
    #[serde(default)]
    pub worktree_mode: WorktreeMode,
    /// Concrete local git worktree path provisioned for or shared by this session, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    /// Git branch checked out for this session's worktree, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_branch: Option<String>,
    /// When `worktree_mode == Shared`, optional teammate agent ID whose worktree is shared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_worktree_agent_id: Option<String>,
    /// Cross-boundary execution target (`native`, `windows`, or `wsl`).
    #[serde(default)]
    pub execution_target: SessionExecutionTarget,
    /// Optional explicit WSL distro name (e.g. `"Ubuntu"`) when targeting WSL from Windows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_distro: Option<String>,
    /// Optional explicit model/version for Claude or AGY sessions (e.g. `"claude-sonnet-4-6"`, `"gemini-4-neon-high"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Optional reasoning effort level (`low`, `medium`, `high`, `xhigh`, `max`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Whether this session was launched in YOLO / permission-bypass mode.
    #[serde(default)]
    pub yolo: bool,
    /// Explicit permission mode (`"default"`, `"auto"`, `"yolo"`, `"plan"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    /// Active `/goal` autonomous continuation loop state, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_goal: Option<AgentGoalState>,
    pub status: EntityStatus,
    /// When the session was first created.
    ///
    /// `None` for sessions stored before this field existed, which is not a gap to paper over:
    /// those sessions genuinely predate it, so "unknown" sorts as *older* than any known
    /// timestamp and the ordering stays total without inventing a creation time from
    /// `updated_at` — a value that is rewritten on every status change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

/// Request to spawn a new agent shell inside a `lock-ai` sandbox (shared VM or dedicated VM).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpawnAgentRequest {
    pub name: String,
    pub runtime: AgentRuntime,
    #[serde(default = "default_role")]
    pub role: String,
    /// Target host ID (from HostManager). If omitted, uses the default configured host.
    #[serde(default)]
    pub host_id: Option<String>,
    /// Optional explicit Managed Infra ID (overrides project's `default_infra_id`).
    #[serde(default)]
    pub infra_id: Option<String>,
    /// Reuse an existing sandbox ID (multi-agent shared pod) or leave None to spin up a new sandbox.
    #[serde(default)]
    pub sandbox_id: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
    /// Optional explicit AI Provider Integration ID to inject into this session.
    /// If omitted, `metrodeck` automatically selects the default connected integration for `runtime`.
    #[serde(default)]
    pub integration_id: Option<String>,
    /// Optional explicit external MCP Server integration IDs to attach to this session.
    #[serde(default)]
    pub mcp_ids: Vec<String>,
    #[serde(default)]
    pub workspace_seed: Option<String>,
    #[serde(default)]
    pub initial_prompt: Option<String>,
    /// Launch the agent CLI in YOLO / permission-bypass mode (`--dangerously-skip-permissions`
    /// for Claude & AGY, `--dangerously-bypass-approvals-and-sandbox` for Codex).
    #[serde(default)]
    pub yolo: bool,
    /// Optional explicit permission mode (`"default"`, `"auto"`, `"yolo"`, `"plan"`).
    #[serde(default)]
    pub permission_mode: Option<String>,
    /// Optional cross-boundary execution target (`native`, `windows`, or `wsl`).
    #[serde(default)]
    pub execution_target: SessionExecutionTarget,
    /// Optional explicit WSL distro name (e.g. `"Ubuntu"`) when launching into WSL from Windows.
    #[serde(default)]
    pub execution_distro: Option<String>,
    /// Optional explicit model/version for Claude or AGY sessions.
    #[serde(default)]
    pub model: Option<String>,
    /// Optional reasoning effort level (`low`, `medium`, `high`, `xhigh`, `max`).
    #[serde(default)]
    pub effort: Option<String>,
    /// Optional agent execution transport (`tmux` default, or `acp` for AGY ACP mode).
    #[serde(default)]
    pub transport: AgentTransport,
    /// Git worktree isolation mode (`isolated` default for Git repos, or `shared`).
    #[serde(default)]
    pub worktree_mode: WorktreeMode,
    /// Optional explicit branch name when provisioning an isolated worktree.
    #[serde(default)]
    pub worktree_branch: Option<String>,
    /// Optional teammate agent entity_id whose worktree this session should share (implies `Shared`).
    #[serde(default)]
    pub shared_worktree_agent_id: Option<String>,
}

fn default_role() -> String {
    "worker".to_string()
}

/// Prompt sent to a running agent shell from mobile/dashboard/CLI/Clawtree.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptAgentRequest {
    pub prompt: String,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

#[cfg(test)]
mod status_predicate_tests {
    use super::EntityStatus;

    /// Every variant, so adding one forces a decision here rather than silently defaulting to
    /// "not busy" — which is how a prompt got pasted into a session that was mid-execution.
    const ALL: &[EntityStatus] = &[
        EntityStatus::Unknown,
        EntityStatus::Provisioning,
        EntityStatus::Idle,
        EntityStatus::Working,
        EntityStatus::WaitingOnSubagents,
        EntityStatus::NeedsInput,
        EntityStatus::Stopped,
        EntityStatus::Error,
    ];

    #[test]
    fn busy_covers_every_state_a_session_can_be_written_into_wrongly() {
        let busy: Vec<_> = ALL.iter().copied().filter(|s| s.is_busy()).collect();
        assert_eq!(
            busy,
            vec![
                EntityStatus::Provisioning,
                EntityStatus::Working,
                EntityStatus::WaitingOnSubagents
            ]
        );
        // The omission that caused the original bug, stated directly.
        assert!(EntityStatus::WaitingOnSubagents.is_busy());
        assert!(!EntityStatus::Idle.is_busy());
    }

    #[test]
    fn mid_turn_is_narrower_than_busy_and_excludes_provisioning() {
        assert!(EntityStatus::Working.is_mid_turn());
        assert!(EntityStatus::WaitingOnSubagents.is_mid_turn());
        // Provisioning is a session being built, not a turn being run.
        assert!(!EntityStatus::Provisioning.is_mid_turn());
        for s in ALL {
            assert!(
                !s.is_mid_turn() || s.is_busy(),
                "{s:?} is mid-turn but not busy, which cannot be true"
            );
        }
    }

    #[test]
    fn error_never_heals_but_needs_input_does() {
        // A permission request whose child is gone can never be answered, so it must heal.
        assert!(EntityStatus::NeedsInput.heals_when_stale());
        // A failure should persist until somebody looks at it.
        assert!(!EntityStatus::Error.heals_when_stale());
        assert!(!EntityStatus::Stopped.heals_when_stale());
        assert!(!EntityStatus::Idle.heals_when_stale());
    }

    #[test]
    fn a_terminal_state_is_never_busy() {
        for s in [EntityStatus::Stopped, EntityStatus::Error, EntityStatus::Idle] {
            assert!(!s.is_busy(), "{s:?} must not read as busy");
        }
    }
}
