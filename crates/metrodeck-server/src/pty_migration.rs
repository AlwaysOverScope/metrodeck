//! Idle-safe, zero-disruption migration engine from legacy `tmux` sessions to `metrodeck-pty`.
//!
//! When a MetroDeck host upgrades to `metrodeck-pty`, already-running legacy `tmux` sessions
//! continue working transparently (reads, prompts, interrupts, and WebSocket terminal attach
//! route per-session). This module automatically and safely transitions idle, unattached,
//! resumable legacy `tmux` sessions into `metrodeck-pty`:
//!
//! 1. Never interrupts busy sessions (`Working`, `WaitingOnSubagents`, `NeedsInput`,
//!    `Provisioning`, busy pane spinner, active interactive prompt, or live subagents).
//! 2. Never disconnects attached human `tmux` clients (`tmux list-clients`).
//! 3. Never kills non-resumable plain shells (`AgentRuntime::Custom`) unless explicitly forced.
//! 4. Performs **atomic cutover**: harvests & persists `conversation_id`, spawns the resumed
//!    session inside `metrodeck-pty` FIRST, polls until `metrodeck-pty` reports `alive == true`
//!    after a brief stability check, and ONLY THEN terminates the old idle `tmux` session.
//!    If `metrodeck-pty` fails to boot or exits immediately, the original `tmux` session is
//!    left 100% untouched.

use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use axum::{extract::State, http::StatusCode, Json};
use chrono::Utc;
use metrodeck_protocol::{
    AgentRuntime, AgentSessionSpec, AgentTransport, EntityStatus, SessionExecutionTarget,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::pty_backend::{
    is_pty_enabled_or_running, is_pty_preferred_for_new_native_sessions, PtyPool,
};
use crate::recovery::ResumeLaunch;
use crate::state::AppState;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct MigrateOptions {
    /// Optional single agent entity ID to migrate (omit to evaluate all local sessions).
    #[serde(default)]
    pub agent_id: Option<String>,
    /// Bypass busy/attached/non-resumable safety guards (for explicit operator override).
    #[serde(default)]
    pub force: bool,
    /// Inspect and report what would migrate without spawning or killing any sessions.
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationOutcome {
    Migrated,
    WouldMigrate,
    AlreadyPty,
    NotRunning,
    SkippedBusy,
    SkippedAttached,
    SkippedNonResumable,
    SkippedNonNative,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionMigrationEntry {
    pub agent_id: String,
    pub session_name: String,
    pub runtime: String,
    pub outcome: MigrationOutcome,
    pub conversation_id: Option<String>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MigrationReport {
    pub started_at: String,
    pub finished_at: String,
    pub dry_run: bool,
    pub force: bool,
    pub migrated: usize,
    pub would_migrate: usize,
    pub already_pty: usize,
    pub remaining_legacy_tmux: usize,
    pub skipped_busy: usize,
    pub skipped_attached: usize,
    pub skipped_non_resumable: usize,
    pub failed: usize,
    pub entries: Vec<SessionMigrationEntry>,
}

fn last_report_store() -> &'static Mutex<Option<MigrationReport>> {
    static LAST: OnceLock<Mutex<Option<MigrationReport>>> = OnceLock::new();
    LAST.get_or_init(|| Mutex::new(None))
}

fn migration_pass_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

pub fn last_migration_report() -> Option<MigrationReport> {
    last_report_store()
        .lock()
        .ok()
        .and_then(|g| g.clone())
}

fn record_migration_report(report: &MigrationReport) {
    if let Ok(mut g) = last_report_store().lock() {
        *g = Some(report.clone());
    }
}

fn auto_migrate_enabled() -> bool {
    match std::env::var("METRODECK_PTY_AUTO_MIGRATE") {
        Ok(v) => {
            let low = v.trim().to_ascii_lowercase();
            !(low == "0" || low == "false" || low == "off" || low == "no")
        }
        Err(_) => true,
    }
}

/// Check whether any human client is currently attached to a legacy `tmux` session.
pub async fn is_legacy_tmux_attached(
    session_name: &str,
    target: SessionExecutionTarget,
    distro: Option<&str>,
) -> bool {
    let bare = crate::pty_backend::bare_session_name(session_name);
    let exact = format!("={bare}");
    let mut cmd = crate::tmux::tmux_command_for(target, distro);
    cmd.args(["list-clients", "-t", &exact, "-F", "#{client_name}"]);
    match tokio::time::timeout(Duration::from_secs(3), cmd.output()).await {
        Ok(Ok(out)) if out.status.success() => !String::from_utf8_lossy(&out.stdout).trim().is_empty(),
        _ => false,
    }
}

/// List all session names currently hosted in legacy `tmux` on this host.
pub async fn list_legacy_tmux_session_names() -> Vec<String> {
    let mut cmd = crate::tmux::tmux_command();
    cmd.args(["list-sessions", "-F", "#{session_name}"]);
    match tokio::time::timeout(Duration::from_secs(3), cmd.output()).await {
        Ok(Ok(out)) if out.status.success() => String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect(),
        _ => Vec::new(),
    }
}

fn runtime_label(rt: &AgentRuntime) -> String {
    match rt {
        AgentRuntime::Agy => "agy".into(),
        AgentRuntime::Claude => "claude".into(),
        AgentRuntime::Codex => "codex".into(),
        AgentRuntime::Custom(s) => format!("custom:{s}"),
    }
}

fn resolve_agent_cwd(state: &AppState, spec: &AgentSessionSpec) -> Option<String> {
    if let Some(ref wt) = spec.worktree_path {
        let trimmed = wt.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    spec.project_id
        .as_deref()
        .and_then(|pid| state.store.get_project(pid).ok())
        .and_then(|p| p.workspace_seed)
        .filter(|s| !s.trim().is_empty())
}

/// Determine if a session can be resumed cleanly into `metrodeck-pty` without losing state,
/// returning `Some(discovered_conversation_id)` (or `Some(None)` for `--continue` fallback).
fn check_session_resumable(
    state: &AppState,
    spec: &AgentSessionSpec,
) -> Option<Option<String>> {
    if matches!(spec.runtime, AgentRuntime::Custom(_)) {
        return None;
    }
    if let Some(cid) = spec
        .conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(Some(cid.to_string()));
    }
    let cwd = resolve_agent_cwd(state, spec);
    let env_map = state
        .integrations
        .resolve_local_exec_env(&spec.runtime, spec.integration_id.as_deref())
        .map(|(_, env)| env)
        .unwrap_or_default();
    match crate::recovery::resolve_resume_plan(state, spec, &env_map, cwd.as_deref()) {
        ResumeLaunch::Resume { id, .. } => Some(Some(id)),
        ResumeLaunch::Continue => Some(None),
        ResumeLaunch::Fresh { .. } => None,
    }
}

/// Verify that a freshly spawned `metrodeck-pty` session stays alive across a brief settle check.
async fn verify_pty_session_alive(session_name: &str) -> Result<(), String> {
    let mut saw_alive = false;
    for _ in 0..15 {
        if let Some(info) = PtyPool::global().session_info(session_name).await {
            if info.alive {
                saw_alive = true;
                break;
            }
            return Err(format!(
                "metrodeck-pty session exited immediately (code={:?})",
                info.exit_code
            ));
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    if !saw_alive {
        return Err("timed out waiting for metrodeck-pty session to appear".into());
    }
    // Brief stability dwell so immediate launch failures (missing CLI / bad flag) are caught
    // BEFORE we terminate the legacy tmux session.
    tokio::time::sleep(Duration::from_millis(300)).await;
    match PtyPool::global().session_info(session_name).await {
        Some(info) if info.alive => Ok(()),
        Some(info) => Err(format!(
            "metrodeck-pty session exited during startup verification (code={:?})",
            info.exit_code
        )),
        None => Err("metrodeck-pty session disappeared during startup verification".into()),
    }
}

/// Execute an idle-safe migration pass moving eligible legacy `tmux` sessions into `metrodeck-pty`.
pub async fn migrate_legacy_tmux_sessions(
    state: &AppState,
    opts: MigrateOptions,
) -> MigrationReport {
    let _pass_guard = migration_pass_lock().lock().await;
    let started_at = Utc::now().to_rfc3339();
    let mut report = MigrationReport {
        started_at,
        finished_at: String::new(),
        dry_run: opts.dry_run,
        force: opts.force,
        migrated: 0,
        would_migrate: 0,
        already_pty: 0,
        remaining_legacy_tmux: 0,
        skipped_busy: 0,
        skipped_attached: 0,
        skipped_non_resumable: 0,
        failed: 0,
        entries: Vec::new(),
    };

    if !is_pty_preferred_for_new_native_sessions() && !opts.force {
        report.finished_at = Utc::now().to_rfc3339();
        record_migration_report(&report);
        return report;
    }

    let sessions = match state.store.list_agent_sessions() {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(error = %e, "pty migration failed to list agent sessions");
            report.finished_at = Utc::now().to_rfc3339();
            record_migration_report(&report);
            return report;
        }
    };

    for mut spec in sessions {
        if let Some(ref target_id) = opts.agent_id {
            if &spec.entity_id != target_id {
                continue;
            }
        }
        if spec.transport != AgentTransport::Tmux {
            continue;
        }
        let sess_name =
            crate::tmux::tmux_session_name(&spec.entity_id, spec.clawtree_session.as_deref());
        let rt_label = runtime_label(&spec.runtime);

        if spec.execution_target != SessionExecutionTarget::Native {
            report.entries.push(SessionMigrationEntry {
                agent_id: spec.entity_id.clone(),
                session_name: sess_name,
                runtime: rt_label,
                outcome: MigrationOutcome::SkippedNonNative,
                conversation_id: spec.conversation_id.clone(),
                detail: Some(format!("execution_target={:?}", spec.execution_target)),
            });
            continue;
        }

        // Already running in metrodeck-pty?
        if is_pty_enabled_or_running() && PtyPool::global().has_session(&sess_name).await {
            report.already_pty += 1;
            report.entries.push(SessionMigrationEntry {
                agent_id: spec.entity_id.clone(),
                session_name: sess_name,
                runtime: rt_label,
                outcome: MigrationOutcome::AlreadyPty,
                conversation_id: spec.conversation_id.clone(),
                detail: None,
            });
            continue;
        }

        // Only migrate sessions that actually exist in legacy tmux right now.
        if !crate::tmux::has_legacy_tmux_session_for(
            &sess_name,
            spec.execution_target,
            spec.execution_distro.as_deref(),
        )
        .await
        {
            report.entries.push(SessionMigrationEntry {
                agent_id: spec.entity_id.clone(),
                session_name: sess_name,
                runtime: rt_label,
                outcome: MigrationOutcome::NotRunning,
                conversation_id: spec.conversation_id.clone(),
                detail: None,
            });
            continue;
        }

        // 1. Busy / active turn / interactive prompt / live subagents guard.
        if !opts.force {
            let status_busy = spec.status.is_mid_turn()
                || matches!(
                    spec.status,
                    EntityStatus::NeedsInput | EntityStatus::Provisioning
                );
            let pane_busy_reason = if status_busy {
                Some(format!("status={:?}", spec.status))
            } else if let Ok(pane) = crate::tmux::capture_pane_plain_for(
                &sess_name,
                spec.execution_target,
                spec.execution_distro.as_deref(),
            )
            .await
            {
                if crate::engine::pane_looks_busy(&pane) {
                    Some("pane_looks_busy".into())
                } else if crate::tmux::detect_interactive_prompt_in_pane(&pane).is_some() {
                    Some("interactive_prompt_open".into())
                } else if crate::tmux::pane_has_running_subagents(&pane) {
                    Some("running_subagents".into())
                } else {
                    None
                }
            } else {
                None
            };

            if let Some(reason) = pane_busy_reason {
                report.skipped_busy += 1;
                report.remaining_legacy_tmux += 1;
                report.entries.push(SessionMigrationEntry {
                    agent_id: spec.entity_id.clone(),
                    session_name: sess_name,
                    runtime: rt_label,
                    outcome: MigrationOutcome::SkippedBusy,
                    conversation_id: spec.conversation_id.clone(),
                    detail: Some(reason),
                });
                continue;
            }
        }

        // 2. Attached human tmux client guard.
        if !opts.force
            && is_legacy_tmux_attached(
                &sess_name,
                spec.execution_target,
                spec.execution_distro.as_deref(),
            )
            .await
        {
            report.skipped_attached += 1;
            report.remaining_legacy_tmux += 1;
            report.entries.push(SessionMigrationEntry {
                agent_id: spec.entity_id.clone(),
                session_name: sess_name,
                runtime: rt_label,
                outcome: MigrationOutcome::SkippedAttached,
                conversation_id: spec.conversation_id.clone(),
                detail: Some("human tmux client attached".into()),
            });
            continue;
        }

        // Harvest latest conversation_id & mode from the live tmux session before checking
        // resumability so freshly active conversations are always captured.
        crate::recovery::harvest_live_session(state, &spec, &sess_name).await;
        if let Ok(refreshed) = state.store.get_agent_session(&spec.entity_id) {
            spec = refreshed;
        }

        // 3. Resumability guard (never discard plain shell or unpersisted conversation state).
        let discovered_cid = match check_session_resumable(state, &spec) {
            Some(cid) => cid,
            None if !opts.force => {
                report.skipped_non_resumable += 1;
                report.remaining_legacy_tmux += 1;
                report.entries.push(SessionMigrationEntry {
                    agent_id: spec.entity_id.clone(),
                    session_name: sess_name,
                    runtime: rt_label,
                    outcome: MigrationOutcome::SkippedNonResumable,
                    conversation_id: spec.conversation_id.clone(),
                    detail: Some(
                        "no resumable conversation transcript yet (or plain custom shell); pass force=true to override".into(),
                    ),
                });
                continue;
            }
            None => spec.conversation_id.clone(),
        };

        if opts.dry_run {
            report.would_migrate += 1;
            report.remaining_legacy_tmux += 1;
            report.entries.push(SessionMigrationEntry {
                agent_id: spec.entity_id.clone(),
                session_name: sess_name,
                runtime: rt_label,
                outcome: MigrationOutcome::WouldMigrate,
                conversation_id: discovered_cid.or(spec.conversation_id.clone()),
                detail: Some("eligible for atomic tmux -> metrodeck-pty cutover".into()),
            });
            continue;
        }

        // Persist discovered conversation_id BEFORE cutover so `ensure_pty_session_for_migration`
        // resumes the exact same conversation.
        if let Some(ref cid) = discovered_cid {
            if spec.conversation_id.as_deref() != Some(cid.as_str()) {
                spec.conversation_id = Some(cid.clone());
                spec.updated_at = Utc::now();
                let _ = state.store.upsert_agent_session(spec.clone());
            }
        }

        // 4. Atomic cutover: spawn inside metrodeck-pty FIRST while legacy tmux stays alive.
        match crate::tmux::ensure_pty_session_for_migration(state, &spec.entity_id).await {
            Ok(res) => match verify_pty_session_alive(&sess_name).await {
                Ok(()) => {
                    // Verified alive in metrodeck-pty — now safe to retire the old idle tmux session.
                    let _ = crate::tmux::kill_legacy_tmux_session_for(
                        &sess_name,
                        spec.execution_target,
                        spec.execution_distro.as_deref(),
                    )
                    .await;
                    tracing::info!(
                        agent_id = %spec.entity_id,
                        session = %sess_name,
                        conversation_id = ?res.conversation_id,
                        resume_source = %res.resume_source,
                        "migrated idle legacy tmux session to metrodeck-pty"
                    );
                    let _ = state.store.append_event(
                        "agent.terminal_migrated",
                        Some(spec.entity_id.clone()),
                        spec.project_id.clone(),
                        json!({
                            "agent_id": spec.entity_id,
                            "session_name": sess_name,
                            "from": "tmux",
                            "to": "metrodeck-pty",
                            "conversation_id": res.conversation_id,
                            "resume_source": res.resume_source,
                            "forced": opts.force,
                        }),
                    );
                    report.migrated += 1;
                    report.entries.push(SessionMigrationEntry {
                        agent_id: spec.entity_id.clone(),
                        session_name: sess_name,
                        runtime: rt_label,
                        outcome: MigrationOutcome::Migrated,
                        conversation_id: res.conversation_id,
                        detail: Some(format!("resume_source={}", res.resume_source)),
                    });
                }
                Err(verify_err) => {
                    // Roll back the failed metrodeck-pty entry and preserve the untouched legacy tmux session.
                    let _ = PtyPool::global().kill(&sess_name).await;
                    tracing::warn!(
                        agent_id = %spec.entity_id,
                        session = %sess_name,
                        error = %verify_err,
                        "metrodeck-pty verification failed; preserving legacy tmux session untouched"
                    );
                    report.failed += 1;
                    report.remaining_legacy_tmux += 1;
                    report.entries.push(SessionMigrationEntry {
                        agent_id: spec.entity_id.clone(),
                        session_name: sess_name,
                        runtime: rt_label,
                        outcome: MigrationOutcome::Failed,
                        conversation_id: spec.conversation_id.clone(),
                        detail: Some(verify_err),
                    });
                }
            },
            Err(spawn_err) => {
                tracing::warn!(
                    agent_id = %spec.entity_id,
                    session = %sess_name,
                    error = %spawn_err,
                    "failed to spawn replacement metrodeck-pty session; preserving legacy tmux session"
                );
                report.failed += 1;
                report.remaining_legacy_tmux += 1;
                report.entries.push(SessionMigrationEntry {
                    agent_id: spec.entity_id.clone(),
                    session_name: sess_name,
                    runtime: rt_label,
                    outcome: MigrationOutcome::Failed,
                    conversation_id: spec.conversation_id.clone(),
                    detail: Some(spawn_err),
                });
            }
        }
    }

    report.finished_at = Utc::now().to_rfc3339();
    record_migration_report(&report);
    report
}

/// Spawn the background supervisor that quietly migrates idle legacy `tmux` sessions to
/// `metrodeck-pty` after daemon startup without ever interrupting active turns or attached users.
pub fn spawn_pty_migration_supervisor(state: AppState) {
    if !auto_migrate_enabled() {
        tracing::info!("metrodeck-pty auto-migration disabled via METRODECK_PTY_AUTO_MIGRATE");
        return;
    }
    if !is_pty_preferred_for_new_native_sessions() {
        return;
    }
    tokio::spawn(async move {
        // Let recovery + status reconciliation settle after daemon boot before migrating.
        tokio::time::sleep(Duration::from_secs(15)).await;
        loop {
            let report = migrate_legacy_tmux_sessions(&state, MigrateOptions::default()).await;
            if report.migrated > 0 {
                tracing::info!(
                    migrated = report.migrated,
                    remaining = report.remaining_legacy_tmux,
                    skipped_busy = report.skipped_busy,
                    skipped_attached = report.skipped_attached,
                    "background tmux -> metrodeck-pty migration pass completed"
                );
            }
            let next_wait = if report.remaining_legacy_tmux > 0 {
                Duration::from_secs(60)
            } else {
                Duration::from_secs(300)
            };
            tokio::time::sleep(next_wait).await;
        }
    });
}

/// `GET /api/v1/system/terminal/status` — inspect `metrodeck-pty` sidecar status, active PTY
/// sessions, remaining legacy `tmux` sessions, and the most recent migration pass report.
pub async fn api_terminal_status(
    State(state): State<AppState>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let backend = PtyPool::global().status().await;
    let pty_sessions = if is_pty_enabled_or_running() {
        PtyPool::global().list_sessions().await.unwrap_or_default()
    } else {
        Vec::new()
    };
    let legacy_all = list_legacy_tmux_session_names().await;
    let known_specs = state.store.list_agent_sessions().unwrap_or_default();
    let known_names: std::collections::HashSet<String> = known_specs
        .iter()
        .filter(|s| s.transport == AgentTransport::Tmux)
        .map(|s| crate::tmux::tmux_session_name(&s.entity_id, s.clawtree_session.as_deref()))
        .collect();
    let legacy_managed: Vec<String> = legacy_all
        .iter()
        .filter(|name| known_names.contains(name.as_str()))
        .cloned()
        .collect();

    Ok(Json(json!({
        "ok": true,
        "auto_migrate_enabled": auto_migrate_enabled(),
        "backend": backend,
        "pty_sessions": pty_sessions,
        "legacy_tmux_sessions": legacy_managed,
        "legacy_tmux_total_count": legacy_all.len(),
        "last_migration": last_migration_report(),
    })))
}

/// `POST /api/v1/system/terminal/migrate` — trigger an idle-safe (or optional `force`/`dry_run`)
/// migration pass moving legacy `tmux` agent sessions over to `metrodeck-pty`.
pub async fn api_terminal_migrate(
    State(state): State<AppState>,
    body: Option<Json<MigrateOptions>>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let opts = body.map(|Json(o)| o).unwrap_or_default();
    let report = migrate_legacy_tmux_sessions(&state, opts).await;
    Ok(Json(json!({
        "ok": true,
        "report": report,
    })))
}
