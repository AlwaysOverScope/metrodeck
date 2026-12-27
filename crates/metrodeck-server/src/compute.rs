//! Compute Infrastructure Catalog, Host Availability / Yield Mode, Emergency Kill Switch,
//! and Hardened Offloaded Execution (Isolated VM/Container/Sandbox vs Elevated Direct SSH).
//!
//! Security Invariants:
//! 1. Fail-closed least privilege: catalog browsing (when `catalog_requires_approval` is set),
//!    isolated build offloading (`compute.exec.isolated.<infra_id>`), and elevated direct box SSH
//!    (`compute.ssh.direct.<infra_id>`) are all evaluated through `PolicyProver`.
//! 2. Zero credential exposure: agents NEVER see SSH private keys, vault tokens, or raw host
//!    credentials. All SSH execution is host-brokered using ephemeral `0600` key files wiped on drop.
//! 3. Unconditional Kill Switch: when `kill_switch_engaged == true` or the host is `Paused` /
//!    `Draining` / `IdleOnly` with `owner_present == true`, ALL compute execution is hard-denied
//!    regardless of active permission rules, and engaging the switch immediately SIGKILLs the
//!    entire process group (`kill -KILL -<pgid>`) of every active job targeting that host.
//! 4. Direct SSH elevation can never be satisfied by a generic `"*"` wildcard rule and requires
//!    explicit host opt-in (`allow_direct_ssh == true`) plus explicit operator approval with TTL.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::{DateTime, Utc};
use metrodeck_policy::{EvalContext, PolicyProver};
use metrodeck_protocol::{
    ComputeAccessTier, ComputeCapabilities, ComputeCatalogEntry, ComputeCatalogResponse,
    ComputeDelegatedGrant, ComputeExecRequest, ComputeHostPolicy, ComputeIsolationMode,
    ComputeJobRecord, ComputeJobStatus, ComputeTelemetry, ComputeWorkspaceSyncMode, HealthState,
    HostComputeMode, InfraAuthMode, KillSwitchRequest, KillSwitchResponse, ManagedInfraMode,
    ManagedInfraSpec, OwnerActivityRequest, PermissionRule, PolicyDecision, PolicyEffect,
    TelemetryHistoryPoint, UpdateComputePolicyRequest,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::watch;

use crate::infra_registry::{
    check_local_infra_auth, classify_endpoint_transport, collect_local_compute_telemetry,
    effective_infra_auth_mode, fetch_remote_infra_telemetry_for_spec, get_local_infra_config,
    get_resolved_infra_endpoint, maybe_persist_infra_telemetry_snapshot,
    resolve_active_infra_base_url, resolve_infra_auth_token_fresh,
    resolve_infra_auth_token_fresh_for_endpoint, shell_single_quote, validate_ssh_target,
    LOCAL_INFRA_SETTING_KEY,
};
use crate::state::AppState;

const MAX_RETAINED_JOBS: usize = 250;
const MAX_TELEMETRY_HISTORY_POINTS: usize = 60;
const MAX_TELEMETRY_TRACKED_MACHINES: usize = 128;
const MIN_TELEMETRY_SAMPLE_GAP_SECS: i64 = 3;
const REMOTE_CAPS_CACHE_TTL_SECS: i64 = 60;
const MAX_OUTPUT_BYTES: usize = 256 * 1024;
const MAX_TIMEOUT_SECS: u64 = 3600;
const MIN_TIMEOUT_SECS: u64 = 5;
const DEFAULT_TIMEOUT_SECS: u64 = 600;
const MAX_PATCH_BYTES: usize = 4 * 1024 * 1024;
const DEFAULT_BUILD_CONTAINER_IMAGE: &str = "ubuntu:24.04";
const DEFAULT_JOB_MEMORY_MB: u64 = 4096;
const DEFAULT_JOB_DISK_MB: u64 = 10_240;
const MAX_DELEGATED_GRANT_TTL_SECS: i64 = 7 * 86_400;
const DELEGATED_GRANT_HMAC_DOMAIN: &str = "metrodeck-compute-delegated-grant-v1:";
const COMPUTE_REVOKED_GRANTS_SETTING_KEY: &str = "compute_revoked_delegated_grants";

/// Drop guard that securely deletes an ephemeral `0600` SSH key file once a brokered command ends.
struct EphemeralFileGuard(Option<PathBuf>);

impl EphemeralFileGuard {
    fn new(path: Option<PathBuf>) -> Self {
        Self(path)
    }

    fn path(&self) -> Option<&Path> {
        self.0.as_deref()
    }
}

impl Drop for EphemeralFileGuard {
    fn drop(&mut self) {
        if let Some(ref p) = self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Drop guard that cleans up an ephemeral local sandbox directory after job completion.
struct EphemeralDirGuard(Option<PathBuf>);

impl EphemeralDirGuard {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }
}

impl Drop for EphemeralDirGuard {
    fn drop(&mut self) {
        if let Some(ref p) = self.0 {
            let _ = std::fs::remove_dir_all(p);
        }
    }
}

struct ActiveJobEntry {
    infra_id: String,
    requester_entity_id: Option<String>,
    cancel_tx: watch::Sender<Option<(ComputeJobStatus, String)>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedRevokedDelegatedGrants {
    #[serde(default)]
    revoked_rule_ids: HashMap<String, DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    revoked_before: Option<DateTime<Utc>>,
}

/// Runtime manager tracking live offloaded compute jobs, kill switch signals, capability caches,
/// delegated grant revocations, and a rolling in-memory telemetry ring buffer per machine (`local-pc` + remote peers).
#[derive(Clone, Default)]
pub struct ComputeManager {
    active: Arc<Mutex<HashMap<String, ActiveJobEntry>>>,
    jobs: Arc<Mutex<VecDeque<ComputeJobRecord>>>,
    local_caps_cache: Arc<Mutex<Option<(DateTime<Utc>, ComputeCapabilities)>>>,
    remote_caps_cache: Arc<Mutex<HashMap<String, (DateTime<Utc>, ComputeCapabilities)>>>,
    telemetry_history: Arc<Mutex<HashMap<String, VecDeque<TelemetryHistoryPoint>>>>,
    revoked_delegated_grants: Arc<Mutex<HashMap<String, DateTime<Utc>>>>,
    delegated_grants_revoked_before: Arc<Mutex<Option<DateTime<Utc>>>>,
}

impl ComputeManager {
    pub fn new() -> Self {
        Self::default()
    }

    fn load_revoked_state_from_store(&self, state: &AppState) {
        if let Ok(Some(saved)) = state
            .store
            .get_system_setting::<PersistedRevokedDelegatedGrants>(
                COMPUTE_REVOKED_GRANTS_SETTING_KEY,
            )
        {
            let now = Utc::now();
            let mut map = self
                .revoked_delegated_grants
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for (k, exp) in saved.revoked_rule_ids {
                if exp > now {
                    map.entry(k).or_insert(exp);
                }
            }
            drop(map);
            if let Some(wb) = saved.revoked_before {
                let mut wm = self
                    .delegated_grants_revoked_before
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if wm.map(|cur| wb > cur).unwrap_or(true) {
                    *wm = Some(wb);
                }
            }
        }
    }

    fn persist_revoked_state_to_store(&self, state: &AppState) {
        let now = Utc::now();
        let revoked_rule_ids = {
            let mut map = self
                .revoked_delegated_grants
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            map.retain(|_, exp| *exp > now);
            map.clone()
        };
        let revoked_before = *self
            .delegated_grants_revoked_before
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _ = state.store.set_system_setting(
            COMPUTE_REVOKED_GRANTS_SETTING_KEY,
            &PersistedRevokedDelegatedGrants {
                revoked_rule_ids,
                revoked_before,
            },
        );
    }

    pub fn record_revoked_delegated_grant(
        &self,
        state: &AppState,
        rule_id: &str,
        expires_at: Option<DateTime<Utc>>,
    ) {
        let clean = rule_id.trim();
        if clean.is_empty() {
            return;
        }
        self.load_revoked_state_from_store(state);
        let retain_until = expires_at
            .unwrap_or_else(|| Utc::now() + chrono::Duration::seconds(MAX_DELEGATED_GRANT_TTL_SECS));
        {
            let mut map = self
                .revoked_delegated_grants
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            map.insert(clean.to_string(), retain_until);
        }
        self.persist_revoked_state_to_store(state);
    }

    pub fn record_kill_switch_revocation_watermark(&self, state: &AppState, at: DateTime<Utc>) {
        self.load_revoked_state_from_store(state);
        {
            let mut wm = self
                .delegated_grants_revoked_before
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if wm.map(|cur| at > cur).unwrap_or(true) {
                *wm = Some(at);
            }
        }
        self.persist_revoked_state_to_store(state);
    }

    pub fn is_delegated_grant_revoked(
        &self,
        state: &AppState,
        rule_id: &str,
        issued_at: DateTime<Utc>,
    ) -> bool {
        self.load_revoked_state_from_store(state);
        if let Some(wm) = *self
            .delegated_grants_revoked_before
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        {
            if issued_at <= wm {
                return true;
            }
        }
        let now = Utc::now();
        let map = self
            .revoked_delegated_grants
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.get(rule_id).is_some_and(|exp| *exp > now)
    }

    /// Record a live resource utilization sample into the per-machine rolling ring buffer.
    /// Samples arriving within `MIN_TELEMETRY_SAMPLE_GAP_SECS` update the newest point in-place
    /// so bursty catalog requests never distort the time axis.
    pub fn record_telemetry_sample(
        &self,
        infra_id: &str,
        telemetry: &ComputeTelemetry,
        observed_at: DateTime<Utc>,
    ) {
        let cpu_usage_pct = telemetry
            .cpu_usage_pct
            .filter(|v| v.is_finite())
            .map(|v| (v.clamp(0.0, 100.0) * 10.0).round() / 10.0);
        let memory_pct = match (telemetry.memory_used_mb, telemetry.memory_total_mb) {
            (Some(used), Some(total)) if total > 0 => {
                let pct = ((used as f64 / total as f64) * 100.0).clamp(0.0, 100.0);
                Some((pct * 10.0).round() / 10.0)
            }
            _ => None,
        };
        let disk_pct = match (telemetry.disk_used_gb, telemetry.disk_total_gb) {
            (Some(used), Some(total)) if total > 0.0 && used.is_finite() && total.is_finite() => {
                let pct = ((used / total) * 100.0).clamp(0.0, 100.0);
                Some((pct * 10.0).round() / 10.0)
            }
            _ => None,
        };
        if cpu_usage_pct.is_none() && memory_pct.is_none() && disk_pct.is_none() {
            return;
        }
        let point = TelemetryHistoryPoint {
            observed_at,
            cpu_usage_pct,
            memory_pct,
            memory_used_mb: telemetry.memory_used_mb,
            memory_total_mb: telemetry.memory_total_mb,
            disk_pct,
        };
        let mut guard = self.telemetry_history.lock().unwrap_or_else(|e| e.into_inner());
        // Hard-cap total tracked machines so long-running daemons never accumulate unbounded RAM
        // even if ephemeral machines or VMs are repeatedly added and deleted.
        if !guard.contains_key(infra_id) && guard.len() >= MAX_TELEMETRY_TRACKED_MACHINES {
            if let Some(oldest_key) = guard
                .iter()
                .min_by_key(|(_, ring)| ring.back().map(|p| p.observed_at))
                .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest_key);
            }
        }
        let ring = guard.entry(infra_id.to_string()).or_default();
        if let Some(last) = ring.back_mut() {
            let delta = observed_at
                .signed_duration_since(last.observed_at)
                .num_seconds();
            if delta < MIN_TELEMETRY_SAMPLE_GAP_SECS {
                *last = point;
                return;
            }
        }
        ring.push_back(point);
        while ring.len() > MAX_TELEMETRY_HISTORY_POINTS {
            ring.pop_front();
        }
    }

    /// Return the rolling telemetry history for `infra_id` (oldest -> newest).
    pub fn telemetry_history(&self, infra_id: &str) -> Vec<TelemetryHistoryPoint> {
        let guard = self.telemetry_history.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .get(infra_id)
            .map(|ring| ring.iter().cloned().collect())
            .unwrap_or_default()
    }

    fn cached_remote_capabilities(&self, infra_id: &str) -> Option<ComputeCapabilities> {
        let guard = self.remote_caps_cache.lock().unwrap_or_else(|e| e.into_inner());
        let (ts, caps) = guard.get(infra_id)?;
        if Utc::now().signed_duration_since(*ts).num_seconds() < REMOTE_CAPS_CACHE_TTL_SECS {
            Some(caps.clone())
        } else {
            None
        }
    }

    fn put_remote_capabilities(&self, infra_id: &str, caps: ComputeCapabilities) {
        let mut guard = self.remote_caps_cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(infra_id.to_string(), (Utc::now(), caps));
    }

    pub fn list_jobs(
        &self,
        infra_id: Option<&str>,
        project_id: Option<&str>,
    ) -> Vec<ComputeJobRecord> {
        let guard = self.jobs.lock().unwrap();
        let mut out: Vec<ComputeJobRecord> = guard
            .iter()
            .filter(|j| {
                infra_id
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|id| j.infra_id == id)
                    .unwrap_or(true)
            })
            .filter(|j| {
                project_id
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|pid| j.project_id.as_deref() == Some(pid))
                    .unwrap_or(true)
            })
            .cloned()
            .collect();
        out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        out
    }

    pub fn get_job(&self, job_id: &str) -> Option<ComputeJobRecord> {
        let guard = self.jobs.lock().unwrap();
        guard.iter().find(|j| j.job_id == job_id).cloned()
    }

    pub fn active_count_for_infra(&self, infra_id: &str) -> u32 {
        let guard = self.active.lock().unwrap();
        guard.values().filter(|e| e.infra_id == infra_id).count() as u32
    }

    pub(crate) fn insert_job(&self, record: ComputeJobRecord) {
        let mut guard = self.jobs.lock().unwrap();
        guard.push_front(record);
        while guard.len() > MAX_RETAINED_JOBS {
            guard.pop_back();
        }
    }

    fn update_job<F>(&self, job_id: &str, f: F) -> Option<ComputeJobRecord>
    where
        F: FnOnce(&mut ComputeJobRecord),
    {
        let mut guard = self.jobs.lock().unwrap();
        if let Some(rec) = guard.iter_mut().find(|j| j.job_id == job_id) {
            f(rec);
            Some(rec.clone())
        } else {
            None
        }
    }

    fn register_active(
        &self,
        job_id: &str,
        infra_id: &str,
        requester_entity_id: Option<String>,
    ) -> watch::Receiver<Option<(ComputeJobStatus, String)>> {
        let (tx, rx) = watch::channel(None);
        let mut guard = self.active.lock().unwrap();
        guard.insert(
            job_id.to_string(),
            ActiveJobEntry {
                infra_id: infra_id.to_string(),
                requester_entity_id,
                cancel_tx: tx,
            },
        );
        rx
    }

    fn unregister_active(&self, job_id: &str) {
        let mut guard = self.active.lock().unwrap();
        guard.remove(job_id);
    }

    /// Immediately terminate all active compute jobs targeting `infra_id`.
    pub fn kill_all_for_infra(
        &self,
        infra_id: &str,
        status: ComputeJobStatus,
        reason: &str,
    ) -> usize {
        let targets: Vec<watch::Sender<Option<(ComputeJobStatus, String)>>> = {
            let guard = self.active.lock().unwrap();
            guard
                .values()
                .filter(|e| e.infra_id == infra_id)
                .map(|e| e.cancel_tx.clone())
                .collect()
        };
        let mut count = 0;
        for tx in targets {
            let _ = tx.send(Some((status, reason.to_string())));
            count += 1;
        }
        count
    }

    /// Cancel a single active compute job. If `requester_entity_id` is supplied (agent caller),
    /// only allows cancelling jobs started by that same agent.
    pub fn cancel_job(
        &self,
        job_id: &str,
        requester_entity_id: Option<&str>,
        reason: &str,
    ) -> Result<bool, String> {
        let tx = {
            let guard = self.active.lock().unwrap();
            let Some(entry) = guard.get(job_id) else {
                return Ok(false);
            };
            if let Some(req_id) = requester_entity_id {
                if entry.requester_entity_id.as_deref() != Some(req_id) {
                    return Err("cannot cancel a compute job started by another session".into());
                }
            }
            entry.cancel_tx.clone()
        };
        let _ = tx.send(Some((ComputeJobStatus::Cancelled, reason.to_string())));
        Ok(true)
    }

    /// Probe local hardware, OS, arch, and installed build toolchains (cached for 60 seconds).
    pub fn probe_local_capabilities(&self) -> ComputeCapabilities {
        {
            let guard = self.local_caps_cache.lock().unwrap();
            if let Some((ts, ref caps)) = *guard {
                if Utc::now().signed_duration_since(ts).num_seconds() < 60 {
                    return caps.clone();
                }
            }
        }

        let caps = detect_local_capabilities_fresh();
        {
            let mut guard = self.local_caps_cache.lock().unwrap();
            *guard = Some((Utc::now(), caps.clone()));
        }
        caps
    }
}

// =============================================================================
// Input Hardening & Policy Evaluation
// =============================================================================

/// Dangerous environment variable prefixes/names that must NEVER be forwarded into build jobs.
const BLOCKED_ENV_EXACT: &[&str] = &[
    "PATH",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "LD_AUDIT",
    "BASH_ENV",
    "ENV",
    "PROMPT_COMMAND",
    "IFS",
    "CDPATH",
    "GLOBIGNORE",
    "NODE_OPTIONS",
    "PYTHONSTARTUP",
    "PYTHONPATH",
    "GIT_SSH_COMMAND",
    "GIT_EXTERNAL_DIFF",
    "RUSTC_WRAPPER",
    "RUSTC_WORKSPACE_WRAPPER",
    "OPENSSL_CONF",
    "ZDOTDIR",
    "SHELLOPTS",
    "PERL5OPT",
    "RUBYOPT",
    "SSH_AUTH_SOCK",
    "SSH_AGENT_PID",
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "GITLAB_TOKEN",
    "BW_SESSION",
    "BWS_ACCESS_TOKEN",
    "OP_SERVICE_ACCOUNT_TOKEN",
    "VAULT_TOKEN",
];

const BLOCKED_ENV_PREFIXES: &[&str] = &[
    "DYLD_",
    "AWS_",
    "AZURE_",
    "GCP_",
    "GOOGLE_APPLICATION_",
    "BITWARDEN_",
    "METRODECK_",
    "AE_",
    "BASH_FUNC_",
];

/// Strip dangerous injection and credential variables from caller-supplied environment overrides.
pub fn sanitize_env_vars(input: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (k, v) in input {
        let key = k.trim();
        if key.is_empty() || key.len() > 64 {
            continue;
        }
        let first = key.chars().next().unwrap_or('0');
        if !(first.is_ascii_alphabetic() || first == '_') {
            continue;
        }
        if !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        if v.len() > 4096 || v.contains('\0') || v.contains('\n') || v.contains('\r') {
            continue;
        }
        let upper = key.to_ascii_uppercase();
        if BLOCKED_ENV_EXACT.iter().any(|b| *b == upper) {
            continue;
        }
        if BLOCKED_ENV_PREFIXES.iter().any(|p| upper.starts_with(p)) {
            continue;
        }
        if upper.starts_with("CARGO_TARGET_") && upper.ends_with("_RUNNER") {
            continue;
        }
        out.insert(key.to_string(), v.clone());
    }
    out
}

/// Validate a relative artifact path to prevent directory traversal, absolute escapes, or shell injection.
pub fn validate_artifact_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 240 {
        return Err("artifact path must be 1..=240 characters".into());
    }
    if trimmed.contains('\0')
        || trimmed.contains('\n')
        || trimmed.contains('\r')
        || trimmed.starts_with('~')
        || trimmed.starts_with('-')
    {
        return Err(format!("artifact path '{trimmed}' contains disallowed characters"));
    }
    if trimmed.chars().any(|c| matches!(c, '`' | '$' | ';' | '|' | '&' | '>' | '<')) {
        return Err(format!("artifact path '{trimmed}' contains shell metacharacters"));
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        return Err(format!("artifact path '{trimmed}' must be relative"));
    }
    let mut normalized = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(part) => normalized.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "artifact path '{trimmed}' must not traverse parent directories"
                ));
            }
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err("artifact path cannot resolve to empty".into());
    }
    Ok(normalized)
}

/// Validate an OCI container image reference against flag/shell injection.
pub fn validate_container_image(raw: &str) -> Result<&str, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 180 {
        return Err("container image must be 1..=180 characters".into());
    }
    if trimmed.starts_with('-') {
        return Err("container image must not start with '-'".into());
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/' | ':' | '@'))
    {
        return Err(format!(
            "container image '{trimmed}' contains disallowed characters"
        ));
    }
    Ok(trimmed)
}

fn validate_infra_id(raw: &str) -> Result<&str, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err("infra_id must be 1..=128 characters".into());
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(format!("invalid infra_id '{trimmed}'"));
    }
    Ok(trimmed)
}

/// Validate a persistent cache volume name (e.g. `ore-cargo-target`).
pub fn validate_cache_volume_name(raw: &str) -> Result<&str, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err("cache_volume must be 1..=64 characters".into());
    }
    if trimmed.contains("..") || trimmed.starts_with('-') || trimmed.starts_with('.') {
        return Err(format!(
            "cache_volume '{trimmed}' must start with an alphanumeric character and cannot contain '..'"
        ));
    }
    let mut chars = trimmed.chars();
    let Some(first) = chars.next() else {
        return Err("cache_volume cannot be empty".into());
    };
    if !first.is_ascii_alphanumeric()
        || !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        return Err(format!(
            "cache_volume '{trimmed}' must match [a-zA-Z0-9][a-zA-Z0-9_.-]*"
        ));
    }
    Ok(trimmed)
}

/// Validate per-job CPU, memory, and disk limits against the host's configured ceilings.
/// Returns `(effective_cpus, effective_memory_mb, effective_disk_mb)`.
pub fn validate_job_resource_limits(
    req: &ComputeExecRequest,
    policy: &ComputeHostPolicy,
) -> Result<(f64, u64, u64), String> {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get() as f64)
        .unwrap_or(2.0);
    let host_cpu_ceiling = ((cores * (policy.max_cpu_pct as f64)) / 100.0).max(0.5);
    let effective_cpus = match req.max_cpus {
        Some(v) => {
            if !v.is_finite() || v < 0.25 || v > 256.0 {
                return Err("max_cpus must be a finite number between 0.25 and 256.0".into());
            }
            v.min(host_cpu_ceiling)
        }
        None => host_cpu_ceiling,
    };

    let effective_memory_mb = match req.max_memory_mb {
        Some(m) => {
            if !(128..=1_048_576).contains(&m) {
                return Err("max_memory_mb must be between 128 and 1048576 MiB".into());
            }
            match policy.max_memory_mb {
                Some(ceiling) => m.min(ceiling),
                None => m,
            }
        }
        None => policy.max_memory_mb.unwrap_or(DEFAULT_JOB_MEMORY_MB),
    };

    let effective_disk_mb = match req.max_disk_mb {
        Some(d) => {
            if !(64..=1_048_576).contains(&d) {
                return Err("max_disk_mb must be between 64 and 1048576 MiB".into());
            }
            d
        }
        None => DEFAULT_JOB_DISK_MB,
    };

    Ok((effective_cpus, effective_memory_mb, effective_disk_mb))
}

fn compute_dir_size_bytes(dir: &Path) -> u64 {
    let mut total: u64 = 0;
    let mut stack = vec![dir.to_path_buf()];
    let mut visited = 0usize;
    while let Some(cur) = stack.pop() {
        if visited > 50_000 {
            break;
        }
        visited += 1;
        let Ok(entries) = std::fs::read_dir(&cur) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(p);
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

fn delegated_grant_signing_key(auth_token: Option<&str>) -> ring::hmac::Key {
    let secret = format!(
        "{DELEGATED_GRANT_HMAC_DOMAIN}{}",
        auth_token
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("disabled")
    );
    ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes())
}

fn delegated_grant_canonical_payload(grant: &ComputeDelegatedGrant) -> String {
    format!(
        "v1\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
        grant.rule_id.trim(),
        grant.approval_id.as_deref().unwrap_or("").trim(),
        grant.requester_entity_id.trim(),
        grant.project_id.as_deref().unwrap_or("").trim(),
        grant.target_infra_id.trim(),
        grant.target_host.trim(),
        grant.access_tier.as_str(),
        grant.capability.trim(),
        grant.issued_at.to_rfc3339(),
        grant.expires_at.to_rfc3339(),
    )
}

/// Sign a `ComputeDelegatedGrant` in-place using the peer auth bearer token shared with the target host.
pub fn sign_delegated_compute_grant(grant: &mut ComputeDelegatedGrant, auth_token: Option<&str>) {
    let payload = delegated_grant_canonical_payload(grant);
    let key = delegated_grant_signing_key(auth_token);
    let sig = ring::hmac::sign(&key, payload.as_bytes());
    grant.signature = URL_SAFE_NO_PAD.encode(sig.as_ref());
}

fn extract_approval_id_from_reason(reason: &str) -> Option<String> {
    reason
        .split_whitespace()
        .find(|w| w.starts_with("apr_"))
        .map(|w| w.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-'))
        .filter(|s| !s.is_empty())
        .map(String::from)
}

fn local_host_display_name(state: &AppState) -> String {
    let caps = state.compute.probe_local_capabilities();
    let h = caps.hostname.trim();
    if !h.is_empty() && !h.eq_ignore_ascii_case("localhost") {
        return h.to_string();
    }
    crate::infra_registry::get_or_create_local_machine_infra_id(state)
}

fn delegated_grant_matches_local_host(
    state: &AppState,
    grant: &ComputeDelegatedGrant,
) -> Result<(), String> {
    let target_id = grant.target_infra_id.trim();
    let target_host = grant.target_host.trim();
    let cap_lower = grant.capability.trim().to_ascii_lowercase();

    let expected_cap_target = format!("compute.exec.isolated.{}", target_id.to_ascii_lowercase());
    if cap_lower != expected_cap_target && cap_lower != "compute.exec.isolated.local-pc" {
        return Err(format!(
            "delegated grant capability '{}' does not match target host '{}'",
            grant.capability, target_id
        ));
    }

    let local_machine_id = crate::infra_registry::get_or_create_local_machine_infra_id(state);
    let local_hostname = state.compute.probe_local_capabilities().hostname;
    let local_short = local_hostname
        .split('.')
        .next()
        .unwrap_or(&local_hostname)
        .trim();
    let target_short = target_host.split('.').next().unwrap_or(target_host).trim();

    let id_matches = !target_id.is_empty()
        && (target_id.eq_ignore_ascii_case(&local_machine_id)
            || (target_id == "local-pc"
                && (target_host.is_empty()
                    || target_host.eq_ignore_ascii_case("local-pc")
                    || target_host.eq_ignore_ascii_case("Local Host (This Machine)")
                    || target_host.eq_ignore_ascii_case(&local_hostname)
                    || (!local_short.is_empty() && target_short.eq_ignore_ascii_case(local_short)))));
    let host_matches = !target_host.is_empty()
        && !local_hostname.is_empty()
        && (target_host.eq_ignore_ascii_case(&local_hostname)
            || (!local_short.is_empty()
                && !target_short.is_empty()
                && target_short.eq_ignore_ascii_case(local_short)));

    if id_matches || host_matches {
        Ok(())
    } else {
        Err(format!(
            "delegated grant targets host '{}' ({}), not this host '{}' ({})",
            target_host, target_id, local_hostname, local_machine_id
        ))
    }
}

/// Strictly verify a signed `ComputeDelegatedGrant` arriving on `/infra/v1/compute/exec`.
pub fn verify_delegated_compute_grant(
    state: &AppState,
    grant: &ComputeDelegatedGrant,
    requested_tier: ComputeAccessTier,
    incoming_requester: Option<&str>,
    provided_bearer_token: Option<&str>,
) -> Result<(), (StatusCode, String)> {
    let host_label = local_host_display_name(state);

    if requested_tier != ComputeAccessTier::IsolatedBuild
        || grant.access_tier != ComputeAccessTier::IsolatedBuild
    {
        return Err((
            StatusCode::FORBIDDEN,
            format!(
                "permission_required on host '{host_label}': delegated grant only authorizes 'isolated_build', not '{}'",
                requested_tier.as_str()
            ),
        ));
    }

    if grant.rule_id.trim().is_empty() {
        return Err((
            StatusCode::FORBIDDEN,
            format!("permission_required on host '{host_label}': delegated grant missing rule_id"),
        ));
    }

    let req_entity = incoming_requester
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            (
                StatusCode::FORBIDDEN,
                format!(
                    "permission_required on host '{host_label}': delegated grant requires requester_entity_id"
                ),
            )
        })?;
    if req_entity != grant.requester_entity_id.trim() {
        return Err((
            StatusCode::FORBIDDEN,
            format!(
                "permission_required on host '{host_label}': delegated grant was issued for session '{}', not '{}'",
                grant.requester_entity_id, req_entity
            ),
        ));
    }

    if let Err(msg) = delegated_grant_matches_local_host(state, grant) {
        return Err((
            StatusCode::FORBIDDEN,
            format!("permission_required on host '{host_label}': {msg}"),
        ));
    }

    let now = Utc::now();
    if grant.issued_at > now + chrono::Duration::seconds(60) {
        return Err((
            StatusCode::FORBIDDEN,
            format!("permission_required on host '{host_label}': delegated grant issued_at is in the future"),
        ));
    }
    if grant.expires_at <= now {
        return Err((
            StatusCode::FORBIDDEN,
            format!("permission_required on host '{host_label}': delegated compute grant has expired"),
        ));
    }
    if grant
        .expires_at
        .signed_duration_since(grant.issued_at)
        .num_seconds()
        > MAX_DELEGATED_GRANT_TTL_SECS + 60
    {
        return Err((
            StatusCode::FORBIDDEN,
            format!("permission_required on host '{host_label}': delegated compute grant TTL exceeds maximum allowed window"),
        ));
    }

    if state
        .compute
        .is_delegated_grant_revoked(state, &grant.rule_id, grant.issued_at)
    {
        return Err((
            StatusCode::FORBIDDEN,
            format!(
                "permission_required on host '{host_label}': delegated compute grant '{}' has been revoked",
                grant.rule_id
            ),
        ));
    }

    let cfg = get_local_infra_config(state);
    let auth_required = if state.config.headless {
        state.config.auth_mode != InfraAuthMode::Disabled
    } else {
        cfg.auth_mode != InfraAuthMode::Disabled
    };
    let clean_tok = provided_bearer_token
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if auth_required && clean_tok.is_none() {
        return Err((
            StatusCode::FORBIDDEN,
            format!(
                "permission_required on host '{host_label}': authenticated peer bearer token required to verify delegated compute grant"
            ),
        ));
    }

    let sig_bytes = URL_SAFE_NO_PAD
        .decode(grant.signature.trim())
        .map_err(|_| {
            (
                StatusCode::FORBIDDEN,
                format!(
                    "permission_required on host '{host_label}': invalid delegated compute grant signature encoding"
                ),
            )
        })?;
    let payload = delegated_grant_canonical_payload(grant);
    let key = delegated_grant_signing_key(clean_tok);
    ring::hmac::verify(&key, payload.as_bytes(), &sig_bytes).map_err(|_| {
        (
            StatusCode::FORBIDDEN,
            format!(
                "permission_required on host '{host_label}': invalid or tampered delegated compute grant signature"
            ),
        )
    })?;

    Ok(())
}

/// Best-effort remote notification when a `compute.exec.isolated.<infra_id>` rule is revoked or
/// deleted on the coordinating daemon so target hosts immediately reject any replayed proof.
pub async fn notify_remote_delegated_grant_revoked(state: &AppState, rule: &PermissionRule) {
    let cap_lower = rule.capability.trim().to_ascii_lowercase();
    let Some(target_infra_id) = cap_lower.strip_prefix("compute.exec.isolated.") else {
        return;
    };
    if target_infra_id.is_empty() || target_infra_id == "*" || target_infra_id == "local-pc" {
        return;
    }
    let Ok(spec) = state.store.get_managed_infra(target_infra_id) else {
        return;
    };
    let active_ep = get_resolved_infra_endpoint(&spec.id)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| spec.endpoint.clone());
    let base = active_ep.trim().trim_end_matches('/');
    if base.is_empty() || crate::extensions::validate_outbound_http_url(base, &[]).is_err() {
        return;
    }
    let Ok(http) = crate::net_security::build_lan_http_client(Duration::from_secs(3), false) else {
        return;
    };
    let body = json!({
        "rule_id": rule.id,
        "expires_at": rule.expires_at,
    });
    let mut r = http
        .post(format!("{base}/infra/v1/compute/grants/revoke"))
        .json(&body);
    if let Some(tok) = resolve_infra_auth_token_fresh(state, &spec, false).await {
        r = r.bearer_auth(tok);
    }
    let _ = r.send().await;
}

/// Evaluate least-privilege compute authorization via `PolicyProver`.
///
/// Extra hardening for `ComputeAccessTier::DirectSsh`:
/// - Generic `"*"` capability wildcard rules are stripped before evaluation so a broad
///   tool allow rule can NEVER accidentally grant direct SSH access to a machine.
pub fn check_compute_authorization(
    state: &AppState,
    requester_entity_id: Option<&str>,
    project_id: Option<&str>,
    tier: ComputeAccessTier,
    infra_id: Option<&str>,
) -> PolicyDecision {
    let mut rules = state.store.list_permission_rules().unwrap_or_default();
    if tier == ComputeAccessTier::DirectSsh {
        // Direct SSH elevation MUST have an explicit compute.ssh.* allow rule — never wildcard "*".
        rules.retain(|r| {
            r.effect == PolicyEffect::Deny
                || r.capability.trim().to_ascii_lowercase().starts_with("compute.ssh.")
        });
    }

    let cap = tier.capability_for(infra_id);
    let ctx = EvalContext {
        entity_id: requester_entity_id,
        entity_kind: Some("agent"),
        role: None,
        project_id,
        capability: &cap,
    };
    let decision = PolicyProver::evaluate(&ctx, &rules, None, Utc::now());
    if decision.effect == PolicyEffect::Allow {
        return decision;
    }

    // For Catalog queries scoped to a specific station, also accept a global `compute.catalog` grant.
    if tier == ComputeAccessTier::Catalog && infra_id.is_some() {
        let global_ctx = EvalContext {
            entity_id: requester_entity_id,
            entity_kind: Some("agent"),
            role: None,
            project_id,
            capability: "compute.catalog",
        };
        let global_dec = PolicyProver::evaluate(&global_ctx, &rules, None, Utc::now());
        if global_dec.effect == PolicyEffect::Allow {
            return global_dec;
        }
    }

    decision
}

/// Revoke all persisted compute `PermissionRule`s targeting `infra_id` (used when engaging Kill Switch).
pub fn revoke_compute_grants_for_infra(state: &AppState, infra_id: &str) -> usize {
    let Ok(rules) = state.store.list_permission_rules() else {
        return 0;
    };
    let isolated_cap = ComputeAccessTier::IsolatedBuild.capability_for(Some(infra_id));
    let ssh_cap = ComputeAccessTier::DirectSsh.capability_for(Some(infra_id));
    let catalog_cap = ComputeAccessTier::Catalog.capability_for(Some(infra_id));
    let mut revoked = 0;
    for rule in rules {
        if rule.effect == PolicyEffect::Deny {
            continue;
        }
        let cap = rule.capability.trim().to_ascii_lowercase();
        if cap == isolated_cap.to_ascii_lowercase()
            || cap == ssh_cap.to_ascii_lowercase()
            || cap == catalog_cap.to_ascii_lowercase()
            || cap == "compute.exec.isolated.*"
            || cap == "compute.ssh.direct.*"
            || cap == "compute.exec.*"
            || cap == "compute.ssh.*"
            || cap == "compute.*"
            || cap == "*"
        {
            if state.store.delete_permission_rule(&rule.id).is_ok() {
                revoked += 1;
            }
        }
    }
    revoked
}

// =============================================================================
// Local Capability Detection
// =============================================================================

fn which_exists(bin: &str) -> bool {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(bin);
            if candidate.is_file() {
                return true;
            }
            #[cfg(windows)]
            {
                let exe = dir.join(format!("{bin}.exe"));
                if exe.is_file() {
                    return true;
                }
            }
        }
    }
    false
}

fn detect_local_capabilities_fresh() -> ComputeCapabilities {
    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(1);
    let hostname = std::process::Command::new("hostname")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "localhost".into());

    let probes: &[(&str, &str)] = &[
        ("cargo", "rust"),
        ("rustc", "rustc"),
        ("node", "node"),
        ("npm", "npm"),
        ("pnpm", "pnpm"),
        ("python3", "python3"),
        ("go", "go"),
        ("gcc", "gcc"),
        ("clang", "clang"),
        ("cmake", "cmake"),
        ("make", "make"),
        ("java", "java"),
        ("javac", "jdk"),
        ("gradle", "gradle"),
        ("adb", "android-adb"),
        ("docker", "docker"),
        ("podman", "podman"),
        ("git", "git"),
        ("rsync", "rsync"),
    ];

    let mut toolchains = Vec::new();
    for (bin, label) in probes {
        if which_exists(bin) && !toolchains.iter().any(|t: &String| t == label) {
            toolchains.push((*label).to_string());
        }
    }
    if std::env::var_os("ANDROID_HOME").is_some()
        || std::env::var_os("ANDROID_SDK_ROOT").is_some()
    {
        if !toolchains.iter().any(|t| t == "android-sdk") {
            toolchains.push("android-sdk".into());
        }
    }

    let docker_available = which_exists("docker") || which_exists("podman");
    let lockai_available = which_exists("lock-ai");
    let proxmox_available = which_exists("qm") || which_exists("pvesh");

    // Best-effort NVIDIA GPU detection (fast timeout via non-blocking check)
    let (gpu_name, gpu_vram_mb) = if which_exists("nvidia-smi") {
        std::process::Command::new("nvidia-smi")
            .args([
                "--query-gpu=name,memory.total",
                "--format=csv,noheader,nounits",
            ])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| {
                let line = String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .next()?
                    .trim()
                    .to_string();
                let mut parts = line.split(',').map(str::trim);
                let name = parts.next()?.to_string();
                let vram = parts.next().and_then(|v| v.parse::<u64>().ok());
                if name.is_empty() {
                    None
                } else {
                    Some((Some(name), vram))
                }
            })
            .unwrap_or((None, None))
    } else {
        (None, None)
    };

    ComputeCapabilities {
        arch: std::env::consts::ARCH.to_string(),
        os: std::env::consts::OS.to_string(),
        hostname,
        cpu_cores,
        toolchains,
        gpu_name,
        gpu_vram_mb,
        docker_available,
        proxmox_available,
        lockai_available,
        probed_at: Utc::now(),
    }
}

// =============================================================================
// Host Policy Persistence & Kill Switch Controls
// =============================================================================

pub fn apply_compute_policy_patch(policy: &mut ComputeHostPolicy, req: &UpdateComputePolicyRequest) {
    if let Some(mode) = req.compute_mode {
        policy.compute_mode = mode;
        if mode != HostComputeMode::Paused {
            policy.kill_switch_engaged = false;
            policy.kill_switch_reason = None;
        }
    }
    if let Some(owner_present) = req.owner_present {
        policy.owner_present = owner_present;
    }
    if let Some(reclaim) = req.reclaim_on_owner_active {
        policy.reclaim_on_owner_active = reclaim;
    }
    if let Some(vis) = req.catalog_visible {
        policy.catalog_visible = vis;
    }
    if let Some(cat_req) = req.catalog_requires_approval {
        policy.catalog_requires_approval = cat_req;
    }
    if let Some(allow_iso) = req.allow_isolated_builds {
        policy.allow_isolated_builds = allow_iso;
    }
    if let Some(allow_ssh) = req.allow_direct_ssh {
        policy.allow_direct_ssh = allow_ssh;
    }
    if let Some(allow_net) = req.allow_container_network {
        policy.allow_container_network = allow_net;
    }
    if let Some(cpu) = req.max_cpu_pct {
        policy.max_cpu_pct = cpu.clamp(10, 100);
    }
    if let Some(mem_opt) = req.max_memory_mb {
        policy.max_memory_mb = mem_opt.map(|m| m.clamp(256, 1_048_576));
    }
    if let Some(jobs) = req.max_concurrent_jobs {
        policy.max_concurrent_jobs = jobs.clamp(1, 32);
    }
    if let Some(ttl) = req.default_grant_ttl_secs {
        policy.default_grant_ttl_secs = ttl.clamp(60, 86_400 * 7);
    }
    if let Some(max_ssh_ttl) = req.max_direct_ssh_ttl_secs {
        policy.max_direct_ssh_ttl_secs = max_ssh_ttl.clamp(60, 86_400);
    }
    if let Some(ref tc) = req.allowed_toolchains {
        policy.allowed_toolchains = tc
            .iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
    }
    if let Some(ref img_opt) = req.default_container_image {
        policy.default_container_image = img_opt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|s| validate_container_image(s).ok())
            .map(String::from);
    }
    policy.updated_at = Some(Utc::now());
}

/// Persist updated `ComputeHostPolicy` for `local-pc` (syncing both `LocalHostInfraConfig` and
/// the matching `local-pc` `ManagedInfraSpec` if present) and auto-reclaim active jobs if paused
/// or if `IdleOnly && owner_present && reclaim_on_owner_active`.
pub fn update_local_compute_policy(
    state: &AppState,
    req: &UpdateComputePolicyRequest,
) -> Result<(ComputeHostPolicy, usize), String> {
    let mut cfg = get_local_infra_config(state);
    apply_compute_policy_patch(&mut cfg.compute_policy, req);
    cfg.updated_at = Utc::now();

    state
        .store
        .set_system_setting(LOCAL_INFRA_SETTING_KEY, &cfg)
        .map_err(|e| e.to_string())?;

    if let Ok(mut spec) = state.store.get_managed_infra("local-pc") {
        spec.compute_policy = cfg.compute_policy.clone();
        spec.updated_at = Utc::now();
        let _ = state.store.upsert_managed_infra(spec);
    }
    let machine_id = crate::infra_registry::get_or_create_local_machine_infra_id(state);
    if let Ok(mut peer_spec) = state.store.get_managed_infra(&machine_id) {
        peer_spec.compute_policy = cfg.compute_policy.clone();
        peer_spec.updated_at = Utc::now();
        let _ = state.store.upsert_managed_infra(peer_spec);
    } else if !cfg.enabled
        && matches!(
            req.compute_mode,
            Some(HostComputeMode::Active | HostComputeMode::IdleOnly)
        )
        && !cfg.compute_policy.kill_switch_engaged
    {
        // When the operator explicitly marks this machine Available ("Always" / "Idle Only")
        // while signed into an OIDC account, auto-enable secure OIDC peer hosting so their
        // other machines immediately see this host in Direct Machines & Collab.
        crate::infra_registry::ensure_auto_local_hosting_for_account(state);
    }

    let mut terminated = 0usize;
    let should_reclaim = cfg.compute_policy.kill_switch_engaged
        || cfg.compute_policy.compute_mode == HostComputeMode::Paused
        || (cfg.compute_policy.compute_mode == HostComputeMode::IdleOnly
            && cfg.compute_policy.owner_present
            && cfg.compute_policy.reclaim_on_owner_active);
    if should_reclaim {
        let reason = if cfg.compute_policy.compute_mode == HostComputeMode::IdleOnly
            && cfg.compute_policy.owner_present
        {
            "Host owner returned (IdleOnly auto-reclaim)"
        } else {
            "Host compute policy switched to paused/cut-off"
        };
        terminated = state
            .compute
            .kill_all_for_infra("local-pc", ComputeJobStatus::KilledBySwitch, reason);
    }

    let _ = state.store.append_event(
        "compute.policy_updated",
        Some("local-pc".into()),
        None,
        json!({
            "infra_id": "local-pc",
            "policy": cfg.compute_policy,
            "jobs_terminated": terminated,
        }),
    );

    Ok((cfg.compute_policy, terminated))
}

/// Engage or disengage the instant Compute Kill Switch on `local-pc` or any remote `ManagedInfraSpec`.
pub async fn set_host_kill_switch(
    state: &AppState,
    infra_id: &str,
    req: &KillSwitchRequest,
) -> Result<KillSwitchResponse, String> {
    let clean_id = validate_infra_id(infra_id)?;
    let now = Utc::now();
    let reason = req
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Emergency kill switch engaged by host owner")
        .to_string();

    let (policy, remote_infra): (ComputeHostPolicy, Option<ManagedInfraSpec>) =
        if clean_id == "local-pc" {
            let mut cfg = get_local_infra_config(state);
            if req.engage {
                cfg.compute_policy.kill_switch_engaged = true;
                cfg.compute_policy.compute_mode = HostComputeMode::Paused;
                cfg.compute_policy.kill_switch_reason = Some(reason.clone());
                cfg.compute_policy.kill_switch_engaged_at = Some(now);
            } else {
                cfg.compute_policy.kill_switch_engaged = false;
                cfg.compute_policy.kill_switch_reason = None;
                cfg.compute_policy.kill_switch_engaged_at = None;
                cfg.compute_policy.compute_mode =
                    req.resume_mode.unwrap_or(HostComputeMode::Active);
            }
            cfg.compute_policy.updated_at = Some(now);
            cfg.updated_at = now;
            state
                .store
                .set_system_setting(LOCAL_INFRA_SETTING_KEY, &cfg)
                .map_err(|e| e.to_string())?;
            if let Ok(mut spec) = state.store.get_managed_infra("local-pc") {
                spec.compute_policy = cfg.compute_policy.clone();
                spec.updated_at = now;
                let _ = state.store.upsert_managed_infra(spec);
            }
            (cfg.compute_policy, None)
        } else {
            let mut spec = state
                .store
                .get_managed_infra(clean_id)
                .map_err(|_| format!("managed infra '{clean_id}' not found"))?;
            if req.engage {
                spec.compute_policy.kill_switch_engaged = true;
                spec.compute_policy.compute_mode = HostComputeMode::Paused;
                spec.compute_policy.kill_switch_reason = Some(reason.clone());
                spec.compute_policy.kill_switch_engaged_at = Some(now);
            } else {
                spec.compute_policy.kill_switch_engaged = false;
                spec.compute_policy.kill_switch_reason = None;
                spec.compute_policy.kill_switch_engaged_at = None;
                spec.compute_policy.compute_mode =
                    req.resume_mode.unwrap_or(HostComputeMode::Active);
            }
            spec.compute_policy.updated_at = Some(now);
            spec.updated_at = now;
            let (saved, _) = state
                .store
                .upsert_managed_infra(spec)
                .map_err(|e| e.to_string())?;
            let pol = saved.compute_policy.clone();
            (pol, Some(saved))
        };

    let mut jobs_terminated = 0usize;
    let mut grants_revoked = 0usize;
    if req.engage {
        jobs_terminated = state.compute.kill_all_for_infra(
            clean_id,
            ComputeJobStatus::KilledBySwitch,
            &reason,
        );
        if req.revoke_grants {
            grants_revoked = revoke_compute_grants_for_infra(state, clean_id);
            if clean_id == "local-pc" {
                state
                    .compute
                    .record_kill_switch_revocation_watermark(state, now);
            }
        }
    }

    // Best-effort remote notification so a remote MetroDeck station engages its own local Kill Switch too.
    let mut remote_notified = None;
    if let Some(ref infra) = remote_infra {
        let base = infra.endpoint.trim().trim_end_matches('/');
        if !base.is_empty()
            && crate::extensions::validate_outbound_http_url(base, &[]).is_ok()
        {
            let client = crate::net_security::build_lan_http_client(Duration::from_secs(4), false);
            if let Ok(http) = client {
                let mut r = http
                    .post(format!("{base}/infra/v1/compute/kill-switch"))
                    .json(req);
                if let Some(tok) = resolve_infra_auth_token_fresh(state, infra, false).await {
                    r = r.bearer_auth(tok);
                }
                remote_notified = Some(
                    r.send()
                        .await
                        .map(|resp| resp.status().is_success())
                        .unwrap_or(false),
                );
            }
        }
    }

    let _ = state.store.append_event(
        "compute.kill_switch",
        Some(clean_id.to_string()),
        None,
        json!({
            "infra_id": clean_id,
            "engage": req.engage,
            "reason": if req.engage { Some(&reason) } else { None },
            "compute_mode": policy.compute_mode,
            "jobs_terminated": jobs_terminated,
            "grants_revoked": grants_revoked,
            "remote_notified": remote_notified,
        }),
    );

    Ok(KillSwitchResponse {
        ok: true,
        infra_id: clean_id.to_string(),
        kill_switch_engaged: policy.kill_switch_engaged,
        compute_mode: policy.compute_mode,
        jobs_terminated,
        grants_revoked,
        remote_notified,
        policy,
    })
}

// =============================================================================
// Permission-Aware Compute Infrastructure Catalog
// =============================================================================

#[derive(Debug, Clone, Default)]
pub struct CatalogQueryOptions {
    pub requester_entity_id: Option<String>,
    pub project_id: Option<String>,
    pub toolchain: Option<String>,
    pub min_memory_mb: Option<u64>,
    pub include_paused: bool,
    /// True for operator REST UI calls (always sees full fleet); false for agent MCP calls.
    pub operator_mode: bool,
}

fn score_catalog_entry(
    health: HealthState,
    accepting_jobs: bool,
    active_jobs: u32,
    max_concurrent_jobs: u32,
    telemetry: Option<&metrodeck_protocol::ComputeTelemetry>,
    caps: Option<&ComputeCapabilities>,
    requested_toolchain: Option<&str>,
    min_memory_mb: Option<u64>,
    supported_isolations: &[ComputeIsolationMode],
) -> u8 {
    if !accepting_jobs || health == HealthState::Offline || active_jobs >= max_concurrent_jobs {
        return 0;
    }

    let mut score: i32 = match health {
        HealthState::Healthy => 55,
        HealthState::Warning => 35,
        HealthState::Unknown => 30,
        HealthState::Critical | HealthState::Offline => 0,
    };
    if score == 0 {
        return 0;
    }

    if let Some(t) = telemetry {
        if let Some(cpu) = t.cpu_usage_pct {
            let free_cpu = (100.0 - cpu).clamp(0.0, 100.0);
            score += ((free_cpu / 100.0) * 15.0) as i32;
        }
        if let (Some(total), Some(used)) = (t.memory_total_mb, t.memory_used_mb) {
            let free_mb = total.saturating_sub(used);
            if let Some(req_mem) = min_memory_mb {
                if free_mb < req_mem {
                    score -= 30;
                } else {
                    score += 10;
                }
            } else if total > 0 {
                score += (((free_mb as f64) / (total as f64)) * 10.0) as i32;
            }
        }
    }

    if let Some(tc) = requested_toolchain
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let tc_lower = tc.to_ascii_lowercase();
        let has_tc = caps
            .map(|c| {
                c.toolchains
                    .iter()
                    .any(|t| t.to_ascii_lowercase().contains(&tc_lower))
            })
            .unwrap_or(false);
        if has_tc {
            score += 15;
        } else {
            score -= 15;
        }
    }

    if supported_isolations
        .iter()
        .any(|m| matches!(m, ComputeIsolationMode::Vm | ComputeIsolationMode::Container))
    {
        score += 10;
    }

    score.clamp(0, 100) as u8
}

async fn fetch_remote_capabilities(
    state: &AppState,
    infra: &ManagedInfraSpec,
    http: &reqwest::Client,
) -> Option<ComputeCapabilities> {
    if let Some(cached) = state.compute.cached_remote_capabilities(&infra.id) {
        return Some(cached);
    }
    let base = resolve_active_infra_base_url(state, infra).await;
    let base = base.trim().trim_end_matches('/');
    if base.is_empty() || (!base.starts_with("http://") && !base.starts_with("https://")) {
        return None;
    }
    // Security (SRV-R6-H1): Pre-validate target URL before reqwest so literal metadata IPs
    // (169.254.169.254, [fd00:ec2::254], 100.100.100.200, etc.) are blocked before TCP dial.
    if crate::extensions::validate_outbound_http_url(base, &[]).is_err() {
        return None;
    }
    let send_once = |tok: Option<String>| {
        let mut req = http.get(format!("{base}/infra/v1/compute/capabilities"));
        if let Some(t) = tok {
            if !t.is_empty() {
                req = req.bearer_auth(t);
            }
        }
        req.send()
    };
    let tok = resolve_infra_auth_token_fresh_for_endpoint(state, infra, base, false).await;
    let mut resp = send_once(tok).await.ok()?;
    if !resp.status().is_success() && effective_infra_auth_mode(infra) == InfraAuthMode::Oidc {
        if let Ok(Some(fresh_tok)) = tokio::time::timeout(
            Duration::from_secs(4),
            resolve_infra_auth_token_fresh_for_endpoint(state, infra, base, true),
        )
        .await
        {
            if let Ok(retry_resp) = send_once(Some(fresh_tok)).await {
                resp = retry_resp;
            }
        }
    }
    if !resp.status().is_success() {
        return None;
    }
    let body = resp.json::<Value>().await.ok()?;
    let caps = if let Some(caps_val) = body.get("capabilities") {
        serde_json::from_value::<ComputeCapabilities>(caps_val.clone()).ok()
    } else {
        serde_json::from_value::<ComputeCapabilities>(body).ok()
    }?;
    state.compute.put_remote_capabilities(&infra.id, caps.clone());
    Some(caps)
}

pub async fn build_compute_catalog(
    state: &AppState,
    opts: &CatalogQueryOptions,
) -> ComputeCatalogResponse {
    let local_cfg = get_local_infra_config(state);
    let managed_infras = state.store.list_managed_infras().unwrap_or_default();
    let snapshots = state.store.list_infra_snapshots().unwrap_or_default();

    let global_catalog_decision = if opts.operator_mode {
        PolicyDecision {
            effect: PolicyEffect::Allow,
            matched_rule_id: None,
            reason: "operator mode".into(),
        }
    } else {
        check_compute_authorization(
            state,
            opts.requester_entity_id.as_deref(),
            opts.project_id.as_deref(),
            ComputeAccessTier::Catalog,
            None,
        )
    };

    let mut entries: Vec<ComputeCatalogEntry> = Vec::new();
    let mut gated_station_count = 0usize;

    let http = crate::net_security::build_lan_http_client(Duration::from_secs(3), false).ok();

    // Helper to check if caller can inspect a specific host in the catalog.
    let can_view_host = |infra_id: &str, policy: &ComputeHostPolicy, strict_mode: bool| -> bool {
        if opts.operator_mode {
            return true;
        }
        if !policy.catalog_visible {
            return false;
        }
        if !policy.catalog_requires_approval && !strict_mode {
            return true;
        }
        if global_catalog_decision.effect == PolicyEffect::Allow {
            return true;
        }
        check_compute_authorization(
            state,
            opts.requester_entity_id.as_deref(),
            opts.project_id.as_deref(),
            ComputeAccessTier::Catalog,
            Some(infra_id),
        )
        .effect
            == PolicyEffect::Allow
    };

    // 1. Local PC Station (`local-pc`)
    {
        let policy = &local_cfg.compute_policy;
        let visible = can_view_host("local-pc", policy, false);
        if !visible {
            if policy.catalog_visible {
                gated_station_count += 1;
            }
        } else {
            let (accepting, avail_reason) = policy.availability();
            if opts.include_paused || accepting || opts.operator_mode {
                let mut caps = state.compute.probe_local_capabilities();
                if !policy.allowed_toolchains.is_empty() {
                    caps.toolchains
                        .retain(|t| policy.allowed_toolchains.contains(&t.to_ascii_lowercase()));
                }
                let telemetry = tokio::task::spawn_blocking(collect_local_compute_telemetry)
                    .await
                    .unwrap_or_else(|_| collect_local_compute_telemetry());
                state
                    .compute
                    .record_telemetry_sample("local-pc", &telemetry, Utc::now());
                let telemetry_history = state.compute.telemetry_history("local-pc");
                let mut supported = Vec::new();
                if policy.allow_isolated_builds {
                    if caps.docker_available {
                        supported.push(ComputeIsolationMode::Container);
                    }
                    if caps.lockai_available || caps.proxmox_available {
                        supported.push(ComputeIsolationMode::Vm);
                    }
                    supported.push(ComputeIsolationMode::SandboxDir);
                }
                if policy.allow_direct_ssh {
                    supported.push(ComputeIsolationMode::DirectSsh);
                }

                let active_jobs = state.compute.active_count_for_infra("local-pc");
                let mut authorized_tiers = vec![ComputeAccessTier::Catalog];
                let iso_ok = opts.operator_mode
                    || check_compute_authorization(
                        state,
                        opts.requester_entity_id.as_deref(),
                        opts.project_id.as_deref(),
                        ComputeAccessTier::IsolatedBuild,
                        Some("local-pc"),
                    )
                    .effect
                        == PolicyEffect::Allow;
                if iso_ok && policy.allow_isolated_builds {
                    authorized_tiers.push(ComputeAccessTier::IsolatedBuild);
                }
                let ssh_ok = opts.operator_mode
                    || check_compute_authorization(
                        state,
                        opts.requester_entity_id.as_deref(),
                        opts.project_id.as_deref(),
                        ComputeAccessTier::DirectSsh,
                        Some("local-pc"),
                    )
                    .effect
                        == PolicyEffect::Allow;
                if ssh_ok && policy.allow_direct_ssh {
                    authorized_tiers.push(ComputeAccessTier::DirectSsh);
                }

                let score = score_catalog_entry(
                    HealthState::Healthy,
                    accepting,
                    active_jobs,
                    policy.max_concurrent_jobs,
                    Some(&telemetry),
                    Some(&caps),
                    opts.toolchain.as_deref(),
                    opts.min_memory_mb,
                    &supported,
                );

                entries.push(ComputeCatalogEntry {
                    infra_id: "local-pc".into(),
                    name: "Local Host (This Machine)".into(),
                    is_local: true,
                    mode: ManagedInfraMode::LocalHosted,
                    health: HealthState::Healthy,
                    compute_mode: policy.compute_mode,
                    kill_switch_engaged: policy.kill_switch_engaged,
                    accepting_jobs: accepting && active_jobs < policy.max_concurrent_jobs,
                    availability_reason: avail_reason,
                    owner_present: policy.owner_present,
                    capabilities: Some(caps),
                    compute_telemetry: Some(telemetry),
                    telemetry_history,
                    active_endpoint: None,
                    active_transport: Some("local".into()),
                    supported_isolations: supported,
                    allow_isolated_builds: policy.allow_isolated_builds,
                    allow_direct_ssh: policy.allow_direct_ssh,
                    active_jobs,
                    max_concurrent_jobs: policy.max_concurrent_jobs,
                    max_cpu_pct: policy.max_cpu_pct,
                    max_memory_mb: policy.max_memory_mb,
                    authorized_tiers,
                    requires_approval_for_isolated: !iso_ok,
                    requires_approval_for_direct_ssh: !ssh_ok,
                    recommendation_score: score,
                    tags: vec!["local".into(), "host".into()],
                    ssh_configured: false,
                });
            }
        }
    }

    // 2. Remote Managed Infras (VMs, Homelab Servers, Cloud Control Planes, Shared Hosts)
    // Concurrently fetch live telemetry + (cached) capabilities for all non-offline peers so
    // the Machines resource utilization graph always shows homelab & peers without stalling.
    let mut visible_remote_infras: Vec<&ManagedInfraSpec> = Vec::new();
    for infra in &managed_infras {
        if crate::infra_registry::is_self_machine_infra(state, infra) {
            continue;
        }
        let policy = &infra.compute_policy;
        let visible = can_view_host(&infra.id, policy, infra.strict_mode);
        if !visible {
            if policy.catalog_visible {
                gated_station_count += 1;
            }
            continue;
        }
        let (accepting, _) = policy.availability();
        if !opts.include_paused && !accepting && !opts.operator_mode {
            continue;
        }
        visible_remote_infras.push(infra);
    }

    let mut live_remote_data: HashMap<String, (Option<ComputeCapabilities>, Option<ComputeTelemetry>)> =
        HashMap::new();
    if let Some(ref client) = http {
        let mut set = tokio::task::JoinSet::new();
        for infra in &visible_remote_infras {
            if infra.health == HealthState::Offline {
                continue;
            }
            let st = state.clone();
            let inf = (*infra).clone();
            let cl = client.clone();
            let prev_obs = snapshots
                .iter()
                .find(|s| s.node_id == inf.id || s.name.eq_ignore_ascii_case(&inf.name))
                .map(|s| s.observed_at);
            set.spawn(async move {
                let (caps, telem_res) = tokio::join!(
                    fetch_remote_capabilities(&st, &inf, &cl),
                    fetch_remote_infra_telemetry_for_spec(&st, &inf, &cl),
                );
                let live_telem = telem_res.map(|(compute, raw)| {
                    st.compute
                        .record_telemetry_sample(&inf.id, &compute, Utc::now());
                    maybe_persist_infra_telemetry_snapshot(&st, &inf, &compute, &raw, prev_obs);
                    compute
                });
                (inf.id, caps, live_telem)
            });
        }
        while let Some(res) = set.join_next().await {
            if let Ok((id, caps, telem)) = res {
                live_remote_data.insert(id, (caps, telem));
            }
        }
    }

    for infra in visible_remote_infras {
        let policy = &infra.compute_policy;
        let (accepting, avail_reason) = policy.availability();

        let snap = snapshots
            .iter()
            .find(|s| s.node_id == infra.id || s.name.eq_ignore_ascii_case(&infra.name));

        let (mut caps, live_telemetry) = live_remote_data
            .remove(&infra.id)
            .unwrap_or((None, None));

        if let Some(ref mut c) = caps {
            if !policy.allowed_toolchains.is_empty() {
                c.toolchains
                    .retain(|t| policy.allowed_toolchains.contains(&t.to_ascii_lowercase()));
            }
        }

        let ssh_configured = resolve_ssh_target_for_infra(infra).is_some();
        let mut supported = Vec::new();
        if policy.allow_isolated_builds {
            if infra.drivers.iter().any(|d| d == "proxmox" || d == "cloud_vm" || d == "lock-ai")
                || caps.as_ref().map(|c| c.proxmox_available || c.lockai_available).unwrap_or(false)
            {
                supported.push(ComputeIsolationMode::Vm);
            }
            if infra.drivers.iter().any(|d| d == "docker")
                || caps.as_ref().map(|c| c.docker_available).unwrap_or(false)
            {
                supported.push(ComputeIsolationMode::Container);
            }
            supported.push(ComputeIsolationMode::SandboxDir);
        }
        if policy.allow_direct_ssh && ssh_configured {
            supported.push(ComputeIsolationMode::DirectSsh);
        }

        let active_jobs = state.compute.active_count_for_infra(&infra.id);
        let mut authorized_tiers = vec![ComputeAccessTier::Catalog];
        let iso_ok = opts.operator_mode
            || check_compute_authorization(
                state,
                opts.requester_entity_id.as_deref(),
                opts.project_id.as_deref(),
                ComputeAccessTier::IsolatedBuild,
                Some(&infra.id),
            )
            .effect
                == PolicyEffect::Allow;
        if iso_ok && policy.allow_isolated_builds {
            authorized_tiers.push(ComputeAccessTier::IsolatedBuild);
        }
        let ssh_ok = opts.operator_mode
            || check_compute_authorization(
                state,
                opts.requester_entity_id.as_deref(),
                opts.project_id.as_deref(),
                ComputeAccessTier::DirectSsh,
                Some(&infra.id),
            )
            .effect
                == PolicyEffect::Allow;
        if ssh_ok && policy.allow_direct_ssh && ssh_configured {
            authorized_tiers.push(ComputeAccessTier::DirectSsh);
        }

        let telemetry = live_telemetry.or_else(|| snap.and_then(|s| s.compute.clone()));
        if let (Some(t), Some(s)) = (&telemetry, snap) {
            // Seed history ring buffer with stored snapshot if ring buffer is still empty
            if state.compute.telemetry_history(&infra.id).is_empty() {
                state
                    .compute
                    .record_telemetry_sample(&infra.id, t, s.observed_at);
            }
        }
        let telemetry_history = state.compute.telemetry_history(&infra.id);
        let active_endpoint = get_resolved_infra_endpoint(&infra.id);
        let active_transport = active_endpoint
            .as_deref()
            .map(|u| classify_endpoint_transport(u).to_string());
        let score = score_catalog_entry(
            infra.health,
            accepting,
            active_jobs,
            policy.max_concurrent_jobs,
            telemetry.as_ref(),
            caps.as_ref(),
            opts.toolchain.as_deref(),
            opts.min_memory_mb,
            &supported,
        );

        entries.push(ComputeCatalogEntry {
            infra_id: infra.id.clone(),
            name: infra.name.clone(),
            is_local: false,
            mode: infra.mode,
            health: infra.health,
            compute_mode: policy.compute_mode,
            kill_switch_engaged: policy.kill_switch_engaged,
            accepting_jobs: accepting
                && infra.health != HealthState::Offline
                && active_jobs < policy.max_concurrent_jobs,
            availability_reason: avail_reason,
            owner_present: policy.owner_present,
            capabilities: caps,
            compute_telemetry: telemetry,
            telemetry_history,
            active_endpoint,
            active_transport,
            supported_isolations: supported,
            allow_isolated_builds: policy.allow_isolated_builds,
            allow_direct_ssh: policy.allow_direct_ssh,
            active_jobs,
            max_concurrent_jobs: policy.max_concurrent_jobs,
            max_cpu_pct: policy.max_cpu_pct,
            max_memory_mb: policy.max_memory_mb,
            authorized_tiers,
            requires_approval_for_isolated: !iso_ok,
            requires_approval_for_direct_ssh: !ssh_ok,
            recommendation_score: score,
            tags: infra.tags.clone(),
            ssh_configured,
        });
    }

    entries.sort_by(|a, b| {
        b.recommendation_score
            .cmp(&a.recommendation_score)
            .then_with(|| a.is_local.cmp(&b.is_local))
            .then_with(|| a.name.cmp(&b.name))
    });

    let recommended_infra_id = entries
        .iter()
        .find(|e| e.accepting_jobs && e.recommendation_score > 0)
        .map(|e| e.infra_id.clone());

    let catalog_authorized = opts.operator_mode
        || global_catalog_decision.effect == PolicyEffect::Allow
        || !entries.is_empty();

    let catalog_policy_reason = if opts.operator_mode {
        "Operator view: all MetroDeck Operator Fleet hosts visible".into()
    } else if gated_station_count > 0 && entries.is_empty() {
        format!(
            "Permission required: {gated_station_count} MetroDeck Operator Fleet host(s) are gated. Call operator_fleet_request_access(access_tier='catalog', reason='...') to prompt the operator for fleet catalog access."
        )
    } else if gated_station_count > 0 {
        format!(
            "Showing {} visible MetroDeck Operator Fleet host(s); {} additional host(s) require catalog approval.",
            entries.len(),
            gated_station_count
        )
    } else {
        "MetroDeck Operator Fleet catalog access authorized".into()
    };

    ComputeCatalogResponse {
        ok: true,
        catalog_kind: "metrodeck_operator_fleet".into(),
        scope_note: "MetroDeck Operator Fleet: operator-managed personal, homelab, and shared machines registered in MetroDeck. This is NOT a project's own application, deployment, or data-center compute catalog, and does not represent resources inside your current session's target environment unless the operator explicitly says so.".into(),
        catalog_authorized,
        catalog_policy_reason,
        entries,
        gated_station_count,
        recommended_infra_id,
        generated_at: Utc::now(),
    }
}

fn resolve_ssh_target_for_infra(infra: &ManagedInfraSpec) -> Option<String> {
    infra
        .ssh_target
        .as_deref()
        .or_else(|| infra.metadata.get("ssh_target").map(String::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

fn resolve_project_workspace_dir(state: &AppState, project_id: Option<&str>) -> Option<PathBuf> {
    let pid = project_id?.trim();
    if pid.is_empty() {
        return None;
    }
    let proj = state.store.get_project(pid).ok()?;
    let raw = proj.workspace_seed.as_deref()?.trim();
    if raw.is_empty() {
        return None;
    }
    let p = PathBuf::from(raw);
    if p.is_dir() {
        Some(p)
    } else {
        None
    }
}

async fn export_project_git_patch(ws_dir: &Path) -> Result<String, String> {
    let out = Command::new("git")
        .args(["diff", "HEAD"])
        .current_dir(ws_dir)
        .output()
        .await
        .map_err(|e| format!("git diff failed: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    if out.stdout.len() > MAX_PATCH_BYTES {
        return Err(format!(
            "git patch exceeds {} MiB safety limit",
            MAX_PATCH_BYTES / (1024 * 1024)
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

// =============================================================================
// Child Process Execution with Process-Group Kill Switch
// =============================================================================

fn kill_process_group(pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(p) = pid {
        if p <= 1 || p == std::process::id() {
            return;
        }
        // On Linux, verify via /proc/<pid>/stat that the child is truly its own process-group
        // leader (pgid == pid) and distinct from our daemon's process group before signaling -pgid.
        #[cfg(target_os = "linux")]
        {
            let pgid_of = |target_pid: u32| -> Option<u32> {
                let raw = std::fs::read_to_string(format!("/proc/{target_pid}/stat")).ok()?;
                let rparen = raw.rfind(')')?;
                let fields: Vec<&str> = raw[rparen + 1..].split_whitespace().collect();
                // fields[0]=state, fields[1]=ppid, fields[2]=pgrp
                fields.get(2)?.parse::<u32>().ok()
            };
            let own_pgid = pgid_of(std::process::id());
            let target_pgid = pgid_of(p);
            if target_pgid != Some(p) || target_pgid == own_pgid {
                return;
            }
        }
        let _ = std::process::Command::new("kill")
            .args(["-s", "KILL", "--", &format!("-{p}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
    }
}

async fn read_bounded_stream<R: tokio::io::AsyncRead + Unpin>(mut reader: R) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.len() > MAX_OUTPUT_BYTES {
                    let overflow = buf.len() - MAX_OUTPUT_BYTES;
                    buf.drain(..overflow);
                }
            }
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&buf).to_string()
}

#[derive(Debug)]
struct ExecOutcome {
    status: ComputeJobStatus,
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
    kill_reason: Option<String>,
    error: Option<String>,
}

async fn spawn_and_watch_command(
    mut cmd: Command,
    timeout: Duration,
    mut cancel_rx: watch::Receiver<Option<(ComputeJobStatus, String)>>,
    stdin_payload: Option<Vec<u8>>,
) -> ExecOutcome {
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    if stdin_payload.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return ExecOutcome {
                status: ComputeJobStatus::Failed,
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                kill_reason: None,
                error: Some(format!("failed to spawn compute process: {e}")),
            };
        }
    };

    if let Some(payload) = stdin_payload {
        if let Some(mut stdin) = child.stdin.take() {
            tokio::spawn(async move {
                let _ = stdin.write_all(&payload).await;
                let _ = stdin.shutdown().await;
            });
        }
    }

    let pid = child.id();
    let stdout_task = child
        .stdout
        .take()
        .map(|s| tokio::spawn(read_bounded_stream(s)));
    let stderr_task = child
        .stderr
        .take()
        .map(|s| tokio::spawn(read_bounded_stream(s)));

    // Check if already cancelled before awaiting (bind outside `if let` so watch::Ref drops before `.await`)
    let pre_cancel = cancel_rx.borrow().clone();
    if let Some((status, reason)) = pre_cancel {
        kill_process_group(pid);
        let _ = child.kill().await;
        let _ = child.wait().await;
        let stdout = match stdout_task {
            Some(t) => t.await.unwrap_or_default(),
            None => String::new(),
        };
        let stderr = match stderr_task {
            Some(t) => t.await.unwrap_or_default(),
            None => String::new(),
        };
        return ExecOutcome {
            status,
            exit_code: None,
            stdout,
            stderr,
            kill_reason: Some(reason),
            error: None,
        };
    }

    let sleep = tokio::time::sleep(timeout);
    tokio::pin!(sleep);

    let (status, exit_code, kill_reason, error) = tokio::select! {
        res = child.wait() => {
            match res {
                Ok(exit) => {
                    let code = exit.code();
                    if exit.success() {
                        (ComputeJobStatus::Succeeded, code, None, None)
                    } else {
                        (ComputeJobStatus::Failed, code, None, None)
                    }
                }
                Err(e) => (ComputeJobStatus::Failed, None, None, Some(format!("wait failed: {e}"))),
            }
        }
        _ = &mut sleep => {
            kill_process_group(pid);
            let _ = child.kill().await;
            let _ = child.wait().await;
            (
                ComputeJobStatus::TimedOut,
                None,
                Some(format!("compute job exceeded {}s timeout", timeout.as_secs())),
                Some(format!("timed out after {}s", timeout.as_secs())),
            )
        }
        _ = cancel_rx.changed() => {
            let cancel_val = cancel_rx.borrow().clone();
            let (st, reason) = cancel_val
                .unwrap_or((ComputeJobStatus::Cancelled, "cancelled".into()));
            kill_process_group(pid);
            let _ = child.kill().await;
            let _ = child.wait().await;
            (st, None, Some(reason), None)
        }
    };

    let stdout = match stdout_task {
        Some(t) => t.await.unwrap_or_default(),
        None => String::new(),
    };
    let stderr = match stderr_task {
        Some(t) => t.await.unwrap_or_default(),
        None => String::new(),
    };

    ExecOutcome {
        status,
        exit_code,
        stdout,
        stderr,
        kill_reason,
        error,
    }
}

// =============================================================================
// Hardened Offloaded Compute Execution Engine
// =============================================================================

/// Start (and optionally await) a hardened offloaded compute or elevated SSH job.
///
/// Enforces:
/// 1. Target host lookup & health check
/// 2. Unconditional Kill Switch / Host Availability Mode check
/// 3. Host policy check (`allow_isolated_builds` / `allow_direct_ssh` + `max_concurrent_jobs`)
/// 4. `PolicyProver` fail-closed authorization (unless `operator_bypass == true`)
/// 5. Input & environment sanitization + process-group kill switch tracking + immutable audit log
pub async fn start_compute_job(
    state: &AppState,
    req: ComputeExecRequest,
    operator_bypass: bool,
) -> Result<ComputeJobRecord, (StatusCode, String)> {
    start_compute_job_inner(state, req, operator_bypass, None, None).await
}

async fn start_compute_job_inner(
    state: &AppState,
    req: ComputeExecRequest,
    operator_bypass: bool,
    verified_delegated: Option<ComputeDelegatedGrant>,
    remote_caller_host_label: Option<String>,
) -> Result<ComputeJobRecord, (StatusCode, String)> {
    let infra_id = validate_infra_id(&req.infra_id)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?
        .to_string();
    let command_text = req.command.trim().to_string();
    if command_text.is_empty() || command_text.len() > 16_384 {
        return Err((
            StatusCode::BAD_REQUEST,
            "command must be 1..=16384 characters".into(),
        ));
    }

    // Validate requested artifact paths upfront before touching any host
    let mut validated_artifacts = Vec::new();
    for art in &req.fetch_artifacts {
        let norm =
            validate_artifact_path(art).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
        validated_artifacts.push(norm);
    }

    if let Some(ref img) = req.container_image {
        validate_container_image(img).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    }

    let validated_cache_volume = match req.cache_volume.as_deref() {
        Some(raw) if !raw.trim().is_empty() => Some(
            validate_cache_volume_name(raw)
                .map_err(|e| (StatusCode::BAD_REQUEST, e))?
                .to_string(),
        ),
        _ => None,
    };

    let timeout_secs = req
        .timeout_secs
        .unwrap_or(DEFAULT_TIMEOUT_SECS)
        .clamp(MIN_TIMEOUT_SECS, MAX_TIMEOUT_SECS);
    let safe_env = sanitize_env_vars(&req.env);

    // 1. Resolve target host policy & metadata
    let is_local = infra_id == "local-pc";
    let (infra_name, policy, remote_spec): (String, ComputeHostPolicy, Option<ManagedInfraSpec>) =
        if is_local {
            let cfg = get_local_infra_config(state);
            ("Local Host (This Machine)".into(), cfg.compute_policy, None)
        } else {
            let spec = state
                .store
                .get_managed_infra(&infra_id)
                .map_err(|_| {
                    (
                        StatusCode::NOT_FOUND,
                        format!("compute host '{infra_id}' not found"),
                    )
                })?;
            if spec.health == HealthState::Offline {
                return Err((
                    StatusCode::SERVICE_UNAVAILABLE,
                    format!("compute host '{}' is offline", spec.name),
                ));
            }
            let name = spec.name.clone();
            let pol = spec.compute_policy.clone();
            (name, pol, Some(spec))
        };

    let (effective_cpus, effective_memory_mb, effective_disk_mb) =
        validate_job_resource_limits(&req, &policy)
            .map_err(|e| (StatusCode::BAD_REQUEST, e))?;

    // 2. Unconditional Kill Switch & Host Availability Mode check (cannot be bypassed by rules!)
    let (accepting, avail_reason) = policy.availability();
    if !accepting {
        let _ = state.store.append_event(
            "compute.denied",
            Some(infra_id.clone()),
            req.project_id.clone(),
            json!({
                "infra_id": infra_id,
                "reason": avail_reason,
                "access_tier": req.access_tier,
                "requester": req.requester_entity_id,
            }),
        );
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            format!("host_paused_or_cut_off: '{infra_name}' is not accepting compute jobs ({avail_reason})"),
        ));
    }

    // 3. Host Policy Tier & Concurrency Check
    match req.access_tier {
        ComputeAccessTier::Catalog => {
            return Err((
                StatusCode::BAD_REQUEST,
                "access_tier for compute execution must be 'isolated_build' or 'direct_ssh'".into(),
            ));
        }
        ComputeAccessTier::IsolatedBuild => {
            if !policy.allow_isolated_builds {
                return Err((
                    StatusCode::FORBIDDEN,
                    format!(
                        "host '{infra_name}' does not permit isolated build offloading (allow_isolated_builds=false)"
                    ),
                ));
            }
        }
        ComputeAccessTier::DirectSsh => {
            if !policy.allow_direct_ssh {
                return Err((
                    StatusCode::FORBIDDEN,
                    format!(
                        "host '{infra_name}' has Direct SSH elevation disabled (allow_direct_ssh=false). Enable it in Machines settings first."
                    ),
                ));
            }
            if is_local {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "direct_ssh tier is only valid for remote SSH hosts/VMs; use isolated_build on local-pc".into(),
                ));
            }
        }
    }

    let active_count = state.compute.active_count_for_infra(&infra_id);
    if active_count >= policy.max_concurrent_jobs {
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            format!(
                "host '{infra_name}' is at max_concurrent_jobs ({}/{})",
                active_count, policy.max_concurrent_jobs
            ),
        ));
    }

    // 4. Fail-Closed PolicyProver Authorization Check
    let mut matched_rule_for_delegation: Option<PermissionRule> = None;
    if !operator_bypass {
        let dec = check_compute_authorization(
            state,
            req.requester_entity_id.as_deref(),
            req.project_id.as_deref(),
            req.access_tier,
            Some(&infra_id),
        );
        if let Some(ref delegated) = verified_delegated {
            // Explicit local Deny rules on the target host ALWAYS override a delegated grant!
            if dec.effect == PolicyEffect::Deny && dec.matched_rule_id.is_some() {
                return Err((
                    StatusCode::FORBIDDEN,
                    format!(
                        "permission_required on host '{}': explicitly denied by local policy ({})",
                        remote_caller_host_label.as_deref().unwrap_or(&infra_name),
                        dec.reason
                    ),
                ));
            }
            let delegated_dec = check_compute_authorization(
                state,
                Some(&delegated.requester_entity_id),
                delegated.project_id.as_deref(),
                req.access_tier,
                Some(&infra_id),
            );
            if delegated_dec.effect == PolicyEffect::Deny && delegated_dec.matched_rule_id.is_some()
            {
                return Err((
                    StatusCode::FORBIDDEN,
                    format!(
                        "permission_required on host '{}': explicitly denied by local policy ({})",
                        remote_caller_host_label.as_deref().unwrap_or(&infra_name),
                        delegated_dec.reason
                    ),
                ));
            }
        } else if dec.effect != PolicyEffect::Allow {
            let _ = state.store.append_event(
                "compute.denied",
                Some(infra_id.clone()),
                req.project_id.clone(),
                json!({
                    "infra_id": infra_id,
                    "access_tier": req.access_tier,
                    "reason": dec.reason,
                    "requester": req.requester_entity_id,
                }),
            );
            if let Some(ref host_label) = remote_caller_host_label {
                return Err((
                    StatusCode::FORBIDDEN,
                    format!(
                        "permission_required on host '{host_label}': {} — host '{host_label}' has no active allow rule or valid delegated approval for this session",
                        dec.reason
                    ),
                ));
            }
            return Err((
                StatusCode::FORBIDDEN,
                format!(
                    "permission_required: {} — call operator_fleet_request_access(access_tier='{}', infra_id='{}', reason='...') to request operator approval",
                    dec.reason,
                    req.access_tier.as_str(),
                    infra_id
                ),
            ));
        } else if let Some(ref rid) = dec.matched_rule_id {
            matched_rule_for_delegation = state
                .store
                .list_permission_rules()
                .ok()
                .and_then(|rules| rules.into_iter().find(|r| r.id == *rid));
        }
    }

    // Resolve concrete isolation mode (SRV-R4-C4: fail closed on unsupported VM mode
    // and reject agent isolation downgrades on container-enforced hosts).
    let isolation_used = match req.access_tier {
        ComputeAccessTier::DirectSsh => ComputeIsolationMode::DirectSsh,
        ComputeAccessTier::IsolatedBuild => match req.isolation {
            ComputeIsolationMode::DirectSsh => {
                return Err((
                    StatusCode::FORBIDDEN,
                    "isolation='direct_ssh' requires access_tier='direct_ssh' elevation".into(),
                ));
            }
            ComputeIsolationMode::Vm => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "VM isolation is not yet supported on this host; select container or explicit sandbox_dir".into(),
                ));
            }
            ComputeIsolationMode::Auto => {
                // Security (SRV-R5-M2): When docker/podman is available on the target host,
                // default Auto to Container isolation (falling back to DEFAULT_BUILD_CONTAINER_IMAGE)
                // even when `policy.default_container_image` is None.
                let docker_available = if is_local {
                    state.compute.probe_local_capabilities().docker_available
                } else {
                    remote_spec.as_ref().is_some_and(|s| {
                        s.drivers.iter().any(|d| {
                            d.eq_ignore_ascii_case("docker") || d.eq_ignore_ascii_case("podman")
                        })
                    })
                };
                if docker_available
                    || req.container_image.is_some()
                    || policy.default_container_image.is_some()
                {
                    ComputeIsolationMode::Container
                } else {
                    ComputeIsolationMode::SandboxDir
                }
            }
            ComputeIsolationMode::SandboxDir => {
                let docker_available = if is_local {
                    state.compute.probe_local_capabilities().docker_available
                } else {
                    remote_spec.as_ref().is_some_and(|s| {
                        s.drivers.iter().any(|d| {
                            d.eq_ignore_ascii_case("docker") || d.eq_ignore_ascii_case("podman")
                        })
                    })
                };
                // Security (SRV-R5-M2): Treat container isolation as enforced whenever docker/podman
                // is available, even if `policy.default_container_image` is None.
                let container_enforced = docker_available;
                if !operator_bypass && container_enforced {
                    return Err((
                        StatusCode::FORBIDDEN,
                        "isolation downgrade to 'sandbox_dir' is forbidden on a container-enabled host; use 'container' or 'auto'".into(),
                    ));
                }
                ComputeIsolationMode::SandboxDir
            }
            ComputeIsolationMode::Container => {
                if is_local && !state.compute.probe_local_capabilities().docker_available {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        "container isolation requested, but neither docker nor podman is available on this host".into(),
                    ));
                }
                ComputeIsolationMode::Container
            }
        },
        ComputeAccessTier::Catalog => unreachable!(),
    };

    let job_id = format!("cjob_{}", &crate::short_id::random_hex(12));
    let now = Utc::now();

    // Build an unsigned delegated approval proof whenever forwarding an approved IsolatedBuild
    // to a remote Operator Fleet host (signed with the live peer auth credential inside
    // `run_remote_compute_job`).
    let outbound_delegated_grant = if !is_local && req.access_tier == ComputeAccessTier::IsolatedBuild {
        remote_spec.as_ref().map(|spec| {
            let default_exp =
                now + chrono::Duration::seconds(policy.default_grant_ttl_secs as i64);
            let max_exp = now + chrono::Duration::seconds(MAX_DELEGATED_GRANT_TTL_SECS);
            let (rule_id, approval_id, expires_at) = if let Some(ref rule) =
                matched_rule_for_delegation
            {
                let exp = rule.expires_at.unwrap_or(default_exp).min(max_exp);
                (
                    rule.id.clone(),
                    extract_approval_id_from_reason(&rule.reason),
                    exp,
                )
            } else {
                let op_exp =
                    (now + chrono::Duration::seconds(timeout_secs as i64 + 120)).min(max_exp);
                (format!("op_{job_id}"), None, op_exp)
            };
            let requester_id = req
                .requester_entity_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("operator")
                .to_string();
            ComputeDelegatedGrant {
                rule_id,
                approval_id,
                requester_entity_id: requester_id,
                project_id: req.project_id.clone(),
                target_infra_id: spec.id.clone(),
                target_host: spec.name.clone(),
                access_tier: ComputeAccessTier::IsolatedBuild,
                capability: ComputeAccessTier::IsolatedBuild.capability_for(Some(&spec.id)),
                issued_at: now,
                expires_at,
                signature: String::new(),
            }
        })
    } else {
        None
    };

    let record = ComputeJobRecord {
        job_id: job_id.clone(),
        infra_id: infra_id.clone(),
        infra_name: infra_name.clone(),
        project_id: req.project_id.clone(),
        requester_entity_id: req.requester_entity_id.clone(),
        access_tier: req.access_tier,
        isolation_used,
        command: command_text.clone(),
        workdir: req.workdir.clone(),
        status: ComputeJobStatus::Queued,
        exit_code: None,
        stdout_tail: String::new(),
        stderr_tail: String::new(),
        artifacts_fetched: Vec::new(),
        error: None,
        kill_reason: None,
        created_at: now,
        started_at: None,
        finished_at: None,
        duration_ms: None,
        effective_cpus: Some((effective_cpus * 100.0).round() / 100.0),
        effective_memory_mb: Some(effective_memory_mb),
        effective_disk_mb: Some(effective_disk_mb),
        cache_volume: validated_cache_volume.clone(),
    };

    state.compute.insert_job(record.clone());
    let cancel_rx = state.compute.register_active(
        &job_id,
        &infra_id,
        req.requester_entity_id.clone(),
    );

    let _ = state.store.append_event(
        "compute.job_started",
        Some(infra_id.clone()),
        req.project_id.clone(),
        json!({
            "job_id": job_id,
            "infra_id": infra_id,
            "infra_name": infra_name,
            "access_tier": req.access_tier,
            "isolation_used": isolation_used,
            "requester_entity_id": req.requester_entity_id,
            "delegated_rule_id": verified_delegated.as_ref().map(|g| g.rule_id.as_str()),
            "delegated_requester": verified_delegated.as_ref().map(|g| g.requester_entity_id.as_str()),
            "effective_cpus": record.effective_cpus,
            "effective_memory_mb": record.effective_memory_mb,
            "effective_disk_mb": record.effective_disk_mb,
            "cache_volume": record.cache_volume,
            "command_preview": command_text.chars().take(200).collect::<String>(),
        }),
    );

    let state_bg = state.clone();
    let job_id_bg = job_id.clone();
    let mut req_bg = req.clone();
    req_bg.cache_volume = validated_cache_volume;
    req_bg.delegated_grant = outbound_delegated_grant;
    let handle = tokio::spawn(async move {
        let started = Utc::now();
        state_bg.compute.update_job(&job_id_bg, |j| {
            j.status = ComputeJobStatus::Running;
            j.started_at = Some(started);
        });

        let (outcome, fetched) = if is_local {
            run_local_compute_job(
                &state_bg,
                &job_id_bg,
                &req_bg,
                &policy,
                isolation_used,
                &safe_env,
                &validated_artifacts,
                effective_cpus,
                effective_memory_mb,
                effective_disk_mb,
                Duration::from_secs(timeout_secs),
                cancel_rx,
            )
            .await
        } else if let Some(ref spec) = remote_spec {
            run_remote_compute_job(
                &state_bg,
                &job_id_bg,
                spec,
                &req_bg,
                &policy,
                isolation_used,
                &safe_env,
                &validated_artifacts,
                Duration::from_secs(timeout_secs),
                cancel_rx,
            )
            .await
        } else {
            (
                ExecOutcome {
                    status: ComputeJobStatus::Failed,
                    exit_code: None,
                    stdout: String::new(),
                    stderr: String::new(),
                    kill_reason: None,
                    error: Some("target host disappeared".into()),
                },
                Vec::new(),
            )
        };

        let finished = Utc::now();
        let duration_ms = finished
            .signed_duration_since(started)
            .num_milliseconds()
            .max(0) as u64;

        let final_rec = state_bg.compute.update_job(&job_id_bg, |j| {
            j.status = outcome.status;
            j.exit_code = outcome.exit_code;
            j.stdout_tail = outcome.stdout;
            j.stderr_tail = outcome.stderr;
            j.artifacts_fetched = fetched;
            j.kill_reason = outcome.kill_reason;
            j.error = outcome.error;
            j.finished_at = Some(finished);
            j.duration_ms = Some(duration_ms);
        });
        state_bg.compute.unregister_active(&job_id_bg);

        if let Some(ref rec) = final_rec {
            let _ = state_bg.store.append_event(
                "compute.job_finished",
                Some(rec.infra_id.clone()),
                rec.project_id.clone(),
                json!({
                    "job_id": rec.job_id,
                    "infra_id": rec.infra_id,
                    "status": rec.status,
                    "exit_code": rec.exit_code,
                    "duration_ms": rec.duration_ms,
                    "kill_reason": rec.kill_reason,
                    "error": rec.error,
                }),
            );
        }
    });

    if req.wait {
        let _ = handle.await;
        Ok(state
            .compute
            .get_job(&job_id)
            .unwrap_or(record))
    } else {
        Ok(record)
    }
}

const MAX_ARTIFACT_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ARTIFACT_TOTAL_BYTES: u64 = 256 * 1024 * 1024;

#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "arm",
        target_arch = "aarch64",
        target_arch = "powerpc",
        target_arch = "powerpc64"
    )
))]
const COMPUTE_O_NOFOLLOW: i32 = 0x10000;
#[cfg(all(
    target_os = "linux",
    not(any(
        target_arch = "arm",
        target_arch = "aarch64",
        target_arch = "mips",
        target_arch = "mips64",
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "sparc",
        target_arch = "sparc64"
    ))
))]
const COMPUTE_O_NOFOLLOW: i32 = 0x20000;
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd"
))]
const COMPUTE_O_NOFOLLOW: i32 = 0x0100;

fn reject_symlinks_on_relative_path(base: &Path, rel: &Path) -> Result<(), String> {
    let mut cur = base.to_path_buf();
    for comp in rel.components() {
        match comp {
            Component::Normal(part) => {
                cur.push(part);
                if let Ok(meta) = std::fs::symlink_metadata(&cur) {
                    if meta.file_type().is_symlink() {
                        return Err(format!("symlink component rejected: {}", cur.display()));
                    }
                }
            }
            Component::CurDir => {}
            _ => return Err("disallowed path component".into()),
        }
    }
    Ok(())
}

fn create_dir_all_no_symlinks(base: &Path, rel_dir: &Path) -> Result<PathBuf, String> {
    let mut cur = base.to_path_buf();
    for comp in rel_dir.components() {
        match comp {
            Component::Normal(part) => {
                cur.push(part);
                match std::fs::symlink_metadata(&cur) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() || !meta.is_dir() {
                            return Err(format!(
                                "refusing to traverse symlink or non-directory: {}",
                                cur.display()
                            ));
                        }
                    }
                    Err(_) => {
                        std::fs::create_dir(&cur)
                            .map_err(|e| format!("failed to create dir {}: {e}", cur.display()))?;
                    }
                }
            }
            Component::CurDir => {}
            _ => return Err("disallowed directory component".into()),
        }
    }
    Ok(cur)
}

/// Security (SRV-R4-C2): Safely copy requested artifacts from `sandbox_dir` to
/// `<project_ws>/.metrodeck/artifacts/<job_id>/` rejecting symlinks on every component of
/// both `src` and `dst`, asserting canonical containment, opening with `O_NOFOLLOW`, and
/// enforcing per-file (64 MiB) & total (256 MiB) byte caps.
fn copy_sandbox_artifacts_safely(
    sandbox_dir: &Path,
    project_ws: &Path,
    job_id: &str,
    validated_artifacts: &[PathBuf],
) -> Vec<String> {
    use std::io::Read as _;

    let mut fetched = Vec::new();
    let Ok(canon_sandbox) = std::fs::canonicalize(sandbox_dir) else {
        return fetched;
    };
    let Ok(canon_ws) = std::fs::canonicalize(project_ws) else {
        return fetched;
    };

    let dest_rel_root = PathBuf::from(".metrodeck").join("artifacts").join(job_id);
    if reject_symlinks_on_relative_path(project_ws, &dest_rel_root).is_err() {
        return fetched;
    }

    let mut total_copied: u64 = 0;
    for rel in validated_artifacts {
        if total_copied >= MAX_ARTIFACT_TOTAL_BYTES {
            break;
        }
        if reject_symlinks_on_relative_path(sandbox_dir, rel).is_err() {
            continue;
        }
        let src = sandbox_dir.join(rel);
        let Ok(src_lmeta) = std::fs::symlink_metadata(&src) else {
            continue;
        };
        if src_lmeta.file_type().is_symlink() || !src_lmeta.is_file() {
            continue;
        }
        let Ok(canon_src) = std::fs::canonicalize(&src) else {
            continue;
        };
        if !canon_src.starts_with(&canon_sandbox) {
            continue;
        }

        let mut src_opts = std::fs::OpenOptions::new();
        src_opts.read(true);
        #[cfg(any(
            all(target_os = "linux", any(target_arch = "arm", target_arch = "aarch64", target_arch = "powerpc", target_arch = "powerpc64")),
            all(target_os = "linux", not(any(target_arch = "arm", target_arch = "aarch64", target_arch = "mips", target_arch = "mips64", target_arch = "powerpc", target_arch = "powerpc64", target_arch = "sparc", target_arch = "sparc64"))),
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd"
        ))]
        {
            use std::os::unix::fs::OpenOptionsExt;
            src_opts.custom_flags(COMPUTE_O_NOFOLLOW);
        }
        let Ok(src_file) = src_opts.open(&src) else {
            continue;
        };
        let Ok(src_meta) = src_file.metadata() else {
            continue;
        };
        let remaining_budget = MAX_ARTIFACT_TOTAL_BYTES.saturating_sub(total_copied);
        let max_this_file = MAX_ARTIFACT_FILE_BYTES.min(remaining_budget);
        if !src_meta.is_file() || src_meta.len() > max_this_file {
            continue;
        }

        let full_rel_dst = dest_rel_root.join(rel);
        if reject_symlinks_on_relative_path(project_ws, &full_rel_dst).is_err() {
            continue;
        }
        let Some(rel_parent) = full_rel_dst.parent() else {
            continue;
        };
        let Ok(dst_parent) = create_dir_all_no_symlinks(project_ws, rel_parent) else {
            continue;
        };
        let Ok(canon_dst_parent) = std::fs::canonicalize(&dst_parent) else {
            continue;
        };
        if !canon_dst_parent.starts_with(&canon_ws) {
            continue;
        }

        let dst = project_ws.join(&full_rel_dst);
        if let Ok(dst_lmeta) = std::fs::symlink_metadata(&dst) {
            if dst_lmeta.file_type().is_symlink() {
                continue;
            }
        }
        let mut dst_opts = std::fs::OpenOptions::new();
        dst_opts.write(true).create(true).truncate(true);
        #[cfg(any(
            all(target_os = "linux", any(target_arch = "arm", target_arch = "aarch64", target_arch = "powerpc", target_arch = "powerpc64")),
            all(target_os = "linux", not(any(target_arch = "arm", target_arch = "aarch64", target_arch = "mips", target_arch = "mips64", target_arch = "powerpc", target_arch = "powerpc64", target_arch = "sparc", target_arch = "sparc64"))),
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd"
        ))]
        {
            use std::os::unix::fs::OpenOptionsExt;
            dst_opts.custom_flags(COMPUTE_O_NOFOLLOW);
        }
        let Ok(mut dst_file) = dst_opts.open(&dst) else {
            continue;
        };

        let mut bounded_reader = src_file.take(max_this_file.saturating_add(1));
        match std::io::copy(&mut bounded_reader, &mut dst_file) {
            Ok(copied) if copied <= max_this_file => {
                total_copied = total_copied.saturating_add(copied);
                fetched.push(dst.to_string_lossy().to_string());
            }
            _ => {
                drop(dst_file);
                let _ = std::fs::remove_file(&dst);
            }
        }
    }

    fetched
}

/// Security (SRV-R6-L2): Derive a daemon-owned `0700` root directory under the daemon's data
/// directory (instead of world-writable `/tmp/mdt-compute*`) for local compute sandboxes and
/// container `--env-file` directories.
fn local_compute_root_dir(state: &AppState) -> PathBuf {
    let base = state
        .config
        .db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| {
            state
                .config
                .workspaces_dir
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
        })
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("data"));
    let root = base.join("compute-sandboxes");
    if root.is_absolute() {
        root
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(root)
    }
}

fn ensure_private_dir_0700(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("failed to create directory {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("failed to chmod 0700 {}: {e}", dir.display()))?;
    }
    Ok(())
}

fn sanitize_volume_scope(raw: Option<&str>) -> String {
    let cleaned: String = raw
        .unwrap_or("default")
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    if cleaned.is_empty() {
        "default".into()
    } else {
        cleaned
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_local_compute_job(
    state: &AppState,
    job_id: &str,
    req: &ComputeExecRequest,
    policy: &ComputeHostPolicy,
    isolation: ComputeIsolationMode,
    safe_env: &BTreeMap<String, String>,
    validated_artifacts: &[PathBuf],
    effective_cpus: f64,
    effective_memory_mb: u64,
    effective_disk_mb: u64,
    timeout: Duration,
    cancel_rx: watch::Receiver<Option<(ComputeJobStatus, String)>>,
) -> (ExecOutcome, Vec<String>) {
    let compute_root = local_compute_root_dir(state);
    let jobs_parent = compute_root.join("jobs");
    let sandbox_dir = jobs_parent.join(job_id);
    if let Err(e) = ensure_private_dir_0700(&compute_root)
        .and_then(|_| ensure_private_dir_0700(&jobs_parent))
        .and_then(|_| ensure_private_dir_0700(&sandbox_dir))
    {
        return (
            ExecOutcome {
                status: ComputeJobStatus::Failed,
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                kill_reason: None,
                error: Some(format!("failed to create isolated sandbox dir: {e}")),
            },
            Vec::new(),
        );
    }
    let _cleanup = EphemeralDirGuard::new(sandbox_dir.clone());

    // Optional persistent named cache volume scoped under the daemon's 0700 compute root
    let cache_volume_dir = if let Some(ref vol_name) = req.cache_volume {
        let scope = sanitize_volume_scope(
            req.project_id
                .as_deref()
                .or(req.requester_entity_id.as_deref()),
        );
        let volumes_parent = compute_root.join("volumes");
        let scope_dir = volumes_parent.join(&scope);
        let vol_dir = scope_dir.join(vol_name);
        if let Err(e) = ensure_private_dir_0700(&volumes_parent)
            .and_then(|_| ensure_private_dir_0700(&scope_dir))
            .and_then(|_| ensure_private_dir_0700(&vol_dir))
        {
            return (
                ExecOutcome {
                    status: ComputeJobStatus::Failed,
                    exit_code: None,
                    stdout: String::new(),
                    stderr: String::new(),
                    kill_reason: None,
                    error: Some(format!("failed to prepare cache_volume '{vol_name}': {e}")),
                },
                Vec::new(),
            );
        }
        let max_bytes = effective_disk_mb.saturating_mul(1024 * 1024);
        let current_bytes = compute_dir_size_bytes(&vol_dir);
        if current_bytes > max_bytes {
            return (
                ExecOutcome {
                    status: ComputeJobStatus::Failed,
                    exit_code: None,
                    stdout: String::new(),
                    stderr: String::new(),
                    kill_reason: None,
                    error: Some(format!(
                        "cache_volume '{vol_name}' currently uses {} MiB which exceeds job max_disk_mb ({effective_disk_mb} MiB)",
                        current_bytes / (1024 * 1024)
                    )),
                },
                Vec::new(),
            );
        }
        Some(vol_dir)
    } else {
        None
    };

    let project_ws = resolve_project_workspace_dir(state, req.project_id.as_deref());

    // Optional workspace patch or lightweight copy into ephemeral sandbox
    if let Some(ref patch_text) = req.workspace_patch {
        if !patch_text.trim().is_empty() {
            let patch_file = sandbox_dir.join(".mdt-input.patch");
            let _ = std::fs::write(&patch_file, patch_text);
        }
    } else if req.sync_workspace == ComputeWorkspaceSyncMode::GitPatch {
        if let Some(ref ws) = project_ws {
            if let Ok(patch) = export_project_git_patch(ws).await {
                if !patch.trim().is_empty() {
                    let _ = std::fs::write(sandbox_dir.join(".mdt-input.patch"), patch);
                }
            }
        }
    }

    let outcome = match isolation {
        ComputeIsolationMode::Container => {
            let image = req
                .container_image
                .as_deref()
                .or(policy.default_container_image.as_deref())
                .unwrap_or(DEFAULT_BUILD_CONTAINER_IMAGE);
            let runtime = if which_exists("docker") {
                "docker"
            } else {
                "podman"
            };
            // Security (SRV-R4-M1 & SRV-R6-L2): Pass env vars via an ephemeral 0600 `--env-file`
            // inside the daemon-owned 0700 compute root (outside `sandbox_dir` and never in shared `/tmp`).
            let env_parent = compute_root.join("env");
            let env_dir = env_parent.join(job_id);
            let _ = ensure_private_dir_0700(&env_parent)
                .and_then(|_| ensure_private_dir_0700(&env_dir));
            let _env_cleanup = EphemeralDirGuard::new(env_dir.clone());

            let tmpfs_mb = effective_disk_mb.min(2048);
            let mut cmd = Command::new(runtime);
            cmd.args([
                "run",
                "--rm",
                "--cap-drop=ALL",
                "--security-opt=no-new-privileges",
                "--pids-limit=512",
            ]);
            // On Linux, run the container as the daemon's non-root UID:GID so `--cap-drop=ALL`
            // (which drops CAP_DAC_OVERRIDE) can seamlessly read/write our 0700 `/workspace`
            // and `/cache` bind mounts without leaving root-owned files behind on the host.
            #[cfg(target_os = "linux")]
            {
                let uid = unsafe { libc::geteuid() };
                let gid = unsafe { libc::getegid() };
                if uid != 0 {
                    cmd.arg("--user").arg(format!("{uid}:{gid}"));
                }
            }
            if !policy.allow_container_network {
                cmd.arg("--network=none");
            }
            cmd.arg(format!("--memory={effective_memory_mb}m"));
            cmd.arg(format!("--cpus={effective_cpus:.2}"));
            cmd.arg("--tmpfs")
                .arg(format!("/tmp:rw,nosuid,size={tmpfs_mb}m"));
            cmd.arg("-v")
                .arg(format!("{}:/workspace", sandbox_dir.display()))
                .arg("-w")
                .arg("/workspace");
            if let Some(ref vol_dir) = cache_volume_dir {
                cmd.arg("-v")
                    .arg(format!("{}:/cache", vol_dir.display()));
            }
            let mut merged_env = safe_env.clone();
            merged_env.entry("HOME".into()).or_insert_with(|| "/workspace".into());
            merged_env.insert(
                "METRODECK_MAX_DISK_MB".into(),
                effective_disk_mb.to_string(),
            );
            if cache_volume_dir.is_some() {
                merged_env.insert("METRODECK_CACHE_DIR".into(), "/cache".into());
            }
            if !merged_env.is_empty() {
                let env_file_path = env_dir.join("env.list");
                let mut env_body = String::new();
                for (k, v) in &merged_env {
                    env_body.push_str(k);
                    env_body.push('=');
                    env_body.push_str(v);
                    env_body.push('\n');
                }
                if crate::net_security::write_secret_file_atomic(
                    &env_file_path,
                    env_body.as_bytes(),
                )
                .is_ok()
                {
                    cmd.arg("--env-file").arg(&env_file_path);
                }
            }
            cmd.arg(image).args(["sh", "-lc", &req.command]);
            spawn_and_watch_command(cmd, timeout, cancel_rx, None).await
        }
        ComputeIsolationMode::SandboxDir => {
            let mut cmd = Command::new("sh");
            cmd.args(["-lc", &req.command]);
            cmd.current_dir(&sandbox_dir);
            cmd.env_clear();
            if let Ok(path) = std::env::var("PATH") {
                cmd.env("PATH", path);
            }
            cmd.env("HOME", &sandbox_dir);
            cmd.env("TMPDIR", &sandbox_dir);
            cmd.env("TERM", "dumb");
            cmd.env("METRODECK_MAX_DISK_MB", effective_disk_mb.to_string());
            if let Some(ref vol_dir) = cache_volume_dir {
                cmd.env("METRODECK_CACHE_DIR", vol_dir);
            }
            for (k, v) in safe_env {
                cmd.env(k, v);
            }
            spawn_and_watch_command(cmd, timeout, cancel_rx, None).await
        }
        other => ExecOutcome {
            status: ComputeJobStatus::Failed,
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            kill_reason: None,
            error: Some(format!(
                "unsupported local compute isolation mode '{other:?}'; failing closed"
            )),
        },
    };

    // Safely copy requested artifacts back to the project workspace under `.metrodeck/artifacts/<job_id>/`
    let fetched = if outcome.status == ComputeJobStatus::Succeeded && !validated_artifacts.is_empty()
    {
        if let Some(ref ws) = project_ws {
            copy_sandbox_artifacts_safely(&sandbox_dir, ws, job_id, validated_artifacts)
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    (outcome, fetched)
}

/// Security (SRV-R5-H2): Path A -> Path B (Host-Brokered SSH) fallback is permitted ONLY when
/// the remote HTTP station explicitly indicates `/infra/v1/compute/exec` is unimplemented
/// (`404 Not Found`, `405 Method Not Allowed`, or `501 Not Implemented`). All other error
/// statuses (`400`, `401`, `403`, `429`, `500`, `502`, `503`) MUST fail closed so remote auth,
/// policy denials, rate limits, and kill switches can never be bypassed via SSH fallback.
fn should_fallback_to_ssh_for_http_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_IMPLEMENTED
    )
}

#[allow(clippy::too_many_arguments)]
async fn run_remote_compute_job(
    state: &AppState,
    job_id: &str,
    spec: &ManagedInfraSpec,
    req: &ComputeExecRequest,
    policy: &ComputeHostPolicy,
    isolation: ComputeIsolationMode,
    safe_env: &BTreeMap<String, String>,
    validated_artifacts: &[PathBuf],
    timeout: Duration,
    mut cancel_rx: watch::Receiver<Option<(ComputeJobStatus, String)>>,
) -> (ExecOutcome, Vec<String>) {
    // Path A: For IsolatedBuild, prefer remote MetroDeck station HTTP `/infra/v1/compute/exec`
    // so the remote station enforces its own local Kill Switch & isolation natively!
    if req.access_tier == ComputeAccessTier::IsolatedBuild {
        let active_ep = get_resolved_infra_endpoint(&spec.id)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| spec.endpoint.clone());
        let base = active_ep.trim().trim_end_matches('/');
        if !base.is_empty() {
            if let Err(e) = crate::extensions::validate_outbound_http_url(base, &[]) {
                return (
                    ExecOutcome {
                        status: ComputeJobStatus::Failed,
                        exit_code: None,
                        stdout: String::new(),
                        stderr: String::new(),
                        kill_reason: None,
                        error: Some(format!(
                            "remote compute endpoint '{}' blocked by SSRF guard: {e}",
                            spec.name
                        )),
                    },
                    Vec::new(),
                );
            }
            let mut forwarded = req.clone();
            forwarded.infra_id = "local-pc".into();
            forwarded.env = safe_env.clone();
            if req.sync_workspace == ComputeWorkspaceSyncMode::GitPatch
                && forwarded.workspace_patch.is_none()
            {
                if let Some(ws) = resolve_project_workspace_dir(state, req.project_id.as_deref()) {
                    if let Ok(patch) = export_project_git_patch(&ws).await {
                        forwarded.workspace_patch = Some(patch);
                    }
                }
            }

            let client = match crate::net_security::build_lan_http_client(
                timeout + Duration::from_secs(15),
                false,
            ) {
                Ok(c) => c,
                Err(e) => {
                    return (
                        ExecOutcome {
                            status: ComputeJobStatus::Failed,
                            exit_code: None,
                            stdout: String::new(),
                            stderr: String::new(),
                            kill_reason: None,
                            error: Some(format!("failed to initialize hardened HTTP client: {e}")),
                        },
                        Vec::new(),
                    );
                }
            };

            let mut bearer_tok = resolve_infra_auth_token_fresh(state, spec, false).await;
            let mut http_outcome = None;
            for attempt in 0..2 {
                if let Some(ref mut grant) = forwarded.delegated_grant {
                    sign_delegated_compute_grant(grant, bearer_tok.as_deref());
                }
                let mut http_req = client
                    .post(format!("{base}/infra/v1/compute/exec"))
                    .json(&forwarded);
                if let Some(ref tok) = bearer_tok {
                    http_req = http_req.bearer_auth(tok);
                }

                let send_fut = http_req.send();
                tokio::pin!(send_fut);
                let attempt_out = tokio::select! {
                    resp = &mut send_fut => Some(resp),
                    _ = cancel_rx.changed() => None,
                };
                if attempt == 0
                    && spec.auth_mode == InfraAuthMode::Oidc
                    && matches!(attempt_out, Some(Ok(ref r)) if r.status() == StatusCode::UNAUTHORIZED)
                {
                    if let Some(fresh) = resolve_infra_auth_token_fresh(state, spec, true).await {
                        if bearer_tok.as_deref() != Some(fresh.as_str()) {
                            bearer_tok = Some(fresh);
                            continue;
                        }
                    }
                }
                http_outcome = attempt_out;
                break;
            }

            match http_outcome {
                None => {
                    let cancel_val = cancel_rx.borrow().clone();
                    let (st, reason) = cancel_val
                        .unwrap_or((ComputeJobStatus::KilledBySwitch, "killed".into()));
                    return (
                        ExecOutcome {
                            status: st,
                            exit_code: None,
                            stdout: String::new(),
                            stderr: String::new(),
                            kill_reason: Some(reason),
                            error: None,
                        },
                        Vec::new(),
                    );
                }
                Some(Ok(resp)) if resp.status().is_success() => {
                    let status_code = resp.status();
                    let parsed_job = crate::net_security::read_bounded_response_bytes(
                        resp,
                        4 * 1024 * 1024,
                    )
                    .await
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                    .and_then(|val| val.get("job").cloned())
                    .and_then(|job_val| serde_json::from_value::<ComputeJobRecord>(job_val).ok());
                    if let Some(remote_job) = parsed_job {
                        state.compute.update_job(job_id, |j| {
                            j.isolation_used = remote_job.isolation_used;
                            if remote_job.effective_cpus.is_some() {
                                j.effective_cpus = remote_job.effective_cpus;
                            }
                            if remote_job.effective_memory_mb.is_some() {
                                j.effective_memory_mb = remote_job.effective_memory_mb;
                            }
                            if remote_job.effective_disk_mb.is_some() {
                                j.effective_disk_mb = remote_job.effective_disk_mb;
                            }
                        });
                        return (
                            ExecOutcome {
                                status: remote_job.status,
                                exit_code: remote_job.exit_code,
                                stdout: remote_job.stdout_tail,
                                stderr: remote_job.stderr_tail,
                                kill_reason: remote_job.kill_reason,
                                error: remote_job.error,
                            },
                            remote_job.artifacts_fetched,
                        );
                    }
                    return (
                        ExecOutcome {
                            status: ComputeJobStatus::Failed,
                            exit_code: None,
                            stdout: String::new(),
                            stderr: String::new(),
                            kill_reason: None,
                            error: Some(format!(
                                "remote /infra/v1/compute/exec returned HTTP {status_code} with invalid job payload"
                            )),
                        },
                        Vec::new(),
                    );
                }
                Some(Ok(resp)) if resp.status() == StatusCode::SERVICE_UNAVAILABLE => {
                    let body = crate::net_security::read_bounded_response_bytes(resp, 64 * 1024)
                        .await
                        .unwrap_or_default();
                    let txt = String::from_utf8_lossy(&body).into_owned();
                    return (
                        ExecOutcome {
                            status: ComputeJobStatus::KilledBySwitch,
                            exit_code: None,
                            stdout: String::new(),
                            stderr: txt.clone(),
                            kill_reason: Some("remote host paused or cut off".into()),
                            error: Some(txt),
                        },
                        Vec::new(),
                    );
                }
                Some(Ok(resp)) if should_fallback_to_ssh_for_http_status(resp.status()) => {
                    // Remote station explicitly does not implement `/infra/v1/compute/exec` (404/405/501):
                    // fall through to Path B (Host-Brokered Vault SSH).
                }
                Some(Ok(resp)) => {
                    // Security (SRV-R5-H2): Fail closed on 400/401/403/429/500/502/etc.
                    let status_code = resp.status();
                    let body = crate::net_security::read_bounded_response_bytes(resp, 64 * 1024)
                        .await
                        .unwrap_or_default();
                    let txt = String::from_utf8_lossy(&body).trim().to_string();
                    let detail = if txt.is_empty() {
                        format!(
                            "remote host '{}' ({}) rejected /infra/v1/compute/exec with HTTP {}",
                            spec.name,
                            spec.id,
                            status_code.as_u16()
                        )
                    } else {
                        let snippet: String = txt.chars().take(512).collect();
                        format!(
                            "remote host '{}' ({}) rejected /infra/v1/compute/exec with HTTP {}: {snippet}",
                            spec.name,
                            spec.id,
                            status_code.as_u16()
                        )
                    };
                    return (
                        ExecOutcome {
                            status: ComputeJobStatus::Failed,
                            exit_code: None,
                            stdout: String::new(),
                            stderr: txt,
                            kill_reason: None,
                            error: Some(detail),
                        },
                        Vec::new(),
                    );
                }
                Some(Err(e)) => {
                    return (
                        ExecOutcome {
                            status: ComputeJobStatus::Failed,
                            exit_code: None,
                            stdout: String::new(),
                            stderr: String::new(),
                            kill_reason: None,
                            error: Some(format!(
                                "remote /infra/v1/compute/exec transport error: {e}"
                            )),
                        },
                        Vec::new(),
                    );
                }
            }
        }
    }

    // Path B: Host-Brokered Vault SSH (both for SSH-only build hosts and for elevated DirectSsh!)
    let Some(raw_ssh_target) = resolve_ssh_target_for_infra(spec) else {
        return (
            ExecOutcome {
                status: ComputeJobStatus::Failed,
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                kill_reason: None,
                error: Some(format!(
                    "host '{}' has no reachable /infra/v1/compute/exec endpoint and no ssh_target configured",
                    spec.name
                )),
            },
            Vec::new(),
        );
    };
    let ssh_target = match validate_ssh_target(&raw_ssh_target) {
        Ok(t) => t.to_string(),
        Err(e) => {
            return (
                ExecOutcome {
                    status: ComputeJobStatus::Failed,
                    exit_code: None,
                    stdout: String::new(),
                    stderr: String::new(),
                    kill_reason: None,
                    error: Some(e),
                },
                Vec::new(),
            );
        }
    };
    let ssh_port = spec
        .ssh_port
        .or_else(|| {
            spec.metadata
                .get("ssh_port")
                .and_then(|s| s.parse::<u16>().ok())
        })
        .unwrap_or(22);

    // Resolve SSH key strictly from MetroDeck Vault — agent NEVER sees this key!
    let explicit_secret_id = spec
        .ssh_secret_id
        .as_deref()
        .or_else(|| spec.metadata.get("ssh_secret_id").map(String::as_str));
    let key_guard = if let Some((_name, pem)) = crate::secrets::resolve_ssh_key_for_target(
        state,
        req.project_id.as_deref(),
        &ssh_target,
        explicit_secret_id,
    )
    .await
    {
        EphemeralFileGuard::new(crate::secrets::write_ephemeral_ssh_key(state, &pem).ok())
    } else {
        EphemeralFileGuard::new(None)
    };

    // Build safe remote shell script depending on access_tier + isolation
    let env_exports: String = safe_env
        .iter()
        .filter_map(|(k, v)| shell_single_quote(v).ok().map(|qv| format!("export {k}={qv}; ")))
        .collect();
    let quoted_cmd = match shell_single_quote(&req.command) {
        Ok(q) => q,
        Err(e) => {
            return (
                ExecOutcome {
                    status: ComputeJobStatus::Failed,
                    exit_code: None,
                    stdout: String::new(),
                    stderr: String::new(),
                    kill_reason: None,
                    error: Some(e),
                },
                Vec::new(),
            );
        }
    };

    let remote_script = match req.access_tier {
        ComputeAccessTier::DirectSsh => {
            if let Some(wd) = req.workdir.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let qwd = match shell_single_quote(wd) {
                    Ok(q) => q,
                    Err(e) => {
                        return (
                            ExecOutcome {
                                status: ComputeJobStatus::Failed,
                                exit_code: None,
                                stdout: String::new(),
                                stderr: String::new(),
                                kill_reason: None,
                                error: Some(e),
                            },
                            Vec::new(),
                        );
                    }
                };
                format!("cd {qwd} && {env_exports}sh -lc {quoted_cmd}")
            } else {
                format!("{env_exports}sh -lc {quoted_cmd}")
            }
        }
        ComputeAccessTier::IsolatedBuild => {
            let remote_dir = format!("/tmp/mdt-compute/{job_id}");
            if isolation == ComputeIsolationMode::Container {
                let img = req
                    .container_image
                    .as_deref()
                    .or(policy.default_container_image.as_deref())
                    .unwrap_or(DEFAULT_BUILD_CONTAINER_IMAGE);
                let qimg = shell_single_quote(img).unwrap_or_else(|_| "'ubuntu:24.04'".into());
                let net_flag = if policy.allow_container_network {
                    ""
                } else {
                    "--network=none "
                };
                let mem_flag = policy
                    .max_memory_mb
                    .map(|m| format!("--memory={m}m "))
                    .unwrap_or_default();
                format!(
                    "set -e; mkdir -p -m 700 '{remote_dir}'; trap 'rm -rf \"{remote_dir}\"' EXIT; \
                     docker run --rm --cap-drop=ALL --security-opt=no-new-privileges --pids-limit=512 {net_flag}{mem_flag}\
                     -v '{remote_dir}:/workspace' -w /workspace {qimg} sh -lc {quoted_cmd}"
                )
            } else {
                format!(
                    "set -e; mkdir -p -m 700 '{remote_dir}'; trap 'rm -rf \"{remote_dir}\"' EXIT; \
                     cd '{remote_dir}'; env -i PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
                     HOME='{remote_dir}' TMPDIR='{remote_dir}' TERM=dumb sh -lc {quoted_cmd}"
                )
            }
        }
        ComputeAccessTier::Catalog => unreachable!(),
    };

    let mut ssh = Command::new("ssh");
    ssh.args([
        "-o",
        "BatchMode=yes",
        "-o",
        "StrictHostKeyChecking=accept-new",
        "-o",
        "ConnectTimeout=15",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=3",
        "-p",
        &ssh_port.to_string(),
    ]);
    if let Some(kp) = key_guard.path() {
        ssh.arg("-i").arg(kp);
    }
    ssh.arg("--").arg(&ssh_target).arg(&remote_script);

    let outcome = spawn_and_watch_command(ssh, timeout, cancel_rx, None).await;
    let _ = validated_artifacts; // Remote SSH ephemeral cleanup already ran via EXIT trap
    drop(key_guard);
    (outcome, Vec::new())
}

// =============================================================================
// HTTP REST & Embedded `/infra/v1/compute/*` Endpoints
// =============================================================================

#[derive(Debug, Default, Deserialize)]
pub struct ComputeCatalogQuery {
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub toolchain: Option<String>,
    #[serde(default)]
    pub min_memory_mb: Option<u64>,
    #[serde(default)]
    pub include_paused: Option<bool>,
}

/// `GET /api/v1/compute/catalog` — Operator view of the full compute catalog.
pub async fn api_compute_catalog(
    State(state): State<AppState>,
    Query(q): Query<ComputeCatalogQuery>,
) -> Json<ComputeCatalogResponse> {
    let catalog = build_compute_catalog(
        &state,
        &CatalogQueryOptions {
            requester_entity_id: None,
            project_id: q.project_id,
            toolchain: q.toolchain,
            min_memory_mb: q.min_memory_mb,
            include_paused: q.include_paused.unwrap_or(true),
            operator_mode: true,
        },
    )
    .await;
    Json(catalog)
}

#[derive(Debug, Default, Deserialize)]
pub struct ComputeJobsQuery {
    #[serde(default)]
    pub infra_id: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
}

/// `GET /api/v1/compute/jobs` — List active & recent offloaded compute jobs.
pub async fn api_list_compute_jobs(
    State(state): State<AppState>,
    Query(q): Query<ComputeJobsQuery>,
) -> Json<Value> {
    let jobs = state
        .compute
        .list_jobs(q.infra_id.as_deref(), q.project_id.as_deref());
    let active_count = jobs.iter().filter(|j| !j.status.is_terminal()).count();
    Json(json!({
        "ok": true,
        "active_count": active_count,
        "jobs": jobs,
    }))
}

/// `POST /api/v1/compute/jobs` — Start a compute job (operator API).
pub async fn api_start_compute_job(
    State(state): State<AppState>,
    verified_op: Option<axum::Extension<crate::auth::VerifiedOperatorAuth>>,
    Json(req): Json<ComputeExecRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let is_agent = req
        .requester_entity_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some();
    let auth_enabled = state.config.auth_mode != metrodeck_protocol::InfraAuthMode::Disabled;
    if auth_enabled && verified_op.is_none() {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "ok": false,
                "error": "verified operator authentication is required on /api/v1/compute/jobs when daemon auth is enabled"
            })),
        ));
    }
    let operator_bypass = if auth_enabled {
        verified_op.is_some() && !is_agent
    } else {
        !is_agent
    };
    match start_compute_job(&state, req, operator_bypass).await {
        Ok(job) => Ok(Json(json!({ "ok": true, "job": job }))),
        Err((status, err)) => Err((status, Json(json!({ "ok": false, "error": err })))),
    }
}

/// `GET /api/v1/compute/jobs/{id}` — Inspect a single compute job.
pub async fn api_get_compute_job(
    State(state): State<AppState>,
    AxumPath(job_id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    match state.compute.get_job(&job_id) {
        Some(job) => Ok(Json(json!({ "ok": true, "job": job }))),
        None => Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": format!("compute job '{job_id}' not found") })),
        )),
    }
}

/// `DELETE /api/v1/compute/jobs/{id}` — Cancel/kill a running compute job immediately.
pub async fn api_cancel_compute_job(
    State(state): State<AppState>,
    AxumPath(job_id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    match state
        .compute
        .cancel_job(&job_id, None, "Terminated by operator")
    {
        Ok(cancelled) => Ok(Json(json!({
            "ok": true,
            "job_id": job_id,
            "cancelled": cancelled,
        }))),
        Err(e) => Err((StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": e })))),
    }
}

/// `GET /api/v1/compute/audit` — Recent compute security & execution audit events.
pub async fn api_compute_audit(State(state): State<AppState>) -> Json<Value> {
    let events = state
        .store
        .list_events_after(0, 500)
        .map(|(ev, _, _)| ev)
        .unwrap_or_default();
    let compute_events: Vec<_> = events
        .into_iter()
        .filter(|e| e.event_type.starts_with("compute."))
        .rev()
        .take(100)
        .collect();
    Json(json!({
        "ok": true,
        "audit": compute_events,
    }))
}

/// `GET /api/v1/local-infra/compute-policy` — Inspect local host compute mode, kill switch & capabilities.
pub async fn api_get_local_compute_policy(State(state): State<AppState>) -> Json<Value> {
    let cfg = get_local_infra_config(&state);
    let caps = state.compute.probe_local_capabilities();
    let active_jobs = state.compute.active_count_for_infra("local-pc");
    let (accepting, reason) = cfg.compute_policy.availability();
    Json(json!({
        "ok": true,
        "infra_id": "local-pc",
        "policy": cfg.compute_policy,
        "accepting_jobs": accepting && active_jobs < cfg.compute_policy.max_concurrent_jobs,
        "availability_reason": reason,
        "active_jobs": active_jobs,
        "capabilities": caps,
    }))
}

/// `PUT /api/v1/local-infra/compute-policy` — Update local host compute availability mode & quotas.
pub async fn api_update_local_compute_policy(
    State(state): State<AppState>,
    Json(req): Json<UpdateComputePolicyRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let (policy, terminated) = update_local_compute_policy(&state, &req).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e })),
        )
    })?;
    let (accepting, reason) = policy.availability();
    Ok(Json(json!({
        "ok": true,
        "infra_id": "local-pc",
        "policy": policy,
        "accepting_jobs": accepting,
        "availability_reason": reason,
        "jobs_terminated": terminated,
    })))
}

/// `POST /api/v1/local-infra/kill-switch` — Engage or disengage emergency Kill Switch on this PC/laptop.
pub async fn api_local_kill_switch(
    State(state): State<AppState>,
    Json(req): Json<KillSwitchRequest>,
) -> Result<Json<KillSwitchResponse>, (StatusCode, Json<Value>)> {
    set_host_kill_switch(&state, "local-pc", &req)
        .await
        .map(Json)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": e })),
            )
        })
}

/// `POST /api/v1/local-infra/owner-activity` — Signal laptop/workstation owner active vs away.
pub async fn api_local_owner_activity(
    State(state): State<AppState>,
    Json(req): Json<OwnerActivityRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let patch = UpdateComputePolicyRequest {
        owner_present: Some(req.owner_present),
        ..Default::default()
    };
    let (policy, terminated) = update_local_compute_policy(&state, &patch).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e })),
        )
    })?;
    let (accepting, reason) = policy.availability();
    Ok(Json(json!({
        "ok": true,
        "owner_present": policy.owner_present,
        "accepting_jobs": accepting,
        "availability_reason": reason,
        "jobs_terminated": terminated,
        "policy": policy,
        "note": req.note,
    })))
}

/// `PUT /api/v1/infras/{id}/compute-policy` — Update a Managed Station's compute mode & policy.
pub async fn api_update_infra_compute_policy(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<UpdateComputePolicyRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if id == "local-pc" {
        return api_update_local_compute_policy(State(state), Json(req)).await;
    }
    let mut spec = state.store.get_managed_infra(&id).map_err(|_| {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": format!("managed infra '{id}' not found") })),
        )
    })?;
    apply_compute_policy_patch(&mut spec.compute_policy, &req);
    spec.updated_at = Utc::now();
    let (saved, seq) = state.store.upsert_managed_infra(spec).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
    })?;

    let mut terminated = 0usize;
    let (accepting, reason) = saved.compute_policy.availability();
    if !accepting && saved.compute_policy.compute_mode != HostComputeMode::Draining {
        terminated = state.compute.kill_all_for_infra(
            &saved.id,
            ComputeJobStatus::KilledBySwitch,
            &reason,
        );
    }

    let _ = state.store.append_event(
        "compute.policy_updated",
        Some(saved.id.clone()),
        None,
        json!({
            "infra_id": saved.id,
            "policy": saved.compute_policy,
            "jobs_terminated": terminated,
        }),
    );

    Ok(Json(json!({
        "ok": true,
        "infra": saved,
        "policy": saved.compute_policy,
        "accepting_jobs": accepting,
        "availability_reason": reason,
        "jobs_terminated": terminated,
        "seq": seq,
    })))
}

/// `POST /api/v1/infras/{id}/kill-switch` — Engage or disengage emergency Kill Switch on a Managed Station.
pub async fn api_infra_kill_switch(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<KillSwitchRequest>,
) -> Result<Json<KillSwitchResponse>, (StatusCode, Json<Value>)> {
    set_host_kill_switch(&state, &id, &req)
        .await
        .map(Json)
        .map_err(|e| {
            let code = if e.contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            (code, Json(json!({ "ok": false, "error": e })))
        })
}

// =============================================================================
// Embedded `/infra/v1/compute/*` Remote Station Protocol Endpoints
// =============================================================================

/// `GET /infra/v1/compute/capabilities` — Advertise local arch, toolchains, and compute mode to remote peers.
pub async fn infra_v1_compute_capabilities(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let _tenant = check_local_infra_auth(&state, &headers).await?;
    let cfg = get_local_infra_config(&state);
    let caps = state.compute.probe_local_capabilities();
    let (accepting, reason) = cfg.compute_policy.availability();
    Ok(Json(json!({
        "ok": true,
        "capabilities": caps,
        "compute_mode": cfg.compute_policy.compute_mode,
        "kill_switch_engaged": cfg.compute_policy.kill_switch_engaged,
        "accepting_jobs": accepting,
        "availability_reason": reason,
        "active_jobs": state.compute.active_count_for_infra("local-pc"),
        "max_concurrent_jobs": cfg.compute_policy.max_concurrent_jobs,
    })))
}

/// Security (SRV-R6-H3): Unconditionally bind remote `/infra/v1/compute/exec` requests to the
/// authenticated peer tenant and strip local project/workspace/artifact references so a remote
/// peer cannot spoof a local agent identity, exfiltrate another project's workspace, or write
/// artifacts into local projects. Inline `workspace_patch` and validated `cache_volume` continue to work.
fn sanitize_remote_compute_exec_request(req: &mut ComputeExecRequest, tenant: &str) {
    req.infra_id = "local-pc".into();
    req.access_tier = ComputeAccessTier::IsolatedBuild;
    req.requester_entity_id = Some(format!("infra-peer:{tenant}"));
    req.project_id = None;
    req.sync_workspace = ComputeWorkspaceSyncMode::None;
    req.fetch_artifacts.clear();
    req.delegated_grant = None;
}

/// `POST /infra/v1/compute/exec` — Execute an authenticated offloaded isolated compute job on this host.
pub async fn infra_v1_compute_exec(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(mut req): Json<ComputeExecRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let tenant = check_local_infra_auth(&state, &headers).await?;

    // Unconditional Kill Switch & Host Availability Mode check FIRST so a paused/cut-off host
    // always reports `503 host_paused_or_cut_off` immediately (even before grant verification).
    let local_cfg = get_local_infra_config(&state);
    let (accepting, avail_reason) = local_cfg.compute_policy.availability();
    if !accepting {
        let host_label = local_host_display_name(&state);
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "ok": false,
                "error": format!(
                    "host_paused_or_cut_off: '{host_label}' is not accepting compute jobs ({avail_reason})"
                )
            })),
        ));
    }

    let provided_bearer = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);

    let incoming_tier = req.access_tier;
    let incoming_requester = req.requester_entity_id.clone();
    let incoming_grant = req.delegated_grant.take();

    // Reject tier escalation attempts explicitly before sanitizing.
    if incoming_tier != ComputeAccessTier::IsolatedBuild {
        let host_label = local_host_display_name(&state);
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "error": format!(
                    "permission_required on host '{host_label}': remote /infra/v1/compute/exec only permits 'isolated_build', not '{}'",
                    incoming_tier.as_str()
                )
            })),
        ));
    }

    let verified_delegated = if let Some(grant) = incoming_grant {
        verify_delegated_compute_grant(
            &state,
            &grant,
            incoming_tier,
            incoming_requester.as_deref(),
            provided_bearer.as_deref(),
        )
        .map_err(|(status, err)| (status, Json(json!({ "ok": false, "error": err }))))?;
        Some(grant)
    } else {
        None
    };

    // Remote `/infra/v1/compute/exec` ALWAYS targets this host as `local-pc`, NEVER accepts
    // DirectSsh over HTTP, and enforces local compute policy, kill switch & isolation checks
    // (never blind operator_bypass).
    sanitize_remote_compute_exec_request(&mut req, &tenant);
    let host_label = local_host_display_name(&state);
    match start_compute_job_inner(&state, req, false, verified_delegated, Some(host_label)).await {
        Ok(job) => Ok(Json(json!({ "ok": true, "job": job }))),
        Err((status, err)) => Err((status, Json(json!({ "ok": false, "error": err })))),
    }
}

#[derive(Debug, Deserialize)]
pub struct RevokeDelegatedGrantRequest {
    pub rule_id: String,
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
}

/// `POST /infra/v1/compute/grants/revoke` — Authenticated peer revocation of a previously delegated
/// compute permission rule ID so replayed proofs are rejected immediately on this host.
pub async fn infra_v1_compute_revoke_grant(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RevokeDelegatedGrantRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let _tenant = check_local_infra_auth(&state, &headers).await?;
    let clean_id = req.rule_id.trim();
    if clean_id.is_empty() || clean_id.len() > 128 {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "rule_id must be 1..=128 characters" })),
        ));
    }
    state
        .compute
        .record_revoked_delegated_grant(&state, clean_id, req.expires_at);
    let _ = state.store.append_event(
        "compute.delegated_grant_revoked",
        Some("local-pc".into()),
        None,
        json!({
            "rule_id": clean_id,
            "expires_at": req.expires_at,
        }),
    );
    Ok(Json(json!({ "ok": true, "revoked_rule_id": clean_id })))
}

/// `POST /infra/v1/compute/kill-switch` — Remote peer notification to engage local Kill Switch.
/// Security (SRV-R4-H2): Remote peers may ONLY engage (`engage = true`); disengaging a locally
/// engaged emergency kill switch is strictly restricted to the local operator UI/API.
pub async fn infra_v1_compute_kill_switch(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<KillSwitchRequest>,
) -> Result<Json<KillSwitchResponse>, (StatusCode, Json<Value>)> {
    let _tenant = check_local_infra_auth(&state, &headers).await?;
    if !req.engage {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "error": "remote peers cannot disengage a local emergency kill switch; disengage it locally on this host"
            })),
        ));
    }
    set_host_kill_switch(&state, "local-pc", &req)
        .await
        .map(Json)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": e })),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn sanitize_env_strips_injection_and_secret_vars() {
        let mut raw = BTreeMap::new();
        raw.insert("CARGO_TERM_COLOR".into(), "always".into());
        raw.insert("RUSTFLAGS".into(), "-C target-cpu=native".into());
        raw.insert("LD_PRELOAD".into(), "/tmp/evil.so".into());
        raw.insert("LD_LIBRARY_PATH".into(), "/tmp/lib".into());
        raw.insert("DYLD_INSERT_LIBRARIES".into(), "/tmp/evil.dylib".into());
        raw.insert("SSH_AUTH_SOCK".into(), "/tmp/ssh-agent.sock".into());
        raw.insert("AWS_SECRET_ACCESS_KEY".into(), "supersecret".into());
        raw.insert("ANTHROPIC_API_KEY".into(), "sk-ant-123".into());
        raw.insert("METRODECK_AUTH_TOKEN".into(), "secret".into());
        raw.insert("123_INVALID".into(), "nope".into());
        raw.insert("BAD;KEY".into(), "nope".into());
        raw.insert("NUL_VAL".into(), "abc\0def".into());

        let clean = sanitize_env_vars(&raw);
        assert_eq!(clean.len(), 2);
        assert_eq!(clean.get("CARGO_TERM_COLOR").map(String::as_str), Some("always"));
        assert_eq!(
            clean.get("RUSTFLAGS").map(String::as_str),
            Some("-C target-cpu=native")
        );
    }

    #[test]
    fn validate_artifact_path_blocks_traversal_and_shell_chars() {
        assert!(validate_artifact_path("target/release/metrodeck-daemon").is_ok());
        assert!(validate_artifact_path("dist/app.apk").is_ok());
        assert!(validate_artifact_path("../etc/passwd").is_err());
        assert!(validate_artifact_path("foo/../../bar").is_err());
        assert!(validate_artifact_path("/etc/shadow").is_err());
        assert!(validate_artifact_path("~/.ssh/id_rsa").is_err());
        assert!(validate_artifact_path("out;rm -rf /").is_err());
        assert!(validate_artifact_path("-rf").is_err());
    }

    #[test]
    fn validate_container_image_blocks_flags_and_metachars() {
        assert!(validate_container_image("rust:1.85-slim").is_ok());
        assert!(validate_container_image("ghcr.io/org/builder:latest").is_ok());
        assert!(validate_container_image("--privileged").is_err());
        assert!(validate_container_image("ubuntu;whoami").is_err());
    }

    #[test]
    fn host_policy_availability_enforces_modes_and_kill_switch() {
        let mut pol = ComputeHostPolicy::default();
        assert!(pol.availability().0);

        pol.compute_mode = HostComputeMode::IdleOnly;
        pol.owner_present = true;
        assert!(!pol.availability().0);
        pol.owner_present = false;
        assert!(pol.availability().0);

        pol.compute_mode = HostComputeMode::Draining;
        assert!(!pol.availability().0);

        pol.compute_mode = HostComputeMode::Active;
        pol.kill_switch_engaged = true;
        pol.kill_switch_reason = Some("reclaiming laptop".into());
        let (ok, reason) = pol.availability();
        assert!(!ok);
        assert!(reason.contains("reclaiming laptop"));
    }

    #[test]
    fn sanitize_env_blocks_r4_injection_vectors() {
        let mut raw = BTreeMap::new();
        raw.insert("SAFE_FLAG".into(), "1".into());
        for blocked in [
            "PATH",
            "NODE_OPTIONS",
            "PYTHONSTARTUP",
            "PYTHONPATH",
            "GIT_SSH_COMMAND",
            "GIT_EXTERNAL_DIFF",
            "RUSTC_WRAPPER",
            "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER",
            "OPENSSL_CONF",
            "ZDOTDIR",
            "SHELLOPTS",
            "BASH_ENV",
            "ENV",
            "PERL5OPT",
            "RUBYOPT",
        ] {
            raw.insert(blocked.into(), "evil".into());
        }
        raw.insert("MULTILINE".into(), "ok\nINJECTED=1".into());
        let clean = sanitize_env_vars(&raw);
        assert_eq!(clean.len(), 1);
        assert_eq!(clean.get("SAFE_FLAG").map(String::as_str), Some("1"));
    }

    #[test]
    fn copy_sandbox_artifacts_safely_rejects_symlinks_on_src_and_dst() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-art-sec-{}",
            Uuid::now_v7().simple()
        ));
        let sandbox = tmp.join("sandbox");
        let ws = tmp.join("workspace");
        let outside = tmp.join("outside.txt");
        std::fs::create_dir_all(&sandbox).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(&outside, b"TOP_SECRET").unwrap();
        std::fs::write(sandbox.join("good.txt"), b"hello artifact").unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, sandbox.join("evil_link.txt")).unwrap();
        }

        let fetched = copy_sandbox_artifacts_safely(
            &sandbox,
            &ws,
            "cjob_test1",
            &[PathBuf::from("good.txt"), PathBuf::from("evil_link.txt")],
        );
        assert_eq!(fetched.len(), 1);
        assert!(fetched[0].ends_with("good.txt"));
        assert!(!ws
            .join(".metrodeck")
            .join("artifacts")
            .join("cjob_test1")
            .join("evil_link.txt")
            .exists());

        // Symlink on destination `.metrodeck` directory must also be rejected
        #[cfg(unix)]
        {
            let ws2 = tmp.join("workspace2");
            let trap_dir = tmp.join("trap_dir");
            std::fs::create_dir_all(&ws2).unwrap();
            std::fs::create_dir_all(&trap_dir).unwrap();
            std::os::unix::fs::symlink(&trap_dir, ws2.join(".metrodeck")).unwrap();
            let fetched2 = copy_sandbox_artifacts_safely(
                &sandbox,
                &ws2,
                "cjob_test2",
                &[PathBuf::from("good.txt")],
            );
            assert!(fetched2.is_empty());
            assert!(!trap_dir.join("artifacts").exists());
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn vm_isolation_fails_closed_and_remote_kill_switch_cannot_disengage() {
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(crate::state::AppConfig::default(), store);

        // VM isolation fails closed instead of falling back to SandboxDir
        let err = start_compute_job(
            &state,
            ComputeExecRequest {
                infra_id: "local-pc".into(),
                command: "echo hi".into(),
                access_tier: ComputeAccessTier::IsolatedBuild,
                isolation: ComputeIsolationMode::Vm,
                sync_workspace: ComputeWorkspaceSyncMode::None,
                workdir: None,
                container_image: None,
                timeout_secs: Some(15),
                env: BTreeMap::new(),
                fetch_artifacts: vec![],
                project_id: None,
                requester_entity_id: None,
                workspace_patch: None,
                wait: true,
                max_cpus: None,
                max_memory_mb: None,
                max_disk_mb: None,
                cache_volume: None,
                delegated_grant: None,
            },
            true,
        )
        .await
        .unwrap_err();
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
        assert!(err.1.contains("VM isolation is not yet supported"));

        // Enable local infra in Disabled mode and engage kill switch locally
        let mut local_cfg = get_local_infra_config(&state);
        local_cfg.enabled = true;
        local_cfg.auth_mode = metrodeck_protocol::InfraAuthMode::Disabled;
        local_cfg.compute_policy.kill_switch_engaged = true;
        local_cfg.compute_policy.compute_mode = HostComputeMode::Paused;
        state
            .store
            .set_system_setting(LOCAL_INFRA_SETTING_KEY, &local_cfg)
            .unwrap();

        // Remote peer attempting to disengage (`engage: false`) MUST receive 403
        let res = infra_v1_compute_kill_switch(
            State(state.clone()),
            HeaderMap::new(),
            Json(KillSwitchRequest {
                engage: false,
                reason: None,
                revoke_grants: false,
                resume_mode: Some(HostComputeMode::Active),
            }),
        )
        .await;
        assert_eq!(res.unwrap_err().0, StatusCode::FORBIDDEN);
        assert!(get_local_infra_config(&state).compute_policy.kill_switch_engaged);

        // Revoke compute grants matches wildcard rules too
        for (id, cap) in [
            ("r1", "compute.*"),
            ("r2", "compute.exec.*"),
            ("r3", "compute.ssh.*"),
            ("r4", "*"),
        ] {
            state
                .store
                .upsert_permission_rule(metrodeck_protocol::PermissionRule {
                    id: id.into(),
                    subject: "*".into(),
                    capability: cap.into(),
                    effect: PolicyEffect::Allow,
                    expires_at: None,
                    reason: "test".into(),
                })
                .unwrap();
        }
        assert_eq!(revoke_compute_grants_for_infra(&state, "local-pc"), 4);
    }

    #[tokio::test]
    async fn remote_compute_exec_fails_closed_on_auth_policy_and_server_errors() {
        use axum::routing::post;
        use metrodeck_protocol::{
            HealthState, InfraAuthMode, InfraConnectivityMode, ManagedInfraMode,
            SessionAllocationMode,
        };

        assert!(should_fallback_to_ssh_for_http_status(StatusCode::NOT_FOUND));
        assert!(should_fallback_to_ssh_for_http_status(
            StatusCode::METHOD_NOT_ALLOWED
        ));
        assert!(should_fallback_to_ssh_for_http_status(
            StatusCode::NOT_IMPLEMENTED
        ));
        for fail_closed in [
            StatusCode::BAD_REQUEST,
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::INTERNAL_SERVER_ERROR,
            StatusCode::BAD_GATEWAY,
            StatusCode::SERVICE_UNAVAILABLE,
        ] {
            assert!(
                !should_fallback_to_ssh_for_http_status(fail_closed),
                "status {fail_closed} must fail closed and never fall back to SSH"
            );
        }

        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(crate::state::AppConfig::default(), store);

        for (code, expected_status) in [
            (StatusCode::BAD_REQUEST, ComputeJobStatus::Failed),
            (StatusCode::UNAUTHORIZED, ComputeJobStatus::Failed),
            (StatusCode::FORBIDDEN, ComputeJobStatus::Failed),
            (StatusCode::TOO_MANY_REQUESTS, ComputeJobStatus::Failed),
            (StatusCode::INTERNAL_SERVER_ERROR, ComputeJobStatus::Failed),
            (StatusCode::BAD_GATEWAY, ComputeJobStatus::Failed),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                ComputeJobStatus::KilledBySwitch,
            ),
        ] {
            let mock_router = axum::Router::new().route(
                "/infra/v1/compute/exec",
                post(move || async move { (code, format!("rejected-{code}")) }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let srv = tokio::spawn(async move {
                let _ = axum::serve(listener, mock_router).await;
            });

            let now = Utc::now();
            let spec = ManagedInfraSpec {
                id: "remote-fail-closed".into(),
                name: "Remote Fail Closed".into(),
                mode: ManagedInfraMode::HostNode,
                endpoint: format!("http://{addr}"),
                endpoints: vec![],
                connectivity: InfraConnectivityMode::Tailscale,
                auth_mode: InfraAuthMode::Disabled,
                oidc: None,
                allocation_mode: SessionAllocationMode::SharedHost,
                drivers: vec!["docker".into()],
                has_credentials: false,
                health: HealthState::Healthy,
                version: None,
                last_seen_at: Some(now),
                setup_state: None,
                setup_error: None,
                setup_steps: vec![],
                last_setup_at: None,
                strict_mode: false,
                ssh_target: Some("-oProxyCommand=evil".into()),
                ssh_port: Some(22),
                ssh_secret_id: None,
                compute_policy: ComputeHostPolicy::default(),
                tags: vec![],
                metadata: BTreeMap::new(),
                created_at: now,
                updated_at: now,
            };
            let req = ComputeExecRequest {
                infra_id: "remote-fail-closed".into(),
                command: "echo hi".into(),
                access_tier: ComputeAccessTier::IsolatedBuild,
                isolation: ComputeIsolationMode::Container,
                sync_workspace: ComputeWorkspaceSyncMode::None,
                workdir: None,
                container_image: None,
                timeout_secs: Some(15),
                env: BTreeMap::new(),
                fetch_artifacts: vec![],
                project_id: None,
                requester_entity_id: Some("agt-1".into()),
                workspace_patch: None,
                wait: true,
                max_cpus: None,
                max_memory_mb: None,
                max_disk_mb: None,
                cache_volume: None,
                delegated_grant: None,
            };
            let (_tx, rx) = watch::channel(None);
            let (outcome, _) = run_remote_compute_job(
                &state,
                "cjob_fail_closed",
                &spec,
                &req,
                &spec.compute_policy,
                ComputeIsolationMode::Container,
                &BTreeMap::new(),
                &[],
                Duration::from_secs(10),
                rx,
            )
            .await;

            srv.abort();
            assert_eq!(
                outcome.status, expected_status,
                "HTTP {code} must return {expected_status:?}, got: {outcome:?}"
            );
            let err_text = outcome.error.unwrap_or_default();
            assert!(
                err_text.contains(&format!("rejected-{code}"))
                    || err_text.contains(&code.as_u16().to_string()),
                "HTTP {code} must fail closed with HTTP rejection (not SSH fallback), got: {err_text}"
            );
        }

        // Verify 404 DOES fall through to Path B (where missing ssh_target returns Path B error)
        let mock_404 = axum::Router::new().route(
            "/infra/v1/compute/exec",
            post(|| async { (StatusCode::NOT_FOUND, "not found") }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_404).await;
        });
        let now = Utc::now();
        let spec_404 = ManagedInfraSpec {
            id: "remote-404".into(),
            name: "Remote 404".into(),
            mode: ManagedInfraMode::HostNode,
            endpoint: format!("http://{addr}"),
            endpoints: vec![],
            connectivity: InfraConnectivityMode::Tailscale,
            auth_mode: InfraAuthMode::Disabled,
            oidc: None,
            allocation_mode: SessionAllocationMode::SharedHost,
            drivers: vec!["docker".into()],
            has_credentials: false,
            health: HealthState::Healthy,
            version: None,
            last_seen_at: Some(now),
            setup_state: None,
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            strict_mode: false,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: ComputeHostPolicy::default(),
            tags: vec![],
            metadata: BTreeMap::new(),
            created_at: now,
            updated_at: now,
        };
        let req = ComputeExecRequest {
            infra_id: "remote-404".into(),
            command: "echo hi".into(),
            access_tier: ComputeAccessTier::IsolatedBuild,
            isolation: ComputeIsolationMode::Container,
            sync_workspace: ComputeWorkspaceSyncMode::None,
            workdir: None,
            container_image: None,
            timeout_secs: Some(15),
            env: BTreeMap::new(),
            fetch_artifacts: vec![],
            project_id: None,
            requester_entity_id: Some("agt-1".into()),
            workspace_patch: None,
            wait: true,
            max_cpus: None,
            max_memory_mb: None,
            max_disk_mb: None,
            cache_volume: None,
            delegated_grant: None,
        };
        let (_tx, rx) = watch::channel(None);
        let (outcome_404, _) = run_remote_compute_job(
            &state,
            "cjob_404",
            &spec_404,
            &req,
            &spec_404.compute_policy,
            ComputeIsolationMode::Container,
            &BTreeMap::new(),
            &[],
            Duration::from_secs(10),
            rx,
        )
        .await;
        srv.abort();
        assert_eq!(outcome_404.status, ComputeJobStatus::Failed);
        assert!(
            outcome_404
                .error
                .unwrap_or_default()
                .contains("no ssh_target configured"),
            "404 should fall through to Path B"
        );
    }

    #[tokio::test]
    async fn container_isolation_enforced_when_docker_available_even_without_default_image() {
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(crate::state::AppConfig::default(), store);

        let now = Utc::now();
        let spec = ManagedInfraSpec {
            id: "docker-station".into(),
            name: "Docker Station".into(),
            mode: ManagedInfraMode::HostNode,
            endpoint: "http://127.0.0.1:1".into(),
            endpoints: vec![],
            connectivity: metrodeck_protocol::InfraConnectivityMode::Tailscale,
            auth_mode: metrodeck_protocol::InfraAuthMode::Disabled,
            oidc: None,
            allocation_mode: metrodeck_protocol::SessionAllocationMode::SharedHost,
            drivers: vec!["docker".into()],
            has_credentials: false,
            health: metrodeck_protocol::HealthState::Healthy,
            version: None,
            last_seen_at: Some(now),
            setup_state: None,
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            strict_mode: false,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: ComputeHostPolicy::default(), // default_container_image: None
            tags: vec![],
            metadata: BTreeMap::new(),
            created_at: now,
            updated_at: now,
        };
        state.store.upsert_managed_infra(spec).unwrap();
        state
            .store
            .upsert_permission_rule(metrodeck_protocol::PermissionRule {
                id: "rule_iso_docker".into(),
                subject: "entity:agt-downgrade".into(),
                capability: "compute.exec.isolated.docker-station".into(),
                effect: PolicyEffect::Allow,
                expires_at: None,
                reason: "test".into(),
            })
            .unwrap();

        // Agent attempting to downgrade to SandboxDir MUST be rejected 403 even with default_container_image=None
        let err = start_compute_job(
            &state,
            ComputeExecRequest {
                infra_id: "docker-station".into(),
                command: "echo hi".into(),
                access_tier: ComputeAccessTier::IsolatedBuild,
                isolation: ComputeIsolationMode::SandboxDir,
                sync_workspace: ComputeWorkspaceSyncMode::None,
                workdir: None,
                container_image: None,
                timeout_secs: Some(15),
                env: BTreeMap::new(),
                fetch_artifacts: vec![],
                project_id: None,
                requester_entity_id: Some("agt-downgrade".into()),
                workspace_patch: None,
                wait: false,
                max_cpus: None,
                max_memory_mb: None,
                max_disk_mb: None,
                cache_volume: None,
                delegated_grant: None,
            },
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(err.0, StatusCode::FORBIDDEN);
        assert!(err.1.contains("sandbox_dir"));

        // Auto on docker-station resolves to Container (even with default_container_image=None)
        let job = start_compute_job(
            &state,
            ComputeExecRequest {
                infra_id: "docker-station".into(),
                command: "echo hi".into(),
                access_tier: ComputeAccessTier::IsolatedBuild,
                isolation: ComputeIsolationMode::Auto,
                sync_workspace: ComputeWorkspaceSyncMode::None,
                workdir: None,
                container_image: None,
                timeout_secs: Some(5),
                env: BTreeMap::new(),
                fetch_artifacts: vec![],
                project_id: None,
                requester_entity_id: Some("agt-downgrade".into()),
                workspace_patch: None,
                wait: false,
                max_cpus: None,
                max_memory_mb: None,
                max_disk_mb: None,
                cache_volume: None,
                delegated_grant: None,
            },
            false,
        )
        .await
        .unwrap();
        assert_eq!(job.isolation_used, ComputeIsolationMode::Container);
    }

    #[test]
    fn r6_remote_compute_exec_sanitizes_requester_project_sync_and_artifacts() {
        let mut req = ComputeExecRequest {
            infra_id: "other-station".into(),
            command: "echo test".into(),
            access_tier: ComputeAccessTier::DirectSsh,
            isolation: ComputeIsolationMode::Auto,
            sync_workspace: ComputeWorkspaceSyncMode::GitPatch,
            workdir: None,
            container_image: None,
            timeout_secs: Some(30),
            env: BTreeMap::new(),
            fetch_artifacts: vec!["target/release/bin".into()],
            project_id: Some("secret-project".into()),
            requester_entity_id: Some("spoofed-local-admin-agent".into()),
            workspace_patch: Some("diff --git a/x b/x\n".into()),
            wait: true,
            max_cpus: None,
            max_memory_mb: None,
            max_disk_mb: None,
            cache_volume: Some("ore-cargo-target".into()),
            delegated_grant: None,
        };
        sanitize_remote_compute_exec_request(&mut req, "peer-tenant-1");
        assert_eq!(req.infra_id, "local-pc");
        assert_eq!(req.access_tier, ComputeAccessTier::IsolatedBuild);
        assert_eq!(
            req.requester_entity_id.as_deref(),
            Some("infra-peer:peer-tenant-1")
        );
        assert!(req.project_id.is_none());
        assert_eq!(req.sync_workspace, ComputeWorkspaceSyncMode::None);
        assert!(req.fetch_artifacts.is_empty());
        assert_eq!(
            req.workspace_patch.as_deref(),
            Some("diff --git a/x b/x\n"),
            "inline workspace_patch must continue to work"
        );
    }

    #[tokio::test]
    async fn r6_fetch_remote_capabilities_blocks_literal_metadata_ips_and_sandbox_uses_daemon_dir() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-compute-r6-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        // Sandbox root lives inside the daemon-owned data dir (NOT shared /tmp/mdt-compute*)
        let root = local_compute_root_dir(&state);
        assert!(
            root.starts_with(&tmp),
            "compute sandbox root {} must live under daemon data dir {}",
            root.display(),
            tmp.display()
        );
        ensure_private_dir_0700(&root).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&root).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700);
        }

        // Literal metadata IPs are rejected before sending any HTTP request
        let http = crate::net_security::build_lan_http_client(Duration::from_secs(2), false).unwrap();
        let now = Utc::now();
        for bad_ep in [
            "http://169.254.169.254",
            "http://[fd00:ec2::254]",
            "http://100.100.100.200",
        ] {
            let spec = ManagedInfraSpec {
                id: "meta-ssrf".into(),
                name: "Meta".into(),
                mode: ManagedInfraMode::HostNode,
                endpoint: bad_ep.into(),
                endpoints: vec![],
                connectivity: Default::default(),
                auth_mode: metrodeck_protocol::InfraAuthMode::Disabled,
                oidc: None,
                allocation_mode: metrodeck_protocol::SessionAllocationMode::SharedHost,
                drivers: vec![],
                has_credentials: false,
                health: metrodeck_protocol::HealthState::Healthy,
                version: None,
                last_seen_at: None,
                setup_state: None,
                setup_error: None,
                setup_steps: vec![],
                last_setup_at: None,
                strict_mode: false,
                ssh_target: None,
                ssh_port: None,
                ssh_secret_id: None,
                compute_policy: ComputeHostPolicy::default(),
                tags: vec![],
                metadata: BTreeMap::new(),
                created_at: now,
                updated_at: now,
            };
            assert!(
                fetch_remote_capabilities(&state, &spec, &http).await.is_none(),
                "metadata endpoint {bad_ep} must be rejected"
            );
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn telemetry_history_ring_buffer_dedups_bursts_and_caps_at_max() {
        let mgr = ComputeManager::new();
        let t0 = Utc::now();
        let sample = |cpu: f64, mem_used: u64, mem_total: u64| ComputeTelemetry {
            cpu_usage_pct: Some(cpu),
            memory_used_mb: Some(mem_used),
            memory_total_mb: Some(mem_total),
            disk_used_gb: Some(250.0),
            disk_total_gb: Some(1000.0),
            temperature_c: None,
            uptime_sec: Some(3600),
            active_vms: None,
        };

        // First sample recorded
        mgr.record_telemetry_sample("homelab", &sample(12.34, 8192, 32768), t0);
        // Sample within 1 second updates in-place instead of adding a duplicate
        mgr.record_telemetry_sample(
            "homelab",
            &sample(24.66, 16384, 32768),
            t0 + chrono::Duration::seconds(1),
        );
        let hist = mgr.telemetry_history("homelab");
        assert_eq!(hist.len(), 1);
        assert_eq!(hist[0].cpu_usage_pct, Some(24.7));
        assert_eq!(hist[0].memory_pct, Some(50.0));
        assert_eq!(hist[0].disk_pct, Some(25.0));

        // 70 spaced samples -> capped at MAX_TELEMETRY_HISTORY_POINTS (60), keeping newest
        for i in 1..=70 {
            mgr.record_telemetry_sample(
                "homelab",
                &sample(i as f64, 8192, 32768),
                t0 + chrono::Duration::seconds((i as i64) * 15),
            );
        }
        let hist = mgr.telemetry_history("homelab");
        assert_eq!(hist.len(), MAX_TELEMETRY_HISTORY_POINTS);
        assert_eq!(hist.first().and_then(|p| p.cpu_usage_pct), Some(11.0));
        assert_eq!(hist.last().and_then(|p| p.cpu_usage_pct), Some(70.0));
    }

    #[tokio::test]
    async fn build_compute_catalog_fetches_live_remote_telemetry_and_history_for_homelab() {
        use axum::{routing::get, Router};

        let mock_app = Router::new()
            .route(
                "/infra/v1/telemetry",
                get(|| async {
                    Json(json!({
                        "ok": true,
                        "health": "healthy",
                        "compute": {
                            "cpu_usage_pct": 34.5,
                            "memory_used_mb": 24576,
                            "memory_total_mb": 65536,
                            "disk_used_gb": 420.0,
                            "disk_total_gb": 2000.0,
                            "uptime_sec": 86400
                        }
                    }))
                }),
            )
            .route(
                "/infra/v1/compute/capabilities",
                get(|| async {
                    Json(json!({
                        "ok": true,
                        "capabilities": {
                            "hostname": "homelab",
                            "os": "linux",
                            "arch": "x86_64",
                            "cpu_cores": 16,
                            "toolchains": ["rust", "node", "docker"],
                            "gpu_name": "NVIDIA RTX 4090",
                            "gpu_vram_mb": 24576,
                            "docker_available": true,
                            "proxmox_available": false,
                            "lockai_available": false,
                            "probed_at": Utc::now().to_rfc3339()
                        }
                    }))
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_app).await;
        });

        let tmp = std::env::temp_dir().join(format!(
            "mdt-compute-homelab-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());
        let now = Utc::now();
        let spec = ManagedInfraSpec {
            id: "infra-homelab-test".into(),
            name: "homelab".into(),
            mode: ManagedInfraMode::HostNode,
            endpoint: format!("http://{addr}"),
            endpoints: vec![],
            connectivity: Default::default(),
            auth_mode: InfraAuthMode::Disabled,
            oidc: None,
            allocation_mode: metrodeck_protocol::SessionAllocationMode::SharedHost,
            drivers: vec!["local".into(), "tmux".into()],
            has_credentials: false,
            health: HealthState::Healthy,
            version: Some("0.3.3".into()),
            last_seen_at: Some(now),
            setup_state: None,
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            strict_mode: false,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: ComputeHostPolicy::default(),
            tags: vec!["homelab".into()],
            metadata: BTreeMap::new(),
            created_at: now,
            updated_at: now,
        };
        state.store.upsert_managed_infra(spec).unwrap();

        // Notice: `infra_snapshots` in SQLite is completely EMPTY before calling build_compute_catalog!
        assert!(state.store.list_infra_snapshots().unwrap().is_empty());

        let catalog = build_compute_catalog(
            &state,
            &CatalogQueryOptions {
                requester_entity_id: None,
                project_id: None,
                toolchain: None,
                min_memory_mb: None,
                include_paused: true,
                operator_mode: true,
            },
        )
        .await;

        let homelab = catalog
            .entries
            .iter()
            .find(|e| e.infra_id == "infra-homelab-test")
            .expect("homelab must appear in compute catalog");
        let telem = homelab
            .compute_telemetry
            .as_ref()
            .expect("homelab must have live compute_telemetry fetched");
        assert_eq!(telem.cpu_usage_pct, Some(34.5));
        assert_eq!(telem.memory_used_mb, Some(24576));
        assert_eq!(telem.memory_total_mb, Some(65536));
        assert_eq!(homelab.capabilities.as_ref().map(|c| c.cpu_cores), Some(16));
        assert_eq!(homelab.telemetry_history.len(), 1);
        assert_eq!(homelab.telemetry_history[0].cpu_usage_pct, Some(34.5));
        assert_eq!(homelab.telemetry_history[0].memory_pct, Some(37.5));

        // Snapshot should also have been persisted for Dashboard/MCP freshness
        let snaps = state.store.list_infra_snapshots().unwrap();
        assert!(
            snaps.iter().any(|s| s.node_id == "infra-homelab-test"),
            "live catalog fetch must persist initial infra snapshot"
        );

        srv.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
