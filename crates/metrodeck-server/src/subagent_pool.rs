//! Long-Lived Subagent Pool Engine.
//!
//! Provides a persistent catalog of named specialist subagents backed by Transferable Agent
//! Capsules (`crate::capsules`), hybrid residency (`AlwaysWarm` / `WarmTtl` / `OnDemand`),
//! prompt-cache-aware wake policy (`Auto`: full capsule resume vs lean `FreshWithNotes`),
//! in-place auto-cleared scratch directories (`subagent-scratch/<pool_id>/work`), and MCP
//! discovery/dispatch/handoff tools so main agents can autonomously select and reuse specialists.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::Utc;
use metrodeck_protocol::{
    AgentRuntime, AgentSecurityProfile, CreateAgentCapsuleRequest, DispatchSubagentPoolRequest,
    EntityStatus, PromptAgentRequest, RegisterSubagentPoolRequest, RestoreAgentCapsuleRequest,
    SaveSubagentPoolNotesRequest, SpawnAgentRequest, SubagentPoolDispatchRecord,
    SubagentPoolMember, SubagentPoolState, SubagentResidencyMode, SubagentResumeMode,
    SubagentWorkspaceMode, UpdateSubagentPoolRequest, WorktreeMode,
};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::capsules::{capture_agent_capsule, is_privileged_role, restore_agent_capsule};
use crate::infra_registry::get_or_create_local_machine_infra_id;
use crate::state::AppState;

const MAX_RECENT_DISPATCHES: usize = 20;
const POOL_SUPERVISOR_INTERVAL_SECS: u64 = 30;
pub const MAX_SUBAGENT_POOL_PER_PROJECT: usize = 16;
pub const MAX_SUBAGENT_POOL_GLOBAL: usize = 64;

type ApiResult<T> = Result<Json<T>, (StatusCode, Json<Value>)>;

fn api_err(status: StatusCode, msg: impl Into<String>) -> (StatusCode, Json<Value>) {
    (status, Json(json!({ "ok": false, "error": msg.into() })))
}

// ============================================================================
// Pool ID Hygiene & In-Place Auto-Cleared Scratch Workspaces
// ============================================================================

pub fn sanitize_pool_id(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 96 {
        return Err("pool_id must be 1..96 characters".into());
    }
    let clean: String = trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let collapsed = clean.trim_matches('-').to_string();
    if collapsed.is_empty() {
        return Err("pool_id cannot be empty after sanitization".into());
    }
    Ok(collapsed)
}

/// Root directory containing all pooled subagent ephemeral scratch directories.
pub fn subagent_scratch_root(state: &AppState) -> PathBuf {
    let base = state
        .config
        .workspaces_dir
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("data"));
    let root = base.join("subagent-scratch");
    if root.is_absolute() {
        root
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(root)
    }
}

/// Stable per-pool working directory (`<data>/subagent-scratch/<pool_id>/work`).
///
/// Keeping the directory path itself stable while wiping its contents in place preserves
/// Claude Code's `CLAUDE_CONFIG_DIR/projects/<mangled-cwd>/<cid>.jsonl` mapping while still
/// guaranteeing zero disk pile-up between dispatches.
pub fn subagent_scratch_work_dir(state: &AppState, pool_id: &str) -> Result<PathBuf, String> {
    let clean_id = sanitize_pool_id(pool_id)?;
    Ok(subagent_scratch_root(state).join(clean_id).join("work"))
}

/// Wipe all files and subdirectories *inside* `work_dir` while preserving `work_dir` itself.
/// Enforces strict containment under `scratch_root` and rejects symlinks.
pub fn clear_scratch_dir_in_place(scratch_root: &Path, work_dir: &Path) -> Result<usize, String> {
    std::fs::create_dir_all(scratch_root)
        .map_err(|e| format!("mkdir scratch root {}: {e}", scratch_root.display()))?;
    std::fs::create_dir_all(work_dir)
        .map_err(|e| format!("mkdir scratch work dir {}: {e}", work_dir.display()))?;

    let canon_root = std::fs::canonicalize(scratch_root)
        .map_err(|e| format!("canonicalize scratch root: {e}"))?;
    let canon_work = std::fs::canonicalize(work_dir)
        .map_err(|e| format!("canonicalize scratch work dir: {e}"))?;

    if !canon_work.starts_with(&canon_root) || canon_work == canon_root {
        return Err(format!(
            "refusing to clear scratch dir outside subagent-scratch root: {}",
            canon_work.display()
        ));
    }

    let mut removed = 0usize;
    let rd = std::fs::read_dir(&canon_work)
        .map_err(|e| format!("read scratch work dir {}: {e}", canon_work.display()))?;
    for entry in rd.flatten() {
        let p = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.file_type().is_symlink() || meta.is_file() {
            if std::fs::remove_file(&p).is_ok() {
                removed += 1;
            }
        } else if meta.is_dir() && std::fs::remove_dir_all(&p).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

// ============================================================================
// Prompt-Cache Window & Auto-Resume Strategy Heuristics
// ============================================================================

/// Conservative server-side prompt-cache TTL estimate (seconds) per AI runtime.
pub fn estimated_prompt_cache_ttl_secs(runtime: &AgentRuntime) -> i64 {
    match runtime {
        AgentRuntime::Claude => 300, // 5 min standard API/subagent TTL
        AgentRuntime::Agy => 1800,   // Gemini implicit context cache window
        AgentRuntime::Codex => 600,  // OpenAI automatic prefix cache window
        AgentRuntime::Custom(_) => 300,
    }
}

pub fn compute_warm_cache_likely(member: &SubagentPoolMember) -> bool {
    let Some(last_active) = member.last_active_at else {
        return false;
    };
    let age_secs = (Utc::now() - last_active).num_seconds();
    age_secs >= 0 && age_secs <= estimated_prompt_cache_ttl_secs(&member.runtime)
}

/// Choose the optimal wake mode (`ResumeCapsule` vs `FreshWithNotes`) when waking a dormant specialist.
pub fn decide_wake_strategy(
    member: &SubagentPoolMember,
    requested: SubagentResumeMode,
) -> SubagentResumeMode {
    match requested {
        SubagentResumeMode::ResumeCapsule => {
            if member.latest_capsule_id.is_some() {
                SubagentResumeMode::ResumeCapsule
            } else {
                SubagentResumeMode::FreshWithNotes
            }
        }
        SubagentResumeMode::FreshWithNotes => SubagentResumeMode::FreshWithNotes,
        SubagentResumeMode::Auto => {
            if member.latest_capsule_id.is_none() {
                return SubagentResumeMode::FreshWithNotes;
            }
            let warm_cache = compute_warm_cache_likely(member);
            if warm_cache
                || member.estimated_turns_in_capsule <= member.cold_resume_turn_threshold
            {
                SubagentResumeMode::ResumeCapsule
            } else {
                // Past provider prompt-cache TTL AND large accumulated history:
                // start lean seeded with curated handoff notes to avoid expensive cold cache rewrite.
                SubagentResumeMode::FreshWithNotes
            }
        }
    }
}

fn build_subagent_seed_context(member: &SubagentPoolMember) -> String {
    let mut parts = Vec::new();
    parts.push(format!(
        "[MetroDeck Pooled Subagent: {} (pool_id={}, role={})]",
        member.name, member.pool_id, member.role
    ));
    if !member.description.trim().is_empty() {
        parts.push(format!("Specialty: {}", member.description.trim()));
    }
    if !member.capabilities.is_empty() {
        parts.push(format!("Capabilities: {}", member.capabilities.join(", ")));
    }
    if let Some(last) = member
        .last_worked_on
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("Last worked on: {last}"));
    }
    if let Some(notes) = member
        .handoff_notes
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("Saved handoff notes:\n{notes}"));
    }
    if !member.learned_facts.is_empty() {
        let bullets = member
            .learned_facts
            .iter()
            .map(|f| format!("- {f}"))
            .collect::<Vec<_>>()
            .join("\n");
        parts.push(format!("Durable learned facts:\n{bullets}"));
    }
    parts.join("\n")
}

fn build_dispatch_prompt(
    member: &SubagentPoolMember,
    req: &DispatchSubagentPoolRequest,
    include_seed_context: bool,
) -> String {
    let mut blocks = Vec::new();
    if include_seed_context {
        blocks.push(build_subagent_seed_context(member));
    }
    if let Some(caller) = req
        .requested_by_agent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        blocks.push(format!("[Dispatched by agent id={caller}]"));
    }
    blocks.push(req.prompt.trim().to_string());

    let mut footer = format!(
        "[Pool Handoff Protocol: Your working directory is ephemeral and auto-cleared between dispatches — save any durable artifacts to project notes, Git, or external storage. When finished, call MetroDeck MCP `subagent_pool_save_notes` with pool_id=\"{}\" to record `last_worked_on`, `handoff_notes`, and any `append_facts` so your Agent Capsule stays up to date.]",
        member.pool_id
    );
    if let Some(caller) = req
        .requested_by_agent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(pid) = req
            .project_id
            .as_deref()
            .or(member.project_id.as_deref())
            .filter(|s| !s.trim().is_empty())
        {
            footer.push_str(&format!(
                "\n[Reply via MetroDeck MCP `send_message` with target=\"{caller}\" and project_id=\"{pid}\"]"
            ));
        } else {
            footer.push_str(&format!(
                "\n[Reply via MetroDeck MCP `send_message` with target=\"{caller}\"]"
            ));
        }
    }
    blocks.push(footer);
    blocks.join("\n\n")
}

/// Reconcile a pool member's live status against the local agent session table.
pub fn refresh_pool_member_live_state(state: &AppState, member: &mut SubagentPoolMember) {
    member.warm_cache_likely = compute_warm_cache_likely(member);
    let Some(ref aid) = member.active_agent_id else {
        member.state = SubagentPoolState::DormantCapsule;
        return;
    };
    match state.store.get_agent_session(aid) {
        Ok(spec) => {
            if spec.status.is_busy() {
                member.state = SubagentPoolState::Busy;
            } else if matches!(spec.status, EntityStatus::Stopped | EntityStatus::Error) {
                member.state = SubagentPoolState::DormantCapsule;
            } else {
                member.state = SubagentPoolState::WarmIdle;
            }
        }
        Err(_) => {
            member.active_agent_id = None;
            member.state = SubagentPoolState::DormantCapsule;
        }
    }
}

// ============================================================================
// Core Pool Operations (Register, Dispatch, Save Notes, Hibernate, Clear)
// ============================================================================

pub async fn register_subagent_pool_member(
    state: &AppState,
    req: RegisterSubagentPoolRequest,
) -> Result<SubagentPoolMember, String> {
    register_subagent_pool_member_inner(state, req, false, None).await
}

/// Hardened registration entrypoint for MCP / non-operator callers:
/// - Rejects custom runtimes, privileged roles (`admin`, `global_orchestrator`, `orchestrator`,
///   `coordinator`, `root`, `superuser`), `AgentSecurityProfile::Spicy`, and `AlwaysWarm`.
/// - Caps autonomy at the caller's own session security profile (never escalating `Isolated` -> `Guarded`).
pub async fn register_subagent_pool_member_from_mcp(
    state: &AppState,
    req: RegisterSubagentPoolRequest,
    caller_profile: Option<AgentSecurityProfile>,
) -> Result<SubagentPoolMember, String> {
    register_subagent_pool_member_inner(state, req, true, caller_profile).await
}

async fn register_subagent_pool_member_inner(
    state: &AppState,
    mut req: RegisterSubagentPoolRequest,
    from_mcp: bool,
    caller_profile: Option<AgentSecurityProfile>,
) -> Result<SubagentPoolMember, String> {
    let name = req.name.trim();
    if name.is_empty() {
        return Err("subagent pool name is required".into());
    }
    let role = if req.role.trim().is_empty() {
        "specialist".to_string()
    } else {
        req.role.trim().to_string()
    };

    if from_mcp {
        if matches!(req.runtime, AgentRuntime::Custom(_)) {
            return Err("custom runtimes are not permitted via MCP subagent_pool_register".into());
        }
        if is_privileged_role(&role) {
            return Err(format!(
                "permission denied: privileged role '{role}' cannot be registered via MCP subagent_pool_register"
            ));
        }
        if req.security_profile == AgentSecurityProfile::Spicy {
            return Err(
                "permission denied: security_profile 'spicy' (YOLO) is not permitted via MCP subagent_pool_register"
                    .into(),
            );
        }
        if caller_profile == Some(AgentSecurityProfile::Isolated)
            && req.security_profile != AgentSecurityProfile::Isolated
        {
            req.security_profile = AgentSecurityProfile::Isolated;
        }
        if req.residency_mode == SubagentResidencyMode::AlwaysWarm {
            return Err(
                "permission denied: residency_mode 'always_warm' is not permitted via MCP subagent_pool_register; use 'warm_ttl' or 'on_demand'"
                    .into(),
            );
        }
    }

    let pool_id = match req.pool_id.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(custom) => sanitize_pool_id(custom)?,
        None => sanitize_pool_id(&format!("pool-{}-{}", name, &Uuid::new_v4().simple().to_string()[..6]))?,
    };

    let target_project_id = req.project_id.clone().filter(|s| !s.trim().is_empty());
    let existing = state.store.get_subagent_pool_member(&pool_id).ok();
    if existing.is_none() {
        let all_members = state
            .store
            .list_subagent_pool_members(None)
            .map_err(|e| format!("list subagent pool members: {e}"))?;
        if all_members.len() >= MAX_SUBAGENT_POOL_GLOBAL {
            return Err(format!(
                "subagent pool global capacity limit reached (max {MAX_SUBAGENT_POOL_GLOBAL} members)"
            ));
        }
        if let Some(ref pid) = target_project_id {
            let proj_count = all_members
                .iter()
                .filter(|m| m.project_id.as_deref() == Some(pid.as_str()))
                .count();
            if proj_count >= MAX_SUBAGENT_POOL_PER_PROJECT {
                return Err(format!(
                    "subagent pool per-project capacity limit reached for project '{pid}' (max {MAX_SUBAGENT_POOL_PER_PROJECT} members)"
                ));
            }
        }
    }

    let scratch_dir = subagent_scratch_work_dir(state, &pool_id)?;
    let _ = std::fs::create_dir_all(&scratch_dir);

    let local_infra_id = get_or_create_local_machine_infra_id(state);
    let mut latest_capsule_id = req
        .seed_from_capsule_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if latest_capsule_id.is_none() {
        if let Some(src_agent_id) = req
            .seed_from_agent_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let (manifest, _) = capture_agent_capsule(
                state,
                src_agent_id,
                CreateAgentCapsuleRequest {
                    label: Some(format!("Pool seed: {name}")),
                    handoff_notes: req.initial_handoff_notes.clone(),
                    pool_id: Some(pool_id.clone()),
                    tags: vec!["subagent-pool".into()],
                    ..Default::default()
                },
            )
            .await?;
            latest_capsule_id = Some(manifest.capsule_id);
        }
    }

    let now = Utc::now();
    let member = SubagentPoolMember {
        pool_id: pool_id.clone(),
        name: name.to_string(),
        role,
        description: req.description.trim().to_string(),
        capabilities: req
            .capabilities
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        runtime: req.runtime,
        transport: req.transport,
        security_profile: req.security_profile,
        model: req.model.filter(|s| !s.trim().is_empty()),
        effort: req.effort.filter(|s| !s.trim().is_empty()),
        project_id: req.project_id.filter(|s| !s.trim().is_empty()),
        infra_id: req
            .infra_id
            .filter(|s| !s.trim().is_empty())
            .or(Some(local_infra_id)),
        integration_id: req.integration_id.filter(|s| !s.trim().is_empty()),
        mcp_ids: req.mcp_ids,
        residency_mode: req.residency_mode,
        warm_ttl_secs: req.warm_ttl_secs.max(60),
        auto_clear_scratch: req.auto_clear_scratch,
        cold_resume_turn_threshold: req.cold_resume_turn_threshold.max(5),
        scratch_dir: Some(scratch_dir.to_string_lossy().into_owned()),
        active_agent_id: None,
        latest_capsule_id,
        state: SubagentPoolState::DormantCapsule,
        warm_cache_likely: false,
        last_worked_on: None,
        handoff_notes: req.initial_handoff_notes.filter(|s| !s.trim().is_empty()),
        learned_facts: Vec::new(),
        dispatch_count: 0,
        estimated_turns_in_capsule: 0,
        last_active_at: None,
        recent_dispatches: Vec::new(),
        created_at: now,
        updated_at: now,
    };

    state
        .store
        .upsert_subagent_pool_member(&member)
        .map_err(|e| format!("save subagent pool member: {e}"))?;

    let _ = state.store.append_event(
        "subagent_pool.registered",
        None,
        member.project_id.clone(),
        serde_json::to_value(&member).unwrap_or(Value::Null),
    );

    Ok(member)
}

/// Dispatch work to a named specialist in the Long-Lived Subagent Pool:
/// - Reuses a live warm session when resident & healthy (0ms boot + prompt cache hit), OR
/// - Wakes from its saved Agent Capsule / curated handoff notes (`Auto` cache-aware policy),
/// - Auto-clears its stable scratch directory in place when configured, and
/// - Delivers the prompt with handoff/reply protocol instructions.
pub async fn dispatch_subagent_pool_member(
    state: &AppState,
    pool_id: &str,
    req: DispatchSubagentPoolRequest,
) -> Result<Value, String> {
    if req.prompt.trim().is_empty() {
        return Err("prompt cannot be empty".into());
    }
    let mut member = state
        .store
        .get_subagent_pool_member(pool_id)
        .map_err(|e| format!("subagent pool member not found: {e}"))?;
    refresh_pool_member_live_state(state, &mut member);

    let scratch_root = subagent_scratch_root(state);
    let scratch_work = subagent_scratch_work_dir(state, &member.pool_id)?;
    member.scratch_dir = Some(scratch_work.to_string_lossy().into_owned());

    let should_clear = req
        .clear_scratch_before_dispatch
        .unwrap_or(member.auto_clear_scratch)
        && req.workspace_mode == SubagentWorkspaceMode::CleanScratch;

    let mut cleared_entries = 0usize;
    if should_clear {
        cleared_entries = clear_scratch_dir_in_place(&scratch_root, &scratch_work)?;
    }

    let req_project_id = req
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let (Some(member_pid), Some(req_pid)) = (member.project_id.as_deref(), req_project_id.as_deref()) {
        if member_pid != req_pid {
            return Err(format!(
                "cross-project dispatch denied: pool member '{}' belongs to project '{}' and cannot dispatch to '{}'",
                member.pool_id, member_pid, req_pid
            ));
        }
    }
    let target_project_id = req_project_id.or_else(|| member.project_id.clone());

    let target_cwd: PathBuf = match req.workspace_mode {
        SubagentWorkspaceMode::CleanScratch => scratch_work.clone(),
        SubagentWorkspaceMode::ProjectWorkspace | SubagentWorkspaceMode::ProjectWorktree => {
            target_project_id
                .as_deref()
                .and_then(|pid| state.store.get_project(pid).ok())
                .and_then(|p| p.workspace_seed)
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| scratch_work.clone())
        }
    };

    let mut wake_mode_used = SubagentResumeMode::Auto;
    let mut woke_fresh = false;
    let mut reused_warm = false;

    let active_agent_id = if member.state == SubagentPoolState::WarmIdle
        || member.state == SubagentPoolState::Busy
    {
        if let Some(aid) = member.active_agent_id.clone() {
            // Never reuse a warm session whose bound project_id differs from this dispatch's project_id.
            let project_matches = state
                .store
                .get_agent_session(&aid)
                .ok()
                .map(|s| s.project_id == target_project_id)
                .unwrap_or(false);
            if project_matches {
                reused_warm = true;
                aid
            } else {
                String::new()
            }
        } else {
            String::new()
        }
    } else {
        String::new()
    };

    let target_agent_id = if !active_agent_id.is_empty() {
        active_agent_id
    } else {
        let strategy = decide_wake_strategy(&member, req.resume_mode);
        wake_mode_used = strategy;
        match strategy {
            SubagentResumeMode::ResumeCapsule => {
                if let Some(cap_id) = member.latest_capsule_id.clone() {
                    let (spec, _) = restore_agent_capsule(
                        state,
                        &cap_id,
                        RestoreAgentCapsuleRequest {
                            name: Some(member.name.clone()),
                            project_id: target_project_id.clone(),
                            target_cwd: Some(target_cwd.to_string_lossy().into_owned()),
                            target_infra_id: member.infra_id.clone(),
                            integration_id: member.integration_id.clone(),
                            override_security_profile: Some(member.security_profile),
                            override_transport: Some(member.transport),
                            override_model: member.model.clone(),
                            preserve_conversation_id: true,
                            start_immediately: true,
                        },
                    )
                    .await?;
                    spec.entity_id
                } else {
                    woke_fresh = true;
                    spawn_fresh_pool_agent(state, &member, target_project_id.clone(), &target_cwd, req.workspace_mode).await?
                }
            }
            SubagentResumeMode::FreshWithNotes | SubagentResumeMode::Auto => {
                woke_fresh = true;
                member.estimated_turns_in_capsule = 0;
                spawn_fresh_pool_agent(state, &member, target_project_id.clone(), &target_cwd, req.workspace_mode).await?
            }
        }
    };

    let full_prompt = build_dispatch_prompt(&member, &req, woke_fresh || !reused_warm);
    let mut prompt_meta = BTreeMap::from([
        ("source".into(), "subagent_pool".into()),
        ("pool_id".into(), member.pool_id.clone()),
        (
            "delivery_mode".into(),
            req.delivery_mode
                .clone()
                .unwrap_or_else(|| "queue".into()),
        ),
    ]);
    if let Some(ref caller) = req.requested_by_agent_id {
        prompt_meta.insert("requested_by_agent_id".into(), caller.clone());
    }
    let (prompt_res, _) = crate::engine::prompt_agent(
        state,
        &target_agent_id,
        PromptAgentRequest {
            prompt: full_prompt,
            source: Some("subagent_pool".into()),
            metadata: prompt_meta,
        },
    )
    .await?;

    let now = Utc::now();
    let dispatch_id = format!("dsp_{}", Uuid::now_v7().simple());
    let preview: String = req.prompt.trim().chars().take(160).collect();
    member.active_agent_id = Some(target_agent_id.clone());
    member.state = SubagentPoolState::Busy;
    member.dispatch_count = member.dispatch_count.saturating_add(1);
    member.estimated_turns_in_capsule = member.estimated_turns_in_capsule.saturating_add(2);
    member.last_active_at = Some(now);
    member.warm_cache_likely = true;
    member.updated_at = now;
    member.recent_dispatches.insert(
        0,
        SubagentPoolDispatchRecord {
            dispatch_id: dispatch_id.clone(),
            requested_by_agent_id: req.requested_by_agent_id.clone(),
            prompt_preview: preview,
            resume_mode_used: wake_mode_used,
            workspace_mode: req.workspace_mode,
            dispatched_at: now,
            completed_at: None,
            summary: None,
        },
    );
    member.recent_dispatches.truncate(MAX_RECENT_DISPATCHES);

    state
        .store
        .upsert_subagent_pool_member(&member)
        .map_err(|e| e.to_string())?;

    let _ = state.store.append_event(
        "subagent_pool.dispatched",
        Some(target_agent_id.clone()),
        target_project_id,
        json!({
            "pool_id": member.pool_id,
            "dispatch_id": dispatch_id,
            "agent_id": target_agent_id,
            "reused_warm": reused_warm,
            "wake_mode_used": wake_mode_used,
            "cleared_scratch_entries": cleared_entries,
        }),
    );

    Ok(json!({
        "ok": true,
        "pool_id": member.pool_id,
        "dispatch_id": dispatch_id,
        "agent_id": target_agent_id,
        "reused_warm": reused_warm,
        "wake_mode_used": wake_mode_used,
        "cleared_scratch_entries": cleared_entries,
        "member": member,
        "prompt_result": prompt_res,
    }))
}

async fn spawn_fresh_pool_agent(
    state: &AppState,
    member: &SubagentPoolMember,
    project_id: Option<String>,
    cwd: &Path,
    workspace_mode: SubagentWorkspaceMode,
) -> Result<String, String> {
    let (yolo, permission_mode) = member.security_profile.to_agent_flags(&member.runtime);
    let wt_mode = match workspace_mode {
        SubagentWorkspaceMode::ProjectWorktree => WorktreeMode::Isolated,
        _ => WorktreeMode::Shared,
    };
    let req = SpawnAgentRequest {
        name: member.name.clone(),
        runtime: member.runtime.clone(),
        transport: member.transport,
        role: member.role.clone(),
        host_id: member.infra_id.clone(),
        infra_id: member.infra_id.clone(),
        sandbox_id: None,
        workspace_seed: Some(cwd.to_string_lossy().into_owned()),
        initial_prompt: None,
        project_id,
        integration_id: member.integration_id.clone(),
        mcp_ids: member.mcp_ids.clone(),
        worktree_mode: wt_mode,
        worktree_branch: None,
        shared_worktree_agent_id: None,
        execution_target: Default::default(),
        execution_distro: None,
        model: member.model.clone(),
        effort: member.effort.clone(),
        yolo,
        permission_mode,
    };
    let (spec, _) = crate::engine::spawn_agent(state, req).await?;
    Ok(spec.entity_id)
}

/// Save a pooled specialist's `last_worked_on`, `handoff_notes`, and `learned_facts`, snapshot a
/// fresh versioned Agent Capsule, optionally wipe its scratch directory, and optionally hibernate.
pub async fn save_subagent_pool_notes(
    state: &AppState,
    pool_id: &str,
    req: SaveSubagentPoolNotesRequest,
) -> Result<Value, String> {
    let mut member = state
        .store
        .get_subagent_pool_member(pool_id)
        .map_err(|e| format!("subagent pool member not found: {e}"))?;

    if let Some(last) = req.last_worked_on.as_deref().map(str::trim) {
        member.last_worked_on = if last.is_empty() {
            None
        } else {
            Some(last.to_string())
        };
    }
    if let Some(notes) = req.handoff_notes.as_deref().map(str::trim) {
        member.handoff_notes = if notes.is_empty() {
            None
        } else {
            Some(notes.to_string())
        };
    }
    if let Some(facts) = req.learned_facts {
        member.learned_facts = facts
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
    }
    for fact in req.append_facts {
        let trimmed = fact.trim();
        if !trimmed.is_empty() && !member.learned_facts.iter().any(|f| f == trimmed) {
            member.learned_facts.push(trimmed.to_string());
        }
    }

    let now = Utc::now();
    if let Some(latest_dispatch) = member.recent_dispatches.first_mut() {
        if latest_dispatch.completed_at.is_none() {
            latest_dispatch.completed_at = Some(now);
        }
        if let Some(sum) = req
            .dispatch_summary
            .as_deref()
            .or(member.last_worked_on.as_deref())
        {
            latest_dispatch.summary = Some(sum.to_string());
        }
    }

    let mut new_capsule_id: Option<String> = None;
    if req.snapshot_capsule {
        if let Some(ref active_id) = member.active_agent_id {
            match capture_agent_capsule(
                state,
                active_id,
                CreateAgentCapsuleRequest {
                    label: Some(format!(
                        "{} checkpoint @ {}",
                        member.name,
                        now.format("%Y-%m-%d %H:%M UTC")
                    )),
                    handoff_notes: member.handoff_notes.clone(),
                    last_worked_on: member.last_worked_on.clone(),
                    pool_id: Some(member.pool_id.clone()),
                    tags: vec!["subagent-pool".into(), member.role.clone()],
                    replicate: req.replicate_capsule,
                    ..Default::default()
                },
            )
            .await
            {
                Ok((manifest, _)) => {
                    new_capsule_id = Some(manifest.capsule_id.clone());
                    member.latest_capsule_id = Some(manifest.capsule_id);
                }
                Err(e) => {
                    tracing::warn!(
                        pool_id = %member.pool_id,
                        agent_id = %active_id,
                        error = %e,
                        "failed to capture subagent pool capsule on save_notes"
                    );
                }
            }
        }
    }

    let should_hibernate =
        req.hibernate_now || member.residency_mode == SubagentResidencyMode::OnDemand;
    let should_clear = req
        .clear_scratch
        .unwrap_or(should_hibernate && member.auto_clear_scratch);

    let mut cleared_entries = 0usize;
    if should_clear {
        if let Ok(work_dir) = subagent_scratch_work_dir(state, &member.pool_id) {
            let root = subagent_scratch_root(state);
            cleared_entries = clear_scratch_dir_in_place(&root, &work_dir).unwrap_or(0);
        }
    }

    if should_hibernate {
        if let Some(aid) = member.active_agent_id.take() {
            let _ = crate::routes::api::shutdown_agent(
                State(state.clone()),
                AxumPath(aid),
            )
            .await;
        }
        member.state = SubagentPoolState::DormantCapsule;
    } else {
        refresh_pool_member_live_state(state, &mut member);
    }

    member.last_active_at = Some(now);
    member.updated_at = now;
    state
        .store
        .upsert_subagent_pool_member(&member)
        .map_err(|e| e.to_string())?;

    let _ = state.store.append_event(
        "subagent_pool.updated",
        member.active_agent_id.clone(),
        member.project_id.clone(),
        serde_json::to_value(&member).unwrap_or(Value::Null),
    );

    Ok(json!({
        "ok": true,
        "member": member,
        "capsule_id": new_capsule_id,
        "hibernated": should_hibernate,
        "cleared_scratch_entries": cleared_entries,
    }))
}

/// Hibernate a warm pooled specialist immediately: snapshot Agent Capsule → clear scratch → stop process.
pub async fn hibernate_subagent_pool_member(
    state: &AppState,
    pool_id: &str,
) -> Result<Value, String> {
    save_subagent_pool_notes(
        state,
        pool_id,
        SaveSubagentPoolNotesRequest {
            snapshot_capsule: true,
            clear_scratch: Some(true),
            hibernate_now: true,
            ..Default::default()
        },
    )
    .await
}

/// Background supervisor that enforces `WarmTtl` hibernation (snapshot capsule -> clear scratch ->
/// stop idle process to reclaim RAM) and `AlwaysWarm` recovery.
pub fn spawn_subagent_pool_supervisor(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval =
            tokio::time::interval(Duration::from_secs(POOL_SUPERVISOR_INTERVAL_SECS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            let Ok(members) = state.store.list_subagent_pool_members(None) else {
                continue;
            };
            let now = Utc::now();
            for mut member in members {
                refresh_pool_member_live_state(&state, &mut member);
                match member.residency_mode {
                    SubagentResidencyMode::WarmTtl => {
                        if member.state == SubagentPoolState::WarmIdle {
                            if let Some(last_active) = member.last_active_at {
                                let idle_secs = (now - last_active).num_seconds();
                                if idle_secs >= member.warm_ttl_secs as i64 {
                                    tracing::info!(
                                        pool_id = %member.pool_id,
                                        idle_secs = idle_secs,
                                        "hibernating idle WarmTtl subagent pool member to capsule"
                                    );
                                    let _ = hibernate_subagent_pool_member(&state, &member.pool_id)
                                        .await;
                                }
                            }
                        }
                    }
                    SubagentResidencyMode::AlwaysWarm => {
                        if member.state == SubagentPoolState::DormantCapsule
                            && member.latest_capsule_id.is_some()
                        {
                            tracing::info!(
                                pool_id = %member.pool_id,
                                "recovering AlwaysWarm subagent pool member from latest capsule"
                            );
                            if let Some(cap_id) = member.latest_capsule_id.clone() {
                                let cwd = subagent_scratch_work_dir(&state, &member.pool_id).ok();
                                if let Ok((spec, _)) = restore_agent_capsule(
                                    &state,
                                    &cap_id,
                                    RestoreAgentCapsuleRequest {
                                        name: Some(member.name.clone()),
                                        project_id: member.project_id.clone(),
                                        target_cwd: cwd.map(|p| p.to_string_lossy().into_owned()),
                                        target_infra_id: member.infra_id.clone(),
                                        integration_id: member.integration_id.clone(),
                                        override_security_profile: Some(member.security_profile),
                                        override_transport: Some(member.transport),
                                        override_model: member.model.clone(),
                                        preserve_conversation_id: true,
                                        start_immediately: true,
                                    },
                                )
                                .await
                                {
                                    member.active_agent_id = Some(spec.entity_id);
                                    member.state = SubagentPoolState::WarmIdle;
                                    member.updated_at = Utc::now();
                                    let _ = state.store.upsert_subagent_pool_member(&member);
                                }
                            }
                        }
                    }
                    SubagentResidencyMode::OnDemand => {}
                }
            }
        }
    })
}

// ============================================================================
// HTTP Route Handlers (`/api/v1/subagent-pool/*`)
// ============================================================================

#[derive(Debug, Deserialize)]
pub struct ListSubagentPoolQuery {
    #[serde(default)]
    pub project_id: Option<String>,
}

pub async fn api_list_subagent_pool(
    State(state): State<AppState>,
    Query(q): Query<ListSubagentPoolQuery>,
) -> ApiResult<Value> {
    let mut members = state
        .store
        .list_subagent_pool_members(q.project_id.as_deref())
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    for m in &mut members {
        refresh_pool_member_live_state(&state, m);
    }
    Ok(Json(json!({
        "ok": true,
        "members": members,
    })))
}

pub async fn api_register_subagent_pool(
    State(state): State<AppState>,
    Json(req): Json<RegisterSubagentPoolRequest>,
) -> ApiResult<Value> {
    let member = register_subagent_pool_member(&state, req)
        .await
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({
        "ok": true,
        "member": member,
    })))
}

pub async fn api_get_subagent_pool_member(
    State(state): State<AppState>,
    AxumPath(pool_id): AxumPath<String>,
) -> ApiResult<Value> {
    let mut member = state
        .store
        .get_subagent_pool_member(&pool_id)
        .map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;
    refresh_pool_member_live_state(&state, &mut member);
    let capsules = state
        .store
        .list_agent_capsules(None, None, Some(&pool_id), 25)
        .unwrap_or_default();
    Ok(Json(json!({
        "ok": true,
        "member": member,
        "capsules": capsules,
    })))
}

pub async fn api_update_subagent_pool_member(
    State(state): State<AppState>,
    AxumPath(pool_id): AxumPath<String>,
    Json(req): Json<UpdateSubagentPoolRequest>,
) -> ApiResult<Value> {
    let mut member = state
        .store
        .get_subagent_pool_member(&pool_id)
        .map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;
    if let Some(name) = req.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        member.name = name.to_string();
    }
    if let Some(role) = req.role.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        member.role = role.to_string();
    }
    if let Some(desc) = req.description {
        member.description = desc.trim().to_string();
    }
    if let Some(caps) = req.capabilities {
        member.capabilities = caps
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
    }
    if let Some(sec) = req.security_profile {
        member.security_profile = sec;
    }
    if let Some(model) = req.model {
        member.model = if model.trim().is_empty() {
            None
        } else {
            Some(model.trim().to_string())
        };
    }
    if let Some(effort) = req.effort {
        member.effort = if effort.trim().is_empty() {
            None
        } else {
            Some(effort.trim().to_string())
        };
    }
    if let Some(res) = req.residency_mode {
        member.residency_mode = res;
    }
    if let Some(ttl) = req.warm_ttl_secs {
        member.warm_ttl_secs = ttl.max(60);
    }
    if let Some(ac) = req.auto_clear_scratch {
        member.auto_clear_scratch = ac;
    }
    if let Some(th) = req.cold_resume_turn_threshold {
        member.cold_resume_turn_threshold = th.max(5);
    }
    if let Some(lw) = req.last_worked_on {
        member.last_worked_on = if lw.trim().is_empty() {
            None
        } else {
            Some(lw.trim().to_string())
        };
    }
    if let Some(hn) = req.handoff_notes {
        member.handoff_notes = if hn.trim().is_empty() {
            None
        } else {
            Some(hn.trim().to_string())
        };
    }
    if let Some(facts) = req.learned_facts {
        member.learned_facts = facts;
    }
    member.updated_at = Utc::now();
    refresh_pool_member_live_state(&state, &mut member);
    state
        .store
        .upsert_subagent_pool_member(&member)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "ok": true, "member": member })))
}

pub async fn api_delete_subagent_pool_member(
    State(state): State<AppState>,
    AxumPath(pool_id): AxumPath<String>,
) -> ApiResult<Value> {
    if let Ok(member) = state.store.get_subagent_pool_member(&pool_id) {
        if let Some(aid) = member.active_agent_id {
            let _ = crate::routes::api::shutdown_agent(
                State(state.clone()),
                AxumPath(aid),
            )
            .await;
        }
    }
    let deleted = state
        .store
        .delete_subagent_pool_member(&pool_id)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if !deleted {
        return Err(api_err(StatusCode::NOT_FOUND, "subagent pool member not found"));
    }
    Ok(Json(json!({ "ok": true, "deleted": true, "pool_id": pool_id })))
}

pub async fn api_dispatch_subagent_pool(
    State(state): State<AppState>,
    AxumPath(pool_id): AxumPath<String>,
    Json(req): Json<DispatchSubagentPoolRequest>,
) -> ApiResult<Value> {
    let res = dispatch_subagent_pool_member(&state, &pool_id, req)
        .await
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(res))
}

pub async fn api_save_subagent_pool_notes(
    State(state): State<AppState>,
    AxumPath(pool_id): AxumPath<String>,
    Json(req): Json<SaveSubagentPoolNotesRequest>,
) -> ApiResult<Value> {
    let res = save_subagent_pool_notes(&state, &pool_id, req)
        .await
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(res))
}

pub async fn api_hibernate_subagent_pool(
    State(state): State<AppState>,
    AxumPath(pool_id): AxumPath<String>,
) -> ApiResult<Value> {
    let res = hibernate_subagent_pool_member(&state, &pool_id)
        .await
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(res))
}

pub async fn api_clear_subagent_pool_scratch(
    State(state): State<AppState>,
    AxumPath(pool_id): AxumPath<String>,
) -> ApiResult<Value> {
    let _ = state
        .store
        .get_subagent_pool_member(&pool_id)
        .map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;
    let root = subagent_scratch_root(&state);
    let work = subagent_scratch_work_dir(&state, &pool_id)
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    let removed = clear_scratch_dir_in_place(&root, &work)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(json!({
        "ok": true,
        "pool_id": pool_id,
        "scratch_dir": work.to_string_lossy(),
        "removed_entries": removed,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration as ChronoDuration;
    use metrodeck_protocol::{AgentSecurityProfile, AgentTransport};

    fn sample_member() -> SubagentPoolMember {
        let now = Utc::now();
        SubagentPoolMember {
            pool_id: "pool-db-auditor".into(),
            name: "DB Auditor".into(),
            role: "database-specialist".into(),
            description: "Audits SQLite/MongoDB migrations and indexes".into(),
            capabilities: vec!["sqlite".into(), "mongodb".into(), "migrations".into()],
            runtime: AgentRuntime::Claude,
            transport: AgentTransport::Tmux,
            security_profile: AgentSecurityProfile::Guarded,
            model: None,
            effort: Some("high".into()),
            project_id: Some("prj_1".into()),
            infra_id: None,
            integration_id: None,
            mcp_ids: vec![],
            residency_mode: SubagentResidencyMode::WarmTtl,
            warm_ttl_secs: 900,
            auto_clear_scratch: true,
            cold_resume_turn_threshold: 40,
            scratch_dir: None,
            active_agent_id: None,
            latest_capsule_id: Some("cap_001".into()),
            state: SubagentPoolState::DormantCapsule,
            warm_cache_likely: false,
            last_worked_on: Some("v3 migration indexes".into()),
            handoff_notes: Some("All indexes verified cleanly".into()),
            learned_facts: vec!["PRAGMA user_version tracks schema".into()],
            dispatch_count: 3,
            estimated_turns_in_capsule: 12,
            last_active_at: Some(now - ChronoDuration::seconds(60)),
            recent_dispatches: vec![],
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn wake_strategy_balances_prompt_cache_and_cold_token_burn() {
        let mut m = sample_member();
        // Within cache window (60s < 300s) -> resumes full capsule
        assert!(compute_warm_cache_likely(&m));
        assert_eq!(
            decide_wake_strategy(&m, SubagentResumeMode::Auto),
            SubagentResumeMode::ResumeCapsule
        );

        // Past cache window (2 hours ago) AND compact (12 <= 40 turns) -> still resumes capsule
        m.last_active_at = Some(Utc::now() - ChronoDuration::hours(2));
        assert!(!compute_warm_cache_likely(&m));
        assert_eq!(
            decide_wake_strategy(&m, SubagentResumeMode::Auto),
            SubagentResumeMode::ResumeCapsule
        );

        // Past cache window AND huge history (85 > 40 turns) -> Auto switches to FreshWithNotes
        m.estimated_turns_in_capsule = 85;
        assert_eq!(
            decide_wake_strategy(&m, SubagentResumeMode::Auto),
            SubagentResumeMode::FreshWithNotes
        );

        // Explicit ResumeCapsule overrides Auto heuristic
        assert_eq!(
            decide_wake_strategy(&m, SubagentResumeMode::ResumeCapsule),
            SubagentResumeMode::ResumeCapsule
        );
    }

    #[test]
    fn clear_scratch_dir_in_place_empties_contents_and_rejects_escape() {
        let tmp = std::env::temp_dir().join(format!("mdt-pool-scratch-test-{}", Uuid::new_v4()));
        let root = tmp.join("subagent-scratch");
        let work = root.join("pool-db-auditor").join("work");
        std::fs::create_dir_all(work.join("nested")).unwrap();
        std::fs::write(work.join("temp.txt"), "discard").unwrap();
        std::fs::write(work.join("nested").join("big.bin"), "discard2").unwrap();

        let removed = clear_scratch_dir_in_place(&root, &work).unwrap();
        assert_eq!(removed, 2);
        assert!(work.is_dir(), "work dir itself must remain intact for Claude CWD stability");
        assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);

        // Path outside scratch_root MUST be rejected
        let outside = tmp.join("outside-dir");
        std::fs::create_dir_all(&outside).unwrap();
        assert!(clear_scratch_dir_in_place(&root, &outside).is_err());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn make_reg_req(name: &str, role: &str, project_id: Option<&str>) -> RegisterSubagentPoolRequest {
        RegisterSubagentPoolRequest {
            pool_id: None,
            name: name.into(),
            role: role.into(),
            description: String::new(),
            capabilities: vec![],
            runtime: AgentRuntime::Claude,
            transport: AgentTransport::Tmux,
            security_profile: AgentSecurityProfile::Guarded,
            model: None,
            effort: None,
            project_id: project_id.map(String::from),
            infra_id: None,
            integration_id: None,
            mcp_ids: vec![],
            residency_mode: SubagentResidencyMode::WarmTtl,
            warm_ttl_secs: 900,
            auto_clear_scratch: true,
            cold_resume_turn_threshold: 40,
            initial_handoff_notes: None,
            seed_from_agent_id: None,
            seed_from_capsule_id: None,
        }
    }

    fn make_dispatch_req(prompt: &str, project_id: Option<&str>) -> DispatchSubagentPoolRequest {
        DispatchSubagentPoolRequest {
            prompt: prompt.into(),
            requested_by_agent_id: None,
            project_id: project_id.map(String::from),
            resume_mode: SubagentResumeMode::Auto,
            workspace_mode: SubagentWorkspaceMode::CleanScratch,
            clear_scratch_before_dispatch: None,
            delivery_mode: None,
        }
    }

    #[tokio::test]
    async fn cap_r8_c3_m3_pool_registration_caps_and_mcp_restrictions() {
        let tmp = std::env::temp_dir().join(format!("mdt-pool-r8-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let mut cfg = crate::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::AppConfig::default()
        };
        cfg.enable_local_agent_exec = false;
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        // 1. MCP registration rejects privileged roles
        for bad_role in [
            "admin",
            "global_orchestrator",
            "global-orchestrator",
            "orchestrator",
            "coordinator",
            "root",
            "superuser",
            "ADMIN",
        ] {
            let res = register_subagent_pool_member_from_mcp(
                &state,
                make_reg_req("Escalator", bad_role, Some("proj_1")),
                Some(AgentSecurityProfile::Guarded),
            )
            .await;
            assert!(res.is_err(), "MCP must reject privileged role {bad_role}");
        }

        // 2. MCP registration rejects Spicy and AlwaysWarm
        let mut spicy_req = make_reg_req("SpicyOne", "specialist", Some("proj_1"));
        spicy_req.security_profile = AgentSecurityProfile::Spicy;
        assert!(register_subagent_pool_member_from_mcp(
            &state,
            spicy_req,
            Some(AgentSecurityProfile::Guarded),
        )
        .await
        .is_err());

        let mut warm_req = make_reg_req("WarmHog", "specialist", Some("proj_1"));
        warm_req.residency_mode = SubagentResidencyMode::AlwaysWarm;
        assert!(register_subagent_pool_member_from_mcp(
            &state,
            warm_req,
            Some(AgentSecurityProfile::Guarded),
        )
        .await
        .is_err());

        // 3. Isolated MCP caller requesting Guarded is capped down to Isolated
        let mut iso_req = make_reg_req("CappedWorker", "specialist", Some("proj_iso"));
        iso_req.residency_mode = SubagentResidencyMode::OnDemand;
        let capped = register_subagent_pool_member_from_mcp(
            &state,
            iso_req,
            Some(AgentSecurityProfile::Isolated),
        )
        .await
        .unwrap();
        assert_eq!(capped.security_profile, AgentSecurityProfile::Isolated);

        // 4. Operator HTTP path still allows AlwaysWarm
        let mut op_req = make_reg_req("OperatorWarm", "specialist", Some("proj_op"));
        op_req.residency_mode = SubagentResidencyMode::AlwaysWarm;
        let op_warm = register_subagent_pool_member(&state, op_req).await.unwrap();
        assert_eq!(op_warm.residency_mode, SubagentResidencyMode::AlwaysWarm);

        // 5. Per-project cap (MAX_SUBAGENT_POOL_PER_PROJECT = 16) enforced
        for i in 0..MAX_SUBAGENT_POOL_PER_PROJECT {
            register_subagent_pool_member(
                &state,
                make_reg_req(&format!("Spec {i}"), "specialist", Some("proj_cap")),
            )
            .await
            .unwrap();
        }
        let over_proj = register_subagent_pool_member(
            &state,
            make_reg_req("Spec Overflow", "specialist", Some("proj_cap")),
        )
        .await;
        assert!(over_proj.is_err(), "17th member in same project must fail");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn cap_r8_h2_dispatch_rejects_cross_project_and_never_reuses_other_project_warm_session() {
        let tmp = std::env::temp_dir().join(format!("mdt-pool-h2-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let mut cfg = crate::AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..crate::AppConfig::default()
        };
        cfg.enable_local_agent_exec = false;
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        // 1. Project-scoped member refuses dispatch to another project
        let mut pa_req = make_reg_req("Proj A Spec", "specialist", Some("proj_a"));
        pa_req.pool_id = Some("pool-proj-a".into());
        let m = register_subagent_pool_member(&state, pa_req).await.unwrap();
        let cross = dispatch_subagent_pool_member(
            &state,
            &m.pool_id,
            make_dispatch_req("steal proj_b", Some("proj_b")),
        )
        .await;
        assert!(cross.is_err());

        // 2. Global member with a warm session in proj_a must NOT reuse that warm session for proj_b
        let now = Utc::now();
        let warm_aid = "agt_warm_proj_a";
        state
            .store
            .upsert_agent_session(metrodeck_protocol::AgentSessionSpec {
                entity_id: warm_aid.into(),
                name: "Global Warm".into(),
                runtime: AgentRuntime::Claude,
                transport: AgentTransport::Tmux,
                role: "specialist".into(),
                host_id: "local".into(),
                infra_id: None,
                environment_id: None,
                sandbox_id: "sbx_wa".into(),
                lockai_session_id: None,
                conversation_id: None,
                project_id: Some("proj_a".into()),
                integration_id: None,
                mcp_ids: vec![],
                clawtree_session: Some(warm_aid.into()),
                worktree_mode: Default::default(),
                worktree_path: None,
                worktree_branch: None,
                shared_worktree_agent_id: None,
                execution_target: Default::default(),
                execution_distro: None,
                model: None,
                effort: None,
                yolo: false,
                permission_mode: None,
                active_goal: None,
                status: EntityStatus::Idle,
                created_at: Some(now),
                updated_at: now,
            })
            .unwrap();
        let mut g_req = make_reg_req("Global Spec", "specialist", None);
        g_req.pool_id = Some("pool-global".into());
        let mut global_m = register_subagent_pool_member(&state, g_req).await.unwrap();
        global_m.active_agent_id = Some(warm_aid.into());
        global_m.state = SubagentPoolState::WarmIdle;
        state.store.upsert_subagent_pool_member(&global_m).unwrap();

        let res = dispatch_subagent_pool_member(
            &state,
            &global_m.pool_id,
            make_dispatch_req("work on proj_b", Some("proj_b")),
        )
        .await
        .unwrap();
        assert_eq!(res["reused_warm"], false, "must NOT reuse proj_a warm session for proj_b");
        assert_ne!(res["agent_id"].as_str(), Some(warm_aid));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
