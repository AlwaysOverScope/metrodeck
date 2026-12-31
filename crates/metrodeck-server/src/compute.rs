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

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use base64::{engine::general_purpose::{STANDARD as BASE64_STD, URL_SAFE_NO_PAD}, Engine as _};
use chrono::{DateTime, Utc};
use metrodeck_policy::{EvalContext, PolicyProver};
use metrodeck_protocol::{
    ClearComputeCacheRequest, ComputeAccessTier, ComputeCacheEntry, ComputeCapabilities,
    ComputeCatalogEntry, ComputeCatalogResponse, ComputeDelegatedGrant, ComputeExecRequest,
    ComputeHostPolicy, ComputeIsolationDetails, ComputeIsolationMode, ComputeJobPriority,
    ComputeJobRecord, ComputeJobStatus, ComputeLimitsEnforcement, ComputeTelemetry,
    ComputeWorkspaceSyncMode, ContainerEngineAction, ContainerEngineRequest,
    ContainerEngineResponse, HealthState, HostComputeMode, InfraAuthMode, KillSwitchRequest,
    KillSwitchResponse, ManagedInfraMode, ManagedInfraSpec, OwnerActivityRequest, PermissionRule,
    PolicyDecision, PolicyEffect, TelemetryHistoryPoint, UpdateComputePolicyRequest,
    WorkspaceSyncManifest,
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
    resolve_active_infra_base_url,
    resolve_infra_auth_token_fresh_for_endpoint, shell_single_quote, validate_ssh_target,
    LOCAL_INFRA_SETTING_KEY,
};
use crate::state::AppState;

const MAX_RETAINED_JOBS: usize = 500;
const MAX_PERSISTED_JOBS: usize = 60;
const MAX_PERSISTED_TAIL_BYTES: usize = 128 * 1024;
const MAX_TELEMETRY_HISTORY_POINTS: usize = 60;
const MAX_TELEMETRY_TRACKED_MACHINES: usize = 128;
const MIN_TELEMETRY_SAMPLE_GAP_SECS: i64 = 3;
const REMOTE_CAPS_CACHE_TTL_SECS: i64 = 60;
const MAX_OUTPUT_BYTES: usize = 512 * 1024;
const MAX_TIMEOUT_SECS: u64 = 3600;
const MIN_TIMEOUT_SECS: u64 = 5;
const DEFAULT_TIMEOUT_SECS: u64 = 600;
const MAX_PATCH_BYTES: usize = 4 * 1024 * 1024;
const MAX_WORKSPACE_ARCHIVE_BYTES: usize = 50 * 1024 * 1024;
const MAX_WORKSPACE_UNPACK_BYTES: u64 = 512 * 1024 * 1024;
const MAX_ARTIFACT_ARCHIVE_BYTES: usize = 50 * 1024 * 1024;
const MAX_SYNC_MANIFEST_FILES: usize = 200;
const DEFAULT_BUILD_CONTAINER_IMAGE: &str = "ubuntu:24.04";
const DEFAULT_JOB_MEMORY_MB: u64 = 16_384;
const DEFAULT_JOB_DISK_MB: u64 = 65_536;
const MAX_DELEGATED_GRANT_TTL_SECS: i64 = 7 * 86_400;
const MAX_DELEGATED_PROOF_WINDOW_SECS: i64 = 300;
const MAX_DELEGATED_GRANT_REPLAY_CACHE: usize = 4096;
const DELEGATED_GRANT_HMAC_DOMAIN: &str = "metrodeck-compute-delegated-grant-v2:";
const COMPUTE_REVOKED_GRANTS_SETTING_KEY: &str = "compute_revoked_delegated_grants";
const COMPUTE_RECENT_JOBS_SETTING_KEY: &str = "compute_recent_jobs";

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
        if let Some(p) = self.0.take() {
            crate::compute_cleanup::remove_dir_in_background(p);
        }
    }
}

/// Drop guard that removes a job's "still running" marker once the job is over.
struct RunningMarkerGuard {
    compute_root: PathBuf,
    job_id: String,
}

impl Drop for RunningMarkerGuard {
    fn drop(&mut self) {
        crate::compute_cleanup::remove_running_marker(&self.compute_root, &self.job_id);
    }
}


struct ActiveJobEntry {
    infra_id: String,
    requester_entity_id: Option<String>,
    cancel_tx: watch::Sender<Option<(ComputeJobStatus, String)>>,
}

struct QueuedJobCancelEntry {
    /// Target `infra_id` (`None` when queued in fleet-wide `"auto"` mode).
    target_infra_id: Option<String>,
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
    queued_cancels: Arc<Mutex<HashMap<String, QueuedJobCancelEntry>>>,
    slot_notify: Arc<tokio::sync::Notify>,
    jobs: Arc<Mutex<VecDeque<ComputeJobRecord>>>,
    fetched_jobs: Arc<Mutex<HashSet<String>>>,
    persisted_jobs_loaded: Arc<AtomicBool>,
    preferred_container_runtime: Arc<Mutex<Option<String>>>,
    local_caps_cache: Arc<Mutex<Option<(DateTime<Utc>, ComputeCapabilities)>>>,
    remote_caps_cache: Arc<Mutex<HashMap<String, (DateTime<Utc>, ComputeCapabilities)>>>,
    telemetry_history: Arc<Mutex<HashMap<String, VecDeque<TelemetryHistoryPoint>>>>,
    revoked_delegated_grants: Arc<Mutex<HashMap<String, DateTime<Utc>>>>,
    delegated_grants_revoked_before: Arc<Mutex<Option<DateTime<Utc>>>>,
    seen_delegated_jtis: Arc<Mutex<HashMap<String, DateTime<Utc>>>>,
    /// Set while the daemon waits to restart: no new job starts, running ones finish.
    draining: Arc<std::sync::atomic::AtomicBool>,
    /// Each running local job's share of its machine's combined budget, by job id.
    budget_reservations: Arc<Mutex<HashMap<String, BudgetReservationEntry>>>,
}

impl ComputeManager {
    /// What the jobs running on `infra_id` have reserved between them.
    pub fn budget_in_use(&self, infra_id: &str) -> HostJobBudgetUsage {
        let guard = self
            .budget_reservations
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        Self::usage_of(&guard, infra_id)
    }

    fn usage_of(
        map: &HashMap<String, BudgetReservationEntry>,
        infra_id: &str,
    ) -> HostJobBudgetUsage {
        let mut usage = HostJobBudgetUsage::default();
        for r in map.values().filter(|r| r.infra_id == infra_id) {
            usage.jobs += 1;
            usage.cpus += r.cpus;
            usage.memory_mb = usage.memory_mb.saturating_add(r.memory_mb);
            usage.disk_mb = usage.disk_mb.saturating_add(r.disk_mb);
        }
        usage
    }

    /// Fit a job into what `infra_id`'s budget has left and hold that share until the returned
    /// reservation is dropped. Checking and reserving happen under one lock, so two jobs arriving
    /// together cannot both take the last share.
    pub(crate) fn reserve_job_budget(
        &self,
        job_id: &str,
        infra_id: &str,
        budget: &HostJobBudget,
        ask: &JobResourceAsk,
    ) -> Result<((f64, u64, u64), JobBudgetReservation), String> {
        let mut guard = self
            .budget_reservations
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let in_use = Self::usage_of(&guard, infra_id);
        let granted = fit_job_into_budget(budget, &in_use, ask)?;
        guard.insert(
            job_id.to_string(),
            BudgetReservationEntry {
                infra_id: infra_id.to_string(),
                cpus: granted.0,
                memory_mb: granted.1,
                disk_mb: granted.2,
            },
        );
        Ok((
            granted,
            JobBudgetReservation {
                compute: self.clone(),
                job_id: job_id.to_string(),
            },
        ))
    }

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
                let clean = k.trim();
                if !clean.is_empty() && exp > now {
                    map.entry(clean.to_string()).or_insert(exp);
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
        let clean_rule_id = rule_id.trim();
        if clean_rule_id.is_empty() {
            return true;
        }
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
        map.get(clean_rule_id).is_some_and(|exp| *exp > now)
    }

    /// Atomically check whether `jti` has already been seen and record it until `proof_expires_at`.
    /// Returns `true` if `jti` is fresh (first use), or `false` if this is a replay.
    pub fn check_and_record_delegated_jti(
        &self,
        jti: &str,
        proof_expires_at: DateTime<Utc>,
    ) -> bool {
        let clean = jti.trim();
        if clean.is_empty() {
            return false;
        }
        let now = Utc::now();
        let mut map = self
            .seen_delegated_jtis
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.retain(|_, exp| *exp > now);
        if map.contains_key(clean) {
            return false;
        }
        if map.len() >= MAX_DELEGATED_GRANT_REPLAY_CACHE {
            if let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, exp)| *exp)
                .map(|(k, _)| k.clone())
            {
                map.remove(&oldest_key);
            }
        }
        map.insert(clean.to_string(), proof_expires_at);
        true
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

    pub(crate) fn cached_remote_capabilities(&self, infra_id: &str) -> Option<ComputeCapabilities> {
        let guard = self.remote_caps_cache.lock().unwrap_or_else(|e| e.into_inner());
        let (ts, caps) = guard.get(infra_id)?;
        if Utc::now().signed_duration_since(*ts).num_seconds() < REMOTE_CAPS_CACHE_TTL_SECS {
            Some(caps.clone())
        } else {
            None
        }
    }

    pub(crate) fn put_remote_capabilities(&self, infra_id: &str, caps: ComputeCapabilities) {
        let mut guard = self.remote_caps_cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(infra_id.to_string(), (Utc::now(), caps));
    }

    pub(crate) fn invalidate_remote_capabilities(&self, infra_id: &str) {
        let mut guard = self.remote_caps_cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.remove(infra_id);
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

    /// Look up a compute job in memory or lazily hydrated from durable SQLite storage,
    /// marking terminal jobs as fetched so eviction prefers already-fetched records.
    pub fn get_job_and_mark_fetched(
        &self,
        state: &AppState,
        job_id: &str,
    ) -> Option<ComputeJobRecord> {
        self.ensure_persisted_jobs_loaded(state);
        let found = self.get_job(job_id);
        if let Some(ref rec) = found {
            if !matches!(
                rec.status,
                ComputeJobStatus::Queued | ComputeJobStatus::Syncing | ComputeJobStatus::Running
            ) {
                let mut f = self
                    .fetched_jobs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                f.insert(job_id.to_string());
            }
        }
        found
    }

    pub fn list_jobs_hydrated(
        &self,
        state: &AppState,
        infra_id: Option<&str>,
        project_id: Option<&str>,
    ) -> Vec<ComputeJobRecord> {
        self.ensure_persisted_jobs_loaded(state);
        self.list_jobs(infra_id, project_id)
    }

    fn ensure_persisted_jobs_loaded(&self, state: &AppState) {
        if self.persisted_jobs_loaded.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Ok(Some(saved)) = state
            .store
            .get_system_setting::<Vec<ComputeJobRecord>>(COMPUTE_RECENT_JOBS_SETTING_KEY)
        {
            let mut guard = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
            let existing: HashSet<String> = guard.iter().map(|j| j.job_id.clone()).collect();
            for rec in saved {
                if !existing.contains(&rec.job_id) && guard.len() < MAX_RETAINED_JOBS {
                    guard.push_back(rec);
                }
            }
        }
    }

    pub(crate) fn persist_recent_jobs_to_store(&self, state: &AppState) {
        let snapshot: Vec<ComputeJobRecord> = {
            let guard = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .iter()
                .filter(|j| {
                    !matches!(
                        j.status,
                        ComputeJobStatus::Queued
                            | ComputeJobStatus::Syncing
                            | ComputeJobStatus::Running
                    )
                })
                .take(MAX_PERSISTED_JOBS)
                .map(|j| {
                    let mut c = j.clone();
                    c.artifacts_archive_b64 = None;
                    if c.stdout_tail.len() > MAX_PERSISTED_TAIL_BYTES {
                        let start = c.stdout_tail.len() - MAX_PERSISTED_TAIL_BYTES;
                        let mut cut = start;
                        while cut < c.stdout_tail.len() && !c.stdout_tail.is_char_boundary(cut) {
                            cut += 1;
                        }
                        c.stdout_tail = c.stdout_tail[cut..].to_string();
                    }
                    if c.stderr_tail.len() > MAX_PERSISTED_TAIL_BYTES {
                        let start = c.stderr_tail.len() - MAX_PERSISTED_TAIL_BYTES;
                        let mut cut = start;
                        while cut < c.stderr_tail.len() && !c.stderr_tail.is_char_boundary(cut) {
                            cut += 1;
                        }
                        c.stderr_tail = c.stderr_tail[cut..].to_string();
                    }
                    c
                })
                .collect()
        };
        let _ = state
            .store
            .set_system_setting(COMPUTE_RECENT_JOBS_SETTING_KEY, &snapshot);
    }

    pub fn active_count_for_infra(&self, infra_id: &str) -> u32 {
        let guard = self.active.lock().unwrap();
        guard.values().filter(|e| e.infra_id == infra_id).count() as u32
    }

    /// Count active jobs on `infra_id` that have been running for at least 60 seconds,
    /// signaling to agents that the machine is already occupied by a long-running build.
    pub fn active_long_jobs_count_for_infra(&self, infra_id: &str) -> u32 {
        let now = Utc::now();
        let jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        jobs.iter()
            .filter(|j| {
                j.infra_id == infra_id
                    && j.status == ComputeJobStatus::Running
                    && j.started_at
                        .map(|s| (now - s).num_seconds() >= 60)
                        .unwrap_or(false)
            })
            .count() as u32
    }

    pub(crate) fn insert_job(&self, record: ComputeJobRecord) {
        let mut guard = self.jobs.lock().unwrap();
        if let Some(existing) = guard.iter_mut().find(|j| j.job_id == record.job_id) {
            *existing = record;
            return;
        }
        guard.push_front(record);
        if guard.len() > MAX_RETAINED_JOBS {
            let fetched = self
                .fetched_jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            while guard.len() > MAX_RETAINED_JOBS {
                // Prefer evicting the oldest already-fetched terminal job so unfetched results
                // (status, full output, exit code) are never evicted prematurely.
                if let Some(idx) = guard.iter().rposition(|j| {
                    fetched.contains(&j.job_id)
                        && !matches!(
                            j.status,
                            ComputeJobStatus::Queued
                                | ComputeJobStatus::Syncing
                                | ComputeJobStatus::Running
                        )
                }) {
                    guard.remove(idx);
                } else if let Some(idx) = guard.iter().rposition(|j| {
                    !matches!(
                        j.status,
                        ComputeJobStatus::Queued
                            | ComputeJobStatus::Syncing
                            | ComputeJobStatus::Running
                    )
                }) {
                    guard.remove(idx);
                } else {
                    guard.pop_back();
                }
            }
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
        {
            let mut guard = self.active.lock().unwrap();
            guard.remove(job_id);
        }
        self.notify_slots_changed();
    }

    /// Wake any jobs waiting in the fleet spillover queue because a job finished or an operator
    /// updated machine limits, availability, or kill-switch state.
    pub fn notify_slots_changed(&self) {
        self.slot_notify.notify_waiters();
    }

    fn register_queued(
        &self,
        job_id: &str,
        target_infra_id: Option<String>,
        requester_entity_id: Option<String>,
    ) -> watch::Receiver<Option<(ComputeJobStatus, String)>> {
        let (tx, rx) = watch::channel(None);
        let mut guard = self.queued_cancels.lock().unwrap();
        guard.insert(
            job_id.to_string(),
            QueuedJobCancelEntry {
                target_infra_id,
                requester_entity_id,
                cancel_tx: tx,
            },
        );
        rx
    }

    fn unregister_queued(&self, job_id: &str) {
        let mut guard = self.queued_cancels.lock().unwrap();
        guard.remove(job_id);
    }

    /// Jobs running right now, on any machine this daemon started them on.
    pub fn active_total(&self) -> usize {
        self.active.lock().unwrap().len()
    }

    /// Stop accepting new jobs, ahead of a restart.
    pub fn begin_drain(&self) {
        self.draining
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Accept jobs again (the restart did not happen).
    pub fn end_drain(&self) {
        self.draining
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn is_draining(&self) -> bool {
        self.draining.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Immediately terminate all active compute jobs targeting `infra_id`.
    pub fn kill_all_for_infra(
        &self,
        infra_id: &str,
        status: ComputeJobStatus,
        reason: &str,
    ) -> usize {
        let targets: Vec<watch::Sender<Option<(ComputeJobStatus, String)>>> = {
            let mut list: Vec<_> = {
                let guard = self.active.lock().unwrap();
                guard
                    .values()
                    .filter(|e| e.infra_id == infra_id)
                    .map(|e| e.cancel_tx.clone())
                    .collect()
            };
            let q_guard = self.queued_cancels.lock().unwrap();
            list.extend(
                q_guard
                    .values()
                    .filter(|e| e.target_infra_id.as_deref() == Some(infra_id))
                    .map(|e| e.cancel_tx.clone()),
            );
            list
        };
        let mut count = 0;
        for tx in targets {
            let _ = tx.send(Some((status, reason.to_string())));
            count += 1;
        }
        count
    }

    /// Cancel a single active or queued compute job. If `requester_entity_id` is supplied (agent caller),
    /// only allows cancelling jobs started by that same agent.
    pub fn cancel_job(
        &self,
        job_id: &str,
        requester_entity_id: Option<&str>,
        reason: &str,
    ) -> Result<bool, String> {
        let active_tx = {
            let guard = self.active.lock().unwrap();
            if let Some(entry) = guard.get(job_id) {
                if let Some(req_id) = requester_entity_id {
                    if entry.requester_entity_id.as_deref() != Some(req_id) {
                        return Err("cannot cancel a compute job started by another session".into());
                    }
                }
                Some(entry.cancel_tx.clone())
            } else {
                None
            }
        };
        if let Some(tx) = active_tx {
            let _ = tx.send(Some((ComputeJobStatus::Cancelled, reason.to_string())));
            return Ok(true);
        }

        let queued_tx = {
            let guard = self.queued_cancels.lock().unwrap();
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
        let _ = queued_tx.send(Some((ComputeJobStatus::Cancelled, reason.to_string())));
        Ok(true)
    }

    /// Sync the owner-configured preferred container runtime (`auto`, `docker_desktop`, `wsl_docker`,
    /// `podman`, `colima`, or `wsl-docker:<distro>`) and invalidate cached capabilities if it changed.
    pub fn sync_preferred_container_runtime(&self, pref: Option<&str>) {
        let normalized = pref.and_then(validate_preferred_container_runtime);
        let changed = {
            let mut guard = self
                .preferred_container_runtime
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if *guard != normalized {
                *guard = normalized;
                true
            } else {
                false
            }
        };
        if changed {
            self.invalidate_local_capabilities_cache();
        }
    }

    /// Probe local hardware, OS, arch, and installed build toolchains (cached for 60s, or 15s
    /// when a container CLI is installed without a running engine so engine startup is noticed fast).
    pub fn probe_local_capabilities(&self) -> ComputeCapabilities {
        {
            let guard = self.local_caps_cache.lock().unwrap();
            if let Some((ts, ref caps)) = *guard {
                let ttl_secs = if caps.container_cli_installed && !caps.container_engine_running {
                    15
                } else {
                    60
                };
                if Utc::now().signed_duration_since(ts).num_seconds() < ttl_secs {
                    return caps.clone();
                }
            }
        }

        let pref = self
            .preferred_container_runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let caps = detect_local_capabilities_fresh_with_preference(pref.as_deref());
        {
            let mut guard = self.local_caps_cache.lock().unwrap();
            *guard = Some((Utc::now(), caps.clone()));
        }
        caps
    }

    /// Clear cached local capabilities so the next probe immediately observes newly started
    /// or stopped container engines (e.g. after `operator_fleet_container_engine`).
    pub fn invalidate_local_capabilities_cache(&self) {
        let mut guard = self.local_caps_cache.lock().unwrap();
        *guard = None;
    }

    #[cfg(test)]
    pub(crate) fn set_local_caps_cache_for_test(&self, caps: ComputeCapabilities) {
        let mut guard = self.local_caps_cache.lock().unwrap();
        *guard = Some((Utc::now(), caps));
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

/// Validate per-job CPU, memory, and disk limits against the target host's configured ceilings.
/// `target_cores` is the target host's CPU core count (so a smaller coordinating machine does NOT
/// artificially clamp jobs dispatched to a high-core remote host like a 32-core desktop).
/// Returns `(effective_cpus, effective_memory_mb, effective_disk_mb)`.
pub fn validate_job_resource_limits(
    req: &ComputeExecRequest,
    policy: &ComputeHostPolicy,
    target_cores: Option<f64>,
) -> Result<(f64, u64, u64), String> {
    let cores = target_cores
        .filter(|c| c.is_finite() && *c >= 1.0)
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| n.get() as f64)
                .unwrap_or(2.0)
        });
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

/// What all running jobs on one machine may use together, from its policy. `None` means that
/// resource has no combined limit.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize)]
pub struct HostJobBudget {
    pub cpus: Option<f64>,
    pub memory_mb: Option<u64>,
    pub disk_mb: Option<u64>,
}

impl HostJobBudget {
    pub fn from_policy(policy: &ComputeHostPolicy, cores: f64) -> Self {
        Self {
            cpus: policy
                .total_cpu_pct
                .map(|pct| ((cores.max(1.0) * pct as f64) / 100.0).max(0.5)),
            memory_mb: policy.total_memory_mb,
            disk_mb: policy.total_disk_mb,
        }
    }

    pub fn is_limited(&self) -> bool {
        self.cpus.is_some() || self.memory_mb.is_some() || self.disk_mb.is_some()
    }
}

/// What the jobs running on a machine have reserved between them.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize)]
pub struct HostJobBudgetUsage {
    pub jobs: usize,
    pub cpus: f64,
    pub memory_mb: u64,
    pub disk_mb: u64,
}

/// What a job asks for: its own limits, and whether it named memory and disk itself (a job that
/// did is not handed less than it named; one that did not takes what is left).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct JobResourceAsk {
    pub cpus: f64,
    pub memory_mb: u64,
    pub disk_mb: u64,
    pub memory_named: bool,
    pub disk_named: bool,
}

/// Smallest share worth starting a job with when it only gets what is left over.
const MIN_FIT_CPUS: f64 = 0.25;
const MIN_FIT_MEMORY_MB: u64 = 512;
const MIN_FIT_DISK_MB: u64 = 1024;

/// Fit a job into what the machine's combined budget has left. Fewer CPUs only slow a job down,
/// so CPU is always trimmed to fit; memory and disk are trimmed only when the job did not name
/// them, since a build given less memory than it asked for would be killed partway.
pub(crate) fn fit_job_into_budget(
    budget: &HostJobBudget,
    in_use: &HostJobBudgetUsage,
    ask: &JobResourceAsk,
) -> Result<(f64, u64, u64), String> {
    let busy = |what: String| {
        format!(
            "{what} ({} job(s) running); try again when one finishes",
            in_use.jobs
        )
    };
    let cpus = match budget.cpus {
        Some(total) => {
            let left = total - in_use.cpus;
            if left < MIN_FIT_CPUS {
                return Err(busy(format!(
                    "all {total:.1} CPU cores this machine gives to jobs are in use"
                )));
            }
            ask.cpus.min(left)
        }
        None => ask.cpus,
    };
    let fit = |total: Option<u64>, used: u64, want: u64, named: bool, min: u64, unit: &str| {
        let Some(total) = total else {
            return Ok(want);
        };
        let left = total.saturating_sub(used);
        if want <= left {
            Ok(want)
        } else if !named && left >= min {
            Ok(left)
        } else if named {
            Err(busy(format!(
                "the job asks for {want} MiB of {unit} but only {left} of the {total} MiB \
                 this machine gives to jobs is free"
            )))
        } else {
            Err(busy(format!(
                "the {total} MiB of {unit} this machine gives to jobs is in use"
            )))
        }
    };
    let memory_mb = fit(
        budget.memory_mb,
        in_use.memory_mb,
        ask.memory_mb,
        ask.memory_named,
        MIN_FIT_MEMORY_MB,
        "memory",
    )?;
    let disk_mb = fit(
        budget.disk_mb,
        in_use.disk_mb,
        ask.disk_mb,
        ask.disk_named,
        MIN_FIT_DISK_MB,
        "disk",
    )?;
    Ok((cpus, memory_mb, disk_mb))
}

/// Holds a job's share of its machine's budget; gives it back when dropped.
pub(crate) struct JobBudgetReservation {
    compute: ComputeManager,
    job_id: String,
}

impl Drop for JobBudgetReservation {
    fn drop(&mut self) {
        self.compute
            .budget_reservations
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.job_id);
    }
}

#[derive(Debug, Clone)]
struct BudgetReservationEntry {
    infra_id: String,
    cpus: f64,
    memory_mb: u64,
    disk_mb: u64,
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

/// Build a hardened HTTP client for a remote Operator Fleet station endpoint (`base`),
/// enforcing DNS-pinned OIDC transport (fail-closed) when `auth_mode == Oidc`, and
/// `build_lan_http_client` (`Policy::none()`, `SsrfBlockingResolver`, `no_proxy()`) otherwise.
async fn build_verified_compute_http_client(
    spec: &ManagedInfraSpec,
    base: &str,
    timeout: Duration,
) -> Result<reqwest::Client, String> {
    if crate::extensions::validate_outbound_http_url(base, &[]).is_err() {
        return Err(format!(
            "blocked outbound compute URL for '{}' by SSRF guard",
            spec.name
        ));
    }
    if effective_infra_auth_mode(spec) == InfraAuthMode::Oidc {
        let Some(tr) = crate::peer_federation::resolve_secure_oidc_peer_transport(base).await
        else {
            tracing::warn!(
                infra_id = %spec.id,
                endpoint = %base,
                "Refusing OIDC compute request over insecure/unverified transport"
            );
            return Err(format!(
                "refusing OIDC compute request to '{}' over insecure/unverified transport",
                spec.name
            ));
        };
        match &tr {
            crate::peer_federation::ValidatedOidcTransport::HttpsOrLoopback => {
                crate::net_security::build_lan_http_client(timeout, false)
            }
            crate::peer_federation::ValidatedOidcTransport::PinnedMesh { .. } => {
                crate::peer_federation::build_pinned_oidc_client(&tr, timeout).ok_or_else(|| {
                    format!(
                        "failed to build pinned OIDC mesh HTTP client for '{}'",
                        spec.name
                    )
                })
            }
        }
    } else {
        crate::net_security::build_lan_http_client(timeout, false)
    }
}

fn generate_delegated_grant_jti() -> String {
    use ring::rand::{SecureRandom, SystemRandom};
    let rng = SystemRandom::new();
    let mut bytes = [0u8; 16];
    if rng.fill(&mut bytes).is_err() {
        let fallback = uuid::Uuid::new_v4();
        bytes.copy_from_slice(fallback.as_bytes());
    }
    let mut out = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn hex_encode_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn isolation_mode_wire_str(mode: ComputeIsolationMode) -> &'static str {
    match mode {
        ComputeIsolationMode::Auto => "auto",
        ComputeIsolationMode::Vm => "vm",
        ComputeIsolationMode::Container => "container",
        ComputeIsolationMode::SandboxDir => "sandbox_dir",
        ComputeIsolationMode::DirectSsh => "direct_ssh",
    }
}

fn push_binding_lp(buf: &mut String, name: &str, val: &str) {
    use std::fmt::Write;
    let _ = write!(buf, "{name}={}:{val};", val.len());
}

/// Compute a canonical SHA-256 request binding hash for a dispatched `ComputeExecRequest`.
/// Binds `command`, `container_image`, `isolation`, `approved_isolation`, `max_cpus`,
/// `max_memory_mb`, `max_disk_mb`, and `cache_volume` so a captured delegated grant can never
/// be mutated to run a different command, image, resource envelope, or `SandboxDir` downgrade.
pub fn compute_exec_request_binding_sha256(
    req: &ComputeExecRequest,
    approved_isolation: Option<ComputeIsolationMode>,
) -> String {
    let mut canonical = String::from("bind-v1;kind=exec;");
    push_binding_lp(&mut canonical, "command", &req.command);
    push_binding_lp(
        &mut canonical,
        "container_image",
        req.container_image.as_deref().unwrap_or(""),
    );
    push_binding_lp(&mut canonical, "isolation", isolation_mode_wire_str(req.isolation));
    push_binding_lp(
        &mut canonical,
        "approved_isolation",
        approved_isolation.map(isolation_mode_wire_str).unwrap_or(""),
    );
    let cpus_s = req
        .max_cpus
        .map(|v| {
            if v.is_finite() {
                format!("{v:.6}")
            } else {
                "invalid".to_string()
            }
        })
        .unwrap_or_default();
    push_binding_lp(&mut canonical, "max_cpus", &cpus_s);
    let mem_s = req.max_memory_mb.map(|v| v.to_string()).unwrap_or_default();
    push_binding_lp(&mut canonical, "max_memory_mb", &mem_s);
    let disk_s = req.max_disk_mb.map(|v| v.to_string()).unwrap_or_default();
    push_binding_lp(&mut canonical, "max_disk_mb", &disk_s);
    push_binding_lp(
        &mut canonical,
        "cache_volume",
        req.cache_volume.as_deref().unwrap_or(""),
    );
    if req.cleanup_image {
        push_binding_lp(&mut canonical, "cleanup_image", "true");
    }
    let digest = ring::digest::digest(&ring::digest::SHA256, canonical.as_bytes());
    hex_encode_lower(digest.as_ref())
}

/// Compute a canonical SHA-256 request binding hash for a dispatched `ContainerEngineRequest`.
/// Binds `action`, normalized `profile`, `cpus`, `memory_gb`, `disk_gb`, and (when present)
/// `image` so a captured grant for `start`/`setup`/`remove_image` can never be mutated into
/// `teardown` or a different image/profile/sizing.
pub fn compute_container_engine_binding_sha256(req: &ContainerEngineRequest) -> String {
    let mut canonical = String::from("bind-v1;kind=container_engine;");
    push_binding_lp(&mut canonical, "action", req.action.as_str());
    let profile_norm = req
        .profile
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("metrodeck")
        .to_ascii_lowercase();
    push_binding_lp(&mut canonical, "profile", &profile_norm);
    let cpus_s = req.cpus.map(|v| v.to_string()).unwrap_or_default();
    push_binding_lp(&mut canonical, "cpus", &cpus_s);
    let mem_s = req.memory_gb.map(|v| v.to_string()).unwrap_or_default();
    push_binding_lp(&mut canonical, "memory_gb", &mem_s);
    let disk_s = req.disk_gb.map(|v| v.to_string()).unwrap_or_default();
    push_binding_lp(&mut canonical, "disk_gb", &disk_s);
    if req.action == ContainerEngineAction::RemoveImage || req.image.is_some() {
        let image_norm = req.image.as_deref().map(str::trim).unwrap_or("");
        push_binding_lp(&mut canonical, "image", image_norm);
    }
    let digest = ring::digest::digest(&ring::digest::SHA256, canonical.as_bytes());
    hex_encode_lower(digest.as_ref())
}

fn delegated_grant_signing_key(auth_token: Option<&str>) -> Result<ring::hmac::Key, String> {
    let token = auth_token
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            "delegated compute grant signing/verification requires an authenticated peer bearer token (auth_mode=disabled is not permitted)".to_string()
        })?;
    let mut secret = Vec::with_capacity(DELEGATED_GRANT_HMAC_DOMAIN.len() + token.len());
    secret.extend_from_slice(DELEGATED_GRANT_HMAC_DOMAIN.as_bytes());
    secret.extend_from_slice(token.as_bytes());
    Ok(ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &secret))
}

fn validate_delegated_grant_str_field(name: &str, val: &str) -> Result<(), String> {
    if val != val.trim() {
        return Err(format!(
            "delegated grant field '{name}' contains disallowed leading or trailing whitespace"
        ));
    }
    if val
        .chars()
        .any(|c| matches!(c, '\r' | '\n' | '\0') || c.is_control())
    {
        return Err(format!(
            "delegated grant field '{name}' contains disallowed control/newline characters"
        ));
    }
    Ok(())
}

fn push_grant_lp_field(out: &mut String, name: &str, val: &str) -> Result<(), String> {
    validate_delegated_grant_str_field(name, val)?;
    use std::fmt::Write;
    let _ = write!(out, "{name}={}:{val};", val.len());
    Ok(())
}

fn delegated_grant_canonical_payload(grant: &ComputeDelegatedGrant) -> Result<String, String> {
    let mut out = String::from("v=2;");
    push_grant_lp_field(&mut out, "rule_id", &grant.rule_id)?;
    push_grant_lp_field(
        &mut out,
        "approval_id",
        grant.approval_id.as_deref().unwrap_or(""),
    )?;
    push_grant_lp_field(&mut out, "requester_entity_id", &grant.requester_entity_id)?;
    push_grant_lp_field(
        &mut out,
        "project_id",
        grant.project_id.as_deref().unwrap_or(""),
    )?;
    push_grant_lp_field(&mut out, "target_infra_id", &grant.target_infra_id)?;
    push_grant_lp_field(&mut out, "target_host", &grant.target_host)?;
    push_grant_lp_field(&mut out, "access_tier", grant.access_tier.as_str())?;
    push_grant_lp_field(&mut out, "capability", &grant.capability)?;
    push_grant_lp_field(
        &mut out,
        "approved_isolation",
        grant
            .approved_isolation
            .map(isolation_mode_wire_str)
            .unwrap_or(""),
    )?;
    push_grant_lp_field(&mut out, "issued_at", &grant.issued_at.to_rfc3339())?;
    push_grant_lp_field(&mut out, "expires_at", &grant.expires_at.to_rfc3339())?;
    let jti = grant.jti.as_deref().unwrap_or("");
    push_grant_lp_field(&mut out, "jti", jti)?;
    let proof_exp_s = grant
        .proof_expires_at
        .map(|t| t.to_rfc3339())
        .unwrap_or_default();
    push_grant_lp_field(&mut out, "proof_expires_at", &proof_exp_s)?;
    let binding = grant.request_binding_sha256.as_deref().unwrap_or("");
    push_grant_lp_field(&mut out, "request_binding_sha256", binding)?;
    Ok(out)
}

/// Sign a `ComputeDelegatedGrant` in-place using the authenticated peer bearer token shared with
/// the target host. Fails closed if `auth_token` is absent/empty or any field contains control
/// characters or leading/trailing whitespace. Auto-populates `jti` and short-lived `proof_expires_at`
/// if not already set.
pub fn sign_delegated_compute_grant(
    grant: &mut ComputeDelegatedGrant,
    auth_token: Option<&str>,
) -> Result<(), String> {
    if grant
        .jti
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none()
    {
        grant.jti = Some(generate_delegated_grant_jti());
    }
    if grant.proof_expires_at.is_none() {
        let short_exp = grant.issued_at + chrono::Duration::seconds(MAX_DELEGATED_PROOF_WINDOW_SECS);
        grant.proof_expires_at = Some(short_exp.min(grant.expires_at));
    }
    let key = delegated_grant_signing_key(auth_token)?;
    let payload = delegated_grant_canonical_payload(grant)?;
    let sig = ring::hmac::sign(&key, payload.as_bytes());
    grant.signature = URL_SAFE_NO_PAD.encode(sig.as_ref());
    Ok(())
}

fn extract_verified_jwt_email(token: &str) -> Option<String> {
    let mut parts = token.split('.');
    let _hdr = parts.next()?;
    let payload_b64 = parts.next()?;
    let _sig = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let decoded = URL_SAFE_NO_PAD.decode(payload_b64).ok()?;
    let claims: Value = serde_json::from_slice(&decoded).ok()?;
    if claims.get("email_verified").and_then(|v| v.as_bool()) != Some(true) {
        return None;
    }
    claims
        .get("email")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

fn verify_delegated_grant_caller_trust(
    state: &AppState,
    effective_auth_mode: InfraAuthMode,
    authenticated_tenant: Option<&str>,
    provided_bearer_token: &str,
) -> Result<(), String> {
    let tenant = authenticated_tenant
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "delegated compute grant requires a verified peer identity".to_string())?;
    if tenant.eq_ignore_ascii_case("shared") {
        return Err(
            "delegated compute grant cannot be accepted for an unauthenticated/shared peer"
                .to_string(),
        );
    }

    match effective_auth_mode {
        InfraAuthMode::Disabled => Err(
            "delegated compute grants are forbidden when auth_mode=disabled".to_string(),
        ),
        InfraAuthMode::PairingToken => {
            if tenant != "owner" {
                return Err(format!(
                    "delegated compute grant in pairing_token mode requires owner identity, got '{tenant}'"
                ));
            }
            if !state.config.headless {
                let Some(expected) = crate::infra_registry::load_local_infra_pairing_token(state)
                else {
                    return Err(
                        "delegated compute grant refused: local pairing token is not configured"
                            .to_string(),
                    );
                };
                if !crate::auth::constant_time_eq(
                    provided_bearer_token.as_bytes(),
                    expected.as_bytes(),
                ) {
                    return Err(
                        "delegated compute grant bearer token does not match local pairing token"
                            .to_string(),
                    );
                }
            }
            Ok(())
        }
        InfraAuthMode::Oidc => {
            if state.config.headless && tenant == "owner" {
                return Ok(());
            }
            let cfg = get_local_infra_config(state);
            let verified_email = extract_verified_jwt_email(provided_bearer_token);
            let mut owner_subs: Vec<String> = Vec::new();
            let mut owner_emails: Vec<String> = Vec::new();
            if let Some(ref oidc) = cfg.oidc {
                if !oidc.admin_subjects.is_empty() || !oidc.admin_emails.is_empty() {
                    owner_subs.extend(
                        oidc.admin_subjects
                            .iter()
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty()),
                    );
                    owner_emails.extend(
                        oidc.admin_emails
                            .iter()
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty()),
                    );
                } else {
                    owner_subs.extend(
                        state
                            .config
                            .oidc_allowed_subs
                            .iter()
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty()),
                    );
                    owner_emails.extend(
                        state
                            .config
                            .oidc_allowed_emails
                            .iter()
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty()),
                    );
                    let prof = crate::account_sync::get_or_init_profile(state);
                    for acct in prof.linked_accounts {
                        if !acct.subject.trim().is_empty() {
                            owner_subs.push(acct.subject);
                        }
                        if let Some(em) = acct.email.filter(|s| !s.trim().is_empty()) {
                            owner_emails.push(em);
                        }
                    }
                    if let Some(em) = prof.primary_email.filter(|s| !s.trim().is_empty()) {
                        owner_emails.push(em);
                    }
                    if owner_subs.is_empty() && owner_emails.is_empty() {
                        owner_subs.extend(
                            oidc.allowed_subjects
                                .iter()
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty()),
                        );
                        owner_emails.extend(
                            oidc.allowed_emails
                                .iter()
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty()),
                        );
                    }
                }
            } else {
                owner_subs.extend(
                    state
                        .config
                        .oidc_allowed_subs
                        .iter()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty()),
                );
                owner_emails.extend(
                    state
                        .config
                        .oidc_allowed_emails
                        .iter()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty()),
                );
            }
            if owner_subs.is_empty() && owner_emails.is_empty() {
                return Err(
                    "delegated compute grant refused: no OIDC owner/operator identity is configured on this host"
                        .to_string(),
                );
            }
            let sub_is_owner = owner_subs.iter().any(|s| s == tenant);
            let email_is_owner = verified_email
                .as_deref()
                .is_some_and(|em| owner_emails.iter().any(|a| a.eq_ignore_ascii_case(em)));
            if !sub_is_owner && !email_is_owner {
                return Err(format!(
                    "delegated compute grant refused: OIDC peer '{tenant}' is not an authorized owner/operator"
                ));
            }
            Ok(())
        }
    }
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

    let expected_cap_target = grant
        .access_tier
        .capability_for(Some(target_id))
        .to_ascii_lowercase();
    let expected_cap_local = grant
        .access_tier
        .capability_for(Some("local-pc"))
        .to_ascii_lowercase();
    if cap_lower != expected_cap_target && cap_lower != expected_cap_local {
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
    let env_computername_matches = std::env::var("COMPUTERNAME")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .is_some_and(|cn| {
            !target_host.is_empty()
                && (target_host.eq_ignore_ascii_case(&cn)
                    || (!target_short.is_empty() && target_short.eq_ignore_ascii_case(&cn)))
        });

    if id_matches || host_matches || env_computername_matches {
        Ok(())
    } else {
        Err(format!(
            "delegated grant targets host '{}' ({}), not this host '{}' ({})",
            target_host, target_id, local_hostname, local_machine_id
        ))
    }
}

/// Strictly verify a signed `ComputeDelegatedGrant` arriving on `/infra/v1/compute/exec`
/// or `/infra/v1/compute/container-engine`.
pub fn verify_delegated_compute_grant(
    state: &AppState,
    grant: &ComputeDelegatedGrant,
    requested_tier: ComputeAccessTier,
    incoming_requester: Option<&str>,
    provided_bearer_token: Option<&str>,
    expected_request_binding: Option<&str>,
    authenticated_tenant: Option<&str>,
) -> Result<(), (StatusCode, String)> {
    let host_label = local_host_display_name(state);

    // 1. Fail closed whenever local peer authentication is Disabled or bearer token is absent.
    let cfg = get_local_infra_config(state);
    let effective_auth_mode = if state.config.headless {
        state.config.auth_mode
    } else {
        cfg.auth_mode
    };
    if effective_auth_mode == InfraAuthMode::Disabled {
        return Err((
            StatusCode::FORBIDDEN,
            format!(
                "permission_required on host '{host_label}': delegated compute grants require authenticated peer transport (PairingToken or OIDC); auth_mode=disabled is not permitted"
            ),
        ));
    }
    let clean_tok = provided_bearer_token
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            (
                StatusCode::FORBIDDEN,
                format!(
                    "permission_required on host '{host_label}': authenticated peer bearer token required to verify delegated compute grant"
                ),
            )
        })?;
    verify_delegated_grant_caller_trust(
        state,
        effective_auth_mode,
        authenticated_tenant,
        clean_tok,
    )
    .map_err(|msg| {
        (
            StatusCode::FORBIDDEN,
            format!("permission_required on host '{host_label}': {msg}"),
        )
    })?;

    // 2. Reject any leading/trailing whitespace or control/newline characters in ALL grant fields
    //    (prevents revocation bypasses like `" rule_id "` and delimiter injection).
    validate_delegated_grant_str_field("signature", &grant.signature).map_err(|msg| {
        (
            StatusCode::FORBIDDEN,
            format!("permission_required on host '{host_label}': {msg}"),
        )
    })?;
    let payload = delegated_grant_canonical_payload(grant).map_err(|msg| {
        (
            StatusCode::FORBIDDEN,
            format!("permission_required on host '{host_label}': {msg}"),
        )
    })?;

    let allowed_delegated_tier = matches!(
        requested_tier,
        ComputeAccessTier::IsolatedBuild | ComputeAccessTier::ContainerEngineSetup
    );
    if !allowed_delegated_tier || grant.access_tier != requested_tier {
        return Err((
            StatusCode::FORBIDDEN,
            format!(
                "permission_required on host '{host_label}': delegated grant authorizes '{}', not '{}'",
                grant.access_tier.as_str(),
                requested_tier.as_str()
            ),
        ));
    }

    if grant.rule_id.is_empty() {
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
    if req_entity != grant.requester_entity_id {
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

    // 3. Enforce short-lived proof window (<= 300s from issued_at) and non-empty CSPRNG jti.
    let jti = grant
        .jti
        .as_deref()
        .filter(|s| {
            (16..=128).contains(&s.len())
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        })
        .ok_or_else(|| {
            (
                StatusCode::FORBIDDEN,
                format!(
                    "permission_required on host '{host_label}': delegated compute grant missing valid anti-replay jti"
                ),
            )
        })?;
    let proof_exp = grant.proof_expires_at.ok_or_else(|| {
        (
            StatusCode::FORBIDDEN,
            format!(
                "permission_required on host '{host_label}': delegated compute grant missing proof_expires_at"
            ),
        )
    })?;
    if proof_exp <= now {
        return Err((
            StatusCode::FORBIDDEN,
            format!(
                "permission_required on host '{host_label}': delegated compute grant proof window has expired"
            ),
        ));
    }
    let proof_window = proof_exp.signed_duration_since(grant.issued_at).num_seconds();
    if proof_window <= 0
        || proof_window > MAX_DELEGATED_PROOF_WINDOW_SECS
        || proof_exp > grant.expires_at
    {
        return Err((
            StatusCode::FORBIDDEN,
            format!(
                "permission_required on host '{host_label}': delegated compute grant proof_expires_at exceeds maximum 300s proof window"
            ),
        ));
    }

    // 4. Verify cryptographic request binding against exact dispatched parameters.
    let bound_hash = grant
        .request_binding_sha256
        .as_deref()
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| {
            (
                StatusCode::FORBIDDEN,
                format!(
                    "permission_required on host '{host_label}': delegated compute grant missing valid request_binding_sha256"
                ),
            )
        })?;
    if let Some(expected) = expected_request_binding {
        if !crate::auth::constant_time_eq(bound_hash.as_bytes(), expected.as_bytes()) {
            return Err((
                StatusCode::FORBIDDEN,
                format!(
                    "permission_required on host '{host_label}': delegated compute grant request binding mismatch (dispatched request parameters were altered)"
                ),
            ));
        }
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

    let sig_bytes = URL_SAFE_NO_PAD
        .decode(&grant.signature)
        .map_err(|_| {
            (
                StatusCode::FORBIDDEN,
                format!(
                    "permission_required on host '{host_label}': invalid delegated compute grant signature encoding"
                ),
            )
        })?;
    let key = delegated_grant_signing_key(Some(clean_tok)).map_err(|msg| {
        (
            StatusCode::FORBIDDEN,
            format!("permission_required on host '{host_label}': {msg}"),
        )
    })?;
    ring::hmac::verify(&key, payload.as_bytes(), &sig_bytes).map_err(|_| {
        (
            StatusCode::FORBIDDEN,
            format!(
                "permission_required on host '{host_label}': invalid or tampered delegated compute grant signature"
            ),
        )
    })?;

    // 5. Only record the single-use `jti` AFTER full cryptographic & scope verification succeeds.
    if !state
        .compute
        .check_and_record_delegated_jti(jti, proof_exp)
    {
        return Err((
            StatusCode::FORBIDDEN,
            format!(
                "permission_required on host '{host_label}': delegated compute grant replay detected (jti already consumed)"
            ),
        ));
    }

    Ok(())
}

/// Best-effort remote notification when a `compute.exec.isolated.<infra_id>` rule is revoked or
/// deleted on the coordinating daemon so target hosts immediately reject any replayed proof.
pub async fn notify_remote_delegated_grant_revoked(state: &AppState, rule: &PermissionRule) {
    let cap_lower = rule.capability.trim().to_ascii_lowercase();
    let Some(target_infra_id) = cap_lower
        .strip_prefix("compute.exec.isolated.")
        .or_else(|| cap_lower.strip_prefix("compute.container_engine.manage."))
    else {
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
    if base.is_empty() {
        return;
    }
    let Ok(http) = build_verified_compute_http_client(&spec, base, Duration::from_secs(3)).await
    else {
        return;
    };
    let body = json!({
        "rule_id": rule.id,
        "expires_at": rule.expires_at,
    });
    let mut r = http
        .post(format!("{base}/infra/v1/compute/grants/revoke"))
        .json(&body);
    if let Some(tok) =
        resolve_infra_auth_token_fresh_for_endpoint(state, &spec, base, false).await
    {
        r = r.bearer_auth(tok);
    }
    let _ = r.send().await;
}

/// Evaluate least-privilege compute authorization via `PolicyProver`.
///
/// Extra hardening for `ComputeAccessTier::DirectSsh` and `ComputeAccessTier::ContainerEngineSetup`:
/// - Generic `"*"` capability wildcard rules are stripped before evaluation so a broad
///   tool allow rule can NEVER accidentally grant direct SSH or container engine host lifecycle
///   control on a machine.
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
    } else if tier == ComputeAccessTier::ContainerEngineSetup {
        // Container engine lifecycle management MUST have an explicit
        // compute.container_engine.manage.* allow rule — never generic wildcard "*".
        rules.retain(|r| {
            r.effect == PolicyEffect::Deny
                || r.capability
                    .trim()
                    .to_ascii_lowercase()
                    .starts_with("compute.container_engine.manage.")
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

    /// Returns true when the requester is an agent session running in Spicy (YOLO /
    /// bypassPermissions) security profile.
    pub fn is_spicy_requester(state: &AppState, requester_entity_id: Option<&str>) -> bool {
        let Some(entity_id) = requester_entity_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return false;
        };
        let Ok(spec) = state.store.get_agent_session(entity_id) else {
            return false;
        };
        metrodeck_protocol::AgentSecurityProfile::from_agent_flags(
            spec.yolo,
            spec.permission_mode.as_deref(),
        ) == metrodeck_protocol::AgentSecurityProfile::Spicy
    }

    /// Returns true when a Spicy (YOLO) session is automatically permitted to view a host in the
    /// compute catalog (plus read-only container engine status/images and stack topology) without
    /// needing a separate `compute.catalog` approval.
    ///
    /// Preserves all safety boundaries:
    /// - Hidden hosts (`catalog_visible == false`) remain hidden.
    /// - `strict_mode` hosts still require explicit catalog approval.
    /// - Any explicit `Deny` rule on `compute.catalog` or `compute.catalog.<infra_id>` still wins.
    /// - Only grants read-only catalog visibility — never execution or container-engine mutations.
    pub fn spicy_auto_allows_catalog(
        state: &AppState,
        policy: &ComputeHostPolicy,
        strict_mode: bool,
        requester_entity_id: Option<&str>,
        project_id: Option<&str>,
        infra_id: &str,
    ) -> bool {
        if !policy.catalog_visible || strict_mode || !is_spicy_requester(state, requester_entity_id)
        {
            return false;
        }
        let host_dec = check_compute_authorization(
            state,
            requester_entity_id,
            project_id,
            ComputeAccessTier::Catalog,
            Some(infra_id),
        );
        if host_dec.effect == PolicyEffect::Deny && host_dec.matched_rule_id.is_some() {
            return false;
        }
        let global_dec = check_compute_authorization(
            state,
            requester_entity_id,
            project_id,
            ComputeAccessTier::Catalog,
            None,
        );
        !(global_dec.effect == PolicyEffect::Deny && global_dec.matched_rule_id.is_some())
    }

    /// Convenience lookup wrapper around `spicy_auto_allows_catalog` for `operator_fleet_request_access`.
    /// When `infra_id` is `None`, returns true iff the requester is Spicy, has no explicit global
    /// `compute.catalog` Deny rule, and every `catalog_visible` host is already accessible without
    /// requiring a separate approval (i.e. no `strict_mode` host still needs catalog approval).
    pub fn infra_spicy_auto_allows_catalog(
        state: &AppState,
        requester_entity_id: Option<&str>,
        project_id: Option<&str>,
        infra_id: Option<&str>,
    ) -> bool {
        if !is_spicy_requester(state, requester_entity_id) {
            return false;
        }
        if let Some(iid) = infra_id {
            if iid == "local-pc" {
                let cfg = get_local_infra_config(state);
                return spicy_auto_allows_catalog(
                    state,
                    &cfg.compute_policy,
                    false,
                    requester_entity_id,
                    project_id,
                    "local-pc",
                );
            }
            let Ok(spec) = state.store.get_managed_infra(iid) else {
                return false;
            };
            return spicy_auto_allows_catalog(
                state,
                &spec.compute_policy,
                spec.strict_mode,
                requester_entity_id,
                project_id,
                &spec.id,
            );
        }
        let global_dec = check_compute_authorization(
            state,
            requester_entity_id,
            project_id,
            ComputeAccessTier::Catalog,
            None,
        );
        if global_dec.effect == PolicyEffect::Deny && global_dec.matched_rule_id.is_some() {
            return false;
        }
        let local_cfg = get_local_infra_config(state);
        if local_cfg.compute_policy.catalog_visible
            && !spicy_auto_allows_catalog(
                state,
                &local_cfg.compute_policy,
                false,
                requester_entity_id,
                project_id,
                "local-pc",
            )
        {
            return false;
        }
        let managed = state.store.list_managed_infras().unwrap_or_default();
        for spec in managed {
            if crate::infra_registry::is_self_machine_infra(state, &spec) {
                continue;
            }
            if !spec.compute_policy.catalog_visible {
                continue;
            }
            if spec.strict_mode {
                let dec = check_compute_authorization(
                    state,
                    requester_entity_id,
                    project_id,
                    ComputeAccessTier::Catalog,
                    Some(&spec.id),
                );
                if dec.effect != PolicyEffect::Allow {
                    return false;
                }
            } else if !spicy_auto_allows_catalog(
                state,
                &spec.compute_policy,
                false,
                requester_entity_id,
                project_id,
                &spec.id,
            ) {
                return false;
            }
        }
        true
    }

    /// Returns true when the host owner explicitly turned OFF `isolated_builds_require_approval`
    /// on a host that allows isolated builds, is NOT in Strict Mode, and has no explicit Deny
    /// rule matching the caller. Direct SSH, Container Engine setup, explicit `sandbox_dir`
    /// downgrade, Kill Switch, Pause/Away mode, and resource caps remain strictly enforced.
    pub fn host_auto_allows_isolated_build(
        state: &AppState,
        policy: &ComputeHostPolicy,
        strict_mode: bool,
        requester_entity_id: Option<&str>,
        project_id: Option<&str>,
        infra_id: &str,
    ) -> bool {
        if !policy.allow_isolated_builds || policy.isolated_builds_require_approval || strict_mode {
            return false;
        }
        let dec = check_compute_authorization(
            state,
            requester_entity_id,
            project_id,
            ComputeAccessTier::IsolatedBuild,
            Some(infra_id),
        );
        !(dec.effect == PolicyEffect::Deny && dec.matched_rule_id.is_some())
    }

    /// Convenience lookup wrapper around `host_auto_allows_isolated_build` for `infra_id`.
    pub fn infra_auto_allows_isolated_build(
        state: &AppState,
        requester_entity_id: Option<&str>,
        project_id: Option<&str>,
        infra_id: &str,
    ) -> bool {
        if infra_id == "local-pc" {
            let cfg = get_local_infra_config(state);
            return host_auto_allows_isolated_build(
                state,
                &cfg.compute_policy,
                false,
                requester_entity_id,
                project_id,
                "local-pc",
            );
        }
        let Ok(spec) = state.store.get_managed_infra(infra_id) else {
            return false;
        };
        host_auto_allows_isolated_build(
            state,
            &spec.compute_policy,
            spec.strict_mode,
            requester_entity_id,
            project_id,
            &spec.id,
        )
    }

/// Check whether the caller has an explicit operator-approved `sandbox_dir` grant
/// (`compute.exec.sandbox_dir.<infra_id>`) — wildcard `"*"` rules are NEVER accepted here.
pub fn has_explicit_sandbox_dir_approval(
    state: &AppState,
    requester_entity_id: Option<&str>,
    project_id: Option<&str>,
    infra_id: &str,
) -> bool {
    let mut rules = state.store.list_permission_rules().unwrap_or_default();
    rules.retain(|r| {
        r.effect == PolicyEffect::Deny
            || r.capability
                .trim()
                .to_ascii_lowercase()
                .starts_with("compute.exec.sandbox_dir.")
    });
    let cap = format!("compute.exec.sandbox_dir.{infra_id}");
    let ctx = EvalContext {
        entity_id: requester_entity_id,
        entity_kind: Some("agent"),
        role: None,
        project_id,
        capability: &cap,
    };
    PolicyProver::evaluate(&ctx, &rules, None, Utc::now()).effect == PolicyEffect::Allow
}

/// Returns true ONLY when the target host has an actively running container engine
/// (`docker` / `podman` daemon answering `info`), NOT merely because the CLI binary is on PATH.
/// For unprobed remote hosts without cached capabilities, falls back to `spec.drivers`.
pub fn host_has_running_container_engine(state: &AppState, infra_id: &str) -> bool {
    if infra_id == "local-pc" {
        return state.compute.probe_local_capabilities().docker_available;
    }
    if let Some(caps) = state.compute.cached_remote_capabilities(infra_id) {
        return caps.docker_available;
    }
    state
        .store
        .get_managed_infra(infra_id)
        .ok()
        .is_some_and(|s| {
            s.drivers.iter().any(|d| {
                d.eq_ignore_ascii_case("docker") || d.eq_ignore_ascii_case("podman")
            })
        })
}

/// Revoke all persisted compute `PermissionRule`s targeting `infra_id` (used when engaging Kill Switch).
pub fn revoke_compute_grants_for_infra(state: &AppState, infra_id: &str) -> usize {
    let Ok(rules) = state.store.list_permission_rules() else {
        return 0;
    };
    let isolated_cap = ComputeAccessTier::IsolatedBuild.capability_for(Some(infra_id));
    let sandbox_dir_cap = format!("compute.exec.sandbox_dir.{infra_id}");
    let container_mgr_cap = ComputeAccessTier::ContainerEngineSetup.capability_for(Some(infra_id));
    let ssh_cap = ComputeAccessTier::DirectSsh.capability_for(Some(infra_id));
    let catalog_cap = ComputeAccessTier::Catalog.capability_for(Some(infra_id));
    let mut revoked = 0;
    for rule in rules {
        if rule.effect == PolicyEffect::Deny {
            continue;
        }
        let cap = rule.capability.trim().to_ascii_lowercase();
        if cap == isolated_cap.to_ascii_lowercase()
            || cap == sandbox_dir_cap.to_ascii_lowercase()
            || cap == container_mgr_cap.to_ascii_lowercase()
            || cap == ssh_cap.to_ascii_lowercase()
            || cap == catalog_cap.to_ascii_lowercase()
            || cap == "compute.exec.isolated.*"
            || cap == "compute.container_engine.manage.*"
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

/// Resolve a host binary from `PATH` plus standard macOS/Linux user-toolchain locations
/// (`/opt/homebrew/bin`, `/usr/local/bin`, `~/.docker/bin`, `~/.rd/bin`, `~/.orbstack/bin`,
/// `~/.local/bin`) so LaunchAgent/systemd daemons with minimal `PATH` still find `brew`,
/// `colima`, `docker`, and `podman`.
pub(crate) fn resolve_host_binary(bin: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(path_var) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path_var));
    }
    #[cfg(unix)]
    {
        for extra in ["/opt/homebrew/bin", "/usr/local/bin"] {
            let p = PathBuf::from(extra);
            if !dirs.contains(&p) {
                dirs.push(p);
            }
        }
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            for rel in [".docker/bin", ".rd/bin", ".orbstack/bin", ".local/bin"] {
                let p = home.join(rel);
                if !dirs.contains(&p) {
                    dirs.push(p);
                }
            }
        }
    }
    for dir in dirs {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            for ext in [".exe", ".cmd", ".bat"] {
                let candidate_win = dir.join(format!("{bin}{ext}"));
                if candidate_win.is_file() {
                    return Some(candidate_win);
                }
            }
        }
    }
    None
}

fn which_exists(bin: &str) -> bool {
    resolve_host_binary(bin).is_some()
}

/// Run a short probe command with a strict wall-clock timeout and optional extra env vars so
/// wedged sockets or hung container daemons never stall capability detection or job dispatch.
fn run_short_probe_command_env(
    program: &Path,
    args: &[&str],
    extra_env: &[(&str, &str)],
    timeout: Duration,
) -> bool {
    let mut cmd = std::process::Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let Ok(mut child) = cmd.spawn() else {
        return false;
    };
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// Same bounded probe as [`run_short_probe_command_env`], returning `(ok, stdout_trimmed, stderr_trimmed)`
/// so capability detection can surface actionable diagnostics when a container probe fails.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn run_short_probe_command_capture(
    program: &Path,
    args: &[&str],
    extra_env: &[(&str, &str)],
    timeout: Duration,
) -> (bool, String, String) {
    let mut cmd = std::process::Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let Ok(mut child) = cmd.spawn() else {
        return (false, String::new(), format!("failed to spawn {}", program.display()));
    };
    let stdout_reader = child.stdout.take().map(|mut s| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = std::io::Read::read_to_end(&mut std::io::Read::take(&mut s, 8192), &mut buf);
            String::from_utf8_lossy(&buf).trim().to_string()
        })
    });
    let stderr_reader = child.stderr.take().map(|mut s| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = std::io::Read::read_to_end(&mut std::io::Read::take(&mut s, 8192), &mut buf);
            String::from_utf8_lossy(&buf).trim().to_string()
        })
    });
    let deadline = std::time::Instant::now() + timeout;
    let ok = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return (
                        false,
                        String::new(),
                        format!("timed out after {}ms", timeout.as_millis()),
                    );
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return (false, String::new(), format!("wait error: {e}"));
            }
        }
    };
    let out = stdout_reader
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let err = stderr_reader
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    (ok, out, err)
}

fn run_short_probe_command(program: &str, args: &[&str], timeout: Duration) -> bool {
    let Some(bin) = resolve_host_binary(program) else {
        return false;
    };
    run_short_probe_command_env(&bin, args, &[], timeout)
}

/// Candidate Unix socket URIs for MetroDeck-managed Colima or macOS Docker runtimes when the
/// user's default `DOCKER_HOST` is unset or inactive.
fn candidate_managed_docker_sockets() -> Vec<String> {
    #[cfg(unix)]
    {
        let mut out = Vec::new();
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            for rel in [
                ".colima/metrodeck/docker.sock",
                ".colima/default/docker.sock",
                ".orbstack/run/docker.sock",
                ".rd/docker.sock",
            ] {
                let p = home.join(rel);
                if p.exists() {
                    out.push(format!("unix://{}", p.to_string_lossy()));
                }
            }
        }
        out
    }
    #[cfg(not(unix))]
    {
        Vec::new()
    }
}

/// Parse a WSL-bridged container runtime descriptor (`"wsl-docker:<distro>"`,
/// `"wsl-docker-root:<distro>"`, or `"wsl-podman:<distro>"`) into `(distro_name, engine_bin, as_root)`.
pub(crate) fn parse_wsl_container_runtime(runtime: &str) -> Option<(&str, &str, bool)> {
    let (engine, as_root, distro) = if let Some(d) = runtime.strip_prefix("wsl-docker-root:") {
        ("docker", true, d)
    } else if let Some(d) = runtime.strip_prefix("wsl-docker:") {
        ("docker", false, d)
    } else if let Some(d) = runtime.strip_prefix("wsl-podman:") {
        ("podman", false, d)
    } else {
        return None;
    };
    let trimmed = distro.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return None;
    }
    Some((trimmed, engine, as_root))
}

/// Order candidate WSL distros for Windows container probing: running distros first (avoids
/// cold-booting stopped VMs when one is already live), excluding Docker Desktop's internal
/// helper distros (`docker-desktop`, `docker-desktop-data`).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn select_windows_wsl_distro_candidates(
    running: &[String],
    all: &[String],
) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for name in running.iter().chain(all.iter()) {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower == "docker-desktop" || lower == "docker-desktop-data" {
            continue;
        }
        if seen.insert(lower) {
            out.push(trimmed.to_string());
        }
    }
    out
}

/// Format a host filesystem path for container bind mounts / `--env-file`, translating Windows
/// paths into WSL POSIX paths (`/mnt/<drive>/...`) when using a WSL-hosted container engine.
pub(crate) fn format_container_host_path_for_runtime(path: &Path, runtime: &str) -> String {
    let stripped = strip_windows_verbatim_prefix(path);
    if parse_wsl_container_runtime(runtime).is_some() {
        crate::interop::windows_to_wsl_path(&stripped)
    } else {
        stripped
    }
}

#[cfg(target_os = "windows")]
fn find_windows_docker_desktop_exe() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(pf) = std::env::var_os("ProgramFiles") {
        candidates.push(PathBuf::from(pf).join("Docker").join("Docker").join("Docker Desktop.exe"));
    }
    candidates.push(PathBuf::from(r"C:\Program Files\Docker\Docker\Docker Desktop.exe"));
    candidates.into_iter().find(|p| p.is_file())
}

#[cfg(target_os = "windows")]
fn probe_wsl_container_engine() -> (bool, Option<String>, Option<String>, Option<String>) {
    let Some(wsl_bin) = crate::interop::resolve_wsl_exe() else {
        return (false, None, None, None);
    };
    let running = crate::interop::discover_running_wsl_distros();
    let all = crate::interop::discover_wsl_distros();
    let candidates = select_windows_wsl_distro_candidates(&running, &all);
    if candidates.is_empty() {
        return (false, None, None, None);
    }
    // Use Linux-only PATH inside WSL and explicitly clear DOCKER_CONTEXT so Windows Docker
    // Desktop shims (`/mnt/c/Program Files/Docker/...`) or a stale `desktop-linux` context in
    // `~/.docker/config.json` NEVER shadow or hijack native WSL 2 Docker Engine.
    const LINUX_PATH_PREFIX: &str = "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
    let probe_timeout = Duration::from_millis(6000);
    let mut installed_stopped: Option<(String, &'static str, String)> = None;
    for distro in candidates.iter().take(4) {
        // 1. Standard WSL 2 Docker Engine on `/var/run/docker.sock` as default WSL user.
        let (ok_sock, _, err_sock) = run_short_probe_command_capture(
            &wsl_bin,
            &[
                "-d",
                distro,
                "--",
                "sh",
                "-c",
                &format!(
                    "{LINUX_PATH_PREFIX}; unset DOCKER_CONTEXT DOCKER_HOST; DOCKER_HOST=unix:///var/run/docker.sock docker info --format '{{{{.ServerVersion}}}}'"
                ),
            ],
            &[],
            probe_timeout,
        );
        if ok_sock {
            return (
                true,
                Some(format!("wsl-docker:{distro}")),
                Some("unix:///var/run/docker.sock".into()),
                None,
            );
        }

        // 2. Rootless / custom-socket Docker inside WSL (without forcing `/var/run/docker.sock`).
        let (ok_def, _, _) = run_short_probe_command_capture(
            &wsl_bin,
            &[
                "-d",
                distro,
                "--",
                "sh",
                "-c",
                &format!(
                    "{LINUX_PATH_PREFIX}; unset DOCKER_CONTEXT; docker info --format '{{{{.ServerVersion}}}}'"
                ),
            ],
            &[],
            probe_timeout,
        );
        if ok_def {
            return (true, Some(format!("wsl-docker:{distro}")), None, None);
        }

        // 3. Fallback when `/var/run/docker.sock` is live but default WSL user isn't in `docker` group.
        let (ok_root, _, err_root) = run_short_probe_command_capture(
            &wsl_bin,
            &[
                "-d",
                distro,
                "-u",
                "root",
                "--",
                "sh",
                "-c",
                &format!(
                    "{LINUX_PATH_PREFIX}; unset DOCKER_CONTEXT DOCKER_HOST; DOCKER_HOST=unix:///var/run/docker.sock docker info --format '{{{{.ServerVersion}}}}'"
                ),
            ],
            &[],
            probe_timeout,
        );
        if ok_root {
            return (
                true,
                Some(format!("wsl-docker-root:{distro}")),
                Some("unix:///var/run/docker.sock".into()),
                None,
            );
        }

        // 4. Native Podman inside WSL.
        let (ok_podman, _, _) = run_short_probe_command_capture(
            &wsl_bin,
            &[
                "-d",
                distro,
                "--",
                "sh",
                "-c",
                &format!("{LINUX_PATH_PREFIX}; podman info --format '{{{{.Version.Version}}}}'"),
            ],
            &[],
            probe_timeout,
        );
        if ok_podman {
            return (true, Some(format!("wsl-podman:{distro}")), None, None);
        }

        if installed_stopped.is_none() {
            if run_short_probe_command_env(
                &wsl_bin,
                &[
                    "-d",
                    distro,
                    "--",
                    "sh",
                    "-c",
                    &format!("{LINUX_PATH_PREFIX}; command -v docker >/dev/null 2>&1"),
                ],
                &[],
                probe_timeout,
            ) {
                let diag = if !err_sock.is_empty() {
                    err_sock
                } else {
                    err_root
                };
                installed_stopped = Some((distro.clone(), "docker", diag));
            } else if run_short_probe_command_env(
                &wsl_bin,
                &[
                    "-d",
                    distro,
                    "--",
                    "sh",
                    "-c",
                    &format!("{LINUX_PATH_PREFIX}; command -v podman >/dev/null 2>&1"),
                ],
                &[],
                probe_timeout,
            ) {
                installed_stopped = Some((distro.clone(), "podman", String::new()));
            }
        }
    }
    if let Some((distro, engine, diag)) = installed_stopped {
        let detail = if diag.is_empty() {
            String::new()
        } else {
            format!(" ({diag})")
        };
        let note = format!(
            "{engine} CLI is installed in WSL distro '{distro}', but the engine daemon is not running{detail} (call operator_fleet_container_engine(action='setup') to start {engine} in WSL '{distro}')"
        );
        return (true, None, None, Some(note));
    }
    (false, None, None, None)
}

/// Validate owner-selected `preferred_container_runtime` policy field.
/// Returns `None` for `"auto"` / empty / invalid values, or a normalized runtime selector.
pub(crate) fn validate_preferred_container_runtime(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    match lower.as_str() {
        "docker_desktop" | "docker" | "wsl_docker" | "podman" | "colima" => Some(lower),
        _ => {
            // Allow explicit WSL distro pin: `wsl-docker:<distro>` or `wsl-docker-root:<distro>`
            if let Some(distro) = trimmed
                .strip_prefix("wsl-docker:")
                .or_else(|| trimmed.strip_prefix("wsl-docker-root:"))
            {
                let d = distro.trim();
                if !d.is_empty()
                    && d.len() <= 64
                    && d.chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
                {
                    return Some(trimmed.to_string());
                }
            }
            None
        }
    }
}

/// Probe whether a container engine (`docker` or `podman`) is actually reachable/running,
/// distinguishing between "CLI installed on PATH" vs "engine daemon answering info".
/// Also discovers MetroDeck's dedicated Colima socket (`~/.colima/metrodeck/docker.sock`) on macOS
/// and WSL 2 Docker/Podman engines on Windows when no native host engine is answering, while
/// honoring an optional owner-configured `preferred_container_runtime`.
fn probe_container_engine_with_preference(
    preferred: Option<&str>,
) -> (bool, Option<String>, Option<String>, Option<String>) {
    let pref = preferred.and_then(validate_preferred_container_runtime);
    let docker_bin = resolve_host_binary("docker");
    let podman_bin = resolve_host_binary("podman");
    let has_docker_cli = docker_bin.is_some();
    let has_podman_cli = podman_bin.is_some();
    let cli_installed = has_docker_cli || has_podman_cli;
    let probe_timeout = Duration::from_millis(2500);

    // Owner explicitly pinned WSL 2 Docker (never probe Docker Desktop's Windows pipe first).
    if let Some(ref p) = pref {
        if p == "wsl_docker" || p.starts_with("wsl-docker:") || p.starts_with("wsl-docker-root:") {
            #[cfg(target_os = "windows")]
            {
                let (wsl_cli, wsl_rt, wsl_docker_host, wsl_note) = probe_wsl_container_engine();
                if let Some(rt) = wsl_rt {
                    return (true, Some(rt), wsl_docker_host, None);
                }
                return (
                    wsl_cli || cli_installed,
                    None,
                    None,
                    wsl_note.or_else(|| {
                        Some("Preferred container runtime is set to WSL 2 Docker, but no running Docker daemon was found inside WSL 2".into())
                    }),
                );
            }
            #[cfg(not(target_os = "windows"))]
            {
                // On Linux/macOS fall through to normal native probing.
            }
        } else if p == "podman" {
            if let Some(ref bin) = podman_bin {
                if run_short_probe_command_env(
                    bin,
                    &["info", "--format", "{{.Version.Version}}"],
                    &[],
                    probe_timeout,
                ) {
                    return (true, Some("podman".into()), None, None);
                }
                return (
                    true,
                    None,
                    None,
                    Some("Preferred container runtime 'podman' is installed, but the Podman engine is not answering".into()),
                );
            }
            return (
                cli_installed,
                None,
                None,
                Some("Preferred container runtime 'podman' was not found on PATH".into()),
            );
        } else if p == "colima" {
            if let Some(ref bin) = docker_bin {
                for sock_uri in candidate_managed_docker_sockets() {
                    if sock_uri.contains("colima")
                        && run_short_probe_command_env(
                            bin,
                            &["info", "--format", "{{.ServerVersion}}"],
                            &[("DOCKER_HOST", sock_uri.as_str())],
                            probe_timeout,
                        )
                    {
                        return (true, Some("docker".into()), Some(sock_uri), None);
                    }
                }
                return (
                    true,
                    None,
                    None,
                    Some("Preferred container runtime 'colima' is not running (call operator_fleet_container_engine(action='setup') to start Colima)".into()),
                );
            }
        }
    }

    if let Some(ref bin) = docker_bin {
        if run_short_probe_command_env(
            bin,
            &["info", "--format", "{{.ServerVersion}}"],
            &[],
            probe_timeout,
        ) {
            return (true, Some("docker".into()), None, None);
        }
        // Check MetroDeck-managed Colima / OrbStack / Rancher Desktop sockets before concluding stopped.
        for sock_uri in candidate_managed_docker_sockets() {
            if run_short_probe_command_env(
                bin,
                &["info", "--format", "{{.ServerVersion}}"],
                &[("DOCKER_HOST", sock_uri.as_str())],
                probe_timeout,
            ) {
                return (true, Some("docker".into()), Some(sock_uri), None);
            }
        }
    }
    if matches!(pref.as_deref(), Some("docker_desktop" | "docker")) {
        return (
            cli_installed,
            None,
            None,
            Some("Preferred container runtime 'docker_desktop' is not answering (start Docker Desktop or switch Container Runtime to 'Auto' / 'WSL 2 Docker')".into()),
        );
    }
    if let Some(ref bin) = podman_bin {
        if run_short_probe_command_env(
            bin,
            &["info", "--format", "{{.Version.Version}}"],
            &[],
            probe_timeout,
        ) {
            return (true, Some("podman".into()), None, None);
        }
    }
    #[cfg(target_os = "windows")]
    {
        let (wsl_cli, wsl_rt, wsl_docker_host, wsl_note) = probe_wsl_container_engine();
        if let Some(rt) = wsl_rt {
            return (true, Some(rt), wsl_docker_host, None);
        }
        if !cli_installed && wsl_cli {
            return (true, None, None, wsl_note);
        }
        if !cli_installed && find_windows_docker_desktop_exe().is_some() {
            return (
                true,
                None,
                None,
                Some("Docker Desktop is installed on Windows, but not running (call operator_fleet_container_engine(action='setup') or launch Docker Desktop)".into()),
            );
        }
        if let Some(note) = wsl_note {
            return (true, None, None, Some(note));
        }
    }
    if !cli_installed {
        return (false, None, None, None);
    }
    let cli_names = match (has_docker_cli, has_podman_cli) {
        (true, true) => "docker/podman",
        (true, false) => "docker",
        (false, true) => "podman",
        (false, false) => "",
    };
    let note = format!(
        "{cli_names} CLI is installed, but no container engine is running (call operator_fleet_container_engine(action='setup') or start Docker Desktop/Colima/Podman to enable container isolation; sandbox_dir with process-group CPU/RAM/disk limits remains available until then)"
    );
    (true, None, None, Some(note))
}

fn detect_local_capabilities_fresh_with_preference(
    preferred_container_runtime: Option<&str>,
) -> ComputeCapabilities {
    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(1);
    let hostname = std::process::Command::new("hostname")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            std::env::var("COMPUTERNAME")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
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

    let (container_cli_installed, container_runtime, container_docker_host, container_engine_note) =
        probe_container_engine_with_preference(preferred_container_runtime);
    let container_engine_running = container_runtime.is_some();
    let docker_available = container_engine_running;
    if let Some(ref rt) = container_runtime {
        let engine_tag = parse_wsl_container_runtime(rt)
            .map(|(_, eng, _)| eng)
            .unwrap_or(rt.as_str());
        if !toolchains.iter().any(|t| t == engine_tag) {
            toolchains.push(engine_tag.to_string());
        }
    }
    let seatbelt_available = cfg!(target_os = "macos")
        && Path::new("/usr/bin/sandbox-exec").is_file();
    let bwrap_available = cfg!(target_os = "linux")
        && which_exists("bwrap")
        && run_short_probe_command(
            "bwrap",
            &["--unshare-pid", "--proc", "/proc", "--ro-bind", "/", "/", "--", "true"],
            Duration::from_millis(1500),
        );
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
        container_cli_installed,
        container_engine_running,
        container_runtime,
        container_docker_host,
        container_engine_note,
        bwrap_available,
        seatbelt_available,
        proxmox_available,
        lockai_available,
        probed_at: Utc::now(),
    }
}

fn current_os_user_label() -> String {
    #[cfg(unix)]
    {
        let uid = unsafe { libc::geteuid() };
        let gid = unsafe { libc::getegid() };
        format!("uid={uid} gid={gid} (daemon OS user)")
    }
    #[cfg(windows)]
    {
        let user = std::env::var("USERNAME").unwrap_or_else(|_| "unknown".into());
        format!("windows user '{user}' (daemon OS user)")
    }
    #[cfg(not(any(unix, windows)))]
    {
        "daemon OS user".to_string()
    }
}

fn os_sandbox_disabled_by_env() -> bool {
    std::env::var("METRODECK_DISABLE_OS_SANDBOX")
        .ok()
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

/// Build an explicit, honest summary of what the chosen isolation mode enforces vs. does NOT isolate.
pub(crate) fn describe_isolation_details(
    isolation: ComputeIsolationMode,
    caps: Option<&ComputeCapabilities>,
    policy: &ComputeHostPolicy,
    used_seatbelt: bool,
    used_bwrap: bool,
) -> ComputeIsolationDetails {
    match isolation {
        ComputeIsolationMode::Container => {
            let runtime = caps
                .and_then(|c| c.container_runtime.as_deref())
                .unwrap_or("docker");
            let mut enforces = vec![
                format!("ephemeral {runtime} container (--rm)"),
                "--cap-drop=ALL and --security-opt=no-new-privileges".into(),
                "--pids-limit=512".into(),
                "cgroup CPU (--cpus), memory (--memory), and --cpu-shares limits".into(),
                "only ephemeral /workspace (and optional named /cache) mounted; host home & Docker socket never mounted".into(),
                "scrubbed environment variables (host secrets/tokens stripped)".into(),
                "wall-clock timeout and process-group kill switch".into(),
            ];
            let mut does_not_isolate = vec![
                "shares host kernel with container runtime".into(),
                "overlay rootfs disk quota is best-effort (/tmp tmpfs and cache volume sizes are enforced)".into(),
            ];
            if policy.allow_container_network {
                does_not_isolate.push("container network egress is enabled by host policy".into());
            } else {
                enforces.push("network egress disabled (--network=none)".into());
            }
            #[cfg(target_os = "linux")]
            let run_as = {
                let uid = unsafe { libc::geteuid() };
                let gid = unsafe { libc::getegid() };
                if uid != 0 {
                    format!("container uid={uid}:{gid} (--cap-drop=ALL)")
                } else {
                    "container default user (--cap-drop=ALL)".into()
                }
            };
            #[cfg(not(target_os = "linux"))]
            let run_as = "container default user (--cap-drop=ALL)".to_string();
            ComputeIsolationDetails {
                mechanism: "container".into(),
                run_as,
                enforces,
                does_not_isolate,
            }
        }
        ComputeIsolationMode::SandboxDir => {
            let run_as = current_os_user_label();
            let mut details = if used_seatbelt {
                ComputeIsolationDetails {
                    mechanism: "sandbox_dir_seatbelt".into(),
                    run_as,
                    enforces: vec![
                        "ephemeral 0700 workspace directory (removed on exit)".into(),
                        "macOS Seatbelt (sandbox-exec) denying all filesystem writes outside sandbox_dir (and optional cache_volume_dir / job tmp subdir / /dev/null / /dev/tty) and blocking reads/writes to MetroDeck state, credentials, other jobs, and sensitive owner files/directories (with HOMEBREW_NO_SANDBOX=1 to avoid nested sandbox_apply failures)".into(),
                        "scrubbed environment variables (host secrets/tokens stripped)".into(),
                        "process-group RSS memory watchdog, SIGSTOP/SIGCONT CPU quota throttling, RLIMIT_FSIZE + sandbox/cache directory disk quota, and nice priority scheduling".into(),
                        "wall-clock timeout and process-group kill switch".into(),
                    ],
                    does_not_isolate: vec![
                        "runs under daemon OS UID (not a separate container/VM user)".into(),
                        "network egress is not blocked".into(),
                        "other readable system/non-sensitive host paths remain accessible (use operator_fleet_container_engine(action='setup') to provision a dedicated Colima/Docker VM for full container isolation)".into(),
                    ],
                }
            } else if used_bwrap {
                ComputeIsolationDetails {
                    mechanism: "sandbox_dir_bwrap".into(),
                    run_as,
                    enforces: vec![
                        "ephemeral 0700 workspace directory (removed on exit)".into(),
                        "Linux bubblewrap (bwrap) mount + PID namespace (--unshare-pid --die-with-parent, plus --unshare-ipc/--unshare-uts where supported) always masking host $HOME and daemon data/credentials/env dirs behind empty tmpfs with read-only system dirs and private /proc".into(),
                        "scrubbed environment variables (host secrets/tokens stripped)".into(),
                        "process-group RSS memory watchdog, SIGSTOP/SIGCONT CPU quota throttling, RLIMIT_FSIZE + sandbox/cache directory disk quota, and nice priority scheduling".into(),
                        "wall-clock timeout and PID-namespace + process-group kill switch".into(),
                    ],
                    does_not_isolate: vec![
                        "runs under daemon OS UID in user/mount namespace".into(),
                        "network egress is not blocked".into(),
                    ],
                }
            } else {
                ComputeIsolationDetails {
                    mechanism: "sandbox_dir_os_user".into(),
                    run_as,
                    enforces: vec![
                        "ephemeral 0700 workspace directory (removed on exit)".into(),
                        "scrubbed environment variables (host secrets/tokens stripped)".into(),
                        "OS scheduling priority (nice / Windows priority class), Unix process-group CPU/memory/disk watchdogs, and Unix RLIMIT_FSIZE".into(),
                        "wall-clock timeout and process-group/tree kill switch".into(),
                    ],
                    does_not_isolate: vec![
                        "runs as the daemon's OS user account".into(),
                        "host filesystem reads outside workspace are not blocked (use operator_fleet_container_engine(action='setup') or Docker/Podman for full filesystem & network isolation)".into(),
                        "network egress is not blocked".into(),
                    ],
                }
            };
            if caps.is_some_and(|c| c.container_cli_installed && !c.container_engine_running) {
                details.does_not_isolate.push(
                    "Docker isn't running on this host (container isolation is unavailable until Docker is started)".into(),
                );
            }
            details
        }
        ComputeIsolationMode::DirectSsh => ComputeIsolationDetails {
            mechanism: "direct_ssh".into(),
            run_as: "remote SSH user (host-brokered Vault key)".into(),
            enforces: vec![
                "host-brokered Vault SSH (private keys never exposed to agent)".into(),
                "scrubbed caller environment variables".into(),
                "time-bounded grant TTL, timeout, and kill switch".into(),
            ],
            does_not_isolate: vec![
                "direct shell on target host with the SSH account's full filesystem & network access".into(),
                "no container or cgroup resource caps".into(),
            ],
        },
        other => ComputeIsolationDetails {
            mechanism: format!("{other:?}").to_ascii_lowercase(),
            run_as: current_os_user_label(),
            enforces: vec!["policy-gated execution".into()],
            does_not_isolate: vec!["isolation posture depends on remote host implementation".into()],
        },
    }
}

/// Build an honest `ComputeLimitsEnforcement` record for the executing mode & OS.
pub(crate) fn describe_limits_enforcement(
    isolation: ComputeIsolationMode,
    priority: ComputeJobPriority,
) -> ComputeLimitsEnforcement {
    match isolation {
        ComputeIsolationMode::Container => ComputeLimitsEnforcement {
            enforced_by: "container_cgroups_and_disk_watchdog".into(),
            cpu: "enforced".into(),
            memory: "enforced".into(),
            disk: "enforced".into(),
            disk_enforced: true,
            disk_enforcement_scope: Some("workspace_cache_and_tmpfs".into()),
            priority: "enforced".into(),
            notes: vec![
                "CPU (--cpus), memory (--memory), and priority (--cpu-shares) are enforced by the container runtime.".into(),
                "Disk cap (max_disk_mb) is actively enforced for /workspace, /cache, and /tmp tmpfs via live host watchdog + tmpfs cap (terminating the container if exceeded); container rootfs overlay quota depends on host storage driver.".into(),
            ],
        },
        ComputeIsolationMode::SandboxDir => {
            #[cfg(unix)]
            {
                ComputeLimitsEnforcement {
                    enforced_by: "process_group_watchdog_and_rlimit".into(),
                    cpu: "enforced".into(),
                    memory: "enforced".into(),
                    disk: "enforced".into(),
                    disk_enforced: true,
                    disk_enforcement_scope: Some("sandbox_dir_cache_and_rlimit_fsize".into()),
                    priority: if priority == ComputeJobPriority::Low {
                        "enforced".into()
                    } else {
                        "default".into()
                    },
                    notes: vec![
                        "Memory is enforced via a 200ms process-group (plus Linux descendant tree) RSS watchdog that terminates the job if total RSS exceeds max_memory_mb.".into(),
                        "CPU is enforced via process-group SIGSTOP/SIGCONT duty-cycle throttling against max_cpus, paired with cooperative CARGO_BUILD_JOBS/RAYON_NUM_THREADS/CMAKE_BUILD_PARALLEL_LEVEL/OMP_NUM_THREADS hints.".into(),
                        "Disk is enforced via RLIMIT_FSIZE per-file caps plus a combined sandbox_dir + cache_volume_dir total-size watchdog against max_disk_mb (default 64 GiB).".into(),
                        "Process termination enforces PID-namespace reaping when Linux bwrap (--unshare-pid --die-with-parent) is active, plus process-group SIGKILL and /proc descendant & job-tag sweeps so setsid/daemonized children cannot outlive the job.".into(),
                    ],
                }
            }
            #[cfg(windows)]
            {
                ComputeLimitsEnforcement {
                    enforced_by: "disk_watchdog_and_priority".into(),
                    cpu: "advisory_only".into(),
                    memory: "advisory_only".into(),
                    disk: "enforced".into(),
                    disk_enforced: true,
                    disk_enforcement_scope: Some("sandbox_dir_and_cache_watchdog".into()),
                    priority: if priority != ComputeJobPriority::Normal {
                        "enforced".into()
                    } else {
                        "default".into()
                    },
                    notes: vec![
                        "Windows sandbox_dir enforces disk usage for sandbox_dir + cache_volume via a live watchdog, sets Windows process priority class, and passes cooperative thread-count env hints.".into(),
                        "Hard RAM and CPU limits require Docker / WSL 2 container isolation.".into(),
                    ],
                }
            }
            #[cfg(not(any(unix, windows)))]
            {
                let _ = priority;
                ComputeLimitsEnforcement {
                    enforced_by: "policy_advisory".into(),
                    cpu: "advisory_only".into(),
                    memory: "advisory_only".into(),
                    disk: "best_effort".into(),
                    disk_enforced: false,
                    disk_enforcement_scope: None,
                    priority: "advisory_only".into(),
                    notes: vec![
                        "Limits are advisory in sandbox_dir on this OS; use container isolation for strict enforcement.".into(),
                    ],
                }
            }
        }
        _ => ComputeLimitsEnforcement {
            enforced_by: "policy_advisory".into(),
            cpu: "advisory_only".into(),
            memory: "advisory_only".into(),
            disk: "advisory_only".into(),
            disk_enforced: false,
            disk_enforcement_scope: None,
            priority: "advisory_only".into(),
            notes: vec!["Direct SSH does not apply container/cgroup resource caps.".into()],
        },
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
    if let Some(req_iso) = req.isolated_builds_require_approval {
        policy.isolated_builds_require_approval = req_iso;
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
    if let Some(total) = req.total_cpu_pct {
        policy.total_cpu_pct = total.map(|p| p.clamp(10, 100));
    }
    if let Some(total) = req.total_memory_mb {
        policy.total_memory_mb = total.map(|m| m.clamp(512, 16_777_216));
    }
    if let Some(total) = req.total_disk_mb {
        policy.total_disk_mb = total.map(|d| d.clamp(1024, 1_073_741_824));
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
    if let Some(ref rt_opt) = req.preferred_container_runtime {
        policy.preferred_container_runtime = rt_opt
            .as_deref()
            .and_then(validate_preferred_container_runtime);
    }
    if let Some(cache_opt) = req.max_cache_mb {
        policy.max_cache_mb = cache_opt.map(|m| m.clamp(256, 1_048_576));
    }
    if let Some(prio) = req.job_priority {
        policy.job_priority = prio.clamp(0, 100);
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

    state.compute.sync_preferred_container_runtime(
        cfg.compute_policy.preferred_container_runtime.as_deref(),
    );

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
    state.compute.notify_slots_changed();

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
        let resolved_ep = resolve_active_infra_base_url(state, infra).await;
        let base = resolved_ep.trim().trim_end_matches('/');
        if !base.is_empty() {
            if let Ok(http) =
                build_verified_compute_http_client(infra, base, Duration::from_secs(4)).await
            {
                let mut r = http
                    .post(format!("{base}/infra/v1/compute/kill-switch"))
                    .json(req);
                if let Some(tok) =
                    resolve_infra_auth_token_fresh_for_endpoint(state, infra, base, false).await
                {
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

    if !req.engage {
        state.compute.notify_slots_changed();
    }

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
    /// Optional workload hint: `"quick"` or `"long_build"`. When `"long_build"`, higher-priority
    /// remote offload machines with free slots are boosted over `local-pc` and busy hosts.
    pub workload_kind: Option<String>,
    pub include_paused: bool,
    /// True for operator REST UI calls (always sees full fleet); false for agent MCP calls.
    pub operator_mode: bool,
}

fn describe_priority_tier(priority: u8) -> &'static str {
    if priority >= 85 {
        "Primary"
    } else if priority >= 65 {
        "High"
    } else if priority >= 35 {
        "Normal"
    } else if priority >= 15 {
        "Fallback"
    } else {
        "Last Resort"
    }
}

fn build_entry_routing_hint(
    job_priority: u8,
    is_local: bool,
    accepting_jobs: bool,
    active_jobs: u32,
    max_concurrent_jobs: u32,
    active_long_jobs: u32,
    has_other_accepting_remote: bool,
) -> String {
    let tier = describe_priority_tier(job_priority);
    if !accepting_jobs {
        if active_jobs >= max_concurrent_jobs {
            return format!(
                "Priority {job_priority} ({tier}) · full ({active_jobs}/{max_concurrent_jobs} slots busy) — pick another machine"
            );
        }
        return format!("Priority {job_priority} ({tier}) · not currently accepting jobs");
    }
    if active_long_jobs > 0 {
        return format!(
            "Priority {job_priority} ({tier}) · {active_jobs}/{max_concurrent_jobs} slots ({active_long_jobs} long build active) — prefer a free machine for another long build"
        );
    }
    if is_local && has_other_accepting_remote && job_priority <= 50 {
        return format!(
            "Priority {job_priority} ({tier}) · local session host ({active_jobs}/{max_concurrent_jobs} slots) — prefer a higher-priority offload PC for long builds"
        );
    }
    if job_priority >= 75 {
        return format!(
            "Priority {job_priority} ({tier}) · {active_jobs}/{max_concurrent_jobs} slots busy · preferred for offloaded & long builds"
        );
    }
    format!("Priority {job_priority} ({tier}) · {active_jobs}/{max_concurrent_jobs} slots busy")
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
    job_priority: u8,
    is_local: bool,
    workload_kind: Option<&str>,
    active_long_jobs: u32,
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

    // Operator-configured machine priority (0..=100, neutral 50 -> +/- 30 points).
    let priority_delta = ((job_priority as i32 - 50) * 3) / 5;
    score += priority_delta;

    // Penalize machines already carrying active jobs / long builds so concurrent work spreads out.
    score -= (active_jobs as i32) * 4;
    let is_long_build = workload_kind
        .map(|w| matches!(w.trim().to_ascii_lowercase().as_str(), "long" | "long_build" | "heavy"))
        .unwrap_or(false);
    if is_long_build {
        if !is_local {
            score += 12;
        } else {
            score -= 10;
        }
        score -= (active_long_jobs as i32) * 12;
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

    score.clamp(1, 100) as u8
}

async fn fetch_remote_capabilities_inner(
    state: &AppState,
    infra: &ManagedInfraSpec,
    force_refresh: bool,
) -> Option<ComputeCapabilities> {
    if !force_refresh {
        if let Some(cached) = state.compute.cached_remote_capabilities(&infra.id) {
            return Some(cached);
        }
    }
    let base = resolve_active_infra_base_url(state, infra).await;
    let base = base.trim().trim_end_matches('/');
    if base.is_empty() || (!base.starts_with("http://") && !base.starts_with("https://")) {
        return None;
    }
    // Security (SRV-R6-H1 & CMP-R8-H2): Pre-validate target URL and enforce DNS-pinned OIDC
    // transport before dialing so metadata IPs and unpinned/plaintext OIDC endpoints fail closed.
    let http = build_verified_compute_http_client(infra, base, Duration::from_secs(3))
        .await
        .ok()?;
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
    let raw_bytes = crate::net_security::read_bounded_response_bytes(resp, 512 * 1024)
        .await
        .ok()?;
    let body: Value = serde_json::from_slice(&raw_bytes).ok()?;
    let caps = if let Some(caps_val) = body.get("capabilities") {
        serde_json::from_value::<ComputeCapabilities>(caps_val.clone()).ok()
    } else {
        serde_json::from_value::<ComputeCapabilities>(body).ok()
    }?;
    state.compute.put_remote_capabilities(&infra.id, caps.clone());
    Some(caps)
}

async fn fetch_remote_capabilities(
    state: &AppState,
    infra: &ManagedInfraSpec,
    _http: &reqwest::Client,
) -> Option<ComputeCapabilities> {
    fetch_remote_capabilities_inner(state, infra, false).await
}

fn detect_docker_not_running_stderr(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("dockerdesktoplinuxengine")
        || lower.contains("cannot connect to the docker daemon")
        || lower.contains("docker: error during connect")
        || lower.contains("is the docker daemon running")
        || (lower.contains("open //./pipe/") && lower.contains("docker"))
        || (lower.contains("podman") && lower.contains("cannot connect"))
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
    let mut has_any_host_authorization = false;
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
        if spicy_auto_allows_catalog(
            state,
            policy,
            strict_mode,
            opts.requester_entity_id.as_deref(),
            opts.project_id.as_deref(),
            infra_id,
        ) {
            return true;
        }
        if global_catalog_decision.effect == PolicyEffect::Allow {
            return true;
        }
        // A caller that already holds an active execution or container-engine grant for this host
        // is authorized to inspect it in `operator_fleet_catalog` without a separate catalog grant.
        for tier in [
            ComputeAccessTier::Catalog,
            ComputeAccessTier::IsolatedBuild,
            ComputeAccessTier::ContainerEngineSetup,
            ComputeAccessTier::DirectSsh,
        ] {
            if check_compute_authorization(
                state,
                opts.requester_entity_id.as_deref(),
                opts.project_id.as_deref(),
                tier,
                Some(infra_id),
            )
            .effect
                == PolicyEffect::Allow
            {
                return true;
            }
        }
        false
    };

    // 1. Local PC Station (`local-pc`)
    {
        let policy = &local_cfg.compute_policy;
        let visible = can_view_host("local-pc", policy, false);
        if visible {
            has_any_host_authorization = true;
        }
        if !visible {
            if policy.catalog_visible {
                gated_station_count += 1;
            }
        } else {
            let (accepting, avail_reason) = policy.availability();
            if opts.include_paused || accepting || opts.operator_mode {
                let compute_bg = state.compute.clone();
                let mut caps = tokio::task::spawn_blocking(move || {
                    compute_bg.probe_local_capabilities()
                })
                .await
                .unwrap_or_else(|_| state.compute.probe_local_capabilities());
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
                        == PolicyEffect::Allow
                    || host_auto_allows_isolated_build(
                        state,
                        policy,
                        false,
                        opts.requester_entity_id.as_deref(),
                        opts.project_id.as_deref(),
                        "local-pc",
                    );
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

                let active_long_jobs = state.compute.active_long_jobs_count_for_infra("local-pc");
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
                    policy.job_priority,
                    true,
                    opts.workload_kind.as_deref(),
                    active_long_jobs,
                );

                let isolation_posture = Some(if caps.docker_available {
                    describe_isolation_details(
                        ComputeIsolationMode::Container,
                        Some(&caps),
                        policy,
                        false,
                        false,
                    )
                } else {
                    let os_sbx_allowed = !os_sandbox_disabled_by_env();
                    describe_isolation_details(
                        ComputeIsolationMode::SandboxDir,
                        Some(&caps),
                        policy,
                        os_sbx_allowed && caps.seatbelt_available,
                        os_sbx_allowed && caps.bwrap_available,
                    )
                });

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
                    isolation_posture,
                    allow_isolated_builds: policy.allow_isolated_builds,
                    allow_direct_ssh: policy.allow_direct_ssh,
                    active_jobs,
                    max_concurrent_jobs: policy.max_concurrent_jobs,
                    max_cpu_pct: policy.max_cpu_pct,
                    max_memory_mb: policy.max_memory_mb,
                    authorized_tiers,
                    requires_approval_for_isolated: !iso_ok,
                    requires_approval_for_direct_ssh: !ssh_ok,
                    job_priority: policy.job_priority,
                    active_long_jobs,
                    routing_hint: String::new(),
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
        if visible {
            has_any_host_authorization = true;
        }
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
            if c.container_cli_installed
                && !c.container_engine_running
                && c.container_engine_note.is_none()
            {
                c.container_engine_note = Some(format!(
                    "Docker isn't running on '{}' — start Docker Desktop (or WSL 2 Docker) or call operator_fleet_container_engine(action='setup', infra_id='{}').",
                    infra.name, infra.id
                ));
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
            let remote_container_running = match caps.as_ref() {
                Some(c) => c.docker_available,
                None => infra.drivers.iter().any(|d| {
                    d.eq_ignore_ascii_case("docker") || d.eq_ignore_ascii_case("podman")
                }),
            };
            if remote_container_running {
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
                == PolicyEffect::Allow
            || host_auto_allows_isolated_build(
                state,
                policy,
                infra.strict_mode,
                opts.requester_entity_id.as_deref(),
                opts.project_id.as_deref(),
                &infra.id,
            );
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
        let active_long_jobs = state.compute.active_long_jobs_count_for_infra(&infra.id);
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
            policy.job_priority,
            false,
            opts.workload_kind.as_deref(),
            active_long_jobs,
        );

        let remote_iso_posture = caps.as_ref().map(|c| {
            if c.docker_available {
                describe_isolation_details(
                    ComputeIsolationMode::Container,
                    Some(c),
                    policy,
                    false,
                    false,
                )
            } else {
                describe_isolation_details(
                    ComputeIsolationMode::SandboxDir,
                    Some(c),
                    policy,
                    c.seatbelt_available,
                    c.bwrap_available,
                )
            }
        });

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
            isolation_posture: remote_iso_posture,
            allow_isolated_builds: policy.allow_isolated_builds,
            allow_direct_ssh: policy.allow_direct_ssh,
            active_jobs,
            max_concurrent_jobs: policy.max_concurrent_jobs,
            max_cpu_pct: policy.max_cpu_pct,
            max_memory_mb: policy.max_memory_mb,
            authorized_tiers,
            requires_approval_for_isolated: !iso_ok,
            requires_approval_for_direct_ssh: !ssh_ok,
            job_priority: policy.job_priority,
            active_long_jobs,
            routing_hint: String::new(),
            recommendation_score: score,
            tags: infra.tags.clone(),
            ssh_configured,
        });
    }

    let has_accepting_remote = entries.iter().any(|e| !e.is_local && e.accepting_jobs);
    for entry in &mut entries {
        entry.routing_hint = build_entry_routing_hint(
            entry.job_priority,
            entry.is_local,
            entry.accepting_jobs,
            entry.active_jobs,
            entry.max_concurrent_jobs,
            entry.active_long_jobs,
            has_accepting_remote,
        );
    }

    entries.sort_by(|a, b| {
        b.accepting_jobs
            .cmp(&a.accepting_jobs)
            .then_with(|| b.recommendation_score.cmp(&a.recommendation_score))
            .then_with(|| b.job_priority.cmp(&a.job_priority))
            .then_with(|| a.is_local.cmp(&b.is_local))
            .then_with(|| a.name.cmp(&b.name))
    });

    let recommended_infra_id = entries
        .iter()
        .find(|e| e.accepting_jobs && e.recommendation_score > 0)
        .map(|e| e.infra_id.clone());

    // Dedicated recommendation for long builds / heavy test suites:
    // Strongly prefers higher-priority remote offload machines with free slots and zero active
    // long builds over local-pc or machines already busy with a long build.
    let recommended_for_long_builds_infra_id = entries
        .iter()
        .filter(|e| e.accepting_jobs && e.recommendation_score > 0)
        .max_by_key(|e| {
            let remote_bonus: i32 = if !e.is_local { 20 } else { 0 };
            let free_long_bonus: i32 = if e.active_long_jobs == 0 { 15 } else { -15 * (e.active_long_jobs as i32) };
            let prio_weight: i32 = (e.job_priority as i32) * 2;
            let score_weight: i32 = e.recommendation_score as i32;
            (
                prio_weight + score_weight + remote_bonus + free_long_bonus,
                e.job_priority,
                !e.is_local,
            )
        })
        .map(|e| e.infra_id.clone());

    let routing_guidance = {
        let accepting: Vec<&ComputeCatalogEntry> =
            entries.iter().filter(|e| e.accepting_jobs).collect();
        if accepting.is_empty() {
            "No Operator Fleet machines are currently accepting new jobs.".to_string()
        } else {
            let order = accepting
                .iter()
                .take(4)
                .map(|e| {
                    format!(
                        "{} (id={}, priority {}, {}/{} slots)",
                        e.name, e.infra_id, e.job_priority, e.active_jobs, e.max_concurrent_jobs
                    )
                })
                .collect::<Vec<_>>()
                .join(" > ");
            if let Some(ref long_id) = recommended_for_long_builds_infra_id {
                let long_name = entries
                    .iter()
                    .find(|e| &e.infra_id == long_id)
                    .map(|e| e.name.as_str())
                    .unwrap_or(long_id.as_str());
                format!(
                    "Priority order: {order}. For long builds or heavy test suites (>60s), offload to '{long_name}' (infra_id='{long_id}') or pass infra_id='auto' with workload_kind='long_build' to operator_fleet_run."
                )
            } else {
                format!("Priority order: {order}.")
            }
        }
    };

    let catalog_authorized = opts.operator_mode
        || global_catalog_decision.effect == PolicyEffect::Allow
        || has_any_host_authorization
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
        recommended_for_long_builds_infra_id,
        routing_guidance,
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

/// Prefer the calling session's own `worktree_path` (when running in an isolated git worktree)
/// before falling back to `project.workspace_seed`.
fn resolve_effective_workspace_dir(
    state: &AppState,
    requester_entity_id: Option<&str>,
    project_id: Option<&str>,
) -> Option<PathBuf> {
    if let Some(aid) = requester_entity_id.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(spec) = state.store.get_agent_session(aid) {
            if let Some(wt) = spec
                .worktree_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let p = PathBuf::from(wt);
                if p.is_dir() {
                    return Some(p);
                }
            }
        }
    }
    resolve_project_workspace_dir(state, project_id)
}

fn validate_git_commit_ref(raw: &str) -> Result<&str, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 160 {
        return Err("sync_commit must be 1..=160 characters".into());
    }
    if trimmed.starts_with('-') || trimmed.contains("..") || trimmed.contains('\0') {
        return Err(format!("invalid sync_commit ref '{trimmed}'"));
    }
    if !trimmed.chars().all(|c| {
        c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-' | '.' | '^' | '~' | '@')
    }) {
        return Err(format!(
            "sync_commit '{trimmed}' contains disallowed characters"
        ));
    }
    Ok(trimmed)
}

fn write_ustar_header(
    out: &mut Vec<u8>,
    rel_path: &str,
    size: u64,
    mode: u32,
) -> Result<(), String> {
    // Split long paths across ustar prefix (155) + name (100)
    let bytes = rel_path.as_bytes();
    let (prefix, name) = if bytes.len() <= 100 {
        (&[][..], bytes)
    } else {
        // Find a '/' split where prefix <= 155 and name <= 100
        let mut split_at = None;
        for (idx, b) in bytes.iter().enumerate() {
            if *b == b'/' && idx <= 155 && (bytes.len() - idx - 1) <= 100 {
                split_at = Some(idx);
            }
        }
        let Some(pos) = split_at else {
            return Err(format!(
                "workspace path too long for POSIX tar archive: '{rel_path}'"
            ));
        };
        (&bytes[..pos], &bytes[pos + 1..])
    };

    let mut hdr = [0u8; 512];
    hdr[..name.len()].copy_from_slice(name);
    let mode_s = format!("{:07o}\0", mode & 0o777);
    hdr[100..108].copy_from_slice(mode_s.as_bytes());
    hdr[108..116].copy_from_slice(b"0000000\0");
    hdr[116..124].copy_from_slice(b"0000000\0");
    let size_s = format!("{size:011o}\0");
    if size_s.len() != 12 {
        return Err(format!("file too large for POSIX tar archive: '{rel_path}'"));
    }
    hdr[124..136].copy_from_slice(size_s.as_bytes());
    hdr[136..148].copy_from_slice(b"00000000000\0");
    hdr[148..156].copy_from_slice(b"        ");
    hdr[156] = b'0'; // regular file
    hdr[257..263].copy_from_slice(b"ustar\0");
    hdr[263..265].copy_from_slice(b"00");
    if !prefix.is_empty() {
        hdr[345..345 + prefix.len()].copy_from_slice(prefix);
    }
    let chksum: u32 = hdr.iter().map(|&b| b as u32).sum();
    let chksum_s = format!("{chksum:06o}\0 ");
    hdr[148..156].copy_from_slice(chksum_s.as_bytes());
    out.extend_from_slice(&hdr);
    Ok(())
}

fn build_tar_gz_from_files(base_dir: &Path, rel_paths: &[String]) -> Result<(Vec<u8>, u64), String> {
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::io::Write;

    let mut tar_buf = Vec::new();
    let mut total_unpacked: u64 = 0;
    for rel in rel_paths {
        let norm_rel = rel.replace('\\', "/");
        let full = base_dir.join(&norm_rel);
        let Ok(lmeta) = std::fs::symlink_metadata(&full) else {
            continue;
        };
        if !lmeta.is_file() || lmeta.file_type().is_symlink() {
            continue;
        }
        let data = std::fs::read(&full)
            .map_err(|e| format!("failed to read workspace file '{norm_rel}': {e}"))?;
        total_unpacked = total_unpacked.saturating_add(data.len() as u64);
        if total_unpacked > MAX_WORKSPACE_UNPACK_BYTES {
            return Err(format!(
                "workspace archive exceeds {} MiB uncompressed safety cap",
                MAX_WORKSPACE_UNPACK_BYTES / (1024 * 1024)
            ));
        }
        #[cfg(unix)]
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            lmeta.permissions().mode() & 0o777
        };
        #[cfg(not(unix))]
        let mode = 0o644u32;

        write_ustar_header(&mut tar_buf, &norm_rel, data.len() as u64, mode)?;
        tar_buf.extend_from_slice(&data);
        let pad = (512 - (data.len() % 512)) % 512;
        if pad > 0 {
            tar_buf.extend(std::iter::repeat_n(0u8, pad));
        }
    }
    tar_buf.extend(std::iter::repeat_n(0u8, 1024));

    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(&tar_buf)
        .map_err(|e| format!("gzip compression failed: {e}"))?;
    let gz = enc
        .finish()
        .map_err(|e| format!("gzip finish failed: {e}"))?;
    if gz.len() > MAX_WORKSPACE_ARCHIVE_BYTES {
        return Err(format!(
            "compressed workspace archive ({} MiB) exceeds {} MiB transfer cap; use sync_commit or sync_archive_path for a smaller slice",
            gz.len() / (1024 * 1024),
            MAX_WORKSPACE_ARCHIVE_BYTES / (1024 * 1024)
        ));
    }
    Ok((gz, total_unpacked))
}

fn parse_tar_octal(field: &[u8]) -> u64 {
    let s = String::from_utf8_lossy(field);
    let trimmed = s.trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
    if trimmed.is_empty() {
        return 0;
    }
    u64::from_str_radix(trimmed, 8).unwrap_or(0)
}

fn parse_tar_cstr(field: &[u8]) -> String {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).to_string()
}

fn decode_tar_bytes_maybe_gz(raw: &[u8]) -> Result<Vec<u8>, String> {
    use flate2::read::GzDecoder;
    use std::io::Read;

    if raw.len() >= 2 && raw[0] == 0x1f && raw[1] == 0x8b {
        let dec = GzDecoder::new(raw);
        let mut out = Vec::new();
        let mut limited = dec.take(MAX_WORKSPACE_UNPACK_BYTES.saturating_add(1));
        limited
            .read_to_end(&mut out)
            .map_err(|e| format!("invalid gzip archive: {e}"))?;
        if out.len() as u64 > MAX_WORKSPACE_UNPACK_BYTES {
            return Err(format!(
                "uncompressed archive exceeds {} MiB safety cap",
                MAX_WORKSPACE_UNPACK_BYTES / (1024 * 1024)
            ));
        }
        Ok(out)
    } else {
        if raw.len() as u64 > MAX_WORKSPACE_UNPACK_BYTES {
            return Err(format!(
                "archive exceeds {} MiB safety cap",
                MAX_WORKSPACE_UNPACK_BYTES / (1024 * 1024)
            ));
        }
        Ok(raw.to_vec())
    }
}

fn validate_tar_entry_relative_path(raw: &str) -> Result<PathBuf, String> {
    let cleaned = raw.trim_start_matches("./");
    if cleaned.is_empty() {
        return Ok(PathBuf::new());
    }
    if cleaned.starts_with('/') || cleaned.starts_with('\\') || cleaned.contains('\0') {
        return Err(format!("archive contains disallowed absolute path '{raw}'"));
    }
    let mut norm = PathBuf::new();
    for comp in Path::new(cleaned).components() {
        match comp {
            Component::Normal(p) => norm.push(p),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "archive entry '{raw}' attempts directory traversal"
                ));
            }
        }
    }
    Ok(norm)
}

/// Inspect (and optionally extract) a POSIX/GNU tar or tar.gz buffer, rejecting symlinks,
/// hardlinks, device nodes, absolute paths, and `..` traversal.
fn inspect_or_extract_tar_bytes(
    raw: &[u8],
    extract_to: Option<&Path>,
    max_extract_bytes: u64,
) -> Result<(Vec<String>, u64, bool), String> {
    let tar = decode_tar_bytes_maybe_gz(raw)?;
    let mut pos = 0usize;
    let mut files = Vec::new();
    let mut total_bytes: u64 = 0;
    let mut includes_git_dir = false;
    let mut pending_long_name: Option<String> = None;

    while pos + 512 <= tar.len() {
        let hdr = &tar[pos..pos + 512];
        pos += 512;
        if hdr.iter().all(|&b| b == 0) {
            break;
        }
        let typeflag = hdr[156];
        let size = parse_tar_octal(&hdr[124..136]);
        let size_usize = usize::try_from(size)
            .map_err(|_| "archive entry size overflow".to_string())?;
        let data_end = pos
            .checked_add(size_usize)
            .ok_or_else(|| "archive entry exceeds buffer".to_string())?;
        if data_end > tar.len() {
            return Err("truncated tar archive".into());
        }
        let data = &tar[pos..data_end];
        let padded = ((size_usize + 511) / 512) * 512;
        pos = pos.saturating_add(padded);

        // GNU long filename ('L') or PAX extended header ('x'/'g')
        if typeflag == b'L' {
            let name = parse_tar_cstr(data);
            pending_long_name = Some(name);
            continue;
        }
        if typeflag == b'x' || typeflag == b'g' {
            // Best-effort parse of PAX `path=...` record
            if typeflag == b'x' {
                if let Ok(pax_txt) = std::str::from_utf8(data) {
                    for line in pax_txt.lines() {
                        if let Some((_, kv)) = line.split_once(' ') {
                            if let Some(p) = kv.strip_prefix("path=") {
                                pending_long_name = Some(p.to_string());
                            }
                        }
                    }
                }
            }
            continue;
        }

        let entry_name = if let Some(long) = pending_long_name.take() {
            long
        } else {
            let name = parse_tar_cstr(&hdr[0..100]);
            let prefix = parse_tar_cstr(&hdr[345..500]);
            if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            }
        };

        // Reject symlinks, hardlinks, char/block devices, FIFOs
        if matches!(typeflag, b'1' | b'2' | b'3' | b'4' | b'6') {
            return Err(format!(
                "archive entry '{entry_name}' uses disallowed link/device type '{typeflag}' (only regular files and directories are permitted)"
            ));
        }

        let norm_rel = validate_tar_entry_relative_path(&entry_name)?;
        if norm_rel.as_os_str().is_empty() {
            continue;
        }
        let rel_str = norm_rel.to_string_lossy().replace('\\', "/");
        if rel_str == ".git" || rel_str.starts_with(".git/") {
            includes_git_dir = true;
        }

        if typeflag == b'5' {
            if let Some(dst_root) = extract_to {
                let _ = create_dir_all_no_symlinks(dst_root, &norm_rel)?;
            }
            continue;
        }

        if typeflag == 0 || typeflag == b'0' {
            total_bytes = total_bytes.saturating_add(size);
            if total_bytes > max_extract_bytes {
                return Err(format!(
                    "unpacked workspace archive exceeds {} MiB limit",
                    max_extract_bytes / (1024 * 1024)
                ));
            }
            files.push(rel_str);
            if let Some(dst_root) = extract_to {
                if let Some(parent) = norm_rel.parent() {
                    if !parent.as_os_str().is_empty() {
                        let _ = create_dir_all_no_symlinks(dst_root, parent)?;
                    }
                }
                reject_symlinks_on_relative_path(dst_root, &norm_rel)?;
                let dst = dst_root.join(&norm_rel);
                std::fs::write(&dst, data)
                    .map_err(|e| format!("failed to extract '{}': {e}", norm_rel.display()))?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = (parse_tar_octal(&hdr[100..108]) as u32) & 0o755;
                    if mode != 0 {
                        let _ = std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(mode));
                    }
                }
            }
        }
    }

    Ok((files, total_bytes, includes_git_dir))
}

fn extract_workspace_archive_safely(
    b64_data: &str,
    sandbox_dir: &Path,
    effective_disk_mb: u64,
) -> Result<(), String> {
    let raw = BASE64_STD
        .decode(b64_data.trim())
        .map_err(|e| format!("invalid base64 workspace_archive_b64: {e}"))?;
    if raw.len() > MAX_WORKSPACE_ARCHIVE_BYTES {
        return Err(format!(
            "workspace archive exceeds {} MiB transfer limit",
            MAX_WORKSPACE_ARCHIVE_BYTES / (1024 * 1024)
        ));
    }
    let max_bytes = effective_disk_mb
        .saturating_mul(1024 * 1024)
        .min(MAX_WORKSPACE_UNPACK_BYTES);
    let _ = inspect_or_extract_tar_bytes(&raw, Some(sandbox_dir), max_bytes)?;
    Ok(())
}

async fn probe_git_branch_and_commit(ws_dir: &Path) -> (Option<String>, Option<String>) {
    let branch = Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(ws_dir)
        .output()
        .await
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty());
    let commit = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(ws_dir)
        .output()
        .await
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty());
    (branch, commit)
}

fn truncate_manifest_files(mut files: Vec<String>) -> (usize, Vec<String>, bool) {
    let total_count = files.len();
    let truncated = total_count > MAX_SYNC_MANIFEST_FILES;
    if truncated {
        files.truncate(MAX_SYNC_MANIFEST_FILES);
    }
    (total_count, files, truncated)
}

fn collect_workspace_files_filtered(ws_dir: &Path) -> Vec<String> {
    const EXCLUDED_DIRS: &[&str] = &[
        ".git",
        "target",
        "node_modules",
        ".venv",
        "venv",
        "dist",
        "build",
        ".metrodeck",
        ".next",
        ".nuxt",
        "__pycache__",
    ];
    let mut out = Vec::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel_dir) = stack.pop() {
        if out.len() >= 10_000 {
            break;
        }
        let abs = if rel_dir.as_os_str().is_empty() {
            ws_dir.to_path_buf()
        } else {
            ws_dir.join(&rel_dir)
        };
        let Ok(entries) = std::fs::read_dir(&abs) else {
            continue;
        };
        let mut children: Vec<_> = entries.flatten().collect();
        children.sort_by_key(|e| e.file_name());
        for entry in children {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            let p = entry.path();
            let Ok(lmeta) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if lmeta.file_type().is_symlink() {
                continue;
            }
            let next_rel = if rel_dir.as_os_str().is_empty() {
                PathBuf::from(&name)
            } else {
                rel_dir.join(&name)
            };
            if lmeta.is_dir() {
                if EXCLUDED_DIRS.iter().any(|ex| *ex == name_str) {
                    continue;
                }
                stack.push(next_rel);
            } else if lmeta.is_file() {
                out.push(next_rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    out.sort();
    out
}

pub(crate) struct PreparedWorkspaceSync {
    pub manifest: WorkspaceSyncManifest,
    pub patch_text: Option<String>,
    pub archive_b64: Option<String>,
}

/// Prepare workspace sync payload and exact manifest for `sync_commit`, `sync_archive_path`,
/// `sync_workspace = archive`, or `sync_workspace = git_patch`.
pub(crate) async fn prepare_workspace_sync(
    state: &AppState,
    req: &ComputeExecRequest,
    dry_run: bool,
) -> Result<Option<PreparedWorkspaceSync>, String> {
    // 1. Caller-supplied explicit archive file path (`sync_archive_path`)
    if let Some(raw_arch) = req
        .sync_archive_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        // Security (CMP-R8-M2): Always return a single uniform error message for any rejected
        // path (whether missing, outside allowed roots, or symlink/non-regular) to eliminate
        // host file-existence oracles.
        const UNIFORM_SYNC_PATH_ERR: &str =
            "sync_archive_path is not accessible within the authorized workspace or session uploads directory";

        let ws = resolve_effective_workspace_dir(
            state,
            req.requester_entity_id.as_deref(),
            req.project_id.as_deref(),
        );
        let uploads_root = crate::routes::api::uploads_root_dir(state);
        // Security (CMP-R8-M2): Scope uploads/ allowlist strictly to this requester's own
        // upload directory (and agents belonging to `req.project_id`), NEVER global `uploads/`.
        let mut allowed_upload_dirs: Vec<PathBuf> = Vec::new();
        if let Some(aid) = req
            .requester_entity_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let safe_aid = crate::routes::api::sanitize_path_segment(aid);
            if !safe_aid.is_empty() {
                allowed_upload_dirs.push(uploads_root.join(safe_aid));
            }
        }
        if let Some(pid) = req
            .project_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Ok(sessions) = state.store.list_agent_sessions() {
                for s in sessions {
                    if s.project_id.as_deref() == Some(pid) {
                        let safe_sid = crate::routes::api::sanitize_path_segment(&s.entity_id);
                        if !safe_sid.is_empty() {
                            let dir = uploads_root.join(safe_sid);
                            if !allowed_upload_dirs.contains(&dir) {
                                allowed_upload_dirs.push(dir);
                            }
                        }
                    }
                }
            }
        }

        let candidate = {
            let p = PathBuf::from(raw_arch);
            if p.is_absolute() {
                p
            } else if let Some(ref ws_dir) = ws {
                ws_dir.join(p)
            } else {
                p
            }
        };
        let canon = std::fs::canonicalize(&candidate)
            .map_err(|_| UNIFORM_SYNC_PATH_ERR.to_string())?;
        let mut allowed = false;
        if let Some(ref ws_dir) = ws {
            if let Ok(cws) = std::fs::canonicalize(ws_dir) {
                if canon.starts_with(&cws) {
                    allowed = true;
                }
            }
        }
        if !allowed {
            for up_dir in &allowed_upload_dirs {
                if let Ok(cup) = std::fs::canonicalize(up_dir) {
                    if canon.starts_with(&cup) {
                        allowed = true;
                        break;
                    }
                }
            }
        }
        if !allowed {
            return Err(UNIFORM_SYNC_PATH_ERR.to_string());
        }
        let meta = std::fs::symlink_metadata(&canon)
            .map_err(|_| UNIFORM_SYNC_PATH_ERR.to_string())?;
        if !meta.is_file() || meta.file_type().is_symlink() {
            return Err(UNIFORM_SYNC_PATH_ERR.to_string());
        }
        if meta.len() > MAX_WORKSPACE_ARCHIVE_BYTES as u64 {
            return Err(format!(
                "sync_archive_path exceeds {} MiB limit",
                MAX_WORKSPACE_ARCHIVE_BYTES / (1024 * 1024)
            ));
        }
        let raw_bytes = std::fs::read(&canon)
            .map_err(|e| format!("failed to read sync_archive_path: {e}"))?;
        let lower_name = canon
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let looks_like_tar = lower_name.ends_with(".tar")
            || lower_name.ends_with(".tar.gz")
            || lower_name.ends_with(".tgz");
        let parsed_tar = if looks_like_tar {
            Some(inspect_or_extract_tar_bytes(
                &raw_bytes,
                None,
                MAX_WORKSPACE_UNPACK_BYTES,
            )?)
        } else {
            None
        };

        let (mode_str, payload_bytes_vec, all_files, total_bytes, includes_git_dir) =
            if let Some((all_files, total_bytes, includes_git_dir)) = parsed_tar {
                (
                    "archive_file",
                    raw_bytes,
                    all_files,
                    total_bytes,
                    includes_git_dir,
                )
            } else {
                // Plain single regular file: wrap it in a 1-entry tar.gz preserving its basename
                // so the remote job receives `/workspace/<filename>` cleanly.
                let parent_dir = canon
                    .parent()
                    .ok_or_else(|| "sync_archive_path has no parent directory".to_string())?;
                let file_name = canon
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "sync_archive_path must have a valid UTF-8 filename".to_string())?
                    .to_string();
                let (gz_bytes, unpacked_bytes) =
                    build_tar_gz_from_files(parent_dir, std::slice::from_ref(&file_name))?;
                (
                    "single_file",
                    gz_bytes,
                    vec![file_name],
                    unpacked_bytes,
                    false,
                )
            };

        let payload_bytes = payload_bytes_vec.len() as u64;
        let (file_count, files, files_truncated) = truncate_manifest_files(all_files);
        let manifest = WorkspaceSyncManifest {
            mode: mode_str.into(),
            dry_run,
            source_path: Some(canon.to_string_lossy().into_owned()),
            git_branch: None,
            git_commit: None,
            includes_git_dir,
            includes_untracked: false,
            file_count,
            total_bytes,
            payload_bytes,
            files,
            files_truncated,
        };
        let archive_b64 = if dry_run {
            None
        } else {
            Some(BASE64_STD.encode(&payload_bytes_vec))
        };
        return Ok(Some(PreparedWorkspaceSync {
            manifest,
            patch_text: None,
            archive_b64,
        }));
    }

    // 2. Clean git commit export (`sync_commit`) via `git archive --format=tar.gz <commit>`
    if let Some(raw_commit) = req
        .sync_commit
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let commit_ref = validate_git_commit_ref(raw_commit)?;
        let ws = resolve_effective_workspace_dir(
            state,
            req.requester_entity_id.as_deref(),
            req.project_id.as_deref(),
        )
        .ok_or_else(|| {
            "cannot resolve project/session workspace directory for sync_commit".to_string()
        })?;
        let rev_out = Command::new("git")
            .args(["rev-parse", "--verify", &format!("{commit_ref}^{{commit}}")])
            .current_dir(&ws)
            .output()
            .await
            .map_err(|e| format!("git rev-parse failed: {e}"))?;
        if !rev_out.status.success() {
            return Err(format!(
                "sync_commit '{}' could not be resolved: {}",
                commit_ref,
                String::from_utf8_lossy(&rev_out.stderr).trim()
            ));
        }
        let resolved_sha = String::from_utf8_lossy(&rev_out.stdout).trim().to_string();
        let (git_branch, _) = probe_git_branch_and_commit(&ws).await;

        let arch_out = Command::new("git")
            .args(["archive", "--format=tar.gz", &resolved_sha])
            .current_dir(&ws)
            .output()
            .await
            .map_err(|e| format!("git archive failed: {e}"))?;
        if !arch_out.status.success() {
            return Err(format!(
                "git archive failed for '{resolved_sha}': {}",
                String::from_utf8_lossy(&arch_out.stderr).trim()
            ));
        }
        if arch_out.stdout.len() > MAX_WORKSPACE_ARCHIVE_BYTES {
            return Err(format!(
                "git archive for '{resolved_sha}' ({} MiB) exceeds {} MiB transfer limit",
                arch_out.stdout.len() / (1024 * 1024),
                MAX_WORKSPACE_ARCHIVE_BYTES / (1024 * 1024)
            ));
        }
        let (all_files, total_bytes, includes_git_dir) =
            inspect_or_extract_tar_bytes(&arch_out.stdout, None, MAX_WORKSPACE_UNPACK_BYTES)?;
        let payload_bytes = arch_out.stdout.len() as u64;
        let (file_count, files, files_truncated) = truncate_manifest_files(all_files);
        let manifest = WorkspaceSyncManifest {
            mode: "git_commit".into(),
            dry_run,
            source_path: Some(ws.to_string_lossy().into_owned()),
            git_branch,
            git_commit: Some(resolved_sha),
            includes_git_dir,
            includes_untracked: false,
            file_count,
            total_bytes,
            payload_bytes,
            files,
            files_truncated,
        };
        let archive_b64 = if dry_run {
            None
        } else {
            Some(BASE64_STD.encode(&arch_out.stdout))
        };
        return Ok(Some(PreparedWorkspaceSync {
            manifest,
            patch_text: None,
            archive_b64,
        }));
    }

    // 3. `sync_workspace` mode (`none`, `git_patch`, `archive`)
    match req.sync_workspace {
        ComputeWorkspaceSyncMode::None => {
            if dry_run {
                return Ok(Some(PreparedWorkspaceSync {
                    manifest: WorkspaceSyncManifest {
                        mode: "none".into(),
                        dry_run: true,
                        source_path: resolve_effective_workspace_dir(
                            state,
                            req.requester_entity_id.as_deref(),
                            req.project_id.as_deref(),
                        )
                        .map(|p| p.to_string_lossy().into_owned()),
                        git_branch: None,
                        git_commit: None,
                        includes_git_dir: false,
                        includes_untracked: false,
                        file_count: 0,
                        total_bytes: 0,
                        payload_bytes: 0,
                        files: Vec::new(),
                        files_truncated: false,
                    },
                    patch_text: None,
                    archive_b64: None,
                }));
            }
            Ok(None)
        }
        ComputeWorkspaceSyncMode::GitPatch => {
            let ws = resolve_effective_workspace_dir(
                state,
                req.requester_entity_id.as_deref(),
                req.project_id.as_deref(),
            )
            .ok_or_else(|| {
                "cannot resolve project/session workspace directory for sync_workspace='git_patch'"
                    .to_string()
            })?;
            let (git_branch, git_commit) = probe_git_branch_and_commit(&ws).await;
            let patch = export_project_git_patch(&ws).await?;
            let names_out = Command::new("git")
                .args(["diff", "--name-only", "HEAD"])
                .current_dir(&ws)
                .output()
                .await
                .ok()
                .filter(|o| o.status.success())
                .map(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .lines()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let payload_bytes = patch.len() as u64;
            let (file_count, files, files_truncated) = truncate_manifest_files(names_out);
            let manifest = WorkspaceSyncManifest {
                mode: "git_patch".into(),
                dry_run,
                source_path: Some(ws.to_string_lossy().into_owned()),
                git_branch,
                git_commit,
                includes_git_dir: false,
                includes_untracked: false,
                file_count,
                total_bytes: payload_bytes,
                payload_bytes,
                files,
                files_truncated,
            };
            Ok(Some(PreparedWorkspaceSync {
                manifest,
                patch_text: if dry_run { None } else { Some(patch) },
                archive_b64: None,
            }))
        }
        ComputeWorkspaceSyncMode::Archive => {
            let ws = resolve_effective_workspace_dir(
                state,
                req.requester_entity_id.as_deref(),
                req.project_id.as_deref(),
            )
            .ok_or_else(|| {
                "cannot resolve project/session workspace directory for sync_workspace='archive'"
                    .to_string()
            })?;
            let (git_branch, git_commit) = probe_git_branch_and_commit(&ws).await;
            let git_files_out = Command::new("git")
                .args(["ls-files", "--cached", "--others", "--exclude-standard"])
                .current_dir(&ws)
                .output()
                .await
                .ok()
                .filter(|o| o.status.success());
            let mut rel_files: Vec<String> = if let Some(out) = git_files_out {
                String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect()
            } else {
                collect_workspace_files_filtered(&ws)
            };
            rel_files.retain(|f| {
                let norm = f.replace('\\', "/");
                !(norm == ".git"
                    || norm.starts_with(".git/")
                    || norm.starts_with("target/")
                    || norm.starts_with("node_modules/")
                    || norm.starts_with(".metrodeck/"))
            });
            rel_files.sort();
            rel_files.dedup();
            let (gz_bytes, total_bytes) = build_tar_gz_from_files(&ws, &rel_files)?;
            let payload_bytes = gz_bytes.len() as u64;
            let (file_count, files, files_truncated) = truncate_manifest_files(rel_files);
            let manifest = WorkspaceSyncManifest {
                mode: "archive".into(),
                dry_run,
                source_path: Some(ws.to_string_lossy().into_owned()),
                git_branch,
                git_commit,
                includes_git_dir: false,
                includes_untracked: true,
                file_count,
                total_bytes,
                payload_bytes,
                files,
                files_truncated,
            };
            let archive_b64 = if dry_run {
                None
            } else {
                Some(BASE64_STD.encode(&gz_bytes))
            };
            Ok(Some(PreparedWorkspaceSync {
                manifest,
                patch_text: None,
                archive_b64,
            }))
        }
    }
}

/// Enforce Operator Fleet authorization, target host policy, and kill switch BEFORE running
/// `preview_workspace_sync` on behalf of an agent (e.g. `operator_fleet_run(sync_dry_run=true)`).
pub fn authorize_workspace_sync_preview(
    state: &AppState,
    req: &ComputeExecRequest,
) -> Result<(), (StatusCode, String)> {
    let infra_id = validate_infra_id(&req.infra_id)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?
        .to_string();
    let (infra_name, policy) = if infra_id == "local-pc" {
        let cfg = get_local_infra_config(state);
        ("Local Host (This Machine)".to_string(), cfg.compute_policy)
    } else {
        let spec = state.store.get_managed_infra(&infra_id).map_err(|_| {
            (
                StatusCode::NOT_FOUND,
                format!("compute host '{infra_id}' not found"),
            )
        })?;
        (spec.name, spec.compute_policy)
    };
    let (accepting, avail_reason) = policy.availability();
    if !accepting {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            format!("host_paused_or_cut_off: '{infra_name}' is not accepting compute jobs ({avail_reason})"),
        ));
    }
    match req.access_tier {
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
                        "host '{infra_name}' has Direct SSH elevation disabled (allow_direct_ssh=false)"
                    ),
                ));
            }
        }
        ComputeAccessTier::Catalog | ComputeAccessTier::ContainerEngineSetup => {
            return Err((
                StatusCode::BAD_REQUEST,
                "access_tier for compute execution must be 'isolated_build' or 'direct_ssh'".into(),
            ));
        }
    }
    let dec = check_compute_authorization(
        state,
        req.requester_entity_id.as_deref(),
        req.project_id.as_deref(),
        req.access_tier,
        Some(&infra_id),
    );
    if dec.effect != PolicyEffect::Allow {
        return Err((
            StatusCode::FORBIDDEN,
            format!(
                "permission_required: {} — call operator_fleet_request_access(access_tier='{}', infra_id='{}', reason='...') to request operator approval",
                dec.reason,
                req.access_tier.as_str(),
                infra_id
            ),
        ));
    }
    Ok(())
}

/// Preview exactly what files/bytes would be sent for a workspace sync without executing any job.
pub async fn preview_workspace_sync(
    state: &AppState,
    req: &ComputeExecRequest,
) -> Result<WorkspaceSyncManifest, String> {
    let prepared = prepare_workspace_sync(state, req, true).await?;
    Ok(prepared
        .map(|p| p.manifest)
        .unwrap_or(WorkspaceSyncManifest {
            mode: "none".into(),
            dry_run: true,
            source_path: None,
            git_branch: None,
            git_commit: None,
            includes_git_dir: false,
            includes_untracked: false,
            file_count: 0,
            total_bytes: 0,
            payload_bytes: 0,
            files: Vec::new(),
            files_truncated: false,
        }))
}

fn strip_windows_verbatim_prefix(path: &Path) -> String {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s.into_owned()
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn escape_sbpl_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' | '\r' | '\0' => {}
            c => out.push(c),
        }
    }
    out
}

/// Home-relative folders a job must never read or write: the owner's documents, shell/launcher
/// persistence directories, and places command-line tools keep sign-ins and keys.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const SANDBOX_SECRET_HOME_DIRS: &[&str] = &[
    "Desktop",
    "Documents",
    "Downloads",
    ".ssh",
    ".aws",
    ".azure",
    ".gnupg",
    ".kube",
    ".docker",
    ".claude",
    ".codex",
    ".gemini",
    ".local/bin",
    ".password-store",
    ".config/gh",
    ".config/glab-cli",
    ".config/gcloud",
    "Library/Application Support",
    "Library/LaunchAgents",
    "Library/Keychains",
    "Library/Cookies",
    "Library/Mail",
    "Library/Messages",
];

/// Home-relative files a job must never read or write (credentials & shell startup profiles).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const SANDBOX_SECRET_HOME_FILES: &[&str] = &[
    ".claude.json",
    ".netrc",
    ".git-credentials",
    ".npmrc",
    ".pypirc",
    ".zshrc",
    ".zprofile",
    ".zshenv",
    ".bashrc",
    ".bash_profile",
    ".profile",
    ".cargo/credentials",
    ".cargo/credentials.toml",
];

/// The daemon's own folders a job must not see: its database, credentials, agents' workspaces,
/// and the compute area (plus `compute_root/env`) that holds other jobs' folders & env files.
/// A folder that is (or holds) the owner's home or the whole disk is left out: hiding it would
/// hide the job's toolchains too.
pub(crate) fn sandbox_hidden_daemon_dirs(
    state: &AppState,
    real_home: Option<&Path>,
) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let compute_root = local_compute_root_dir(state);
    let candidates = [
        state.config.db_path.parent().map(Path::to_path_buf),
        Some(state.config.credentials_dir.clone()),
        Some(state.config.workspaces_dir.clone()),
        Some(compute_root.clone()),
        Some(compute_root.join("env")),
    ];
    for dir in candidates.into_iter().flatten() {
        if !dir.is_absolute() || dir.parent().is_none() {
            continue;
        }
        if real_home.is_some_and(|h| h.starts_with(&dir)) {
            continue;
        }
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

/// Build a hardened macOS Seatbelt (`sandbox-exec`) profile for `sandbox_dir`.
/// Denies ALL filesystem writes globally by default, re-allowing writes ONLY to `sandbox_dir`,
/// optional `cache_volume_dir`, a job-scoped `/private/tmp/<job>` subdir, and standard device
/// sinks (`/dev/null`, `/dev/tty`, `/dev/zero`). System toolchains (`/usr`, `/System`,
/// `/Library/Frameworks`, `/opt/homebrew`, `/usr/local`) stay readable so compilers/builds work,
/// while MetroDeck state/credentials/other jobs (`hidden_dirs`) and sensitive owner directories
/// and files are explicitly denied for both reads and writes.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn build_macos_seatbelt_profile(
    sandbox_dir: &Path,
    cache_volume_dir: Option<&Path>,
    real_home: Option<&Path>,
    hidden_dirs: &[PathBuf],
) -> String {
    let mut sbpl = String::from("(version 1)\n(allow default)\n(deny file-write*)\n");
    sbpl.push_str(
        "(allow file-write* (literal \"/dev/null\") (literal \"/dev/tty\") (literal \"/dev/zero\"))\n",
    );
    let esc = |p: &Path| escape_sbpl_string(&p.to_string_lossy());
    // Seatbelt matches the real path a program opens, so a rule written through a symlink
    // (macOS's /var and /tmp are links into /private) would never match anything.
    let real = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let real_home = real_home.map(real);
    let real_home = real_home.as_deref();
    let hidden_dirs: Vec<PathBuf> = hidden_dirs.iter().map(|d| real(d)).collect();
    let sandbox_dir = real(sandbox_dir);
    let sandbox_dir = sandbox_dir.as_path();
    let cache_volume_dir = cache_volume_dir.map(real);
    let cache_volume_dir = cache_volume_dir.as_deref();
    if let Some(home) = real_home {
        for rel in SANDBOX_SECRET_HOME_DIRS {
            sbpl.push_str(&format!(
                "(deny file-read* file-write* (subpath \"{}\"))\n",
                esc(&home.join(rel))
            ));
        }
        for rel in SANDBOX_SECRET_HOME_FILES {
            sbpl.push_str(&format!(
                "(deny file-read* file-write* (literal \"{}\"))\n",
                esc(&home.join(rel))
            ));
        }
    }
    for dir in &hidden_dirs {
        sbpl.push_str(&format!(
            "(deny file-read* file-write* (subpath \"{}\"))\n",
            esc(dir)
        ));
    }
    sbpl.push_str(&format!(
        "(allow file-read* file-write* (subpath \"{}\"))\n",
        esc(sandbox_dir)
    ));
    if let Some(job_leaf) = sandbox_dir
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        })
    {
        sbpl.push_str(&format!(
            "(allow file-read* file-write* (subpath \"{}\"))\n",
            esc(Path::new("/private/tmp").join(job_leaf).as_path())
        ));
        sbpl.push_str(&format!(
            "(allow file-read* file-write* (subpath \"{}\"))\n",
            esc(Path::new("/tmp").join(job_leaf).as_path())
        ));
    }
    if let Some(cache) = cache_volume_dir {
        sbpl.push_str(&format!(
            "(allow file-read* file-write* (subpath \"{}\"))\n",
            esc(cache)
        ));
    }
    // Allow `/bin/ps` and `proc_pidinfo` to inspect processes strictly inside this job's own
    // sandbox (e.g. measuring memory/CPU of test child processes) without exposing other host PIDs.
    sbpl.push_str(
        "(deny process-info*)\n\
(allow process-info-listpids (target same-sandbox))\n\
(allow process-info-pidinfo (target same-sandbox))\n\
(allow process-info-pidfdinfo (target same-sandbox))\n\
(allow process-info-pidfileportinfo (target same-sandbox))\n\
(allow process-info-rusage (target same-sandbox))\n\
(allow process-info-setcontrol (target same-sandbox))\n\
(allow sysctl-read)\n",
    );
    sbpl
}

/// `bwrap` arguments that hide what a Linux job must not see, given `--ro-bind / /` already:
/// ALWAYS masks `$HOME` behind an empty `--tmpfs` FIRST (even when `sandbox_dir` lives inside
/// `$HOME` — `sandbox_dir` and `cache_volume_dir` are subsequently mounted back in with
/// `--dir`/`--bind`), and explicitly masks daemon data/credentials/compute-env folders (`hidden_dirs`)
/// with `--tmpfs`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn bwrap_hide_args(
    _sandbox_dir: &Path,
    real_home: Option<&Path>,
    hidden_dirs: &[PathBuf],
    exists: impl Fn(&Path) -> Option<bool>,
) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = Vec::new();
    let mut mounted: Vec<PathBuf> = Vec::new();
    let mut push_tmpfs = |p: &Path| {
        if !mounted.iter().any(|m| m == p) {
            args.push("--tmpfs".into());
            args.push(p.as_os_str().to_os_string());
            mounted.push(p.to_path_buf());
        }
    };
    if let Some(home) = real_home {
        if exists(home) == Some(true) {
            push_tmpfs(home);
        }
    }
    for dir in hidden_dirs {
        if exists(dir) == Some(true) {
            push_tmpfs(dir);
        }
    }
    args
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

#[cfg(target_os = "linux")]
fn collect_linux_descendant_pids(root_pid: u32) -> Vec<u32> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut children_by_ppid: HashMap<u32, Vec<u32>> = HashMap::new();
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(raw) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some(rparen) = raw.rfind(')') else {
            continue;
        };
        let fields: Vec<&str> = raw[rparen + 1..].split_whitespace().collect();
        if let Some(ppid) = fields.get(1).and_then(|v| v.parse::<u32>().ok()) {
            children_by_ppid.entry(ppid).or_default().push(pid);
        }
    }
    let own = std::process::id();
    let mut out = Vec::new();
    let mut queue = VecDeque::new();
    let mut seen = std::collections::HashSet::new();
    seen.insert(root_pid);
    queue.push_back(root_pid);
    while let Some(cur) = queue.pop_front() {
        if let Some(kids) = children_by_ppid.get(&cur) {
            for &kid in kids {
                if kid > 1 && kid != own && seen.insert(kid) {
                    out.push(kid);
                    queue.push_back(kid);
                }
            }
        }
    }
    out
}

fn kill_process_group(pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(p) = pid {
        if p <= 1 || p == std::process::id() {
            return;
        }
        // On Linux, also sweep all `/proc` descendants (including children that called `setsid()`
        // to escape the original process group) alongside signaling `-pgid`.
        #[cfg(target_os = "linux")]
        let descendants = collect_linux_descendant_pids(p);
        #[cfg(target_os = "linux")]
        let should_signal_pgid = {
            let pgid_of = |target_pid: u32| -> Option<u32> {
                let raw = std::fs::read_to_string(format!("/proc/{target_pid}/stat")).ok()?;
                let rparen = raw.rfind(')')?;
                let fields: Vec<&str> = raw[rparen + 1..].split_whitespace().collect();
                // fields[0]=state, fields[1]=ppid, fields[2]=pgrp
                fields.get(2)?.parse::<u32>().ok()
            };
            let own_pgid = pgid_of(std::process::id());
            let target_pgid = pgid_of(p);
            target_pgid == Some(p) && target_pgid != own_pgid
        };
        #[cfg(not(target_os = "linux"))]
        let should_signal_pgid = true;

        if should_signal_pgid {
            // Always resume any SIGSTOP-throttled processes right before SIGKILL so no child lingers stopped.
            let _ = std::process::Command::new("kill")
                .args(["-s", "CONT", "--", &format!("-{p}")])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = std::process::Command::new("kill")
                .args(["-s", "KILL", "--", &format!("-{p}")])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        #[cfg(target_os = "linux")]
        for dpid in descendants {
            unsafe {
                let _ = libc::kill(dpid as libc::pid_t, libc::SIGCONT);
                let _ = libc::kill(dpid as libc::pid_t, libc::SIGKILL);
            }
        }
    }
    #[cfg(windows)]
    if let Some(p) = pid {
        if p > 0 && p != std::process::id() {
            let _ = std::process::Command::new("taskkill")
                .args(["/F", "/T", "/PID", &p.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
    #[cfg(not(any(unix, windows)))]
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

#[derive(Debug, Clone)]
pub(crate) struct ContainerCleanupSpec {
    pub runtime: String,
    pub docker_host: Option<String>,
    pub container_name: String,
}

#[derive(Debug, Clone)]
pub(crate) struct SandboxResourceLimits {
    pub max_cpus: f64,
    pub max_memory_mb: u64,
    pub max_disk_mb: u64,
    pub sandbox_dir: PathBuf,
    /// Optional mounted persistent cache volume directory counted alongside `sandbox_dir`
    /// in the periodic disk-usage watchdog so `/cache` cannot bypass `max_disk_mb`.
    pub cache_volume_dir: Option<PathBuf>,
    pub max_cache_mb: Option<u64>,
    /// True for `sandbox_dir` (enforce CPU/RAM via Unix process-group watchdog), false for
    /// `container` (where cgroups enforce CPU/RAM and this watchdog enforces workspace+cache disk).
    pub enforce_cpu_mem: bool,
    pub container_cleanup: Option<ContainerCleanupSpec>,
    /// The job these limits belong to; after the job ends, anything it left running is stopped.
    pub job_id: String,
}

fn cleanup_container_best_effort(spec: &ContainerCleanupSpec) {
    let mut cmd = if let Some((wsl_distro, wsl_engine, as_root)) =
        parse_wsl_container_runtime(&spec.runtime)
    {
        let wsl_bin =
            crate::interop::resolve_wsl_exe().unwrap_or_else(|| PathBuf::from("wsl.exe"));
        let mut c = std::process::Command::new(wsl_bin);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000);
        }
        c.args(["-d", wsl_distro]);
        if as_root {
            c.args(["-u", "root"]);
        }
        c.args([
            "--",
            "env",
            "-u",
            "DOCKER_CONTEXT",
            "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        ]);
        if let Some(ref dh) = spec.docker_host {
            c.arg(format!("DOCKER_HOST={dh}"));
        }
        c.arg(wsl_engine);
        c
    } else {
        let bin = resolve_host_binary(&spec.runtime)
            .unwrap_or_else(|| PathBuf::from(&spec.runtime));
        let mut c = std::process::Command::new(bin);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000);
        }
        if let Some(ref dh) = spec.docker_host {
            c.env("DOCKER_HOST", dh);
        }
        c
    };
    let _ = cmd
        .args(["rm", "-f", &spec.container_name])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Parse `ps` cumulative CPU time strings (`SS`, `MM:SS`, `MM:SS.cc`, `HH:MM:SS`, `D-HH:MM:SS`)
/// into total CPU seconds.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) fn parse_ps_cputime_secs(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let (days, rest) = match s.split_once('-') {
        Some((d, r)) => (d.trim().parse::<f64>().ok()?, r),
        None => (0.0, s),
    };
    let parts: Vec<&str> = rest.split(':').collect();
    let secs = match parts.len() {
        1 => parts[0].parse::<f64>().ok()?,
        2 => parts[0].parse::<f64>().ok()? * 60.0 + parts[1].parse::<f64>().ok()?,
        3 => {
            parts[0].parse::<f64>().ok()? * 3600.0
                + parts[1].parse::<f64>().ok()? * 60.0
                + parts[2].parse::<f64>().ok()?
        }
        _ => return None,
    };
    Some(days * 86_400.0 + secs)
}

/// Compute how many milliseconds to `SIGSTOP` a Unix process group to hold its average CPU rate
/// within `max_cpus` after burning `delta_cpu_secs` during `delta_wall_secs`.
pub(crate) fn compute_cpu_throttle_pause_ms(
    delta_cpu_secs: f64,
    delta_wall_secs: f64,
    max_cpus: f64,
) -> u64 {
    if !max_cpus.is_finite()
        || max_cpus <= 0.0
        || !delta_cpu_secs.is_finite()
        || !delta_wall_secs.is_finite()
        || delta_wall_secs <= 0.0
    {
        return 0;
    }
    let budget = max_cpus * delta_wall_secs * 1.05;
    if delta_cpu_secs <= budget {
        return 0;
    }
    let needed_total_wall = delta_cpu_secs / max_cpus;
    let pause_secs = (needed_total_wall - delta_wall_secs).clamp(0.05, 0.45);
    (pause_secs * 1000.0).round() as u64
}

/// Sample total resident memory (bytes) and cumulative CPU seconds for every process belonging
/// to Unix process group `pgid`. Uses `/proc` directly on Linux and `ps -o rss=,time= -g <pgid>`
/// on macOS/BSD.
#[cfg(unix)]
fn sample_process_group_usage(pgid: u32) -> Option<(u64, f64)> {
    #[cfg(target_os = "linux")]
    {
        let clk_tck = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64;
        let descendants: std::collections::HashSet<u32> =
            collect_linux_descendant_pids(pgid).into_iter().collect();
        let mut total_rss_bytes: u64 = 0;
        let mut total_cpu_secs: f64 = 0.0;
        let mut found = false;
        let entries = std::fs::read_dir("/proc").ok()?;
        for entry in entries.flatten() {
            let fname = entry.file_name();
            let Some(pid_str) = fname.to_str() else {
                continue;
            };
            let Some(entry_pid) = pid_str.parse::<u32>().ok() else {
                continue;
            };
            let stat_path = entry.path().join("stat");
            let Ok(raw) = std::fs::read_to_string(&stat_path) else {
                continue;
            };
            let Some(rparen) = raw.rfind(')') else {
                continue;
            };
            let fields: Vec<&str> = raw[rparen + 1..].split_whitespace().collect();
            // After `)`: 0=state, 1=ppid, 2=pgrp, ..., 11=utime, 12=stime, ..., 21=rss (pages)
            let pgrp = fields.get(2).and_then(|v| v.parse::<u32>().ok());
            if pgrp != Some(pgid) && !descendants.contains(&entry_pid) {
                continue;
            }
            found = true;
            let utime = fields
                .get(11)
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            let stime = fields
                .get(12)
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            let rss_pages = fields
                .get(21)
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            total_cpu_secs += (utime + stime) as f64 / clk_tck;
            total_rss_bytes = total_rss_bytes.saturating_add(rss_pages.saturating_mul(page_size));
        }
        if found {
            return Some((total_rss_bytes, total_cpu_secs));
        }
        None
    }
    #[cfg(not(target_os = "linux"))]
    {
        let out = std::process::Command::new("ps")
            .args(["-o", "rss=,time=", "-g", &pgid.to_string()])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut total_rss_bytes: u64 = 0;
        let mut total_cpu_secs: f64 = 0.0;
        let mut found = false;
        for line in text.lines() {
            let mut parts = line.split_whitespace();
            let Some(rss_kb) = parts.next().and_then(|s| s.parse::<u64>().ok()) else {
                continue;
            };
            let cpu_secs = parts.next().and_then(parse_ps_cputime_secs).unwrap_or(0.0);
            found = true;
            total_rss_bytes = total_rss_bytes.saturating_add(rss_kb.saturating_mul(1024));
            total_cpu_secs += cpu_secs;
        }
        if found {
            Some((total_rss_bytes, total_cpu_secs))
        } else {
            None
        }
    }
}

#[cfg(unix)]
fn signal_process_group(pgid: u32, sig: i32) {
    if pgid <= 1 || pgid == std::process::id() {
        return;
    }
    unsafe {
        let _ = libc::kill(-(pgid as libc::pid_t), sig);
    }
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

async fn join_output_reader(task: Option<tokio::task::JoinHandle<String>>) -> String {
    let Some(mut task) = task else {
        return String::new();
    };
    match tokio::time::timeout(Duration::from_secs(10), &mut task).await {
        Ok(out) => out.unwrap_or_default(),
        Err(_) => {
            task.abort();
            String::new()
        }
    }
}

async fn spawn_and_watch_command(
    mut cmd: Command,
    timeout: Duration,
    mut cancel_rx: watch::Receiver<Option<(ComputeJobStatus, String)>>,
    stdin_payload: Option<Vec<u8>>,
    sandbox_limits: Option<SandboxResourceLimits>,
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
    let spawned_at = std::time::SystemTime::now();
    let leftover_sweep = sandbox_limits
        .as_ref()
        .filter(|l| l.enforce_cpu_mem)
        .map(|l| (l.job_id.clone(), l.sandbox_dir.clone()));
    let stdout_task = child
        .stdout
        .take()
        .map(|s| tokio::spawn(read_bounded_stream(s)));
    let stderr_task = child
        .stderr
        .take()
        .map(|s| tokio::spawn(read_bounded_stream(s)));

    let container_cleanup = sandbox_limits
        .as_ref()
        .and_then(|l| l.container_cleanup.clone());

    // Check if already cancelled before awaiting (bind outside `if let` so watch::Ref drops before `.await`)
    let pre_cancel = cancel_rx.borrow().clone();
    if let Some((status, reason)) = pre_cancel {
        kill_process_group(pid);
        let _ = child.kill().await;
        let _ = child.wait().await;
        if let Some(ref cc) = container_cleanup {
            let cc_owned = cc.clone();
            let _ = tokio::task::spawn_blocking(move || cleanup_container_best_effort(&cc_owned)).await;
        }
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

    // Platform-independent disk watchdog + optional Unix process-group RSS/CPU watchdog.
    // Runs for BOTH `sandbox_dir` (CPU + RAM + disk on Unix; disk on Windows) AND `container`
    // (enforcing live `/workspace` + `/cache` disk usage against `max_disk_mb` / `max_cache_mb`).
    let (limit_tx, mut limit_rx) = tokio::sync::oneshot::channel::<(String, String)>();
    let watchdog_handle = if let Some(lim) = sandbox_limits {
        Some(tokio::spawn(async move {
            let mem_limit_bytes = lim.max_memory_mb.saturating_mul(1024 * 1024);
            let disk_limit_bytes = lim.max_disk_mb.saturating_mul(1024 * 1024);
            let cache_limit_bytes = lim
                .max_cache_mb
                .map(|mb| mb.saturating_mul(1024 * 1024))
                .unwrap_or(0);
            #[cfg(unix)]
            let mut last_cpu: Option<f64> = None;
            #[cfg(unix)]
            let mut last_wall = tokio::time::Instant::now();
            let mut tick_count: u64 = 0;
            let tick_ms = if lim.enforce_cpu_mem { 200 } else { 1000 };
            let disk_every_n = if lim.enforce_cpu_mem { 8 } else { 1 };
            loop {
                tokio::time::sleep(Duration::from_millis(tick_ms)).await;
                tick_count = tick_count.saturating_add(1);

                #[cfg(unix)]
                if lim.enforce_cpu_mem {
                    if let Some(pgid) = pid {
                        let Some((rss_bytes, cpu_secs)) = sample_process_group_usage(pgid) else {
                            break;
                        };
                        if mem_limit_bytes > 0 && rss_bytes > mem_limit_bytes {
                            let rss_mb = rss_bytes / (1024 * 1024);
                            let _ = limit_tx.send((
                                "memory_limit_exceeded".to_string(),
                                format!(
                                    "compute job exceeded max_memory_mb ({} MiB; observed {} MiB RSS)",
                                    lim.max_memory_mb, rss_mb
                                ),
                            ));
                            return;
                        }
                        let now_wall = tokio::time::Instant::now();
                        let delta_wall = now_wall.duration_since(last_wall).as_secs_f64();
                        if let Some(prev_cpu) = last_cpu {
                            let delta_cpu = (cpu_secs - prev_cpu).max(0.0);
                            let pause_ms =
                                compute_cpu_throttle_pause_ms(delta_cpu, delta_wall, lim.max_cpus);
                            if pause_ms > 0 {
                                signal_process_group(pgid, libc::SIGSTOP);
                                tokio::time::sleep(Duration::from_millis(pause_ms)).await;
                                signal_process_group(pgid, libc::SIGCONT);
                            }
                        }
                        last_cpu = Some(cpu_secs);
                        last_wall = tokio::time::Instant::now();
                    }
                }
                #[cfg(not(unix))]
                {
                    let _ = mem_limit_bytes;
                }

                if tick_count % disk_every_n == 0 {
                    let sbx_bytes = compute_dir_size_bytes(&lim.sandbox_dir);
                    let cache_bytes = lim
                        .cache_volume_dir
                        .as_deref()
                        .map(compute_dir_size_bytes)
                        .unwrap_or(0);
                    if cache_limit_bytes > 0 && cache_bytes > cache_limit_bytes {
                        let used_mb = cache_bytes / (1024 * 1024);
                        let cap_mb = lim.max_cache_mb.unwrap_or(lim.max_disk_mb);
                        let _ = limit_tx.send((
                            "cache_limit_exceeded".to_string(),
                            format!(
                                "compute job build cache exceeded max_cache_mb ({cap_mb} MiB; cache used {used_mb} MiB)"
                            ),
                        ));
                        return;
                    }
                    let total_disk_bytes = sbx_bytes.saturating_add(cache_bytes);
                    if disk_limit_bytes > 0 && total_disk_bytes > disk_limit_bytes {
                        let used_mb = total_disk_bytes / (1024 * 1024);
                        let _ = limit_tx.send((
                            "disk_limit_exceeded".to_string(),
                            format!(
                                "compute job exceeded max_disk_mb ({} MiB; sandbox_dir + cache_volume used {} MiB)",
                                lim.max_disk_mb, used_mb
                            ),
                        ));
                        return;
                    }
                }
            }
        }))
    } else {
        drop(limit_tx);
        None
    };

    let sleep = tokio::time::sleep(timeout);
    tokio::pin!(sleep);

    let (status, exit_code, kill_reason, error, needs_container_cleanup) = tokio::select! {
        res = child.wait() => {
            match res {
                Ok(exit) => {
                    let code = exit.code();
                    if exit.success() {
                        (ComputeJobStatus::Succeeded, code, None, None, false)
                    } else {
                        (ComputeJobStatus::Failed, code, None, None, false)
                    }
                }
                Err(e) => (ComputeJobStatus::Failed, None, None, Some(format!("wait failed: {e}")), true),
            }
        }
        Ok((reason, detail)) = &mut limit_rx => {
            kill_process_group(pid);
            let _ = child.kill().await;
            let _ = child.wait().await;
            (ComputeJobStatus::Failed, None, Some(reason), Some(detail), true)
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
                true,
            )
        }
        _ = cancel_rx.changed() => {
            let cancel_val = cancel_rx.borrow().clone();
            let (st, reason) = cancel_val
                .unwrap_or((ComputeJobStatus::Cancelled, "cancelled".into()));
            kill_process_group(pid);
            let _ = child.kill().await;
            let _ = child.wait().await;
            (st, None, Some(reason), None, true)
        }
    };

    if needs_container_cleanup {
        if let Some(cc) = container_cleanup {
            let _ = tokio::task::spawn_blocking(move || cleanup_container_best_effort(&cc)).await;
        }
    }

    if let Some(h) = watchdog_handle {
        h.abort();
    }
    #[cfg(unix)]
    if let Some(pgid) = pid {
        // Guarantee no stopped descendant lingers if the watchdog was aborted mid-throttle.
        signal_process_group(pgid, libc::SIGCONT);
    }

    // A sandbox job is over when its command is: stop whatever it started in the background,
    // in its process group or not, so nothing keeps running (or keeps its output pipes open).
    if let Some((job_id, sandbox_dir)) = leftover_sweep {
        #[cfg(unix)]
        if let Some(pgid) = pid {
            signal_process_group(pgid, libc::SIGKILL);
        }
        let swept = tokio::task::spawn_blocking(move || {
            crate::compute_cleanup::kill_job_processes(&job_id, &sandbox_dir, spawned_at)
        })
        .await
        .unwrap_or(0);
        if swept > 0 {
            tracing::info!(swept, "stopped programs a compute job left running");
        }
    }

    // Output readers end when every writer is gone. A program that escaped the sweep can hold
    // a pipe open forever, so give up on more output after a short wait instead of hanging.
    let stdout = join_output_reader(stdout_task).await;
    let stderr = join_output_reader(stderr_task).await;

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
    start_compute_job_inner(state, req, operator_bypass, None, None, None, None).await
}

/// Start a compute job with an optional cap on how long a synchronous (`wait: true`) caller waits
/// before receiving the live `ComputeJobRecord` (with `job_id` and `status: "running"`) while the
/// job continues undisturbed in the background. Used by MCP `operator_fleet_run` so long builds
/// never hit a 60s MCP tool-call disconnect.
pub async fn start_compute_job_with_wait_cap(
    state: &AppState,
    req: ComputeExecRequest,
    operator_bypass: bool,
    max_sync_wait: Option<Duration>,
) -> Result<ComputeJobRecord, (StatusCode, String)> {
    start_compute_job_inner(state, req, operator_bypass, None, None, max_sync_wait, None).await
}

/// Choose an open slot from the catalog for an auto-routed job:
/// 1. Only considers machines that are currently accepting jobs AND authorized for `access_tier`.
/// 2. Ranks by machine `job_priority`, `recommendation_score`, long-build offload preference, and
///    lowest slot utilization (`active_jobs / max_concurrent_jobs`).
/// 3. Among tied top-tier machines (same `job_priority`, within 4 score points, same utilization
///    bucket), picks one randomly so concurrent jobs fan out naturally across free PCs.
pub fn pick_best_open_slot_host<'a>(
    catalog: &'a ComputeCatalogResponse,
    access_tier: ComputeAccessTier,
    prefer_long_build: bool,
) -> Option<&'a ComputeCatalogEntry> {
    let candidates: Vec<&ComputeCatalogEntry> = catalog
        .entries
        .iter()
        .filter(|e| e.accepting_jobs && e.authorized_tiers.contains(&access_tier))
        .collect();
    if candidates.is_empty() {
        return None;
    }

    let rank_entry = |e: &ComputeCatalogEntry| -> (i32, i32) {
        let remote_bonus: i32 = if prefer_long_build && !e.is_local { 20 } else { 0 };
        let free_long_bonus: i32 = if prefer_long_build {
            if e.active_long_jobs == 0 {
                15
            } else {
                -15 * (e.active_long_jobs as i32)
            }
        } else {
            0
        };
        let total = (e.job_priority as i32) * 2
            + (e.recommendation_score as i32)
            + remote_bonus
            + free_long_bonus;
        let max_slots = e.max_concurrent_jobs.max(1) as i32;
        let util_pct = ((e.active_jobs as i32) * 100) / max_slots;
        (total, -util_pct)
    };

    let best = candidates
        .iter()
        .copied()
        .max_by_key(|e| (rank_entry(e), e.job_priority))?;
    let (best_score, best_neg_util) = rank_entry(best);

    let tied: Vec<&ComputeCatalogEntry> = candidates
        .into_iter()
        .filter(|e| {
            let (s, neg_u) = rank_entry(e);
            e.job_priority == best.job_priority
                && best_score - s <= 4
                && (best_neg_util - neg_u).abs() <= 10
        })
        .collect();

    if tied.len() <= 1 {
        return Some(best);
    }
    let idx = (uuid::Uuid::new_v4().as_u128() as usize) % tied.len();
    Some(tied[idx])
}

/// Returns true when `catalog` has at least one authorized machine that is enabled (not paused,
/// not cut-off, not draining, not offline) and is only temporarily unavailable because all of its
/// `max_concurrent_jobs` slots are currently full.
fn has_busy_authorized_host(
    catalog: &ComputeCatalogResponse,
    access_tier: ComputeAccessTier,
) -> bool {
    catalog.entries.iter().any(|e| {
        e.authorized_tiers.contains(&access_tier)
            && e.health != HealthState::Offline
            && !e.kill_switch_engaged
            && e.compute_mode != HostComputeMode::Paused
            && e.compute_mode != HostComputeMode::Draining
            && !(e.compute_mode == HostComputeMode::IdleOnly && e.owner_present)
            && e.active_jobs >= e.max_concurrent_jobs
    })
}

/// Submit a compute job with optional auto-routing (`infra_id` omitted or `"auto"`) and automatic
/// FIFO spillover queueing when all eligible authorized machines are temporarily at capacity.
///
/// Queued jobs appear immediately in `GET /api/v1/compute/jobs` (status `queued`), can be rejected
/// anytime via `DELETE /api/v1/compute/jobs/{job_id}`, and wake up the moment a running job ends
/// or the operator raises machine job limits live.
pub async fn submit_auto_or_queued_compute_job(
    state: &AppState,
    mut req: ComputeExecRequest,
    workload_kind: Option<String>,
    toolchain: Option<String>,
    queue_if_busy: bool,
    max_sync_wait: Option<Duration>,
) -> Result<(ComputeJobRecord, bool), (StatusCode, String)> {
    let raw_id = req.infra_id.trim().to_string();
    let is_auto = raw_id.is_empty() || raw_id.eq_ignore_ascii_case("auto");
    let prefer_long = workload_kind
        .as_deref()
        .map(|w| matches!(w.trim().to_ascii_lowercase().as_str(), "long" | "long_build" | "heavy"))
        .unwrap_or(false)
        || req.timeout_secs.unwrap_or(0) >= 180;

    let command_text = req.command.trim().to_string();
    if command_text.is_empty() || command_text.len() > 16_384 {
        return Err((
            StatusCode::BAD_REQUEST,
            "command must be 1..=16384 characters".into(),
        ));
    }

    // 1. Try immediate slot dispatch first.
    let should_queue_target: Option<(String, String)> = if is_auto {
        let cat = build_compute_catalog(
            state,
            &CatalogQueryOptions {
                requester_entity_id: req.requester_entity_id.clone(),
                project_id: req.project_id.clone(),
                toolchain: toolchain.clone(),
                min_memory_mb: req.max_memory_mb,
                workload_kind: workload_kind.clone(),
                include_paused: true,
                operator_mode: false,
            },
        )
        .await;

        if let Some(chosen) = pick_best_open_slot_host(&cat, req.access_tier, prefer_long) {
            req.infra_id = chosen.infra_id.clone();
            match start_compute_job_inner(
                state,
                req.clone(),
                false,
                None,
                None,
                max_sync_wait,
                None,
            )
            .await
            {
                Ok(job) => return Ok((job, false)),
                Err((StatusCode::TOO_MANY_REQUESTS, _)) if queue_if_busy => {
                    Some(("auto".into(), "Any Available Machine (Auto Queue)".into()))
                }
                Err(e) => return Err(e),
            }
        } else if queue_if_busy && has_busy_authorized_host(&cat, req.access_tier) {
            Some(("auto".into(), "Any Available Machine (Auto Queue)".into()))
        } else if let Some(best) = cat
            .recommended_for_long_builds_infra_id
            .as_deref()
            .or(cat.recommended_infra_id.as_deref())
        {
            return Err((
                StatusCode::FORBIDDEN,
                format!(
                    "permission_required: highest-priority available machine '{best}' requires operator approval for '{}' — call operator_fleet_request_access(access_tier='{}', infra_id='{best}', reason='...') first. {}",
                    req.access_tier.as_str(),
                    req.access_tier.as_str(),
                    cat.routing_guidance
                ),
            ));
        } else {
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                format!(
                    "no available Operator Fleet machine is currently accepting jobs for auto-routing. {}",
                    cat.routing_guidance
                ),
            ));
        }
    } else {
        match start_compute_job_inner(
            state,
            req.clone(),
            false,
            None,
            None,
            max_sync_wait,
            None,
        )
        .await
        {
            Ok(job) => return Ok((job, false)),
            Err((StatusCode::TOO_MANY_REQUESTS, _)) if queue_if_busy => {
                let host_name = if raw_id == "local-pc" {
                    "Local Host (This Machine)".to_string()
                } else {
                    state
                        .store
                        .get_managed_infra(&raw_id)
                        .map(|s| s.name)
                        .unwrap_or_else(|_| raw_id.clone())
                };
                Some((raw_id.clone(), host_name))
            }
            Err(e) => return Err(e),
        }
    };

    // 2. All eligible slots are full -> enqueue FIFO and dispatch as soon as a slot opens!
    let (queue_infra_id, queue_infra_name) = should_queue_target.unwrap();
    let job_id = format!("cjob_{}", &crate::short_id::random_hex(12));
    let now = Utc::now();
    let orig_wait = req.wait;
    let effective_timeout_secs = req
        .timeout_secs
        .unwrap_or(DEFAULT_TIMEOUT_SECS)
        .clamp(MIN_TIMEOUT_SECS, MAX_TIMEOUT_SECS);
    let queue_record = ComputeJobRecord {
        job_id: job_id.clone(),
        infra_id: queue_infra_id.clone(),
        infra_name: queue_infra_name.clone(),
        project_id: req.project_id.clone(),
        requester_entity_id: req.requester_entity_id.clone(),
        access_tier: req.access_tier,
        isolation_used: req.isolation,
        command: command_text.clone(),
        workdir: req.workdir.clone(),
        status: ComputeJobStatus::Queued,
        exit_code: None,
        stdout_tail: String::new(),
        stderr_tail: String::new(),
        artifacts_fetched: Vec::new(),
        artifacts_archive_b64: None,
        error: None,
        kill_reason: None,
        created_at: now,
        started_at: None,
        finished_at: None,
        duration_ms: None,
        timeout_secs: Some(effective_timeout_secs),
        effective_cpus: req.max_cpus,
        effective_memory_mb: req.max_memory_mb,
        effective_disk_mb: req.max_disk_mb,
        priority: req.priority,
        cache_volume: req.cache_volume.clone(),
        limits_enforcement: None,
        isolation_details: None,
        sync_manifest: None,
        container_runtime: None,
        host_version: None,
    };
    state.compute.insert_job(queue_record.clone());
    let mut cancel_rx = state.compute.register_queued(
        &job_id,
        if is_auto { None } else { Some(raw_id.clone()) },
        req.requester_entity_id.clone(),
    );

    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<ComputeJobRecord>();
    let st = state.clone();
    let jid_bg = job_id.clone();
    let bg_req = req;
    let bg_workload = workload_kind;
    let bg_toolchain = toolchain;
    let queue_timeout = Duration::from_secs(
        bg_req
            .timeout_secs
            .unwrap_or(DEFAULT_TIMEOUT_SECS)
            .clamp(MIN_TIMEOUT_SECS, MAX_TIMEOUT_SECS),
    );

    let bg_queue_record = queue_record.clone();
    tokio::spawn(async move {
        let deadline = tokio::time::Instant::now() + queue_timeout;
        let finish_queued = |status: ComputeJobStatus, err: Option<String>, kill: Option<String>| {
            st.compute.unregister_queued(&jid_bg);
            let done_at = Utc::now();
            let final_rec = st
                .compute
                .update_job(&jid_bg, |j| {
                    j.status = status;
                    j.error = err.clone();
                    j.kill_reason = kill.clone();
                    j.finished_at = Some(done_at);
                    j.duration_ms = Some((done_at - j.created_at).num_milliseconds().max(0) as u64);
                })
                .unwrap_or_else(|| bg_queue_record.clone());
            st.compute.persist_recent_jobs_to_store(&st);
            final_rec
        };

        loop {
            // Check cancellation first
            if let Some((c_status, c_reason)) = cancel_rx.borrow().clone() {
                let rec = finish_queued(c_status, None, Some(c_reason));
                let _ = done_tx.send(rec);
                return;
            }
            if tokio::time::Instant::now() >= deadline {
                let rec = finish_queued(
                    ComputeJobStatus::TimedOut,
                    Some("timed out waiting in compute queue for an open slot".into()),
                    None,
                );
                let _ = done_tx.send(rec);
                return;
            }

            // Try to claim an open slot
            let candidate_id: Option<String> = if is_auto {
                let cat = build_compute_catalog(
                    &st,
                    &CatalogQueryOptions {
                        requester_entity_id: bg_req.requester_entity_id.clone(),
                        project_id: bg_req.project_id.clone(),
                        toolchain: bg_toolchain.clone(),
                        min_memory_mb: bg_req.max_memory_mb,
                        workload_kind: bg_workload.clone(),
                        include_paused: true,
                        operator_mode: false,
                    },
                )
                .await;
                pick_best_open_slot_host(&cat, bg_req.access_tier, prefer_long)
                    .map(|e| e.infra_id.clone())
            } else {
                Some(raw_id.clone())
            };

            if let Some(chosen_id) = candidate_id {
                let mut dispatch_req = bg_req.clone();
                dispatch_req.infra_id = chosen_id;
                dispatch_req.wait = true;
                match start_compute_job_inner(
                    &st,
                    dispatch_req,
                    false,
                    None,
                    None,
                    None,
                    Some(jid_bg.clone()),
                )
                .await
                {
                    Ok(completed_job) => {
                        st.compute.unregister_queued(&jid_bg);
                        let _ = done_tx.send(completed_job);
                        return;
                    }
                    Err((StatusCode::TOO_MANY_REQUESTS, _)) => {
                        // Still full — keep waiting until notified
                    }
                    Err((StatusCode::SERVICE_UNAVAILABLE, _)) if is_auto => {
                        // Host went away mid-dispatch in auto mode — retry on another available host
                    }
                    Err((_, msg)) => {
                        let st_kind = if msg.contains("host_paused_or_cut_off") {
                            ComputeJobStatus::KilledBySwitch
                        } else {
                            ComputeJobStatus::Failed
                        };
                        let rec = finish_queued(st_kind, Some(msg), None);
                        let _ = done_tx.send(rec);
                        return;
                    }
                }
            }

            let notified = st.compute.slot_notify.notified();
            tokio::select! {
                _ = cancel_rx.changed() => {}
                _ = notified => {}
                _ = tokio::time::sleep(Duration::from_millis(1200)) => {}
            }
        }
    });

    if !orig_wait {
        return Ok((
            state.compute.get_job(&job_id).unwrap_or(queue_record),
            true,
        ));
    }

    let wait_budget = max_sync_wait.unwrap_or(queue_timeout);
    match tokio::time::timeout(wait_budget, done_rx).await {
        Ok(Ok(final_job)) => Ok((final_job, true)),
        _ => Ok((
            state.compute.get_job(&job_id).unwrap_or(queue_record),
            true,
        )),
    }
}

async fn start_compute_job_inner(
    state: &AppState,
    req: ComputeExecRequest,
    operator_bypass: bool,
    verified_delegated: Option<ComputeDelegatedGrant>,
    remote_caller_host_label: Option<String>,
    max_sync_wait: Option<Duration>,
    reuse_job_id: Option<String>,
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

    let target_cores = if is_local {
        Some(state.compute.probe_local_capabilities().cpu_cores as f64)
    } else {
        // Use cached target host CPU core count if known; otherwise allow up to 256 cores on
        // the coordinating daemon so the remote host applies its own exact hardware ceiling
        // (e.g. a 32-core Windows desktop isn't clamped by a 4-core laptop coordinator).
        Some(
            state
                .compute
                .cached_remote_capabilities(&infra_id)
                .map(|c| c.cpu_cores as f64)
                .unwrap_or(256.0),
        )
    };
    let (effective_cpus, effective_memory_mb, effective_disk_mb) =
        validate_job_resource_limits(&req, &policy, target_cores)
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
        ComputeAccessTier::Catalog | ComputeAccessTier::ContainerEngineSetup => {
            return Err((
                StatusCode::BAD_REQUEST,
                "access_tier for compute execution must be 'isolated_build' or 'direct_ssh' (use operator_fleet_container_engine for container_engine_setup)".into(),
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

    if state.compute.is_draining() {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "this machine's MetroDeck daemon is about to restart for an update and is letting \
             running jobs finish first; try again in a few minutes"
                .into(),
        ));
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
            let strict_mode = remote_spec.as_ref().is_some_and(|s| s.strict_mode);
            let explicit_deny = dec.effect == PolicyEffect::Deny && dec.matched_rule_id.is_some();
            let auto_allowed_isolated = req.access_tier == ComputeAccessTier::IsolatedBuild
                && !explicit_deny
                && host_auto_allows_isolated_build(
                    state,
                    &policy,
                    strict_mode,
                    req.requester_entity_id.as_deref(),
                    req.project_id.as_deref(),
                    &infra_id,
                );
            if !auto_allowed_isolated {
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
            }
        } else if let Some(ref rid) = dec.matched_rule_id {
            matched_rule_for_delegation = state
                .store
                .list_permission_rules()
                .ok()
                .and_then(|rules| rules.into_iter().find(|r| r.id == *rid));
        }
    }

    // Resolve concrete isolation mode (SRV-R4-C4: fail closed on unsupported VM mode
    // and reject silent agent isolation downgrades ONLY when a container engine is actively running,
    // unless the operator explicitly approved `sandbox_dir` for this session/host).
    let explicit_sandbox_dir_approved = operator_bypass
        || verified_delegated
            .as_ref()
            .and_then(|g| g.approved_isolation)
            == Some(ComputeIsolationMode::SandboxDir)
        || has_explicit_sandbox_dir_approval(
            state,
            req.requester_entity_id.as_deref(),
            req.project_id.as_deref(),
            &infra_id,
        );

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
                // Only select Container when a container engine is actually running/reachable
                // (or an explicit container_image was requested). Having the `docker` CLI binary
                // installed without a running daemon must NOT lock the host out of `sandbox_dir`.
                if is_local {
                    let container_engine_running = host_has_running_container_engine(state, &infra_id);
                    if container_engine_running || req.container_image.is_some() {
                        ComputeIsolationMode::Container
                    } else {
                        ComputeIsolationMode::SandboxDir
                    }
                } else if req.container_image.is_some() {
                    ComputeIsolationMode::Container
                } else {
                    // For remote hosts, resolve against fresh remote capabilities when uncached
                    // so the initial reply never falsely claims `sandbox_dir` for a job that the
                    // remote host actually executes inside a `container`.
                    let remote_caps = match state.compute.cached_remote_capabilities(&infra_id) {
                        Some(c) => Some(c),
                        None => match remote_spec.as_ref() {
                            Some(spec) => fetch_remote_capabilities_inner(state, spec, false).await,
                            None => None,
                        },
                    };
                    match remote_caps {
                        Some(c) if c.docker_available => ComputeIsolationMode::Container,
                        Some(_) => ComputeIsolationMode::SandboxDir,
                        None if host_has_running_container_engine(state, &infra_id) => {
                            ComputeIsolationMode::Container
                        }
                        None => ComputeIsolationMode::Auto,
                    }
                }
            }
            ComputeIsolationMode::SandboxDir => {
                // Security (SRV-R5-M2): Prevent silent downgrade when a container engine is
                // ACTUALLY running and reachable, unless the operator explicitly approved
                // `sandbox_dir` (e.g. via `operator_fleet_request_access(..., isolation='sandbox_dir')`).
                let container_enforced = host_has_running_container_engine(state, &infra_id);
                if container_enforced && !explicit_sandbox_dir_approved {
                    return Err((
                        StatusCode::FORBIDDEN,
                        "isolation downgrade to 'sandbox_dir' is forbidden on a container-enabled host; use 'container' or 'auto' (or request explicit sandbox_dir approval via operator_fleet_request_access(access_tier='isolated_build', isolation='sandbox_dir', ...))".into(),
                    ));
                }
                ComputeIsolationMode::SandboxDir
            }
            ComputeIsolationMode::Container => {
                if is_local {
                    let local_caps = state.compute.probe_local_capabilities();
                    if !local_caps.docker_available {
                        let msg = if let Some(note) = local_caps.container_engine_note {
                            format!("Docker isn't running on '{}': {note}", local_caps.hostname)
                        } else {
                            format!(
                                "Docker isn't running on '{}': neither docker nor podman is running on this host",
                                local_caps.hostname
                            )
                        };
                        return Err((StatusCode::BAD_REQUEST, msg));
                    }
                } else if let Some(ref spec) = remote_spec {
                    // Check remote container engine availability upfront (refreshing live if the
                    // cache is absent or reports Docker stopped) so callers get an immediate,
                    // honest "Docker isn't running" reply instead of queuing a job that later
                    // exits with code 127.
                    let needs_refresh = state
                        .compute
                        .cached_remote_capabilities(&infra_id)
                        .is_none_or(|c| !c.docker_available);
                    let remote_caps = if needs_refresh {
                        fetch_remote_capabilities_inner(state, spec, true).await
                    } else {
                        state.compute.cached_remote_capabilities(&infra_id)
                    };
                    if let Some(caps) = remote_caps {
                        if !caps.docker_available {
                            let note = caps.container_engine_note.unwrap_or_else(|| {
                                format!(
                                    "start Docker Desktop (or WSL 2 Docker) or call operator_fleet_container_engine(action='setup', infra_id='{infra_id}')"
                                )
                            });
                            return Err((
                                StatusCode::BAD_REQUEST,
                                format!("Docker isn't running on '{infra_name}': {note}"),
                            ));
                        }
                    }
                }
                ComputeIsolationMode::Container
            }
        },
        ComputeAccessTier::Catalog | ComputeAccessTier::ContainerEngineSetup => unreachable!(),
    };

    // Prepare workspace sync payload & transparent manifest upfront (when not already forwarded inline)
    let mut prepared_sync_manifest: Option<WorkspaceSyncManifest> = None;
    let mut prepared_patch: Option<String> = req.workspace_patch.clone();
    let mut prepared_archive_b64: Option<String> = req.workspace_archive_b64.clone();
    if prepared_patch.is_none() && prepared_archive_b64.is_none() {
        if let Some(prep) = prepare_workspace_sync(state, &req, false)
            .await
            .map_err(|e| (StatusCode::BAD_REQUEST, e))?
        {
            prepared_sync_manifest = Some(prep.manifest);
            prepared_patch = prep.patch_text;
            prepared_archive_b64 = prep.archive_b64;
        }
    }

    let job_id = reuse_job_id
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("cjob_{}", &crate::short_id::random_hex(12)));
    let now = Utc::now();

    // Jobs that run here share this machine's combined budget: take this job's share now (it is
    // given back when the job ends) or tell the sender to try again later. A job sent to another
    // machine is fitted into that machine's budget when it arrives there.
    let mut budget_reservation: Option<JobBudgetReservation> = None;
    let (effective_cpus, effective_memory_mb, effective_disk_mb) = if is_local {
        let budget = HostJobBudget::from_policy(
            &policy,
            target_cores.unwrap_or(1.0),
        );
        let ask = JobResourceAsk {
            cpus: effective_cpus,
            memory_mb: effective_memory_mb,
            disk_mb: effective_disk_mb,
            memory_named: req.max_memory_mb.is_some(),
            disk_named: req.max_disk_mb.is_some(),
        };
        match state
            .compute
            .reserve_job_budget(&job_id, &infra_id, &budget, &ask)
        {
            Ok((granted, reservation)) => {
                budget_reservation = Some(reservation);
                granted
            }
            Err(why) => {
                let _ = state.store.append_event(
                    "compute.denied",
                    Some(infra_id.clone()),
                    req.project_id.clone(),
                    json!({
                        "infra_id": infra_id,
                        "reason": why,
                        "access_tier": req.access_tier,
                        "requester": req.requester_entity_id,
                    }),
                );
                return Err((StatusCode::TOO_MANY_REQUESTS, why));
            }
        }
    } else {
        (effective_cpus, effective_memory_mb, effective_disk_mb)
    };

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
                approved_isolation: if isolation_used == ComputeIsolationMode::SandboxDir
                    && explicit_sandbox_dir_approved
                {
                    Some(ComputeIsolationMode::SandboxDir)
                } else {
                    None
                },
                issued_at: now,
                expires_at,
                jti: None,
                proof_expires_at: None,
                request_binding_sha256: None,
                signature: String::new(),
            }
        })
    } else {
        None
    };

    // Security (CMP-R8-H4): Scope remote cache volumes by a verified composite namespace
    // SHA-256 prefix of (tenant, grant.project_id, grant.requester_entity_id) when a delegated
    // grant is present, or per-job isolation when an unbound remote peer runs without a grant,
    // so Project A and Project B never collide in `volumes/infra-peer_owner/<vol>`.
    let cache_volume_scope_override: Option<String> = if remote_caller_host_label.is_some() {
        let tenant = req.requester_entity_id.as_deref().unwrap_or("infra-peer");
        if let Some(ref grant) = verified_delegated {
            let mut canonical = String::from("vol-scope-v1;");
            push_binding_lp(&mut canonical, "tenant", tenant);
            push_binding_lp(
                &mut canonical,
                "project_id",
                grant.project_id.as_deref().unwrap_or(""),
            );
            push_binding_lp(&mut canonical, "requester", &grant.requester_entity_id);
            let digest = ring::digest::digest(&ring::digest::SHA256, canonical.as_bytes());
            let hex = hex_encode_lower(digest.as_ref());
            Some(format!("rem_{}", &hex[..24]))
        } else {
            let mut canonical = String::from("vol-scope-unbound-v1;");
            push_binding_lp(&mut canonical, "tenant", tenant);
            push_binding_lp(&mut canonical, "job_id", &job_id);
            let digest = ring::digest::digest(&ring::digest::SHA256, canonical.as_bytes());
            let hex = hex_encode_lower(digest.as_ref());
            Some(format!("rem_job_{}", &hex[..24]))
        }
    } else {
        None
    };

    let initial_limits_enforcement = Some(describe_limits_enforcement(isolation_used, req.priority));
    if is_local {
        state
            .compute
            .sync_preferred_container_runtime(policy.preferred_container_runtime.as_deref());
    }
    let initial_isolation_details = if is_local {
        let local_caps = state.compute.probe_local_capabilities();
        let os_sbx_allowed = !os_sandbox_disabled_by_env();
        Some(describe_isolation_details(
            isolation_used,
            Some(&local_caps),
            &policy,
            isolation_used == ComputeIsolationMode::SandboxDir
                && os_sbx_allowed
                && local_caps.seatbelt_available,
            isolation_used == ComputeIsolationMode::SandboxDir
                && os_sbx_allowed
                && local_caps.bwrap_available,
        ))
    } else {
        let cached = state.compute.cached_remote_capabilities(&infra_id);
        Some(describe_isolation_details(
            isolation_used,
            cached.as_ref(),
            &policy,
            false,
            false,
        ))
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
        artifacts_archive_b64: None,
        error: None,
        kill_reason: None,
        created_at: now,
        started_at: None,
        finished_at: None,
        duration_ms: None,
        timeout_secs: Some(timeout_secs),
        effective_cpus: Some((effective_cpus * 100.0).round() / 100.0),
        effective_memory_mb: Some(effective_memory_mb),
        effective_disk_mb: Some(effective_disk_mb),
        priority: req.priority,
        cache_volume: validated_cache_volume.clone(),
        limits_enforcement: initial_limits_enforcement,
        isolation_details: initial_isolation_details,
        sync_manifest: prepared_sync_manifest,
        container_runtime: if is_local && isolation_used == ComputeIsolationMode::Container {
            state.compute.probe_local_capabilities().container_runtime
        } else {
            None
        },
        host_version: if is_local {
            Some(env!("CARGO_PKG_VERSION").to_string())
        } else {
            remote_spec.as_ref().and_then(|s| s.version.clone())
        },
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
    req_bg.workspace_patch = prepared_patch;
    req_bg.workspace_archive_b64 = prepared_archive_b64;
    req_bg.delegated_grant = outbound_delegated_grant;
    let handle = tokio::spawn(async move {
        // Held for as long as the job runs; dropping it gives the share back.
        let _budget_reservation = budget_reservation;
        let started = Utc::now();
        state_bg.compute.update_job(&job_id_bg, |j| {
            j.status = ComputeJobStatus::Running;
            j.started_at = Some(started);
        });

        let (outcome, fetched, wire_artifacts_b64) = if is_local {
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
                cache_volume_scope_override.as_deref(),
            )
            .await
        } else if let Some(ref spec) = remote_spec {
            let (out, f) = run_remote_compute_job(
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
            .await;
            (out, f, None)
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
                None,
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
            j.artifacts_archive_b64 = wire_artifacts_b64;
            j.kill_reason = outcome.kill_reason;
            j.error = outcome.error;
            j.finished_at = Some(finished);
            j.duration_ms = Some(duration_ms);
        });
        state_bg.compute.unregister_active(&job_id_bg);
        state_bg.compute.persist_recent_jobs_to_store(&state_bg);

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
        if let Some(wait_cap) = max_sync_wait {
            let _ = tokio::time::timeout(wait_cap, handle).await;
        } else {
            let _ = handle.await;
        }
        let result = state.compute.get_job(&job_id).unwrap_or(record);
        // Strip transient wire-only artifact archive from in-memory cache once handed to caller
        // (remote `/infra/v1/compute/exec` receives it in `result`, coordinator extracts & clears it).
        if result.artifacts_archive_b64.is_some() {
            state.compute.update_job(&job_id, |j| {
                j.artifacts_archive_b64 = None;
            });
        }
        Ok(result)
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

/// Safely expand requested artifact paths (files OR directories) inside `sandbox_dir` into
/// a bounded list of `(relative_path, canonical_path)` regular files, rejecting symlinks and
/// any path escaping `sandbox_dir`.
fn expand_sandbox_artifact_files_safely(
    sandbox_dir: &Path,
    canon_sandbox: &Path,
    validated_artifacts: &[PathBuf],
) -> Vec<(PathBuf, PathBuf)> {
    const MAX_ARTIFACT_FILES: usize = 512;
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    fn walk_dir_safe(
        sandbox_dir: &Path,
        canon_sandbox: &Path,
        rel_dir: &Path,
        out: &mut Vec<(PathBuf, PathBuf)>,
        seen: &mut HashSet<PathBuf>,
        depth: usize,
    ) {
        if depth > 16 || out.len() >= MAX_ARTIFACT_FILES {
            return;
        }
        let abs = sandbox_dir.join(rel_dir);
        let Ok(rd) = std::fs::read_dir(&abs) else {
            return;
        };
        for entry in rd.flatten() {
            if out.len() >= MAX_ARTIFACT_FILES {
                break;
            }
            let name = entry.file_name();
            let child_rel = rel_dir.join(&name);
            if reject_symlinks_on_relative_path(sandbox_dir, &child_rel).is_err() {
                continue;
            }
            let child_abs = sandbox_dir.join(&child_rel);
            let Ok(lmeta) = std::fs::symlink_metadata(&child_abs) else {
                continue;
            };
            if lmeta.file_type().is_symlink() {
                continue;
            }
            let Ok(canon) = std::fs::canonicalize(&child_abs) else {
                continue;
            };
            if !canon.starts_with(canon_sandbox) {
                continue;
            }
            if lmeta.is_dir() {
                walk_dir_safe(sandbox_dir, canon_sandbox, &child_rel, out, seen, depth + 1);
            } else if lmeta.is_file() && seen.insert(child_rel.clone()) {
                out.push((child_rel, canon));
            }
        }
    }

    for rel in validated_artifacts {
        if out.len() >= MAX_ARTIFACT_FILES {
            break;
        }
        if reject_symlinks_on_relative_path(sandbox_dir, rel).is_err() {
            continue;
        }
        let src = sandbox_dir.join(rel);
        let Ok(src_lmeta) = std::fs::symlink_metadata(&src) else {
            continue;
        };
        if src_lmeta.file_type().is_symlink() {
            continue;
        }
        let Ok(canon_src) = std::fs::canonicalize(&src) else {
            continue;
        };
        if !canon_src.starts_with(canon_sandbox) {
            continue;
        }
        if src_lmeta.is_dir() {
            walk_dir_safe(sandbox_dir, canon_sandbox, rel, &mut out, &mut seen, 0);
        } else if src_lmeta.is_file() && seen.insert(rel.clone()) {
            out.push((rel.clone(), canon_src));
        }
    }

    out
}

/// Security (SRV-R4-C2): Safely copy requested artifacts (files or directories) from `sandbox_dir`
/// to `<project_ws>/.metrodeck/artifacts/<job_id>/` rejecting symlinks on every component of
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

    let expanded = expand_sandbox_artifact_files_safely(sandbox_dir, &canon_sandbox, validated_artifacts);
    let mut total_copied: u64 = 0;
    for (rel, _canon_src) in &expanded {
        if total_copied >= MAX_ARTIFACT_TOTAL_BYTES {
            break;
        }
        let src = sandbox_dir.join(rel);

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

/// Pack requested artifacts (files or directories) inside `sandbox_dir` into a bounded base64
/// gzipped tar archive for returning `fetch_artifacts` from a remote Operator Fleet host back
/// to the coordinating daemon without ever touching any local host workspace on the remote peer.
fn pack_sandbox_artifacts_archive_safely(
    sandbox_dir: &Path,
    validated_artifacts: &[PathBuf],
) -> (Vec<String>, Option<String>) {
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::io::{Read as _, Write as _};

    let Ok(canon_sandbox) = std::fs::canonicalize(sandbox_dir) else {
        return (Vec::new(), None);
    };
    let expanded =
        expand_sandbox_artifact_files_safely(sandbox_dir, &canon_sandbox, validated_artifacts);
    if expanded.is_empty() {
        return (Vec::new(), None);
    }

    let mut tar_buf = Vec::new();
    let mut packed_names = Vec::new();
    let mut total_bytes: u64 = 0;

    for (rel, _canon) in &expanded {
        if total_bytes >= MAX_ARTIFACT_TOTAL_BYTES {
            break;
        }
        let src = sandbox_dir.join(rel);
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
        let Ok(meta) = src_file.metadata() else {
            continue;
        };
        let remaining = MAX_ARTIFACT_TOTAL_BYTES.saturating_sub(total_bytes);
        let max_this = MAX_ARTIFACT_FILE_BYTES.min(remaining);
        if !meta.is_file() || meta.len() > max_this {
            continue;
        }
        let mut buf = Vec::with_capacity(meta.len().min(1024 * 1024) as usize);
        if src_file
            .take(max_this.saturating_add(1))
            .read_to_end(&mut buf)
            .is_err()
        {
            continue;
        }
        if (buf.len() as u64) > max_this {
            continue;
        }
        let tar_rel = rel.to_string_lossy().replace('\\', "/");
        if write_ustar_header(&mut tar_buf, &tar_rel, buf.len() as u64, 0o644).is_ok() {
            tar_buf.extend_from_slice(&buf);
            let pad = (512 - (buf.len() % 512)) % 512;
            if pad > 0 {
                tar_buf.extend(std::iter::repeat_n(0u8, pad));
            }
            total_bytes = total_bytes.saturating_add(buf.len() as u64);
            packed_names.push(tar_rel);
        }
    }

    if packed_names.is_empty() {
        return (Vec::new(), None);
    }
    tar_buf.extend(std::iter::repeat_n(0u8, 1024));

    let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
    if enc.write_all(&tar_buf).is_err() {
        return (Vec::new(), None);
    }
    let Ok(gz) = enc.finish() else {
        return (Vec::new(), None);
    };
    if gz.len() > MAX_ARTIFACT_ARCHIVE_BYTES {
        return (Vec::new(), None);
    }
    (packed_names, Some(BASE64_STD.encode(&gz)))
}

/// Safely extract a remote job's `artifacts_archive_b64` into `<dest_root>/<rel_prefix>/`
/// (typically `<project_ws>/.metrodeck/artifacts/<job_id>/`), rejecting symlinks, `..`,
/// absolute paths, and enforcing size caps.
fn extract_remote_artifacts_archive_safely(
    archive_b64: &str,
    dest_root: &Path,
    rel_prefix: &Path,
) -> Vec<String> {
    let Ok(raw) = BASE64_STD.decode(archive_b64.trim()) else {
        return Vec::new();
    };
    if raw.len() > MAX_ARTIFACT_ARCHIVE_BYTES {
        return Vec::new();
    }
    if std::fs::create_dir_all(dest_root).is_err() {
        return Vec::new();
    }
    let Ok(canon_root) = std::fs::canonicalize(dest_root) else {
        return Vec::new();
    };
    if reject_symlinks_on_relative_path(dest_root, rel_prefix).is_err() {
        return Vec::new();
    }
    let Ok(target_dir) = create_dir_all_no_symlinks(dest_root, rel_prefix) else {
        return Vec::new();
    };
    let Ok(canon_target) = std::fs::canonicalize(&target_dir) else {
        return Vec::new();
    };
    if !canon_target.starts_with(&canon_root) {
        return Vec::new();
    }

    let Ok((rel_files, _bytes, _has_git)) =
        inspect_or_extract_tar_bytes(&raw, Some(&target_dir), MAX_ARTIFACT_TOTAL_BYTES)
    else {
        return Vec::new();
    };

    rel_files
        .into_iter()
        .map(|rel| target_dir.join(rel).to_string_lossy().to_string())
        .collect()
}

/// Security (SRV-R6-L2): Derive a daemon-owned `0700` root directory under the daemon's data
/// directory (instead of world-writable `/tmp/mdt-compute*`) for local compute sandboxes and
/// container `--env-file` directories.
pub(crate) fn local_compute_root_dir(state: &AppState) -> PathBuf {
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
    cache_volume_scope_override: Option<&str>,
) -> (ExecOutcome, Vec<String>, Option<String>) {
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
            None,
        );
    }
    let _cleanup = EphemeralDirGuard::new(sandbox_dir.clone());
    // Written down so a daemon that restarts mid-job can stop what the job left running, clean
    // up, and answer for the job instead of forgetting it. Declared after `_cleanup`, so it is
    // dropped first: the marker goes, then the folder.
    crate::compute_cleanup::write_running_marker(
        &compute_root,
        &crate::compute_cleanup::RunningJobMarker {
            job_id: job_id.to_string(),
            sandbox_dir: sandbox_dir.clone(),
            started_at: Utc::now(),
            record: state.compute.get_job(job_id),
        },
    );
    let _marker = RunningMarkerGuard {
        compute_root: compute_root.clone(),
        job_id: job_id.to_string(),
    };

    let effective_cache_limit_mb = policy
        .max_cache_mb
        .map(|cap| cap.min(effective_disk_mb));

    // Optional persistent named cache volume scoped under the daemon's 0700 compute root
    let cache_volume_dir = if let Some(ref vol_name) = req.cache_volume {
        let scope = if let Some(override_scope) = cache_volume_scope_override {
            sanitize_volume_scope(Some(override_scope))
        } else {
            sanitize_volume_scope(
                req.project_id
                    .as_deref()
                    .or(req.requester_entity_id.as_deref()),
            )
        };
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
                None,
            );
        }
        let cache_cap_mb = effective_cache_limit_mb.unwrap_or(effective_disk_mb);
        let max_bytes = cache_cap_mb.saturating_mul(1024 * 1024);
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
                        "cache_volume '{vol_name}' currently uses {} MiB which exceeds cache limit ({cache_cap_mb} MiB); clear the build cache in Machine Policy or raise max_cache_mb",
                        current_bytes / (1024 * 1024)
                    )),
                },
                Vec::new(),
                None,
            );
        }
        Some(vol_dir)
    } else {
        None
    };

    let project_ws = resolve_effective_workspace_dir(
        state,
        req.requester_entity_id.as_deref(),
        req.project_id.as_deref(),
    );

    // Optional workspace archive extraction or git patch into ephemeral sandbox
    if let Some(ref archive_b64) = req.workspace_archive_b64 {
        if !archive_b64.trim().is_empty() {
            if let Err(e) =
                extract_workspace_archive_safely(archive_b64, &sandbox_dir, effective_disk_mb)
            {
                return (
                    ExecOutcome {
                        status: ComputeJobStatus::Failed,
                        exit_code: None,
                        stdout: String::new(),
                        stderr: String::new(),
                        kill_reason: None,
                        error: Some(format!("failed to unpack workspace archive: {e}")),
                    },
                    Vec::new(),
                    None,
                );
            }
        }
    }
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

    let mut local_caps = state.compute.probe_local_capabilities();
    if isolation == ComputeIsolationMode::Container && local_caps.container_runtime.is_none() {
        // Re-probe fresh once in case Docker (or WSL 2 Docker) started after the last 60s probe.
        state.compute.invalidate_local_capabilities_cache();
        local_caps = state.compute.probe_local_capabilities();
    }
    if isolation == ComputeIsolationMode::Container {
        state.compute.update_job(job_id, |j| {
            j.container_runtime = local_caps.container_runtime.clone();
            j.host_version = Some(env!("CARGO_PKG_VERSION").to_string());
        });
    }
    #[allow(unused_mut)]
    let mut used_seatbelt = false;
    #[allow(unused_mut)]
    let mut used_bwrap = false;
    let coop_jobs = (effective_cpus.floor().max(1.0) as u32).to_string();

    let outcome = match isolation {
        ComputeIsolationMode::Container => {
            let image = req
                .container_image
                .as_deref()
                .or(policy.default_container_image.as_deref())
                .unwrap_or(DEFAULT_BUILD_CONTAINER_IMAGE);
            let Some(runtime) = local_caps.container_runtime.as_deref() else {
                let note = local_caps
                    .container_engine_note
                    .as_deref()
                    .unwrap_or("neither native docker/podman nor WSL 2 docker/podman answered");
                return (
                    ExecOutcome {
                        status: ComputeJobStatus::Failed,
                        exit_code: None,
                        stdout: String::new(),
                        stderr: String::new(),
                        kill_reason: None,
                        error: Some(format!(
                            "Docker isn't running on '{}' (MetroDeck v{}): {note}",
                            local_caps.hostname,
                            env!("CARGO_PKG_VERSION")
                        )),
                    },
                    Vec::new(),
                    None,
                );
            };
            // Security (SRV-R4-M1 & SRV-R6-L2): Pass env vars via an ephemeral 0600 `--env-file`
            // inside the daemon-owned 0700 compute root (outside `sandbox_dir` and never in shared `/tmp`).
            let env_parent = compute_root.join("env");
            let env_dir = env_parent.join(job_id);
            let _ = ensure_private_dir_0700(&env_parent)
                .and_then(|_| ensure_private_dir_0700(&env_dir));
            let _env_cleanup = EphemeralDirGuard::new(env_dir.clone());

            let tmpfs_mb = effective_disk_mb.min(2048);
            let cpu_shares = match req.priority {
                ComputeJobPriority::Low => "256",
                ComputeJobPriority::Normal => "1024",
                ComputeJobPriority::High => "2048",
            };
            let mut cmd = if let Some((wsl_distro, wsl_engine, as_root)) =
                parse_wsl_container_runtime(runtime)
            {
                let wsl_bin = crate::interop::resolve_wsl_exe()
                    .unwrap_or_else(|| PathBuf::from("wsl.exe"));
                let mut c = Command::new(&wsl_bin);
                #[cfg(target_os = "windows")]
                {
                    c.creation_flags(0x0800_0000);
                }
                c.args(["-d", wsl_distro]);
                if as_root {
                    c.args(["-u", "root"]);
                }
                // Force Linux-native PATH and clear DOCKER_CONTEXT so Windows Docker Desktop
                // shims or stale `desktop-linux` contexts inside WSL never intercept `docker run`.
                c.args([
                    "--",
                    "env",
                    "-u",
                    "DOCKER_CONTEXT",
                    "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
                ]);
                if let Some(ref docker_host) = local_caps.container_docker_host {
                    c.arg(format!("DOCKER_HOST={docker_host}"));
                }
                c.arg(wsl_engine);
                c
            } else {
                let runtime_bin = resolve_host_binary(runtime)
                    .unwrap_or_else(|| PathBuf::from(runtime));
                let mut c = Command::new(&runtime_bin);
                #[cfg(target_os = "windows")]
                {
                    c.creation_flags(0x0800_0000);
                }
                if let Some(ref docker_host) = local_caps.container_docker_host {
                    c.env("DOCKER_HOST", docker_host);
                }
                c
            };
            let container_name = format!(
                "mdt-job-{}",
                job_id
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                    .take(40)
                    .collect::<String>()
            );
            cmd.args([
                "run",
                "--rm",
                "--name",
                &container_name,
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
            cmd.arg(format!("--cpu-shares={cpu_shares}"));
            cmd.arg("--tmpfs")
                .arg(format!("/tmp:rw,nosuid,size={tmpfs_mb}m"));
            let host_workspace_mount = format_container_host_path_for_runtime(&sandbox_dir, runtime);
            cmd.arg("-v")
                .arg(format!("{host_workspace_mount}:/workspace"))
                .arg("-w")
                .arg("/workspace");
            if let Some(ref vol_dir) = cache_volume_dir {
                let host_cache_mount = format_container_host_path_for_runtime(vol_dir, runtime);
                cmd.arg("-v")
                    .arg(format!("{host_cache_mount}:/cache"));
            }
            let mut merged_env = safe_env.clone();
            merged_env.entry("HOME".into()).or_insert_with(|| "/workspace".into());
            merged_env
                .entry("CARGO_BUILD_JOBS".into())
                .or_insert_with(|| coop_jobs.clone());
            merged_env
                .entry("RAYON_NUM_THREADS".into())
                .or_insert_with(|| coop_jobs.clone());
            merged_env
                .entry("CMAKE_BUILD_PARALLEL_LEVEL".into())
                .or_insert_with(|| coop_jobs.clone());
            merged_env
                .entry("OMP_NUM_THREADS".into())
                .or_insert_with(|| coop_jobs.clone());
            merged_env.insert(
                "METRODECK_MAX_DISK_MB".into(),
                effective_disk_mb.to_string(),
            );
            merged_env.insert(
                "METRODECK_JOB_PRIORITY".into(),
                req.priority.as_str().to_string(),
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
                    let env_file_arg =
                        format_container_host_path_for_runtime(&env_file_path, runtime);
                    cmd.arg("--env-file").arg(env_file_arg);
                }
            }
            cmd.arg(image).args(["sh", "-lc", &req.command]);
            let container_out = spawn_and_watch_command(
                cmd,
                timeout,
                cancel_rx,
                None,
                Some(SandboxResourceLimits {
                    max_cpus: effective_cpus,
                    max_memory_mb: effective_memory_mb,
                    max_disk_mb: effective_disk_mb,
                    sandbox_dir: sandbox_dir.clone(),
                    cache_volume_dir: cache_volume_dir.clone(),
                    max_cache_mb: effective_cache_limit_mb,
                    enforce_cpu_mem: false,
                    container_cleanup: Some(ContainerCleanupSpec {
                        runtime: runtime.to_string(),
                        docker_host: local_caps.container_docker_host.clone(),
                        container_name,
                    }),
                    job_id: job_id.to_string(),
                }),
            )
            .await;
            if req.cleanup_image {
                if let Some(explicit_image) = req.container_image.as_deref() {
                    let _ = run_container_runtime_subcommand(
                        runtime,
                        local_caps.container_docker_host.as_deref(),
                        &["image", "rm", explicit_image],
                        Duration::from_secs(30),
                    )
                    .await;
                }
            }
            container_out
        }
        ComputeIsolationMode::SandboxDir => {
            let os_sbx_allowed = !os_sandbox_disabled_by_env();
            let real_home = std::env::var_os("HOME").map(PathBuf::from);
            #[allow(unused_mut)]
            let mut seatbelt_profile_guard: Option<EphemeralFileGuard> = None;

            #[cfg(target_os = "macos")]
            let mut cmd = if os_sbx_allowed && local_caps.seatbelt_available {
                let sbpl = build_macos_seatbelt_profile(
                    &sandbox_dir,
                    cache_volume_dir.as_deref(),
                    real_home.as_deref(),
                    &sandbox_hidden_daemon_dirs(state, real_home.as_deref()),
                );
                let sbpl_parent = compute_root.join("seatbelt");
                let _ = ensure_private_dir_0700(&sbpl_parent);
                let sbpl_path = sbpl_parent.join(format!("{job_id}.sb"));
                if crate::net_security::write_secret_file_atomic(&sbpl_path, sbpl.as_bytes())
                    .is_ok()
                {
                    used_seatbelt = true;
                    seatbelt_profile_guard = Some(EphemeralFileGuard::new(Some(sbpl_path.clone())));
                    let mut c = Command::new("/usr/bin/sandbox-exec");
                    c.arg("-f")
                        .arg(&sbpl_path)
                        .arg("sh")
                        .args(["-lc", &req.command]);
                    c
                } else {
                    let mut c = Command::new("sh");
                    c.args(["-lc", &req.command]);
                    c
                }
            } else {
                let mut c = Command::new("sh");
                c.args(["-lc", &req.command]);
                c
            };

            #[cfg(target_os = "linux")]
            let mut cmd = if os_sbx_allowed && local_caps.bwrap_available {
                used_bwrap = true;
                let mut c = Command::new("bwrap");
                c.args(["--die-with-parent", "--unshare-pid"]);
                if run_short_probe_command(
                    "bwrap",
                    &[
                        "--unshare-pid",
                        "--unshare-ipc",
                        "--unshare-uts",
                        "--proc",
                        "/proc",
                        "--ro-bind",
                        "/",
                        "/",
                        "--",
                        "true",
                    ],
                    Duration::from_millis(800),
                ) {
                    c.args(["--unshare-ipc", "--unshare-uts"]);
                }
                c.args(["--ro-bind", "/", "/"]);
                // ALWAYS mount `--tmpfs $HOME` FIRST (even when sandbox_dir lives inside $HOME)
                // and explicitly mask daemon data, credentials, and compute_root/env dirs behind
                // empty tmpfs mounts; then mount `--dir`/`--bind` for sandbox_dir and cache_volume_dir.
                c.args(bwrap_hide_args(
                    &sandbox_dir,
                    real_home.as_deref(),
                    &sandbox_hidden_daemon_dirs(state, real_home.as_deref()),
                    |p| std::fs::metadata(p).ok().map(|m| m.is_dir()),
                ));
                c.args(["--dev", "/dev", "--proc", "/proc"]);
                if let Some(parent) = sandbox_dir.parent() {
                    c.arg("--dir").arg(parent);
                }
                c.arg("--bind").arg(&sandbox_dir).arg(&sandbox_dir);
                if let Some(ref vol_dir) = cache_volume_dir {
                    if let Some(vparent) = vol_dir.parent() {
                        c.arg("--dir").arg(vparent);
                    }
                    c.arg("--bind").arg(vol_dir).arg(vol_dir);
                }
                c.arg("--chdir").arg(&sandbox_dir);
                c.args(["--", "sh", "-lc", &req.command]);
                c
            } else {
                let mut c = Command::new("sh");
                c.args(["-lc", &req.command]);
                c
            };

            #[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
            let mut cmd = {
                let _ = (&os_sbx_allowed, &real_home);
                let mut c = Command::new("sh");
                c.args(["-lc", &req.command]);
                c
            };

            #[cfg(windows)]
            let mut cmd = {
                let _ = (&os_sbx_allowed, &real_home);
                let mut c = if which_exists("sh") {
                    let mut s = Command::new("sh");
                    s.args(["-lc", &req.command]);
                    s
                } else {
                    let mut s = Command::new("cmd");
                    s.args(["/C", &req.command]);
                    s
                };
                // Apply Windows scheduling priority class natively
                match req.priority {
                    ComputeJobPriority::Low => {
                        c.creation_flags(0x0000_4000); // BELOW_NORMAL_PRIORITY_CLASS
                    }
                    ComputeJobPriority::High => {
                        c.creation_flags(0x0000_8000); // ABOVE_NORMAL_PRIORITY_CLASS
                    }
                    ComputeJobPriority::Normal => {}
                }
                c
            };

            #[cfg(not(any(unix, windows)))]
            let mut cmd = {
                let _ = (&os_sbx_allowed, &real_home);
                let mut c = Command::new("sh");
                c.args(["-lc", &req.command]);
                c
            };

            cmd.current_dir(&sandbox_dir);
            cmd.env_clear();
            {
                #[allow(unused_mut)]
                let mut path_str = std::env::var("PATH").unwrap_or_default();
                #[cfg(target_os = "macos")]
                {
                    for extra in ["/opt/homebrew/bin", "/usr/local/bin"] {
                        if Path::new(extra).is_dir()
                            && !path_str.split(':').any(|seg| seg == extra)
                        {
                            if !path_str.is_empty() {
                                path_str.push(':');
                            }
                            path_str.push_str(extra);
                        }
                    }
                }
                if !path_str.is_empty() {
                    cmd.env("PATH", path_str);
                }
            }
            if used_seatbelt && !safe_env.contains_key("HOMEBREW_NO_SANDBOX") {
                // macOS Seatbelt does not allow nested `sandbox_apply()` calls; Homebrew honors
                // `HOMEBREW_NO_SANDBOX=1` to skip its inner sandbox while MetroDeck's outer
                // Seatbelt profile continues to block sensitive owner directories.
                cmd.env("HOMEBREW_NO_SANDBOX", "1");
            }
            #[cfg(windows)]
            {
                // Preserve essential Windows runtime vars so Winsock, cmd.exe, and toolchains work.
                for win_var in [
                    "SystemRoot",
                    "WINDIR",
                    "COMSPEC",
                    "PATHEXT",
                    "NUMBER_OF_PROCESSORS",
                    "PROCESSOR_ARCHITECTURE",
                    "OS",
                ] {
                    if let Ok(val) = std::env::var(win_var) {
                        cmd.env(win_var, val);
                    }
                }
                cmd.env("USERPROFILE", &sandbox_dir);
                cmd.env("TEMP", &sandbox_dir);
                cmd.env("TMP", &sandbox_dir);
            }
            cmd.env("HOME", &sandbox_dir);
            cmd.env("TMPDIR", &sandbox_dir);
            cmd.env(crate::compute_cleanup::JOB_ENV_TAG, job_id);
            cmd.env("TERM", "dumb");
            cmd.env("METRODECK_MAX_DISK_MB", effective_disk_mb.to_string());
            cmd.env("METRODECK_JOB_PRIORITY", req.priority.as_str());
            if let Some(ref vol_dir) = cache_volume_dir {
                cmd.env("METRODECK_CACHE_DIR", vol_dir);
            }
            for k in [
                "CARGO_BUILD_JOBS",
                "RAYON_NUM_THREADS",
                "CMAKE_BUILD_PARALLEL_LEVEL",
                "OMP_NUM_THREADS",
            ] {
                if !safe_env.contains_key(k) {
                    cmd.env(k, &coop_jobs);
                }
            }
            for (k, v) in safe_env {
                cmd.env(k, v);
            }

            // Apply Unix OS scheduling priority (`nice -n 10` for Low) and `RLIMIT_FSIZE` cap
            // in `pre_exec` using async-signal-safe syscalls.
            #[cfg(unix)]
            {
                let fsize_limit = effective_disk_mb.saturating_mul(1024 * 1024);
                let set_low_nice = req.priority == ComputeJobPriority::Low;
                unsafe {
                    cmd.pre_exec(move || {
                        if set_low_nice {
                            let _ = libc::setpriority(libc::PRIO_PROCESS, 0, 10);
                        }
                        let mut cur = libc::rlimit {
                            rlim_cur: 0,
                            rlim_max: 0,
                        };
                        if libc::getrlimit(libc::RLIMIT_FSIZE, &mut cur) == 0 {
                            let desired = fsize_limit as libc::rlim_t;
                            let capped = if cur.rlim_max == libc::RLIM_INFINITY {
                                desired
                            } else {
                                desired.min(cur.rlim_max)
                            };
                            let next = libc::rlimit {
                                rlim_cur: capped,
                                rlim_max: capped,
                            };
                            let _ = libc::setrlimit(libc::RLIMIT_FSIZE, &next);
                        }
                        Ok(())
                    });
                }
            }

            let out = spawn_and_watch_command(
                cmd,
                timeout,
                cancel_rx,
                None,
                Some(SandboxResourceLimits {
                    max_cpus: effective_cpus,
                    max_memory_mb: effective_memory_mb,
                    max_disk_mb: effective_disk_mb,
                    sandbox_dir: sandbox_dir.clone(),
                    cache_volume_dir: cache_volume_dir.clone(),
                    max_cache_mb: effective_cache_limit_mb,
                    enforce_cpu_mem: true,
                    container_cleanup: None,
                    job_id: job_id.to_string(),
                }),
            )
            .await;
            drop(seatbelt_profile_guard);
            out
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

    // Update final honest isolation & limits enforcement posture on the job record
    let final_iso = describe_isolation_details(
        isolation,
        Some(&local_caps),
        policy,
        used_seatbelt,
        used_bwrap,
    );
    let final_limits = describe_limits_enforcement(isolation, req.priority);
    state.compute.update_job(job_id, |j| {
        j.isolation_details = Some(final_iso);
        j.limits_enforcement = Some(final_limits);
    });

    // Safely collect requested artifacts whenever the job ran to completion (both Succeeded
    // and Failed, e.g. failing tests leaving logs/reports behind — never on Kill Switch).
    // Local jobs copy into `<project_ws>/.metrodeck/artifacts/<job_id>/`; remote jobs pack into
    // `artifacts_archive_b64` so the coordinating daemon extracts them into its own workspace.
    let (fetched, wire_artifacts_b64) = if matches!(
        outcome.status,
        ComputeJobStatus::Succeeded | ComputeJobStatus::Failed
    ) && !validated_artifacts.is_empty()
    {
        if let Some(ref ws) = project_ws {
            (
                copy_sandbox_artifacts_safely(&sandbox_dir, ws, job_id, validated_artifacts),
                None,
            )
        } else {
            pack_sandbox_artifacts_archive_safely(&sandbox_dir, validated_artifacts)
        }
    } else {
        (Vec::new(), None)
    };

    (outcome, fetched, wire_artifacts_b64)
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
            // Always forward the effective hard time limit so the remote MetroDeck daemon
            // automatically kills runaway processes/containers when `timeout_secs` expires.
            forwarded.timeout_secs = Some(timeout.as_secs());
            // `run_remote_compute_job` already runs inside the coordinator's background task
            // (the caller returned immediately if `req.wait == false`). Always wait for the
            // remote host's terminal job result here so async (`wait=false`) remote jobs never
            // get permanently stuck in `Queued` with empty output!
            forwarded.wait = true;
            forwarded.env = safe_env.clone();
            forwarded.sync_workspace = ComputeWorkspaceSyncMode::None;
            forwarded.sync_dry_run = false;
            forwarded.sync_commit = None;
            forwarded.sync_archive_path = None;
            if req.sync_workspace == ComputeWorkspaceSyncMode::GitPatch
                && forwarded.workspace_patch.is_none()
            {
                if let Some(ws) = resolve_effective_workspace_dir(
                    state,
                    req.requester_entity_id.as_deref(),
                    req.project_id.as_deref(),
                ) {
                    if let Ok(patch) = export_project_git_patch(&ws).await {
                        forwarded.workspace_patch = Some(patch);
                    }
                }
            }

            let client = match build_verified_compute_http_client(
                spec,
                base,
                timeout + Duration::from_secs(15),
            )
            .await
            {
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

            let mut bearer_tok =
                resolve_infra_auth_token_fresh_for_endpoint(state, spec, base, false).await;
            let mut http_outcome = None;
            for attempt in 0..2 {
                let approved_iso = forwarded
                    .delegated_grant
                    .as_ref()
                    .and_then(|g| g.approved_isolation);
                let req_binding =
                    compute_exec_request_binding_sha256(&forwarded, approved_iso);
                if let Some(ref mut grant) = forwarded.delegated_grant {
                    let sign_now = Utc::now();
                    grant.issued_at = sign_now;
                    grant.jti = Some(generate_delegated_grant_jti());
                    grant.proof_expires_at = Some(
                        (sign_now + chrono::Duration::seconds(MAX_DELEGATED_PROOF_WINDOW_SECS))
                            .min(grant.expires_at),
                    );
                    grant.request_binding_sha256 = Some(req_binding);
                    if let Err(sign_err) =
                        sign_delegated_compute_grant(grant, bearer_tok.as_deref())
                    {
                        return (
                            ExecOutcome {
                                status: ComputeJobStatus::Failed,
                                exit_code: None,
                                stdout: String::new(),
                                stderr: String::new(),
                                kill_reason: None,
                                error: Some(sign_err),
                            },
                            Vec::new(),
                        );
                    }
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
                    && effective_infra_auth_mode(spec) == InfraAuthMode::Oidc
                    && matches!(attempt_out, Some(Ok(ref r)) if r.status() == StatusCode::UNAUTHORIZED)
                {
                    if let Some(fresh) =
                        resolve_infra_auth_token_fresh_for_endpoint(state, spec, base, true).await
                    {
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
                        80 * 1024 * 1024,
                    )
                    .await
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                    .and_then(|val| val.get("job").cloned())
                    .and_then(|job_val| serde_json::from_value::<ComputeJobRecord>(job_val).ok());
                    if let Some(remote_job) = parsed_job {
                        let fetched_local = if let Some(ref arch_b64) = remote_job.artifacts_archive_b64 {
                            if let Some(ws) = resolve_effective_workspace_dir(
                                state,
                                req.requester_entity_id.as_deref(),
                                req.project_id.as_deref(),
                            ) {
                                let rel_prefix = PathBuf::from(".metrodeck")
                                    .join("artifacts")
                                    .join(job_id);
                                extract_remote_artifacts_archive_safely(arch_b64, &ws, &rel_prefix)
                            } else {
                                let fallback_root = local_compute_root_dir(state);
                                let _ = ensure_private_dir_0700(&fallback_root);
                                let rel_prefix = PathBuf::from("artifacts").join(job_id);
                                extract_remote_artifacts_archive_safely(
                                    arch_b64,
                                    &fallback_root,
                                    &rel_prefix,
                                )
                            }
                        } else {
                            remote_job.artifacts_fetched
                        };
                        state.compute.update_job(job_id, |j| {
                            j.isolation_used = remote_job.isolation_used;
                            j.priority = remote_job.priority;
                            if remote_job.effective_cpus.is_some() {
                                j.effective_cpus = remote_job.effective_cpus;
                            }
                            if remote_job.effective_memory_mb.is_some() {
                                j.effective_memory_mb = remote_job.effective_memory_mb;
                            }
                            if remote_job.effective_disk_mb.is_some() {
                                j.effective_disk_mb = remote_job.effective_disk_mb;
                            }
                            if remote_job.limits_enforcement.is_some() {
                                j.limits_enforcement = remote_job.limits_enforcement;
                            }
                            if remote_job.isolation_details.is_some() {
                                j.isolation_details = remote_job.isolation_details;
                            }
                            if remote_job.container_runtime.is_some() {
                                j.container_runtime = remote_job.container_runtime;
                            }
                            if remote_job.host_version.is_some() {
                                j.host_version = remote_job.host_version;
                            }
                        });
                        let resolved_error = remote_job.error.or_else(|| {
                            if (remote_job.status == ComputeJobStatus::Failed
                                || remote_job.exit_code == Some(127))
                                && detect_docker_not_running_stderr(&remote_job.stderr_tail)
                            {
                                Some(format!(
                                    "Docker isn't running on '{}' — start Docker Desktop (or WSL 2 Docker) or call operator_fleet_container_engine(action='setup', infra_id='{}').",
                                    spec.name, spec.id
                                ))
                            } else {
                                None
                            }
                        });
                        return (
                            ExecOutcome {
                                status: remote_job.status,
                                exit_code: remote_job.exit_code,
                                stdout: remote_job.stdout_tail,
                                stderr: remote_job.stderr_tail,
                                kill_reason: remote_job.kill_reason,
                                error: resolved_error,
                            },
                            fetched_local,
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
                    let mut detail = if txt.is_empty() {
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
                    if status_code == StatusCode::FORBIDDEN
                        && forwarded.delegated_grant.is_some()
                        && txt.contains("compute.exec.isolated.local-pc")
                    {
                        detail.push_str(&format!(
                            " (hint: '{}' appears to be running an older MetroDeck daemon that predates signed delegated compute grants — update MetroDeck on '{}' to v0.3.24+)",
                            spec.name, spec.name
                        ));
                    }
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
                    let is_timeout = e.is_timeout();
                    let clean_err =
                        crate::mcp::redact_sensitive_error_text(&e.without_url().to_string());
                    return (
                        ExecOutcome {
                            status: if is_timeout {
                                ComputeJobStatus::TimedOut
                            } else {
                                ComputeJobStatus::Failed
                            },
                            exit_code: None,
                            stdout: String::new(),
                            stderr: String::new(),
                            kill_reason: if is_timeout {
                                Some(format!(
                                    "remote compute job exceeded {}s timeout",
                                    timeout.as_secs()
                                ))
                            } else {
                                None
                            },
                            error: Some(if is_timeout {
                                format!("timed out after {}s on '{}'", timeout.as_secs(), spec.name)
                            } else {
                                format!(
                                    "remote /infra/v1/compute/exec transport error: {clean_err}"
                                )
                            }),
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
        ComputeAccessTier::Catalog | ComputeAccessTier::ContainerEngineSetup => unreachable!(),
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

    let outcome = spawn_and_watch_command(ssh, timeout, cancel_rx, None, None).await;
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
    pub workload_kind: Option<String>,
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
            workload_kind: q.workload_kind,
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

/// `GET /api/v1/compute/jobs/{id}` — Inspect a single compute job (hydrating persisted history if needed).
pub async fn api_get_compute_job(
    State(state): State<AppState>,
    AxumPath(job_id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    match state.compute.get_job_and_mark_fetched(&state, &job_id) {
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
pub(crate) const COMPUTE_AUDIT_EVENT_TYPES: &[&str] = &[
    "compute.access_granted",
    "compute.container_engine_changed",
    "compute.delegated_grant_revoked",
    "compute.denied",
    "compute.job_finished",
    "compute.job_started",
    "compute.kill_switch",
    "compute.policy_updated",
];

pub async fn api_compute_audit(State(state): State<AppState>) -> Json<Value> {
    // Newest first, read straight from the compute event types: the events table holds every
    // event the daemon ever wrote, so reading its oldest rows and filtering left this empty.
    let compute_events = state
        .store
        .list_recent_events_by_types(COMPUTE_AUDIT_EVENT_TYPES, 100)
        .unwrap_or_default();

    Json(json!({
        "ok": true,
        "audit": compute_events,
    }))
}

/// `GET /api/v1/local-infra/compute-policy` — Inspect local host compute mode, kill switch & capabilities.
pub async fn api_get_local_compute_policy(State(state): State<AppState>) -> Json<Value> {
    let cfg = get_local_infra_config(&state);
    state.compute.sync_preferred_container_runtime(
        cfg.compute_policy.preferred_container_runtime.as_deref(),
    );
    let caps = state.compute.probe_local_capabilities();
    let active_jobs = state.compute.active_count_for_infra("local-pc");
    let (accepting, reason) = cfg.compute_policy.availability();
    let budget = HostJobBudget::from_policy(&cfg.compute_policy, caps.cpu_cores as f64);
    Json(json!({
        "ok": true,
        "infra_id": "local-pc",
        "policy": cfg.compute_policy,
        "accepting_jobs": accepting && active_jobs < cfg.compute_policy.max_concurrent_jobs,
        "availability_reason": reason,
        "active_jobs": active_jobs,
        "capabilities": caps,
        "job_budget": budget,
        "job_budget_in_use": state.compute.budget_in_use("local-pc"),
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
    let caps = state.compute.probe_local_capabilities();
    let budget = HostJobBudget::from_policy(&policy, caps.cpu_cores as f64);
    Ok(Json(json!({
        "ok": true,
        "infra_id": "local-pc",
        "policy": policy,
        "accepting_jobs": accepting,
        "availability_reason": reason,
        "jobs_terminated": terminated,
        "job_budget": budget,
        "job_budget_in_use": state.compute.budget_in_use("local-pc"),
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
    if req.preferred_container_runtime.is_some() {
        state.compute.invalidate_remote_capabilities(&saved.id);
    }
    state.compute.notify_slots_changed();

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

    // Best-effort propagate updated compute policy (limits, priority, preferred_container_runtime,
    // max_cache_mb, allow_container_network, etc.) to the remote MetroDeck station immediately.
    let mut remote_synced = false;
    let base = resolve_active_infra_base_url(&state, &saved).await;
    if !base.is_empty() {
        if crate::extensions::validate_outbound_http_url(&base, &[]).is_ok() {
            if let Ok(client) =
                crate::net_security::build_lan_http_client(Duration::from_secs(5), false)
            {
                let send_policy = |tok: Option<String>| {
                    let mut http_req = client
                        .put(format!("{base}/infra/v1/compute/policy"))
                        .json(&req);
                    if let Some(t) = tok {
                        if !t.is_empty() {
                            http_req = http_req.bearer_auth(t);
                        }
                    }
                    http_req.send()
                };
                let tok =
                    resolve_infra_auth_token_fresh_for_endpoint(&state, &saved, &base, false).await;
                if let Ok(mut resp) = send_policy(tok).await {
                    if !resp.status().is_success()
                        && effective_infra_auth_mode(&saved) == InfraAuthMode::Oidc
                    {
                        if let Ok(Some(fresh)) = tokio::time::timeout(
                            Duration::from_secs(4),
                            resolve_infra_auth_token_fresh_for_endpoint(&state, &saved, &base, true),
                        )
                        .await
                        {
                            if let Ok(retry_resp) = send_policy(Some(fresh)).await {
                                resp = retry_resp;
                            }
                        }
                    }
                    remote_synced = resp.status().is_success();
                }
            }
        }
    }

    Ok(Json(json!({
        "ok": true,
        "infra": saved,
        "policy": saved.compute_policy,
        "accepting_jobs": accepting,
        "availability_reason": reason,
        "jobs_terminated": terminated,
        "remote_synced": remote_synced,
        "seq": seq,
    })))
}

// =============================================================================
// Persistent Per-Project Build Caches (List & Clear — Local + Remote Proxy)
// =============================================================================

fn count_dir_files_and_bytes(dir: &Path) -> (u64, u64) {
    let mut files: u64 = 0;
    let mut bytes: u64 = 0;
    let mut stack = vec![dir.to_path_buf()];
    let mut visited: usize = 0;
    while let Some(cur) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&cur) else {
            continue;
        };
        for entry in rd.flatten() {
            visited += 1;
            if visited > 100_000 {
                return (files, bytes);
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                stack.push(entry.path());
            } else if meta.is_file() {
                files = files.saturating_add(1);
                bytes = bytes.saturating_add(meta.len());
            }
        }
    }
    (files, bytes)
}

pub fn list_local_compute_caches(state: &AppState) -> Vec<ComputeCacheEntry> {
    let volumes_root = local_compute_root_dir(state).join("volumes");
    let Ok(scopes) = std::fs::read_dir(&volumes_root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for scope_entry in scopes.flatten() {
        let scope_path = scope_entry.path();
        if !scope_path.is_dir() {
            continue;
        }
        let scope_name = scope_entry.file_name().to_string_lossy().to_string();
        let Ok(vols) = std::fs::read_dir(&scope_path) else {
            continue;
        };
        for vol_entry in vols.flatten() {
            let vol_path = vol_entry.path();
            if !vol_path.is_dir() {
                continue;
            }
            let vol_name = vol_entry.file_name().to_string_lossy().to_string();
            let (file_count, size_bytes) = count_dir_files_and_bytes(&vol_path);
            let modified_at = vol_entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .map(DateTime::<Utc>::from);
            out.push(ComputeCacheEntry {
                scope: scope_name.clone(),
                name: vol_name,
                size_bytes,
                size_mb: size_bytes / (1024 * 1024),
                file_count,
                modified_at,
            });
        }
    }
    out.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes).then(a.name.cmp(&b.name)));
    out
}

pub fn clear_local_compute_caches(
    state: &AppState,
    req: &ClearComputeCacheRequest,
) -> Result<(usize, u64), String> {
    let volumes_root = local_compute_root_dir(state).join("volumes");
    if !volumes_root.is_dir() {
        return Ok((0, 0));
    }
    let mut cleared_count = 0usize;
    let mut freed_bytes = 0u64;

    if req.clear_all {
        if let Ok(scopes) = std::fs::read_dir(&volumes_root) {
            for scope_entry in scopes.flatten() {
                let sp = scope_entry.path();
                if sp.is_dir() {
                    if let Ok(vols) = std::fs::read_dir(&sp) {
                        for vol_entry in vols.flatten() {
                            let vp = vol_entry.path();
                            if vp.is_dir() {
                                freed_bytes = freed_bytes.saturating_add(compute_dir_size_bytes(&vp));
                                if std::fs::remove_dir_all(&vp).is_ok() {
                                    cleared_count += 1;
                                }
                            }
                        }
                    }
                    let _ = std::fs::remove_dir(&sp);
                }
            }
        }
        return Ok((cleared_count, freed_bytes));
    }

    let scope = req
        .scope
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "scope is required unless clear_all is true".to_string())?;
    let name = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "name is required unless clear_all is true".to_string())?;
    let clean_scope = sanitize_volume_scope(Some(scope));
    if clean_scope != scope {
        return Err("invalid cache scope".into());
    }
    validate_cache_volume_name(name)?;

    let target = volumes_root.join(&clean_scope).join(name);
    if target.is_dir() {
        let canon_root = std::fs::canonicalize(&volumes_root)
            .map_err(|e| format!("volumes root canonicalize failed: {e}"))?;
        let canon_target = std::fs::canonicalize(&target)
            .map_err(|e| format!("cache dir canonicalize failed: {e}"))?;
        if !canon_target.starts_with(&canon_root) || canon_target == canon_root {
            return Err("cache path escaped volumes root".into());
        }
        freed_bytes = compute_dir_size_bytes(&canon_target);
        std::fs::remove_dir_all(&canon_target)
            .map_err(|e| format!("failed to remove build cache '{name}': {e}"))?;
        cleared_count = 1;
    }
    Ok((cleared_count, freed_bytes))
}

#[derive(Debug, Deserialize)]
pub struct ComputeCachesQuery {
    #[serde(default)]
    pub infra_id: Option<String>,
}

/// `GET /api/v1/compute/caches?infra_id=...` — List persistent per-project build caches on a host.
pub async fn api_list_compute_caches(
    State(state): State<AppState>,
    Query(q): Query<ComputeCachesQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let target_id = q
        .infra_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("local-pc");
    if target_id == "local-pc" {
        let caches = list_local_compute_caches(&state);
        let cfg = get_local_infra_config(&state);
        return Ok(Json(json!({
            "ok": true,
            "infra_id": "local-pc",
            "max_cache_mb": cfg.compute_policy.max_cache_mb,
            "caches": caches,
        })));
    }
    let spec = state.store.get_managed_infra(target_id).map_err(|_| {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": format!("managed infra '{target_id}' not found") })),
        )
    })?;
    let base = resolve_active_infra_base_url(&state, &spec).await;
    if base.is_empty() {
        return Ok(Json(json!({
            "ok": true,
            "infra_id": target_id,
            "max_cache_mb": spec.compute_policy.max_cache_mb,
            "caches": Vec::<ComputeCacheEntry>::new(),
        })));
    }
    crate::extensions::validate_outbound_http_url(&base, &[]).map_err(|e| {
        (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "ok": false, "error": e })),
        )
    })?;
    let client = crate::net_security::build_lan_http_client(Duration::from_secs(6), false)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": e })),
            )
        })?;
    let mut req = client.get(format!("{base}/infra/v1/compute/caches"));
    if let Some(tok) =
        resolve_infra_auth_token_fresh_for_endpoint(&state, &spec, &base, false).await
    {
        req = req.bearer_auth(tok);
    }
    match req.send().await {
        Ok(resp) if resp.status().is_success() => {
            let bytes = crate::net_security::read_bounded_response_bytes(resp, 512 * 1024)
                .await
                .unwrap_or_default();
            let val: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
            Ok(Json(json!({
                "ok": true,
                "infra_id": target_id,
                "max_cache_mb": val.get("max_cache_mb").cloned().unwrap_or_else(|| json!(spec.compute_policy.max_cache_mb)),
                "caches": val.get("caches").cloned().unwrap_or_else(|| json!([])),
            })))
        }
        _ => Ok(Json(json!({
            "ok": true,
            "infra_id": target_id,
            "max_cache_mb": spec.compute_policy.max_cache_mb,
            "caches": Vec::<ComputeCacheEntry>::new(),
        }))),
    }
}

/// `POST /api/v1/compute/caches/clear` — Clear one or all persistent build caches on a host.
pub async fn api_clear_compute_caches(
    State(state): State<AppState>,
    Json(req): Json<ClearComputeCacheRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let target_id = req
        .infra_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("local-pc")
        .to_string();
    if target_id == "local-pc" {
        let (cleared, freed_bytes) = clear_local_compute_caches(&state, &req).map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": e })),
            )
        })?;
        return Ok(Json(json!({
            "ok": true,
            "infra_id": "local-pc",
            "cleared_count": cleared,
            "freed_bytes": freed_bytes,
            "freed_mb": freed_bytes / (1024 * 1024),
        })));
    }
    let spec = state.store.get_managed_infra(&target_id).map_err(|_| {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": format!("managed infra '{target_id}' not found") })),
        )
    })?;
    let base = resolve_active_infra_base_url(&state, &spec).await;
    if base.is_empty() {
        return Err((
            StatusCode::BAD_GATEWAY,
            Json(json!({ "ok": false, "error": format!("no active endpoint for host '{target_id}'") })),
        ));
    }
    crate::extensions::validate_outbound_http_url(&base, &[]).map_err(|e| {
        (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "ok": false, "error": e })),
        )
    })?;
    let client = crate::net_security::build_lan_http_client(Duration::from_secs(10), false)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": e })),
            )
        })?;
    let mut forwarded = req.clone();
    forwarded.infra_id = Some("local-pc".into());
    let mut http_req = client
        .post(format!("{base}/infra/v1/compute/caches/clear"))
        .json(&forwarded);
    if let Some(tok) =
        resolve_infra_auth_token_fresh_for_endpoint(&state, &spec, &base, false).await
    {
        http_req = http_req.bearer_auth(tok);
    }
    let resp = http_req.send().await.map_err(|e| {
        (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "ok": false, "error": format!("remote cache clear failed: {e}") })),
        )
    })?;
    let status = resp.status();
    let bytes = crate::net_security::read_bounded_response_bytes(resp, 128 * 1024)
        .await
        .unwrap_or_default();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({ "ok": status.is_success() }));
    if !status.is_success() {
        return Err((status, Json(body)));
    }
    Ok(Json(body))
}

/// `GET /infra/v1/compute/caches` — Remote station endpoint listing persistent build caches.
pub async fn infra_v1_compute_caches(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let _tenant = check_local_infra_auth(&state, &headers).await?;
    let caches = list_local_compute_caches(&state);
    let cfg = get_local_infra_config(&state);
    Ok(Json(json!({
        "ok": true,
        "infra_id": "local-pc",
        "max_cache_mb": cfg.compute_policy.max_cache_mb,
        "caches": caches,
    })))
}

/// `POST /infra/v1/compute/caches/clear` — Remote station endpoint clearing persistent build caches.
pub async fn infra_v1_compute_clear_caches(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ClearComputeCacheRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let _tenant = check_local_infra_auth(&state, &headers).await?;
    let (cleared, freed_bytes) = clear_local_compute_caches(&state, &req).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e })),
        )
    })?;
    Ok(Json(json!({
        "ok": true,
        "infra_id": "local-pc",
        "cleared_count": cleared,
        "freed_bytes": freed_bytes,
        "freed_mb": freed_bytes / (1024 * 1024),
    })))
}

/// `PUT /infra/v1/compute/policy` — Authenticated peer endpoint to update this station's compute policy.
pub async fn infra_v1_compute_update_policy(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<UpdateComputePolicyRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let _tenant = check_local_infra_auth(&state, &headers).await?;
    let (policy, terminated) = update_local_compute_policy(&state, &req).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e })),
        )
    })?;
    let (accepting, reason) = policy.availability();
    let caps = state.compute.probe_local_capabilities();
    let budget = HostJobBudget::from_policy(&policy, caps.cpu_cores as f64);
    Ok(Json(json!({
        "ok": true,
        "infra_id": "local-pc",
        "policy": policy,
        "accepting_jobs": accepting,
        "availability_reason": reason,
        "jobs_terminated": terminated,
        "job_budget": budget,
        "job_budget_in_use": state.compute.budget_in_use("local-pc"),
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
    state.compute.sync_preferred_container_runtime(
        cfg.compute_policy.preferred_container_runtime.as_deref(),
    );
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
/// authenticated peer tenant and strip local project/workspace references so a remote peer cannot
/// spoof a local agent identity or read/write another local project on this host. Validated
/// relative `fetch_artifacts` paths are preserved and packed back as an in-memory archive from
/// the ephemeral `sandbox_dir` (never touching any local workspace on this host).
fn sanitize_remote_compute_exec_request(req: &mut ComputeExecRequest, tenant: &str) {
    req.infra_id = "local-pc".into();
    req.access_tier = ComputeAccessTier::IsolatedBuild;
    req.requester_entity_id = Some(format!("infra-peer:{tenant}"));
    req.project_id = None;
    req.sync_workspace = ComputeWorkspaceSyncMode::None;
    req.sync_dry_run = false;
    req.sync_commit = None;
    req.sync_archive_path = None;
    req.fetch_artifacts = req
        .fetch_artifacts
        .iter()
        .filter_map(|p| validate_artifact_path(p).ok())
        .map(|pb| pb.to_string_lossy().replace('\\', "/"))
        .take(32)
        .collect();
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
        let expected_binding =
            compute_exec_request_binding_sha256(&req, grant.approved_isolation);
        verify_delegated_compute_grant(
            &state,
            &grant,
            incoming_tier,
            incoming_requester.as_deref(),
            provided_bearer.as_deref(),
            Some(expected_binding.as_str()),
            Some(tenant.as_str()),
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
    match start_compute_job_inner(
        &state,
        req,
        false,
        verified_delegated,
        Some(host_label),
        None,
        None,
    )
        .await
    {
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

// =============================================================================
// MetroDeck-Managed Container Engine Lifecycle (macOS Colima/Docker & Podman)
// =============================================================================

fn validate_container_profile(raw: Option<&str>) -> Result<String, String> {
    let profile = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("metrodeck")
        .to_ascii_lowercase();
    if profile.len() > 32
        || !profile
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        || !profile
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(
            "profile must be 1..=32 lowercase chars [a-z0-9_-] starting with an alphanumeric"
                .into(),
        );
    }
    // Security (CMP-R8-H3): Strictly allow only MetroDeck-owned profile names (`metrodeck` or
    // `metrodeck-<suffix>`) so stop/teardown can never touch an operator's personal `default` VM.
    let is_metrodeck_owned = profile == "metrodeck"
        || profile
            .strip_prefix("metrodeck-")
            .is_some_and(|suffix| !suffix.is_empty());
    if !is_metrodeck_owned {
        return Err(
            "profile must be 'metrodeck' or 'metrodeck-<name>' (operator-owned profiles such as 'default' cannot be managed or torn down)"
                .into(),
        );
    }
    Ok(profile)
}

fn resolve_container_vm_sizing(
    req: &ContainerEngineRequest,
    policy: &ComputeHostPolicy,
    host_cores: u32,
) -> Result<(u32, u32, u32), String> {
    let core_ceiling = (((host_cores.max(1) as f64) * (policy.max_cpu_pct as f64)) / 100.0)
        .floor()
        .max(1.0) as u32;
    let cpus = match req.cpus {
        Some(c) => {
            if !(1..=64).contains(&c) {
                return Err("cpus must be between 1 and 64".into());
            }
            c.min(core_ceiling.max(1))
        }
        None => ((host_cores / 2).clamp(2, 8)).min(core_ceiling.max(1)),
    };
    let memory_gb = match req.memory_gb {
        Some(m) => {
            if !(1..=256).contains(&m) {
                return Err("memory_gb must be between 1 and 256 GiB".into());
            }
            match policy.max_memory_mb {
                Some(ceiling_mb) => m.min((ceiling_mb / 1024).max(1) as u32),
                None => m,
            }
        }
        None => match policy.max_memory_mb {
            Some(ceiling_mb) => 16u32.min((ceiling_mb / 1024).max(1) as u32),
            None => 16,
        },
    };
    let disk_gb = match req.disk_gb {
        Some(d) => {
            if !(10..=512).contains(&d) {
                return Err("disk_gb must be between 10 and 512 GiB".into());
            }
            d
        }
        None => 60,
    };
    Ok((cpus, memory_gb, disk_gb))
}

async fn run_allowlisted_host_command(
    bin: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<(bool, String), String> {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Ensure Homebrew / standard user bins are on PATH when invoked from LaunchAgent/systemd.
    #[cfg(unix)]
    {
        let mut path_str = std::env::var("PATH").unwrap_or_default();
        for extra in ["/opt/homebrew/bin", "/usr/local/bin"] {
            if Path::new(extra).is_dir() && !path_str.split(':').any(|seg| seg == extra) {
                if !path_str.is_empty() {
                    path_str.push(':');
                }
                path_str.push_str(extra);
            }
        }
        if !path_str.is_empty() {
            cmd.env("PATH", path_str);
        }
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn '{}': {e}", bin.display()))?;
    let stdout_task = child
        .stdout
        .take()
        .map(|s| tokio::spawn(read_bounded_stream(s)));
    let stderr_task = child
        .stderr
        .take()
        .map(|s| tokio::spawn(read_bounded_stream(s)));

    let status = match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(st)) => st,
        Ok(Err(e)) => return Err(format!("wait failed for '{}': {e}", bin.display())),
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(format!(
                "'{} {}' timed out after {}s",
                bin.display(),
                args.join(" "),
                timeout.as_secs()
            ));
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
    let combined = if stderr.trim().is_empty() {
        stdout
    } else if stdout.trim().is_empty() {
        stderr
    } else {
        format!("{stdout}\n{stderr}")
    };
    let tail: String = combined
        .chars()
        .rev()
        .take(4000)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    Ok((status.success(), tail))
}

#[cfg(target_os = "windows")]
async fn start_windows_installed_container_engine(
    state: &AppState,
    output_parts: &mut Vec<String>,
) -> bool {
    // 1. Prefer starting Docker inside an installed WSL 2 distro if Docker is installed there.
    if let Some(wsl_bin) = crate::interop::resolve_wsl_exe() {
        let running = crate::interop::discover_running_wsl_distros();
        let all = crate::interop::discover_wsl_distros();
        for distro in select_windows_wsl_distro_candidates(&running, &all)
            .into_iter()
            .take(4)
        {
            let has_docker = run_short_probe_command_env(
                &wsl_bin,
                &[
                    "-d",
                    &distro,
                    "--",
                    "sh",
                    "-lc",
                    "command -v docker >/dev/null 2>&1",
                ],
                &[],
                Duration::from_millis(3000),
            );
            if has_docker {
                if let Ok((ok, out)) = run_allowlisted_host_command(
                    &wsl_bin,
                    &[
                        "-d",
                        &distro,
                        "-u",
                        "root",
                        "--",
                        "sh",
                        "-lc",
                        "service docker start || systemctl start docker",
                    ],
                    Duration::from_secs(60),
                )
                .await
                {
                    if !out.trim().is_empty() {
                        output_parts.push(format!(
                            "=== wsl {distro} docker start ===\n{}",
                            out.trim()
                        ));
                    }
                    if ok {
                        return true;
                    }
                }
            }
        }
    }
    // 2. Otherwise launch Docker Desktop if installed on Windows.
    if let Some(dd_exe) = find_windows_docker_desktop_exe() {
        let _ = std::process::Command::new(&dd_exe)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        output_parts.push(format!("Launched {}", dd_exe.display()));
        for _ in 0..12 {
            tokio::time::sleep(Duration::from_secs(2)).await;
            state.compute.invalidate_local_capabilities_cache();
            if state
                .compute
                .probe_local_capabilities()
                .container_engine_running
            {
                return true;
            }
        }
    }
    // 3. Fallback: Podman Desktop / podman machine
    if let Some(podman_bin) = resolve_host_binary("podman") {
        if let Ok((ok, out)) = run_allowlisted_host_command(
            &podman_bin,
            &["machine", "start"],
            Duration::from_secs(180),
        )
        .await
        {
            if !out.trim().is_empty() {
                output_parts.push(out.trim().to_string());
            }
            if ok {
                return true;
            }
        }
    }
    false
}

async fn run_container_runtime_subcommand(
    runtime: &str,
    docker_host: Option<&str>,
    args: &[&str],
    timeout: Duration,
) -> Result<(bool, String), String> {
    let mut cmd = if let Some((wsl_distro, wsl_engine, as_root)) =
        parse_wsl_container_runtime(runtime)
    {
        let wsl_bin =
            crate::interop::resolve_wsl_exe().unwrap_or_else(|| PathBuf::from("wsl.exe"));
        let mut c = Command::new(&wsl_bin);
        #[cfg(target_os = "windows")]
        {
            c.creation_flags(0x0800_0000);
        }
        c.args(["-d", wsl_distro]);
        if as_root {
            c.args(["-u", "root"]);
        }
        c.args([
            "--",
            "env",
            "-u",
            "DOCKER_CONTEXT",
            "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        ]);
        if let Some(dh) = docker_host {
            c.arg(format!("DOCKER_HOST={dh}"));
        }
        c.arg(wsl_engine);
        c
    } else {
        let runtime_bin = resolve_host_binary(runtime).unwrap_or_else(|| PathBuf::from(runtime));
        let mut c = Command::new(&runtime_bin);
        #[cfg(target_os = "windows")]
        {
            c.creation_flags(0x0800_0000);
        }
        if let Some(dh) = docker_host {
            c.env("DOCKER_HOST", dh);
        }
        c
    };
    cmd.args(args);
    cmd.stdin(std::process::Stdio::null());
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());
    let output = tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| {
            format!(
                "container command '{runtime} {}' timed out after {}s",
                args.join(" "),
                timeout.as_secs()
            )
        })?
        .map_err(|e| format!("failed to spawn container runtime '{runtime}': {e}"))?;
    let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.trim().is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str(&stderr);
    }
    if combined.len() > 16 * 1024 {
        let skip_chars = combined.chars().count().saturating_sub(16 * 1024);
        combined = combined.chars().skip(skip_chars).collect();
    }
    Ok((output.status.success(), combined))
}

async fn run_local_container_engine_action(
    state: &AppState,
    infra_id: &str,
    host_name: &str,
    policy: &ComputeHostPolicy,
    req: &ContainerEngineRequest,
) -> Result<ContainerEngineResponse, (StatusCode, String)> {
    let profile =
        validate_container_profile(req.profile.as_deref()).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let caps_before = state.compute.probe_local_capabilities();
    let (cpus, memory_gb, disk_gb) = resolve_container_vm_sizing(req, policy, caps_before.cpu_cores)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;

    let mut output_parts: Vec<String> = Vec::new();
    let mut images: Vec<String> = Vec::new();
    let mut action_ok = true;
    let message: String;

    match req.action {
        ContainerEngineAction::Status => {
            message = if caps_before.container_engine_running {
                format!(
                    "Container engine ({}) is running and reachable on '{}'.",
                    caps_before.container_runtime.as_deref().unwrap_or("docker"),
                    host_name
                )
            } else if let Some(ref note) = caps_before.container_engine_note {
                note.clone()
            } else if cfg!(target_os = "macos") {
                "No container engine is running on this Mac. Call operator_fleet_container_engine(action='setup') (after operator approval) to install/start MetroDeck's Colima container VM outside the job sandbox.".into()
            } else {
                "No container engine is currently running on this host.".into()
            };
        }
        ContainerEngineAction::Setup => {
            if caps_before.container_engine_running {
                message = format!(
                    "Container engine ({}) is already running on '{}'.",
                    caps_before.container_runtime.as_deref().unwrap_or("docker"),
                    host_name
                );
            } else if cfg!(target_os = "macos") {
                // 1. Install `docker` and `colima` via Homebrew outside sandbox-exec if missing.
                let needs_docker = resolve_host_binary("docker").is_none();
                let needs_colima = resolve_host_binary("colima").is_none();
                if needs_docker || needs_colima {
                    let Some(brew_bin) = resolve_host_binary("brew") else {
                        return Err((
                            StatusCode::BAD_REQUEST,
                            "Homebrew (`brew`) was not found in PATH, /opt/homebrew/bin, or /usr/local/bin; install Homebrew or Docker Desktop on this Mac first".into(),
                        ));
                    };
                    let mut brew_args = vec!["install"];
                    if needs_docker {
                        brew_args.push("docker");
                    }
                    if needs_colima {
                        brew_args.push("colima");
                    }
                    let (ok, out) =
                        run_allowlisted_host_command(&brew_bin, &brew_args, Duration::from_secs(600))
                            .await
                            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
                    if !out.trim().is_empty() {
                        output_parts.push(format!("=== brew {} ===\n{}", brew_args.join(" "), out.trim()));
                    }
                    if !ok {
                        action_ok = false;
                    }
                }
                // 2. Start MetroDeck's dedicated Colima VM with bounded CPU, memory, and disk.
                if action_ok {
                    let Some(colima_bin) = resolve_host_binary("colima") else {
                        return Err((
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "colima binary still not found after Homebrew install".into(),
                        ));
                    };
                    let cpu_s = cpus.to_string();
                    let mem_s = memory_gb.to_string();
                    let disk_s = disk_gb.to_string();
                    let colima_args = [
                        "start",
                        "--profile",
                        profile.as_str(),
                        "--cpu",
                        cpu_s.as_str(),
                        "--memory",
                        mem_s.as_str(),
                        "--disk",
                        disk_s.as_str(),
                    ];
                    let (ok, out) = run_allowlisted_host_command(
                        &colima_bin,
                        &colima_args,
                        Duration::from_secs(600),
                    )
                    .await
                    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
                    if !out.trim().is_empty() {
                        output_parts.push(format!("=== colima start ===\n{}", out.trim()));
                    }
                    if !ok {
                        action_ok = false;
                    }
                }
                state.compute.invalidate_local_capabilities_cache();
                let caps_after = state.compute.probe_local_capabilities();
                if action_ok && caps_after.container_engine_running {
                    message = format!(
                        "MetroDeck Colima container engine ('{profile}') is running on '{host_name}' ({cpus} CPUs, {memory_gb} GiB RAM, {disk_gb} GiB disk)."
                    );
                } else {
                    action_ok = false;
                    message = format!(
                        "Container engine setup on '{host_name}' did not bring a Docker daemon online; inspect output_tail."
                    );
                }
            } else {
                // Non-macOS host (Windows / Linux): auto-detect whichever container engine is
                // installed (Docker Desktop, WSL 2 Docker Engine, or Podman) and start it.
                #[cfg(target_os = "windows")]
                {
                    let _ = start_windows_installed_container_engine(state, &mut output_parts).await;
                }
                #[cfg(not(target_os = "windows"))]
                {
                    if let Some(podman_bin) = resolve_host_binary("podman") {
                        let _ = run_allowlisted_host_command(
                            &podman_bin,
                            &["machine", "start"],
                            Duration::from_secs(180),
                        )
                        .await;
                    }
                }
                state.compute.invalidate_local_capabilities_cache();
                let caps_after = state.compute.probe_local_capabilities();
                action_ok = caps_after.container_engine_running;
                message = if action_ok {
                    format!(
                        "Container engine ({}) is now running on '{host_name}'.",
                        caps_after.container_runtime.as_deref().unwrap_or("docker")
                    )
                } else {
                    format!(
                        "No installed container engine could be started on '{host_name}' ({}); install Docker Desktop, Docker Engine in WSL 2, or Podman.",
                        std::env::consts::OS
                    )
                };
            }
        }
        ContainerEngineAction::Start => {
            #[cfg(target_os = "windows")]
            {
                if caps_before.container_engine_running {
                    action_ok = true;
                } else {
                    action_ok =
                        start_windows_installed_container_engine(state, &mut output_parts).await;
                }
            }
            #[cfg(not(target_os = "windows"))]
            if let Some(colima_bin) = resolve_host_binary("colima") {
                let cpu_s = cpus.to_string();
                let mem_s = memory_gb.to_string();
                let disk_s = disk_gb.to_string();
                let (ok, out) = run_allowlisted_host_command(
                    &colima_bin,
                    &[
                        "start",
                        "--profile",
                        profile.as_str(),
                        "--cpu",
                        cpu_s.as_str(),
                        "--memory",
                        mem_s.as_str(),
                        "--disk",
                        disk_s.as_str(),
                    ],
                    Duration::from_secs(600),
                )
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
                if !out.trim().is_empty() {
                    output_parts.push(out.trim().to_string());
                }
                action_ok = ok;
            } else if let Some(podman_bin) = resolve_host_binary("podman") {
                let (ok, out) = run_allowlisted_host_command(
                    &podman_bin,
                    &["machine", "start"],
                    Duration::from_secs(300),
                )
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
                if !out.trim().is_empty() {
                    output_parts.push(out.trim().to_string());
                }
                action_ok = ok;
            } else {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!("neither 'colima' nor 'podman' is installed on '{host_name}'; run action='setup' first"),
                ));
            }
            state.compute.invalidate_local_capabilities_cache();
            let caps_after = state.compute.probe_local_capabilities();
            action_ok = action_ok && caps_after.container_engine_running;
            message = if action_ok {
                format!("Container engine started on '{host_name}' (profile '{profile}').")
            } else {
                format!("Failed to start container engine on '{host_name}'; inspect output_tail.")
            };
        }
        ContainerEngineAction::Stop => {
            if let Some(colima_bin) = resolve_host_binary("colima") {
                let (ok, out) = run_allowlisted_host_command(
                    &colima_bin,
                    &["stop", "--profile", profile.as_str()],
                    Duration::from_secs(180),
                )
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
                if !out.trim().is_empty() {
                    output_parts.push(out.trim().to_string());
                }
                action_ok = ok;
            } else if let Some(podman_bin) = resolve_host_binary("podman") {
                let (ok, out) = run_allowlisted_host_command(
                    &podman_bin,
                    &["machine", "stop"],
                    Duration::from_secs(180),
                )
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
                if !out.trim().is_empty() {
                    output_parts.push(out.trim().to_string());
                }
                action_ok = ok;
            } else {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!("neither 'colima' nor 'podman' is installed on '{host_name}'"),
                ));
            }
            state.compute.invalidate_local_capabilities_cache();
            message = if action_ok {
                format!("Stopped container engine profile '{profile}' on '{host_name}'.")
            } else {
                format!("Failed to stop container engine profile '{profile}' on '{host_name}'.")
            };
        }
        ContainerEngineAction::Teardown => {
            if let Some(colima_bin) = resolve_host_binary("colima") {
                let (ok, out) = run_allowlisted_host_command(
                    &colima_bin,
                    &["delete", "--profile", profile.as_str(), "--force"],
                    Duration::from_secs(180),
                )
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
                if !out.trim().is_empty() {
                    output_parts.push(out.trim().to_string());
                }
                action_ok = ok;
            } else if let Some(podman_bin) = resolve_host_binary("podman") {
                let (ok, out) = run_allowlisted_host_command(
                    &podman_bin,
                    &["machine", "rm", "-f"],
                    Duration::from_secs(180),
                )
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
                if !out.trim().is_empty() {
                    output_parts.push(out.trim().to_string());
                }
                action_ok = ok;
            } else {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!("neither 'colima' nor 'podman' is installed on '{host_name}'"),
                ));
            }
            state.compute.invalidate_local_capabilities_cache();
            message = if action_ok {
                format!("Removed container engine profile '{profile}' on '{host_name}'.")
            } else {
                format!("Failed to remove container engine profile '{profile}' on '{host_name}'.")
            };
        }
        ContainerEngineAction::ListImages => {
            let Some(runtime) = caps_before.container_runtime.as_deref() else {
                let note = caps_before
                    .container_engine_note
                    .as_deref()
                    .unwrap_or("start Docker Desktop, WSL 2 Docker, Colima, or Podman first");
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!("Docker isn't running on '{host_name}': {note}"),
                ));
            };
            let (ok, out) = run_container_runtime_subcommand(
                runtime,
                caps_before.container_docker_host.as_deref(),
                &["images", "--format", "{{.Repository}}:{{.Tag}}\t{{.ID}}\t{{.Size}}"],
                Duration::from_secs(30),
            )
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
            action_ok = ok;
            if ok {
                for line in out.lines().map(str::trim).filter(|l| !l.is_empty()) {
                    images.push(line.to_string());
                }
                message = format!(
                    "Found {} cached container image(s) on '{host_name}'.",
                    images.len()
                );
            } else {
                if !out.trim().is_empty() {
                    output_parts.push(out.trim().to_string());
                }
                message = format!("Failed to list container images on '{host_name}'.");
            }
        }
        ContainerEngineAction::RemoveImage => {
            let raw_image = req.image.as_deref().unwrap_or("");
            let valid_image =
                validate_container_image(raw_image).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
            let Some(runtime) = caps_before.container_runtime.as_deref() else {
                let note = caps_before
                    .container_engine_note
                    .as_deref()
                    .unwrap_or("start Docker Desktop, WSL 2 Docker, Colima, or Podman first");
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!("Docker isn't running on '{host_name}': {note}"),
                ));
            };
            let (ok, out) = run_container_runtime_subcommand(
                runtime,
                caps_before.container_docker_host.as_deref(),
                &["image", "rm", valid_image],
                Duration::from_secs(60),
            )
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
            if !out.trim().is_empty() {
                output_parts.push(out.trim().to_string());
            }
            action_ok = ok;
            message = if action_ok {
                format!("Removed container image '{valid_image}' on '{host_name}'.")
            } else {
                format!(
                    "Failed to remove container image '{valid_image}' on '{host_name}' (if another container is using it, wait for it to finish)."
                )
            };
        }
        ContainerEngineAction::PruneImages => {
            let Some(runtime) = caps_before.container_runtime.as_deref() else {
                let note = caps_before
                    .container_engine_note
                    .as_deref()
                    .unwrap_or("start Docker Desktop, WSL 2 Docker, Colima, or Podman first");
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!("Docker isn't running on '{host_name}': {note}"),
                ));
            };
            let (ok, out) = run_container_runtime_subcommand(
                runtime,
                caps_before.container_docker_host.as_deref(),
                &["image", "prune", "-f"],
                Duration::from_secs(60),
            )
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
            if !out.trim().is_empty() {
                output_parts.push(out.trim().to_string());
            }
            action_ok = ok;
            message = if action_ok {
                format!("Pruned dangling container image layers on '{host_name}'.")
            } else {
                format!("Failed to prune dangling container images on '{host_name}'.")
            };
        }
    }

    let caps_final = state.compute.probe_local_capabilities();
    if !req.action.is_read_only() {
        let _ = state.store.append_event(
            "compute.container_engine_changed",
            Some(infra_id.to_string()),
            req.project_id.clone(),
            json!({
                "infra_id": infra_id,
                "action": req.action,
                "profile": profile,
                "image": req.image,
                "ok": action_ok,
                "container_engine_running": caps_final.container_engine_running,
                "container_runtime": caps_final.container_runtime,
                "requester": req.requester_entity_id,
            }),
        );
    }

    Ok(ContainerEngineResponse {
        ok: action_ok,
        infra_id: infra_id.to_string(),
        host_name: host_name.to_string(),
        os: std::env::consts::OS.to_string(),
        action: req.action,
        profile,
        container_engine_running: caps_final.container_engine_running,
        container_runtime: caps_final.container_runtime,
        docker_host: caps_final.container_docker_host,
        brew_available: resolve_host_binary("brew").is_some(),
        colima_available: resolve_host_binary("colima").is_some(),
        lima_available: resolve_host_binary("limactl").is_some(),
        docker_cli_installed: resolve_host_binary("docker").is_some(),
        podman_cli_installed: resolve_host_binary("podman").is_some(),
        configured_cpus: Some(cpus),
        configured_memory_gb: Some(memory_gb),
        configured_disk_gb: Some(disk_gb),
        images,
        message,
        output_tail: output_parts.join("\n\n"),
    })
}

/// Manage a MetroDeck-provided container engine on a local or remote Operator Fleet host.
pub async fn manage_container_engine(
    state: &AppState,
    req: ContainerEngineRequest,
    operator_bypass: bool,
) -> Result<ContainerEngineResponse, (StatusCode, String)> {
    manage_container_engine_inner(state, req, operator_bypass, None, None).await
}

async fn manage_container_engine_inner(
    state: &AppState,
    req: ContainerEngineRequest,
    operator_bypass: bool,
    verified_delegated: Option<ComputeDelegatedGrant>,
    remote_caller_host_label: Option<String>,
) -> Result<ContainerEngineResponse, (StatusCode, String)> {
    let infra_id = validate_infra_id(&req.infra_id)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?
        .to_string();
    let _ = validate_container_profile(req.profile.as_deref())
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    if req.action == ContainerEngineAction::RemoveImage {
        validate_container_image(req.image.as_deref().unwrap_or(""))
            .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    } else if let Some(ref img) = req.image {
        validate_container_image(img).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    }

    let (is_local, infra_name, policy, remote_spec) = if infra_id == "local-pc" {
        let cfg = get_local_infra_config(state);
        (
            true,
            local_host_display_name(state),
            cfg.compute_policy,
            None,
        )
    } else {
        let spec = state
            .store
            .get_managed_infra(&infra_id)
            .map_err(|_| (StatusCode::NOT_FOUND, format!("unknown infra_id '{infra_id}'")))?;
        let is_self = spec.mode == ManagedInfraMode::LocalHosted
            || crate::infra_registry::is_self_machine_infra(state, &spec);
        (
            is_self,
            spec.name.clone(),
            spec.compute_policy.clone(),
            if is_self { None } else { Some(spec) },
        )
    };

    let is_mutating = !req.action.is_read_only();
    let is_image_cleanup = req.action.is_image_cleanup();
    if is_mutating {
        let (accepting, avail_reason) = policy.availability();
        if !accepting {
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                format!(
                    "host_paused_or_cut_off: '{infra_name}' is not accepting container engine changes ({avail_reason})"
                ),
            ));
        }
    } else if !operator_bypass {
        // Security (CAP-R8-H4): Non-operator `status` / `list_images` queries must respect the
        // Kill Switch, `catalog_visible`, and `catalog_requires_approval` (requiring `Catalog`,
        // `IsolatedBuild`, or `ContainerEngineSetup` authorization).
        if policy.kill_switch_engaged || policy.compute_mode == HostComputeMode::Paused {
            let (_, avail_reason) = policy.availability();
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                format!(
                    "host_paused_or_cut_off: '{infra_name}' is cut off/paused ({avail_reason})"
                ),
            ));
        }
        if !policy.catalog_visible {
            return Err((
                StatusCode::FORBIDDEN,
                format!(
                    "permission_required: host '{infra_name}' is not visible in the agent catalog"
                ),
            ));
        }
        let strict_mode = remote_spec.as_ref().is_some_and(|s| s.strict_mode);
        if policy.catalog_requires_approval || strict_mode {
            let cat_dec = check_compute_authorization(
                state,
                req.requester_entity_id.as_deref(),
                req.project_id.as_deref(),
                ComputeAccessTier::Catalog,
                Some(&infra_id),
            );
            let iso_dec = check_compute_authorization(
                state,
                req.requester_entity_id.as_deref(),
                req.project_id.as_deref(),
                ComputeAccessTier::IsolatedBuild,
                Some(&infra_id),
            );
            let ce_dec = check_compute_authorization(
                state,
                req.requester_entity_id.as_deref(),
                req.project_id.as_deref(),
                ComputeAccessTier::ContainerEngineSetup,
                Some(&infra_id),
            );
            let explicit_deny = (cat_dec.effect == PolicyEffect::Deny
                && cat_dec.matched_rule_id.is_some())
                || (iso_dec.effect == PolicyEffect::Deny && iso_dec.matched_rule_id.is_some())
                || (ce_dec.effect == PolicyEffect::Deny && ce_dec.matched_rule_id.is_some());
            let auto_iso = host_auto_allows_isolated_build(
                state,
                &policy,
                strict_mode,
                req.requester_entity_id.as_deref(),
                req.project_id.as_deref(),
                &infra_id,
            );
            let spicy_cat = spicy_auto_allows_catalog(
                state,
                &policy,
                strict_mode,
                req.requester_entity_id.as_deref(),
                req.project_id.as_deref(),
                &infra_id,
            );
            let allowed = !explicit_deny
                && (cat_dec.effect == PolicyEffect::Allow
                    || iso_dec.effect == PolicyEffect::Allow
                    || ce_dec.effect == PolicyEffect::Allow
                    || auto_iso
                    || spicy_cat);
            if !allowed {
                return Err((
                    StatusCode::FORBIDDEN,
                    format!(
                        "permission_required: inspecting container engine status/images on '{infra_id}' requires 'catalog', 'isolated_build', or 'container_engine_setup' access — call operator_fleet_request_access(access_tier='catalog', infra_id='{infra_id}', reason='...') first"
                    ),
                ));
            }
        }
    }

    let mut matched_rule_for_delegation: Option<(PermissionRule, ComputeAccessTier)> = None;
    let mut auto_allowed_image_cleanup = false;
    if !operator_bypass && is_mutating {
        let strict_mode = remote_spec.as_ref().is_some_and(|s| s.strict_mode);
        let ce_dec = check_compute_authorization(
            state,
            req.requester_entity_id.as_deref(),
            req.project_id.as_deref(),
            ComputeAccessTier::ContainerEngineSetup,
            Some(&infra_id),
        );
        let iso_dec = if is_image_cleanup {
            Some(check_compute_authorization(
                state,
                req.requester_entity_id.as_deref(),
                req.project_id.as_deref(),
                ComputeAccessTier::IsolatedBuild,
                Some(&infra_id),
            ))
        } else {
            None
        };
        let explicit_local_deny = (ce_dec.effect == PolicyEffect::Deny
            && ce_dec.matched_rule_id.is_some())
            || iso_dec
                .as_ref()
                .is_some_and(|d| d.effect == PolicyEffect::Deny && d.matched_rule_id.is_some());

        if let Some(ref delegated) = verified_delegated {
            if explicit_local_deny {
                return Err((
                    StatusCode::FORBIDDEN,
                    format!(
                        "permission_required on host '{}': explicitly denied by local policy ({})",
                        remote_caller_host_label.as_deref().unwrap_or(&infra_name),
                        ce_dec.reason
                    ),
                ));
            }
            let delegated_tier = if is_image_cleanup
                && delegated.access_tier == ComputeAccessTier::IsolatedBuild
            {
                ComputeAccessTier::IsolatedBuild
            } else {
                ComputeAccessTier::ContainerEngineSetup
            };
            let delegated_dec = check_compute_authorization(
                state,
                Some(&delegated.requester_entity_id),
                delegated.project_id.as_deref(),
                delegated_tier,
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
        } else if !explicit_local_deny && ce_dec.effect == PolicyEffect::Allow {
            if let Some(ref rid) = ce_dec.matched_rule_id {
                matched_rule_for_delegation = state
                    .store
                    .list_permission_rules()
                    .ok()
                    .and_then(|rules| rules.into_iter().find(|r| r.id == *rid))
                    .map(|r| (r, ComputeAccessTier::ContainerEngineSetup));
            }
        } else if !explicit_local_deny
            && iso_dec
                .as_ref()
                .is_some_and(|d| d.effect == PolicyEffect::Allow)
        {
            if let Some(ref rid) = iso_dec.as_ref().and_then(|d| d.matched_rule_id.clone()) {
                matched_rule_for_delegation = state
                    .store
                    .list_permission_rules()
                    .ok()
                    .and_then(|rules| rules.into_iter().find(|r| r.id == *rid))
                    .map(|r| (r, ComputeAccessTier::IsolatedBuild));
            }
        } else if !explicit_local_deny
            && is_image_cleanup
            && host_auto_allows_isolated_build(
                state,
                &policy,
                strict_mode,
                req.requester_entity_id.as_deref(),
                req.project_id.as_deref(),
                &infra_id,
            )
        {
            auto_allowed_image_cleanup = true;
        } else {
            let needed_tier = if is_image_cleanup {
                "isolated_build' or 'container_engine_setup"
            } else {
                "container_engine_setup"
            };
            if let Some(ref host_label) = remote_caller_host_label {
                return Err((
                    StatusCode::FORBIDDEN,
                    format!(
                        "permission_required on host '{host_label}': {} — host '{host_label}' has no active allow rule or valid delegated {needed_tier} approval",
                        ce_dec.reason
                    ),
                ));
            }
            let request_tier = if is_image_cleanup {
                "isolated_build"
            } else {
                "container_engine_setup"
            };
            return Err((
                StatusCode::FORBIDDEN,
                format!(
                    "permission_required: {} — call operator_fleet_request_access(access_tier='{request_tier}', infra_id='{infra_id}', reason='...') to request operator approval",
                    ce_dec.reason
                ),
            ));
        }
    }

    if is_local {
        return run_local_container_engine_action(state, &infra_id, &infra_name, &policy, &req)
            .await;
    }

    // Forward to remote Operator Fleet station over `/infra/v1/compute/container-engine`
    let spec = remote_spec.ok_or_else(|| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "missing remote infra spec".into(),
        )
    })?;
    let base = resolve_active_infra_base_url(state, &spec).await;
    let base = base.trim().trim_end_matches('/').to_string();
    if base.is_empty() || (!base.starts_with("http://") && !base.starts_with("https://")) {
        return Err((
            StatusCode::BAD_GATEWAY,
            format!("host '{}' has no reachable MetroDeck daemon endpoint", spec.name),
        ));
    }
    // Security (CMP-R8-H2): Use SSRF-hardened, redirect-disabled, DNS-pinned OIDC client.
    let http = build_verified_compute_http_client(&spec, &base, Duration::from_secs(660))
        .await
        .map_err(|e| (StatusCode::FORBIDDEN, e))?;
    let mut auth_token =
        resolve_infra_auth_token_fresh_for_endpoint(state, &spec, &base, false).await;
    let mut outbound = req.clone();
    outbound.infra_id = "local-pc".into();

    let mut resp_opt = None;
    for attempt in 0..2 {
        outbound.delegated_grant = if is_mutating {
            let requester_opt = req
                .requester_entity_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let (Some((rule, grant_tier)), Some(requester)) =
                (matched_rule_for_delegation.as_ref(), requester_opt)
            {
                let now = Utc::now();
                let target_host = state
                    .compute
                    .cached_remote_capabilities(&spec.id)
                    .map(|c| c.hostname)
                    .unwrap_or_else(|| spec.name.clone());
                let rule_exp = rule
                    .expires_at
                    .unwrap_or_else(|| now + chrono::Duration::seconds(1800));
                let mut grant = ComputeDelegatedGrant {
                    rule_id: rule.id.clone(),
                    approval_id: None,
                    requester_entity_id: requester.to_string(),
                    project_id: req.project_id.clone(),
                    target_infra_id: spec.id.clone(),
                    target_host,
                    access_tier: *grant_tier,
                    capability: grant_tier.capability_for(Some(&spec.id)),
                    approved_isolation: None,
                    issued_at: now,
                    expires_at: rule_exp,
                    jti: Some(generate_delegated_grant_jti()),
                    proof_expires_at: Some(
                        (now + chrono::Duration::seconds(MAX_DELEGATED_PROOF_WINDOW_SECS))
                            .min(rule_exp),
                    ),
                    request_binding_sha256: Some(compute_container_engine_binding_sha256(&outbound)),
                    signature: String::new(),
                };
                sign_delegated_compute_grant(&mut grant, auth_token.as_deref())
                    .map_err(|e| (StatusCode::FORBIDDEN, e))?;
                Some(grant)
            } else if auto_allowed_image_cleanup && is_image_cleanup {
                let now = Utc::now();
                let target_host = state
                    .compute
                    .cached_remote_capabilities(&spec.id)
                    .map(|c| c.hostname)
                    .unwrap_or_else(|| spec.name.clone());
                let exp = now + chrono::Duration::seconds(MAX_DELEGATED_PROOF_WINDOW_SECS);
                let mut grant = ComputeDelegatedGrant {
                    rule_id: format!("auto_img_{}", crate::short_id::random_hex(8)),
                    approval_id: None,
                    requester_entity_id: requester_opt.unwrap_or("operator").to_string(),
                    project_id: req.project_id.clone(),
                    target_infra_id: spec.id.clone(),
                    target_host,
                    access_tier: ComputeAccessTier::IsolatedBuild,
                    capability: ComputeAccessTier::IsolatedBuild.capability_for(Some(&spec.id)),
                    approved_isolation: None,
                    issued_at: now,
                    expires_at: exp,
                    jti: Some(generate_delegated_grant_jti()),
                    proof_expires_at: Some(exp),
                    request_binding_sha256: Some(compute_container_engine_binding_sha256(&outbound)),
                    signature: String::new(),
                };
                sign_delegated_compute_grant(&mut grant, auth_token.as_deref())
                    .map_err(|e| (StatusCode::FORBIDDEN, e))?;
                Some(grant)
            } else {
                None
            }
        } else {
            None
        };

        let mut http_req = http
            .post(format!("{base}/infra/v1/compute/container-engine"))
            .json(&outbound);
        if let Some(tok) = auth_token.as_deref() {
            http_req = http_req.bearer_auth(tok);
        }
        let resp = http_req.send().await.map_err(|e| {
            let clean = crate::mcp::redact_sensitive_error_text(&e.without_url().to_string());
            (
                StatusCode::BAD_GATEWAY,
                format!("remote /infra/v1/compute/container-engine transport error: {clean}"),
            )
        })?;
        if attempt == 0
            && effective_infra_auth_mode(&spec) == InfraAuthMode::Oidc
            && resp.status() == StatusCode::UNAUTHORIZED
        {
            if let Some(fresh) =
                resolve_infra_auth_token_fresh_for_endpoint(state, &spec, &base, true).await
            {
                if auth_token.as_deref() != Some(fresh.as_str()) {
                    auth_token = Some(fresh);
                    continue;
                }
            }
        }
        resp_opt = Some(resp);
        break;
    }

    let resp = resp_opt.ok_or_else(|| {
        (
            StatusCode::BAD_GATEWAY,
            format!("no response from '{}' container-engine endpoint", spec.name),
        )
    })?;
    let status_code = resp.status();
    let body_bytes = crate::net_security::read_bounded_response_bytes(resp, 2 * 1024 * 1024)
        .await
        .map_err(|e| {
            (
                StatusCode::BAD_GATEWAY,
                format!("remote container-engine response error from '{}': {e}", spec.name),
            )
        })?;
    let body_text = String::from_utf8_lossy(&body_bytes).into_owned();
    if !status_code.is_success() {
        let err_msg = serde_json::from_str::<Value>(&body_text)
            .ok()
            .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(String::from))
            .unwrap_or_else(|| body_text.chars().take(400).collect());
        return Err((
            StatusCode::from_u16(status_code.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
            err_msg,
        ));
    }
    let parsed: ContainerEngineResponse = serde_json::from_str(&body_text).map_err(|e| {
        (
            StatusCode::BAD_GATEWAY,
            format!("invalid container-engine response from '{}': {e}", spec.name),
        )
    })?;
    // Refresh remote capabilities cache promptly if the engine state changed.
    if is_mutating {
        state
            .compute
            .remote_caps_cache
            .lock()
            .unwrap()
            .remove(&spec.id);
        let _ = fetch_remote_capabilities(state, &spec, &http).await;
    }
    Ok(parsed)
}

/// `POST /api/v1/compute/container-engine` — Operator-authenticated API to inspect or manage
/// MetroDeck's container engine on this host or a remote Operator Fleet host.
pub async fn api_manage_container_engine(
    State(state): State<AppState>,
    verified_op: Option<axum::Extension<crate::auth::VerifiedOperatorAuth>>,
    Json(req): Json<ContainerEngineRequest>,
) -> Result<Json<ContainerEngineResponse>, (StatusCode, Json<Value>)> {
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
                "error": "verified operator authentication is required on /api/v1/compute/container-engine when daemon auth is enabled"
            })),
        ));
    }
    let operator_bypass = if auth_enabled {
        verified_op.is_some() && !is_agent
    } else {
        !is_agent
    };
    manage_container_engine(&state, req, operator_bypass)
        .await
        .map(Json)
        .map_err(|(status, err)| (status, Json(json!({ "ok": false, "error": err }))))
}

/// `POST /infra/v1/compute/container-engine` — Authenticated remote peer endpoint to inspect or
/// manage this host's container engine (mutating actions require a valid signed
/// `ComputeDelegatedGrant` with `access_tier = container_engine_setup` or local policy allow).
pub async fn infra_v1_compute_container_engine(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(mut req): Json<ContainerEngineRequest>,
) -> Result<Json<ContainerEngineResponse>, (StatusCode, Json<Value>)> {
    let tenant = check_local_infra_auth(&state, &headers).await?;
    let host_label = local_host_display_name(&state);

    let local_cfg = get_local_infra_config(&state);
    if local_cfg.compute_policy.kill_switch_engaged {
        let (_, avail_reason) = local_cfg.compute_policy.availability();
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "ok": false,
                "error": format!(
                    "host_paused_or_cut_off: '{host_label}' has emergency kill switch engaged ({avail_reason})"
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

    let incoming_requester = req.requester_entity_id.clone();
    let incoming_grant = req.delegated_grant.take();
    let verified_delegated = if !req.action.is_read_only() {
        let (accepting, avail_reason) = local_cfg.compute_policy.availability();
        if !accepting {
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "ok": false,
                    "error": format!(
                        "host_paused_or_cut_off: '{host_label}' is not accepting container engine changes ({avail_reason})"
                    )
                })),
            ));
        }
        if let Some(grant) = incoming_grant {
            let expected_binding = compute_container_engine_binding_sha256(&req);
            let expected_tier = if req.action.is_image_cleanup()
                && grant.access_tier == ComputeAccessTier::IsolatedBuild
            {
                ComputeAccessTier::IsolatedBuild
            } else {
                ComputeAccessTier::ContainerEngineSetup
            };
            verify_delegated_compute_grant(
                &state,
                &grant,
                expected_tier,
                incoming_requester.as_deref(),
                provided_bearer.as_deref(),
                Some(expected_binding.as_str()),
                Some(tenant.as_str()),
            )
            .map_err(|(status, err)| (status, Json(json!({ "ok": false, "error": err }))))?;
            Some(grant)
        } else {
            None
        }
    } else {
        None
    };

    // Security (CMP-R8-H3): Unconditionally sanitize incoming identity fields so a remote peer
    // cannot spoof a local agent entity ID or project_id (mirroring `sanitize_remote_compute_exec_request`).
    req.infra_id = "local-pc".into();
    req.requester_entity_id = Some(format!("infra-peer:{tenant}"));
    req.project_id = None;
    req.delegated_grant = None;
    let is_read_only = req.action.is_read_only();
    manage_container_engine_inner(&state, req, is_read_only, verified_delegated, Some(host_label))
        .await
        .map(Json)
        .map_err(|(status, err)| (status, Json(json!({ "ok": false, "error": err }))))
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
                priority: ComputeJobPriority::Normal,
                cache_volume: None,
                sync_dry_run: false,
                sync_commit: None,
                sync_archive_path: None,
                workspace_archive_b64: None,
                delegated_grant: None,
                cleanup_image: false,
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
                allocation_mode: metrodeck_protocol::SessionAllocationMode::SharedHost,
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
                priority: ComputeJobPriority::Normal,
                cache_volume: None,
                sync_dry_run: false,
                sync_commit: None,
                sync_archive_path: None,
                workspace_archive_b64: None,
                delegated_grant: None,
                cleanup_image: false,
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
            allocation_mode: metrodeck_protocol::SessionAllocationMode::SharedHost,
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
            priority: ComputeJobPriority::Normal,
            cache_volume: None,
            sync_dry_run: false,
            sync_commit: None,
            sync_archive_path: None,
            workspace_archive_b64: None,
            delegated_grant: None,
            cleanup_image: false,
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

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[tokio::test]
    async fn a_finished_local_job_leaves_no_programs_files_or_markers_behind() {
        let data = std::env::temp_dir().join(format!("mdt-job-leaks-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&data).unwrap();
        let config = crate::state::AppConfig {
            db_path: data.join("metrodeck.db"),
            credentials_dir: data.join("credentials"),
            workspaces_dir: data.join("workspaces"),
            ..crate::state::AppConfig::default()
        };
        std::fs::write(&config.db_path, b"daemon database").unwrap();
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(config, store);
        let root = local_compute_root_dir(&state);
        let sibling = root.join("jobs").join("cjob_someone_else");
        std::fs::create_dir_all(&sibling).unwrap();
        std::fs::write(sibling.join("secret.txt"), b"another job's output").unwrap();

        let db = data.join("metrodeck.db");
        let command = format!(
            "mkdir -p ro/inner && touch ro/inner/f && chmod 500 ro/inner ro; \
             (sleep 300 &); nohup sleep 301 >/dev/null 2>&1 & \
             if cat '{db}' >/dev/null 2>&1; then echo db=visible; else echo db=hidden; fi; \
             if cat '{sib}' >/dev/null 2>&1; then echo sibling=visible; else echo sibling=hidden; fi; \
             echo tag=$METRODECK_COMPUTE_JOB",
            db = db.display(),
            sib = sibling.join("secret.txt").display(),
        );
        let job = start_compute_job(
            &state,
            ComputeExecRequest {
                infra_id: "local-pc".into(),
                command,
                access_tier: ComputeAccessTier::IsolatedBuild,
                isolation: ComputeIsolationMode::SandboxDir,
                sync_workspace: ComputeWorkspaceSyncMode::None,
                workdir: None,
                container_image: None,
                timeout_secs: Some(30),
                env: BTreeMap::new(),
                fetch_artifacts: vec![],
                project_id: None,
                requester_entity_id: None,
                workspace_patch: None,
                wait: true,
                max_cpus: None,
                max_memory_mb: None,
                max_disk_mb: None,
                priority: ComputeJobPriority::Normal,
                cache_volume: None,
                sync_dry_run: false,
                sync_commit: None,
                sync_archive_path: None,
                workspace_archive_b64: None,
                delegated_grant: None,
                cleanup_image: false,
            },
            true,
        )
        .await
        .expect("operator job starts");
        assert_eq!(job.status, ComputeJobStatus::Succeeded, "{job:?}");
        assert!(
            job.stdout_tail.contains(&format!("tag={}", job.job_id)),
            "{}",
            job.stdout_tail
        );
        let os_sandboxed = job
            .isolation_details
            .as_ref()
            .map(|d| serde_json::to_string(d).unwrap_or_default())
            .is_some_and(|d| {
                d.contains("seatbelt") || d.contains("bwrap") || d.contains("bubblewrap")
            });
        if os_sandboxed {
            assert!(job.stdout_tail.contains("db=hidden"), "{}", job.stdout_tail);
            assert!(
                job.stdout_tail.contains("sibling=hidden"),
                "{}",
                job.stdout_tail
            );
        }

        let job_dir = root.join("jobs").join(&job.job_id);
        for _ in 0..100 {
            if !job_dir.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            !job_dir.exists(),
            "the job folder, read-only parts included, is removed"
        );
        assert!(
            !root
                .join("running")
                .join(format!("{}.json", job.job_id))
                .exists()
        );
        assert!(
            !root
                .join("seatbelt")
                .join(format!("{}.sb", job.job_id))
                .exists()
        );
        let started = std::time::SystemTime::now() - Duration::from_secs(120);
        assert!(
            crate::compute_cleanup::find_job_processes(&job.job_id, &job_dir, started).is_empty(),
            "background programs the job started are stopped"
        );
        let _ = std::fs::remove_dir_all(&data);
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
                priority: ComputeJobPriority::Normal,
                cache_volume: None,
                sync_dry_run: false,
                sync_commit: None,
                sync_archive_path: None,
                workspace_archive_b64: None,
                delegated_grant: None,
                cleanup_image: false,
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
                priority: ComputeJobPriority::Normal,
                cache_volume: None,
                sync_dry_run: false,
                sync_commit: None,
                sync_archive_path: None,
                workspace_archive_b64: None,
                delegated_grant: None,
                cleanup_image: false,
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
            fetch_artifacts: vec![
                "target/release/bin".into(),
                "../etc/passwd".into(),
                "/etc/shadow".into(),
            ],
            project_id: Some("secret-project".into()),
            requester_entity_id: Some("spoofed-local-admin-agent".into()),
            workspace_patch: Some("diff --git a/x b/x\n".into()),
            wait: true,
            max_cpus: None,
            max_memory_mb: None,
            max_disk_mb: None,
            priority: ComputeJobPriority::Normal,
            cache_volume: Some("ore-cargo-target".into()),
            sync_dry_run: false,
            sync_commit: None,
            sync_archive_path: None,
            workspace_archive_b64: Some("H4sIAAAAAAAA/w==".into()),
            delegated_grant: None,
            cleanup_image: false,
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
        // Valid relative artifact paths are preserved (packed in-memory from sandbox_dir),
        // while traversal and absolute paths are unconditionally stripped.
        assert_eq!(req.fetch_artifacts, vec!["target/release/bin".to_string()]);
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
            ..Default::default()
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
                workload_kind: None,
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

    #[test]
    fn a_job_cannot_see_the_daemons_folders_other_jobs_or_the_owners_secrets() {
        let data = Path::new("/Users/devuser/.local/share/metrodeck");
        let job = data.join("compute-sandboxes/jobs/cjob_1");
        let sbpl = build_macos_seatbelt_profile(
            &job,
            None,
            Some(Path::new("/Users/devuser")),
            &[data.to_path_buf()],
        );
        let pos = |needle: &str| {
            sbpl.find(needle)
                .unwrap_or_else(|| panic!("missing {needle} in:\n{sbpl}"))
        };
        let hide_data = pos(
            "(deny file-read* file-write* (subpath \"/Users/devuser/.local/share/metrodeck\"))",
        );
        let allow_job = pos(
            "(allow file-read* file-write* (subpath \"/Users/devuser/.local/share/metrodeck/compute-sandboxes/jobs/cjob_1\"))",
        );
        assert!(
            hide_data < allow_job,
            "the job's own folder must be re-allowed after the data folder is hidden"
        );
        let deny_all_writes = pos("(deny file-write*)");
        assert!(deny_all_writes < allow_job);
        pos("(allow file-write* (literal \"/dev/null\") (literal \"/dev/tty\") (literal \"/dev/zero\"))");
        pos("(deny file-read* file-write* (subpath \"/Users/devuser/.claude\"))");
        pos("(deny file-read* file-write* (literal \"/Users/devuser/.claude.json\"))");
        pos("(deny file-read* file-write* (subpath \"/Users/devuser/Library/Application Support\"))");
        pos("(deny file-read* file-write* (subpath \"/Users/devuser/Library/LaunchAgents\"))");
        pos("(deny file-read* file-write* (subpath \"/Users/devuser/.local/bin\"))");
        pos("(deny file-read* file-write* (literal \"/Users/devuser/.zshrc\"))");
        pos("(deny file-read* file-write* (literal \"/Users/devuser/.bashrc\"))");
        pos("(deny file-read* file-write* (literal \"/Users/devuser/.profile\"))");
        pos("(deny file-read* file-write* (literal \"/Users/devuser/.netrc\"))");
        pos("(deny file-read* file-write* (literal \"/Users/devuser/.git-credentials\"))");
        pos("(deny file-read* file-write* (literal \"/Users/devuser/.npmrc\"))");

        // Linux (CMP-R8-H1): ALWAYS mounts `--tmpfs $HOME` FIRST (even when sandbox_dir lives
        // inside $HOME), followed by explicit `--tmpfs` on daemon/credentials/env dirs.
        let home = Path::new("/home/devuser");
        let ldata = home.join(".local/share/metrodeck");
        let lenv = ldata.join("compute-sandboxes/env");
        let ljob = ldata.join("compute-sandboxes/jobs/cjob_1");
        let present = |p: &Path| -> Option<bool> {
            match p.to_str()? {
                "/home/devuser"
                | "/home/devuser/.local/share/metrodeck"
                | "/home/devuser/.local/share/metrodeck/compute-sandboxes/env" => Some(true),
                _ => None,
            }
        };
        let args: Vec<String> =
            bwrap_hide_args(&ljob, Some(home), &[ldata.clone(), lenv.clone()], present)
                .into_iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
        assert_eq!(
            args,
            vec![
                "--tmpfs",
                "/home/devuser",
                "--tmpfs",
                "/home/devuser/.local/share/metrodeck",
                "--tmpfs",
                "/home/devuser/.local/share/metrodeck/compute-sandboxes/env",
            ]
        );
        // A sandbox outside home also hides all of home first.
        let outside = bwrap_hide_args(Path::new("/srv/jobs/cjob_1"), Some(home), &[], present);
        assert_eq!(
            outside,
            vec![std::ffi::OsString::from("--tmpfs"), "/home/devuser".into()]
        );

        // The daemon's folders (including compute_root/env) are hidden, but never home itself or `/`.
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(
            crate::state::AppConfig {
                db_path: PathBuf::from("/home/devuser/.local/share/metrodeck/metrodeck.db"),
                credentials_dir: PathBuf::from("/home/devuser"),
                workspaces_dir: PathBuf::from("/"),
                ..crate::state::AppConfig::default()
            },
            store,
        );
        let hidden = sandbox_hidden_daemon_dirs(&state, Some(home));
        assert!(hidden.contains(&PathBuf::from("/home/devuser/.local/share/metrodeck")));
        assert!(hidden.contains(&PathBuf::from(
            "/home/devuser/.local/share/metrodeck/compute-sandboxes/env"
        )));
        assert!(!hidden.contains(&PathBuf::from("/home/devuser")));
        assert!(!hidden.contains(&PathBuf::from("/")));
    }

    #[tokio::test]
    async fn the_audit_shows_the_newest_compute_events_however_many_other_events_there_are() {
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(crate::state::AppConfig::default(), store);
        let _ = state.store.append_event(
            "compute.job_started",
            None,
            None,
            json!({"job_id": "cjob_old"}),
        );
        for i in 0..600 {
            let _ = state
                .store
                .append_event("entity.status_changed", None, None, json!({"i": i}));
        }
        let _ = state.store.append_event(
            "compute.job_finished",
            None,
            None,
            json!({"job_id": "cjob_new"}),
        );
        let Json(body) = api_compute_audit(State(state)).await;
        let audit = body["audit"].as_array().unwrap();
        assert_eq!(audit.len(), 2);
        assert_eq!(audit[0]["payload"]["job_id"], "cjob_new", "newest first");
        assert_eq!(audit[1]["payload"]["job_id"], "cjob_old");
    }

    #[test]
    fn a_draining_machine_refuses_new_jobs_until_it_accepts_again() {
        let m = ComputeManager::new();
        assert!(!m.is_draining());
        m.begin_drain();
        assert!(m.is_draining());
        m.end_drain();
        assert!(!m.is_draining());
    }

    #[test]
    fn jobs_share_the_machines_combined_budget() {
        let mut policy = ComputeHostPolicy::default();
        policy.total_cpu_pct = Some(50);
        policy.total_memory_mb = Some(24_576);
        policy.total_disk_mb = Some(100_000);
        let budget = HostJobBudget::from_policy(&policy, 16.0);
        assert_eq!(budget.cpus, Some(8.0));
        assert!(budget.is_limited());
        assert!(!HostJobBudget::from_policy(&ComputeHostPolicy::default(), 16.0).is_limited());

        let ask = |cpus, mem, named| JobResourceAsk {
            cpus,
            memory_mb: mem,
            disk_mb: 65_536,
            memory_named: named,
            disk_named: false,
        };
        let idle = HostJobBudgetUsage::default();
        assert_eq!(
            fit_job_into_budget(&budget, &idle, &ask(12.0, 16_384, false)).unwrap(),
            (8.0, 16_384, 65_536),
            "CPU is trimmed to the budget"
        );
        let busy = HostJobBudgetUsage { jobs: 1, cpus: 6.0, memory_mb: 16_384, disk_mb: 65_536 };
        // An unnamed amount takes what is left.
        assert_eq!(
            fit_job_into_budget(&budget, &busy, &ask(4.0, 16_384, false)).unwrap(),
            (2.0, 8_192, 34_464)
        );
        // A named amount that does not fit waits instead of being cut short.
        let err = fit_job_into_budget(&budget, &busy, &ask(4.0, 12_000, true)).unwrap_err();
        assert!(err.contains("asks for 12000 MiB of memory but only 8192"), "{err}");
        assert!(err.contains("try again"), "{err}");
        // A full machine turns jobs away.
        let full = HostJobBudgetUsage { jobs: 2, cpus: 8.0, memory_mb: 24_576, disk_mb: 100_000 };
        assert!(fit_job_into_budget(&budget, &full, &ask(1.0, 1024, false)).is_err());
        // No combined limit: the job's own limits stand.
        assert_eq!(
            fit_job_into_budget(&HostJobBudget::default(), &full, &ask(12.0, 16_384, true)).unwrap(),
            (12.0, 16_384, 65_536)
        );
    }

    #[test]
    fn a_jobs_share_is_held_while_it_runs_and_given_back_after() {
        let m = ComputeManager::new();
        let budget = HostJobBudget { cpus: Some(8.0), memory_mb: Some(16_384), disk_mb: None };
        let ask = JobResourceAsk { cpus: 6.0, memory_mb: 12_000, disk_mb: 1024, memory_named: true, disk_named: false };
        let (_, first) = m.reserve_job_budget("cjob_1", "local-pc", &budget, &ask).unwrap();
        assert_eq!(m.budget_in_use("local-pc").jobs, 1);
        assert_eq!(m.budget_in_use("other").jobs, 0, "budgets are per machine");
        assert!(m.reserve_job_budget("cjob_2", "local-pc", &budget, &ask).is_err());
        drop(first);
        assert_eq!(m.budget_in_use("local-pc"), HostJobBudgetUsage::default());
        assert!(m.reserve_job_budget("cjob_2", "local-pc", &budget, &ask).is_ok());
    }

    #[test]
    fn a_policy_patch_sets_and_clears_the_combined_budget() {
        let mut policy = ComputeHostPolicy::default();
        let set: UpdateComputePolicyRequest = serde_json::from_value(json!({
            "total_cpu_pct": 150, "total_memory_mb": 32768, "total_disk_mb": 204800, "max_memory_mb": 8192
        }))
        .unwrap();
        apply_compute_policy_patch(&mut policy, &set);
        assert_eq!(policy.total_cpu_pct, Some(100));
        assert_eq!(policy.total_memory_mb, Some(32_768));
        assert_eq!(policy.total_disk_mb, Some(204_800));
        assert_eq!(policy.max_memory_mb, Some(8192));
        // Leaving a field out keeps it.
        let untouched: UpdateComputePolicyRequest =
            serde_json::from_value(json!({ "max_concurrent_jobs": 3 })).unwrap();
        apply_compute_policy_patch(&mut policy, &untouched);
        assert_eq!(policy.total_memory_mb, Some(32_768));
        // `null` clears it (it used to be read as "left out").
        let clear: UpdateComputePolicyRequest = serde_json::from_value(json!({
            "total_cpu_pct": null, "total_memory_mb": null, "total_disk_mb": null, "max_memory_mb": null
        }))
        .unwrap();
        apply_compute_policy_patch(&mut policy, &clear);
        assert_eq!(policy.total_cpu_pct, None);
        assert_eq!(policy.total_memory_mb, None);
        assert_eq!(policy.total_disk_mb, None);
        assert_eq!(policy.max_memory_mb, None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_job_that_does_not_fit_the_machines_budget_is_told_to_try_again() {
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(crate::state::AppConfig::default(), store);
        let patch: UpdateComputePolicyRequest =
            serde_json::from_value(json!({ "total_memory_mb": 4096, "max_concurrent_jobs": 4 })).unwrap();
        update_local_compute_policy(&state, &patch).unwrap();
        let req = |command: &str, mem: u64, wait: bool| ComputeExecRequest {
            infra_id: "local-pc".into(),
            command: command.into(),
            access_tier: ComputeAccessTier::IsolatedBuild,
            isolation: ComputeIsolationMode::SandboxDir,
            sync_workspace: ComputeWorkspaceSyncMode::None,
            workdir: None,
            container_image: None,
            timeout_secs: Some(30),
            env: BTreeMap::new(),
            fetch_artifacts: vec![],
            project_id: None,
            requester_entity_id: None,
            workspace_patch: None,
            wait,
            max_cpus: None,
            max_memory_mb: Some(mem),
            max_disk_mb: None,
            priority: ComputeJobPriority::Normal,
            cache_volume: None,
            sync_dry_run: false,
            sync_commit: None,
            sync_archive_path: None,
            workspace_archive_b64: None,
            delegated_grant: None,
            cleanup_image: false,
        };
        let first = start_compute_job(&state, req("sleep 2", 3000, false), true)
            .await
            .expect("first job fits");
        assert_eq!(first.effective_memory_mb, Some(3000));
        assert_eq!(state.compute.budget_in_use("local-pc").memory_mb, 3000);
        let err = start_compute_job(&state, req("true", 2000, false), true)
            .await
            .unwrap_err();
        assert_eq!(err.0, StatusCode::TOO_MANY_REQUESTS, "{}", err.1);
        assert!(err.1.contains("try again"), "{}", err.1);
        for _ in 0..100 {
            if state.compute.budget_in_use("local-pc").jobs == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(state.compute.budget_in_use("local-pc").jobs, 0, "the share comes back");
        let second = start_compute_job(&state, req("true", 2000, true), true)
            .await
            .expect("fits once the first job is done");
        assert_eq!(second.status, ComputeJobStatus::Succeeded, "{second:?}");
    }

    #[test]
    fn seatbelt_profile_windows_paths_and_tar_traversal_guards() {
        // 1. Seatbelt profile blocks sensitive user dirs while re-allowing sandbox + cache dirs
        let sbpl = build_macos_seatbelt_profile(
            Path::new("/Users/alice/Library/Application Support/metrodeck/compute-sandboxes/jobs/cjob_1"),
            Some(Path::new("/Users/alice/Library/Application Support/metrodeck/compute-sandboxes/volumes/p/c")),
            Some(Path::new("/Users/alice")),
            &[PathBuf::from("/Users/alice/Library/Application Support/metrodeck")],
        );
        assert!(sbpl.contains("(deny file-read* file-write* (subpath \"/Users/alice/.ssh\"))"));
        assert!(sbpl.contains("(deny file-read* file-write* (subpath \"/Users/alice/Documents\"))"));
        assert!(sbpl.contains("(deny file-read* file-write* (subpath \"/Users/alice/Library/Keychains\"))"));
        assert!(sbpl.contains("(allow file-read* file-write* (subpath \"/Users/alice/Library/Application Support/metrodeck/compute-sandboxes/jobs/cjob_1\"))"));

        // 2. Windows verbatim prefix stripping for Docker -v mounts
        assert_eq!(
            strip_windows_verbatim_prefix(Path::new(r"\\?\C:\Users\alice\sandbox")),
            r"C:\Users\alice\sandbox"
        );
        assert_eq!(
            strip_windows_verbatim_prefix(Path::new("/var/lib/metrodeck/sandbox")),
            "/var/lib/metrodeck/sandbox"
        );

        // 3. Tar archive extractor rejects `../` traversal and symlinks
        let mut evil_tar = Vec::new();
        write_ustar_header(&mut evil_tar, "../escape.txt", 4, 0o644).unwrap();
        evil_tar.extend_from_slice(b"evil");
        evil_tar.extend(std::iter::repeat_n(0u8, 508 + 1024));
        let err = inspect_or_extract_tar_bytes(&evil_tar, None, 1024 * 1024)
            .expect_err("path traversal tar entry must be rejected");
        assert!(err.contains("traversal"));

        let mut sym_tar = Vec::new();
        write_ustar_header(&mut sym_tar, "link.txt", 0, 0o777).unwrap();
        sym_tar[156] = b'2'; // symlink typeflag
        sym_tar.extend(std::iter::repeat_n(0u8, 1024));
        let err_sym = inspect_or_extract_tar_bytes(&sym_tar, None, 1024 * 1024)
            .expect_err("symlink tar entry must be rejected");
        assert!(err_sym.contains("link/device"));

        // 4. Local caps cache with CLI installed + stopped engine permits sandbox_dir
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(crate::state::AppConfig::default(), store);
        state.compute.set_local_caps_cache_for_test(ComputeCapabilities {
            arch: "aarch64".into(),
            os: "macos".into(),
            hostname: "MacBook".into(),
            cpu_cores: 12,
            toolchains: vec!["docker".into(), "rust".into()],
            gpu_name: None,
            gpu_vram_mb: None,
            docker_available: false,
            container_cli_installed: true,
            container_engine_running: false,
            container_runtime: None,
            container_docker_host: None,
            container_engine_note: Some("stopped".into()),
            bwrap_available: false,
            seatbelt_available: true,
            proxmox_available: false,
            lockai_available: false,
            probed_at: Utc::now(),
        });
        assert!(!host_has_running_container_engine(&state, "local-pc"));
    }

    #[test]
    fn cpu_time_parser_and_throttle_math_and_container_profile_validation() {
        assert_eq!(parse_ps_cputime_secs("0:01.50"), Some(1.5));
        assert_eq!(parse_ps_cputime_secs("02:30"), Some(150.0));
        assert_eq!(parse_ps_cputime_secs("1:02:03.25"), Some(3723.25));
        assert_eq!(parse_ps_cputime_secs("1-00:00:10"), Some(86_410.0));
        assert_eq!(parse_ps_cputime_secs(""), None);

        // Within 1.05x burst grace -> no throttle pause
        assert_eq!(compute_cpu_throttle_pause_ms(0.50, 0.25, 2.0), 0);
        // Burning 2.0 CPU-secs in 0.25s wall on a 2.0 CPU limit -> needs 1.0s total -> pause capped at 450ms
        assert_eq!(compute_cpu_throttle_pause_ms(2.0, 0.25, 2.0), 450);
        // Mild overshoot: 0.70 CPU-secs in 0.25s wall on 2.0 CPU limit -> 0.35s needed -> 100ms pause
        assert_eq!(compute_cpu_throttle_pause_ms(0.70, 0.25, 2.0), 100);

        // Default disk limit raised to 64 GiB so large builds / VM artifacts aren't capped at 10 GiB
        assert_eq!(DEFAULT_JOB_MEMORY_MB, 16_384);
        assert_eq!(DEFAULT_JOB_DISK_MB, 65_536);

        // Profile validation restricts to MetroDeck-owned profiles (`metrodeck` / `metrodeck-*`)
        // and prevents flag injection, traversal, or teardown of operator's `default` VM.
        assert_eq!(validate_container_profile(None).unwrap(), "metrodeck");
        assert_eq!(
            validate_container_profile(Some("MetroDeck-Build_1")).unwrap(),
            "metrodeck-build_1"
        );
        assert!(validate_container_profile(Some("default")).is_err());
        assert!(validate_container_profile(Some("My-Build_1")).is_err());
        assert!(validate_container_profile(Some("metrodeck-")).is_err());
        assert!(validate_container_profile(Some("--privileged")).is_err());
        assert!(validate_container_profile(Some("../escape")).is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn sandbox_dir_watchdog_enforces_memory_limit_and_kills_overshooting_process() {
        let tmp = std::env::temp_dir().join(format!("mdt-mem-enforced-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&tmp).unwrap();
        let (_tx, rx) = watch::channel(None);

        // Allocate ~96 MiB in Python inside a job capped at 32 MiB RSS -> watchdog must kill it!
        let mut cmd = Command::new("python3");
        cmd.args([
            "-c",
            "import time; buf = bytearray(96 * 1024 * 1024)\nfor i in range(0, len(buf), 4096): buf[i] = 1\ntime.sleep(10)",
        ]);
        let outcome = spawn_and_watch_command(
            cmd,
            Duration::from_secs(15),
            rx,
            None,
            Some(SandboxResourceLimits {
                max_cpus: 2.0,
                max_memory_mb: 32,
                max_disk_mb: 1024,
                sandbox_dir: tmp.clone(),
                cache_volume_dir: None,
                max_cache_mb: None,
                enforce_cpu_mem: true,
                container_cleanup: None,
                job_id: "cjob_mem".into(),
            }),
        )
        .await;
        assert_eq!(
            outcome.status,
            ComputeJobStatus::Failed,
            "expected memory watchdog kill, got: {outcome:?}"
        );
        assert_eq!(
            outcome.kill_reason.as_deref(),
            Some("memory_limit_exceeded"),
            "got outcome: {outcome:?}"
        );
        assert!(
            outcome
                .error
                .as_deref()
                .unwrap_or("")
                .contains("max_memory_mb"),
            "expected descriptive memory error, got: {:?}",
            outcome.error
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn container_engine_management_requires_approval_and_blocks_tier_escalation() {
        let tmp = std::env::temp_dir().join(format!("mdt-ce-test-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&tmp).unwrap();
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);

        // 1a. Unapproved agent `status` fails closed (403) when catalog_requires_approval=true (CAP-R8-H4)
        let (st_code, _) = manage_container_engine(
            &state,
            ContainerEngineRequest {
                infra_id: "local-pc".into(),
                action: ContainerEngineAction::Status,
                cpus: None,
                memory_gb: None,
                disk_gb: None,
                profile: None,
                image: None,
                requester_entity_id: Some("agt-ce-1".into()),
                project_id: None,
                delegated_grant: None,
            },
            false,
        )
        .await
        .expect_err("unapproved agent status must be denied when catalog_requires_approval=true");
        assert_eq!(st_code, StatusCode::FORBIDDEN);

        // 1b. Operator `status` works directly without permission rules
        let op_res = manage_container_engine(
            &state,
            ContainerEngineRequest {
                infra_id: "local-pc".into(),
                action: ContainerEngineAction::Status,
                cpus: None,
                memory_gb: None,
                disk_gb: None,
                profile: None,
                image: None,
                requester_entity_id: None,
                project_id: None,
                delegated_grant: None,
            },
            true,
        )
        .await
        .expect("operator container engine status should succeed");
        assert!(op_res.ok);
        assert_eq!(op_res.profile, "metrodeck");

        // 1c. Agent with `compute.catalog` permission can read `status`, but CANNOT run `setup`
        state
            .store
            .upsert_permission_rule(PermissionRule {
                id: "rule_cat_ce1".into(),
                subject: "entity:agt-ce-1".into(),
                capability: "compute.catalog".into(),
                effect: PolicyEffect::Allow,
                expires_at: None,
                reason: "test catalog".into(),
            })
            .unwrap();
        let st_res = manage_container_engine(
            &state,
            ContainerEngineRequest {
                infra_id: "local-pc".into(),
                action: ContainerEngineAction::Status,
                cpus: None,
                memory_gb: None,
                disk_gb: None,
                profile: None,
                image: None,
                requester_entity_id: Some("agt-ce-1".into()),
                project_id: None,
                delegated_grant: None,
            },
            false,
        )
        .await
        .expect("catalog-authorized container engine status should succeed");
        assert!(st_res.ok);
        assert_eq!(st_res.profile, "metrodeck");

        // 2. Mutating `setup` fails closed (403) without `container_engine_setup` approval
        //    even if a generic `*` wildcard rule exists (CMP-R8-H3)!
        state
            .store
            .upsert_permission_rule(PermissionRule {
                id: "rule_wildcard_all".into(),
                subject: "*".into(),
                capability: "*".into(),
                effect: PolicyEffect::Allow,
                expires_at: None,
                reason: "wildcard must not grant container_engine_setup".into(),
            })
            .unwrap();
        let (code, err) = manage_container_engine(
            &state,
            ContainerEngineRequest {
                infra_id: "local-pc".into(),
                action: ContainerEngineAction::Setup,
                cpus: Some(4),
                memory_gb: Some(8),
                disk_gb: Some(60),
                profile: None,
                image: None,
                requester_entity_id: Some("agt-ce-1".into()),
                project_id: None,
                delegated_grant: None,
            },
            false,
        )
        .await
        .expect_err("unapproved container engine setup must be denied even with '*' wildcard");
        assert_eq!(code, StatusCode::FORBIDDEN);
        assert!(
            err.contains("container_engine_setup"),
            "error should guide caller to request container_engine_setup: {err}"
        );

        // Configure PairingToken mode on local infra so delegated grants can be verified (CMP-R8-C2)
        let mut local_cfg = get_local_infra_config(&state);
        local_cfg.enabled = true;
        local_cfg.auth_mode = InfraAuthMode::PairingToken;
        state
            .store
            .set_system_setting(LOCAL_INFRA_SETTING_KEY, &local_cfg)
            .unwrap();
        let tok_path = crate::infra_registry::local_infra_token_path(&state);
        std::fs::create_dir_all(tok_path.parent().unwrap()).unwrap();
        std::fs::write(&tok_path, "secret-peer-tok").unwrap();

        let sample_ce_req = ContainerEngineRequest {
            infra_id: "local-pc".into(),
            action: ContainerEngineAction::Start,
            cpus: Some(4),
            memory_gb: Some(8),
            disk_gb: Some(60),
            profile: Some("metrodeck".into()),
            image: None,
            requester_entity_id: Some("agt-ce-1".into()),
            project_id: None,
            delegated_grant: None,
        };
        let binding = compute_container_engine_binding_sha256(&sample_ce_req);

        // 3. An `IsolatedBuild` delegated grant MUST NOT verify for `ContainerEngineSetup`
        let now = Utc::now();
        let mut iso_grant = ComputeDelegatedGrant {
            rule_id: "rule_iso_1".into(),
            approval_id: None,
            requester_entity_id: "agt-ce-1".into(),
            project_id: None,
            target_infra_id: "local-pc".into(),
            target_host: state.compute.probe_local_capabilities().hostname,
            access_tier: ComputeAccessTier::IsolatedBuild,
            capability: "compute.exec.isolated.local-pc".into(),
            approved_isolation: None,
            issued_at: now,
            expires_at: now + chrono::Duration::seconds(3600),
            jti: None,
            proof_expires_at: None,
            request_binding_sha256: Some(binding.clone()),
            signature: String::new(),
        };
        sign_delegated_compute_grant(&mut iso_grant, Some("secret-peer-tok")).unwrap();
        let esc_err = verify_delegated_compute_grant(
            &state,
            &iso_grant,
            ComputeAccessTier::ContainerEngineSetup,
            Some("agt-ce-1"),
            Some("secret-peer-tok"),
            Some(&binding),
            Some("owner"),
        )
        .expect_err("IsolatedBuild grant must never escalate to ContainerEngineSetup");
        assert_eq!(esc_err.0, StatusCode::FORBIDDEN);

        // 4. A properly signed `ContainerEngineSetup` delegated grant verifies cleanly ONCE,
        //    and rejects immediate JTI replay on the second call!
        let mut ce_grant = ComputeDelegatedGrant {
            rule_id: "rule_ce_1".into(),
            approval_id: None,
            requester_entity_id: "agt-ce-1".into(),
            project_id: None,
            target_infra_id: "local-pc".into(),
            target_host: state.compute.probe_local_capabilities().hostname,
            access_tier: ComputeAccessTier::ContainerEngineSetup,
            capability: "compute.container_engine.manage.local-pc".into(),
            approved_isolation: None,
            issued_at: now,
            expires_at: now + chrono::Duration::seconds(1800),
            jti: None,
            proof_expires_at: None,
            request_binding_sha256: Some(binding.clone()),
            signature: String::new(),
        };
        sign_delegated_compute_grant(&mut ce_grant, Some("secret-peer-tok")).unwrap();
        verify_delegated_compute_grant(
            &state,
            &ce_grant,
            ComputeAccessTier::ContainerEngineSetup,
            Some("agt-ce-1"),
            Some("secret-peer-tok"),
            Some(&binding),
            Some("owner"),
        )
        .expect("signed ContainerEngineSetup grant must verify");

        let replay_err = verify_delegated_compute_grant(
            &state,
            &ce_grant,
            ComputeAccessTier::ContainerEngineSetup,
            Some("agt-ce-1"),
            Some("secret-peer-tok"),
            Some(&binding),
            Some("owner"),
        )
        .expect_err("replaying the same jti must fail closed");
        assert_eq!(replay_err.0, StatusCode::FORBIDDEN);
        assert!(replay_err.1.contains("replay"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn r8_delegated_grant_rejects_disabled_auth_whitespace_revocation_tamper_and_non_owner_oidc() {
        let tmp = std::env::temp_dir().join(format!("mdt-r8-grant-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&tmp).unwrap();
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        let now = Utc::now();
        let host = state.compute.probe_local_capabilities().hostname;
        let sample_req = ComputeExecRequest {
            infra_id: "local-pc".into(),
            command: "cargo test".into(),
            access_tier: ComputeAccessTier::IsolatedBuild,
            isolation: ComputeIsolationMode::Container,
            sync_workspace: ComputeWorkspaceSyncMode::None,
            workdir: None,
            container_image: Some("rust:1.85-slim".into()),
            timeout_secs: Some(60),
            env: BTreeMap::new(),
            fetch_artifacts: vec![],
            project_id: Some("proj-a".into()),
            requester_entity_id: Some("agt-1".into()),
            workspace_patch: None,
            wait: true,
            max_cpus: Some(2.0),
            max_memory_mb: Some(2048),
            max_disk_mb: Some(4096),
            priority: ComputeJobPriority::Normal,
            cache_volume: Some("cargo-cache".into()),
            sync_dry_run: false,
            sync_commit: None,
            sync_archive_path: None,
            workspace_archive_b64: None,
            delegated_grant: None,
            cleanup_image: false,
        };
        let binding = compute_exec_request_binding_sha256(&sample_req, None);

        let make_grant = |rule_id: &str| ComputeDelegatedGrant {
            rule_id: rule_id.into(),
            approval_id: None,
            requester_entity_id: "agt-1".into(),
            project_id: Some("proj-a".into()),
            target_infra_id: "local-pc".into(),
            target_host: host.clone(),
            access_tier: ComputeAccessTier::IsolatedBuild,
            capability: "compute.exec.isolated.local-pc".into(),
            approved_isolation: None,
            issued_at: now,
            expires_at: now + chrono::Duration::seconds(3600),
            jti: None,
            proof_expires_at: None,
            request_binding_sha256: Some(binding.clone()),
            signature: String::new(),
        };

        // 1. Signing without auth token fails closed (never falls back to "disabled")
        let mut g_no_tok = make_grant("rule_1");
        assert!(sign_delegated_compute_grant(&mut g_no_tok, None).is_err());
        assert!(sign_delegated_compute_grant(&mut g_no_tok, Some("   ")).is_err());

        // 2. Verifying when local auth_mode == Disabled fails closed even with a signed grant
        let mut disabled_cfg = get_local_infra_config(&state);
        disabled_cfg.enabled = true;
        disabled_cfg.auth_mode = InfraAuthMode::Disabled;
        state
            .store
            .set_system_setting(LOCAL_INFRA_SETTING_KEY, &disabled_cfg)
            .unwrap();
        let mut g_disabled = make_grant("rule_1");
        sign_delegated_compute_grant(&mut g_disabled, Some("tok-123")).unwrap();
        let err_dis = verify_delegated_compute_grant(
            &state,
            &g_disabled,
            ComputeAccessTier::IsolatedBuild,
            Some("agt-1"),
            Some("tok-123"),
            Some(&binding),
            Some("owner"),
        )
        .expect_err("auth_mode=disabled must refuse delegated grants");
        assert_eq!(err_dis.0, StatusCode::FORBIDDEN);
        assert!(err_dis.1.contains("auth_mode=disabled"));

        // 3. Whitespace-padded revoked rule_id fails closed in both is_delegated_grant_revoked and verify
        state
            .compute
            .record_revoked_delegated_grant(&state, "rule_revoked", None);
        assert!(
            state
                .compute
                .is_delegated_grant_revoked(&state, "  rule_revoked \t", now),
            "is_delegated_grant_revoked must normalize rule_id.trim()"
        );
        let mut g_padded = make_grant(" rule_revoked ");
        assert!(
            sign_delegated_compute_grant(&mut g_padded, Some("tok-123")).is_err(),
            "signing must reject leading/trailing whitespace in fields"
        );

        // 4. OIDC mode rejects untrusted non-owner peer while accepting owner subject
        let mut local_cfg = get_local_infra_config(&state);
        local_cfg.enabled = true;
        local_cfg.auth_mode = InfraAuthMode::Oidc;
        local_cfg.oidc = Some(metrodeck_protocol::InfraOidcSettings {
            issuer_url: "https://accounts.google.com".into(),
            client_id: "client-1".into(),
            audience: None,
            admin_groups: vec![],
            admin_subjects: vec!["owner-sub-1".into()],
            admin_emails: vec![],
            allowed_subjects: vec!["owner-sub-1".into(), "guest-sub-2".into()],
            allowed_emails: vec![],
            trusted_providers: vec![],
            allow_github_oauth: false,
        });
        state
            .store
            .set_system_setting(LOCAL_INFRA_SETTING_KEY, &local_cfg)
            .unwrap();

        let mut g_oidc = make_grant("rule_oidc_ok");
        sign_delegated_compute_grant(&mut g_oidc, Some("oidc-jwt-token")).unwrap();
        let err_guest = verify_delegated_compute_grant(
            &state,
            &g_oidc,
            ComputeAccessTier::IsolatedBuild,
            Some("agt-1"),
            Some("oidc-jwt-token"),
            Some(&binding),
            Some("guest-sub-2"),
        )
        .expect_err("non-owner OIDC peer must be refused delegated compute grant");
        assert_eq!(err_guest.0, StatusCode::FORBIDDEN);
        assert!(err_guest.1.contains("owner/operator"));

        // Tampered command -> request binding mismatch -> 403
        let mut tampered_req = sample_req.clone();
        tampered_req.command = "cat /etc/passwd".into();
        let tampered_binding = compute_exec_request_binding_sha256(&tampered_req, None);
        let err_cmd = verify_delegated_compute_grant(
            &state,
            &g_oidc,
            ComputeAccessTier::IsolatedBuild,
            Some("agt-1"),
            Some("oidc-jwt-token"),
            Some(&tampered_binding),
            Some("owner-sub-1"),
        )
        .expect_err("mutated command must fail request binding check");
        assert_eq!(err_cmd.0, StatusCode::FORBIDDEN);
        assert!(err_cmd.1.contains("binding mismatch"));

        // Overly long proof window (> 300s) -> rejected even if rule expires_at is 7 days
        let mut g_long_proof = make_grant("rule_long_proof");
        g_long_proof.proof_expires_at = Some(now + chrono::Duration::seconds(3600));
        sign_delegated_compute_grant(&mut g_long_proof, Some("oidc-jwt-token")).unwrap();
        let err_win = verify_delegated_compute_grant(
            &state,
            &g_long_proof,
            ComputeAccessTier::IsolatedBuild,
            Some("agt-1"),
            Some("oidc-jwt-token"),
            Some(&binding),
            Some("owner-sub-1"),
        )
        .expect_err("proof_expires_at > 300s must be rejected");
        assert_eq!(err_win.0, StatusCode::FORBIDDEN);

        // Authorized owner with matching binding succeeds once
        verify_delegated_compute_grant(
            &state,
            &g_oidc,
            ComputeAccessTier::IsolatedBuild,
            Some("agt-1"),
            Some("oidc-jwt-token"),
            Some(&binding),
            Some("owner-sub-1"),
        )
        .expect("authorized owner OIDC peer with matching binding must succeed");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn r8_sync_archive_path_eliminates_existence_oracle_and_scopes_uploads_to_session() {
        let tmp = std::env::temp_dir().join(format!("mdt-r8-sync-{}", Uuid::now_v7().simple()));
        let ws = tmp.join("ws");
        let uploads = tmp.join("uploads");
        let own_up = uploads.join("agt-alice");
        let other_up = uploads.join("agt-bob");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&own_up).unwrap();
        std::fs::create_dir_all(&other_up).unwrap();
        let own_file = own_up.join("mine.txt");
        let other_file = other_up.join("secret.txt");
        let outside_existing = tmp.join("outside_secret.txt");
        let outside_missing = tmp.join("does_not_exist_12345.txt");
        std::fs::write(&own_file, b"alice-data").unwrap();
        std::fs::write(&other_file, b"bob-secret").unwrap();
        std::fs::write(&outside_existing, b"host-secret").unwrap();

        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        let make_req = |path: &Path| ComputeExecRequest {
            infra_id: "local-pc".into(),
            command: "echo hi".into(),
            access_tier: ComputeAccessTier::IsolatedBuild,
            isolation: ComputeIsolationMode::SandboxDir,
            sync_workspace: ComputeWorkspaceSyncMode::None,
            workdir: None,
            container_image: None,
            timeout_secs: Some(30),
            env: BTreeMap::new(),
            fetch_artifacts: vec![],
            project_id: None,
            requester_entity_id: Some("agt-alice".into()),
            workspace_patch: None,
            wait: true,
            max_cpus: None,
            max_memory_mb: None,
            max_disk_mb: None,
            priority: ComputeJobPriority::Normal,
            cache_volume: None,
            sync_dry_run: true,
            sync_commit: None,
            sync_archive_path: Some(path.to_string_lossy().into_owned()),
            workspace_archive_b64: None,
            delegated_grant: None,
            cleanup_image: false,
        };

        // 1. Own upload file is allowed
        let ok_res = prepare_workspace_sync(&state, &make_req(&own_file), true)
            .await
            .expect("agent's own uploads/<agent_id> file should be permitted")
            .unwrap();
        assert_eq!(ok_res.manifest.files, vec!["mine.txt".to_string()]);

        // 2. Another agent's upload file is REJECTED (no global uploads/ read)
        let err_other = prepare_workspace_sync(&state, &make_req(&other_file), true)
            .await
            .err()
            .expect("other agent's uploads/ file must be rejected");

        // 3. Existing vs non-existent outside paths return the EXACT same error string (no oracle!)
        let err_exists = prepare_workspace_sync(&state, &make_req(&outside_existing), true)
            .await
            .err()
            .expect("outside existing file must be rejected");
        let err_missing = prepare_workspace_sync(&state, &make_req(&outside_missing), true)
            .await
            .err()
            .expect("outside missing file must be rejected");
        assert_eq!(
            err_exists, err_missing,
            "existing vs non-existent outside paths must return identical uniform error"
        );
        assert_eq!(err_other, err_exists);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn r8_sandbox_disk_watchdog_enforces_cache_volume_dir_quota() {
        let tmp = std::env::temp_dir().join(format!("mdt-cache-disk-{}", Uuid::now_v7().simple()));
        let sbx = tmp.join("sbx");
        let cache = tmp.join("cache");
        std::fs::create_dir_all(&sbx).unwrap();
        std::fs::create_dir_all(&cache).unwrap();
        let (_tx, rx) = watch::channel(None);

        // Write 3 MiB into cache_volume_dir while max_disk_mb = 1 -> watchdog must kill it!
        let mut cmd = Command::new("sh");
        cmd.args([
            "-lc",
            &format!(
                "dd if=/dev/zero of='{}' bs=1048576 count=3 2>/dev/null; sleep 10",
                cache.join("big.bin").display()
            ),
        ]);
        let outcome = spawn_and_watch_command(
            cmd,
            Duration::from_secs(15),
            rx,
            None,
            Some(SandboxResourceLimits {
                max_cpus: 2.0,
                max_memory_mb: 512,
                max_disk_mb: 1,
                sandbox_dir: sbx.clone(),
                cache_volume_dir: Some(cache.clone()),
                max_cache_mb: None,
                enforce_cpu_mem: true,
                container_cleanup: None,
                job_id: "cjob_cache_disk".into(),
            }),
        )
        .await;
        assert_eq!(outcome.status, ComputeJobStatus::Failed);
        assert_eq!(
            outcome.kill_reason.as_deref(),
            Some("disk_limit_exceeded"),
            "expected disk_limit_exceeded when writing into cache_volume_dir, got: {outcome:?}"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn sync_archive_path_supports_plain_single_file_and_16gb_default_memory() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-single-file-sync-{}",
            Uuid::now_v7().simple()
        ));
        let ws = tmp.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let sample_file = ws.join("patch.rs");
        let sample_body = b"pub fn ore_answer() -> u32 { 42 }\n";
        std::fs::write(&sample_file, sample_body).unwrap();

        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());
        let now = Utc::now();
        let (proj, _) = state
            .store
            .create_project(metrodeck_protocol::Project {
                id: "proj_ore_single_file".into(),
                name: "ore-single-file".into(),
                description: String::new(),
                category: "work".into(),
                status: metrodeck_protocol::ProjectStatus::Active,
                workspace_seed: Some(ws.to_string_lossy().into_owned()),
                default_host_id: None,
                default_infra_id: None,
                infra_bindings: vec![],
                allowed_capabilities: vec![],
                resources: vec![],
                metadata: Default::default(),
                created_at: now,
                updated_at: now,
            })
            .unwrap();

        let req = ComputeExecRequest {
            infra_id: "local-pc".into(),
            command: "cat patch.rs".into(),
            access_tier: ComputeAccessTier::IsolatedBuild,
            isolation: ComputeIsolationMode::Auto,
            sync_workspace: ComputeWorkspaceSyncMode::None,
            sync_dry_run: false,
            sync_commit: None,
            sync_archive_path: Some("patch.rs".into()),
            priority: ComputeJobPriority::Low,
            workdir: None,
            container_image: None,
            timeout_secs: Some(60),
            max_cpus: None,
            max_memory_mb: None,
            max_disk_mb: None,
            cache_volume: None,
            env: Default::default(),
            fetch_artifacts: Vec::new(),
            wait: true,
            requester_entity_id: None,
            project_id: Some(proj.id.clone()),
            workspace_patch: None,
            workspace_archive_b64: None,
            delegated_grant: None,
            cleanup_image: false,
        };

        // 1. Default memory limit is 16 GiB (16_384 MiB), clamped only if host policy sets lower
        let (_, eff_mem_default, _) =
            validate_job_resource_limits(&req, &ComputeHostPolicy::default(), Some(16.0)).unwrap();
        assert_eq!(eff_mem_default, 16_384);

        let mut capped_policy = ComputeHostPolicy::default();
        capped_policy.max_memory_mb = Some(8192);
        let (_, eff_mem_capped, _) =
            validate_job_resource_limits(&req, &capped_policy, Some(16.0)).unwrap();
        assert_eq!(eff_mem_capped, 8192);

        // 2. Plain single regular file in sync_archive_path auto-packs and unpacks cleanly
        let prepared = prepare_workspace_sync(&state, &req, false)
            .await
            .expect("single-file sync_archive_path should succeed")
            .expect("expected PreparedWorkspaceSync");
        assert_eq!(prepared.manifest.mode, "single_file");
        assert_eq!(prepared.manifest.file_count, 1);
        assert_eq!(prepared.manifest.files, vec!["patch.rs".to_string()]);
        assert_eq!(prepared.manifest.total_bytes, sample_body.len() as u64);

        let unpack_dir = tmp.join("unpack");
        std::fs::create_dir_all(&unpack_dir).unwrap();
        let raw_gz = BASE64_STD
            .decode(prepared.archive_b64.as_deref().unwrap())
            .unwrap();
        inspect_or_extract_tar_bytes(&raw_gz, Some(&unpack_dir), MAX_WORKSPACE_UNPACK_BYTES)
            .unwrap();
        assert_eq!(std::fs::read(unpack_dir.join("patch.rs")).unwrap(), sample_body);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn windows_wsl_container_runtime_parsing_ordering_and_path_translation() {
        assert_eq!(
            parse_wsl_container_runtime("wsl-docker:Ubuntu-24.04"),
            Some(("Ubuntu-24.04", "docker", false))
        );
        assert_eq!(
            parse_wsl_container_runtime("wsl-docker-root:Ubuntu"),
            Some(("Ubuntu", "docker", true))
        );
        assert_eq!(
            parse_wsl_container_runtime("wsl-podman:Debian"),
            Some(("Debian", "podman", false))
        );
        assert_eq!(parse_wsl_container_runtime("docker"), None);
        assert_eq!(parse_wsl_container_runtime("wsl-docker:../bad;rm"), None);
        assert_eq!(parse_wsl_container_runtime("wsl-docker:"), None);

        let ordered = select_windows_wsl_distro_candidates(
            &["docker-desktop".into(), "Ubuntu-24.04".into()],
            &[
                "docker-desktop-data".into(),
                "Debian".into(),
                "ubuntu-24.04".into(),
            ],
        );
        assert_eq!(ordered, vec!["Ubuntu-24.04".to_string(), "Debian".to_string()]);

        let win_path = Path::new(r"\\?\C:\Users\alice\.metrodeck\compute\sandboxes\job1");
        assert_eq!(
            format_container_host_path_for_runtime(win_path, "docker"),
            r"C:\Users\alice\.metrodeck\compute\sandboxes\job1"
        );
        assert_eq!(
            format_container_host_path_for_runtime(win_path, "wsl-docker:Ubuntu-24.04"),
            "/mnt/c/Users/alice/.metrodeck/compute/sandboxes/job1"
        );
        assert_eq!(
            format_container_host_path_for_runtime(win_path, "wsl-docker-root:Ubuntu"),
            "/mnt/c/Users/alice/.metrodeck/compute/sandboxes/job1"
        );
    }

    #[test]
    fn ore_feedback_seatbelt_ps_limits_preferred_runtime_artifacts_and_caches() {
        // 1. macOS Seatbelt profile allows `/bin/ps` for same-sandbox processes ONLY
        let sbpl = build_macos_seatbelt_profile(
            Path::new("/tmp/sbx"),
            None,
            Some(Path::new("/Users/alice")),
            &[],
        );
        assert!(sbpl.contains("(deny process-info*)"));
        assert!(sbpl.contains("(allow process-info-listpids (target same-sandbox))"));
        assert!(sbpl.contains("(allow process-info-pidinfo (target same-sandbox))"));
        assert!(sbpl.contains("(allow process-info-rusage (target same-sandbox))"));
        assert!(sbpl.contains("(allow sysctl-read)"));
        assert!(!sbpl.contains("(allow process-info*)"));

        // 2. Container disk limits report honest active enforcement
        let lim = describe_limits_enforcement(ComputeIsolationMode::Container, ComputeJobPriority::Low);
        assert_eq!(lim.disk, "enforced");
        assert!(lim.disk_enforced);
        assert_eq!(
            lim.disk_enforcement_scope.as_deref(),
            Some("workspace_cache_and_tmpfs")
        );

        // 3. 50 MiB upload archive cap
        assert_eq!(MAX_WORKSPACE_ARCHIVE_BYTES, 50 * 1024 * 1024);

        // 4. Preferred container runtime validation
        assert_eq!(validate_preferred_container_runtime("auto"), None);
        assert_eq!(
            validate_preferred_container_runtime("wsl_docker").as_deref(),
            Some("wsl_docker")
        );
        assert_eq!(
            validate_preferred_container_runtime("docker_desktop").as_deref(),
            Some("docker_desktop")
        );
        assert_eq!(
            validate_preferred_container_runtime("wsl-docker:Ubuntu-24.04").as_deref(),
            Some("wsl-docker:Ubuntu-24.04")
        );
        assert_eq!(validate_preferred_container_runtime("wsl-docker:../bad"), None);

        // 5. Remote artifact pack + extract round-trips files AND directories safely
        let tmp = std::env::temp_dir().join(format!("mdt-ore-art-{}", Uuid::now_v7().simple()));
        let sbx = tmp.join("sbx");
        let dst = tmp.join("dst");
        std::fs::create_dir_all(sbx.join("reports/sub")).unwrap();
        std::fs::write(sbx.join("summary.txt"), b"ok-summary").unwrap();
        std::fs::write(sbx.join("reports/sub/test.log"), b"log-body").unwrap();
        let requested = vec![PathBuf::from("summary.txt"), PathBuf::from("reports")];
        let (names, arch_b64) = pack_sandbox_artifacts_archive_safely(&sbx, &requested);
        assert_eq!(names.len(), 2);
        let b64 = arch_b64.expect("packed archive must be present");
        let extracted = extract_remote_artifacts_archive_safely(
            &b64,
            &dst,
            Path::new(".metrodeck/artifacts/cjob_test"),
        );
        assert_eq!(extracted.len(), 2);
        assert_eq!(
            std::fs::read_to_string(dst.join(".metrodeck/artifacts/cjob_test/summary.txt")).unwrap(),
            "ok-summary"
        );
        assert_eq!(
            std::fs::read_to_string(dst.join(".metrodeck/artifacts/cjob_test/reports/sub/test.log"))
                .unwrap(),
            "log-body"
        );

        // 6. Persistent per-project build caches list + clear
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());
        let vol = local_compute_root_dir(&state)
            .join("volumes")
            .join("proj_ore")
            .join("cargo-target");
        std::fs::create_dir_all(&vol).unwrap();
        std::fs::write(vol.join("artifact.rlib"), vec![0u8; 4096]).unwrap();

        let listed = list_local_compute_caches(&state);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].scope, "proj_ore");
        assert_eq!(listed[0].name, "cargo-target");
        assert_eq!(listed[0].file_count, 1);
        assert_eq!(listed[0].size_bytes, 4096);

        let (cleared, freed) = clear_local_compute_caches(
            &state,
            &ClearComputeCacheRequest {
                infra_id: Some("local-pc".into()),
                scope: Some("proj_ore".into()),
                name: Some("cargo-target".into()),
                clear_all: false,
            },
        )
        .unwrap();
        assert_eq!(cleared, 1);
        assert_eq!(freed, 4096);
        assert!(list_local_compute_caches(&state).is_empty());

        // 7. Durable job hydration across restart via SQLite
        let now = Utc::now();
        let job_rec = ComputeJobRecord {
            job_id: "cjob_persist_1".into(),
            infra_id: "local-pc".into(),
            infra_name: "Local".into(),
            project_id: Some("proj_ore".into()),
            requester_entity_id: Some("ore-2".into()),
            access_tier: ComputeAccessTier::IsolatedBuild,
            isolation_used: ComputeIsolationMode::SandboxDir,
            command: "cargo test".into(),
            workdir: None,
            status: ComputeJobStatus::Succeeded,
            exit_code: Some(0),
            stdout_tail: "all tests passed".into(),
            stderr_tail: String::new(),
            artifacts_fetched: vec!["summary.txt".into()],
            artifacts_archive_b64: None,
            error: None,
            kill_reason: None,
            created_at: now,
            started_at: Some(now),
            finished_at: Some(now),
            duration_ms: Some(1234),
            timeout_secs: Some(600),
            effective_cpus: Some(4.0),
            effective_memory_mb: Some(16384),
            effective_disk_mb: Some(65536),
            priority: ComputeJobPriority::Low,
            cache_volume: Some("cargo-target".into()),
            limits_enforcement: None,
            isolation_details: None,
            sync_manifest: None,
            container_runtime: None,
            host_version: Some("0.3.29".into()),
        };
        state.compute.insert_job(job_rec);
        state.compute.persist_recent_jobs_to_store(&state);

        // Fresh ComputeManager sharing the same store hydrates the completed job cleanly!
        let fresh_mgr = ComputeManager::new();
        let hydrated = fresh_mgr
            .get_job_and_mark_fetched(&state, "cjob_persist_1")
            .expect("persisted job must hydrate across daemon restart");
        assert_eq!(hydrated.exit_code, Some(0));
        assert_eq!(hydrated.stdout_tail, "all tests passed");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn operator_feedback_catalog_authorized_docker_failfast_and_first_reply_isolation() {
        use axum::{routing::get, Router};

        // 1. Mock remote host where Docker CLI is installed but Docker Desktop is NOT running.
        let docker_stopped_app = Router::new().route(
            "/infra/v1/compute/capabilities",
            get(|| async {
                Json(json!({
                    "ok": true,
                    "capabilities": {
                        "hostname": "WORKSTATION",
                        "os": "windows",
                        "arch": "x86_64",
                        "cpu_cores": 32,
                        "toolchains": ["rust"],
                        "docker_available": false,
                        "container_cli_installed": true,
                        "container_engine_running": false,
                        "container_runtime": null,
                        "container_engine_note": null,
                        "proxmox_available": false,
                        "lockai_available": false,
                        "probed_at": Utc::now().to_rfc3339()
                    }
                }))
            }),
        );
        let listener1 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr1 = listener1.local_addr().unwrap();
        let srv1 = tokio::spawn(async move {
            let _ = axum::serve(listener1, docker_stopped_app).await;
        });

        // 2. Mock remote host where Docker IS running (cold coordinator cache).
        let docker_running_app = Router::new()
            .route(
                "/infra/v1/compute/capabilities",
                get(|| async {
                    Json(json!({
                        "ok": true,
                        "capabilities": {
                            "hostname": "WORKSTATION-RUN",
                            "os": "windows",
                            "arch": "x86_64",
                            "cpu_cores": 32,
                            "toolchains": ["rust", "docker"],
                            "docker_available": true,
                            "container_cli_installed": true,
                            "container_engine_running": true,
                            "container_runtime": "docker",
                            "proxmox_available": false,
                            "lockai_available": false,
                            "probed_at": Utc::now().to_rfc3339()
                        }
                    }))
                }),
            )
            .route(
                "/infra/v1/compute/exec",
                axum::routing::post(|| async {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    Json(json!({ "ok": true }))
                }),
            );
        let listener2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let srv2 = tokio::spawn(async move {
            let _ = axum::serve(listener2, docker_running_app).await;
        });

        let tmp = std::env::temp_dir().join(format!(
            "mdt-workstation-fb-{}",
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

        let mk_spec = |id: &str, name: &str, ep: String| ManagedInfraSpec {
            id: id.into(),
            name: name.into(),
            mode: ManagedInfraMode::HostNode,
            endpoint: ep,
            endpoints: vec![],
            connectivity: Default::default(),
            auth_mode: InfraAuthMode::Disabled,
            oidc: None,
            allocation_mode: metrodeck_protocol::SessionAllocationMode::SharedHost,
            drivers: vec!["local".into()],
            has_credentials: false,
            health: HealthState::Healthy,
            version: Some("0.4.0".into()),
            last_seen_at: Some(now),
            setup_state: None,
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            strict_mode: false,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: ComputeHostPolicy {
                catalog_requires_approval: true,
                ..ComputeHostPolicy::default()
            },
            tags: vec![],
            metadata: BTreeMap::new(),
            created_at: now,
            updated_at: now,
        };
        state
            .store
            .upsert_managed_infra(mk_spec(
                "host-workstation-stopped",
                "WORKSTATION",
                format!("http://{addr1}"),
            ))
            .unwrap();
        state
            .store
            .upsert_managed_infra(mk_spec(
                "host-workstation-running",
                "WORKSTATION-RUN",
                format!("http://{addr2}"),
            ))
            .unwrap();

        // Grant ONLY `isolated_build` (no separate `catalog` rule!) to session `ore-2`
        for iid in ["host-workstation-stopped", "host-workstation-running"] {
            state
                .store
                .upsert_permission_rule(PermissionRule {
                    id: format!("rule-{iid}"),
                    subject: "entity:ore-2".into(),
                    effect: PolicyEffect::Allow,
                    capability: ComputeAccessTier::IsolatedBuild.capability_for(Some(iid)),
                    reason: "approved isolated_build".into(),
                    expires_at: Some(now + chrono::Duration::hours(2)),
                })
                .unwrap();
        }

        // Verify #5: `catalog_authorized` is TRUE and granted hosts appear even without a separate
        // `compute.catalog.*` grant; AND #1: stopped Docker host surfaces "Docker isn't running".
        let catalog = build_compute_catalog(
            &state,
            &CatalogQueryOptions {
                requester_entity_id: Some("ore-2".into()),
                project_id: Some("ore-proj".into()),
                toolchain: None,
                min_memory_mb: None,
                workload_kind: None,
                include_paused: true,
                operator_mode: false,
            },
        )
        .await;
        assert!(
            catalog.catalog_authorized,
            "caller with approved isolated_build grant must get catalog_authorized=true"
        );
        let stopped_entry = catalog
            .entries
            .iter()
            .find(|e| e.infra_id == "host-workstation-stopped")
            .expect("granted host must appear in catalog");
        let note = stopped_entry
            .capabilities
            .as_ref()
            .and_then(|c| c.container_engine_note.as_deref())
            .unwrap_or("");
        assert!(
            note.contains("Docker isn't running"),
            "catalog must clearly report Docker isn't running, got: {note}"
        );
        let posture_notes = stopped_entry
            .isolation_posture
            .as_ref()
            .map(|p| p.does_not_isolate.join(" "))
            .unwrap_or_default();
        assert!(
            posture_notes.contains("Docker isn't running"),
            "isolation_posture must mention Docker isn't running, got: {posture_notes}"
        );

        // Verify #1: requesting `isolation: Container` against a remote host with Docker stopped
        // fails IMMEDIATELY on the first reply with "Docker isn't running" (never exit code 127).
        let err = start_compute_job(
            &state,
            ComputeExecRequest {
                infra_id: "host-workstation-stopped".into(),
                command: "echo hi".into(),
                access_tier: ComputeAccessTier::IsolatedBuild,
                isolation: ComputeIsolationMode::Container,
                sync_workspace: ComputeWorkspaceSyncMode::None,
                workdir: None,
                container_image: None,
                timeout_secs: Some(30),
                env: BTreeMap::new(),
                fetch_artifacts: vec![],
                project_id: Some("ore-proj".into()),
                requester_entity_id: Some("ore-2".into()),
                workspace_patch: None,
                wait: false,
                max_cpus: None,
                max_memory_mb: None,
                max_disk_mb: None,
                priority: ComputeJobPriority::Normal,
                cache_volume: None,
                sync_dry_run: false,
                sync_commit: None,
                sync_archive_path: None,
                workspace_archive_b64: None,
                delegated_grant: None,
                cleanup_image: false,
            },
            false,
        )
        .await
        .expect_err("container job on host with stopped Docker must fail fast");
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
        assert!(
            err.1.contains("Docker isn't running"),
            "expected 'Docker isn't running' on first reply, got: {}",
            err.1
        );

        // Verify #4: on a fresh coordinator with NO cached remote capabilities, `isolation: Auto`
        // resolves live against the remote host and reports `Container` on the VERY FIRST reply
        // instead of falsely reporting `SandboxDir`.
        state.compute.invalidate_local_capabilities_cache();
        let fresh_state = AppState::new(
            crate::state::AppConfig {
                credentials_dir: tmp.join("credentials2"),
                workspaces_dir: tmp.join("workspaces2"),
                db_path: tmp.join("test2.db"),
                ..crate::state::AppConfig::default()
            },
            metrodeck_store::Store::open_in_memory().unwrap(),
        );
        fresh_state
            .store
            .upsert_managed_infra(mk_spec(
                "host-workstation-running",
                "WORKSTATION-RUN",
                format!("http://{addr2}"),
            ))
            .unwrap();
        fresh_state
            .store
            .upsert_permission_rule(PermissionRule {
                id: "rule-running".into(),
                subject: "entity:ore-2".into(),
                effect: PolicyEffect::Allow,
                capability: ComputeAccessTier::IsolatedBuild
                    .capability_for(Some("host-workstation-running")),
                reason: "approved isolated_build".into(),
                expires_at: Some(now + chrono::Duration::hours(2)),
            })
            .unwrap();
        let first_reply = start_compute_job(
            &fresh_state,
            ComputeExecRequest {
                infra_id: "host-workstation-running".into(),
                command: "echo hi".into(),
                access_tier: ComputeAccessTier::IsolatedBuild,
                isolation: ComputeIsolationMode::Auto,
                sync_workspace: ComputeWorkspaceSyncMode::None,
                workdir: None,
                container_image: None,
                timeout_secs: Some(30),
                env: BTreeMap::new(),
                fetch_artifacts: vec![],
                project_id: Some("ore-proj".into()),
                requester_entity_id: Some("ore-2".into()),
                workspace_patch: None,
                wait: false,
                max_cpus: None,
                max_memory_mb: None,
                max_disk_mb: None,
                priority: ComputeJobPriority::Normal,
                cache_volume: None,
                sync_dry_run: false,
                sync_commit: None,
                sync_archive_path: None,
                workspace_archive_b64: None,
                delegated_grant: None,
                cleanup_image: false,
            },
            false,
        )
        .await
        .expect("auto job on Docker-running remote host must start");
        assert_eq!(
            first_reply.isolation_used,
            ComputeIsolationMode::Container,
            "first reply must report Container (never SandboxDir) when remote host has Docker running"
        );

        // Verify stderr fallback detector catches Windows Docker Desktop pipe errors
        assert!(detect_docker_not_running_stderr(
            "docker: error during connect: Head \"http://%2F%2F.%2Fpipe%2FdockerDesktopLinuxEngine/_ping\": open //./pipe/dockerDesktopLinuxEngine: The system cannot find the file specified."
        ));
        assert!(detect_docker_not_running_stderr(
            "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?"
        ));
        assert!(!detect_docker_not_running_stderr("error[E0425]: cannot find value"));

        srv1.abort();
        srv2.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn container_image_cleanup_validates_binds_and_authorizes_with_isolated_build() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-img-cleanup-{}",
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

        // 1. `remove_image` rejects missing, flag-like, or shell-metachar image refs with 400
        for bad_img in [None, Some(""), Some("--force"), Some("rust:1.85;rm -rf /")] {
            let (code, _) = manage_container_engine(
                &state,
                ContainerEngineRequest {
                    infra_id: "local-pc".into(),
                    action: ContainerEngineAction::RemoveImage,
                    cpus: None,
                    memory_gb: None,
                    disk_gb: None,
                    profile: None,
                    image: bad_img.map(String::from),
                    requester_entity_id: Some("agt-img-1".into()),
                    project_id: None,
                    delegated_grant: None,
                },
                false,
            )
            .await
            .expect_err("invalid image ref must be rejected");
            assert_eq!(code, StatusCode::BAD_REQUEST);
        }

        // 2. Without any grant, `remove_image` and `prune_images` fail closed (403)
        let (code, err) = manage_container_engine(
            &state,
            ContainerEngineRequest {
                infra_id: "local-pc".into(),
                action: ContainerEngineAction::RemoveImage,
                cpus: None,
                memory_gb: None,
                disk_gb: None,
                profile: None,
                image: Some("rust:1.85-slim".into()),
                requester_entity_id: Some("agt-img-1".into()),
                project_id: None,
                delegated_grant: None,
            },
            false,
        )
        .await
        .expect_err("unapproved remove_image must be denied");
        assert_eq!(code, StatusCode::FORBIDDEN);
        assert!(err.contains("isolated_build"), "got: {err}");

        // 3. Request binding hash binds `image` so a grant for `rust:1.85-slim` cannot be mutated
        //    to remove `ubuntu:24.04` or turned into `teardown`.
        let req_rust = ContainerEngineRequest {
            infra_id: "local-pc".into(),
            action: ContainerEngineAction::RemoveImage,
            cpus: None,
            memory_gb: None,
            disk_gb: None,
            profile: None,
            image: Some("rust:1.85-slim".into()),
            requester_entity_id: Some("agt-img-1".into()),
            project_id: None,
            delegated_grant: None,
        };
        let mut req_ubuntu = req_rust.clone();
        req_ubuntu.image = Some("ubuntu:24.04".into());
        assert_ne!(
            compute_container_engine_binding_sha256(&req_rust),
            compute_container_engine_binding_sha256(&req_ubuntu),
            "remove_image binding hash must bind image name"
        );

        // 4. Granting ONLY `isolated_build` allows `remove_image` & `list_images` (forwarding to
        //    a mock remote host with a signed delegated `IsolatedBuild` grant!) while STILL
        //    denying `teardown` / `setup` (403).
        use axum::{routing::post, Router};
        let mock_remote = Router::new().route(
            "/infra/v1/compute/container-engine",
            post(|Json(body): Json<ContainerEngineRequest>| async move {
                assert_eq!(body.action, ContainerEngineAction::RemoveImage);
                assert_eq!(body.image.as_deref(), Some("rust:1.85-slim"));
                let grant = body
                    .delegated_grant
                    .expect("delegated grant must be attached for remote remove_image");
                assert_eq!(grant.access_tier, ComputeAccessTier::IsolatedBuild);
                assert!(grant.request_binding_sha256.is_some());
                Json(ContainerEngineResponse {
                    ok: true,
                    infra_id: "local-pc".into(),
                    host_name: "WORKSTATION".into(),
                    os: "windows".into(),
                    action: ContainerEngineAction::RemoveImage,
                    profile: "metrodeck".into(),
                    container_engine_running: true,
                    container_runtime: Some("docker".into()),
                    docker_host: None,
                    brew_available: false,
                    colima_available: false,
                    lima_available: false,
                    docker_cli_installed: true,
                    podman_cli_installed: false,
                    configured_cpus: Some(8),
                    configured_memory_gb: Some(16),
                    configured_disk_gb: Some(60),
                    images: vec![],
                    message: "Removed container image 'rust:1.85-slim' on 'WORKSTATION'.".into(),
                    output_tail: "Untagged: rust:1.85-slim".into(),
                })
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_remote).await;
        });

        let now = Utc::now();
        state
            .store
            .upsert_managed_infra(ManagedInfraSpec {
                id: "host-workstation-img".into(),
                name: "WORKSTATION".into(),
                mode: ManagedInfraMode::HostNode,
                endpoint: format!("http://{addr}"),
                endpoints: vec![],
                connectivity: Default::default(),
                auth_mode: InfraAuthMode::PairingToken,
                oidc: None,
                allocation_mode: metrodeck_protocol::SessionAllocationMode::SharedHost,
                drivers: vec!["docker".into()],
                has_credentials: true,
                health: HealthState::Healthy,
                version: Some("0.4.2".into()),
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
            })
            .unwrap();
        crate::infra_registry::save_infra_token(&state, "host-workstation-img", "tok-img-test")
            .unwrap();
        state
            .store
            .upsert_permission_rule(PermissionRule {
                id: "rule-iso-img".into(),
                subject: "entity:agt-img-1".into(),
                capability: ComputeAccessTier::IsolatedBuild
                    .capability_for(Some("host-workstation-img")),
                effect: PolicyEffect::Allow,
                expires_at: Some(now + chrono::Duration::hours(2)),
                reason: "approved isolated_build".into(),
            })
            .unwrap();

        let res = manage_container_engine(
            &state,
            ContainerEngineRequest {
                infra_id: "host-workstation-img".into(),
                action: ContainerEngineAction::RemoveImage,
                cpus: None,
                memory_gb: None,
                disk_gb: None,
                profile: None,
                image: Some("rust:1.85-slim".into()),
                requester_entity_id: Some("agt-img-1".into()),
                project_id: None,
                delegated_grant: None,
            },
            false,
        )
        .await
        .expect("isolated_build grant must authorize remove_image");
        assert!(res.ok);
        assert!(res.message.contains("rust:1.85-slim"));

        // `teardown` must STILL be forbidden with only `isolated_build`
        let (td_code, _) = manage_container_engine(
            &state,
            ContainerEngineRequest {
                infra_id: "host-workstation-img".into(),
                action: ContainerEngineAction::Teardown,
                cpus: None,
                memory_gb: None,
                disk_gb: None,
                profile: None,
                image: None,
                requester_entity_id: Some("agt-img-1".into()),
                project_id: None,
                delegated_grant: None,
            },
            false,
        )
        .await
        .expect_err("teardown must still require container_engine_setup");
        assert_eq!(td_code, StatusCode::FORBIDDEN);

        srv.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn isolated_builds_require_approval_toggle_defaults_closed_and_gates_strict_and_ssh() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-iso-toggle-{}",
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

        // 1. Default is fail-closed (`isolated_builds_require_approval == true`)
        assert!(ComputeHostPolicy::default().isolated_builds_require_approval);
        assert!(!infra_auto_allows_isolated_build(
            &state,
            Some("agt-1"),
            None,
            "local-pc"
        ));

        // 2. Owner disables `isolated_builds_require_approval` on local-pc via policy patch
        let (pol, _) = update_local_compute_policy(
            &state,
            &UpdateComputePolicyRequest {
                isolated_builds_require_approval: Some(false),
                catalog_requires_approval: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!pol.isolated_builds_require_approval);
        assert!(infra_auto_allows_isolated_build(
            &state,
            Some("agt-1"),
            None,
            "local-pc"
        ));

        // Catalog reports `requires_approval_for_isolated == false` and includes `IsolatedBuild`
        let cat = build_compute_catalog(
            &state,
            &CatalogQueryOptions {
                requester_entity_id: Some("agt-1".into()),
                project_id: None,
                toolchain: None,
                min_memory_mb: None,
                workload_kind: None,
                include_paused: true,
                operator_mode: false,
            },
        )
        .await;
        let local_entry = cat
            .entries
            .iter()
            .find(|e| e.infra_id == "local-pc")
            .expect("local-pc in catalog");
        assert!(!local_entry.requires_approval_for_isolated);
        assert!(local_entry
            .authorized_tiers
            .contains(&ComputeAccessTier::IsolatedBuild));

        // 3. Direct SSH and ContainerEngineSetup MUST still fail closed (403)
        let (ce_code, _) = manage_container_engine(
            &state,
            ContainerEngineRequest {
                infra_id: "local-pc".into(),
                action: ContainerEngineAction::Setup,
                cpus: None,
                memory_gb: None,
                disk_gb: None,
                profile: None,
                image: None,
                requester_entity_id: Some("agt-1".into()),
                project_id: None,
                delegated_grant: None,
            },
            false,
        )
        .await
        .expect_err("setup must remain gated when isolated_builds_require_approval=false");
        assert_eq!(ce_code, StatusCode::FORBIDDEN);

        // 4. Explicit Deny rule overrides `isolated_builds_require_approval == false`
        state
            .store
            .upsert_permission_rule(PermissionRule {
                id: "rule-deny-agt1".into(),
                subject: "entity:agt-1".into(),
                capability: ComputeAccessTier::IsolatedBuild.capability_for(Some("local-pc")),
                effect: PolicyEffect::Deny,
                expires_at: None,
                reason: "explicit deny".into(),
            })
            .unwrap();
        assert!(!infra_auto_allows_isolated_build(
            &state,
            Some("agt-1"),
            None,
            "local-pc"
        ));

        // 5. Strict Mode on a remote host ALWAYS overrides `isolated_builds_require_approval == false`
        let now = Utc::now();
        state
            .store
            .upsert_managed_infra(ManagedInfraSpec {
                id: "host-strict-iso".into(),
                name: "StrictHost".into(),
                mode: ManagedInfraMode::HostNode,
                endpoint: "http://127.0.0.1:9".into(),
                endpoints: vec![],
                connectivity: Default::default(),
                auth_mode: InfraAuthMode::Disabled,
                oidc: None,
                allocation_mode: metrodeck_protocol::SessionAllocationMode::SharedHost,
                drivers: vec!["docker".into()],
                has_credentials: false,
                health: HealthState::Healthy,
                version: Some("0.4.2".into()),
                last_seen_at: Some(now),
                setup_state: None,
                setup_error: None,
                setup_steps: vec![],
                last_setup_at: None,
                strict_mode: true,
                ssh_target: None,
                ssh_port: None,
                ssh_secret_id: None,
                compute_policy: ComputeHostPolicy {
                    isolated_builds_require_approval: false,
                    ..ComputeHostPolicy::default()
                },
                tags: vec![],
                metadata: BTreeMap::new(),
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        assert!(!infra_auto_allows_isolated_build(
            &state,
            Some("agt-2"),
            None,
            "host-strict-iso"
        ));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn machine_job_priority_and_long_build_routing_rank_higher_priority_and_avoid_busy_hosts() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-job-prio-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());
        let now = Utc::now();

        // 1. Default job_priority is 50; patch clamps to 0..=100
        assert_eq!(ComputeHostPolicy::default().job_priority, 50);
        let mut local_pol = ComputeHostPolicy::default();
        apply_compute_policy_patch(
            &mut local_pol,
            &UpdateComputePolicyRequest {
                job_priority: Some(150),
                ..Default::default()
            },
        );
        assert_eq!(local_pol.job_priority, 100);

        // Set local-pc to low/fallback priority (20)
        update_local_compute_policy(
            &state,
            &UpdateComputePolicyRequest {
                job_priority: Some(20),
                ..Default::default()
            },
        )
        .unwrap();

        // Register two remote machines: primary workstation (priority 90) and secondary laptop (priority 65)
        for (id, name, prio) in [
            ("host-primary-pc", "PrimaryBuildPC", 90u8),
            ("host-secondary-pc", "SecondaryBuildPC", 65u8),
        ] {
            state
                .store
                .upsert_managed_infra(ManagedInfraSpec {
                    id: id.into(),
                    name: name.into(),
                    mode: ManagedInfraMode::HostNode,
                    endpoint: "http://127.0.0.1:9".into(),
                    endpoints: vec![],
                    connectivity: Default::default(),
                    auth_mode: InfraAuthMode::Disabled,
                    oidc: None,
                    allocation_mode: metrodeck_protocol::SessionAllocationMode::SharedHost,
                    drivers: vec!["docker".into()],
                    has_credentials: false,
                    health: HealthState::Healthy,
                    version: Some("0.4.3".into()),
                    last_seen_at: Some(now),
                    setup_state: None,
                    setup_error: None,
                    setup_steps: vec![],
                    last_setup_at: None,
                    strict_mode: false,
                    ssh_target: None,
                    ssh_port: None,
                    ssh_secret_id: None,
                    compute_policy: ComputeHostPolicy {
                        job_priority: prio,
                        max_concurrent_jobs: 2,
                        ..ComputeHostPolicy::default()
                    },
                    tags: vec![],
                    metadata: BTreeMap::new(),
                    created_at: now,
                    updated_at: now,
                })
                .unwrap();
        }

        // 2. Catalog ranks PrimaryBuildPC (90) > SecondaryBuildPC (65) > local-pc (20)
        let cat = build_compute_catalog(
            &state,
            &CatalogQueryOptions {
                workload_kind: Some("long_build".into()),
                include_paused: true,
                operator_mode: true,
                ..Default::default()
            },
        )
        .await;
        assert_eq!(cat.recommended_infra_id.as_deref(), Some("host-primary-pc"));
        assert_eq!(
            cat.recommended_for_long_builds_infra_id.as_deref(),
            Some("host-primary-pc")
        );
        assert!(
            cat.routing_guidance.contains("PrimaryBuildPC"),
            "routing_guidance should name highest-priority offload PC: {}",
            cat.routing_guidance
        );
        let primary = cat
            .entries
            .iter()
            .find(|e| e.infra_id == "host-primary-pc")
            .unwrap();
        assert_eq!(primary.job_priority, 90);
        assert!(primary.routing_hint.contains("Primary"));

        // 3. Simulate a long build already chewing away on PrimaryBuildPC (>60s elapsed) + full slots ->
        // SecondaryBuildPC becomes recommended for the next long build!
        for idx in 0..2 {
            let jid = format!("cjob_long_{idx}");
            let _rx = state
                .compute
                .register_active(&jid, "host-primary-pc", None);
            state.compute.insert_job(ComputeJobRecord {
                job_id: jid,
                infra_id: "host-primary-pc".into(),
                infra_name: "PrimaryBuildPC".into(),
                project_id: None,
                requester_entity_id: None,
                access_tier: ComputeAccessTier::IsolatedBuild,
                isolation_used: ComputeIsolationMode::Container,
                command: "cargo build --release".into(),
                workdir: None,
                status: ComputeJobStatus::Running,
                exit_code: None,
                stdout_tail: String::new(),
                stderr_tail: String::new(),
                artifacts_fetched: vec![],
                artifacts_archive_b64: None,
                error: None,
                kill_reason: None,
                created_at: now - chrono::Duration::seconds(180),
                started_at: Some(now - chrono::Duration::seconds(175)),
                finished_at: None,
                duration_ms: None,
                timeout_secs: Some(600),
                effective_cpus: None,
                effective_memory_mb: None,
                effective_disk_mb: None,
                priority: ComputeJobPriority::Normal,
                cache_volume: None,
                limits_enforcement: None,
                isolation_details: None,
                sync_manifest: None,
                container_runtime: None,
                host_version: None,
            });
        }

        let cat_busy = build_compute_catalog(
            &state,
            &CatalogQueryOptions {
                workload_kind: Some("long_build".into()),
                include_paused: true,
                operator_mode: true,
                ..Default::default()
            },
        )
        .await;
        assert_eq!(
            cat_busy.recommended_for_long_builds_infra_id.as_deref(),
            Some("host-secondary-pc"),
            "when PrimaryBuildPC is full with long builds, long builds must route to SecondaryBuildPC"
        );
        let primary_busy = cat_busy
            .entries
            .iter()
            .find(|e| e.infra_id == "host-primary-pc")
            .unwrap();
        assert_eq!(primary_busy.active_long_jobs, 2);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn auto_queue_wakes_immediately_when_live_limits_increase_and_supports_reject() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-auto-queue-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        // Allow isolated builds without approval on local-pc with 1 concurrent slot, plus
        // explicit sandbox_dir approval so the unit test runs quickly without pulling a Docker image.
        update_local_compute_policy(
            &state,
            &UpdateComputePolicyRequest {
                catalog_requires_approval: Some(false),
                allow_isolated_builds: Some(true),
                isolated_builds_require_approval: Some(false),
                max_concurrent_jobs: Some(1),
                ..Default::default()
            },
        )
        .unwrap();
        state
            .store
            .upsert_permission_rule(PermissionRule {
                id: "rule_auto_queue_sbx".into(),
                subject: "entity:agt-auto".into(),
                capability: "compute.exec.sandbox_dir.local-pc".into(),
                effect: PolicyEffect::Allow,
                expires_at: None,
                reason: "unit test explicit sandbox_dir grant".into(),
            })
            .unwrap();

        // Occupy the single slot on local-pc with a dummy active job
        let _active_rx = state
            .compute
            .register_active("cjob_blocker", "local-pc", Some("agt-auto".into()));

        // 1. Submit an auto-routed job with omitted infra_id -> queues automatically (FIFO)
        let (queued_job, was_queued) = submit_auto_or_queued_compute_job(
            &state,
            ComputeExecRequest {
                infra_id: String::new(),
                command: "echo auto-slot-ran".into(),
                access_tier: ComputeAccessTier::IsolatedBuild,
                isolation: ComputeIsolationMode::SandboxDir,
                sync_workspace: ComputeWorkspaceSyncMode::None,
                workdir: None,
                container_image: None,
                timeout_secs: Some(30),
                env: BTreeMap::new(),
                fetch_artifacts: vec![],
                project_id: None,
                requester_entity_id: Some("agt-auto".into()),
                workspace_patch: None,
                wait: false,
                max_cpus: None,
                max_memory_mb: None,
                max_disk_mb: None,
                priority: ComputeJobPriority::Normal,
                cache_volume: None,
                sync_dry_run: false,
                sync_commit: None,
                sync_archive_path: None,
                workspace_archive_b64: None,
                delegated_grant: None,
                cleanup_image: false,
            },
            None,
            None,
            true,
            None,
        )
        .await
        .expect("auto-routed job should enqueue when all slots are busy");
        assert!(was_queued);
        assert_eq!(queued_job.status, ComputeJobStatus::Queued);

        // 2. Submit a second auto-routed job and reject it while still queued
        let (rejected_job, _) = submit_auto_or_queued_compute_job(
            &state,
            ComputeExecRequest {
                infra_id: "auto".into(),
                command: "echo should-be-rejected".into(),
                access_tier: ComputeAccessTier::IsolatedBuild,
                isolation: ComputeIsolationMode::SandboxDir,
                sync_workspace: ComputeWorkspaceSyncMode::None,
                workdir: None,
                container_image: None,
                timeout_secs: Some(30),
                env: BTreeMap::new(),
                fetch_artifacts: vec![],
                project_id: None,
                requester_entity_id: Some("agt-auto".into()),
                workspace_patch: None,
                wait: false,
                max_cpus: None,
                max_memory_mb: None,
                max_disk_mb: None,
                priority: ComputeJobPriority::Normal,
                cache_volume: None,
                sync_dry_run: false,
                sync_commit: None,
                sync_archive_path: None,
                workspace_archive_b64: None,
                delegated_grant: None,
                cleanup_image: false,
            },
            None,
            None,
            true,
            None,
        )
        .await
        .expect("second queued job should enqueue");
        let cancelled = state
            .compute
            .cancel_job(&rejected_job.job_id, None, "Rejected from Kanban")
            .unwrap();
        assert!(cancelled, "cancel_job must cancel queued jobs too");

        // Wait briefly for cancelled status to land
        tokio::time::sleep(Duration::from_millis(80)).await;
        let rej_state = state.compute.get_job(&rejected_job.job_id).unwrap();
        assert_eq!(rej_state.status, ComputeJobStatus::Cancelled);

        // 3. Raise max_concurrent_jobs live from 1 -> 2 -> queued_job wakes immediately and runs!
        update_local_compute_policy(
            &state,
            &UpdateComputePolicyRequest {
                max_concurrent_jobs: Some(2),
                ..Default::default()
            },
        )
        .unwrap();

        let mut finished = None;
        for _ in 0..80 {
            if let Some(j) = state.compute.get_job(&queued_job.job_id) {
                if j.status.is_terminal() {
                    finished = Some(j);
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let done = finished.expect("queued job should wake immediately when max_concurrent_jobs rises live");
        assert_eq!(done.infra_id, "local-pc");
        assert_eq!(done.status, ComputeJobStatus::Succeeded);
        assert!(done.stdout_tail.contains("auto-slot-ran"));

        state.compute.unregister_active("cjob_blocker");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn job_exceeding_agent_timeout_secs_is_automatically_killed_by_daemon() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-timeout-kill-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        update_local_compute_policy(
            &state,
            &UpdateComputePolicyRequest {
                allow_isolated_builds: Some(true),
                isolated_builds_require_approval: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        state
            .store
            .upsert_permission_rule(PermissionRule {
                id: "rule_timeout_sbx".into(),
                subject: "entity:agt-timeout".into(),
                capability: "compute.exec.sandbox_dir.local-pc".into(),
                effect: PolicyEffect::Allow,
                expires_at: None,
                reason: "unit test explicit sandbox_dir grant".into(),
            })
            .unwrap();

        let job = start_compute_job(
            &state,
            ComputeExecRequest {
                infra_id: "local-pc".into(),
                command: "sleep 30".into(),
                access_tier: ComputeAccessTier::IsolatedBuild,
                isolation: ComputeIsolationMode::SandboxDir,
                sync_workspace: ComputeWorkspaceSyncMode::None,
                workdir: None,
                container_image: None,
                timeout_secs: Some(5),
                env: BTreeMap::new(),
                fetch_artifacts: vec![],
                project_id: None,
                requester_entity_id: Some("agt-timeout".into()),
                workspace_patch: None,
                wait: true,
                max_cpus: None,
                max_memory_mb: None,
                max_disk_mb: None,
                priority: ComputeJobPriority::Normal,
                cache_volume: None,
                sync_dry_run: false,
                sync_commit: None,
                sync_archive_path: None,
                workspace_archive_b64: None,
                delegated_grant: None,
                cleanup_image: false,
            },
            false,
        )
        .await
        .expect("timed out job should return Completed record with TimedOut status");

        assert_eq!(job.status, ComputeJobStatus::TimedOut);
        assert_eq!(job.timeout_secs, Some(5));
        assert!(
            job.kill_reason
                .as_deref()
                .unwrap_or("")
                .contains("exceeded 5s timeout"),
            "expected timeout kill_reason, got: {:?}",
            job.kill_reason
        );
        assert_eq!(
            state.compute.active_count_for_infra("local-pc"),
            0,
            "timed out job must release its machine slot immediately"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn spicy_sessions_can_always_view_visible_compute_catalog_while_preserving_boundaries() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-spicy-cat-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());
        let now = Utc::now();

        // Keep default `catalog_requires_approval: true` on local-pc and add three remote stations:
        // 1) Normal visible station (`catalog_requires_approval: true`, `strict_mode: false`)
        // 2) Hidden station (`catalog_visible: false`)
        // 3) Strict-mode station (`strict_mode: true`)
        let mk_infra = |id: &str, name: &str, visible: bool, strict: bool| ManagedInfraSpec {
            id: id.into(),
            name: name.into(),
            mode: ManagedInfraMode::HostNode,
            endpoint: "http://127.0.0.1:9".into(),
            endpoints: vec![],
            connectivity: Default::default(),
            auth_mode: InfraAuthMode::Disabled,
            oidc: None,
            allocation_mode: metrodeck_protocol::SessionAllocationMode::SharedHost,
            drivers: vec!["docker".into()],
            has_credentials: false,
            health: HealthState::Healthy,
            version: Some("0.4.4".into()),
            last_seen_at: Some(now),
            setup_state: None,
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            strict_mode: strict,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: ComputeHostPolicy {
                catalog_visible: visible,
                catalog_requires_approval: true,
                isolated_builds_require_approval: true,
                ..Default::default()
            },
            tags: vec![],
            metadata: BTreeMap::new(),
            created_at: now,
            updated_at: now,
        };
        state
            .store
            .upsert_managed_infra(mk_infra("host-build-pc", "BuildPC", true, false))
            .unwrap();
        state
            .store
            .upsert_managed_infra(mk_infra("host-hidden-box", "HiddenBox", false, false))
            .unwrap();
        state
            .store
            .upsert_managed_infra(mk_infra("host-strict-box", "StrictBox", true, true))
            .unwrap();

        let mk_agent = |id: &str, yolo: bool, perm: Option<&str>| metrodeck_protocol::AgentSessionSpec {
            entity_id: id.into(),
            name: id.into(),
            runtime: metrodeck_protocol::AgentRuntime::Claude,
            transport: metrodeck_protocol::AgentTransport::Tmux,
            role: "worker".into(),
            host_id: "local".into(),
            infra_id: None,
            environment_id: None,
            sandbox_id: format!("sbx-{id}"),
            lockai_session_id: None,
            conversation_id: None,
            project_id: Some("proj-spicy".into()),
            integration_id: None,
            mcp_ids: vec![],
            clawtree_session: Some(id.into()),
            worktree_mode: Default::default(),
            worktree_path: Some(tmp.to_string_lossy().into_owned()),
            worktree_branch: None,
            shared_worktree_agent_id: None,
            execution_target: Default::default(),
            execution_distro: None,
            model: None,
            effort: None,
            yolo,
            permission_mode: perm.map(String::from),
            active_goal: None,
            status: metrodeck_protocol::EntityStatus::Idle,
            created_at: Some(now),
            updated_at: now,
        };
        state
            .store
            .upsert_agent_session(mk_agent("agt-spicy-yolo", true, None))
            .unwrap();
        state
            .store
            .upsert_agent_session(mk_agent("agt-spicy-perm", false, Some("bypassPermissions")))
            .unwrap();
        state
            .store
            .upsert_agent_session(mk_agent("agt-guarded", false, Some("default")))
            .unwrap();

        // 1. Guarded (non-Spicy) session is STILL gated when catalog_requires_approval=true
        let guarded_cat = build_compute_catalog(
            &state,
            &CatalogQueryOptions {
                requester_entity_id: Some("agt-guarded".into()),
                project_id: Some("proj-spicy".into()),
                operator_mode: false,
                ..Default::default()
            },
        )
        .await;
        assert!(!guarded_cat.catalog_authorized);
        assert!(guarded_cat.entries.is_empty());
        assert_eq!(guarded_cat.gated_station_count, 3); // local-pc + host-build-pc + host-strict-box

        // 2. Spicy sessions (both `yolo: true` and `permission_mode: "bypassPermissions"`)
        //    automatically see local-pc and host-build-pc, while HiddenBox stays hidden and
        //    StrictBox stays gated.
        for spicy_id in ["agt-spicy-yolo", "agt-spicy-perm"] {
            let spicy_cat = build_compute_catalog(
                &state,
                &CatalogQueryOptions {
                    requester_entity_id: Some(spicy_id.into()),
                    project_id: Some("proj-spicy".into()),
                    operator_mode: false,
                    ..Default::default()
                },
            )
            .await;
            assert!(spicy_cat.catalog_authorized, "{spicy_id} should be catalog_authorized");
            let ids: Vec<&str> = spicy_cat.entries.iter().map(|e| e.infra_id.as_str()).collect();
            assert!(ids.contains(&"local-pc"), "{spicy_id} should see local-pc: {ids:?}");
            assert!(ids.contains(&"host-build-pc"), "{spicy_id} should see host-build-pc: {ids:?}");
            assert!(!ids.contains(&"host-hidden-box"), "{spicy_id} must NOT see hidden host");
            assert!(!ids.contains(&"host-strict-box"), "{spicy_id} must NOT bypass strict_mode");
            assert_eq!(spicy_cat.gated_station_count, 1, "only strict-mode host should stay gated");

            // Spicy catalog visibility MUST NOT grant isolated_build execution!
            let build_entry = spicy_cat
                .entries
                .iter()
                .find(|e| e.infra_id == "host-build-pc")
                .unwrap();
            assert!(
                !build_entry
                    .authorized_tiers
                    .contains(&ComputeAccessTier::IsolatedBuild),
                "Spicy catalog access must NOT auto-authorize isolated_build"
            );
        }

        // 3. Spicy session can inspect read-only container_engine status on local-pc without
        //    a separate catalog grant, while mutating `setup` remains 403.
        let status_ok = manage_container_engine(
            &state,
            ContainerEngineRequest {
                infra_id: "local-pc".into(),
                action: ContainerEngineAction::Status,
                cpus: None,
                memory_gb: None,
                disk_gb: None,
                profile: None,
                image: None,
                project_id: Some("proj-spicy".into()),
                requester_entity_id: Some("agt-spicy-yolo".into()),
                delegated_grant: None,
            },
            false,
        )
        .await;
        assert!(
            status_ok.is_ok(),
            "Spicy session should be allowed read-only container_engine status: {status_ok:?}"
        );
        let setup_err = manage_container_engine(
            &state,
            ContainerEngineRequest {
                infra_id: "local-pc".into(),
                action: ContainerEngineAction::Setup,
                cpus: None,
                memory_gb: None,
                disk_gb: None,
                profile: None,
                image: None,
                project_id: Some("proj-spicy".into()),
                requester_entity_id: Some("agt-spicy-yolo".into()),
                delegated_grant: None,
            },
            false,
        )
        .await
        .expect_err("Spicy session must NOT bypass container_engine_setup authorization");
        assert_eq!(setup_err.0, StatusCode::FORBIDDEN);

        // 4. Explicit Deny rule on `compute.catalog.host-build-pc` overrides Spicy visibility
        state
            .store
            .upsert_permission_rule(PermissionRule {
                id: "rule_deny_spicy_cat".into(),
                subject: "entity:agt-spicy-yolo".into(),
                capability: "compute.catalog.host-build-pc".into(),
                effect: PolicyEffect::Deny,
                expires_at: None,
                reason: "explicit deny test".into(),
            })
            .unwrap();
        let after_deny = build_compute_catalog(
            &state,
            &CatalogQueryOptions {
                requester_entity_id: Some("agt-spicy-yolo".into()),
                project_id: Some("proj-spicy".into()),
                operator_mode: false,
                ..Default::default()
            },
        )
        .await;
        let ids_after: Vec<&str> = after_deny.entries.iter().map(|e| e.infra_id.as_str()).collect();
        assert!(ids_after.contains(&"local-pc"));
        assert!(
            !ids_after.contains(&"host-build-pc"),
            "explicit Deny rule must still block Spicy session from viewing host-build-pc"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
