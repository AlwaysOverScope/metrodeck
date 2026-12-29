use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::{ComputeTelemetry, HealthState, ManagedInfraMode};

/// Availability & yield posture of a host for agent compute workloads (compiles, tests, builds).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostComputeMode {
    /// Always accepts authorized agent compute workloads within configured resource caps.
    Active,
    /// Away / Standby mode (ideal for laptops/workstations): hosts agent workloads while
    /// `owner_present == false`, and automatically blocks or reclaims when the owner returns.
    IdleOnly,
    /// Rejects new agent compute jobs while allowing already-running jobs to finish gracefully.
    Draining,
    /// Cut off / Kill Switch engaged: immediately rejects new jobs and aborts running jobs.
    Paused,
}

impl Default for HostComputeMode {
    fn default() -> Self {
        Self::Active
    }
}

/// Security tier for agent infrastructure compute access (strictly least-privilege).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputeAccessTier {
    /// Discover available hosts, hardware headroom, and installed build toolchains.
    Catalog,
    /// Run builds/compiles in an isolated VM, hardened container, or resource-capped sandbox.
    IsolatedBuild,
    /// Provision, start, stop, or tear down a MetroDeck-managed container engine (e.g. Colima/Docker on macOS)
    /// outside the job sandbox using allowlisted host commands.
    ContainerEngineSetup,
    /// Elevated direct host SSH execution (brokered via MetroDeck Vault; agent never sees raw keys).
    DirectSsh,
}

impl ComputeAccessTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Catalog => "catalog",
            Self::IsolatedBuild => "isolated_build",
            Self::ContainerEngineSetup => "container_engine_setup",
            Self::DirectSsh => "direct_ssh",
        }
    }

    pub fn capability_for(self, infra_id: Option<&str>) -> String {
        match (self, infra_id.map(str::trim).filter(|s| !s.is_empty())) {
            (Self::Catalog, Some(id)) => format!("compute.catalog.{id}"),
            (Self::Catalog, None) => "compute.catalog".to_string(),
            (Self::IsolatedBuild, Some(id)) => format!("compute.exec.isolated.{id}"),
            (Self::IsolatedBuild, None) => "compute.exec.isolated.*".to_string(),
            (Self::ContainerEngineSetup, Some(id)) => {
                format!("compute.container_engine.manage.{id}")
            }
            (Self::ContainerEngineSetup, None) => "compute.container_engine.manage.*".to_string(),
            (Self::DirectSsh, Some(id)) => format!("compute.ssh.direct.{id}"),
            (Self::DirectSsh, None) => "compute.ssh.direct.*".to_string(),
        }
    }
}

/// Isolation mechanism applied when running an offloaded compute job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputeIsolationMode {
    /// Automatically pick the strongest isolation available on the host (VM -> Container -> SandboxDir).
    Auto,
    /// Dedicated/free VM or `lock-ai` microVM sandbox.
    Vm,
    /// Hardened ephemeral container (`--cap-drop=ALL`, `no-new-privileges`, memory/CPU/PID limits).
    Container,
    /// Isolated ephemeral workspace directory on a shared host with scrubbed env & resource limits.
    SandboxDir,
    /// Elevated direct host shell over MetroDeck-brokered SSH (requires `DirectSsh` approval).
    DirectSsh,
}

impl Default for ComputeIsolationMode {
    fn default() -> Self {
        Self::Auto
    }
}

/// Optional workspace synchronization strategy before running a remote compile/test job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputeWorkspaceSyncMode {
    /// Run directly on the remote host without shipping local files.
    None,
    /// Export local Git diff / patch from the active project workspace into the remote build dir.
    GitPatch,
    /// Ship a lightweight tar archive of the workspace (excluding `target/`, `node_modules/`, `.git/`).
    Archive,
}

impl Default for ComputeWorkspaceSyncMode {
    fn default() -> Self {
        Self::None
    }
}

/// Scheduling priority hint for an offloaded compute job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputeJobPriority {
    /// Background / yield-friendly priority (`nice -n 10`, Docker `--cpu-shares=256`, Windows `BELOW_NORMAL_PRIORITY_CLASS`).
    Low,
    /// Standard default scheduling priority (Docker `--cpu-shares=1024`).
    Normal,
    /// Elevated scheduling priority where host policy permits (Docker `--cpu-shares=2048`).
    High,
}

impl Default for ComputeJobPriority {
    fn default() -> Self {
        Self::Normal
    }
}

impl ComputeJobPriority {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Normal => "normal",
            Self::High => "high",
        }
    }
}

/// Honest accounting of how each requested resource limit is enforced on the executing host.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ComputeLimitsEnforcement {
    /// Primary enforcement mechanism: `"container_cgroups"`, `"rlimit_and_nice"`, or `"policy_advisory"`.
    pub enforced_by: String,
    /// CPU enforcement posture: `"enforced"`, `"best_effort"`, or `"advisory_only"`.
    pub cpu: String,
    /// Memory enforcement posture: `"enforced"`, `"best_effort"`, or `"advisory_only"`.
    pub memory: String,
    /// Disk enforcement posture: `"enforced"`, `"best_effort"`, or `"advisory_only"`.
    pub disk: String,
    /// Explicit boolean indicating whether disk limits are actively enforced for this job.
    #[serde(default)]
    pub disk_enforced: bool,
    /// Scope of disk enforcement (e.g. `"workspace_cache_and_tmpfs"`, `"sandbox_dir_and_rlimit_fsize"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_enforcement_scope: Option<String>,
    /// Scheduling priority enforcement posture: `"enforced"`, `"default"`, or `"advisory_only"`.
    pub priority: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// Explicit, transparent summary of what an isolation mode actually enforces vs. does NOT isolate.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ComputeIsolationDetails {
    /// Concrete isolation mechanism used:
    /// `"container"`, `"sandbox_dir_seatbelt"`, `"sandbox_dir_bwrap"`, `"sandbox_dir_os_user"`, or `"direct_ssh"`.
    pub mechanism: String,
    /// OS identity executing the command (e.g. `"uid=501 (daemon OS user)"` or `"container uid=1000:1000 (--cap-drop=ALL)"`).
    pub run_as: String,
    /// Concrete controls actively enforced for this job.
    #[serde(default)]
    pub enforces: Vec<String>,
    /// Explicit boundaries NOT isolated by this mode.
    #[serde(default)]
    pub does_not_isolate: Vec<String>,
}

/// Exact manifest describing what `sync_workspace` / `sync_commit` / `sync_archive_path` sends.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceSyncManifest {
    /// `"none"`, `"git_patch"`, `"archive"`, `"git_commit"`, or `"archive_file"`.
    pub mode: String,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_commit: Option<String>,
    #[serde(default)]
    pub includes_git_dir: bool,
    #[serde(default)]
    pub includes_untracked: bool,
    #[serde(default)]
    pub file_count: usize,
    #[serde(default)]
    pub total_bytes: u64,
    #[serde(default)]
    pub payload_bytes: u64,
    /// Relative paths included in the sync payload (capped at 200 entries; check `files_truncated`).
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub files_truncated: bool,
}

/// Per-host compute governance policy, resource caps, availability mode, and kill switch state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComputeHostPolicy {
    #[serde(default)]
    pub compute_mode: HostComputeMode,
    /// Emergency hard stop. When true, all compute jobs are unconditionally blocked/killed.
    #[serde(default)]
    pub kill_switch_engaged: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kill_switch_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kill_switch_engaged_at: Option<DateTime<Utc>>,
    /// True when the human owner is actively using this laptop/workstation (used with `IdleOnly`).
    #[serde(default)]
    pub owner_present: bool,
    /// When `compute_mode == IdleOnly`, automatically cut off running agent jobs if owner returns.
    #[serde(default = "default_true")]
    pub reclaim_on_owner_active: bool,
    /// Whether this host is discoverable in the agent compute catalog.
    #[serde(default = "default_true")]
    pub catalog_visible: bool,
    /// Least-privilege gate: require explicit `compute.catalog` permission before agents see full specs.
    #[serde(default = "default_true")]
    pub catalog_requires_approval: bool,
    /// Allow Tier 1 isolated VM/container/sandbox build offloading on this host.
    #[serde(default = "default_true")]
    pub allow_isolated_builds: bool,
    /// Least-privilege gate: require explicit per-session `isolated_build` approval before
    /// agents can run isolated builds on this host (default true: fail-closed). When disabled
    /// by the host owner (and Strict Mode is off), agents can run isolated builds directly
    /// without Inbox prompts while Direct SSH, Container Engine setup, Kill Switch, Pause/Away
    /// mode, resource caps, and explicit Deny rules remain enforced.
    #[serde(default = "default_true")]
    pub isolated_builds_require_approval: bool,
    /// Allow Tier 2 elevated Direct SSH access requests on this host (default false: fail-closed).
    #[serde(default)]
    pub allow_direct_ssh: bool,
    /// Allow network egress inside isolated build containers (e.g., for `cargo fetch` / `npm ci`).
    #[serde(default)]
    pub allow_container_network: bool,
    /// CPU ceiling percentage reserved for agent compute jobs (10..=100).
    #[serde(default = "default_max_cpu_pct")]
    pub max_cpu_pct: u8,
    /// Optional memory cap in MiB enforced on isolated build containers/sandboxes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_memory_mb: Option<u64>,
    /// Maximum concurrent offloaded compute jobs allowed on this host.
    #[serde(default = "default_max_concurrent_jobs")]
    pub max_concurrent_jobs: u32,
    /// Share of this machine's CPU cores (10..=100) that all running jobs together may use.
    /// `None`: no combined limit, only each job's own `max_cpu_pct`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_cpu_pct: Option<u8>,
    /// Memory in MiB that all running jobs together may use. `None`: no combined limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_memory_mb: Option<u64>,
    /// Disk space in MiB that all running jobs' folders together may use. `None`: no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_disk_mb: Option<u64>,
    /// Default TTL (seconds) for approved `isolated_build` grants on this host.
    #[serde(default = "default_isolated_ttl_secs")]
    pub default_grant_ttl_secs: u64,
    /// Hard ceiling TTL (seconds) for elevated `direct_ssh` grants on this host.
    #[serde(default = "default_direct_ssh_max_ttl_secs")]
    pub max_direct_ssh_ttl_secs: u64,
    /// Optional allowlist of toolchains advertised for this host (empty = all auto-detected).
    #[serde(default)]
    pub allowed_toolchains: Vec<String>,
    /// Default container image for hardened container builds (e.g. `rust:latest`, `ubuntu:24.04`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_container_image: Option<String>,
    /// Optional owner-selected container engine preference (`"auto"`, `"docker_desktop"`, `"wsl_docker"`, `"podman"`, `"colima"`, or `"wsl-docker:<distro>"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_container_runtime: Option<String>,
    /// Optional per-project persistent build cache size cap in MiB (e.g. 16384 for 16 GiB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cache_mb: Option<u64>,
    /// Operator-configured job routing priority (0..=100, default 50). Higher priority machines
    /// are preferred first for offloaded workloads and long builds (`infra_id="auto"` / catalog ranking).
    #[serde(default = "default_job_priority")]
    pub job_priority: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<DateTime<Utc>>,
}

fn default_true() -> bool {
    true
}

fn default_job_priority() -> u8 {
    50
}

fn default_max_cpu_pct() -> u8 {
    75
}

fn default_max_concurrent_jobs() -> u32 {
    2
}

fn default_isolated_ttl_secs() -> u64 {
    3600
}

fn default_direct_ssh_max_ttl_secs() -> u64 {
    1800
}

impl Default for ComputeHostPolicy {
    fn default() -> Self {
        Self {
            compute_mode: HostComputeMode::Active,
            kill_switch_engaged: false,
            kill_switch_reason: None,
            kill_switch_engaged_at: None,
            owner_present: false,
            reclaim_on_owner_active: true,
            catalog_visible: true,
            catalog_requires_approval: true,
            allow_isolated_builds: true,
            isolated_builds_require_approval: true,
            allow_direct_ssh: false,
            allow_container_network: false,
            max_cpu_pct: default_max_cpu_pct(),
            max_memory_mb: None,
            max_concurrent_jobs: default_max_concurrent_jobs(),
            total_cpu_pct: None,
            total_memory_mb: None,
            total_disk_mb: None,
            default_grant_ttl_secs: default_isolated_ttl_secs(),
            max_direct_ssh_ttl_secs: default_direct_ssh_max_ttl_secs(),
            allowed_toolchains: Vec::new(),
            default_container_image: None,
            preferred_container_runtime: None,
            max_cache_mb: None,
            job_priority: default_job_priority(),
            updated_at: None,
        }
    }
}

impl ComputeHostPolicy {
    /// Returns `(accepting_new_jobs, human_readable_reason)`.
    pub fn availability(&self) -> (bool, String) {
        if self.kill_switch_engaged {
            let reason = self
                .kill_switch_reason
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("Emergency kill switch engaged by host owner");
            return (false, format!("cut_off: {reason}"));
        }
        match self.compute_mode {
            HostComputeMode::Paused => (
                false,
                "paused: host owner paused agent compute hosting".to_string(),
            ),
            HostComputeMode::Draining => (
                false,
                "draining: host is draining active workloads and not accepting new jobs"
                    .to_string(),
            ),
            HostComputeMode::IdleOnly => {
                if self.owner_present {
                    (
                        false,
                        "owner_present: host is in Away/Idle-Only mode and owner is currently active"
                            .to_string(),
                    )
                } else {
                    (
                        true,
                        "idle_ready: host owner is away and host is available for agent compute"
                            .to_string(),
                    )
                }
            }
            HostComputeMode::Active => (true, "active: accepting authorized compute jobs".to_string()),
        }
    }
}

/// Hardware, OS, and installed build-toolchain profile probed from a host.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComputeCapabilities {
    pub arch: String,
    pub os: String,
    pub hostname: String,
    pub cpu_cores: u32,
    #[serde(default)]
    pub toolchains: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_vram_mb: Option<u64>,
    /// True ONLY when a container engine (`docker` or `podman`) is actually reachable/running.
    #[serde(default)]
    pub docker_available: bool,
    /// True when the `docker` or `podman` CLI binary is installed on PATH (even if the engine is stopped).
    #[serde(default)]
    pub container_cli_installed: bool,
    /// Explicit alias of `docker_available`: true when `docker info` / `podman info` succeeded.
    #[serde(default)]
    pub container_engine_running: bool,
    /// Active reachable container runtime (`"docker"` or `"podman"`), if running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_runtime: Option<String>,
    /// Optional `DOCKER_HOST` socket URI discovered for a MetroDeck-managed Colima/OrbStack engine
    /// (e.g. `unix:///Users/owner/.colima/metrodeck/docker.sock`) when the default socket is inactive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_docker_host: Option<String>,
    /// Diagnostic note when a container CLI is installed without a running engine (e.g. colima/Docker Desktop stopped).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_engine_note: Option<String>,
    /// True when Linux `bwrap` (bubblewrap) is installed and permitted by host user namespaces.
    #[serde(default)]
    pub bwrap_available: bool,
    /// True when macOS `/usr/bin/sandbox-exec` (Seatbelt) is available to harden `sandbox_dir`.
    #[serde(default)]
    pub seatbelt_available: bool,
    #[serde(default)]
    pub proxmox_available: bool,
    #[serde(default)]
    pub lockai_available: bool,
    pub probed_at: DateTime<Utc>,
}

/// Single time-series sample in a machine's rolling resource utilization history.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelemetryHistoryPoint {
    pub observed_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_usage_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_used_mb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_total_mb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_pct: Option<f64>,
}

/// One station / VM / host entry in the permission-aware Compute Infrastructure Catalog.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComputeCatalogEntry {
    pub infra_id: String,
    pub name: String,
    pub is_local: bool,
    pub mode: ManagedInfraMode,
    pub health: HealthState,
    pub compute_mode: HostComputeMode,
    pub kill_switch_engaged: bool,
    pub accepting_jobs: bool,
    pub availability_reason: String,
    pub owner_present: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<ComputeCapabilities>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute_telemetry: Option<ComputeTelemetry>,
    /// Rolling recent utilization samples collected by the daemon (oldest -> newest).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub telemetry_history: Vec<TelemetryHistoryPoint>,
    /// Active endpoint URL this daemon is currently using to reach this machine (e.g. Tailscale or LAN).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_endpoint: Option<String>,
    /// Active transport route kind for `active_endpoint` (`tailscale`, `netbird`, `lan`, `public`, `local`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_transport: Option<String>,
    #[serde(default)]
    pub supported_isolations: Vec<ComputeIsolationMode>,
    /// Explicit summary of what `sandbox_dir` (or container) actually isolates on this host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation_posture: Option<ComputeIsolationDetails>,
    pub allow_isolated_builds: bool,
    pub allow_direct_ssh: bool,
    pub active_jobs: u32,
    pub max_concurrent_jobs: u32,
    pub max_cpu_pct: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_memory_mb: Option<u64>,
    /// Access tiers the calling agent is currently authorized to use on this host.
    #[serde(default)]
    pub authorized_tiers: Vec<ComputeAccessTier>,
    pub requires_approval_for_isolated: bool,
    pub requires_approval_for_direct_ssh: bool,
    /// Operator-configured job routing priority (0..=100, default 50; higher = preferred first).
    #[serde(default = "default_job_priority")]
    pub job_priority: u8,
    /// Number of active jobs on this machine running >= 60s (helps agents avoid piling long builds onto one PC).
    #[serde(default)]
    pub active_long_jobs: u32,
    /// Concise routing hint for agents (priority tier, slot load, and long-build suitability).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub routing_hint: String,
    /// Suitability score 0..=100 accounting for priority, headroom, availability, and requested toolchains.
    pub recommendation_score: u8,
    #[serde(default)]
    pub tags: Vec<String>,
    /// True if host-brokered SSH is configured on the daemon (raw target/keys are never exposed to agents).
    pub ssh_configured: bool,
}

fn default_catalog_kind() -> String {
    "metrodeck_operator_fleet".to_string()
}

/// Full MetroDeck Operator Fleet catalog response returned to agents (via MCP) and operators (via REST).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComputeCatalogResponse {
    pub ok: bool,
    /// Identifies this catalog as MetroDeck's Operator Fleet (the user's brokered machines),
    /// distinct from any project-specific runtime, deployment, or data-center compute catalog.
    #[serde(default = "default_catalog_kind")]
    pub catalog_kind: String,
    /// Explicit boundary note clarifying that these entries are MetroDeck Operator Fleet machines,
    /// not a project's internal infrastructure or necessarily the session's local environment.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub scope_note: String,
    pub catalog_authorized: bool,
    pub catalog_policy_reason: String,
    #[serde(default)]
    pub entries: Vec<ComputeCatalogEntry>,
    pub gated_station_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_infra_id: Option<String>,
    /// Highest-priority available host recommended specifically for long builds / heavy test suites
    /// (prefers dedicated/remote higher-priority PCs with free slots over local-pc or busy hosts).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_for_long_builds_infra_id: Option<String>,
    /// Plain-language routing summary for agents explaining machine priority order and long-build offloading.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub routing_guidance: String,
    pub generated_at: DateTime<Utc>,
}

/// Lifecycle state of an offloaded compute job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputeJobStatus {
    Queued,
    Syncing,
    Running,
    Succeeded,
    Failed,
    TimedOut,
    KilledBySwitch,
    Cancelled,
}

impl ComputeJobStatus {
    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Queued | Self::Syncing | Self::Running)
    }
}

/// Persisted / live state record for an offloaded compute or elevated SSH job.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComputeJobRecord {
    pub job_id: String,
    pub infra_id: String,
    pub infra_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester_entity_id: Option<String>,
    pub access_tier: ComputeAccessTier,
    pub isolation_used: ComputeIsolationMode,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workdir: Option<String>,
    pub status: ComputeJobStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub stdout_tail: String,
    #[serde(default)]
    pub stderr_tail: String,
    #[serde(default)]
    pub artifacts_fetched: Vec<String>,
    /// Internal wire-only base64 gzipped tar archive used to transfer `fetch_artifacts`
    /// from a remote Operator Fleet host back to the coordinating daemon (stripped before storage).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifacts_archive_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kill_reason: Option<String>,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Hard time limit in seconds enforced by the MetroDeck daemon (auto-kills process group & container on expiry).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_cpus: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_memory_mb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_disk_mb: Option<u64>,
    #[serde(default)]
    pub priority: ComputeJobPriority,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_volume: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits_enforcement: Option<ComputeLimitsEnforcement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation_details: Option<ComputeIsolationDetails>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_manifest: Option<WorkspaceSyncManifest>,
    /// Exact container runtime chosen on the target host (e.g. `"docker"`, `"wsl-docker:Ubuntu"`,
    /// `"wsl-docker-root:Ubuntu"`, `"podman"`), when container isolation was used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_runtime: Option<String>,
    /// MetroDeck daemon version on the target host that executed this job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_version: Option<String>,
}

/// Cryptographically signed, time-bounded approval proof attached by the coordinating daemon
/// when forwarding an operator-approved `isolated_build` job to a remote Operator Fleet host
/// (`/infra/v1/compute/exec`). Bound strictly to the requesting session, target host, tier,
/// capability, rule ID (for revocation), and expiry.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ComputeDelegatedGrant {
    /// Originating `PermissionRule.id` on the coordinating daemon (used for revocation checks).
    pub rule_id: String,
    /// Optional Inbox `ApprovalItem.id` (e.g. `apr_cmp_...`) that created this grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<String>,
    /// Exact requesting agent/session entity ID approved by the operator.
    pub requester_entity_id: String,
    /// Optional project scope of the requesting session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Target host's `infra_id` (e.g. `host-workstation-01a27b77`).
    pub target_infra_id: String,
    /// Target host's name/hostname (e.g. `WORKSTATION`, `Alices-MBP`).
    pub target_host: String,
    /// Approved access tier (remote `/infra/v1/compute/exec` strictly requires `IsolatedBuild`).
    pub access_tier: ComputeAccessTier,
    /// Exact capability granted (e.g. `compute.exec.isolated.host-workstation-01a27b77`).
    pub capability: String,
    /// Optional explicitly approved isolation override (e.g. `SandboxDir` when operator approved host-level setup).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_isolation: Option<ComputeIsolationMode>,
    /// UTC timestamp when this proof was issued (checked against local kill switch watermark).
    pub issued_at: DateTime<Utc>,
    /// Mandatory UTC expiry timestamp (never permanent over the wire).
    pub expires_at: DateTime<Utc>,
    /// Unique CSPRNG anti-replay nonce bound into the signature and checked against a bounded
    /// replay cache on the target host so captured proofs cannot be replayed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jti: Option<String>,
    /// Short-lived proof expiration timestamp (independent of the longer policy rule `expires_at`,
    /// bounded to <= 300s from `issued_at`) preventing multi-day proof replay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof_expires_at: Option<DateTime<Utc>>,
    /// Hex-encoded SHA-256 hash binding the exact dispatched request parameters (`command`,
    /// `container_image`, `max_cpus`, `max_memory_mb`, `max_disk_mb`, `cache_volume`,
    /// `action`, `profile`, `approved_isolation`) so a captured proof cannot be mutated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_binding_sha256: Option<String>,
    /// URL-safe base64 HMAC-SHA256 signature binding all fields above to the peer auth credential.
    pub signature: String,
}

/// Request to execute an offloaded build, compile, or elevated SSH command on a target host.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComputeExecRequest {
    pub infra_id: String,
    pub command: String,
    #[serde(default = "default_exec_tier")]
    pub access_tier: ComputeAccessTier,
    #[serde(default)]
    pub isolation: ComputeIsolationMode,
    #[serde(default)]
    pub sync_workspace: ComputeWorkspaceSyncMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workdir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub fetch_artifacts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester_entity_id: Option<String>,
    /// Optional git patch / diff text provided by the control plane when dispatching over `/infra/v1/compute/exec`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_patch: Option<String>,
    /// When true, wait for the command to finish (up to timeout) before returning; otherwise run asynchronously.
    #[serde(default = "default_true")]
    pub wait: bool,
    /// Optional per-job CPU core limit (clamped to the host policy's CPU ceiling; default = host policy `max_cpu_pct`% of cores).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cpus: Option<f64>,
    /// Optional per-job memory limit in MiB (clamped to host policy `max_memory_mb` if set; default = host policy or 4096 MiB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_memory_mb: Option<u64>,
    /// Optional per-job scratch/cache disk limit in MiB (default = 10240 MiB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_disk_mb: Option<u64>,
    /// Scheduling priority (`low`, `normal`, `high`; default `normal`).
    #[serde(default)]
    pub priority: ComputeJobPriority,
    /// Optional named persistent cache volume mounted at `/cache` (and `$METRODECK_CACHE_DIR`) to preserve build outputs/caches between jobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_volume: Option<String>,
    /// When true, compute and return the `WorkspaceSyncManifest` without executing the command.
    #[serde(default)]
    pub sync_dry_run: bool,
    /// Optional git commit/ref to export cleanly via `git archive <commit>` (excludes untracked files).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_commit: Option<String>,
    /// Optional path to a caller-provided `.tar.gz`/`.tgz`/`.tar` archive inside the workspace to ship directly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_archive_path: Option<String>,
    /// Internal wire payload: base64-encoded gzipped tar archive forwarded to `/infra/v1/compute/exec`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_archive_b64: Option<String>,
    /// Optional signed delegated approval proof attached by the coordinating daemon for remote `/infra/v1/compute/exec`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegated_grant: Option<ComputeDelegatedGrant>,
    /// When true with container isolation and an explicit `container_image`, remove that image
    /// from the host after the job finishes (without `--force` so active jobs are unaffected).
    #[serde(default)]
    pub cleanup_image: bool,
}

fn default_exec_tier() -> ComputeAccessTier {
    ComputeAccessTier::IsolatedBuild
}

/// Request to engage or disengage the instant Compute Kill Switch on a host.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct KillSwitchRequest {
    /// True to engage the emergency kill switch (cut off all agents); false to disengage/resume.
    pub engage: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// When engaging, also revoke active compute permission grants targeting this host (default true).
    #[serde(default = "default_true")]
    pub revoke_grants: bool,
    /// Target compute mode when disengaging (`active` or `idle_only`, defaults to `active`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_mode: Option<HostComputeMode>,
}

/// Result returned after toggling a host's Compute Kill Switch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KillSwitchResponse {
    pub ok: bool,
    pub infra_id: String,
    pub kill_switch_engaged: bool,
    pub compute_mode: HostComputeMode,
    pub jobs_terminated: usize,
    pub grants_revoked: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_notified: Option<bool>,
    pub policy: ComputeHostPolicy,
}

/// For a patch field that can also be cleared: absent leaves it alone (`None`), `null` clears it
/// (`Some(None)`), a value sets it. Plain `Option<Option<T>>` reads `null` as absent.
fn present_or_null<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

/// Patch request to update a host's compute governance policy & resource quotas.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateComputePolicyRequest {
    #[serde(default)]
    pub compute_mode: Option<HostComputeMode>,
    #[serde(default)]
    pub owner_present: Option<bool>,
    #[serde(default)]
    pub reclaim_on_owner_active: Option<bool>,
    #[serde(default)]
    pub catalog_visible: Option<bool>,
    #[serde(default)]
    pub catalog_requires_approval: Option<bool>,
    #[serde(default)]
    pub allow_isolated_builds: Option<bool>,
    #[serde(default)]
    pub isolated_builds_require_approval: Option<bool>,
    #[serde(default)]
    pub allow_direct_ssh: Option<bool>,
    #[serde(default)]
    pub allow_container_network: Option<bool>,
    #[serde(default)]
    pub max_cpu_pct: Option<u8>,
    #[serde(default, deserialize_with = "present_or_null")]
    pub max_memory_mb: Option<Option<u64>>,
    #[serde(default)]
    pub max_concurrent_jobs: Option<u32>,
    /// `Some(None)` removes the combined limit.
    #[serde(default, deserialize_with = "present_or_null")]
    pub total_cpu_pct: Option<Option<u8>>,
    #[serde(default, deserialize_with = "present_or_null")]
    pub total_memory_mb: Option<Option<u64>>,
    #[serde(default, deserialize_with = "present_or_null")]
    pub total_disk_mb: Option<Option<u64>>,
    #[serde(default)]
    pub default_grant_ttl_secs: Option<u64>,
    #[serde(default)]
    pub max_direct_ssh_ttl_secs: Option<u64>,
    #[serde(default)]
    pub allowed_toolchains: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present_or_null")]
    pub default_container_image: Option<Option<String>>,
    #[serde(default)]
    pub preferred_container_runtime: Option<Option<String>>,
    #[serde(default)]
    pub max_cache_mb: Option<Option<u64>>,
    #[serde(default)]
    pub job_priority: Option<u8>,
}

/// Summary of a persistent per-project build cache directory stored on an Operator Fleet host.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComputeCacheEntry {
    pub scope: String,
    pub name: String,
    pub size_bytes: u64,
    pub size_mb: u64,
    pub file_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_at: Option<DateTime<Utc>>,
}

/// Request to clear one or all persistent build caches on an Operator Fleet host.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ClearComputeCacheRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub infra_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub clear_all: bool,
}

/// Signal from a desktop/laptop client indicating whether the human owner is active or away.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OwnerActivityRequest {
    pub owner_present: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Lifecycle action for managing a MetroDeck-provided container engine on an Operator Fleet host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContainerEngineAction {
    /// Inspect installed CLIs, running container engine, and Colima/Podman profile status (read-only).
    Status,
    /// Install (via Homebrew on macOS) and start a dedicated MetroDeck container VM outside the job sandbox.
    Setup,
    /// Start the MetroDeck-managed container VM with configured CPU, memory, and disk caps.
    Start,
    /// Stop the MetroDeck-managed container VM to reclaim RAM and CPU.
    Stop,
    /// Delete the MetroDeck-managed container VM and free its disk image.
    Teardown,
    /// List cached OCI container images currently stored on the host (read-only).
    ListImages,
    /// Delete one named OCI container image from the host (without `--force`).
    RemoveImage,
    /// Prune dangling/untagged container image layers on the host (`docker image prune -f`).
    PruneImages,
}

impl Default for ContainerEngineAction {
    fn default() -> Self {
        Self::Status
    }
}

impl ContainerEngineAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Setup => "setup",
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Teardown => "teardown",
            Self::ListImages => "list_images",
            Self::RemoveImage => "remove_image",
            Self::PruneImages => "prune_images",
        }
    }

    pub fn is_read_only(self) -> bool {
        matches!(self, Self::Status | Self::ListImages)
    }

    pub fn is_image_cleanup(self) -> bool {
        matches!(self, Self::RemoveImage | Self::PruneImages)
    }
}

/// Request to inspect or manage a host's container engine via MetroDeck's allowlisted broker.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContainerEngineRequest {
    pub infra_id: String,
    #[serde(default)]
    pub action: ContainerEngineAction,
    /// Optional CPU core allocation for the container VM (1..=64, clamped to host policy ceiling).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpus: Option<u32>,
    /// Optional memory allocation in GiB for the container VM (1..=256, default 8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_gb: Option<u32>,
    /// Optional virtual disk size in GiB for the container VM (10..=512, default 60).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_gb: Option<u32>,
    /// Optional Colima profile name (default `"metrodeck"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Target OCI container image reference when `action == remove_image` (validated strictly).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester_entity_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Signed delegated authorization proof attached by a coordinator forwarding to a remote host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegated_grant: Option<ComputeDelegatedGrant>,
}

/// Result of inspecting or managing a host's container engine.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContainerEngineResponse {
    pub ok: bool,
    pub infra_id: String,
    pub host_name: String,
    pub os: String,
    pub action: ContainerEngineAction,
    pub profile: String,
    pub container_engine_running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_runtime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docker_host: Option<String>,
    #[serde(default)]
    pub brew_available: bool,
    #[serde(default)]
    pub colima_available: bool,
    #[serde(default)]
    pub lima_available: bool,
    #[serde(default)]
    pub docker_cli_installed: bool,
    #[serde(default)]
    pub podman_cli_installed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configured_cpus: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configured_memory_gb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configured_disk_gb: Option<u32>,
    /// Cached OCI container images reported by `list_images`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<String>,
    pub message: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub output_tail: String,
}
