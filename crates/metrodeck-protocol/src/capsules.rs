//! Transferable, harness-versioned Agent Capsules and Long-Lived Subagent Pool contracts.
//!
//! - **Agent Capsules**: Self-contained, secret-free, SHA-256-verified snapshots of an AI agent's
//!   resumable runtime files (AGY trajectory SQLite DB + brain/annotations, Claude JSONL + subagents,
//!   Codex rollout JSONL) paired with explicit MetroDeck harness & runtime adapter versioning and
//!   security profile metadata (`isolated` / `guarded` / `spicy`).
//! - **Long-Lived Subagent Pool**: Named specialist subagents backed by Agent Capsules, hybrid
//!   warm-slot residency (`always_warm` / `warm_ttl` / `on_demand`), auto-cleared in-place scratch
//!   directories, structured `last_worked_on` / `handoff_notes`, and MCP discovery/dispatch tools.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::entity::{AgentRuntime, AgentTransport, SessionExecutionTarget, WorktreeMode};

/// Current binary/JSON envelope schema version for `.mdk-agent` capsule files.
pub const AGENT_CAPSULE_SCHEMA_VERSION: u32 = 1;

/// Magic header prefix for portable `.mdk-agent` capsule files (`MDKAGNT1`, 8 bytes).
pub const AGENT_CAPSULE_MAGIC: &[u8; 8] = b"MDKAGNT1";

/// Current runtime adapter format versions.
pub const AGY_CAPSULE_ADAPTER_ID: &str = "agy-v1";
pub const AGY_CAPSULE_ADAPTER_VERSION: u32 = 1;
pub const CLAUDE_CAPSULE_ADAPTER_ID: &str = "claude-v1";
pub const CLAUDE_CAPSULE_ADAPTER_VERSION: u32 = 1;
pub const CODEX_CAPSULE_ADAPTER_ID: &str = "codex-v1";
pub const CODEX_CAPSULE_ADAPTER_VERSION: u32 = 1;
pub const GENERIC_CAPSULE_ADAPTER_ID: &str = "generic-v1";
pub const GENERIC_CAPSULE_ADAPTER_VERSION: u32 = 1;

/// Whether a capsule belongs to a regular main agent session or a pooled specialist subagent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentCapsuleKind {
    #[default]
    Agent,
    SubagentPool,
}

/// High-level execution / autonomy security profile ("spicy mode or not").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentSecurityProfile {
    /// Strict sandboxed execution with prompts/approvals (`yolo = false`, guarded/plan/manual).
    Isolated,
    /// Balanced autonomy (e.g., `acceptEdits` / `auto` without full `--dangerously-skip-permissions`).
    #[default]
    Guarded,
    /// Full autonomous / YOLO ("spicy") mode (`yolo = true` / `bypassPermissions`).
    Spicy,
}

impl AgentSecurityProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Isolated => "isolated",
            Self::Guarded => "guarded",
            Self::Spicy => "spicy",
        }
    }

    pub fn from_agent_flags(yolo: bool, permission_mode: Option<&str>) -> Self {
        if yolo {
            return Self::Spicy;
        }
        match permission_mode
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("bypasspermissions" | "bypass_permissions" | "yolo" | "spicy") => Self::Spicy,
            Some("plan" | "manual" | "dontask" | "dont_ask" | "isolated") => Self::Isolated,
            _ => Self::Guarded,
        }
    }

    pub fn to_agent_flags(self, runtime: &AgentRuntime) -> (bool, Option<String>) {
        match self {
            Self::Spicy => (true, Some("bypassPermissions".into())),
            Self::Isolated => match runtime {
                AgentRuntime::Agy => (false, Some("plan".into())),
                _ => (false, Some("manual".into())),
            },
            Self::Guarded => match runtime {
                AgentRuntime::Agy => (false, Some("auto".into())),
                AgentRuntime::Claude => (false, Some("acceptEdits".into())),
                _ => (false, None),
            },
        }
    }
}

/// Explicit harness & runtime adapter version metadata stored in every capsule manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCapsuleHarnessInfo {
    /// Always `"metrodeck"`.
    pub harness_name: String,
    /// SemVer of the MetroDeck daemon that captured this capsule (e.g. `"0.3.14"`).
    pub harness_version: String,
    /// Capsule envelope schema version (`AGENT_CAPSULE_SCHEMA_VERSION`).
    pub schema_version: u32,
    /// Runtime adapter identifier (e.g. `"agy-v1"`, `"claude-v1"`, `"codex-v1"`).
    pub adapter_id: String,
    /// Numeric runtime adapter format version.
    pub adapter_version: u32,
    /// Target AI runtime (`agy`, `claude`, `codex`, `custom`).
    pub runtime: AgentRuntime,
    /// Best-effort detected CLI binary version on the source machine (e.g. `"claude 1.0.34"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_cli_version: Option<String>,
    /// Source host OS (`linux`, `macos`, `windows`).
    pub source_os: String,
    /// Source host CPU architecture (`x86_64`, `aarch64`, etc.).
    pub source_arch: String,
    /// Source MetroDeck host/infra ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_host_id: Option<String>,
}

/// Resumable session configuration captured with the capsule (strictly secret-free).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCapsuleSessionMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_agent_id: Option<String>,
    pub name: String,
    pub role: String,
    pub runtime: AgentRuntime,
    #[serde(default)]
    pub transport: AgentTransport,
    #[serde(default)]
    pub security_profile: AgentSecurityProfile,
    #[serde(default)]
    pub yolo: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_cwd: Option<String>,
    #[serde(default)]
    pub worktree_mode: WorktreeMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_branch: Option<String>,
    #[serde(default)]
    pub mcp_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration_id: Option<String>,
    #[serde(default)]
    pub execution_target: SessionExecutionTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_distro: Option<String>,
}

/// Classification of a captured runtime state file inside a capsule payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentCapsuleFileKind {
    ConversationDb,
    TranscriptJsonl,
    BrainArtifact,
    Annotation,
    SubagentTranscript,
    Todo,
    RuntimeAux,
}

/// Per-file integrity metadata inside a capsule manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCapsuleFileEntry {
    /// Normalized forward-slash relative path inside the runtime adapter namespace.
    pub logical_path: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub kind: AgentCapsuleFileKind,
}

/// External database / cloud storage replication status for a saved capsule.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CapsuleReplicationState {
    /// Active replication backend (`local`, `replicated_dir`, `private_git`, `google_drive`, `homelab_peer`, `external_db`, `s3`, `mongodb_http`).
    #[serde(default)]
    pub backend: String,
    /// `local_only` | `replicated` | `pending` | `error`
    #[serde(default = "default_replication_status")]
    pub status: String,
    /// Opaque remote identifier (Drive file ID, relative path, peer ID, or external DB document URI).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replicated_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

fn default_replication_status() -> String {
    "local_only".into()
}

/// Full self-describing manifest for an Agent Capsule (stored in SQLite AND inside `.mdk-agent` files).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCapsuleManifest {
    pub capsule_id: String,
    #[serde(default)]
    pub kind: AgentCapsuleKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_id: Option<String>,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_notes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_worked_on: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub created_at: DateTime<Utc>,
    pub harness: AgentCapsuleHarnessInfo,
    pub session: AgentCapsuleSessionMeta,
    #[serde(default)]
    pub files: Vec<AgentCapsuleFileEntry>,
    /// SHA-256 hex digest of the compressed gzip payload archive.
    pub payload_sha256: String,
    pub uncompressed_bytes: u64,
    pub compressed_bytes: u64,
    #[serde(default)]
    pub replication: CapsuleReplicationState,
}

/// Lightweight listing summary returned by `GET /api/v1/capsules`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCapsuleSummary {
    pub capsule_id: String,
    #[serde(default)]
    pub kind: AgentCapsuleKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub label: String,
    pub runtime: AgentRuntime,
    pub transport: AgentTransport,
    pub security_profile: AgentSecurityProfile,
    pub harness_version: String,
    pub adapter_id: String,
    pub adapter_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_cli_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_worked_on: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub file_count: usize,
    pub size_bytes: u64,
    pub uncompressed_bytes: u64,
    pub payload_sha256: String,
    pub replication: CapsuleReplicationState,
    pub created_at: DateTime<Utc>,
}

impl From<&AgentCapsuleManifest> for AgentCapsuleSummary {
    fn from(m: &AgentCapsuleManifest) -> Self {
        Self {
            capsule_id: m.capsule_id.clone(),
            kind: m.kind,
            pool_id: m.pool_id.clone(),
            source_agent_id: m.session.source_agent_id.clone(),
            project_id: m.session.project_id.clone(),
            label: m.label.clone(),
            runtime: m.session.runtime.clone(),
            transport: m.session.transport,
            security_profile: m.session.security_profile,
            harness_version: m.harness.harness_version.clone(),
            adapter_id: m.harness.adapter_id.clone(),
            adapter_version: m.harness.adapter_version,
            runtime_cli_version: m.harness.runtime_cli_version.clone(),
            conversation_id: m.session.conversation_id.clone(),
            notes: m.notes.clone(),
            last_worked_on: m.last_worked_on.clone(),
            tags: m.tags.clone(),
            file_count: m.files.len(),
            size_bytes: m.compressed_bytes,
            uncompressed_bytes: m.uncompressed_bytes,
            payload_sha256: m.payload_sha256.clone(),
            replication: m.replication.clone(),
            created_at: m.created_at,
        }
    }
}

/// Compatibility classification when restoring a capsule on a target MetroDeck daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapsuleCompatibilityLevel {
    Compatible,
    WarnHarnessSkew,
    Incompatible,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapsuleCompatibilityReport {
    pub level: CapsuleCompatibilityLevel,
    pub reasons: Vec<String>,
    pub source_harness_version: String,
    pub current_harness_version: String,
    pub source_schema_version: u32,
    pub current_schema_version: u32,
    pub source_adapter_id: String,
    pub source_adapter_version: u32,
    pub current_adapter_version: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateAgentCapsuleRequest {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub handoff_notes: Option<String>,
    #[serde(default)]
    pub last_worked_on: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub pool_id: Option<String>,
    /// When true, also replicate the newly captured capsule to the configured external storage / cloud sync backend.
    #[serde(default)]
    pub replicate: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RestoreAgentCapsuleRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub target_cwd: Option<String>,
    #[serde(default)]
    pub target_infra_id: Option<String>,
    #[serde(default)]
    pub integration_id: Option<String>,
    #[serde(default)]
    pub override_security_profile: Option<AgentSecurityProfile>,
    #[serde(default)]
    pub override_transport: Option<AgentTransport>,
    #[serde(default)]
    pub override_model: Option<String>,
    /// Keep the exact conversation UUID (for direct move) instead of cloning a fresh UUID.
    #[serde(default)]
    pub preserve_conversation_id: bool,
    /// Spawn/ensure the live runtime immediately after restoring the session record.
    #[serde(default = "default_true")]
    pub start_immediately: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferAgentRequest {
    pub target_infra_id: String,
    #[serde(default)]
    pub target_project_id: Option<String>,
    #[serde(default)]
    pub target_cwd: Option<String>,
    #[serde(default)]
    pub target_integration_id: Option<String>,
    #[serde(default)]
    pub override_security_profile: Option<AgentSecurityProfile>,
    #[serde(default)]
    pub override_name: Option<String>,
    #[serde(default)]
    pub pause_source: bool,
    #[serde(default)]
    pub preserve_conversation_id: bool,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub replicate: bool,
}

/// Optional dedicated external replication target for capsules (e.g. MongoDB Data API / S3 / HTTP store)
/// in addition to MetroDeck's configured `StorageBackendConfig` (Google Drive / ReplicatedDir / PrivateGit / HomelabPeer / ExternalDb).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapsuleReplicationConfig {
    #[serde(default)]
    pub auto_replicate_on_save: bool,
    /// Optional explicit provider override (`"storage_backend"` default, `"google_drive"`, `"replicated_dir"`, `"homelab_peer"`, `"external_http"`).
    #[serde(default)]
    pub provider_override: Option<String>,
    /// Optional external HTTP/MongoDB-Data-API/S3-gateway endpoint for enterprise capsule storage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_endpoint_url: Option<String>,
    /// Non-secret vault key name or label for external HTTP bearer auth (secret value stays strictly in `vault/`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_auth_header: Option<String>,
    #[serde(default)]
    pub max_capsule_mb: Option<u32>,
}

// ============================================================================
// Long-Lived Subagent Pool Types
// ============================================================================

/// How MetroDeck keeps a pooled specialist subagent warm vs hibernated as a capsule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentResidencyMode {
    /// Keep the subagent process resident with automatic crash/capsule recovery.
    AlwaysWarm,
    /// Keep warm across the prompt-cache window (`warm_ttl_secs`), then snapshot capsule & hibernate to 0 MB RAM.
    #[default]
    WarmTtl,
    /// Restore from capsule per dispatch, then snapshot capsule & stop when idle.
    OnDemand,
}

/// Live operational state of a pooled specialist subagent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentPoolState {
    WarmIdle,
    Busy,
    #[default]
    DormantCapsule,
    Recovering,
}

/// Strategy when waking a dormant pooled subagent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentResumeMode {
    /// Reuse warm session if alive; otherwise resume full capsule if compact or within cache window,
    /// or start lean fresh session seeded with `handoff_notes` + `last_worked_on` when stale & large.
    #[default]
    Auto,
    /// Always restore the full versioned Agent Capsule transcript.
    ResumeCapsule,
    /// Start a clean session seeded with the specialist's saved `handoff_notes`, `last_worked_on`, and `learned_facts`.
    FreshWithNotes,
}

/// Workspace isolation mode when dispatching work to a pooled subagent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentWorkspaceMode {
    /// Stable per-pool scratch dir (`subagent-scratch/<pool_id>/work`) whose contents are auto-cleared every dispatch.
    #[default]
    CleanScratch,
    /// Isolated git worktree inside the target project.
    ProjectWorktree,
    /// Point directly at the target project's workspace root.
    ProjectWorkspace,
}

/// Lightweight audit record of a recent dispatch to a pooled subagent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentPoolDispatchRecord {
    pub dispatch_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by_agent_id: Option<String>,
    pub prompt_preview: String,
    pub resume_mode_used: SubagentResumeMode,
    pub workspace_mode: SubagentWorkspaceMode,
    pub dispatched_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// Catalog entry for a long-lived reusable specialist subagent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentPoolMember {
    pub pool_id: String,
    pub name: String,
    pub role: String,
    pub description: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default = "default_claude_runtime")]
    pub runtime: AgentRuntime,
    #[serde(default)]
    pub transport: AgentTransport,
    #[serde(default)]
    pub security_profile: AgentSecurityProfile,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub infra_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration_id: Option<String>,
    #[serde(default)]
    pub mcp_ids: Vec<String>,
    #[serde(default)]
    pub residency_mode: SubagentResidencyMode,
    /// Seconds to stay warm after completing work when `residency_mode == WarmTtl` (default 900s = 15m).
    #[serde(default = "default_warm_ttl_secs")]
    pub warm_ttl_secs: u64,
    /// Automatically wipe all files inside the subagent's stable scratch directory on every dispatch/hibernation.
    #[serde(default = "default_true")]
    pub auto_clear_scratch: bool,
    /// When waking a stale capsule past cache TTL with more than this many estimated turns,
    /// `SubagentResumeMode::Auto` prefers `FreshWithNotes` to avoid expensive cold cache rewrites.
    #[serde(default = "default_cold_resume_turn_threshold")]
    pub cold_resume_turn_threshold: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scratch_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_capsule_id: Option<String>,
    #[serde(default)]
    pub state: SubagentPoolState,
    /// Heuristic indicator of whether the provider prompt cache is likely still warm right now.
    #[serde(default)]
    pub warm_cache_likely: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_worked_on: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_notes: Option<String>,
    #[serde(default)]
    pub learned_facts: Vec<String>,
    #[serde(default)]
    pub dispatch_count: u64,
    #[serde(default)]
    pub estimated_turns_in_capsule: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_active_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub recent_dispatches: Vec<SubagentPoolDispatchRecord>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

fn default_warm_ttl_secs() -> u64 {
    900
}

fn default_cold_resume_turn_threshold() -> u32 {
    40
}

fn default_claude_runtime() -> AgentRuntime {
    AgentRuntime::Claude
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterSubagentPoolRequest {
    #[serde(default)]
    pub pool_id: Option<String>,
    pub name: String,
    pub role: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default = "default_claude_runtime")]
    pub runtime: AgentRuntime,
    #[serde(default)]
    pub transport: AgentTransport,
    #[serde(default)]
    pub security_profile: AgentSecurityProfile,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub infra_id: Option<String>,
    #[serde(default)]
    pub integration_id: Option<String>,
    #[serde(default)]
    pub mcp_ids: Vec<String>,
    #[serde(default)]
    pub residency_mode: SubagentResidencyMode,
    #[serde(default = "default_warm_ttl_secs")]
    pub warm_ttl_secs: u64,
    #[serde(default = "default_true")]
    pub auto_clear_scratch: bool,
    #[serde(default = "default_cold_resume_turn_threshold")]
    pub cold_resume_turn_threshold: u32,
    #[serde(default)]
    pub initial_handoff_notes: Option<String>,
    #[serde(default)]
    pub seed_from_agent_id: Option<String>,
    #[serde(default)]
    pub seed_from_capsule_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateSubagentPoolRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub capabilities: Option<Vec<String>>,
    #[serde(default)]
    pub security_profile: Option<AgentSecurityProfile>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub residency_mode: Option<SubagentResidencyMode>,
    #[serde(default)]
    pub warm_ttl_secs: Option<u64>,
    #[serde(default)]
    pub auto_clear_scratch: Option<bool>,
    #[serde(default)]
    pub cold_resume_turn_threshold: Option<u32>,
    #[serde(default)]
    pub last_worked_on: Option<String>,
    #[serde(default)]
    pub handoff_notes: Option<String>,
    #[serde(default)]
    pub learned_facts: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DispatchSubagentPoolRequest {
    pub prompt: String,
    #[serde(default)]
    pub requested_by_agent_id: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub resume_mode: SubagentResumeMode,
    #[serde(default)]
    pub workspace_mode: SubagentWorkspaceMode,
    #[serde(default)]
    pub clear_scratch_before_dispatch: Option<bool>,
    #[serde(default)]
    pub delivery_mode: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SaveSubagentPoolNotesRequest {
    #[serde(default)]
    pub last_worked_on: Option<String>,
    #[serde(default)]
    pub handoff_notes: Option<String>,
    #[serde(default)]
    pub learned_facts: Option<Vec<String>>,
    /// Append new learned facts without overwriting existing ones.
    #[serde(default)]
    pub append_facts: Vec<String>,
    /// Capture a fresh Agent Capsule snapshot of the specialist's current session (default true).
    #[serde(default = "default_true")]
    pub snapshot_capsule: bool,
    /// Replicate the new capsule to external storage / cloud sync if configured.
    #[serde(default)]
    pub replicate_capsule: bool,
    /// Clear the specialist's scratch directory after saving notes/capsule.
    #[serde(default)]
    pub clear_scratch: Option<bool>,
    /// Hibernate (stop live OS process after snapshotting capsule) immediately.
    #[serde(default)]
    pub hibernate_now: bool,
    #[serde(default)]
    pub dispatch_summary: Option<String>,
}
