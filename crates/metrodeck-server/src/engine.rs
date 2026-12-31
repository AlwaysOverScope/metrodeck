//! Core orchestration engine backing both direct REST endpoints and offline-first `/api/v1/sync`.

use metrodeck_host::LockAiMount;
use metrodeck_protocol::{
    AgentGoalState, AgentGoalStatus, AgentRuntime, AgentSessionSpec, AiProviderKind,
    ApprovalContinuation, ApprovalItem, ApprovalKind, ApprovalStatus, ClawtreeSendRequest,
    ClientCommand, CommandAck, CommandAction, CreateProjectRequest, CreateTaskRequest,
    DecideApprovalRequest, EntityKind, EntityStatus, ExtensionCatalogItem, ExtensionKind,
    ExtensionPackage, ExtensionPermissionMode, ExtensionRuntime, ExtensionScope, HealthState,
    IntegrationStatus, LinkProjectResourceRequest, PermissionRule, PolicyEffect, Project,
    ProjectResource, ProjectStatus, PromptAgentRequest, ProviderIntegration,
    SetAgentIntegrationRequest, SpawnAgentRequest, SyncIntegrationSessionsRequest, TaskItem,
    TaskStatus, ToolAllowRule, ToolInvokeRequest, UpsertEntityRequest,
};
use chrono::{Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use tokio::process::Command;
use uuid::Uuid;

use crate::state::AppState;

fn in_flight_command_watchers() -> &'static std::sync::Mutex<
    std::collections::HashMap<String, tokio::sync::watch::Receiver<bool>>,
> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static IN_FLIGHT: OnceLock<Mutex<HashMap<String, tokio::sync::watch::Receiver<bool>>>> =
        OnceLock::new();
    IN_FLIGHT.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Execute a single `ClientCommand` with transactional idempotency deduplication.
///
/// Guarantees that NYC subway retries (ambiguous signal mid-flight, including concurrent
/// retries arriving while the first attempt is still executing) never duplicate agent
/// prompts, tasks, projects, approvals, or invoice sends.
pub async fn execute_idempotent_command(state: &AppState, cmd: ClientCommand) -> CommandAck {
    let tx_finish = loop {
        if let Ok(Some(existing)) = state.store.get_idempotent_ack(&cmd.command_id) {
            return existing;
        }
        let wait_rx = {
            let mut guard = in_flight_command_watchers()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(rx) = guard.get(&cmd.command_id) {
                Some(rx.clone())
            } else {
                let (tx, rx) = tokio::sync::watch::channel(false);
                guard.insert(cmd.command_id.clone(), rx);
                break tx;
            }
        };
        if let Some(mut rx) = wait_rx {
            let _ = rx.wait_for(|done| *done).await;
        }
    };

    struct InFlightCommandGuard {
        command_id: String,
        tx: Option<tokio::sync::watch::Sender<bool>>,
    }
    impl Drop for InFlightCommandGuard {
        fn drop(&mut self) {
            {
                let mut guard = in_flight_command_watchers()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                guard.remove(&self.command_id);
            }
            if let Some(tx) = self.tx.take() {
                let _ = tx.send(true);
            }
        }
    }
    let _in_flight_guard = InFlightCommandGuard {
        command_id: cmd.command_id.clone(),
        tx: Some(tx_finish),
    };
    // Kept out of the match below, which moves `cmd.action`.
    let command_id = cmd.command_id.clone();

    if let Ok(Some(existing)) = state.store.get_idempotent_ack(&cmd.command_id) {
        return existing;
    }

    let processed_at = Utc::now();
    let should_mark_storage_dirty = matches!(
        &cmd.action,
        CommandAction::CreateProject(_)
            | CommandAction::LinkProjectResource { .. }
            | CommandAction::UnlinkProjectResource { .. }
            | CommandAction::CreateTask(_)
            | CommandAction::UpdateTask { .. }
    );

    let outcome: Result<(Value, Option<i64>), String> = match cmd.action {
        CommandAction::UpsertEntity(req) => state
            .store
            .upsert_entity(req)
            .map(|(e, seq)| (serde_json::to_value(e).unwrap_or(Value::Null), Some(seq)))
            .map_err(|e| e.to_string()),

        CommandAction::CreateProject(req) => create_project(state, req)
            .await
            .map(|(p, seq)| (serde_json::to_value(p).unwrap_or(Value::Null), Some(seq))),

        CommandAction::LinkProjectResource {
            project_id,
            resource,
        } => link_project_resource(state, &project_id, resource)
            .map(|(p, seq)| (serde_json::to_value(p).unwrap_or(Value::Null), Some(seq))),

        CommandAction::UnlinkProjectResource {
            project_id,
            resource_id,
        } => state
            .store
            .unlink_project_resource(&project_id, &resource_id)
            .map(|(p, seq)| (serde_json::to_value(p).unwrap_or(Value::Null), Some(seq)))
            .map_err(|e| e.to_string()),

        CommandAction::CreateTask(req) => create_task(state, req)
            .map(|(t, seq)| (serde_json::to_value(t).unwrap_or(Value::Null), Some(seq))),

        CommandAction::UpdateTask { task_id, patch } => state
            .store
            .update_task(&task_id, patch)
            .map(|(t, seq)| (serde_json::to_value(t).unwrap_or(Value::Null), Some(seq)))
            .map_err(|e| e.to_string()),

        CommandAction::SpawnAgent(req) => spawn_agent(state, req)
            .await
            .map(|(s, seq)| (serde_json::to_value(s).unwrap_or(Value::Null), Some(seq))),

        CommandAction::PromptAgent { agent_id, request } => {
            prompt_agent_with_command_id(state, &agent_id, request, Some(command_id))
                .await
                .map(|(v, seq)| (v, Some(seq)))
        }

        CommandAction::DecideApproval {
            approval_id,
            decision,
        } => decide_approval(state, &approval_id, decision)
            .await
            .map(|(item, seq)| (serde_json::to_value(item).unwrap_or(Value::Null), Some(seq))),

        CommandAction::InvokeTool {
            tool_name,
            requester_entity_id,
            project_id,
            args,
        } => state
            .tools
            .invoke(ToolInvokeRequest {
                tool_name,
                requester_entity_id,
                project_id,
                args,
                metadata: Default::default(),
            })
            .await
            .map(|resp| (serde_json::to_value(resp).unwrap_or(Value::Null), None))
            .map_err(|e| e.to_string()),

        CommandAction::ClawtreeSend { to, message } => {
            let resp = state
                .clawtree
                .send_message(ClawtreeSendRequest {
                    to,
                    message,
                    from: if cmd.client_id.is_empty() {
                        None
                    } else {
                        Some(cmd.client_id.clone())
                    },
                })
                .await;
            Ok((serde_json::to_value(resp).unwrap_or(Value::Null), None))
        }
    };

    let ack = match outcome {
        Ok((result, event_seq)) => {
            if should_mark_storage_dirty {
                crate::storage_sync::mark_storage_dirty("queued_command");
            }
            CommandAck {
                command_id: cmd.command_id.clone(),
                ok: true,
                deduplicated: false,
                result: Some(result),
                error: None,
                event_seq,
                processed_at,
            }
        }
        Err(err) => CommandAck {
            command_id: cmd.command_id.clone(),
            ok: false,
            deduplicated: false,
            result: None,
            error: Some(err),
            event_seq: None,
            processed_at,
        },
    };

    let _ = state.store.record_idempotent_ack(&cmd.client_id, &ack);
    ack
}

fn validate_project_resource_paths(
    state: &AppState,
    kind: &metrodeck_protocol::ProjectResourceKind,
    target: &str,
    metadata: &BTreeMap<String, String>,
) -> Result<(), String> {
    let is_path_or_repo_kind = match kind {
        metrodeck_protocol::ProjectResourceKind::GithubRepo
        | metrodeck_protocol::ProjectResourceKind::GitlabRepo
        | metrodeck_protocol::ProjectResourceKind::GitRepo => true,
        metrodeck_protocol::ProjectResourceKind::Custom(k) => matches!(
            k.to_ascii_lowercase().as_str(),
            "local_path" | "folder" | "repo" | "bitbucket_repo" | "git_worktree"
        ),
        _ => false,
    };
    let trimmed_target = target.trim();
    let lower_target = trimmed_target.to_ascii_lowercase();
    let looks_like_path_or_proto = trimmed_target.starts_with('/')
        || trimmed_target == "~"
        || trimmed_target.starts_with("~/")
        || lower_target.starts_with("file://")
        || lower_target.starts_with("ext::")
        || lower_target.starts_with("fd::");
    if !trimmed_target.is_empty() && (is_path_or_repo_kind || looks_like_path_or_proto) {
        crate::routes::api::validate_workspace_seed(state, trimmed_target)?;
    }
    for key in ["local_path", "bare_root", "bare_dir"] {
        if let Some(val) = metadata.get(key).map(|s| s.trim()).filter(|s| !s.is_empty()) {
            crate::routes::api::validate_workspace_seed(state, val)?;
        }
    }
    Ok(())
}

pub async fn create_project(
    state: &AppState,
    mut req: CreateProjectRequest,
) -> Result<(Project, i64), String> {
    let now = Utc::now();

    // Validate caller-supplied local paths / remote URLs before persisting or bootstrapping.
    if let Some(ref seed) = req.workspace_seed {
        let trimmed = seed.trim();
        if !trimmed.is_empty() {
            let validated = crate::routes::api::validate_workspace_seed(state, trimmed)?;
            req.workspace_seed = Some(validated);
        }
    }
    if let Some(lp) = req
        .metadata
        .get("git_local_path")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        crate::routes::api::validate_workspace_seed(state, &lp)?;
    }
    for res in &req.resources {
        validate_project_resource_paths(state, &res.kind, &res.target, &res.metadata)?;
    }

    // If the caller requested Git bootstrap (clone existing repo, create new GitHub/GitLab remote,
    // or initialize local git repo), execute it now so the project starts already hooked up to Git!
    if let Some(git_setup) = req.git.take() {
        let boot = crate::git::setup_project_git(state, &req.name, &req.description, &git_setup)
            .await?;
        req.workspace_seed = Some(boot.local_path);
        for (k, v) in boot.metadata {
            req.metadata.insert(k, v);
        }
        if let Some(res) = boot.linked_resource {
            if !req.resources.iter().any(|r| r.target == res.target) {
                req.resources.push(res);
            }
        }
        for res in boot.additional_resources {
            if !req.resources.iter().any(|r| r.target == res.target) {
                req.resources.push(res);
            }
        }
    }

    let project = Project {
        id: metrodeck_protocol::unique_id(&req.name, "project"),
        name: req.name,
        description: req.description,
        category: req.category,
        status: ProjectStatus::Active,
        workspace_seed: req.workspace_seed,
        default_host_id: req.default_host_id,
        default_infra_id: None,
        infra_bindings: vec![],
        allowed_capabilities: req.allowed_capabilities,
        resources: req.resources,
        metadata: req.metadata,
        created_at: now,
        updated_at: now,
    };
    state
        .store
        .create_project(project)
        .map_err(|e| e.to_string())
}

pub fn link_project_resource(
    state: &AppState,
    project_id: &str,
    req: LinkProjectResourceRequest,
) -> Result<(Project, i64), String> {
    validate_project_resource_paths(state, &req.kind, &req.target, &req.metadata)?;
    let resource = ProjectResource {
        id: metrodeck_protocol::unique_id(&req.label, "resource"),
        kind: req.kind,
        label: req.label,
        target: req.target,
        metadata: req.metadata,
    };
    state
        .store
        .link_project_resource(project_id, resource)
        .map_err(|e| e.to_string())
}

pub fn create_task(state: &AppState, req: CreateTaskRequest) -> Result<(TaskItem, i64), String> {
    let now = Utc::now();
    let task = TaskItem {
        id: metrodeck_protocol::unique_id(&req.title, "task"),
        project_id: req.project_id,
        title: req.title,
        description: req.description,
        status: TaskStatus::Todo,
        priority: req.priority,
        assignee_entity_id: req.assignee_entity_id,
        tags: req.tags,
        due_at: req.due_at,
        created_at: now,
        updated_at: now,
    };
    state.store.create_task(task).map_err(|e| e.to_string())
}

/// Spawn a new AI agent shell (`agy`, `claude`, `codex`, custom) inside a `lock-ai` sandbox
/// (either reusing an existing shared sandbox pod or provisioning a new isolated one).
///
/// Injects ONLY isolated credentials from an authenticated `metrodeck` AI Provider
/// Resolve a non-clashing session display name against `existing_names` (case-insensitive).
///
/// - Unique names are returned trimmed as-is.
/// - Colliding names increment monotonically past the highest existing number for the same base
///   rather than colliding when earlier sessions are deleted (e.g. `proj-1`, `proj-3` -> `proj-4`;
///   `foo (fork)` -> `foo (fork 2)`; `MetroDeck Orchestrator` -> `MetroDeck Orchestrator 2`).
pub fn deduplicate_session_name(requested: &str, existing_names: &[String]) -> String {
    let trimmed = requested.trim();
    let candidate = if trimmed.is_empty() {
        "session-1"
    } else {
        trimmed
    };

    let taken: std::collections::HashSet<String> = existing_names
        .iter()
        .map(|n| n.trim().to_ascii_lowercase())
        .filter(|n| !n.is_empty())
        .collect();

    if !taken.contains(&candidate.to_ascii_lowercase()) {
        return candidate.to_string();
    }

    // Case A: Fork suffix — `<base> (fork)` or `<base> (fork <N>)`
    if let Some((base, parsed_n)) = parse_fork_suffix(candidate) {
        let base_lower = base.to_ascii_lowercase();
        let mut max_n = parsed_n;
        for existing in existing_names {
            if let Some((ex_base, ex_n)) = parse_fork_suffix(existing.trim()) {
                if ex_base.to_ascii_lowercase() == base_lower && ex_n > max_n {
                    max_n = ex_n;
                }
            }
        }
        let mut next = max_n.saturating_add(1).max(2);
        loop {
            let attempt = format!("{base} (fork {next})");
            if !taken.contains(&attempt.to_ascii_lowercase()) {
                return attempt;
            }
            next = next.saturating_add(1);
        }
    }

    // Case B: Dash-number suffix — `<base>-<N>` (e.g., `metrodeck-2`, `claude-1`)
    if let Some((base, parsed_n)) = parse_numeric_suffix(candidate, '-') {
        let base_lower = base.to_ascii_lowercase();
        let mut max_n = parsed_n;
        for existing in existing_names {
            if let Some((ex_base, ex_n)) = parse_numeric_suffix(existing.trim(), '-') {
                if ex_base.to_ascii_lowercase() == base_lower && ex_n > max_n {
                    max_n = ex_n;
                }
            }
        }
        let mut next = max_n.saturating_add(1);
        loop {
            let attempt = format!("{base}-{next}");
            if !taken.contains(&attempt.to_ascii_lowercase()) {
                return attempt;
            }
            next = next.saturating_add(1);
        }
    }

    // Case C: Space-number suffix — `<base> <N>` (e.g., `Local Workspace 2`, `Worker 3`)
    if let Some((base, parsed_n)) = parse_numeric_suffix(candidate, ' ') {
        let base_lower = base.to_ascii_lowercase();
        let mut max_n = parsed_n;
        for existing in existing_names {
            if let Some((ex_base, ex_n)) = parse_numeric_suffix(existing.trim(), ' ') {
                if ex_base.to_ascii_lowercase() == base_lower && ex_n > max_n {
                    max_n = ex_n;
                }
            }
        }
        let mut next = max_n.saturating_add(1);
        loop {
            let attempt = format!("{base} {next}");
            if !taken.contains(&attempt.to_ascii_lowercase()) {
                return attempt;
            }
            next = next.saturating_add(1);
        }
    }

    // Case D: Plain base name with no numeric suffix — preserve separator style.
    let sep = if candidate.contains(' ') { ' ' } else { '-' };
    let base_lower = candidate.to_ascii_lowercase();
    let mut max_n: u64 = 1;
    for existing in existing_names {
        if let Some((ex_base, ex_n)) = parse_numeric_suffix(existing.trim(), sep) {
            if ex_base.to_ascii_lowercase() == base_lower && ex_n > max_n {
                max_n = ex_n;
            }
        }
    }
    let mut next = max_n.saturating_add(1);
    loop {
        let attempt = format!("{candidate}{sep}{next}");
        if !taken.contains(&attempt.to_ascii_lowercase()) {
            return attempt;
        }
        next = next.saturating_add(1);
    }
}

fn parse_numeric_suffix(s: &str, sep: char) -> Option<(&str, u64)> {
    let idx = s.rfind(sep)?;
    let prefix = s[..idx].trim_end();
    let suffix = &s[idx + sep.len_utf8()..];
    if prefix.is_empty() || suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let num = suffix.parse::<u64>().ok()?;
    Some((prefix, num))
}

fn parse_fork_suffix(s: &str) -> Option<(&str, u64)> {
    let lower = s.to_ascii_lowercase();
    if lower.ends_with(" (fork)") {
        let base = s[..s.len() - " (fork)".len()].trim_end();
        if !base.is_empty() {
            return Some((base, 1));
        }
    }
    if lower.ends_with(')') {
        if let Some(open_idx) = lower.rfind(" (fork ") {
            let base = s[..open_idx].trim_end();
            let num_part = &s[open_idx + " (fork ".len()..s.len() - 1];
            if !base.is_empty()
                && !num_part.is_empty()
                && num_part.bytes().all(|b| b.is_ascii_digit())
            {
                if let Ok(num) = num_part.parse::<u64>() {
                    return Some((base, num));
                }
            }
        }
    }
    None
}

/// Deduplicate a session display name against all existing sessions in the same project scope.
pub fn unique_session_name_for_project(
    state: &AppState,
    project_id: Option<&str>,
    requested: &str,
) -> String {
    let existing: Vec<String> = state
        .store
        .list_agent_sessions()
        .unwrap_or_default()
        .into_iter()
        .filter(|s| match project_id {
            Some(pid) => s.project_id.as_deref() == Some(pid),
            None => s.project_id.is_none(),
        })
        .map(|s| s.name)
        .collect();
    deduplicate_session_name(requested, &existing)
}

/// Returns `true` when the requested `target_infra_id` is the machine this daemon is already
/// running on AND the session runs natively in `SharedHost` mode without targeting a specific
/// VM/container environment (`sandbox_id`).
///
/// In that case `ae-daemon` spawns the tmux/ACP session directly on this machine with zero
/// remote HTTP round-trips or OIDC JWT dependencies against a co-located `ae-infra` control plane.
pub(crate) fn is_self_shared_host_target(
    target_infra_id: Option<&str>,
    self_infra_id: Option<&str>,
    explicit_sandbox_id: Option<&str>,
    allocation_mode: Option<metrodeck_protocol::SessionAllocationMode>,
) -> bool {
    let Some(tid) = target_infra_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some(sid) = self_infra_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    if tid != sid {
        return false;
    }
    let has_explicit_env = explicit_sandbox_id
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "host-default")
        .is_some();
    if has_explicit_env {
        return false;
    }
    allocation_mode.unwrap_or(metrodeck_protocol::SessionAllocationMode::SharedHost)
        == metrodeck_protocol::SessionAllocationMode::SharedHost
}

/// Integration (never the host OS user's personal `~/.claude`, `~/.gemini`, or shell env).
pub async fn spawn_agent(
    state: &AppState,
    mut req: SpawnAgentRequest,
) -> Result<(AgentSessionSpec, i64), String> {
    req.name = unique_session_name_for_project(state, req.project_id.as_deref(), &req.name);
    let entity_id = metrodeck_protocol::unique_id(&req.name, "agent");

    // Resolve optional project record for default workspace_seed and preferred Git integration.
    let linked_project = req
        .project_id
        .as_deref()
        .and_then(|pid| state.store.get_project(pid).ok());

    // Pre-flight Disconnected-Infra Guard + Remote `ae-infra` Provisioning:
    // prevent spawning ghost sessions on an unreachable remote Infra, and provision a real
    // remote compute environment (or land in a user-selected VM/environment) when targeting a
    // healthy remote `ae-infra`!
    let mut provisioned_env_id: Option<String> = None;
    let mut provisioned_remote_sess_id: Option<String> = None;
    let explicit_local = req
        .infra_id
        .as_deref()
        .map(|s| s.trim().eq_ignore_ascii_case("local-pc"))
        .unwrap_or(false);
    let target_infra_id = if explicit_local {
        None
    } else {
        req.infra_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| linked_project.as_ref().and_then(|p| p.default_infra_id.clone()))
            .filter(|s| !s.trim().is_empty() && s != "local-pc")
    };

    let self_infra_id = crate::self_host::self_infra_id(state);
    let target_infra_spec = target_infra_id
        .as_deref()
        .and_then(|iid| state.store.get_managed_infra(iid).ok());
    let target_alloc_override = target_infra_spec.as_ref().and_then(|inf| {
        linked_project.as_ref().and_then(|p| {
            p.infra_bindings
                .iter()
                .find(|b| b.infra_id == inf.id)
                .and_then(|b| b.allocation_mode)
        })
    });
    let target_effective_alloc = target_alloc_override
        .or_else(|| target_infra_spec.as_ref().map(|inf| inf.allocation_mode));
    let target_is_self_shared_host = is_self_shared_host_target(
        target_infra_id.as_deref(),
        self_infra_id.as_deref(),
        req.sandbox_id.as_deref(),
        target_effective_alloc,
    );

    // Fall back to the Infra that *is* this machine before the `local-default` placeholder.
    // That placeholder is not a real host, so sessions recorded against it show up in the
    // Agents tab as though they lived somewhere other than where they are running.
    let host_id = req
        .host_id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| target_infra_id.clone())
        .or_else(|| self_infra_id.clone())
        .unwrap_or_else(|| crate::self_host::LOCAL_DEFAULT_HOST_ID.into());
    let mut sandbox_id = req
        .sandbox_id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| metrodeck_protocol::unique_id(&format!("{}-sbx", req.name), "sbx"));

    let target_host_is_remote = state
        .store
        .get_host(&host_id)
        .map(|h| !matches!(h.provider, metrodeck_protocol::HostProviderKind::Local))
        .unwrap_or(false);
    let target_infra_is_remote = if target_is_self_shared_host {
        false
    } else {
        target_infra_spec
            .as_ref()
            .map(|inf| inf.mode != metrodeck_protocol::ManagedInfraMode::LocalHosted)
            .unwrap_or(target_infra_id.is_some())
    };
    let is_remote_target = target_infra_is_remote || target_host_is_remote;
    if state.config.client_only && !is_remote_target {
        return Err(
            "This device runs a client-only MetroDeck Core and cannot host local agent sessions — choose a remote infra machine."
                .into(),
        );
    }

    let looks_like_local_pc_path = |s: &str| -> bool {
        let t = s.trim();
        t.starts_with("/mnt/")
            || (t.len() >= 3
                && t.as_bytes()[0].is_ascii_alphabetic()
                && t.as_bytes()[1] == b':'
                && (t.as_bytes()[2] == b'\\' || t.as_bytes()[2] == b'/'))
    };
    let looks_like_remote_repo_url = |s: &str| -> bool {
        let t = s.trim();
        t.starts_with("http://")
            || t.starts_with("https://")
            || t.starts_with("ssh://")
            || t.starts_with("git@")
    };

    let project_remote_repo_url = linked_project.as_ref().and_then(|p| {
        p.metadata
            .get("git_remote_url")
            .map(|s| s.trim().to_string())
            .filter(|s| looks_like_remote_repo_url(s))
            .or_else(|| {
                p.resources
                    .iter()
                    .find(|r| {
                        matches!(
                            r.kind,
                            metrodeck_protocol::ProjectResourceKind::GithubRepo
                                | metrodeck_protocol::ProjectResourceKind::GitlabRepo
                                | metrodeck_protocol::ProjectResourceKind::GitRepo
                        ) && looks_like_remote_repo_url(&r.target)
                    })
                    .map(|r| r.target.trim().to_string())
            })
    });

    let binding_workspace_path = target_infra_id.as_deref().and_then(|iid| {
        linked_project.as_ref().and_then(|p| {
            p.infra_bindings
                .iter()
                .find(|b| b.infra_id == iid)
                .and_then(|b| b.workspace_path.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
        })
    });

    let effective_workspace_seed = if is_remote_target {
        req.workspace_seed
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !looks_like_local_pc_path(s))
            .map(String::from)
            .or(binding_workspace_path)
            .or(project_remote_repo_url)
    } else {
        let candidate = req
            .workspace_seed
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .or_else(|| linked_project.as_ref().and_then(|p| p.workspace_seed.clone()));
        if let Some(ref raw_seed) = candidate {
            if !looks_like_remote_repo_url(raw_seed) {
                crate::routes::api::validate_workspace_seed(state, raw_seed)?;
            }
        }
        let exists_locally = candidate
            .as_deref()
            .map(|p| std::path::Path::new(p).is_dir())
            .unwrap_or(false);
        if exists_locally {
            candidate
        } else if let Some(proj) = linked_project.as_ref() {
            match crate::git::ensure_project_repo_cloned_for_host(state, proj).await {
                Ok(Some(cloned_dir)) => Some(cloned_dir.to_string_lossy().into_owned()),
                _ => candidate,
            }
        } else {
            candidate
        }
    };

    if !target_is_self_shared_host {
        if let Some(ref infra_id) = target_infra_id {
            // If this target Infra (or a companion node on the same host) is a live peer `ae-daemon`,
            // spawn directly on that peer so the session runs natively there and appears across all devices!
            if let Some(peer) =
                crate::peer_federation::find_peer_for_target_infra(state, infra_id).await
            {
                let mut peer_req = req.clone();
                peer_req.workspace_seed = effective_workspace_seed.clone();
                return crate::peer_federation::spawn_agent_on_peer(state, &peer, peer_req).await;
            }
            if let Some(infra) = target_infra_spec.as_ref() {
                if infra.mode != metrodeck_protocol::ManagedInfraMode::LocalHosted {
                    let format_offline_err = || {
                        let healthy_fallbacks: Vec<String> = linked_project
                            .as_ref()
                            .map(|p| {
                                p.infra_bindings
                                    .iter()
                                    .filter(|b| b.infra_id != infra.id)
                                    .filter_map(|b| state.store.get_managed_infra(&b.infra_id).ok())
                                    .filter(|m| m.health != metrodeck_protocol::HealthState::Offline)
                                    .map(|m| m.name)
                                    .collect()
                            })
                            .unwrap_or_default();
                        let hint = if healthy_fallbacks.is_empty() {
                            "Reconnect the Infra in Settings -> Infra or switch to Local Daemon.".to_string()
                        } else {
                            format!(
                                "Healthy fallback Infra(s) available on this project: {}.",
                                healthy_fallbacks.join(", ")
                            )
                        };
                        format!(
                            "infra_offline: Infra '{}' ({}) is currently disconnected. {}",
                            infra.name, infra.endpoint, hint
                        )
                    };

                    // Skip the redundant `GET /infra/v1/info` pre-flight round-trip when the Infra
                    // is already marked healthy; `remote_infra_provision_session` will surface
                    // `infra_unreachable:` directly if the box went down since the last heartbeat.
                    if infra.health == metrodeck_protocol::HealthState::Offline {
                        let reachable =
                            crate::infra_registry::verify_infra_online_fast(state, infra).await;
                        if !reachable {
                            return Err(format_offline_err());
                        }
                    }

                    // Provision environment (or reuse user-selected VM/environment) & session handle on the remote `ae-infra`
                    let rt_label = format!("{:?}", req.runtime).to_lowercase();
                    let (env_id, rem_sess) =
                        match crate::infra_registry::remote_infra_provision_session(
                            state,
                            infra,
                            &req.name,
                            &rt_label,
                            req.project_id.as_deref(),
                            target_alloc_override,
                            req.sandbox_id.as_deref().filter(|s| !s.trim().is_empty()),
                            effective_workspace_seed.as_deref(),
                        )
                        .await
                        {
                            Ok(res) => res,
                            Err(e) if e.starts_with("infra_unreachable:") => {
                                return Err(format_offline_err());
                            }
                            Err(e) => return Err(e),
                        };
                    sandbox_id = env_id.clone();
                    provisioned_env_id = Some(env_id);
                    provisioned_remote_sess_id = rem_sess;
                }
            }
        }
    }

    let preferred_git_integration = linked_project
        .as_ref()
        .and_then(|p| p.metadata.get("git_integration_id").map(|s| s.as_str()));

    // Resolve isolated AI provider credentials (explicit integration_id or default for runtime).
    let cred_bundle = state
        .integrations
        .resolve_session_credentials(&req.runtime, req.integration_id.as_deref())?;
    let resolved_integration_id = cred_bundle.as_ref().map(|b| b.integration_id.clone());
    let resolved_provider = cred_bundle.as_ref().map(|b| b.provider.clone());

    let mut lockai_session_id = None;
    let mut initial_status = EntityStatus::Idle;

    // If a configured `lock-ai` host is reachable, resolve mounts/env and create the sandbox live.
    // Skip git/secret env resolution completely when no legacy `HostSpec` exists for this host_id.
    if let Ok(host) = state.store.get_host(&host_id) {
        let host_token = host.resolved_api_token();
        if state
            .hosts
            .lockai()
            .health_with_token(&host.lockai_endpoint, host_token)
            .await
        {
            let git_bundle = state
                .integrations
                .resolve_git_credentials(preferred_git_integration, true)
                .ok()
                .flatten();

            let mut lockai_mounts: Vec<LockAiMount> = cred_bundle
                .as_ref()
                .map(|b| {
                    b.read_only_mounts
                        .iter()
                        .map(|m| LockAiMount {
                            source: m.source.clone(),
                            target: m.target.clone(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            let mut lockai_env = cred_bundle
                .as_ref()
                .map(|b| b.env.clone())
                .unwrap_or_default();

            if let Some(ref gb) = git_bundle {
                for m in &gb.read_only_mounts {
                    if !lockai_mounts.iter().any(|existing| existing.target == m.target) {
                        lockai_mounts.push(LockAiMount {
                            source: m.source.clone(),
                            target: m.target.clone(),
                        });
                    }
                }
                for (k, v) in &gb.env {
                    lockai_env.insert(k.clone(), v.clone());
                }
            }

            // Inject ONLY explicitly authorized `ScopedAgentEnv` project secrets (owned + cross-project shared).
            // `HostBrokerOnly` & `SshAgentForward` secrets (like VM SSH private keys) NEVER enter agent env!
            // Protect Claude OAuth sessions: if the resolved Claude integration uses OAuth (i.e. did NOT
            // supply an `ANTHROPIC_API_KEY`), never let a project secret inject `ANTHROPIC_API_KEY` and
            // accidentally hijack OAuth billing/auth.
            let claude_uses_oauth = matches!(req.runtime, AgentRuntime::Claude)
                && !lockai_env.contains_key("ANTHROPIC_API_KEY");
            if let Some(pid) = req.project_id.as_deref() {
                for (k, v) in crate::secrets::resolve_scoped_agent_env_for_project(state, pid).await {
                    if claude_uses_oauth && k.eq_ignore_ascii_case("ANTHROPIC_API_KEY") {
                        tracing::debug!(
                            agent_id = %entity_id,
                            "skipping project ANTHROPIC_API_KEY secret because Claude session uses OAuth"
                        );
                        continue;
                    }
                    lockai_env.entry(k).or_insert(v);
                }
            }

            let _ = state
                .hosts
                .lockai()
                .create_sandbox_with_token(
                    &host.lockai_endpoint,
                    &sandbox_id,
                    &host.default_driver,
                    effective_workspace_seed.as_deref(),
                    &lockai_mounts,
                    &lockai_env,
                    host_token,
                )
                .await;

            if let Ok(sess_val) = state
                .hosts
                .lockai()
                .create_session_with_token(
                    &host.lockai_endpoint,
                    &sandbox_id,
                    &req.name,
                    &req.role,
                    req.runtime.default_command(),
                    &lockai_env,
                    host_token,
                )
                .await
            {
                lockai_session_id = sess_val
                    .get("session_id")
                    .or_else(|| sess_val.get("id"))
                    .and_then(|v| v.as_str())
                    .map(String::from);
                initial_status = EntityStatus::Active;
            }
        }
    }

    // Create unified Entity record for monitoring and policy scoping (never storing raw secrets).
    let mut labels = std::collections::BTreeMap::from([
        ("role".into(), req.role.clone()),
        ("runtime".into(), req.runtime.default_command().into()),
        ("host_id".into(), host_id.clone()),
    ]);
    if let Some(int_id) = &resolved_integration_id {
        labels.insert("integration_id".into(), int_id.clone());
    }
    if let Some(prov) = &resolved_provider {
        labels.insert("provider".into(), prov.clone());
    }
    if let Some(iid) = &target_infra_id {
        labels.insert("infra_id".into(), iid.clone());
    }
    if let Some(eid) = &provisioned_env_id {
        labels.insert("environment_id".into(), eid.clone());
    }
    if req.yolo {
        labels.insert("yolo".into(), "true".into());
    }

    let _ = state.store.upsert_entity(UpsertEntityRequest {
        id: Some(entity_id.clone()),
        kind: EntityKind::Agent,
        name: req.name.clone(),
        status: initial_status,
        parent_id: req.project_id.clone(),
        labels,
        attributes: json!({
            "sandbox_id": sandbox_id,
            "infra_id": target_infra_id,
            "environment_id": provisioned_env_id,
            "lockai_session_id": lockai_session_id,
            "workspace_seed": effective_workspace_seed,
            "integration_id": resolved_integration_id,
            "yolo": req.yolo,
            "permission_mode": req.permission_mode,
            "credential_source": if resolved_integration_id.is_some() {
                "metrodeck-isolated"
            } else {
                "unauthenticated"
            },
        }),
    });

    // Pre-assign a dedicated UUID session_id for Claude so multiple Claude sessions sharing
    // one isolated account profile NEVER share or collide on a transcript JSONL file.
    let initial_conversation_id = if matches!(req.runtime, AgentRuntime::Claude) {
        Some(Uuid::new_v4().to_string())
    } else {
        None
    };

    let resolved_infra_id = target_infra_id.clone();

    let effective_transport = if req.transport == metrodeck_protocol::AgentTransport::Acp
        && crate::acp::AcpManager::supports_runtime(&req.runtime)
    {
        metrodeck_protocol::AgentTransport::Acp
    } else {
        metrodeck_protocol::AgentTransport::Tmux
    };

    // Opinionated per-session Git worktree isolation:
    // - By default (`WorktreeMode::Isolated`), each local session in a Git repo gets its own
    //   sibling worktree + feature branch so parallel agents never clobber `main` or each other.
    // - If the user explicitly specifies `shared_worktree_agent_id`, join that teammate's worktree.
    // - If the user explicitly specifies `WorktreeMode::Shared`, run in the project's shared folder.
    let mut resolved_worktree_mode = req.worktree_mode;
    let mut resolved_worktree_path: Option<String> = None;
    let mut resolved_worktree_branch: Option<String> = None;
    let mut resolved_shared_agent_id = req
        .shared_worktree_agent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);

    if !is_remote_target {
        if let Some(ref peer_id) = resolved_shared_agent_id {
            resolved_worktree_mode = metrodeck_protocol::WorktreeMode::Shared;
            if let Ok(peer_spec) = state.store.get_agent_session(peer_id) {
                // Security (SRV-R4-H4): Verify peer session belongs to the exact same project
                // before sharing its worktree path.
                if peer_spec.project_id != req.project_id {
                    return Err(format!(
                        "cross-project worktree sharing denied: peer agent '{peer_id}' belongs to a different project"
                    ));
                }
                resolved_worktree_path = peer_spec.worktree_path.clone();
                resolved_worktree_branch = peer_spec.worktree_branch.clone();
            } else {
                resolved_shared_agent_id = None;
            }
        } else if resolved_worktree_mode == metrodeck_protocol::WorktreeMode::Isolated {
            if let Some(ref proj) = linked_project {
                match crate::code_review::provision_session_worktree(
                    state,
                    proj,
                    &req.name,
                    req.worktree_branch.as_deref(),
                )
                .await
                {
                    Ok(Some((wt_path, wt_branch))) => {
                        resolved_worktree_path = Some(wt_path.to_string_lossy().into_owned());
                        resolved_worktree_branch = Some(wt_branch);
                    }
                    Ok(None) => {
                        // Non-git or unborn repo: fall back cleanly to project workspace_seed
                    }
                    Err(e) => {
                        tracing::warn!(
                            agent_id = %entity_id,
                            project_id = %proj.id,
                            error = %e,
                            "could not provision isolated session worktree; falling back to project workspace"
                        );
                    }
                }
            }
        }
    }

    let spec = AgentSessionSpec {
        entity_id: entity_id.clone(),
        name: req.name.clone(),
        runtime: req.runtime,
        transport: effective_transport,
        role: req.role,
        host_id,
        infra_id: resolved_infra_id,
        environment_id: provisioned_env_id,
        sandbox_id,
        lockai_session_id: provisioned_remote_sess_id.or(lockai_session_id),
        conversation_id: initial_conversation_id,
        project_id: req.project_id.clone(),
        integration_id: resolved_integration_id,
        mcp_ids: req.mcp_ids.clone(),
        clawtree_session: Some(entity_id.clone()),
        worktree_mode: resolved_worktree_mode,
        worktree_path: resolved_worktree_path,
        worktree_branch: resolved_worktree_branch,
        shared_worktree_agent_id: resolved_shared_agent_id,
        execution_target: req.execution_target,
        execution_distro: req.execution_distro.clone(),
        model: match req.model.as_deref() {
            Some(raw) => crate::routes::api::validate_agent_model_or_effort("model", raw)?,
            None => None,
        },
        effort: match req.effort.as_deref() {
            Some(raw) => crate::routes::api::validate_agent_model_or_effort("effort", raw)?,
            None => None,
        },
        yolo: req.yolo,
        permission_mode: req
            .permission_mode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        active_goal: None,
        status: initial_status,
        created_at: Some(Utc::now()),
        updated_at: Utc::now(),
    };
    state
        .store
        .upsert_agent_session(spec.clone())
        .map_err(|e| e.to_string())?;
    if !req.mcp_ids.is_empty() {
        let _ = crate::mcp_integrations::set_agent_mcps(state, &entity_id, req.mcp_ids.clone());
    }

    let ev = state
        .store
        .append_event(
            "agent.spawned",
            Some(entity_id.clone()),
            req.project_id.clone(),
            serde_json::to_value(&spec).unwrap_or(Value::Null),
        )
        .map_err(|e| e.to_string())?;

    // Dispatch any initial prompt asynchronously so `spawn_agent` returns the live session
    // handle immediately rather than blocking the HTTP response on runtime startup.
    if let Some(prompt) = req.initial_prompt {
        let bg_state = state.clone();
        let bg_agent_id = entity_id.clone();
        tokio::spawn(async move {
            let _ = prompt_agent(
                &bg_state,
                &bg_agent_id,
                PromptAgentRequest {
                    prompt,
                    source: Some("spawn_initial".into()),
                    metadata: Default::default(),
                },
            )
            .await;
        });
    }

    Ok((spec, ev.seq))
}

/// A follow-up prompt queued behind an active agent turn, ready to auto-drain when the turn
/// completes or to be quick-sent immediately (`Send now`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueuedPromptItem {
    pub id: String,
    pub agent_id: String,
    pub prompt: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_for_infra: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_entity_id: Option<String>,
    /// Someone is editing this prompt, so it is out of the running order until then. A lease
    /// rather than a flag: a client that disappears mid-edit cannot park the message for good.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_until: Option<chrono::DateTime<Utc>>,
    pub created_at: chrono::DateTime<Utc>,
}

/// How long one hold lasts. Clients renew well inside this while the editor stays open.
const QUEUED_PROMPT_HOLD_SECS: i64 = 120;

impl QueuedPromptItem {
    pub fn is_held(&self) -> bool {
        self.held_until.is_some_and(|until| until > Utc::now())
    }

    /// Whether the queue may dispatch this prompt now.
    pub fn is_runnable(&self) -> bool {
        self.waiting_for_infra.is_none() && !self.is_held()
    }
}

/// Extract the canonical sender `entity_id` from a formatted inter-session message header
/// (`[From <name> (<role>, id=<entity_id>...)]: ...`) so delivery failures can always notify
/// the originating session even across queue drains and daemon restarts.
pub(crate) fn extract_sender_entity_id_from_prompt(prompt: &str) -> Option<String> {
    let trimmed = prompt.trim_start();
    if !trimmed.starts_with("[From ") {
        return None;
    }
    let header_end = trimmed.find("]:")?;
    let header = &trimmed[..header_end];
    let id_pos = header.find("id=")?;
    let rest = &header[id_pos + 3..];
    let end = rest
        .find(|c: char| matches!(c, ',' | ')' | ' ' | ']'))
        .unwrap_or(rest.len());
    let candidate = rest[..end].trim();
    if candidate.is_empty() {
        None
    } else {
        Some(candidate.to_string())
    }
}

/// Persist a durable in-flight delivery checkpoint row in SQLite `agent_prompt_queue` (at
/// position `-1`) BEFORE returning `ok: true` on a direct prompt send. Deleted as soon as
/// tmux / ACP confirms delivery; if the daemon crashes or restarts before delivery succeeds,
/// `rehydrate_prompt_queues_from_store` restores it at the front of the target's queue.
pub(crate) fn persist_inflight_delivery_checkpoint(
    state: &AppState,
    agent_id: &str,
    prompt: &str,
    source: &str,
    command_id: Option<String>,
    sender_entity_id: Option<String>,
) -> String {
    let id = format!("inflight_{}", uuid::Uuid::now_v7().simple());
    let now = Utc::now();
    let item = QueuedPromptItem {
        id: id.clone(),
        agent_id: agent_id.to_string(),
        prompt: prompt.to_string(),
        source: source.to_string(),
        waiting_for_infra: None,
        command_id,
        sender_entity_id: sender_entity_id.or_else(|| extract_sender_entity_id_from_prompt(prompt)),
        held_until: None,
        created_at: now,
    };
    let payload = serde_json::to_value(&item).unwrap_or(Value::Null);
    let _ = state.store.upsert_agent_prompt_queue_item(
        &id,
        agent_id,
        -1,
        &payload,
        &now.to_rfc3339(),
    );
    id
}

pub(crate) fn ack_inflight_delivery_checkpoint(state: &AppState, inflight_id: Option<&str>) {
    if let Some(id) = inflight_id.map(str::trim).filter(|s| !s.is_empty()) {
        let _ = state.store.delete_agent_prompt_queue_item(id);
    }
}

/// Notify the originating session when an inter-session `send_message` fails to deliver
/// (e.g. target tmux session died/errored or ACP transport failed before accepting the prompt).
/// Never bounces on its own notices or self-sends.
pub(crate) fn notify_sender_of_delivery_failure<'a>(
    state: &'a AppState,
    target_spec: &'a AgentSessionSpec,
    prompt: &'a str,
    explicit_sender_id: Option<&'a str>,
    err_msg: &'a str,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
    Box::pin(async move {
        if prompt.trim_start().starts_with("[MetroDeck Delivery Failed]") {
            return;
        }
        let sender_id = explicit_sender_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .or_else(|| extract_sender_entity_id_from_prompt(prompt));
        let Some(sender_id) = sender_id else {
            return;
        };
        if sender_id.eq_ignore_ascii_case(&target_spec.entity_id) {
            return;
        }

        let preview: String = prompt.chars().take(160).collect();
        let _ = state.store.append_event(
            "orchestrator.delivery_failed",
            Some(sender_id.clone()),
            target_spec.project_id.clone(),
            json!({
                "from_entity_id": sender_id,
                "target_entity_id": target_spec.entity_id,
                "target_name": target_spec.name,
                "error": err_msg,
                "prompt_preview": preview,
            }),
        );

        let Ok(sender_spec) = state.store.get_agent_session(&sender_id) else {
            return;
        };
        if matches!(sender_spec.status, EntityStatus::Stopped) {
            return;
        }

        let notice = format!(
            "[MetroDeck Delivery Failed] Your message to '{}' ({}) was NOT delivered: {}. Use list_sessions or peek_session to check the target session before retrying.",
            target_spec.name, target_spec.entity_id, err_msg
        );
        let mut meta = std::collections::BTreeMap::new();
        meta.insert("delivery_failure_for".into(), target_spec.entity_id.clone());
        let _ = prompt_agent(
            state,
            &sender_id,
            PromptAgentRequest {
                prompt: notice,
                source: Some("delivery_failure_notice".into()),
                metadata: meta,
            },
        )
        .await;
    })
}

fn prompt_queue_map(
) -> &'static std::sync::Mutex<std::collections::HashMap<String, Vec<QueuedPromptItem>>> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static QUEUES: OnceLock<Mutex<HashMap<String, Vec<QueuedPromptItem>>>> = OnceLock::new();
    QUEUES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn prompt_queue_store() -> &'static std::sync::Mutex<Option<metrodeck_store::Store>> {
    use std::sync::{Mutex, OnceLock};
    static STORE_REF: OnceLock<Mutex<Option<metrodeck_store::Store>>> = OnceLock::new();
    STORE_REF.get_or_init(|| Mutex::new(None))
}

fn bind_prompt_queue_store(store: &metrodeck_store::Store) {
    let mut guard = prompt_queue_store()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *guard = Some(store.clone());
}

fn current_prompt_queue_store() -> Option<metrodeck_store::Store> {
    prompt_queue_store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

fn maybe_record_prompt_receipt(
    state: &AppState,
    agent_id: &str,
    command_id: Option<&str>,
    prompt: &str,
    event_seq: Option<i64>,
) {
    if let Some(cid) = command_id.map(str::trim).filter(|s| !s.is_empty()) {
        crate::transcript::record_prompt_receipt(&state.store, agent_id, cid, prompt, event_seq);
    }
}

fn emit_prompt_retracted(
    state: &AppState,
    agent_id: &str,
    project_id: Option<String>,
    retracted_seq: Option<i64>,
) {
    let Some(seq) = retracted_seq.filter(|&s| s > 0) else {
        return;
    };
    let _ = state.store.append_event(
        "agent.prompt_retracted",
        Some(agent_id.to_string()),
        project_id,
        json!({
            "agent_id": agent_id,
            "retracted_seq": seq,
        }),
    );
}

fn hydrate_agent_queue_from_store_if_missing(store: &metrodeck_store::Store, agent_id: &str) {
    let needs_hydrate = {
        let guard = prompt_queue_map().lock().unwrap_or_else(|e| e.into_inner());
        !guard.contains_key(agent_id)
    };
    if !needs_hydrate {
        return;
    }
    if let Ok(raw_items) = store.list_agent_prompt_queue(agent_id) {
        let items: Vec<QueuedPromptItem> = raw_items
            .into_iter()
            .filter_map(|v| serde_json::from_value::<QueuedPromptItem>(v).ok())
            .collect();
        let mut guard = prompt_queue_map().lock().unwrap_or_else(|e| e.into_inner());
        guard.entry(agent_id.to_string()).or_insert(items);
    }
}

fn persist_queue_positions_to_store(
    store: &metrodeck_store::Store,
    agent_id: &str,
    items: &[QueuedPromptItem],
) {
    for (idx, item) in items.iter().enumerate() {
        let payload = serde_json::to_value(item).unwrap_or(Value::Null);
        let _ = store.upsert_agent_prompt_queue_item(
            &item.id,
            agent_id,
            idx as i64,
            &payload,
            &item.created_at.to_rfc3339(),
        );
    }
}

/// Rehydrate all persisted per-agent prompt queues from SQLite into RAM on daemon startup
/// so queued prompts survive restarts & reconnects.
pub fn rehydrate_prompt_queues_from_store(state: &AppState) {
    bind_prompt_queue_store(&state.store);
    let rows = match state.store.list_all_agent_prompt_queues() {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!(error = %e, "failed to rehydrate prompt queues from SQLite");
            return;
        }
    };
    let mut restored: std::collections::HashMap<String, Vec<QueuedPromptItem>> =
        std::collections::HashMap::new();
    let mut total = 0usize;
    for (agent_id, val) in rows {
        if let Ok(item) = serde_json::from_value::<QueuedPromptItem>(val) {
            restored.entry(agent_id).or_default().push(item);
            total += 1;
        }
    }
    let agent_count = restored.len();
    let mut guard = prompt_queue_map().lock().unwrap_or_else(|e| e.into_inner());
    *guard = restored;
    if total > 0 {
        tracing::info!(
            queued_prompts = total,
            agents = agent_count,
            "rehydrated persisted agent prompt queues from SQLite"
        );
    }
}

pub fn list_queued_prompts(agent_id: &str) -> Vec<QueuedPromptItem> {
    {
        let guard = prompt_queue_map().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(items) = guard.get(agent_id) {
            return items.clone();
        }
    }
    if let Some(store) = current_prompt_queue_store() {
        hydrate_agent_queue_from_store_if_missing(&store, agent_id);
        let guard = prompt_queue_map().lock().unwrap_or_else(|e| e.into_inner());
        return guard.get(agent_id).cloned().unwrap_or_default();
    }
    Vec::new()
}

/// Fast lock-only check for whether ANY agent currently has a runnable queued prompt
/// ([`QueuedPromptItem::is_runnable`]), avoiding periodic SQLite session scans when all queues are empty.
pub fn has_any_runnable_queued_prompts() -> bool {
    let guard = prompt_queue_map().lock().unwrap_or_else(|e| e.into_inner());
    guard
        .values()
        .any(|items| items.iter().any(|item| item.is_runnable()))
}

/// Fast lock-only check for whether ANY agent has a queued prompt parked waiting for `infra_id`.
pub fn has_any_waiting_for_infra_prompts(infra_id: &str) -> bool {
    let guard = prompt_queue_map().lock().unwrap_or_else(|e| e.into_inner());
    guard.values().any(|items| {
        items
            .iter()
            .any(|item| item.waiting_for_infra.as_deref() == Some(infra_id))
    })
}

pub fn clear_prompt_queue(agent_id: &str) {
    {
        let mut guard = prompt_queue_map().lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(agent_id.to_string(), Vec::new());
    }
    if let Some(store) = current_prompt_queue_store() {
        let _ = store.clear_agent_prompt_queue(agent_id);
    }
}

fn normalize_prompt_for_dedup(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// How close two identical prompts must be before one is treated as an accidental resubmission.
///
/// Prompts are matched by their text here, because nothing below the sync layer carries the
/// client's command id — so this window is the *only* thing separating "the UI fired twice" from
/// "the operator typed `continue` twice". Retries are already handled above by
/// `execute_idempotent_command`, which returns the stored ack for a replayed `command_id`, so a
/// genuine retry never reaches this code at all. What arrives here as a duplicate is therefore
/// either a double-fire — sub-second — or a deliberate repeat.
///
/// It used to be 8 seconds on the dispatch path and 15 on the queue path, which is far longer
/// than any double-fire and well inside normal typing. Short repeated instructions (`continue`,
/// `yes`, `retry`) are ordinary when driving an agent, and the second one was being discarded
/// with no trace: the queue path handed back the *first* item as though it had been queued, and
/// the dispatch path answered `queued: false, deduplicated: true` — neither queued nor delivered.
pub(crate) const DUPLICATE_PROMPT_WINDOW_SECS: i64 = 2;

/// Whether two identical prompts arrived close enough together to be one accidental submission.
pub(crate) fn is_accidental_duplicate_prompt(
    previous: &str,
    previous_at: chrono::DateTime<Utc>,
    next: &str,
    now: chrono::DateTime<Utc>,
) -> bool {
    let norm = normalize_prompt_for_dedup(next);
    if norm.is_empty() {
        return false;
    }
    normalize_prompt_for_dedup(previous) == norm
        && (now - previous_at).num_seconds().abs() <= DUPLICATE_PROMPT_WINDOW_SECS
}

fn recent_dispatched_prompts(
) -> &'static std::sync::Mutex<std::collections::HashMap<String, (String, chrono::DateTime<Utc>)>>
{
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static RECENT: OnceLock<Mutex<HashMap<String, (String, chrono::DateTime<Utc>)>>> =
        OnceLock::new();
    RECENT.get_or_init(|| Mutex::new(HashMap::new()))
}

fn record_recent_dispatched_prompt(agent_id: &str, prompt: &str) {
    let norm = normalize_prompt_for_dedup(prompt);
    if norm.is_empty() {
        return;
    }
    let mut guard = recent_dispatched_prompts()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard.insert(agent_id.to_string(), (norm, Utc::now()));
}

fn was_recently_dispatched_prompt(agent_id: &str, prompt: &str, window_secs: i64) -> bool {
    let norm = normalize_prompt_for_dedup(prompt);
    if norm.is_empty() {
        return false;
    }
    let guard = recent_dispatched_prompts()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard
        .get(agent_id)
        .map(|(last_norm, at)| {
            *last_norm == norm && (Utc::now() - *at).num_seconds().abs() <= window_secs
        })
        .unwrap_or(false)
}

fn remove_matching_recent_queued_prompt(
    state: &AppState,
    agent_id: &str,
    prompt: &str,
    window_secs: i64,
) -> Option<Vec<QueuedPromptItem>> {
    let norm = normalize_prompt_for_dedup(prompt);
    if norm.is_empty() {
        return None;
    }
    bind_prompt_queue_store(&state.store);
    hydrate_agent_queue_from_store_if_missing(&state.store, agent_id);
    let now = Utc::now();
    let (removed_id, remaining) = {
        let mut guard = prompt_queue_map().lock().unwrap_or_else(|e| e.into_inner());
        let list = guard.get_mut(agent_id)?;
        let pos = list.iter().rposition(|it| {
            normalize_prompt_for_dedup(&it.prompt) == norm
                && (now - it.created_at).num_seconds().abs() <= window_secs
        })?;
        let removed = list.remove(pos);
        let remaining = list.clone();
        (removed.id, remaining)
    };
    let _ = state.store.delete_agent_prompt_queue_item(&removed_id);
    persist_queue_positions_to_store(&state.store, agent_id, &remaining);
    Some(remaining)
}

#[cfg(test)]
fn push_queued_prompt(
    state: &AppState,
    agent_id: &str,
    prompt: String,
    source: String,
    waiting_for_infra: Option<String>,
) -> (QueuedPromptItem, Vec<QueuedPromptItem>) {
    push_queued_prompt_with_command_id(state, agent_id, prompt, source, waiting_for_infra, None)
}

fn push_queued_prompt_with_command_id(
    state: &AppState,
    agent_id: &str,
    prompt: String,
    source: String,
    waiting_for_infra: Option<String>,
    command_id: Option<String>,
) -> (QueuedPromptItem, Vec<QueuedPromptItem>) {
    bind_prompt_queue_store(&state.store);
    hydrate_agent_queue_from_store_if_missing(&state.store, agent_id);
    let norm = normalize_prompt_for_dedup(&prompt);
    let clean_cmd_id = command_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let now = Utc::now();
    {
        let guard = prompt_queue_map().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(list) = guard.get(agent_id) {
            // Strict idempotent dedup by `command_id` regardless of elapsed time.
            if let Some(ref cid) = clean_cmd_id {
                if let Some(existing) = list
                    .iter()
                    .find(|it| it.command_id.as_deref() == Some(cid.as_str()))
                {
                    return (existing.clone(), list.clone());
                }
            }
            if !norm.is_empty() {
                if let Some(existing) = list.iter().rev().find(|it| {
                    it.waiting_for_infra == waiting_for_infra
                        && is_accidental_duplicate_prompt(&it.prompt, it.created_at, &prompt, now)
                }) {
                    return (existing.clone(), list.clone());
                }
            }
        }
    }
    let sender_entity_id = extract_sender_entity_id_from_prompt(&prompt);
    let item = QueuedPromptItem {
        id: format!("q_{}", uuid::Uuid::now_v7().simple()),
        agent_id: agent_id.to_string(),
        prompt,
        source,
        waiting_for_infra,
        command_id: clean_cmd_id,
        sender_entity_id,
        held_until: None,
        created_at: now,
    };
    let (position, snapshot) = {
        let mut guard = prompt_queue_map().lock().unwrap_or_else(|e| e.into_inner());
        let list = guard.entry(agent_id.to_string()).or_default();
        list.push(item.clone());
        ((list.len().saturating_sub(1)) as i64, list.clone())
    };
    let payload = serde_json::to_value(&item).unwrap_or(Value::Null);
    let _ = state.store.upsert_agent_prompt_queue_item(
        &item.id,
        agent_id,
        position,
        &payload,
        &item.created_at.to_rfc3339(),
    );
    (item, snapshot)
}

/// Re-insert a prompt at the FRONT (position 0) of an agent's queue so a prompt deferred because
/// AGY's executor was still finishing the previous input keeps strict FIFO ordering ahead of any
/// later queued follow-ups. Persists updated queue positions to SQLite.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn push_front_queued_prompt(
    state: &AppState,
    agent_id: &str,
    prompt: String,
    source: String,
) -> (QueuedPromptItem, Vec<QueuedPromptItem>) {
    push_front_queued_prompt_with_command_id(state, agent_id, prompt, source, None)
}

pub(crate) fn push_front_queued_prompt_with_command_id(
    state: &AppState,
    agent_id: &str,
    prompt: String,
    source: String,
    command_id: Option<String>,
) -> (QueuedPromptItem, Vec<QueuedPromptItem>) {
    bind_prompt_queue_store(&state.store);
    hydrate_agent_queue_from_store_if_missing(&state.store, agent_id);
    let norm = normalize_prompt_for_dedup(&prompt);
    let clean_cmd_id = command_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let now = Utc::now();
    {
        let mut guard = prompt_queue_map().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(list) = guard.get_mut(agent_id) {
            if let Some(first) = list.first_mut() {
                let same_cmd = clean_cmd_id.is_some() && first.command_id == clean_cmd_id;
                let same_text = !norm.is_empty() && normalize_prompt_for_dedup(&first.prompt) == norm;
                if same_cmd || same_text {
                    if first.command_id.is_none() && clean_cmd_id.is_some() {
                        first.command_id = clean_cmd_id;
                    }
                    let first_clone = first.clone();
                    let snapshot = list.clone();
                    drop(guard);
                    persist_queue_positions_to_store(&state.store, agent_id, &snapshot);
                    return (first_clone, snapshot);
                }
            }
        }
    }
    let sender_entity_id = extract_sender_entity_id_from_prompt(&prompt);
    let item = QueuedPromptItem {
        id: format!("q_{}", uuid::Uuid::now_v7().simple()),
        agent_id: agent_id.to_string(),
        prompt,
        source,
        waiting_for_infra: None,
        command_id: clean_cmd_id,
        sender_entity_id,
        held_until: None,
        created_at: now,
    };
    let snapshot = {
        let mut guard = prompt_queue_map().lock().unwrap_or_else(|e| e.into_inner());
        let list = guard.entry(agent_id.to_string()).or_default();
        list.insert(0, item.clone());
        list.clone()
    };
    persist_queue_positions_to_store(&state.store, agent_id, &snapshot);
    (item, snapshot)
}

pub(crate) fn agent_prompt_dispatch_lock(agent_id: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock};
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() > 2048 {
        guard.retain(|_, lock| Arc::strong_count(lock) > 1);
    }
    guard
        .entry(agent_id.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PeerPromptForwardError {
    /// Peer unreachable, timed out, or returned 5xx/408/429 — safe to hold in `waiting_for_infra`.
    Transient(String),
    /// Peer explicitly rejected the prompt (`CommandAck { ok: false }` or permanent 4xx) —
    /// MUST NOT be re-queued into `waiting_for_infra` or it causes an infinite poison loop.
    Permanent(String),
}

fn is_explicit_transient_peer_error(lower: &str) -> bool {
    lower.contains(" post failed:")
        || lower.contains(" get failed:")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("deadline")
        || lower.contains("elapsed")
        || lower.contains("connection refused")
        || lower.contains("connection reset")
        || lower.contains("reset by peer")
        || lower.contains("broken pipe")
        || lower.contains("unreachable")
        || lower.contains("dns error")
        || lower.contains("error sending request")
        || lower.contains("closed before message completed")
        || lower.contains("channel closed")
        || lower.contains("unexpected eof")
        || lower.contains("http 5")
        || lower.contains("http 408")
        || lower.contains("http 429")
        || lower.contains("too many requests")
        || lower.contains("temporarily unavailable")
        || lower.contains("service unavailable")
        || lower.contains("bad gateway")
        || lower.contains("gateway timeout")
        || lower.contains("overloaded")
        || lower.contains("database is locked")
        || lower.contains("database is busy")
        || lower.contains("restarting")
}

fn classify_peer_proxy_error(err: &str) -> PeerPromptForwardError {
    let lower = err.to_ascii_lowercase();
    if is_explicit_transient_peer_error(&lower) {
        return PeerPromptForwardError::Transient(err.to_string());
    }
    let is_permanent_4xx = [
        "http 400",
        "http 401",
        "http 403",
        "http 404",
        "http 405",
        "http 409",
        "http 410",
        "http 413",
        "http 415",
        "http 422",
        "not found",
        "does not exist",
        "unauthorized",
        "forbidden",
        "invalid token",
        "bad request",
        "invalid request",
        "cannot be empty",
        "unprocessable",
        "payload too large",
        "permission denied",
        "access denied",
        "no paused /goal",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    if is_permanent_4xx {
        PeerPromptForwardError::Permanent(err.to_string())
    } else {
        PeerPromptForwardError::Transient(err.to_string())
    }
}

/// Bounded per-attempt timeout when forwarding a prompt to a remote peer VM.
/// Must stay strictly below the client's 10s `/api/v1/sync` timeout so an overloaded VM
/// falls back cleanly into the server-side `waiting_for_infra` queue instead of aborting
/// the client's sync request and dropping the whole UI into a reconnecting loop.
const PEER_PROMPT_FORWARD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Forward a prompt to a remote peer daemon idempotently via `POST /api/v1/sync` carrying the
/// client's `command_id` so retries across reconnects/timeouts can never double-queue or
/// double-send on the remote machine, and the remote machine records the exact prompt receipt.
async fn forward_prompt_to_peer_idempotent(
    state: &AppState,
    peer: &crate::peer_federation::PeerDaemon,
    agent_id: &str,
    req: &PromptAgentRequest,
    command_id: &str,
) -> Result<Value, PeerPromptForwardError> {
    let sync_req = metrodeck_protocol::SyncRequest {
        client_id: format!("peer-fwd-{}", state.instance_id),
        after_seq: i64::MAX,
        limit: 0,
        commands: vec![ClientCommand {
            command_id: command_id.to_string(),
            client_id: format!("peer-fwd-{}", state.instance_id),
            action: CommandAction::PromptAgent {
                agent_id: agent_id.to_string(),
                request: req.clone(),
            },
            queued_at: Utc::now(),
        }],
    };
    let sync_payload = serde_json::to_value(&sync_req).unwrap_or(Value::Null);
    match crate::peer_federation::proxy_peer_post_with_timeout(
        state,
        peer,
        "/api/v1/sync",
        Some(&sync_payload),
        PEER_PROMPT_FORWARD_TIMEOUT,
    )
    .await
    {
        Ok(res) => {
            if let Some(ack_val) = res
                .get("acks")
                .and_then(|v| v.as_array())
                .and_then(|arr| arr.first())
            {
                if let Ok(ack) = serde_json::from_value::<CommandAck>(ack_val.clone()) {
                    if ack.ok {
                        return Ok(ack.result.unwrap_or_else(|| json!({ "ok": true })));
                    }
                    let err_msg = ack
                        .error
                        .unwrap_or_else(|| "peer rejected prompt command".to_string());
                    // Only treat explicit overload/lock/downstream-peer failures inside a
                    // `CommandAck { ok: false }` as transient; genuine rejections stay Permanent
                    // so they are never trapped in an infinite `waiting_for_infra` poison loop.
                    if is_explicit_transient_peer_error(&err_msg.to_ascii_lowercase()) {
                        return Err(PeerPromptForwardError::Transient(err_msg));
                    }
                    return Err(PeerPromptForwardError::Permanent(err_msg));
                }
            }
            Ok(res)
        }
        Err(sync_err) => {
            // Backwards-compatible fallback only when talking to a legacy peer without `/api/v1/sync`.
            if sync_err.contains("404") || sync_err.contains("405") {
                let payload = serde_json::to_value(req).unwrap_or(Value::Null);
                let res = crate::peer_federation::proxy_peer_post_with_timeout(
                    state,
                    peer,
                    &format!("/api/v1/agents/{agent_id}/prompt"),
                    Some(&payload),
                    PEER_PROMPT_FORWARD_TIMEOUT,
                )
                .await
                .map_err(|e| classify_peer_proxy_error(&e))?;
                return Ok(res.get("result").cloned().unwrap_or(res));
            }
            Err(classify_peer_proxy_error(&sync_err))
        }
    }
}

/// Automatically drains queued prompts held for an Infra as soon as it transitions back to Healthy.
/// For remote peer agents, forwards ALL waiting items in FIFO order with their stored `command_id`
/// and only deletes each local SQLite copy AFTER the remote machine confirms receipt.
pub async fn drain_prompts_waiting_for_infra(state: &AppState, infra_id: &str) -> usize {
    bind_prompt_queue_store(&state.store);
    let candidates: Vec<(String, Vec<QueuedPromptItem>)> = {
        let guard = prompt_queue_map().lock().unwrap_or_else(|e| e.into_inner());
        guard
            .iter()
            .filter_map(|(aid, items)| {
                let waiting: Vec<QueuedPromptItem> = items
                    .iter()
                    .filter(|it| it.waiting_for_infra.as_deref() == Some(infra_id) && !it.is_held())
                    .cloned()
                    .collect();
                if waiting.is_empty() {
                    None
                } else {
                    Some((aid.clone(), waiting))
                }
            })
            .collect()
    };

    let mut drained = 0usize;
    for (aid, waiting_items) in candidates {
        let is_local_agent = state.store.get_agent_session(&aid).is_ok();
        if !is_local_agent {
            let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(state, &aid).await
            else {
                continue;
            };
            // Deliver every queued item for this remote peer in strict FIFO order,
            // confirming receipt via idempotent `command_id` BEFORE removing the local copy.
            for item in waiting_items {
                let cmd_id = item
                    .command_id
                    .clone()
                    .unwrap_or_else(|| format!("drain_{}", item.id));
                let req = PromptAgentRequest {
                    prompt: item.prompt.clone(),
                    source: Some(format!("{}:infra_reconnected", item.source)),
                    metadata: Default::default(),
                };
                match forward_prompt_to_peer_idempotent(state, &peer, &aid, &req, &cmd_id).await {
                    Ok(_) => {
                        if let Some((_, remaining)) = take_queued_prompt_by_id(state, &aid, &item.id)
                        {
                            let _ = emit_queue_updated(state, &aid, None, &remaining);
                        }
                        drained += 1;
                    }
                    Err(PeerPromptForwardError::Transient(e)) => {
                        tracing::warn!(
                            agent_id = %aid,
                            infra_id = %infra_id,
                            queue_id = %item.id,
                            error = %e,
                            "remote peer transiently failed to confirm queued prompt during reconnect drain; keeping local copy in FIFO order"
                        );
                        break;
                    }
                    Err(PeerPromptForwardError::Permanent(e)) => {
                        tracing::error!(
                            agent_id = %aid,
                            infra_id = %infra_id,
                            queue_id = %item.id,
                            error = %e,
                            "remote peer permanently rejected queued prompt during reconnect drain; evicting item to prevent poison loop"
                        );
                        if let Some((_, remaining)) = take_queued_prompt_by_id(state, &aid, &item.id)
                        {
                            let _ = emit_queue_updated(state, &aid, None, &remaining);
                        }
                        let _ = state.store.append_event(
                            "agent.output",
                            Some(aid.clone()),
                            None,
                            json!({
                                "agent_id": aid,
                                "output": format!("Remote peer rejected queued prompt: {e}"),
                                "ok": false,
                                "mode": "federated",
                                "queue_id": item.id,
                            }),
                        );
                        continue;
                    }
                }
            }
            continue;
        }

        // Local agent waiting on an external infra: clear `waiting_for_infra` in place to preserve
        // strict FIFO order `[Q1, Q2]` (never pop Q1 and re-push it behind Q2), persist, and kick
        // `dispatch_next_queued_prompt` cleanly when the agent is ready.
        let updated_snapshot = {
            let mut guard = prompt_queue_map().lock().unwrap_or_else(|e| e.into_inner());
            if let Some(items) = guard.get_mut(&aid) {
                for it in items.iter_mut() {
                    if it.waiting_for_infra.as_deref() == Some(infra_id) {
                        it.waiting_for_infra = None;
                    }
                }
                Some(items.clone())
            } else {
                None
            }
        };
        if let Some(items) = updated_snapshot {
            persist_queue_positions_to_store(&state.store, &aid, &items);
            let spec_opt = state.store.get_agent_session(&aid).ok();
            let pid = spec_opt.as_ref().and_then(|s| s.project_id.clone());
            let _ = emit_queue_updated(state, &aid, pid, &items);
            if let Some(spec) = spec_opt {
                if state.config.enable_local_agent_exec {
                    let ready_now = if spec.status == EntityStatus::WaitingOnSubagents {
                        !is_turn_watcher_active(&aid)
                            && is_waiting_on_subagents_parent_turn_ready(state, &spec)
                                .await
                                .0
                    } else if spec.status == EntityStatus::NeedsInput {
                        !is_turn_watcher_active(&aid)
                            && is_needs_input_agent_ready_for_queue_drain(state, &spec).await
                    } else {
                        !spec.status.is_busy()
                    };
                    if ready_now && dispatch_next_queued_prompt(state, &spec) {
                        drained += 1;
                    } else if !is_turn_watcher_active(&aid) {
                        spawn_orphan_queue_drain_watcher(state.clone(), aid.clone());
                    }
                }
            }
        }
    }
    drained
}

/// Pop the next runnable queued prompt from RAM while keeping its SQLite row alive at
/// position `-1` until delivery to tmux/ACP actually succeeds (prevents silent loss if the
/// daemon restarts mid-delivery).
fn pop_next_runnable_queued_prompt_deferred_ack(
    state: &AppState,
    agent_id: &str,
) -> Option<(QueuedPromptItem, Vec<QueuedPromptItem>)> {
    bind_prompt_queue_store(&state.store);
    hydrate_agent_queue_from_store_if_missing(&state.store, agent_id);
    let (next, remaining) = {
        let mut guard = prompt_queue_map().lock().unwrap_or_else(|e| e.into_inner());
        let list = guard.get_mut(agent_id)?;
        let pos = list.iter().position(|it| it.is_runnable())?;
        let next = list.remove(pos);
        let remaining = list.clone();
        (next, remaining)
    };
    let payload = serde_json::to_value(&next).unwrap_or(Value::Null);
    let _ = state.store.upsert_agent_prompt_queue_item(
        &next.id,
        agent_id,
        -1,
        &payload,
        &next.created_at.to_rfc3339(),
    );
    persist_queue_positions_to_store(&state.store, agent_id, &remaining);
    Some((next, remaining))
}

fn pop_next_runnable_queued_prompt(
    state: &AppState,
    agent_id: &str,
) -> Option<(QueuedPromptItem, Vec<QueuedPromptItem>)> {
    bind_prompt_queue_store(&state.store);
    hydrate_agent_queue_from_store_if_missing(&state.store, agent_id);
    let (next, remaining) = {
        let mut guard = prompt_queue_map().lock().unwrap_or_else(|e| e.into_inner());
        let list = guard.get_mut(agent_id)?;
        let pos = list.iter().position(|it| it.is_runnable())?;
        let next = list.remove(pos);
        let remaining = list.clone();
        (next, remaining)
    };
    let _ = state.store.delete_agent_prompt_queue_item(&next.id);
    persist_queue_positions_to_store(&state.store, agent_id, &remaining);
    Some((next, remaining))
}

/// Take the next runnable queued prompt for `spec` and start a turn for it.
///
/// Returns `false` when there was nothing runnable to take, or when another turn held the claim.
///
/// The claim is taken *before* the pop and handed to the spawned turn, because popping is
/// destructive: losing the race afterwards would leave the prompt removed from the queue with
/// nothing running it, which is the disappearing-message failure this whole area exists to fix —
/// only worse, because the queue would look correctly empty.
pub(crate) fn dispatch_next_queued_prompt(state: &AppState, spec: &AgentSessionSpec) -> bool {
    let dispatch_lock = agent_prompt_dispatch_lock(&spec.entity_id);
    let Ok(_dispatch_guard) = dispatch_lock.try_lock() else {
        return false;
    };
    let Some(turn_claim) = ActiveWatcherGuard::try_enter_exclusive(&spec.entity_id) else {
        return false;
    };
    let Some((next_item, remaining)) =
        pop_next_runnable_queued_prompt_deferred_ack(state, &spec.entity_id)
    else {
        return false;
    };
    let _ = emit_queue_updated(state, &spec.entity_id, spec.project_id.clone(), &remaining);
    record_recent_dispatched_prompt(&spec.entity_id, &next_item.prompt);
    let _ = state
        .store
        .update_agent_session_status(&spec.entity_id, EntityStatus::Working);
    let _ = state
        .store
        .update_entity_status(&spec.entity_id, EntityStatus::Working);
    let _ = state.store.append_event(
        "agent.status_changed",
        Some(spec.entity_id.clone()),
        spec.project_id.clone(),
        json!({ "agent_id": spec.entity_id, "status": EntityStatus::Working }),
    );
    let ev_seq = state
        .store
        .append_event(
            "agent.prompted",
            Some(spec.entity_id.clone()),
            spec.project_id.clone(),
            json!({
                "agent_id": spec.entity_id,
                "sandbox_id": spec.sandbox_id,
                "prompt": next_item.prompt,
                "source": next_item.source,
                "forwarded_to_lockai": false,
                "local_exec_spawned": true,
                "dequeued_id": next_item.id,
            }),
        )
        .ok()
        .map(|ev| ev.seq);
    maybe_record_prompt_receipt(
        state,
        &spec.entity_id,
        next_item.command_id.as_deref(),
        &next_item.prompt,
        ev_seq,
    );
    let state_bg = state.clone();
    let aid_bg = spec.entity_id.clone();
    let next_prompt = next_item.prompt;
    let next_cmd_id = next_item.command_id;
    let inflight_id = next_item.id;
    let sender_id = next_item.sender_entity_id;
    tokio::spawn(async move {
        // Held for the whole turn, so no other driver can claim this agent until it finishes.
        // `run_unified_agent_turn` takes its own guard on top; the count simply reads 2 for the
        // duration and unwinds to 0 when both drop.
        let _turn_claim = turn_claim;
        run_unified_agent_turn_with_checkpoint(
            state_bg,
            aid_bg,
            next_prompt,
            next_cmd_id,
            ev_seq,
            Some(inflight_id),
            sender_id,
        )
        .await;
    });
    true
}

fn take_queued_prompt_by_id(
    state: &AppState,
    agent_id: &str,
    queue_id: &str,
) -> Option<(QueuedPromptItem, Vec<QueuedPromptItem>)> {
    bind_prompt_queue_store(&state.store);
    hydrate_agent_queue_from_store_if_missing(&state.store, agent_id);
    let (taken, remaining) = {
        let mut guard = prompt_queue_map().lock().unwrap_or_else(|e| e.into_inner());
        let list = guard.get_mut(agent_id)?;
        let pos = list.iter().position(|item| item.id == queue_id)?;
        let taken = list.remove(pos);
        let remaining = list.clone();
        (taken, remaining)
    };
    let _ = state.store.delete_agent_prompt_queue_item(&taken.id);
    persist_queue_positions_to_store(&state.store, agent_id, &remaining);
    Some((taken, remaining))
}

fn emit_queue_updated(
    state: &AppState,
    agent_id: &str,
    project_id: Option<String>,
    items: &[QueuedPromptItem],
) -> i64 {
    state
        .store
        .append_event(
            "agent.queue_updated",
            Some(agent_id.to_string()),
            project_id,
            json!({
                "agent_id": agent_id,
                "items": items,
                "count": items.len(),
            }),
        )
        .map(|ev| ev.seq)
        .unwrap_or(0)
}

/// Edit the prompt text of a queued prompt in-memory and in SQLite, emitting `agent.queue_updated`.
pub fn update_queued_prompt(
    state: &AppState,
    agent_id: &str,
    queue_id: &str,
    new_prompt: String,
) -> Result<(QueuedPromptItem, Vec<QueuedPromptItem>, i64), String> {
    let trimmed = new_prompt.trim().to_string();
    if trimmed.is_empty() {
        return Err("queued prompt text cannot be empty".into());
    }
    bind_prompt_queue_store(&state.store);
    hydrate_agent_queue_from_store_if_missing(&state.store, agent_id);
    let project_id = state
        .store
        .get_agent_session(agent_id)
        .ok()
        .and_then(|s| s.project_id);

    let (updated, pos, snapshot) = {
        let mut guard = prompt_queue_map().lock().unwrap_or_else(|e| e.into_inner());
        let Some(list) = guard.get_mut(agent_id) else {
            return Err(format!("queued prompt '{queue_id}' not found"));
        };
        let Some(pos) = list.iter().position(|item| item.id == queue_id) else {
            return Err(format!("queued prompt '{queue_id}' not found"));
        };
        list[pos].prompt = trimmed;
        // Saving is the end of the edit, so the prompt goes straight back into the running order.
        list[pos].held_until = None;
        (list[pos].clone(), pos as i64, list.clone())
    };

    let payload = serde_json::to_value(&updated).unwrap_or(Value::Null);
    let _ = state.store.upsert_agent_prompt_queue_item(
        &updated.id,
        agent_id,
        pos,
        &payload,
        &updated.created_at.to_rfc3339(),
    );
    let seq = emit_queue_updated(state, agent_id, project_id, &snapshot);
    Ok((updated, snapshot, seq))
}

/// Take a queued prompt out of the running order while it is edited, or put it back.
///
/// It keeps its place in the list; dispatch steps over it, so later prompts go ahead. Calling
/// again with `hold: true` renews the lease. Once released or expired, the queue supervisor picks
/// it up on its next pass.
pub fn hold_queued_prompt(
    state: &AppState,
    agent_id: &str,
    queue_id: &str,
    hold: bool,
) -> Result<(QueuedPromptItem, Vec<QueuedPromptItem>, i64), String> {
    bind_prompt_queue_store(&state.store);
    hydrate_agent_queue_from_store_if_missing(&state.store, agent_id);
    let project_id = state
        .store
        .get_agent_session(agent_id)
        .ok()
        .and_then(|s| s.project_id);
    let (item, pos, snapshot) = {
        let mut guard = prompt_queue_map().lock().unwrap_or_else(|e| e.into_inner());
        let found = guard.get_mut(agent_id).and_then(|list| {
            let pos = list.iter().position(|item| item.id == queue_id)?;
            list[pos].held_until =
                hold.then(|| Utc::now() + chrono::Duration::seconds(QUEUED_PROMPT_HOLD_SECS));
            Some((list[pos].clone(), pos as i64, list.clone()))
        });
        found.ok_or_else(|| format!("queued prompt '{queue_id}' not found"))?
    };
    let payload = serde_json::to_value(&item).unwrap_or(Value::Null);
    let _ = state.store.upsert_agent_prompt_queue_item(
        &item.id,
        agent_id,
        pos,
        &payload,
        &item.created_at.to_rfc3339(),
    );
    let seq = emit_queue_updated(state, agent_id, project_id, &snapshot);
    Ok((item, snapshot, seq))
}

/// Remove a queued prompt before it runs.
pub fn remove_queued_prompt(
    state: &AppState,
    agent_id: &str,
    queue_id: &str,
) -> Result<(Vec<QueuedPromptItem>, i64), String> {
    let project_id = state
        .store
        .get_agent_session(agent_id)
        .ok()
        .and_then(|s| s.project_id);
    let Some((_, remaining)) = take_queued_prompt_by_id(state, agent_id, queue_id) else {
        return Err(format!("queued prompt '{queue_id}' not found"));
    };
    let seq = emit_queue_updated(state, agent_id, project_id, &remaining);
    Ok((remaining, seq))
}

/// Quick-send a queued prompt immediately: removes the item from the queue and dispatches it
/// right away. For busy ACP sessions, steers directly into the active turn without interrupting
/// (falling back to interrupt only if the backend rejects mid-turn steering). For busy tmux
/// sessions, interrupts the in-flight turn first.
/// Deliver one queued prompt immediately (the queue's "Send now").
///
/// Delivery runs on its own task. Delivering can take a while (it interrupts the agent's running
/// turn first), and an HTTP handler's future is dropped when the caller disconnects, e.g. a peer
/// daemon proxying this request gives up after its timeout. Dropped between taking the item off
/// the queue and prompting the agent, the message was gone: neither queued nor delivered. On its
/// own task it always finishes, and if delivery fails the item goes back to the front of the
/// queue so nothing is lost.
pub async fn send_queued_prompt_now(
    state: &AppState,
    agent_id: &str,
    queue_id: &str,
) -> Result<(QueuedPromptItem, Vec<QueuedPromptItem>, i64), String> {
    let state = state.clone();
    let agent_id = agent_id.to_string();
    let queue_id = queue_id.to_string();
    tokio::spawn(async move { deliver_queued_prompt_now(&state, &agent_id, &queue_id).await })
        .await
        .map_err(|e| format!("send-now task failed: {e}"))?
}

async fn deliver_queued_prompt_now(
    state: &AppState,
    agent_id: &str,
    queue_id: &str,
) -> Result<(QueuedPromptItem, Vec<QueuedPromptItem>, i64), String> {
    let project_id = state
        .store
        .get_agent_session(agent_id)
        .ok()
        .and_then(|s| s.project_id);
    let Some((item, remaining)) = take_queued_prompt_by_id(state, agent_id, queue_id) else {
        return Err(format!("queued prompt '{queue_id}' not found"));
    };
    let _ = emit_queue_updated(state, agent_id, project_id.clone(), &remaining);

    let mut meta = BTreeMap::new();
    meta.insert("immediate".into(), "true".into());
    meta.insert("from_queue_id".into(), item.id.clone());

    let delivered = prompt_agent_with_command_id(
        state,
        agent_id,
        PromptAgentRequest {
            prompt: item.prompt.clone(),
            source: Some(item.source.clone()),
            metadata: meta,
        },
        item.command_id.clone(),
    )
    .await;

    match delivered {
        Ok((_, seq)) => Ok((item, remaining, seq)),
        Err(e) => {
            // Not delivered: put it back where "Send now" took it from (the front), so the
            // message is still there to retry instead of silently disappearing.
            let (_, restored) = push_front_queued_prompt_with_command_id(
                state,
                agent_id,
                item.prompt.clone(),
                item.source.clone(),
                item.command_id.clone(),
            );
            let _ = emit_queue_updated(state, agent_id, project_id, &restored);
            Err(format!("{e} (the message is back in the queue)"))
        }
    }
}

/// Persist and activate an autonomous `/goal` loop on an agent session.
pub async fn set_agent_goal(
    state: &AppState,
    agent_id: &str,
    objective: String,
    criteria: Option<String>,
    max_iterations: Option<u32>,
) -> Result<(AgentGoalState, i64), String> {
    let trimmed_obj = objective.trim().to_string();
    if trimmed_obj.is_empty() {
        return Err("goal objective cannot be empty".into());
    }
    let mut spec = state
        .store
        .get_agent_session(agent_id)
        .map_err(|e| e.to_string())?;
    let now = Utc::now();
    let goal = AgentGoalState {
        id: format!("goal_{}", Uuid::now_v7().simple()),
        objective: trimmed_obj,
        criteria: criteria
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        status: AgentGoalStatus::Active,
        iteration: 1,
        max_iterations: max_iterations.unwrap_or(25).clamp(1, 200),
        delay_secs: 3,
        started_at: now,
        updated_at: now,
        last_summary: None,
    };
    spec.active_goal = Some(goal.clone());
    spec.updated_at = now;
    state
        .store
        .upsert_agent_session(spec.clone())
        .map_err(|e| e.to_string())?;

    let ev = state
        .store
        .append_event(
            "agent.goal_updated",
            Some(agent_id.to_string()),
            spec.project_id.clone(),
            json!({
                "agent_id": agent_id,
                "goal": goal,
            }),
        )
        .map_err(|e| e.to_string())?;

    Ok((goal, ev.seq))
}

/// Pause, cancel, or transition the active `/goal` on an agent session.
pub fn stop_agent_goal(
    state: &AppState,
    agent_id: &str,
    status: AgentGoalStatus,
) -> Result<(Option<AgentGoalState>, i64), String> {
    let mut spec = state
        .store
        .get_agent_session(agent_id)
        .map_err(|e| e.to_string())?;
    let now = Utc::now();
    let updated_goal = if let Some(mut goal) = spec.active_goal.take() {
        goal.status = status;
        goal.updated_at = now;
        spec.active_goal = Some(goal.clone());
        Some(goal)
    } else {
        None
    };
    spec.updated_at = now;
    state
        .store
        .upsert_agent_session(spec.clone())
        .map_err(|e| e.to_string())?;

    let ev = state
        .store
        .append_event(
            "agent.goal_updated",
            Some(agent_id.to_string()),
            spec.project_id.clone(),
            json!({
                "agent_id": agent_id,
                "goal": updated_goal,
                "status": status,
            }),
        )
        .map_err(|e| e.to_string())?;

    Ok((updated_goal, ev.seq))
}

fn wrap_goal_prompt(objective: &str, criteria: Option<&str>) -> String {
    let criteria_line = criteria
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|c| format!("\nCompletion criteria: {c}"))
        .unwrap_or_default();
    format!(
        "[Autonomous /goal mode activated]\n\
         Objective: {objective}{criteria_line}\n\n\
         Work thoroughly until every deliverable is implemented and verified with real evidence (builds, tests, outputs). Do not stop early.\n\
         - When genuinely verified complete, include the exact marker `<!-- GOAL_COMPLETE -->` in your final response.\n\
         - If stopping or unable to complete, explain why and include `<!-- GOAL_CANCELLED -->`."
    )
}

fn build_goal_continuation_prompt(goal: &AgentGoalState) -> String {
    let criteria_hint = goal
        .criteria
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|c| format!(" Completion criteria: {c}."))
        .unwrap_or_default();
    format!(
        "Continue working toward your active /goal (iteration {}/{}): {}.{criteria_hint} Verify every deliverable with real evidence; include <!-- GOAL_COMPLETE --> once everything is verified complete.",
        goal.iteration, goal.max_iterations, goal.objective
    )
}

fn detect_goal_marker(text: &str) -> Option<AgentGoalStatus> {
    // Filter out lines that are echoes of our own /goal instruction prompt so we never
    // prematurely complete on our own instructions.
    let filtered: String = text
        .lines()
        .filter(|line| {
            let l = line.to_ascii_lowercase();
            !l.contains("include the exact marker")
                && !l.contains("once everything is verified complete")
                && !l.contains("explain why and include")
                && !l.contains("[autonomous /goal mode activated]")
                && !l.contains("continue working toward your active /goal")
        })
        .collect::<Vec<_>>()
        .join("\n");

    if filtered.contains("<!-- GOAL_COMPLETE -->") {
        return Some(AgentGoalStatus::Completed);
    }
    if filtered.contains("<!-- GOAL_CANCELLED -->") {
        return Some(AgentGoalStatus::Cancelled);
    }
    None
}

fn summarize_goal_turn(delta: &str) -> Option<String> {
    let cleaned = delta
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .rev()
        .take(3)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join(" ");
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.len() > 240 {
        let mut end = 240;
        while !trimmed.is_char_boundary(end) && end > 0 {
            end -= 1;
        }
        Some(format!("{}…", &trimmed[..end]))
    } else {
        Some(trimmed.to_string())
    }
}

/// Send a prompt to a running agent shell and durably record it in the event log.
///
/// If the agent is already working on a local unified turn (and `metadata.immediate` is not true),
/// the prompt is cleanly placed in the agent's managed prompt queue so it appears in the Queue Tray,
/// can be edited/cancelled/quick-sent, and automatically drains when the current turn finishes.
/// When `metadata.immediate == true` while working, interrupts the current turn first and dispatches
/// right away.
pub async fn prompt_agent(
    state: &AppState,
    agent_id: &str,
    req: PromptAgentRequest,
) -> Result<(Value, i64), String> {
    prompt_agent_with_command_id(state, agent_id, req, None).await
}

pub async fn prompt_agent_with_command_id(
    state: &AppState,
    agent_id: &str,
    mut req: PromptAgentRequest,
    command_id: Option<String>,
) -> Result<(Value, i64), String> {
    if state.store.get_agent_session(agent_id).is_err() {
        if let Some(peer) =
            crate::peer_federation::resolve_remote_agent_peer(state, agent_id).await
        {
            let effective_cmd_id = command_id
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("fwd_{}", uuid::Uuid::now_v7().simple()));
            match forward_prompt_to_peer_idempotent(state, &peer, agent_id, &req, &effective_cmd_id)
                .await
            {
                Ok(res) => {
                    let seq = state.store.latest_seq().unwrap_or(0);
                    return Ok((res, seq));
                }
                Err(PeerPromptForwardError::Permanent(peer_err)) => {
                    tracing::warn!(
                        agent_id = %agent_id,
                        infra_id = %peer.infra_id,
                        error = %peer_err,
                        "remote peer permanently rejected prompt; returning error without queueing into waiting_for_infra"
                    );
                    return Err(peer_err);
                }
                Err(PeerPromptForwardError::Transient(peer_err)) => {
                    // Peer daemon temporarily unreachable: persist locally with the exact
                    // `command_id` so reconnect drain delivers it idempotently once and only
                    // removes the local copy after the remote machine confirms receipt.
                    let source = req.source.clone().unwrap_or_else(|| "api".into());
                    let (queued_item, items) = push_queued_prompt_with_command_id(
                        state,
                        agent_id,
                        req.prompt.clone(),
                        source,
                        Some(peer.infra_id.clone()),
                        Some(effective_cmd_id),
                    );
                    let seq = emit_queue_updated(state, agent_id, None, &items);
                    return Ok((
                        json!({
                            "agent_id": agent_id,
                            "queued": true,
                            "waiting_for_infra": peer.infra_id,
                            "infra_name": peer.infra_name,
                            "queue_item": queued_item,
                            "items": items,
                            "count": items.len(),
                            "queue_length": items.len(),
                            "reason": peer_err,
                        }),
                        seq,
                    ));
                }
            }
        }
    }

    // Serialize local prompt dispatch checks + status/watcher transitions per agent so rapid
    // back-to-back sends (or `/api/v1/sync` outbox batches) cannot race past `spec.status == Idle`
    // and spawn two concurrent `run_unified_agent_turn` tasks against the same tmux session.
    let _dispatch_lock = agent_prompt_dispatch_lock(agent_id);
    let _dispatch_guard = _dispatch_lock.lock().await;

    let mut spec = state
        .store
        .get_agent_session(agent_id)
        .map_err(|e| e.to_string())?;

    // Intercept `/goal` commands before busy queueing so users can always stop/pause/resume/start goals.
    let trimmed_incoming = req.prompt.trim();
    if let Some(rest) = trimmed_incoming
        .strip_prefix("/goal")
        .filter(|r| r.is_empty() || r.starts_with(char::is_whitespace))
    {
        let arg = rest.trim();
        let arg_lower = arg.to_ascii_lowercase();
        if arg_lower == "stop" || arg_lower == "cancel" {
            let (goal, seq) = stop_agent_goal(state, agent_id, AgentGoalStatus::Cancelled)?;
            return Ok((
                json!({
                    "agent_id": agent_id,
                    "goal_command": "cancelled",
                    "goal": goal,
                }),
                seq,
            ));
        } else if arg_lower == "pause" {
            let (goal, seq) = stop_agent_goal(state, agent_id, AgentGoalStatus::Paused)?;
            return Ok((
                json!({
                    "agent_id": agent_id,
                    "goal_command": "paused",
                    "goal": goal,
                }),
                seq,
            ));
        } else if arg_lower == "resume" {
            let Some(mut goal) = spec.active_goal.clone() else {
                return Err("No paused /goal exists on this agent session to resume.".into());
            };
            goal.status = AgentGoalStatus::Active;
            goal.updated_at = Utc::now();
            spec.active_goal = Some(goal.clone());
            spec.updated_at = Utc::now();
            state
                .store
                .upsert_agent_session(spec.clone())
                .map_err(|e| e.to_string())?;
            let _ = state.store.append_event(
                "agent.goal_updated",
                Some(agent_id.to_string()),
                spec.project_id.clone(),
                json!({ "agent_id": agent_id, "goal": goal }),
            );
            req.prompt = build_goal_continuation_prompt(&goal);
            req.metadata.insert("goal_id".into(), goal.id.clone());
        } else if !arg.is_empty() {
            let (goal, _seq) =
                set_agent_goal(state, agent_id, arg.to_string(), None, None).await?;
            spec.active_goal = Some(goal.clone());
            req.prompt = wrap_goal_prompt(&goal.objective, goal.criteria.as_deref());
            req.metadata.insert("goal_id".into(), goal.id.clone());
        }
    }

    let delivery_mode_meta = req
        .metadata
        .get("delivery_mode")
        .map(|s| s.trim().to_ascii_lowercase());
    let immediate = req
        .metadata
        .get("immediate")
        .map(|v| v == "true" || v == "1")
        .unwrap_or(false)
        || delivery_mode_meta.as_deref() == Some("steer");
    let explicit_queue_mode = delivery_mode_meta.as_deref() == Some("queue");
    let source = req.source.clone().unwrap_or_else(|| "api".into());

    let mut forwarded = false;
    if let (Ok(host), Some(sess_id)) = (
        state.store.get_host(&spec.host_id),
        spec.lockai_session_id.as_deref(),
    ) {
        if state
            .hosts
            .lockai()
            .send_session_input_with_token(
                &host.lockai_endpoint,
                &spec.sandbox_id,
                sess_id,
                &req.prompt,
                host.resolved_api_token(),
            )
            .await
            .is_ok()
        {
            forwarded = true;
        }
    }

    // Disconnected-Infra Guard on Prompts: if this session's remote Infra is currently offline,
    // hold the prompt safely in the server-managed queue (zero drops, zero cross-app race) and
    // auto-drain FIFO when the Infra reconnects!
    if let Some(ref infra_id) = spec.infra_id {
        if infra_id != "local-pc" {
            if let Ok(infra) = state.store.get_managed_infra(infra_id) {
                if infra.mode != metrodeck_protocol::ManagedInfraMode::LocalHosted
                    && !crate::infra_registry::is_self_machine_infra(state, &infra)
                    && infra.health == metrodeck_protocol::HealthState::Offline
                {
                    let trimmed = req.prompt.trim();
                    let (item, items) = push_queued_prompt_with_command_id(
                        state,
                        agent_id,
                        trimmed.to_string(),
                        source,
                        Some(infra.id.clone()),
                        command_id.clone(),
                    );
                    let seq = emit_queue_updated(state, agent_id, spec.project_id.clone(), &items);
                    return Ok((
                        json!({
                            "agent_id": agent_id,
                            "queued": true,
                            "waiting_for_infra": infra.id,
                            "infra_name": infra.name,
                            "reason": format!("Infra '{}' is disconnected — prompt queued safely and will send automatically on reconnect.", infra.name),
                            "queue_item": item,
                            "items": items,
                            "count": items.len(),
                        }),
                        seq,
                    ));
                }
            }
        }
    }

    // `WaitingOnSubagents` means the parent turn has finished and only background subagents or
    // detached shells remain running. Unlike `Working`, the CLI is sitting at its input prompt
    // (tmux) or has no active parent turn (ACP), so it CAN answer incoming user and inter-agent
    // messages immediately without cancelling its background subagents — UNLESS a live turn
    // watcher is still running or the live tmux pane / ACP handle shows the parent turn woke up.
    let watcher_active = is_turn_watcher_active(agent_id);
    let mut is_busy = spec.status.is_busy() || watcher_active;
    let mut live_needs_input = spec.status == EntityStatus::NeedsInput;
    if !forwarded
        && state.config.enable_local_agent_exec
        && spec.status == EntityStatus::WaitingOnSubagents
        && !watcher_active
    {
        let (ready, needs_input) =
            is_waiting_on_subagents_parent_turn_ready(state, &spec).await;
        if needs_input {
            live_needs_input = true;
            is_busy = false;
        } else if ready {
            is_busy = false;
        }
    }
    // In explicit `queue` mode (e.g. inter-agent `send_message(..., mode="queue")`), wait only
    // when an actual live blocking terminal/ACP modal permission dialog is open — NOT when
    // `NeedsInput` is merely from an async MetroDeck `ask_user` / Inbox question card while the
    // CLI sits cleanly at its normal input prompt. Still never jump ahead of already-queued items.
    let live_blocking_dialog = if !forwarded
        && state.config.enable_local_agent_exec
        && live_needs_input
        && explicit_queue_mode
    {
        has_blocking_interactive_prompt(state, &spec).await
    } else {
        live_needs_input
    };
    let hold_for_input_dialog = explicit_queue_mode && live_blocking_dialog;
    let queued_snapshot = list_queued_prompts(agent_id);
    let has_pending_queue = if explicit_queue_mode {
        queued_snapshot.iter().any(|q| !q.is_held())
    } else {
        queued_snapshot
            .iter()
            .any(|q| q.is_runnable())
    };
    let mut should_queue = is_busy || hold_for_input_dialog || has_pending_queue;
    if !forwarded && state.config.enable_local_agent_exec && should_queue && !immediate {
        let trimmed = req.prompt.trim();
        // If this exact prompt was JUST dispatched to this agent within the last 8s
        // (e.g. concurrent retry or double-tap right as status flipped Idle -> Working),
        // deduplicate instead of stranding a duplicate copy in the queue!
        if was_recently_dispatched_prompt(agent_id, trimmed, DUPLICATE_PROMPT_WINDOW_SECS) {
            let items = list_queued_prompts(agent_id);
            let seq = state.store.latest_seq().unwrap_or(0);
            return Ok((
                json!({
                    "agent_id": agent_id,
                    "queued": false,
                    "deduplicated": true,
                    "delivery_mode": "queue",
                    "prompt": trimmed,
                    "items": items,
                    "count": items.len(),
                }),
                seq,
            ));
        }
        // If no live turn watcher is running (e.g. after daemon restart or tmux status promotion),
        // verify whether the agent is actually idle so prompts never deadlock in the queue.
        // Never override `NeedsInput`, jump ahead of already-queued items, or override a freshly
        // started turn (`settled_secs < 5`) before its TUI/JSONL has had time to show activity.
        if is_busy && !hold_for_input_dialog && !has_pending_queue && !is_turn_watcher_active(agent_id) {
            let settled_secs = Utc::now()
                .signed_duration_since(spec.updated_at)
                .num_seconds();
            if spec.transport == metrodeck_protocol::AgentTransport::Acp {
                // ACP agents have no pane to scrape: `AcpManager` is the only source of truth,
                // and it keeps an idle child alive between turns, so trust its live status.
                //
                // Live state lags the store by the moment between a prompt flipping the session
                // to `Working` and the spawned turn actually starting, so only trust an "idle"
                // reading once that window has passed — otherwise two turns race onto one child.
                let acp_busy = state
                    .acp
                    .live_meta(agent_id)
                    .await
                    .and_then(|s| s.status)
                    .map(|st| matches!(st, EntityStatus::Working | EntityStatus::NeedsInput))
                    .unwrap_or(false);
                if !acp_busy && settled_secs >= 5 {
                    is_busy = false;
                }
            } else if settled_secs >= 5 {
                let jsonl_busy = crate::transcript::runtime_jsonl_turn_state_async(state, &spec)
                    .await
                    .is_some_and(|ct| ct.awaiting_tool_result && ct.mtime_age_ms < 25_000);
                if !jsonl_busy {
                    let sess_name =
                        crate::tmux::tmux_session_name(agent_id, spec.clawtree_session.as_deref());
                    if let Ok(pane) = crate::tmux::capture_pane_plain_for(
                        &sess_name,
                        spec.execution_target,
                        spec.execution_distro.as_deref(),
                    )
                    .await
                    {
                        if pane_looks_idle_prompt(&pane) && !pane_looks_busy(&pane) {
                            is_busy = false;
                        }
                    }
                }
            }
        }
        should_queue = is_busy || hold_for_input_dialog || has_pending_queue;
    }
    if !forwarded && state.config.enable_local_agent_exec && should_queue && !immediate {
        let trimmed = req.prompt.trim();
        let queue_reason = if hold_for_input_dialog {
            "waiting_for_input"
        } else if !is_busy && has_pending_queue {
            "queued_behind_pending"
        } else {
            "agent_busy"
        };
        let (item, items) = push_queued_prompt_with_command_id(
            state,
            agent_id,
            trimmed.to_string(),
            source,
            None,
            command_id.clone(),
        );
        let seq = emit_queue_updated(state, agent_id, spec.project_id.clone(), &items);
        // Ensure a watcher exists to auto-drain this queue once the live tmux turn finishes.
        if !is_turn_watcher_active(agent_id) {
            spawn_orphan_queue_drain_watcher(state.clone(), agent_id.to_string());
        }
        return Ok((
            json!({
                "agent_id": agent_id,
                "queued": true,
                "delivery_mode": "queue",
                "queue_reason": queue_reason,
                "queue_item": item,
                "items": items,
                "count": items.len(),
            }),
            seq,
        ));
    }

    // If sending immediately (e.g. "Send now" on an optimistic queue item before SSE replaced its ID),
    // strip any matching recently-queued copy so the same prompt isn't sent now AND left in the queue.
    // Skip when `from_queue_id` is set because `deliver_queued_prompt_now` already removed the exact
    // queue item by ID (stripping again would delete a second legitimate identical queued prompt).
    if immediate && !req.metadata.contains_key("from_queue_id") {
        if let Some(remaining) =
            remove_matching_recent_queued_prompt(state, agent_id, req.prompt.trim(), 30)
        {
            let _ = emit_queue_updated(state, agent_id, spec.project_id.clone(), &remaining);
        }
    }

    let force_interrupt = req
        .metadata
        .get("force_interrupt")
        .map(|v| v == "true" || v == "1")
        .unwrap_or(false);

    // For busy ACP sessions, steer/push immediate prompts directly into the running ACP turn
    // WITHOUT cancelling/interrupting it first (`agy acp` concurrent `session/prompt`, Claude
    // `stream-json` mid-turn user frame, Codex `turn/steer`). Only fall back to `cancel_turn`
    // when `force_interrupt` is explicitly set or the backend rejects mid-turn steering (e.g.
    // blocked on a permission prompt or a strict ACP v1 adapter).
    if !forwarded
        && state.config.enable_local_agent_exec
        && is_busy
        && immediate
        && !force_interrupt
        && spec.transport == metrodeck_protocol::AgentTransport::Acp
    {
        match state
            .acp
            .steer_active_turn(state, agent_id, &req.prompt, command_id.as_deref())
            .await
        {
            Ok(crate::acp::AcpMidTurnSteerOutcome::InjectedIntoActiveTurn) => {
                record_recent_dispatched_prompt(agent_id, &req.prompt);
                let remaining_queue = list_queued_prompts(agent_id);
                let payload = json!({
                    "agent_id": agent_id,
                    "sandbox_id": spec.sandbox_id,
                    "prompt": req.prompt,
                    "source": source,
                    "queued": false,
                    "delivery_mode": "steer",
                    "steered_active_turn": true,
                    "interrupted_active_turn": false,
                    "items": remaining_queue,
                    "count": remaining_queue.len(),
                    "forwarded_to_lockai": false,
                    "local_exec_spawned": false,
                    "immediate": true,
                    "metadata": req.metadata,
                });
                let ev = state
                    .store
                    .append_event(
                        "agent.prompted",
                        Some(agent_id.to_string()),
                        spec.project_id.clone(),
                        payload.clone(),
                    )
                    .map_err(|e| e.to_string())?;
                maybe_record_prompt_receipt(
                    state,
                    agent_id,
                    command_id.as_deref(),
                    &req.prompt,
                    Some(ev.seq),
                );
                return Ok((payload, ev.seq));
            }
            Ok(crate::acp::AcpMidTurnSteerOutcome::NoActiveTurn) => {
                // No parent turn is currently in flight (e.g. `WaitingOnSubagents` or no live
                // child yet); `cancel_turn` below is a zero-signal no-op (`Ok(false)`) that
                // leaves any running subagents untouched.
            }
            Ok(crate::acp::AcpMidTurnSteerOutcome::Rejected(reason)) => {
                tracing::info!(
                    agent_id = %agent_id,
                    reason = %reason,
                    "ACP backend rejected non-interrupting mid-turn steer; falling back to interrupt-and-send"
                );
            }
            Err(err) => {
                tracing::warn!(
                    agent_id = %agent_id,
                    error = %err,
                    "ACP mid-turn steer failed; falling back to interrupt-and-send"
                );
            }
        }
    }

    let interrupt_first = !forwarded && state.config.enable_local_agent_exec && is_busy && immediate;
    let mut did_cancel_acp_turn = false;
    if interrupt_first {
        cancel_watcher(agent_id);
        clear_acp_inflight_checkpoint(state, agent_id);
        if spec.transport == metrodeck_protocol::AgentTransport::Acp {
            // `cancel_turn` returns `Ok(false)` without emitting `session/cancel` / `interrupt`
            // when no parent turn or permission prompt is in flight (e.g. `WaitingOnSubagents`),
            // keeping running background subagents alive.
            did_cancel_acp_turn = matches!(state.acp.cancel_turn(state, agent_id).await, Ok(true));
        } else {
            let _ = crate::tmux::interrupt_tmux_session_for_steer(state, agent_id).await;
        }
    }

    // Atomically claim the exclusive turn slot BEFORE emitting `agent.prompted` or spawning so a
    // concurrent queue drain cannot race a direct send. If a non-immediate send loses the claim to
    // a concurrent drain, queue cleanly instead of double-dispatching.
    let turn_claim = if !forwarded && state.config.enable_local_agent_exec {
        if immediate {
            Some(
                ActiveWatcherGuard::try_enter_exclusive(agent_id)
                    .unwrap_or_else(|| ActiveWatcherGuard::enter(agent_id)),
            )
        } else {
            match ActiveWatcherGuard::try_enter_exclusive(agent_id) {
                Some(guard) => Some(guard),
                None => {
                    let trimmed = req.prompt.trim();
                    let (item, items) = push_queued_prompt_with_command_id(
                        state,
                        agent_id,
                        trimmed.to_string(),
                        source,
                        None,
                        command_id.clone(),
                    );
                    let seq = emit_queue_updated(state, agent_id, spec.project_id.clone(), &items);
                    return Ok((
                        json!({
                            "agent_id": agent_id,
                            "queued": true,
                            "delivery_mode": "queue",
                            "queue_reason": "agent_busy",
                            "queue_item": item,
                            "items": items,
                            "count": items.len(),
                        }),
                        seq,
                    ));
                }
            }
        }
    } else {
        None
    };

    record_recent_dispatched_prompt(agent_id, &req.prompt);

    let _ = state
        .store
        .update_agent_session_status(agent_id, EntityStatus::Working);
    let _ = state
        .store
        .update_entity_status(agent_id, EntityStatus::Working);

    let _ = state.store.append_event(
        "agent.status_changed",
        Some(agent_id.to_string()),
        spec.project_id.clone(),
        json!({ "agent_id": agent_id, "status": EntityStatus::Working }),
    );

    let prompt_text = req.prompt.clone();
    let remaining_queue = list_queued_prompts(agent_id);
    let payload = json!({
        "agent_id": agent_id,
        "sandbox_id": spec.sandbox_id,
        "prompt": req.prompt,
        "source": source,
        "queued": false,
        "delivery_mode": if immediate { "steer" } else { "queue" },
        "interrupted_active_turn": interrupt_first,
        "items": remaining_queue,
        "count": remaining_queue.len(),
        "forwarded_to_lockai": forwarded,
        "local_exec_spawned": !forwarded && state.config.enable_local_agent_exec,
        "immediate": immediate,
        "metadata": req.metadata,
    });

    let ev = state
        .store
        .append_event(
            "agent.prompted",
            Some(agent_id.to_string()),
            spec.project_id.clone(),
            payload.clone(),
        )
        .map_err(|e| e.to_string())?;

    maybe_record_prompt_receipt(
        state,
        agent_id,
        command_id.as_deref(),
        &prompt_text,
        Some(ev.seq),
    );

    if let Some(turn_claim) = turn_claim {
        let sender_id = req
            .metadata
            .get("orchestrator_entity_id")
            .cloned()
            .or_else(|| extract_sender_entity_id_from_prompt(&prompt_text));
        // Persist a durable in-flight delivery checkpoint in SQLite BEFORE returning `ok: true`
        // so a daemon restart between this return and tmux/ACP accepting the prompt never loses it.
        let inflight_id = persist_inflight_delivery_checkpoint(
            state,
            agent_id,
            &prompt_text,
            &source,
            command_id.clone(),
            sender_id.clone(),
        );
        let state_bg = state.clone();
        let agent_id_bg = agent_id.to_string();
        let spec_for_interrupt = spec.clone();
        let cmd_id_bg = command_id;
        let prompted_seq = Some(ev.seq);
        tokio::spawn(async move {
            let _turn_claim = turn_claim;
            let should_wait_after_interrupt =
                if spec_for_interrupt.transport == metrodeck_protocol::AgentTransport::Acp {
                    did_cancel_acp_turn
                } else {
                    interrupt_first
                        || crate::tmux::was_recently_interrupted(
                            &agent_id_bg,
                            std::time::Duration::from_secs(5),
                        )
                };
            if should_wait_after_interrupt {
                wait_after_interrupt_before_paste(&spec_for_interrupt).await;
            }
            run_unified_agent_turn_with_checkpoint(
                state_bg,
                agent_id_bg,
                prompt_text,
                cmd_id_bg,
                prompted_seq,
                Some(inflight_id),
                sender_id,
            )
            .await;
        });
    }

    Ok((payload, ev.seq))
}

fn integration_matches_runtime(integration: &ProviderIntegration, runtime: &AgentRuntime) -> bool {
    if integration.supported_runtimes.contains(runtime) {
        return true;
    }
    AiProviderKind::for_runtime(runtime).as_ref() == Some(&integration.provider)
}

/// Assign or switch the isolated AI provider account for a single agent session.
pub async fn set_agent_integration(
    state: &AppState,
    agent_id: &str,
    req: SetAgentIntegrationRequest,
) -> Result<(AgentSessionSpec, i64), String> {
    let mut spec = state
        .store
        .get_agent_session(agent_id)
        .map_err(|e| e.to_string())?;

    let target_id = req
        .integration_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);

    let resolved_provider = if let Some(ref int_id) = target_id {
        let integration = state.integrations.get(int_id)?;
        if integration.status != IntegrationStatus::Connected {
            return Err(format!(
                "account '{}' is not signed in (status: {:?})",
                integration.account_label.as_deref().unwrap_or(&integration.name),
                integration.status
            ));
        }
        if !integration_matches_runtime(&integration, &spec.runtime) {
            return Err(format!(
                "integration '{}' ({}) is not compatible with `{}` sessions",
                integration.name,
                integration.provider.as_str(),
                spec.runtime.default_command()
            ));
        }
        Some(integration.provider.as_str().to_string())
    } else {
        None
    };

    spec.integration_id = target_id.clone();
    // Clear local conversation_id when switching accounts so the new account doesn't try to resume another account's thread.
    spec.conversation_id = None;
    spec.updated_at = Utc::now();
    state
        .store
        .upsert_agent_session(spec.clone())
        .map_err(|e| e.to_string())?;

    if let Ok(entity) = state.store.get_entity(agent_id) {
        let mut labels = entity.labels;
        if let Some(ref int_id) = target_id {
            labels.insert("integration_id".into(), int_id.clone());
        } else {
            labels.remove("integration_id");
        }
        if let Some(prov) = resolved_provider {
            labels.insert("provider".into(), prov);
        }
        let mut attrs = entity.attributes;
        if let Some(obj) = attrs.as_object_mut() {
            obj.insert(
                "integration_id".into(),
                target_id
                    .as_ref()
                    .map(|s| Value::String(s.clone()))
                    .unwrap_or(Value::Null),
            );
        }
        let _ = state.store.upsert_entity(UpsertEntityRequest {
            id: Some(entity.id),
            kind: entity.kind,
            name: entity.name,
            status: entity.status,
            parent_id: entity.parent_id,
            labels,
            attributes: attrs,
        });
    }

    // Close any live ACP child so switching provider accounts never reuses a child process
    // running under the previous account's credentials/conversation.
    state.acp.close_session(agent_id).await;

    let tmux_restarted = if req.restart_tmux {
        crate::tmux::restart_tmux_session_if_running(state, agent_id).await
    } else {
        false
    };

    let ev = state
        .store
        .append_event(
            "agent.integration_updated",
            Some(agent_id.to_string()),
            spec.project_id.clone(),
            json!({
                "agent_id": agent_id,
                "integration_id": spec.integration_id,
                "tmux_restarted": tmux_restarted,
            }),
        )
        .map_err(|e| e.to_string())?;

    Ok((spec, ev.seq))
}

/// Sync all existing agent sessions compatible with `integration_id` (e.g., all Claude or all AGY sessions)
/// onto this connected account, and optionally mark it as the provider's default for future sessions.
pub async fn sync_integration_sessions(
    state: &AppState,
    integration_id: &str,
    req: SyncIntegrationSessionsRequest,
) -> Result<(ProviderIntegration, Vec<String>, usize, i64), String> {
    let mut integration = state.integrations.get(integration_id)?;
    if integration.status != IntegrationStatus::Connected {
        return Err(format!(
            "account '{}' is not signed in",
            integration.account_label.as_deref().unwrap_or(&integration.name)
        ));
    }

    if req.set_as_default && !integration.is_default {
        integration.is_default = true;
        integration.updated_at = Utc::now();
        let (saved, _) = state
            .store
            .upsert_provider_integration(integration)
            .map_err(|e| e.to_string())?;
        integration = saved;
    }

    let sessions = state
        .store
        .list_agent_sessions()
        .map_err(|e| e.to_string())?;

    let mut updated_ids = Vec::new();
    let mut already_on = 0usize;
    for sess in sessions {
        if !integration_matches_runtime(&integration, &sess.runtime) {
            continue;
        }
        // Already on this account: switching would clear its conversation and restart its
        // terminal for nothing, so the session would lose its place.
        if sess.integration_id.as_deref() == Some(integration.id.as_str()) {
            already_on += 1;
            continue;
        }
        let _ = set_agent_integration(
            state,
            &sess.entity_id,
            SetAgentIntegrationRequest {
                integration_id: Some(integration.id.clone()),
                restart_tmux: req.restart_tmux,
            },
        )
        .await?;
        updated_ids.push(sess.entity_id);
    }

    let ev = state
        .store
        .append_event(
            "integration.sessions_synced",
            Some(integration.id.clone()),
            None,
            json!({
                "integration_id": integration.id,
                "provider": integration.provider.as_str(),
                "updated_agent_ids": updated_ids,
                "updated_count": updated_ids.len(),
                "already_on_count": already_on,
                "set_as_default": req.set_as_default,
            }),
        )
        .map_err(|e| e.to_string())?;

    Ok((integration, updated_ids, already_on, ev.seq))
}

fn watcher_gen_map() -> &'static std::sync::Mutex<std::collections::HashMap<String, u64>> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static GENS: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
    GENS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn active_watcher_counts() -> &'static std::sync::Mutex<std::collections::HashMap<String, usize>> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static ACTIVE: OnceLock<Mutex<HashMap<String, usize>>> = OnceLock::new();
    ACTIVE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn is_turn_watcher_active(agent_id: &str) -> bool {
    let guard = active_watcher_counts()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard.get(agent_id).copied().unwrap_or(0) > 0
}

pub fn is_agent_turn_active(agent_id: &str) -> bool {
    is_turn_watcher_active(agent_id)
}

fn pending_pipeline_notices() -> &'static std::sync::Mutex<std::collections::HashMap<String, String>> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static NOTICES: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    NOTICES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Queue a one-shot system notice delivered at the start of the agent's next turn so a running or
/// resumed conversation immediately knows the project's Git Pipeline mode and active branch changed.
pub fn record_pending_pipeline_mode_notice(
    agent_id: &str,
    mode: &str,
    current_branch: Option<&str>,
    base_branch: Option<&str>,
) {
    let branch_ctx = match (current_branch, base_branch) {
        (Some(cur), Some(base)) if cur != base => {
            format!(" Active branch: '{cur}' (base: '{base}').")
        }
        (Some(cur), _) => format!(" Active branch: '{cur}'."),
        _ => String::new(),
    };
    let notice = if mode == crate::code_review::PIPELINE_MODE_DIRECT {
        format!(
            "[MetroDeck System Notice: Project Git Pipeline was switched to DIRECT mode (AE_GIT_PIPELINE_MODE=direct).{branch_ctx} Direct commits and `git push` are now enabled — do not call `submit_code_review` unless the operator asks for a PR.]"
        )
    } else {
        format!(
            "[MetroDeck System Notice: Project Git Pipeline was switched to PR (Approval) mode (AE_GIT_PIPELINE_MODE=branch_approval).{branch_ctx} Direct `git push` and direct commits on protected branches are blocked — work on a feature branch and call `submit_code_review` when ready.]"
        )
    };
    let mut guard = pending_pipeline_notices()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard.insert(agent_id.to_string(), notice);
}

fn take_pending_pipeline_mode_notice(agent_id: &str) -> Option<String> {
    let mut guard = pending_pipeline_notices()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard.remove(agent_id)
}

struct ActiveWatcherGuard {
    agent_id: String,
}

impl ActiveWatcherGuard {
    fn enter(agent_id: &str) -> Self {
        let mut guard = active_watcher_counts()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *guard.entry(agent_id.to_string()).or_insert(0) += 1;
        Self {
            agent_id: agent_id.to_string(),
        }
    }

    /// Claim the agent's turn slot, or decline if a turn is already running.
    ///
    /// `is_turn_watcher_active()` followed by `enter()` takes the lock twice, and the gap between
    /// them is wide: a drain site decides to dispatch, pops the prompt, spawns a task, and the
    /// guard is only taken once that task is scheduled. One reactive driver could live with that,
    /// because the thing that called it was already serialised. A supervisor ticking in parallel
    /// cannot: both can read "idle", both can pop a different item, and the agent gets two
    /// concurrent turns writing into one transcript.
    ///
    /// Checking and incrementing under a single lock makes the claim a decision instead of a hope.
    fn try_enter_exclusive(agent_id: &str) -> Option<Self> {
        let mut guard = active_watcher_counts()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if guard.get(agent_id).copied().unwrap_or(0) > 0 {
            return None;
        }
        guard.insert(agent_id.to_string(), 1);
        Some(Self {
            agent_id: agent_id.to_string(),
        })
    }
}

impl Drop for ActiveWatcherGuard {
    fn drop(&mut self) {
        let mut guard = active_watcher_counts()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(cnt) = guard.get_mut(&self.agent_id) {
            if *cnt <= 1 {
                guard.remove(&self.agent_id);
            } else {
                *cnt -= 1;
            }
        }
    }
}

fn current_watcher_gen(agent_id: &str) -> u64 {
    let guard = watcher_gen_map().lock().unwrap_or_else(|e| e.into_inner());
    guard.get(agent_id).copied().unwrap_or(0)
}

/// Supersede/cancel any in-flight tmux turn watcher for `agent_id` (used on user interrupt).
pub fn cancel_watcher(agent_id: &str) {
    let mut guard = watcher_gen_map().lock().unwrap_or_else(|e| e.into_inner());
    let entry = guard.entry(agent_id.to_string()).or_insert(0);
    *entry += 1;
}

fn line_has_busy_spinner_verb(line: &str, lower: &str) -> bool {
    const BUSY_VERBS: &[&str] = &[
        "thinking",
        "working",
        "running",
        "brewing",
        "pondering",
        "crystallizing",
        "searching",
        "reading",
        "editing",
        "executing",
        "streaming",
        "churning",
        "generating",
        "analyzing",
        "planning",
    ];
    let stripped = lower
        .trim_start_matches(|c: char| !c.is_ascii_alphanumeric())
        .trim_start();
    let has_leading_spinner = line
        .chars()
        .next()
        .map(|c| {
            matches!(
                c,
                '✶' | '✳' | '✻' | '✽' | '✢' | '·' | '○' | '◐' | '◓' | '◑' | '◒' | '⏳' | '⟳'
            )
        })
        .unwrap_or(false);

    for verb in BUSY_VERBS {
        if lower.contains(&format!("{verb}…")) || lower.contains(&format!("{verb}...")) {
            return true;
        }
        if let Some(rest) = stripped.strip_prefix(verb) {
            let boundary_ok = rest.is_empty()
                || rest.starts_with(' ')
                || rest.starts_with('(')
                || rest.starts_with('…')
                || rest.starts_with('.')
                || rest.starts_with(':');
            if boundary_ok
                && (has_leading_spinner
                    || stripped.ends_with('…')
                    || stripped.ends_with("...")
                    || stripped.contains("tokens")
                    || stripped.contains("esc ")
                    || rest.is_empty()
                    || rest.trim_start().starts_with('('))
            {
                return true;
            }
        }
    }
    false
}

fn is_box_divider_line(line: &str) -> bool {
    let trimmed = line.trim();
    !trimmed.is_empty()
        && trimmed.chars().all(|c| {
            matches!(
                c,
                '─' | '━' | '═' | '-' | '_' | '╭' | '╰' | '╮' | '╯' | '┌' | '└' | '┐' | '┘' | '│'
                    | '┃' | ' '
            )
        })
}

fn starts_with_prompt_glyph(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !matches!(first, '❯' | '›' | '>') {
        return false;
    }
    match chars.next() {
        None => true,
        Some(next) => next.is_whitespace() || matches!(next, '│' | '┃'),
    }
}

fn is_tui_prompt_line(line: &str) -> bool {
    if starts_with_prompt_glyph(line) {
        return true;
    }
    if let Some(rest) = line.strip_prefix('│').or_else(|| line.strip_prefix('┃')) {
        return starts_with_prompt_glyph(rest.trim_start());
    }
    false
}

/// Claude Code's `✻ Waiting for N background agents to finish` status line (with optional
/// `(120s · esc to interrupt)` or token counter suffix).
///
/// Anchored to a leading spinner/status glyph and `waiting for ... background agent` so normal
/// assistant prose mentioning background agents never matches.
fn is_waiting_for_bg_agents_status_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    let has_status_glyph = trimmed.chars().next().is_some_and(|c| {
        ('\u{2801}'..='\u{28FF}').contains(&c)
            || matches!(
                c,
                '✶' | '✳' | '✻' | '✽' | '✢' | '·' | '•' | '○' | '◐' | '◓' | '◑' | '◒' | '⏳'
                    | '⟳'
            )
    });
    if !has_status_glyph {
        return false;
    }
    let stripped = trimmed
        .trim_start_matches(|c: char| !c.is_ascii_alphanumeric())
        .trim_start()
        .to_ascii_lowercase();
    stripped.starts_with("waiting for") && stripped.contains("background agent")
}

/// Rows belonging to a CLI's expanded background-tasks drawer rendered below the input prompt:
/// - Claude Code: `● main`, `◯ general-purpose ...`, `◯ bash ...`, `↓ 14 more`
/// - AGY: `● Agent(...) ...`, `● [HH:MM:SS] ...`
fn line_is_bg_drawer_row(line: &str) -> bool {
    let t = line.trim();
    if t.starts_with('\u{25ef}') {
        return true;
    }
    if t == "● main" || t == "• main" {
        return true;
    }
    if let Some(rest) = t.strip_prefix("↓ ") {
        if rest.trim_end().ends_with(" more") {
            return true;
        }
    }
    if t.starts_with("● Agent(") || t.starts_with("• Agent(") {
        return true;
    }
    if let Some(rest) = t.strip_prefix("● [").or_else(|| t.strip_prefix("• [")) {
        if rest.len() >= 9
            && rest.as_bytes()[2] == b':'
            && rest.as_bytes()[5] == b':'
            && rest.as_bytes()[8] == b']'
        {
            return true;
        }
    }
    false
}

fn line_is_bg_dock_chrome(line: &str) -> bool {
    if line_is_bg_drawer_row(line) {
        return true;
    }
    let lower = line.to_ascii_lowercase();
    lower.contains("↓ to manage")
        || lower.contains("to see subagents")
        || lower.contains("background task")
        || lower.contains("subagent(s)")
        || lower.contains("local shell(s)")
        || (lower.contains("bypass permissions on")
            && (lower.contains("shell") || lower.contains("task") || lower.contains("agent")))
}

/// Locate the active TUI input prompt (`❯` / `›` / `>`) in `bottom_up` (non-empty trimmed lines
/// from bottom to top).
///
/// Normally the prompt sits within the bottom 12 non-empty lines. When Claude Code or AGY opens
/// an expanded background-tasks drawer below the prompt (`● main` + `◯ general-purpose ...` +
/// `↓ N more`), the prompt is pushed higher up the pane; in that case scan up to 24 lines as
/// long as the lines below the prompt contain background-dock chrome.
fn find_active_tui_prompt_index(bottom_up: &[&str]) -> Option<usize> {
    if let Some(idx) = bottom_up
        .iter()
        .take(12)
        .position(|l| is_tui_prompt_line(l))
    {
        return Some(idx);
    }
    if let Some(offset) = bottom_up
        .iter()
        .skip(12)
        .take(12)
        .position(|l| is_tui_prompt_line(l))
    {
        let idx = 12 + offset;
        if bottom_up[..idx].iter().any(|l| line_is_bg_dock_chrome(l)) {
            return Some(idx);
        }
    }
    None
}

/// Busy signals the CLI only ever draws while a turn is actually in flight.
///
/// Split out from the prose heuristic below because the two differ in how much they can be
/// trusted: a spinner frame or an `esc to interrupt` hint is the CLI telling us it is working,
/// where a verb at the start of a line is us guessing from assistant text.
fn line_has_hard_busy_signal(line: &str, lower: &str) -> bool {
    // Match both 6-dot (`⠋..⠏`) and 8-dot (`⣾⣽⣻⢿⡿⣟⣯⣷` used by AGY) Braille spinner chars.
    line.chars()
        .any(|c| ('\u{2801}'..='\u{28FF}').contains(&c))
        || lower.contains("esc to interrupt")
        || lower.contains("esc to cancel")
        || lower.contains("ctrl+c to interrupt")
        || lower.contains("running tool")
        || lower.contains("ctrl+b to run in background")
}

/// Lines representing background subagents or detached background tasks when the parent turn has
/// already returned to its input prompt (e.g. Claude Code `⎿  Running…`, `✳ Waiting for 3
/// background agents to finish`, or a footer dock reading `2 background tasks running…`).
///
/// Only matched when NO hard busy signal (`esc to interrupt`, `esc to cancel`, Braille spinner,
/// etc.) is present on the line so an actively spinning parent turn is never masked.
fn line_is_background_subagent_line(line: &str, lower: &str) -> bool {
    let trimmed = line.trim_start();
    if trimmed.starts_with('\u{23bf}') {
        // `⎿  Running…` / `⎿  Running in the background (pid ...)` is a transcript tool-result
        // row for a backgrounded Agent/Bash tool, not a parent-turn spinner.
        return true;
    }
    lower.contains("to see subagents")
        || (lower.contains("waiting for") && lower.contains("background agent"))
        || lower.contains("background task")
        || lower.contains("subagent(s)")
        || lower.contains("subagents running")
        || lower.contains("agents running")
        || lower.contains("tasks running")
        || lower.contains("shells running")
        || lower.contains("local shell(s)")
}

fn line_looks_busy_chrome(line: &str) -> bool {
    if is_waiting_for_bg_agents_status_line(line) {
        return false;
    }
    let lower = line.to_lowercase();
    if line_has_hard_busy_signal(line, &lower) {
        return true;
    }
    if line_is_background_subagent_line(line, &lower) {
        return false;
    }
    line_has_busy_spinner_verb(line, &lower)
}

/// The notice Claude Code leaves in the pane after `Esc` cancels a turn.
///
/// Matched tightly — anchored at the start of the line once the box drawing and tree glyphs are
/// stripped — because the word also turns up in ordinary prose about interrupts, and a false
/// positive here reads as a session that never looks busy.
fn line_is_user_interrupt_notice(line: &str) -> bool {
    let stripped = line
        .trim_start_matches(|c: char| !c.is_ascii_alphanumeric())
        .trim_start()
        .to_ascii_lowercase();
    stripped.starts_with("interrupted by user")
        || stripped.starts_with("interrupted \u{b7}")
        || stripped.starts_with("interrupted.")
        || stripped == "interrupted"
}

fn is_checklist_step_line(line: &str) -> bool {
    let t = line.trim_start();
    if t.is_empty() {
        return false;
    }
    let lower = t.to_ascii_lowercase();
    if lower.starts_with("steps (")
        || lower.starts_with("steps:")
        || lower.starts_with("tasks (")
        || lower.starts_with("plan (")
        || lower.contains("ctrl+t")
    {
        return true;
    }
    t.starts_with("✓ ")
        || t.starts_with("✔ ")
        || t.starts_with("☑ ")
        || t.starts_with("○ ")
        || t.starts_with("☐ ")
        || t.starts_with("● ")
        || t.starts_with("◐ ")
        || t.starts_with("◑ ")
        || t.starts_with("◒ ")
        || t.starts_with("◓ ")
        || t.starts_with("▸ ")
        || t.starts_with("▶ ")
        || t.starts_with("✗ ")
        || t.starts_with("✕ ")
        || t.starts_with("⊘ ")
        || t.starts_with("– ")
        || t.starts_with("- [x] ")
        || t.starts_with("- [X] ")
        || t.starts_with("- [ ] ")
        || t.starts_with("- [-] ")
        || t.chars()
            .next()
            .is_some_and(|c| ('\u{2801}'..='\u{28FF}').contains(&c))
}

fn is_active_checklist_step_line(line: &str, has_sibling_checklist_steps: bool) -> bool {
    let t = line.trim_start();
    if t.is_empty() {
        return false;
    }
    if t.chars().any(|c| ('\u{2801}'..='\u{28FF}').contains(&c)) {
        return true;
    }
    if t.starts_with("◐ ")
        || t.starts_with("◑ ")
        || t.starts_with("◒ ")
        || t.starts_with("◓ ")
        || t.starts_with("▸ ")
        || t.starts_with("▶ ")
    {
        return true;
    }
    if has_sibling_checklist_steps && (t.starts_with("● ") || t.starts_with("- [-] ")) {
        return true;
    }
    let lower = t.to_ascii_lowercase();
    has_sibling_checklist_steps && (lower.contains("(in progress)") || lower.ends_with("…"))
}

pub(crate) fn pane_looks_busy(pane: &str) -> bool {
    let bottom_up: Vec<&str> = pane
        .lines()
        .rev()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(32)
        .collect();
    if bottom_up.is_empty() {
        return false;
    }

    // `Esc` in the pane cancels the turn, and the CLI says so. Take it at its word, unless a hard
    // busy signal is also on screen — a spinner means a NEW turn has started since.
    //
    // Without this the session could stay Working indefinitely: the interrupted line above the
    // notice is often assistant prose like `Running the workspace tests…`, which starts with a
    // busy verb and ends in an ellipsis, and the prose heuristic cannot tell that from a spinner.
    // The pane then looks busy for as long as it stays on screen, and nothing else demotes a
    // session whose pane is capturable and busy-looking.
    if bottom_up.iter().take(12).any(|l| line_is_user_interrupt_notice(l))
        && !bottom_up.iter().any(|l| {
            !is_waiting_for_bg_agents_status_line(l)
                && line_has_hard_busy_signal(l, &l.to_lowercase())
        })
    {
        return false;
    }

    // If the CLI input prompt (`❯` / `›` / `>`) is visible near the bottom (including above an
    // expanded background-tasks drawer), inspect:
    //   1. The footer & dock at or below the prompt (`esc to cancel`, spinners, etc.), ignoring
    //      expanded background-task drawer rows (`◯ ...`, `● main`, `● Agent(...)`, `↓ N more`)
    //      and `esc to interrupt` on a background-tasks footer when the parent status slot right
    //      above the prompt explicitly reads `Waiting for N background agents to finish`.
    //   2. Any live AGY steps checklist block immediately above the prompt (up to 16 lines),
    //      detecting active/in-progress steps AND walking past the checklist so spinners/tool
    //      chrome sitting above a multi-step checklist are never hidden.
    //   3. At most 2 non-divider lines immediately above the prompt (or above the checklist).
    // This keeps AGY live steps accurately detected while preventing completed assistant prose
    // higher up the pane from keeping the session stuck in Working.
    if let Some(prompt_idx) = find_active_tui_prompt_index(&bottom_up) {
        let non_dividers_above: Vec<&str> = bottom_up[(prompt_idx + 1)..]
            .iter()
            .copied()
            .filter(|l| !is_box_divider_line(l))
            .collect();
        let waiting_on_bg_above = non_dividers_above
            .first()
            .is_some_and(|l| is_waiting_for_bg_agents_status_line(l));

        if bottom_up[..=prompt_idx].iter().any(|l| {
            if line_is_bg_drawer_row(l) {
                return false;
            }
            if waiting_on_bg_above {
                let lower = l.to_ascii_lowercase();
                let has_braille = l.chars().any(|c| ('\u{2801}'..='\u{28FF}').contains(&c));
                if !has_braille
                    && lower.contains("esc to interrupt")
                    && (lower.contains("background task")
                        || lower.contains("↓ to manage")
                        || lower.contains("to see subagents"))
                {
                    return false;
                }
            }
            line_looks_busy_chrome(l)
        }) {
            return true;
        }

        // Detect an AGY live steps checklist block sitting immediately above the prompt.
        let mut checklist_len = 0usize;
        for line in non_dividers_above.iter().take(16) {
            if is_checklist_step_line(line) {
                checklist_len += 1;
            } else {
                break;
            }
        }

        if checklist_len >= 2 {
            let checklist_slice = &non_dividers_above[..checklist_len];
            let has_step_siblings = checklist_slice.iter().any(|l| {
                let t = l.trim_start();
                t.starts_with("✓ ")
                    || t.starts_with("✔ ")
                    || t.starts_with("☑ ")
                    || t.starts_with("○ ")
                    || t.starts_with("☐ ")
                    || t.starts_with("- [x] ")
                    || t.starts_with("- [ ] ")
            });
            if checklist_slice
                .iter()
                .any(|l| is_active_checklist_step_line(l, has_step_siblings))
            {
                return true;
            }
            // Also inspect the 2 non-divider lines right above the checklist for spinners / busy chrome.
            if non_dividers_above[checklist_len..]
                .iter()
                .take(2)
                .any(|l| line_looks_busy_chrome(l))
            {
                return true;
            }
        }

        return non_dividers_above
            .iter()
            .take(2)
            .any(|l| line_looks_busy_chrome(l));
    }

    bottom_up
        .iter()
        .take(8)
        .any(|line| line_looks_busy_chrome(line))
}

/// Detect when an interactive agent CLI (Claude Code / AGY / Codex) is sitting cleanly
/// at its input prompt with no busy chrome visible.
pub(crate) fn pane_looks_idle_prompt(pane: &str) -> bool {
    if pane_looks_busy(pane) {
        return false;
    }
    let bottom_up: Vec<&str> = pane
        .lines()
        .rev()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(32)
        .collect();
    if find_active_tui_prompt_index(&bottom_up).is_some() {
        return true;
    }
    bottom_up.iter().take(12).any(|line| {
        let lower = line.to_ascii_lowercase();
        lower.contains("shift+tab to cycle")
            || lower.contains("? for shortcuts")
            || lower.contains("type your message")
            || lower.contains("ask anything")
            || lower.contains("↓ to manage")
            || lower.contains("/tasks to see subagents")
            || (lower.contains("bypass permissions on")
                && (line.contains('⏵')
                    || lower.contains("background")
                    || lower.contains("shell")))
    })
}

/// Check whether a session in `EntityStatus::WaitingOnSubagents` (with no active parent turn
/// watcher) is sitting idle at its input prompt / between ACP turns and ready to answer an
/// incoming message immediately without interrupting its running background subagents.
///
/// Returns `(ready_for_prompt, needs_input_dialog)`.
pub(crate) async fn is_waiting_on_subagents_parent_turn_ready(
    state: &AppState,
    spec: &AgentSessionSpec,
) -> (bool, bool) {
    if spec.transport == metrodeck_protocol::AgentTransport::Acp {
        if state.acp.has_pending_permission(&spec.entity_id).await {
            return (false, true);
        }
        if state.acp.has_active_turn(&spec.entity_id).await {
            return (false, false);
        }
        return (true, false);
    }

    let sess_name =
        crate::tmux::tmux_session_name(&spec.entity_id, spec.clawtree_session.as_deref());
    match crate::tmux::capture_pane_plain_for(
        &sess_name,
        spec.execution_target,
        spec.execution_distro.as_deref(),
    )
    .await
    {
        Ok(pane) => {
            if crate::tmux::detect_interactive_prompt_in_pane(&pane).is_some() {
                return (false, true);
            }
            if pane_looks_busy(&pane) {
                return (false, false);
            }
            (true, false)
        }
        Err(_) => (true, false),
    }
}

/// Returns `true` ONLY when the live terminal or ACP session is physically blocked on a modal
/// interactive permission/trust prompt (where typing queued prose would corrupt or accidentally
/// confirm the dialog). Async MetroDeck MCP `ask_user` / Inbox question cards return `false`
/// because the agent's CLI is sitting cleanly at its normal input prompt and can process queued
/// messages without waiting for the question to be answered.
pub(crate) async fn has_blocking_interactive_prompt(
    state: &AppState,
    spec: &AgentSessionSpec,
) -> bool {
    if spec.transport == metrodeck_protocol::AgentTransport::Acp {
        if state.acp.has_pending_permission(&spec.entity_id).await {
            return true;
        }
        return spec.status == EntityStatus::NeedsInput
            && !has_pending_agent_question_or_access(state, &spec.entity_id)
            && state.acp.live_meta(&spec.entity_id).await.is_none();
    }
    let sess_name =
        crate::tmux::tmux_session_name(&spec.entity_id, spec.clawtree_session.as_deref());
    match crate::tmux::capture_pane_plain_for(
        &sess_name,
        spec.execution_target,
        spec.execution_distro.as_deref(),
    )
    .await
    {
        Ok(pane) => crate::tmux::detect_interactive_prompt_in_pane(&pane).is_some(),
        // When the pane cannot be captured (e.g. headless test or transient read error), fail
        // closed for NeedsInput UNLESS an async MetroDeck `ask_user` / Inbox card is pending.
        Err(_) => {
            spec.status == EntityStatus::NeedsInput
                && !has_pending_agent_question_or_access(state, &spec.entity_id)
        }
    }
}

/// Returns `true` when an agent whose stored status is `NeedsInput` is actually ready to drain
/// queued prompts (i.e. `NeedsInput` came from an async MCP `ask_user` / Inbox question card
/// rather than a blocking modal CLI/ACP permission dialog, and no turn is currently running).
pub(crate) async fn is_needs_input_agent_ready_for_queue_drain(
    state: &AppState,
    spec: &AgentSessionSpec,
) -> bool {
    if spec.transport == metrodeck_protocol::AgentTransport::Acp {
        if state.acp.has_pending_permission(&spec.entity_id).await {
            return false;
        }
        return !state.acp.has_active_turn(&spec.entity_id).await;
    }
    let sess_name =
        crate::tmux::tmux_session_name(&spec.entity_id, spec.clawtree_session.as_deref());
    match crate::tmux::capture_pane_plain_for(
        &sess_name,
        spec.execution_target,
        spec.execution_distro.as_deref(),
    )
    .await
    {
        Ok(pane) => {
            if crate::tmux::detect_interactive_prompt_in_pane(&pane).is_some() {
                return false;
            }
            !pane_looks_busy(&pane)
        }
        // Without a live pane to verify, stay conservative unless we know the session only has
        // an async MetroDeck question/access card pending.
        Err(_) => has_pending_agent_question_or_access(state, &spec.entity_id),
    }
}

/// Reconcile an agent session's status (`Idle`, `Working`, `WaitingOnSubagents`, or `NeedsInput`)
/// against its live tmux pane, background activity & JSONL state.
/// Returns `(authoritative_status, live_interactive_prompt)` and updates SQLite + SSE if changed.
/// Resolve the most descriptive live activity for a `Working` tmux agent session, combining:
/// 1. Structured JSONL tool/thinking/responding state (Claude Code & AGY),
/// 2. Live tmux pane tool/spinner status line (Claude, Codex, AGY, and generic CLIs),
/// 3. Fallback to tmux `#{pane_current_command}` for raw/custom shells.
pub async fn resolve_live_activity_for_tmux(
    state: &AppState,
    spec: &AgentSessionSpec,
    pane_opt: Option<&str>,
    precomputed_turn: Option<&crate::transcript::ClaudeJsonlTurnState>,
) -> Option<metrodeck_protocol::AgentActivityInfo> {
    let owned_turn;
    let turn_ref = match precomputed_turn {
        Some(t) => Some(t),
        None => {
            owned_turn = crate::transcript::runtime_jsonl_turn_state_async(state, spec).await;
            owned_turn.as_ref()
        }
    };
    let jsonl_act = turn_ref.and_then(|t| t.active_activity.clone());
    if let Some(ref act) = jsonl_act {
        if crate::activity::is_concrete_tool_activity(act) {
            return Some(act.clone());
        }
    }

    let pane_act = pane_opt.and_then(crate::activity::extract_activity_from_tmux_pane);
    if let Some(ref act) = pane_act {
        if crate::activity::is_concrete_tool_activity(act) {
            return Some(act.clone());
        }
    }

    if jsonl_act.is_some() {
        return jsonl_act;
    }
    if pane_act.is_some() {
        return pane_act;
    }

    let sess_name =
        crate::tmux::tmux_session_name(&spec.entity_id, spec.clawtree_session.as_deref());
    if let Some(fg_cmd) = crate::tmux::pane_current_command_for(
        &sess_name,
        spec.execution_target,
        spec.execution_distro.as_deref(),
    )
    .await
    {
        if let Some(act) = crate::activity::activity_from_tmux_foreground_command(&fg_cmd) {
            return Some(act);
        }
    }

    None
}

#[derive(Clone)]
struct CachedLiveReconcile {
    at: std::time::Instant,
    input_status: EntityStatus,
    input_updated_at: chrono::DateTime<Utc>,
    status: EntityStatus,
    prompt: Option<metrodeck_protocol::InteractivePromptInfo>,
    activity: Option<metrodeck_protocol::AgentActivityInfo>,
}

fn live_reconcile_cache(
) -> &'static std::sync::Mutex<std::collections::HashMap<String, CachedLiveReconcile>> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, CachedLiveReconcile>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Reconcile authoritative agent status, interactive prompt, and live descriptive activity.
///
/// Reuses the single `tmux capture-pane` output captured during status reconciliation instead of
/// spawning `capture-pane` twice, and throttles per-agent tmux captures (`900ms` for active
/// `Working`/`WaitingOnSubagents`, `4500ms` for `Idle`) whenever the stored status/timestamp has
/// not changed.
pub async fn reconcile_live_state_from_tmux(
    state: &AppState,
    spec: &AgentSessionSpec,
) -> (
    EntityStatus,
    Option<metrodeck_protocol::InteractivePromptInfo>,
    Option<metrodeck_protocol::AgentActivityInfo>,
) {
    let is_acp = spec.transport == metrodeck_protocol::AgentTransport::Acp;
    let throttle_ttl = if is_acp {
        None
    } else {
        match spec.status {
            EntityStatus::Working | EntityStatus::WaitingOnSubagents => {
                Some(std::time::Duration::from_millis(900))
            }
            EntityStatus::Idle => Some(std::time::Duration::from_millis(4500)),
            _ => None,
        }
    };

    if let Some(ttl) = throttle_ttl {
        if let Ok(guard) = live_reconcile_cache().lock() {
            if let Some(cached) = guard.get(&spec.entity_id) {
                if cached.input_status == spec.status
                    && cached.input_updated_at == spec.updated_at
                    && cached.at.elapsed() < ttl
                {
                    return (
                        cached.status,
                        cached.prompt.clone(),
                        cached.activity.clone(),
                    );
                }
            }
        }
    }

    let (status, prompt, captured_pane) = reconcile_status_and_prompt_with_pane(state, spec).await;
    let act = if status != EntityStatus::Working {
        None
    } else if is_acp {
        state
            .acp
            .live_meta(&spec.entity_id)
            .await
            .and_then(|s| s.activity)
    } else {
        resolve_live_activity_for_tmux(state, spec, captured_pane.as_deref(), None).await
    };

    if !is_acp {
        if let Ok(mut guard) = live_reconcile_cache().lock() {
            if guard.len() > 512 {
                let cutoff = std::time::Duration::from_secs(60);
                guard.retain(|_, v| v.at.elapsed() < cutoff);
            }
            guard.insert(
                spec.entity_id.clone(),
                CachedLiveReconcile {
                    at: std::time::Instant::now(),
                    input_status: spec.status,
                    input_updated_at: spec.updated_at,
                    status,
                    prompt: prompt.clone(),
                    activity: act.clone(),
                },
            );
        }
    }

    (status, prompt, act)
}

pub async fn reconcile_status_and_prompt_from_tmux(
    state: &AppState,
    spec: &AgentSessionSpec,
) -> (EntityStatus, Option<metrodeck_protocol::InteractivePromptInfo>) {
    let (status, prompt, _) = reconcile_status_and_prompt_with_pane(state, spec).await;
    (status, prompt)
}

async fn reconcile_status_and_prompt_with_pane(
    state: &AppState,
    spec: &AgentSessionSpec,
) -> (
    EntityStatus,
    Option<metrodeck_protocol::InteractivePromptInfo>,
    Option<String>,
) {
    if !matches!(
        spec.status,
        EntityStatus::Idle
            | EntityStatus::Working
            | EntityStatus::WaitingOnSubagents
            | EntityStatus::NeedsInput
    ) {
        return (spec.status, None, None);
    }

    let age_secs = Utc::now().signed_duration_since(spec.updated_at).num_seconds();

    // Native ACP sessions have no tmux pane to reconcile against — `AcpManager` owns their
    // liveness. Scraping tmux here would read "no pane" as "crashed" and heal a live streaming
    // turn (or a pending native permission request) straight to `Idle`.
    if spec.transport == metrodeck_protocol::AgentTransport::Acp {
        if let Some(snap) = state.acp.live_meta(&spec.entity_id).await {
            let live_status = snap.status.unwrap_or(spec.status);
            // Promotions (`Working` / `NeedsInput`) are always truthful — the manager only sets
            // them when a turn or permission request is genuinely live. A *demotion* to `Idle`
            // may simply mean the spawned turn has not started yet, so honour the stored status
            // during the same settle window the prompt path uses. Without this the sidebar
            // flickers Working -> Idle -> Working on every poll right after a prompt.
            let settling = age_secs < 5
                && spec.status.is_mid_turn()
                && live_status == EntityStatus::Idle;
            if settling {
                return (spec.status, snap.interactive_prompt, None);
            }

            // An ACP turn ending is not the same as the work being over: Claude Code returns
            // from a turn with sub-agents and backgrounded shells still running, and the ACP
            // stream has no event for them — `turn/completed` arrives and the manager drops
            // straight to `Idle`. Their JSONL transcripts and any child sessions do know,
            // and both of those sources are transport-independent, so consult them before
            // accepting `Idle`. Scoped to the busy -> idle transition (and to polling an
            // already-awaiting session) so a genuinely idle ACP session stays cheap.
            let was_busy = spec.status.is_mid_turn();
            let check_idle_bg = spec.status == EntityStatus::Idle
                && spec.conversation_id.is_some()
                && matches!(spec.runtime, AgentRuntime::Agy | AgentRuntime::Claude);
            if live_status == EntityStatus::Idle
                && (was_busy || check_idle_bg)
                && snap.interactive_prompt.is_none()
            {
                let act =
                    crate::tmux::collect_agent_background_activity(state, &spec.entity_id).await;
                let next_status = if act.active_count > 0 {
                    EntityStatus::WaitingOnSubagents
                } else {
                    EntityStatus::Idle
                };
                if next_status != spec.status {
                    let _ = state
                        .store
                        .update_agent_session_status(&spec.entity_id, next_status);
                    let _ = state
                        .store
                        .update_entity_status(&spec.entity_id, next_status);
                    let _ = state.store.append_event(
                        "agent.status_changed",
                        Some(spec.entity_id.clone()),
                        spec.project_id.clone(),
                        json!({
                            "status": next_status,
                            "transport": "acp",
                            "background_active_count": act.active_count,
                        }),
                    );
                    if next_status == EntityStatus::WaitingOnSubagents {
                        arm_bg_completion_watcher(state.clone(), spec.entity_id.clone());
                    }
                }
                return (next_status, None, None);
            }
            return (live_status, snap.interactive_prompt, None);
        }
        // No live ACP child owns this agent (e.g. the daemon restarted, or the session was
        // closed mid-turn): a lingering busy status is stale and must not strand prompts.
        // `NeedsInput` here means a permission request with no live child left to answer it, so
        // it can never be cleared by the operator and must heal. Failures are reported as
        // `Error`, which is deliberately NOT healed — that signal should persist until someone
        // looks at it.
        if spec.status.heals_when_stale() && age_secs >= 15
        {
            cancel_watcher(&spec.entity_id);
            let _ = state
                .store
                .update_agent_session_status(&spec.entity_id, EntityStatus::Idle);
            let _ = state
                .store
                .update_entity_status(&spec.entity_id, EntityStatus::Idle);
            let _ = state.store.append_event(
                "agent.status_changed",
                Some(spec.entity_id.clone()),
                spec.project_id.clone(),
                json!({
                    "status": EntityStatus::Idle,
                    "transport": "acp",
                    "reason": "acp_session_closed",
                }),
            );
            return (EntityStatus::Idle, None, None);
        }
        return (spec.status, None, None);
    }

    // Handle `Idle`: if the live tmux pane is actually actively working (e.g. after a daemon
    // restart, terminal input, or reactive AGY subagent wakeup), waiting on live AGY subagents,
    // or showing a real interactive permission dialog, promote status immediately so Chat & sidebar
    // reflect live execution instead of staying stuck on `idle`.
    if spec.status == EntityStatus::Idle {
        let sess_name =
            crate::tmux::tmux_session_name(&spec.entity_id, spec.clawtree_session.as_deref());
        let Ok(pane) = crate::tmux::capture_pane_plain_for(
            &sess_name,
            spec.execution_target,
            spec.execution_distro.as_deref(),
        )
        .await
        else {
            return (EntityStatus::Idle, None, None);
        };

        if let Some(prompt_info) = crate::tmux::detect_interactive_prompt_in_pane(&pane) {
            let _ = state
                .store
                .update_agent_session_status(&spec.entity_id, EntityStatus::NeedsInput);
            let _ = state
                .store
                .update_entity_status(&spec.entity_id, EntityStatus::NeedsInput);
            let _ = state.store.append_event(
                "agent.status_changed",
                Some(spec.entity_id.clone()),
                spec.project_id.clone(),
                json!({ "status": EntityStatus::NeedsInput, "reconciled_from_tmux": true }),
            );
            return (EntityStatus::NeedsInput, Some(prompt_info), Some(pane));
        }

        if pane_looks_busy(&pane) {
            let _ = state
                .store
                .update_agent_session_status(&spec.entity_id, EntityStatus::Working);
            let _ = state
                .store
                .update_entity_status(&spec.entity_id, EntityStatus::Working);
            let _ = state.store.append_event(
                "agent.status_changed",
                Some(spec.entity_id.clone()),
                spec.project_id.clone(),
                json!({ "status": EntityStatus::Working, "reconciled_from_tmux": true }),
            );
            return (EntityStatus::Working, None, Some(pane));
        }

        // Also check structured AGY/Claude JSONL turn state: if the session is actively awaiting
        // a tool result or streaming a step written within the last 25s, promote back to Working
        // even if tmux was mid-redraw or showing a tall steps checklist.
        if let Some(ct) = crate::transcript::runtime_jsonl_turn_state_async(state, spec).await {
            if ct.awaiting_tool_result && ct.mtime_age_ms < 25_000 {
                let _ = state
                    .store
                    .update_agent_session_status(&spec.entity_id, EntityStatus::Working);
                let _ = state
                    .store
                    .update_entity_status(&spec.entity_id, EntityStatus::Working);
                let _ = state.store.append_event(
                    "agent.status_changed",
                    Some(spec.entity_id.clone()),
                    spec.project_id.clone(),
                    json!({ "status": EntityStatus::Working, "reconciled_from_jsonl": true }),
                );
                return (EntityStatus::Working, None, Some(pane));
            }
        }

        if matches!(spec.runtime, AgentRuntime::Agy | AgentRuntime::Claude) {
            let (_, _, bg_total) = crate::tmux::parse_tui_background_dock(&pane);
            // The footer counters AGY draws are often absent on Claude Code, which signals
            // in-flight agents through dock rows / "waiting for N background agents" instead.
            if bg_total > 0 || crate::tmux::pane_has_running_subagents(&pane) {
                let _ = state
                    .store
                    .update_agent_session_status(&spec.entity_id, EntityStatus::WaitingOnSubagents);
                let _ = state
                    .store
                    .update_entity_status(&spec.entity_id, EntityStatus::WaitingOnSubagents);
                let _ = state.store.append_event(
                    "agent.status_changed",
                    Some(spec.entity_id.clone()),
                    spec.project_id.clone(),
                    json!({
                        "status": EntityStatus::WaitingOnSubagents,
                        "reconciled_from_tmux": true,
                        "background_active_count": bg_total,
                    }),
                );
                return (EntityStatus::WaitingOnSubagents, None, Some(pane));
            }
        }

        return (EntityStatus::Idle, None, Some(pane));
    }

    // Handle `NeedsInput`: verify whether an MCP ask_user/access_request is still pending OR
    // whether a live interactive permission dialog is still present in the tmux pane.
    // If the CLI prompt timed out, was answered in terminal, or disappeared, self-heal back
    // to `Working` (if busy) or `Idle` and notify clients to clear stale permission cards!
    if spec.status == EntityStatus::NeedsInput {
        if has_pending_agent_question_or_access(state, &spec.entity_id) {
            return (EntityStatus::NeedsInput, None, None);
        }
        let sess_name =
            crate::tmux::tmux_session_name(&spec.entity_id, spec.clawtree_session.as_deref());
        let pane_opt = crate::tmux::capture_pane_plain_for(
            &sess_name,
            spec.execution_target,
            spec.execution_distro.as_deref(),
        )
        .await
        .ok();
        if let Some(ref pane) = pane_opt {
            if let Some(prompt_info) = crate::tmux::detect_interactive_prompt_in_pane(pane) {
                return (EntityStatus::NeedsInput, Some(prompt_info), pane_opt);
            }
        }
        // Grace window right after status flipped to NeedsInput unless pane is clearly idle.
        let clearly_idle = pane_opt
            .as_deref()
            .map(pane_looks_idle_prompt)
            .unwrap_or(false);
        if age_secs < 2 && !clearly_idle {
            return (EntityStatus::NeedsInput, None, pane_opt);
        }
        let next_status = match pane_opt.as_deref() {
            Some(p) if pane_looks_busy(p) && !pane_looks_idle_prompt(p) => EntityStatus::Working,
            _ => EntityStatus::Idle,
        };
        let _ = state
            .store
            .update_agent_session_status(&spec.entity_id, next_status);
        let _ = state
            .store
            .update_entity_status(&spec.entity_id, next_status);
        let _ = state.store.append_event(
            "agent.interactive_prompt_cleared",
            Some(spec.entity_id.clone()),
            spec.project_id.clone(),
            json!({
                "agent_id": spec.entity_id,
                "status": next_status,
                "reason": "prompt_absent_in_tmux",
            }),
        );
        let _ = state.store.append_event(
            "agent.status_changed",
            Some(spec.entity_id.clone()),
            spec.project_id.clone(),
            json!({
                "status": next_status,
                "reconciled_from_tmux": true,
                "reason": "interactive_prompt_cleared",
            }),
        );
        return (next_status, None, pane_opt);
    }

    // Handle `WaitingOnSubagents`: if the main turn woke up reactively (busy chrome visible),
    // promote back to `Working`; otherwise verify whether any real background shells or subagents
    // are still active and heal back to `NeedsInput` or `Idle` once finished.
    if spec.status == EntityStatus::WaitingOnSubagents {
        let sess_name =
            crate::tmux::tmux_session_name(&spec.entity_id, spec.clawtree_session.as_deref());
        let pane_opt = crate::tmux::capture_pane_plain_for(
            &sess_name,
            spec.execution_target,
            spec.execution_distro.as_deref(),
        )
        .await
        .ok();
        if let Some(ref pane) = pane_opt {
            if let Some(prompt_info) = crate::tmux::detect_interactive_prompt_in_pane(pane) {
                let _ = state
                    .store
                    .update_agent_session_status(&spec.entity_id, EntityStatus::NeedsInput);
                let _ = state
                    .store
                    .update_entity_status(&spec.entity_id, EntityStatus::NeedsInput);
                let _ = state.store.append_event(
                    "agent.status_changed",
                    Some(spec.entity_id.clone()),
                    spec.project_id.clone(),
                    json!({ "status": EntityStatus::NeedsInput, "reconciled_from_tmux": true }),
                );
                return (EntityStatus::NeedsInput, Some(prompt_info), pane_opt);
            }
            if pane_looks_busy(pane) {
                let _ = state
                    .store
                    .update_agent_session_status(&spec.entity_id, EntityStatus::Working);
                let _ = state
                    .store
                    .update_entity_status(&spec.entity_id, EntityStatus::Working);
                let _ = state.store.append_event(
                    "agent.status_changed",
                    Some(spec.entity_id.clone()),
                    spec.project_id.clone(),
                    json!({ "status": EntityStatus::Working, "reconciled_from_tmux": true }),
                );
                return (EntityStatus::Working, None, pane_opt);
            }
        }
        // Parent turn is sitting at its prompt while background subagents run — if queued
        // prompts are waiting, drive the next one right away instead of stranding it until
        // every background task finishes.
        let has_runnable_queued = list_queued_prompts(&spec.entity_id)
            .iter()
            .any(|q| q.is_runnable());
        let live_pane_blocking = pane_opt
            .as_deref()
            .is_some_and(|p| crate::tmux::detect_interactive_prompt_in_pane(p).is_some());
        if has_runnable_queued
            && !is_turn_watcher_active(&spec.entity_id)
            && state.config.enable_local_agent_exec
            && !live_pane_blocking
            && dispatch_next_queued_prompt(state, spec)
        {
            return (EntityStatus::Working, None, pane_opt);
        }
        if age_secs < 3 {
            return (EntityStatus::WaitingOnSubagents, None, pane_opt);
        }
        let act = crate::tmux::collect_agent_background_activity(state, &spec.entity_id).await;
        if act.active_count > 0 {
            return (EntityStatus::WaitingOnSubagents, None, pane_opt);
        }
        // `collect_agent_background_activity` sees OS shells and child sessions; Claude Code's
        // own in-flight agents only ever show up on screen, so check the pane too before healing.
        if pane_opt
            .as_deref()
            .is_some_and(crate::tmux::pane_has_running_subagents)
        {
            return (EntityStatus::WaitingOnSubagents, None, pane_opt);
        }
        let (next_status, live_prompt) = match pane_opt.as_deref() {
            Some(pane) => match crate::tmux::detect_interactive_prompt_in_pane(pane) {
                Some(info) => (EntityStatus::NeedsInput, Some(info)),
                None => (EntityStatus::Idle, None),
            },
            None => (EntityStatus::Idle, None),
        };
        cancel_watcher(&spec.entity_id);
        let _ = state
            .store
            .update_agent_session_status(&spec.entity_id, next_status);
        let _ = state
            .store
            .update_entity_status(&spec.entity_id, next_status);
        let _ = state.store.append_event(
            "agent.status_changed",
            Some(spec.entity_id.clone()),
            spec.project_id.clone(),
            json!({
                "status": next_status,
                "reconciled_from_tmux": true,
                "background_activity": serde_json::Value::Null,
            }),
        );
        return (next_status, live_prompt, pane_opt);
    }

    let sess_name =
        crate::tmux::tmux_session_name(&spec.entity_id, spec.clawtree_session.as_deref());
    let Ok(pane) = crate::tmux::capture_pane_plain_for(
        &sess_name,
        spec.execution_target,
        spec.execution_distro.as_deref(),
    )
    .await
    else {
        // If tmux is completely gone/dormant and this Working state is stale, self-heal to Idle.
        if age_secs >= 15 && list_queued_prompts(&spec.entity_id).is_empty() {
            cancel_watcher(&spec.entity_id);
            let _ = state
                .store
                .update_agent_session_status(&spec.entity_id, EntityStatus::Idle);
            let _ = state
                .store
                .update_entity_status(&spec.entity_id, EntityStatus::Idle);
            let _ = state.store.append_event(
                "agent.status_changed",
                Some(spec.entity_id.clone()),
                spec.project_id.clone(),
                json!({
                    "status": EntityStatus::Idle,
                    "reconciled_from_tmux": true,
                    "reason": "tmux_unavailable",
                }),
            );
            return (EntityStatus::Idle, None, None);
        }
        return (EntityStatus::Working, None, None);
    };

    if let Some(prompt_info) = crate::tmux::detect_interactive_prompt_in_pane(&pane) {
        cancel_watcher(&spec.entity_id);
        let _ = state
            .store
            .update_agent_session_status(&spec.entity_id, EntityStatus::NeedsInput);
        let _ = state
            .store
            .update_entity_status(&spec.entity_id, EntityStatus::NeedsInput);
        let _ = state.store.append_event(
            "agent.status_changed",
            Some(spec.entity_id.clone()),
            spec.project_id.clone(),
            json!({ "status": EntityStatus::NeedsInput, "reconciled_from_tmux": true }),
        );
        return (EntityStatus::NeedsInput, Some(prompt_info), Some(pane));
    }

    // Grace window right after a prompt is submitted (or while an active turn watcher is
    // draining queued follow-ups) so tmux has time to render busy chrome before we ever
    // downgrade `Working` back to `Idle`.
    let has_runnable_queued = list_queued_prompts(&spec.entity_id)
        .iter()
        .any(|q| q.is_runnable());
    let watcher_active = is_turn_watcher_active(&spec.entity_id);
    if age_secs < 4 || (has_runnable_queued && watcher_active) {
        return (EntityStatus::Working, None, Some(pane));
    }

    if pane_looks_idle_prompt(&pane) {
        let runtime_turn = crate::transcript::runtime_jsonl_turn_state_async(state, spec).await;
        let jsonl_quiet = match runtime_turn {
            None => true,
            Some(ref ct) => {
                if ct.awaiting_tool_result {
                    // Long-running tool calls / steps can stay quiet in JSONL for >5s; only
                    // treat an unanswered tool_use as abandoned after 30s of silence + idle pane.
                    ct.mtime_age_ms >= 30_000
                } else {
                    ct.mtime_age_ms >= 1500
                }
            }
        };
        if jsonl_quiet {
            // If runnable queued prompts were stranded without an active watcher (e.g. after a
            // daemon restart or tmux-promoted Working state), pop and dispatch the next one now!
            if has_runnable_queued
                && !watcher_active
                && state.config.enable_local_agent_exec
                && dispatch_next_queued_prompt(state, spec)
            {
                return (EntityStatus::Working, None, Some(pane));
            }
            let has_dock_bg = matches!(spec.runtime, AgentRuntime::Agy | AgentRuntime::Claude)
                && (crate::tmux::parse_tui_background_dock(&pane).2 > 0
                    || crate::tmux::pane_has_running_subagents(&pane));
            let next_status = if has_dock_bg {
                EntityStatus::WaitingOnSubagents
            } else {
                EntityStatus::Idle
            };
            cancel_watcher(&spec.entity_id);
            let _ = state
                .store
                .update_agent_session_status(&spec.entity_id, next_status);
            let _ = state
                .store
                .update_entity_status(&spec.entity_id, next_status);
            let _ = state.store.append_event(
                "agent.status_changed",
                Some(spec.entity_id.clone()),
                spec.project_id.clone(),
                json!({ "status": next_status, "reconciled_from_tmux": true }),
            );
            return (next_status, None, Some(pane));
        }
    }

    (EntityStatus::Working, None, Some(pane))
}

/// Reconcile a session stuck in `EntityStatus::Working`, `EntityStatus::WaitingOnSubagents`,
/// or `EntityStatus::NeedsInput` against its live tmux pane, background activity & JSONL state.
/// Returns the authoritative status (updating SQLite and emitting `agent.status_changed` if healed).
pub async fn reconcile_working_status_from_tmux(
    state: &AppState,
    spec: &AgentSessionSpec,
) -> EntityStatus {
    reconcile_status_and_prompt_from_tmux(state, spec).await.0
}

/// Arm a background completion watcher for a session promoted to `WaitingOnSubagents`
/// outside the turn runner (e.g. via `/background` or ACP/tmux reconcile).
pub(crate) fn arm_bg_completion_watcher(state: AppState, agent_id: String) {
    let gen_id = current_watcher_gen(&agent_id);
    spawn_bg_completion_watcher(state, agent_id, gen_id);
}

fn bg_watcher_active_set() -> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};
    static ACTIVE: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    ACTIVE.get_or_init(|| Mutex::new(HashSet::new()))
}

struct BgWatcherGuard(String);

impl BgWatcherGuard {
    fn try_acquire(agent_id: &str) -> Option<Self> {
        let mut guard = bg_watcher_active_set()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if guard.insert(agent_id.to_string()) {
            Some(Self(agent_id.to_string()))
        } else {
            None
        }
    }
}

impl Drop for BgWatcherGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = bg_watcher_active_set().lock() {
            guard.remove(&self.0);
        }
    }
}

/// Poll an agent in `EntityStatus::WaitingOnSubagents` every few seconds until its background
/// shells / direct child subagents exit, then automatically heal its status back to `Idle`
/// (or `NeedsInput`). Stops immediately if superseded by a new prompt/interrupt (`gen_id`).
/// Deduplicated per `agent_id` so repeated triggers never stack parallel 3s polling loops.
fn spawn_bg_completion_watcher(state: AppState, agent_id: String, expected_gen: u64) {
    let Some(_guard) = BgWatcherGuard::try_acquire(&agent_id) else {
        return;
    };
    tokio::spawn(async move {
        let _guard = _guard;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30 * 60);
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            if current_watcher_gen(&agent_id) != expected_gen {
                return;
            }
            let Ok(spec) = state.store.get_agent_session(&agent_id) else {
                return;
            };
            if spec.status != EntityStatus::WaitingOnSubagents {
                return;
            }
            let next = reconcile_working_status_from_tmux(&state, &spec).await;
            if next != EntityStatus::WaitingOnSubagents {
                return;
            }
            if std::time::Instant::now() >= deadline {
                return;
            }
        }
    });
}

/// Normalize pane snapshots for stability comparison while preserving elapsed timers and token
/// counters for active parent turns, while ignoring background-subagent drawer ticks (below
/// the input prompt) and animating `Waiting for N background agents to finish` status glyphs
/// once the parent turn itself is no longer busy.
fn normalize_pane_for_stability(pane: &str) -> String {
    let busy = pane_looks_busy(pane);
    let raw_lines: Vec<&str> = pane.lines().map(str::trim_end).collect();
    let keep_end = if !busy {
        let bottom_up: Vec<&str> = raw_lines
            .iter()
            .rev()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .take(32)
            .collect();
        if let Some(prompt_idx_from_bottom) = find_active_tui_prompt_index(&bottom_up) {
            let mut seen_non_empty = 0usize;
            let mut cut = raw_lines.len();
            for (i, line) in raw_lines.iter().enumerate().rev() {
                if !line.trim().is_empty() {
                    if seen_non_empty == prompt_idx_from_bottom {
                        cut = i + 1;
                        break;
                    }
                    seen_non_empty += 1;
                }
            }
            cut
        } else {
            raw_lines.len()
        }
    } else {
        raw_lines.len()
    };

    let mut out = String::with_capacity(pane.len());
    for line in &raw_lines[..keep_end] {
        let trimmed = line.trim();
        if !busy && is_waiting_for_bg_agents_status_line(trimmed) {
            out.push_str("__waiting_for_bg_agents__");
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

/// Watch an already-running live tmux turn that has no turn watcher attached (e.g. after
/// daemon restart or direct terminal input) and automatically drain queued prompts as soon
/// as the pane returns to its idle prompt.
fn spawn_orphan_queue_drain_watcher(state: AppState, agent_id: String) {
    tokio::spawn(async move {
        if is_turn_watcher_active(&agent_id) {
            return;
        }
        let _guard = ActiveWatcherGuard::enter(&agent_id);
        let gen_id = {
            let mut guard = watcher_gen_map().lock().unwrap_or_else(|e| e.into_inner());
            let entry = guard.entry(agent_id.clone()).or_insert(0);
            *entry += 1;
            *entry
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30 * 60);
        let mut idle_ticks = 0u32;
        while std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
            if current_watcher_gen(&agent_id) != gen_id {
                return;
            }
            if !list_queued_prompts(&agent_id)
                .iter()
                .any(|q| q.is_runnable())
            {
                return;
            }
            let Ok(spec) = state.store.get_agent_session(&agent_id) else {
                return;
            };
            // ACP agents own no pane — ask `AcpManager` instead of scraping tmux, otherwise the
            // failed capture below would kill this watcher and strand the queue forever.
            let is_acp = spec.transport == metrodeck_protocol::AgentTransport::Acp;
            let (looks_idle, live_prompt_visible) = if is_acp {
                let has_perm = state.acp.has_pending_permission(&spec.entity_id).await;
                let has_turn = state.acp.has_active_turn(&spec.entity_id).await;
                let acp_status = state
                    .acp
                    .live_meta(&spec.entity_id)
                    .await
                    .and_then(|s| s.status);
                (
                    !has_turn && !has_perm && !matches!(acp_status, Some(EntityStatus::Working)),
                    has_perm || matches!(acp_status, Some(EntityStatus::NeedsInput)),
                )
            } else {
                let sess_name = crate::tmux::tmux_session_name(
                    &spec.entity_id,
                    spec.clawtree_session.as_deref(),
                );
                let Ok(pane) = crate::tmux::capture_pane_plain_for(
                    &sess_name,
                    spec.execution_target,
                    spec.execution_distro.as_deref(),
                )
                .await
                else {
                    return;
                };
                (
                    pane_looks_idle_prompt(&pane) && !pane_looks_busy(&pane),
                    crate::tmux::detect_interactive_prompt_in_pane(&pane).is_some(),
                )
            };
            if live_prompt_visible {
                return;
            }
            if looks_idle {
                // ACP turn completion is explicit, so there is no JSONL flush to wait out.
                let jsonl_quiet = is_acp || {
                    match crate::transcript::runtime_jsonl_turn_state_async(&state, &spec).await {
                        None => true,
                        Some(ref ct) => {
                            (!ct.awaiting_tool_result && ct.mtime_age_ms >= 1500)
                                || ct.mtime_age_ms >= 5000
                        }
                    }
                };
                if jsonl_quiet {
                    idle_ticks += 1;
                    if idle_ticks >= 2 {
                        let next_dispatch = {
                            let dispatch_lock = agent_prompt_dispatch_lock(&agent_id);
                            let _dispatch_guard = dispatch_lock.lock().await;
                            if current_watcher_gen(&agent_id) != gen_id {
                                return;
                            }
                            if let Some((next_item, remaining)) =
                                pop_next_runnable_queued_prompt_deferred_ack(&state, &agent_id)
                            {
                                let _ = emit_queue_updated(
                                    &state,
                                    &agent_id,
                                    spec.project_id.clone(),
                                    &remaining,
                                );
                                record_recent_dispatched_prompt(&agent_id, &next_item.prompt);
                                let _ = state
                                    .store
                                    .update_agent_session_status(&agent_id, EntityStatus::Working);
                                let _ = state
                                    .store
                                    .update_entity_status(&agent_id, EntityStatus::Working);
                                let _ = state.store.append_event(
                                    "agent.status_changed",
                                    Some(agent_id.clone()),
                                    spec.project_id.clone(),
                                    json!({ "agent_id": agent_id, "status": EntityStatus::Working }),
                                );
                                let ev_seq = state
                                    .store
                                    .append_event(
                                        "agent.prompted",
                                        Some(agent_id.clone()),
                                        spec.project_id.clone(),
                                        json!({
                                            "agent_id": agent_id,
                                            "sandbox_id": spec.sandbox_id,
                                            "prompt": next_item.prompt,
                                            "source": next_item.source,
                                            "forwarded_to_lockai": false,
                                            "local_exec_spawned": true,
                                            "dequeued_id": next_item.id,
                                        }),
                                    )
                                    .ok()
                                    .map(|ev| ev.seq);
                                maybe_record_prompt_receipt(
                                    &state,
                                    &agent_id,
                                    next_item.command_id.as_deref(),
                                    &next_item.prompt,
                                    ev_seq,
                                );
                                Some((next_item, ev_seq))
                            } else {
                                None
                            }
                        };
                        if let Some((next_item, ev_seq)) = next_dispatch {
                            // Keep `_guard` held across the handoff into `run_unified_agent_turn_with_checkpoint`
                            // so there is zero gap where `is_turn_watcher_active` drops to 0 and the
                            // SQLite checkpoint stays durable until delivery succeeds.
                            run_unified_agent_turn_with_checkpoint(
                                state,
                                agent_id,
                                next_item.prompt,
                                next_item.command_id,
                                ev_seq,
                                Some(next_item.id),
                                None,
                            )
                            .await;
                        }
                        return;
                    }
                } else {
                    idle_ticks = 0;
                }
            } else {
                idle_ticks = 0;
            }
        }
    });
}

const ACP_INFLIGHT_MAX_RESUME_ATTEMPTS: u32 = 2;
const ACP_INFLIGHT_MAX_AGE_SECS: i64 = 30 * 60;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct AcpInflightCheckpoint {
    agent_id: String,
    prompt: String,
    started_at: chrono::DateTime<Utc>,
    #[serde(default)]
    resume_attempts: u32,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct SignedAcpInflightCheckpoint {
    payload_json: String,
    hmac_sha256: String,
}

fn acp_inflight_safe_id(agent_id: &str) -> String {
    agent_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn acp_inflight_dir(state: &AppState) -> std::path::PathBuf {
    state.config.credentials_dir.join("_acp_inflight")
}

fn acp_inflight_path(state: &AppState, agent_id: &str) -> std::path::PathBuf {
    acp_inflight_dir(state).join(format!("{}.json", acp_inflight_safe_id(agent_id)))
}

/// Load or initialize the daemon's persistent 32-byte HMAC-SHA256 signing key for
/// `_acp_inflight` checkpoints (`<credentials_dir>/.acp_inflight_hmac.key`, mode `0600`).
fn acp_inflight_hmac_key(state: &AppState, create_if_missing: bool) -> Option<Vec<u8>> {
    use ring::rand::{SecureRandom, SystemRandom};

    let key_path = state.config.credentials_dir.join(".acp_inflight_hmac.key");
    if let Ok(meta) = std::fs::symlink_metadata(&key_path) {
        if meta.file_type().is_symlink() || !meta.is_file() {
            return None;
        }
        if let Ok(bytes) = std::fs::read(&key_path) {
            if bytes.len() >= 32 {
                return Some(bytes);
            }
        }
        return None;
    }
    if !create_if_missing {
        return None;
    }
    let mut key = vec![0u8; 32];
    if SystemRandom::new().fill(&mut key).is_err() {
        return None;
    }
    if crate::net_security::write_secret_file_atomic(&key_path, &key).is_err() {
        return None;
    }
    Some(key)
}

fn save_acp_inflight_checkpoint(
    state: &AppState,
    agent_id: &str,
    original_prompt: &str,
    resume_attempts: u32,
) {
    use base64::Engine as _;

    let dir = acp_inflight_dir(state);
    if let Ok(meta) = std::fs::symlink_metadata(&dir) {
        if meta.file_type().is_symlink() {
            return;
        }
    }
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let Some(secret_key) = acp_inflight_hmac_key(state, true) else {
        return;
    };
    let cp = AcpInflightCheckpoint {
        agent_id: agent_id.to_string(),
        prompt: original_prompt.to_string(),
        started_at: Utc::now(),
        resume_attempts,
    };
    let Ok(payload_json) = serde_json::to_string(&cp) else {
        return;
    };
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &secret_key);
    let sig = ring::hmac::sign(&key, payload_json.as_bytes());
    let envelope = SignedAcpInflightCheckpoint {
        payload_json,
        hmac_sha256: base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sig.as_ref()),
    };
    let path = acp_inflight_path(state, agent_id);
    if let Ok(body) = serde_json::to_string_pretty(&envelope) {
        let _ = crate::net_security::write_secret_file_atomic(&path, body.as_bytes());
    }
}

/// Remove any persisted in-flight ACP turn checkpoint (called on turn completion,
/// explicit user interrupt/cancel, transport switch, or session teardown).
pub fn clear_acp_inflight_checkpoint(state: &AppState, agent_id: &str) {
    let path = acp_inflight_path(state, agent_id);
    let _ = std::fs::remove_file(&path);
}

fn build_acp_resume_prompt(original_prompt: &str, has_conversation: bool) -> String {
    if has_conversation {
        format!(
            "[System: MetroDeck daemon restarted while you were working on the previous request. \
Inspect your current workspace/git status and continue finishing the task without redoing completed work.\n\
Original request:\n{original_prompt}]"
        )
    } else {
        original_prompt.to_string()
    }
}

/// On daemon startup, automatically resume any ACP turns that were actively mid-flight when the
/// daemon restarted (as well as any queued follow-up prompts waiting on an ACP session).
/// Bounded by `ACP_INFLIGHT_MAX_RESUME_ATTEMPTS` and `ACP_INFLIGHT_MAX_AGE_SECS` to avoid crash loops.
/// Security (SRV-R4-H8): Rejects symlinks, unsigned/tampered checkpoints (HMAC-SHA256), and
/// filename-vs-`agent_id` mismatches.
pub fn resume_interrupted_acp_turns(state: AppState) -> usize {
    use base64::Engine as _;

    if !state.config.enable_local_agent_exec {
        return 0;
    }

    let mut resumed_agents = std::collections::HashSet::<String>::new();
    let dir = acp_inflight_dir(&state);
    if let Ok(meta) = std::fs::symlink_metadata(&dir) {
        if meta.file_type().is_symlink() {
            return 0;
        }
    }
    let hmac_key = acp_inflight_hmac_key(&state, false)
        .map(|k| ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &k));
    if let Ok(entries) = std::fs::read_dir(&dir) {
        let now = Utc::now();
        for ent in entries.flatten() {
            let path = ent.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(meta) = std::fs::symlink_metadata(&path) {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    let _ = std::fs::remove_file(&path);
                    continue;
                }
            }
            let Some(ref key) = hmac_key else {
                let _ = std::fs::remove_file(&path);
                continue;
            };
            let Ok(raw) = std::fs::read_to_string(&path) else {
                let _ = std::fs::remove_file(&path);
                continue;
            };
            let Ok(envelope) = serde_json::from_str::<SignedAcpInflightCheckpoint>(&raw) else {
                let _ = std::fs::remove_file(&path);
                continue;
            };
            let Ok(sig_bytes) =
                base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(envelope.hmac_sha256.trim())
            else {
                let _ = std::fs::remove_file(&path);
                continue;
            };
            if ring::hmac::verify(key, envelope.payload_json.as_bytes(), &sig_bytes).is_err() {
                tracing::warn!(
                    path = %path.display(),
                    "rejecting tampered or invalidly signed ACP inflight checkpoint"
                );
                let _ = std::fs::remove_file(&path);
                continue;
            }
            let Ok(cp) = serde_json::from_str::<AcpInflightCheckpoint>(&envelope.payload_json)
            else {
                let _ = std::fs::remove_file(&path);
                continue;
            };
            let expected_stem = acp_inflight_safe_id(&cp.agent_id);
            if path.file_stem().and_then(|s| s.to_str()) != Some(expected_stem.as_str()) {
                tracing::warn!(
                    path = %path.display(),
                    agent_id = %cp.agent_id,
                    "rejecting ACP inflight checkpoint whose filename does not match safe_id(agent_id)"
                );
                let _ = std::fs::remove_file(&path);
                continue;
            }

            let age_secs = now.signed_duration_since(cp.started_at).num_seconds();
            if cp.resume_attempts >= ACP_INFLIGHT_MAX_RESUME_ATTEMPTS
                || age_secs > ACP_INFLIGHT_MAX_AGE_SECS
                || cp.prompt.trim().is_empty()
            {
                let _ = std::fs::remove_file(&path);
                continue;
            }

            let Ok(spec) = state.store.get_agent_session(&cp.agent_id) else {
                let _ = std::fs::remove_file(&path);
                continue;
            };
            if spec.transport != metrodeck_protocol::AgentTransport::Acp
                || spec.status == EntityStatus::Stopped
            {
                let _ = std::fs::remove_file(&path);
                continue;
            }

            let next_attempts = cp.resume_attempts + 1;
            let has_conv = spec
                .conversation_id
                .as_deref()
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);
            let resume_prompt = build_acp_resume_prompt(&cp.prompt, has_conv);

            save_acp_inflight_checkpoint(&state, &cp.agent_id, &cp.prompt, next_attempts);
            let _ = state
                .store
                .update_agent_session_status(&cp.agent_id, EntityStatus::Working);
            let _ = state
                .store
                .update_entity_status(&cp.agent_id, EntityStatus::Working);
            let _ = state.store.append_event(
                "agent.status_changed",
                Some(cp.agent_id.clone()),
                spec.project_id.clone(),
                json!({
                    "agent_id": cp.agent_id,
                    "status": EntityStatus::Working,
                    "transport": "acp",
                    "resumed_after_restart": true,
                    "resume_attempt": next_attempts,
                }),
            );
            let _ = state.store.append_event(
                "agent.output",
                Some(cp.agent_id.clone()),
                spec.project_id.clone(),
                json!({
                    "agent_id": cp.agent_id,
                    "output": "Daemon restarted mid-turn — automatically resuming interrupted ACP task…",
                    "ok": true,
                    "mode": "acp",
                    "resumed_after_restart": true,
                }),
            );

            tracing::info!(
                agent_id = %cp.agent_id,
                attempt = next_attempts,
                has_conversation = has_conv,
                "Resuming interrupted ACP turn after daemon restart"
            );

            resumed_agents.insert(cp.agent_id.clone());
            let bg_state = state.clone();
            let aid = cp.agent_id.clone();
            let orig = cp.prompt.clone();
            tokio::spawn(async move {
                let _active_watcher_guard = ActiveWatcherGuard::enter(&aid);
                run_acp_agent_turn_inner(
                    bg_state,
                    aid,
                    resume_prompt,
                    orig,
                    next_attempts,
                    None,
                    None,
                )
                .await;
            });
        }
    }

    // Also kick off any ACP sessions that have queued follow-up prompts waiting after restart
    if let Ok(all_specs) = state.store.list_agent_sessions() {
        for spec in all_specs {
            if spec.transport != metrodeck_protocol::AgentTransport::Acp
                || spec.status == EntityStatus::Stopped
                || resumed_agents.contains(&spec.entity_id)
            {
                continue;
            }
            if let Some((next_item, remaining)) =
                pop_next_runnable_queued_prompt(&state, &spec.entity_id)
            {
                let _ = emit_queue_updated(
                    &state,
                    &spec.entity_id,
                    spec.project_id.clone(),
                    &remaining,
                );
                record_recent_dispatched_prompt(&spec.entity_id, &next_item.prompt);
                let _ = state
                    .store
                    .update_agent_session_status(&spec.entity_id, EntityStatus::Working);
                let _ = state
                    .store
                    .update_entity_status(&spec.entity_id, EntityStatus::Working);
                let _ = state.store.append_event(
                    "agent.status_changed",
                    Some(spec.entity_id.clone()),
                    spec.project_id.clone(),
                    json!({ "agent_id": spec.entity_id, "status": EntityStatus::Working, "transport": "acp" }),
                );
                let ev_seq = state
                    .store
                    .append_event(
                        "agent.prompted",
                        Some(spec.entity_id.clone()),
                        spec.project_id.clone(),
                        json!({
                            "agent_id": spec.entity_id,
                            "sandbox_id": spec.sandbox_id,
                            "prompt": next_item.prompt,
                            "source": next_item.source,
                            "forwarded_to_lockai": false,
                            "local_exec_spawned": true,
                            "dequeued_id": next_item.id,
                        }),
                    )
                    .ok()
                    .map(|ev| ev.seq);
                maybe_record_prompt_receipt(
                    &state,
                    &spec.entity_id,
                    next_item.command_id.as_deref(),
                    &next_item.prompt,
                    ev_seq,
                );
                resumed_agents.insert(spec.entity_id.clone());
                let bg_state = state.clone();
                let aid = spec.entity_id.clone();
                let p = next_item.prompt;
                let cmd_id = next_item.command_id;
                tokio::spawn(async move {
                    let _active_watcher_guard = ActiveWatcherGuard::enter(&aid);
                    run_acp_agent_turn_inner(bg_state, aid, p.clone(), p, 0, cmd_id, ev_seq).await;
                });
            }
        }
    }

    resumed_agents.len()
}

async fn run_acp_agent_turn(
    state: AppState,
    agent_id: String,
    initial_prompt: String,
    initial_command_id: Option<String>,
    initial_prompted_seq: Option<i64>,
) {
    run_acp_agent_turn_inner(
        state,
        agent_id,
        initial_prompt.clone(),
        initial_prompt,
        0,
        initial_command_id,
        initial_prompted_seq,
    )
    .await;
}

async fn run_acp_agent_turn_inner(
    state: AppState,
    agent_id: String,
    initial_prompt: String,
    initial_original_prompt: String,
    initial_resume_attempts: u32,
    initial_command_id: Option<String>,
    initial_prompted_seq: Option<i64>,
) {
    let mut prompt = initial_prompt;
    let mut original_prompt = initial_original_prompt;
    let mut resume_attempts = initial_resume_attempts;
    let mut command_id = initial_command_id;
    let mut _prompted_seq = initial_prompted_seq;

    loop {
        let Ok(mut spec) = state.store.get_agent_session(&agent_id) else {
            clear_acp_inflight_checkpoint(&state, &agent_id);
            return;
        };
        let gen_id = {
            let mut guard = watcher_gen_map().lock().unwrap_or_else(|e| e.into_inner());
            let entry = guard.entry(agent_id.clone()).or_insert(0);
            *entry += 1;
            *entry
        };

        save_acp_inflight_checkpoint(&state, &agent_id, &original_prompt, resume_attempts);

        let effective_prompt = if let Some(notice) = take_pending_pipeline_mode_notice(&agent_id) {
            // Ensure the ACP child picks up the fresh AE_GIT_PIPELINE_MODE env & dynamic MCP instructions.
            state.acp.close_session(&agent_id).await;
            format!("{notice}\n\n{prompt}")
        } else {
            prompt.clone()
        };

        let started = std::time::Instant::now();
        let acp_res = state
            .acp
            .run_prompt_with_command_id(&state, &agent_id, &effective_prompt, command_id.as_deref())
            .await;
        let duration_seconds = started.elapsed().as_secs_f64();

        if current_watcher_gen(&agent_id) != gen_id {
            return;
        }
        clear_acp_inflight_checkpoint(&state, &agent_id);

        let (reply_text, ok, stop_reason) = match acp_res {
            Ok((text, reason)) => (text, true, reason),
            Err(err_msg) => {
                tracing::error!(
                    agent_id = %agent_id,
                    error = %err_msg,
                    "ACP turn execution failed"
                );
                let _ = state.store.append_event(
                    "agent.output",
                    Some(agent_id.clone()),
                    spec.project_id.clone(),
                    json!({
                        "agent_id": agent_id,
                        "output": format!("ACP execution error: {err_msg}"),
                        "ok": false,
                        "mode": "acp",
                    }),
                );
                (err_msg, false, "error".into())
            }
        };

        if ok {
            if let Some(int_id) = spec.integration_id.clone().or_else(|| {
                state
                    .store
                    .resolve_default_integration_for_runtime(&spec.runtime)
                    .ok()
                    .flatten()
                    .map(|i| i.id)
            }) {
                let (_, in_tok, out_tok, _, _, _) =
                    crate::usage::extract_usage_from_turn_output(None, &prompt, &reply_text);
                let _ = crate::usage::record_usage(
                    &state,
                    metrodeck_protocol::RecordUsageRequest {
                        integration_id: int_id,
                        agent_id: Some(agent_id.clone()),
                        project_id: spec.project_id.clone(),
                        model: spec.model.clone(),
                        input_tokens: in_tok,
                        output_tokens: out_tok,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                        cost_usd: None,
                        source: Some("acp_turn".into()),
                    },
                );
            }
        }

        if let Ok(fresh) = state.store.get_agent_session(&agent_id) {
            spec = fresh;
        }
        // A failed turn is NOT `NeedsInput`. That status means the agent is blocked on an
        // answer from the operator, so the UI offers no way to clear it and nothing heals it —
        // the session sits "waiting" on a question that does not exist. Only report NeedsInput
        // when a permission request really is outstanding; otherwise a failure is `Error`,
        // which still demands attention but does not pretend to be a question.
        // A finished turn is not a finished session. An agent can start background work — a
        // subagent, a detached shell, a spawned worker — say "I'll report back", and end its turn
        // with that work still running. Reporting `Idle` there tells the operator it is done and
        // presents the hand-off note as the answer.
        //
        // The tmux path has always caught this by scraping the pane for the CLI's agent dock,
        // which an ACP session has none of. What does work without one is the background
        // collector: `subagents/*.jsonl` on disk and spawned worker sessions in the store.
        let acp_bg_activity = if ok {
            Some(crate::tmux::collect_agent_background_activity(&state, &agent_id).await)
        } else {
            None
        };
        let next_status = if ok {
            if acp_bg_activity.as_ref().is_some_and(|a| a.active_count > 0) {
                EntityStatus::WaitingOnSubagents
            } else {
                EntityStatus::Idle
            }
        } else if state.acp.has_pending_permission(&agent_id).await {
            EntityStatus::NeedsInput
        } else {
            EntityStatus::Error
        };

        // BEFORE flipping SQLite/entity/live status to `Idle` or `WaitingOnSubagents`, pop any
        // next runnable queued prompt under `agent_prompt_dispatch_lock` + `watcher_gen` check
        // so tail-drain can never race `interrupt_agent` or a concurrent Force Send and lose an item.
        if ok
            && stop_reason != "cancelled"
            && matches!(
                next_status,
                EntityStatus::Idle | EntityStatus::WaitingOnSubagents
            )
        {
            let next_queued = {
                let dispatch_lock = agent_prompt_dispatch_lock(&agent_id);
                let _dispatch_guard = dispatch_lock.lock().await;
                if current_watcher_gen(&agent_id) != gen_id {
                    return;
                }
                pop_next_runnable_queued_prompt_deferred_ack(&state, &agent_id)
            };
            if let Some((next_item, remaining)) = next_queued {
                let _ = state.store.broadcast_ephemeral_event(
                    "agent.transcript_updated",
                    Some(agent_id.clone()),
                    spec.project_id.clone(),
                    json!({
                        "agent_id": agent_id,
                        "streaming": false,
                        "transport": "acp",
                        "duration_seconds": duration_seconds,
                    }),
                );
                let _ = emit_queue_updated(&state, &agent_id, spec.project_id.clone(), &remaining);
                record_recent_dispatched_prompt(&agent_id, &next_item.prompt);
                let _ = state
                    .store
                    .update_agent_session_status(&agent_id, EntityStatus::Working);
                let _ = state
                    .store
                    .update_entity_status(&agent_id, EntityStatus::Working);
                state
                    .acp
                    .set_live_status(&agent_id, EntityStatus::Working)
                    .await;
                let _ = state.store.append_event(
                    "agent.status_changed",
                    Some(agent_id.clone()),
                    spec.project_id.clone(),
                    json!({
                        "agent_id": agent_id,
                        "status": EntityStatus::Working,
                        "transport": "acp",
                    }),
                );
                let ev_seq = state
                    .store
                    .append_event(
                        "agent.prompted",
                        Some(agent_id.clone()),
                        spec.project_id.clone(),
                        json!({
                            "agent_id": agent_id,
                            "sandbox_id": spec.sandbox_id,
                            "prompt": next_item.prompt,
                            "source": next_item.source,
                            "forwarded_to_lockai": false,
                            "local_exec_spawned": true,
                            "dequeued_id": next_item.id,
                        }),
                    )
                    .ok()
                    .map(|ev| ev.seq);
                maybe_record_prompt_receipt(
                    &state,
                    &agent_id,
                    next_item.command_id.as_deref(),
                    &next_item.prompt,
                    ev_seq,
                );
                // Persist ACP in-flight checkpoint before releasing the deferred queue checkpoint.
                save_acp_inflight_checkpoint(
                    &state,
                    &agent_id,
                    &next_item.prompt,
                    0,
                );
                ack_inflight_delivery_checkpoint(&state, Some(&next_item.id));
                prompt = next_item.prompt.clone();
                original_prompt = next_item.prompt;
                command_id = next_item.command_id;
                _prompted_seq = ev_seq;
                resume_attempts = 0;
                continue;
            }
        }

        let _ = state
            .store
            .update_agent_session_status(&agent_id, next_status);
        let _ = state.store.update_entity_status(&agent_id, next_status);
        // Keep the live ACP stream in step with the decision recorded above: a turn that failed
        // leaves SQLite on `NeedsInput`, and a live handle still reporting `Idle` would make the
        // sidebar and chat disagree about the same session.
        state.acp.set_live_status(&agent_id, next_status).await;

        let _ = state.store.append_event(
            "agent.status_changed",
            Some(agent_id.clone()),
            spec.project_id.clone(),
            json!({
                "agent_id": agent_id,
                "status": next_status,
                "transport": "acp",
                "stop_reason": stop_reason,
                "background_activity": acp_bg_activity,
            }),
        );
        // Without this the session would sit in `WaitingOnSubagents` until something else
        // happened to reconcile it. The tmux path arms the same watcher for the same reason.
        if next_status == EntityStatus::WaitingOnSubagents {
            spawn_bg_completion_watcher(state.clone(), agent_id.clone(), gen_id);
        }
        let _ = state.store.broadcast_ephemeral_event(
            "agent.transcript_updated",
            Some(agent_id.clone()),
            spec.project_id.clone(),
            json!({
                "agent_id": agent_id,
                "streaming": false,
                "transport": "acp",
                "duration_seconds": duration_seconds,
            }),
        );
        if !ok && stop_reason != "cancelled" {
            let fail_reason = format!("ACP turn failed (stop_reason={stop_reason})");
            notify_sender_of_delivery_failure(&state, &spec, &original_prompt, None, &fail_reason)
                .await;
        }
        return;
    }
}

/// Minimum JSONL quiet window (ms) before declaring a tmux turn finished.
/// When the pane is already back at its idle prompt AND the CLI has already committed a terminal
/// stop reason (`end_turn`/`DONE`), 250ms is plenty; otherwise wait 600ms so trailing flushes land.
pub(crate) fn jsonl_settle_quiet_ms(
    ct: &crate::transcript::ClaudeJsonlTurnState,
    idle_prompt_now: bool,
) -> u64 {
    if idle_prompt_now
        && !ct.awaiting_tool_result
        && crate::transcript::is_terminal_claude_stop_reason(ct.last_stop_reason.as_deref())
    {
        250
    } else {
        600
    }
}

/// Runtime-aware JSONL settle window. AGY's background executor needs slightly longer after
/// writing `PLANNER_RESPONSE (DONE)` before accepting the next `USER_INPUT` without rejecting
/// with `executor has not processed the previous input yet`.
pub(crate) fn jsonl_settle_quiet_ms_for_runtime(
    runtime: &AgentRuntime,
    ct: &crate::transcript::ClaudeJsonlTurnState,
    idle_prompt_now: bool,
) -> u64 {
    if matches!(runtime, AgentRuntime::Agy) {
        if idle_prompt_now
            && !ct.awaiting_tool_result
            && crate::transcript::is_terminal_claude_stop_reason(ct.last_stop_reason.as_deref())
        {
            900
        } else {
            1200
        }
    } else {
        jsonl_settle_quiet_ms(ct, idle_prompt_now)
    }
}

/// Inputs for deciding whether a live tmux turn has genuinely completed and settled.
#[derive(Debug, Clone)]
pub(crate) struct TmuxTurnCompletionCheck<'a> {
    pub runtime: &'a AgentRuntime,
    pub saw_change: bool,
    pub saw_busy: bool,
    pub saw_jsonl_growth: bool,
    pub has_non_echo_delta: bool,
    pub idle_prompt_now: bool,
    pub stable_ticks: u32,
    pub elapsed_ms: u64,
    pub runtime_turn: Option<&'a crate::transcript::ClaudeJsonlTurnState>,
}

/// Pure decision function for tmux turn completion.
///
/// Prevents two real-world AGY failure modes:
/// 1. **Stale terminal JSONL from Turn N-1**: `transcript.jsonl` still ends with the previous
///    turn's `PLANNER_RESPONSE (DONE)` until AGY flushes the new `USER_INPUT`. Requiring
///    `saw_jsonl_growth` before trusting `has_fresh_terminal_jsonl` stops Turn N from declaring
///    victory at 700ms and pasting Turn N+1 straight into AGY's busy executor.
/// 2. **Prompt-echo-only startup beat**: pasting a prompt mutates the pane immediately (`saw_change`),
///    before AGY draws its spinner or writes JSONL. On AGY, wait up to 5s / 6 stable ticks before
///    concluding an unstarted turn finished with no output.
pub(crate) fn should_complete_tmux_turn(input: &TmuxTurnCompletionCheck<'_>) -> bool {
    let is_agy = matches!(input.runtime, AgentRuntime::Agy);
    let has_fresh_terminal_jsonl = input.saw_jsonl_growth
        && input.runtime_turn.is_some_and(|ct| {
            !ct.awaiting_tool_result
                && crate::transcript::is_terminal_claude_stop_reason(
                    ct.last_stop_reason.as_deref(),
                )
        });

    if input.saw_change {
        let agy_unstarted = is_agy
            && !input.saw_busy
            && !input.saw_jsonl_growth
            && !input.has_non_echo_delta;
        if agy_unstarted && (input.elapsed_ms < 5_000 || input.stable_ticks < 6) {
            return false;
        }

        let required = if input.idle_prompt_now && has_fresh_terminal_jsonl {
            if is_agy { 2 } else { 1 }
        } else if input.idle_prompt_now {
            if is_agy { 3 } else { 2 }
        } else {
            4
        };
        if input.stable_ticks < required {
            return false;
        }
        if let Some(ct) = input.runtime_turn {
            let quiet_ms =
                jsonl_settle_quiet_ms_for_runtime(input.runtime, ct, input.idle_prompt_now);
            if ct.mtime_age_ms < quiet_ms {
                return false;
            }
        }
        true
    } else if input.elapsed_ms >= 20_000 {
        if let Some(ct) = input.runtime_turn {
            let quiet_ms =
                jsonl_settle_quiet_ms_for_runtime(input.runtime, ct, input.idle_prompt_now);
            if ct.mtime_age_ms < quiet_ms {
                return false;
            }
        }
        true
    } else {
        false
    }
}

/// After sending `Escape` / `Ctrl+C` (either for an immediate steer OR a standalone Stop right
/// before a fast follow-up prompt), wait until the TUI's active turn chrome actually clears
/// (bounded so we never stall) instead of pasting blindly into an aborting TUI.
async fn wait_after_interrupt_before_paste(spec: &AgentSessionSpec) {
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    if spec.transport == metrodeck_protocol::AgentTransport::Acp {
        return;
    }
    let is_agy = matches!(spec.runtime, AgentRuntime::Agy);
    let is_claude = matches!(spec.runtime, AgentRuntime::Claude);
    let max_polls = if is_agy || is_claude { 12 } else { 6 };
    let sess_name =
        crate::tmux::tmux_session_name(&spec.entity_id, spec.clawtree_session.as_deref());
    for _ in 0..max_polls {
        let Ok(pane) = crate::tmux::capture_pane_plain_for(
            &sess_name,
            spec.execution_target,
            spec.execution_distro.as_deref(),
        )
        .await
        else {
            break;
        };
        if !pane_looks_busy(&pane) {
            if is_agy {
                tokio::time::sleep(std::time::Duration::from_millis(350)).await;
            } else if is_claude {
                tokio::time::sleep(std::time::Duration::from_millis(220)).await;
            }
            crate::tmux::clear_recent_interrupt(&spec.entity_id);
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(180)).await;
    }
}

enum ExecutorRetryWaitOutcome {
    Ready,
    Superseded,
    InteractivePrompt(metrodeck_protocol::InteractivePromptInfo),
    TimedOut,
}

/// Wait for an AGY/tmux executor that rejected input with `executor has not processed the previous
/// input yet` to genuinely finish its in-flight turn and settle before retrying delivery.
async fn wait_for_executor_ready_for_retry(
    state: &AppState,
    spec: &AgentSessionSpec,
    session_name: &str,
    gen_id: u64,
    attempt: u32,
) -> ExecutorRetryWaitOutcome {
    let min_backoff_ms = (1200u64 + (attempt as u64).saturating_mul(600)).min(3000);
    let start = std::time::Instant::now();
    let max_wait = std::time::Duration::from_secs(90);
    let mut prev_norm = String::new();
    let mut quiet_ticks: u32 = 0;

    while start.elapsed() < max_wait {
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        if current_watcher_gen(&spec.entity_id) != gen_id {
            return ExecutorRetryWaitOutcome::Superseded;
        }
        let Ok(pane) = crate::tmux::capture_pane_plain_for(
            session_name,
            spec.execution_target,
            spec.execution_distro.as_deref(),
        )
        .await
        else {
            return ExecutorRetryWaitOutcome::TimedOut;
        };
        if let Some(info) = crate::tmux::detect_interactive_prompt_in_pane(&pane) {
            return ExecutorRetryWaitOutcome::InteractivePrompt(info);
        }
        let norm = normalize_pane_for_stability(&pane);
        let pane_changed = norm != prev_norm;
        if pane_changed {
            prev_norm = norm;
            quiet_ticks = 0;
            continue;
        }
        if pane_looks_busy(&pane) {
            quiet_ticks = 0;
            continue;
        }
        if let Some(ct) = crate::transcript::runtime_jsonl_turn_state_async(state, spec).await {
            if ct.awaiting_tool_result
                || ct.last_stop_reason.as_deref() == Some("tool_use")
                || ct.mtime_age_ms < 1200
            {
                quiet_ticks = 0;
                continue;
            }
        }
        quiet_ticks += 1;
        if start.elapsed().as_millis() as u64 >= min_backoff_ms && quiet_ticks >= 3 {
            return ExecutorRetryWaitOutcome::Ready;
        }
    }

    ExecutorRetryWaitOutcome::TimedOut
}

enum CliStartupWaitOutcome {
    Ready,
    Superseded,
    InteractivePrompt(metrodeck_protocol::InteractivePromptInfo),
    CliExited,
    TimedOut,
}

/// Wait for a freshly spawned or cold-resumed agent CLI (e.g. AGY hydrating a large conversation
/// under disk contention) to finish mounting its interactive TUI prompt before pasting any
/// keystrokes. Checks process liveness periodically so an actual crash fails fast, auto-accepts
/// Claude's YOLO bypass dialog when `yolo_enabled`, and emits lightweight startup activity pulses
/// so the UI reflects progress rather than looking frozen.
async fn wait_for_cli_startup_ready(
    state: &AppState,
    spec: &AgentSessionSpec,
    session_name: &str,
    gen_id: u64,
    yolo_enabled: bool,
) -> CliStartupWaitOutcome {
    let start = std::time::Instant::now();
    let max_wait = std::time::Duration::from_secs(360);
    let exact_target = format!("={session_name}:");
    let mut last_pulse = std::time::Instant::now()
        .checked_sub(std::time::Duration::from_secs(5))
        .unwrap_or_else(std::time::Instant::now);
    let mut last_alive_check = std::time::Instant::now();

    while start.elapsed() < max_wait {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        if current_watcher_gen(&spec.entity_id) != gen_id {
            return CliStartupWaitOutcome::Superseded;
        }
        let Ok(pane) = crate::tmux::capture_pane_plain_for(
            session_name,
            spec.execution_target,
            spec.execution_distro.as_deref(),
        )
        .await
        else {
            return CliStartupWaitOutcome::CliExited;
        };

        if yolo_enabled
            && matches!(spec.runtime, AgentRuntime::Claude)
            && crate::tmux::maybe_accept_claude_yolo_dialog(
                session_name,
                &exact_target,
                spec.execution_target,
                spec.execution_distro.as_deref(),
                &pane,
            )
            .await
        {
            continue;
        }

        if crate::tmux::pane_looks_ready_for_input_for_runtime(&pane, &spec.runtime) {
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            return CliStartupWaitOutcome::Ready;
        }

        if let Some(info) = crate::tmux::detect_interactive_prompt_in_pane(&pane) {
            return CliStartupWaitOutcome::InteractivePrompt(info);
        }

        if last_alive_check.elapsed() >= std::time::Duration::from_secs(4) {
            last_alive_check = std::time::Instant::now();
            if !crate::tmux::is_session_cli_still_alive(
                session_name,
                &spec.runtime,
                spec.execution_target,
                spec.execution_distro.as_deref(),
            )
            .await
            {
                return CliStartupWaitOutcome::CliExited;
            }
        }

        if last_pulse.elapsed() >= std::time::Duration::from_secs(2) {
            last_pulse = std::time::Instant::now();
            let elapsed_s = start.elapsed().as_secs();
            let label = format!("Starting {} ({elapsed_s}s)…", spec.runtime.default_command());
            let _ = state.store.broadcast_ephemeral_event(
                "agent.transcript_updated",
                Some(spec.entity_id.clone()),
                spec.project_id.clone(),
                json!({
                    "agent_id": spec.entity_id,
                    "streaming": true,
                    "activity": {
                        "kind": "starting",
                        "label": label,
                    },
                }),
            );
        }
    }

    CliStartupWaitOutcome::TimedOut
}

/// Option A (Unified Tmux): When `tmux` is available on the host, every prompt from Chat/Voice/Mobile
/// is delivered directly into the agent's single persistent `tmux` session so Chat and Tmux are
/// always two views of the exact same live session. Automatically drains queued follow-up prompts
/// in FIFO order when each turn completes normally and drives `/goal` autonomous continuation loops.
async fn run_unified_agent_turn(
    state: AppState,
    agent_id: String,
    initial_prompt: String,
    initial_command_id: Option<String>,
    initial_prompted_seq: Option<i64>,
) {
    run_unified_agent_turn_with_checkpoint(
        state,
        agent_id,
        initial_prompt,
        initial_command_id,
        initial_prompted_seq,
        None,
        None,
    )
    .await;
}

async fn run_unified_agent_turn_with_checkpoint(
    state: AppState,
    agent_id: String,
    initial_prompt: String,
    initial_command_id: Option<String>,
    initial_prompted_seq: Option<i64>,
    mut inflight_checkpoint_id: Option<String>,
    mut sender_entity_id: Option<String>,
) {
    const MAX_EXECUTOR_BUSY_RETRIES: u32 = 4;

    let _active_watcher_guard = ActiveWatcherGuard::enter(&agent_id);
    let init_spec = state.store.get_agent_session(&agent_id).ok();
    if init_spec
        .as_ref()
        .map(|s| s.transport == metrodeck_protocol::AgentTransport::Acp)
        .unwrap_or(false)
    {
        // ACP maintains its own durable `acp_inflight_checkpoint`; clear the queue checkpoint
        // right as ACP takes ownership.
        ack_inflight_delivery_checkpoint(&state, inflight_checkpoint_id.as_deref());
        run_acp_agent_turn(
            state,
            agent_id,
            initial_prompt,
            initial_command_id,
            initial_prompted_seq,
        )
        .await;
        return;
    }
    let (init_target, init_distro) = init_spec
        .map(|s| (s.execution_target, s.execution_distro))
        .unwrap_or((metrodeck_protocol::SessionExecutionTarget::Native, None));
    if !crate::tmux::tmux_available_for(init_target, init_distro.as_deref()).await {
        ack_inflight_delivery_checkpoint(&state, inflight_checkpoint_id.as_deref());
        run_local_agent_turn(state, agent_id, initial_prompt).await;
        return;
    }

    let mut prompt = initial_prompt;
    let mut command_id = initial_command_id;
    let mut prompted_seq = initial_prompted_seq;
    let mut pending_effective_prompt: Option<String> = None;
    let mut executor_busy_retries: u32 = 0;
    let mut cli_startup_waits: u32 = 0;

    loop {
        let Ok(mut spec) = state.store.get_agent_session(&agent_id) else {
            return;
        };

        let gen_id = {
            let mut guard = watcher_gen_map().lock().unwrap_or_else(|e| e.into_inner());
            let entry = guard.entry(agent_id.clone()).or_insert(0);
            *entry += 1;
            *entry
        };

        let effective_prompt = match pending_effective_prompt.take() {
            Some(ep) => ep,
            None => {
                if let Some(notice) = take_pending_pipeline_mode_notice(&agent_id) {
                    format!("{notice}\n\n{prompt}")
                } else {
                    prompt.clone()
                }
            }
        };

        // Snapshot JSONL stamp BEFORE pasting so we can distinguish fresh turn output from a
        // previous turn's stale `PLANNER_RESPONSE (DONE)` / `end_turn` record.
        let initial_jsonl_stamp =
            crate::transcript::runtime_jsonl_file_stamp_async(&state, &spec).await;

        let send_res = match crate::tmux::send_prompt_to_tmux(&state, &agent_id, &effective_prompt).await {
            Ok(res) => Ok(res),
            Err(first_err)
                if crate::tmux::is_tmux_executor_busy_error(&first_err)
                    || crate::tmux::is_tmux_cli_starting_error(&first_err) =>
            {
                Err(first_err)
            }
            Err(first_err) => {
                // Retry once after a brief beat in case tmux was mid-recreation.
                // NEVER silently fall back to headless `run_local_agent_turn` when tmux is active,
                // as spawning a competing `claude -p --resume` outside tmux splits Chat from Tmux
                // and auto-declines interactive tool permissions.
                tracing::warn!(
                    agent_id = %agent_id,
                    error = %first_err,
                    "tmux prompt delivery failed; retrying once"
                );
                tokio::time::sleep(std::time::Duration::from_millis(450)).await;
                crate::tmux::send_prompt_to_tmux(&state, &agent_id, &effective_prompt).await
            }
        };
        let (session_name, before, _created) = match send_res {
            Ok(res) => {
                // Delivery into live tmux succeeded — now safe to delete the durable in-flight checkpoint.
                ack_inflight_delivery_checkpoint(&state, inflight_checkpoint_id.take().as_deref());
                res
            }
            Err(err_msg) if crate::tmux::is_tmux_cli_starting_error(&err_msg) => {
                let sess_name = crate::tmux::tmux_session_name(
                    &agent_id,
                    spec.clawtree_session.as_deref(),
                );
                let yolo_enabled = spec.yolo
                    || spec.permission_mode.as_deref() == Some("yolo")
                    || state
                        .store
                        .get_entity(&agent_id)
                        .ok()
                        .and_then(|e| e.attributes.get("yolo").and_then(|v| v.as_bool()))
                        .unwrap_or(false);
                if cli_startup_waits < 2 {
                    cli_startup_waits += 1;
                    tracing::info!(
                        agent_id = %agent_id,
                        attempt = cli_startup_waits,
                        error = %err_msg,
                        "agent CLI still starting up during prompt delivery; waiting for TUI prompt to mount"
                    );
                    match wait_for_cli_startup_ready(
                        &state,
                        &spec,
                        &sess_name,
                        gen_id,
                        yolo_enabled,
                    )
                    .await
                    {
                        CliStartupWaitOutcome::Ready => {
                            pending_effective_prompt = Some(effective_prompt);
                            continue;
                        }
                        CliStartupWaitOutcome::Superseded => {
                            emit_prompt_retracted(
                                &state,
                                &agent_id,
                                spec.project_id.clone(),
                                prompted_seq,
                            );
                            ack_inflight_delivery_checkpoint(
                                &state,
                                inflight_checkpoint_id.take().as_deref(),
                            );
                            let is_stopped = state
                                .store
                                .get_agent_session(&agent_id)
                                .map(|s| s.status == EntityStatus::Stopped)
                                .unwrap_or(true);
                            if !is_stopped {
                                let (_, items) = push_front_queued_prompt_with_command_id(
                                    &state,
                                    &agent_id,
                                    prompt,
                                    "retry_deferred".into(),
                                    command_id,
                                );
                                let _ = emit_queue_updated(
                                    &state,
                                    &agent_id,
                                    spec.project_id.clone(),
                                    &items,
                                );
                            }
                            return;
                        }
                        CliStartupWaitOutcome::InteractivePrompt(prompt_info) => {
                            emit_prompt_retracted(
                                &state,
                                &agent_id,
                                spec.project_id.clone(),
                                prompted_seq,
                            );
                            ack_inflight_delivery_checkpoint(
                                &state,
                                inflight_checkpoint_id.take().as_deref(),
                            );
                            let (_, items) = push_front_queued_prompt_with_command_id(
                                &state,
                                &agent_id,
                                prompt,
                                "retry_deferred".into(),
                                command_id,
                            );
                            let _ = emit_queue_updated(
                                &state,
                                &agent_id,
                                spec.project_id.clone(),
                                &items,
                            );
                            let _ = state
                                .store
                                .update_agent_session_status(&agent_id, EntityStatus::NeedsInput);
                            let _ = state
                                .store
                                .update_entity_status(&agent_id, EntityStatus::NeedsInput);
                            let _ = state.store.append_event(
                                "agent.interactive_prompt",
                                Some(agent_id.clone()),
                                spec.project_id.clone(),
                                json!({
                                    "agent_id": agent_id,
                                    "prompt": prompt_info,
                                    "kind": prompt_info.kind,
                                    "prompt_text": prompt_info.prompt_text,
                                    "options": prompt_info.options,
                                    "tool_name": prompt_info.tool_name,
                                }),
                            );
                            let _ = state.store.append_event(
                                "agent.status_changed",
                                Some(agent_id),
                                spec.project_id,
                                json!({ "status": EntityStatus::NeedsInput }),
                            );
                            return;
                        }
                        CliStartupWaitOutcome::CliExited | CliStartupWaitOutcome::TimedOut => {}
                    }
                }
                tracing::error!(
                    agent_id = %agent_id,
                    error = %err_msg,
                    "agent CLI did not become ready during startup wait; preserving prompt at front of queue"
                );
                emit_prompt_retracted(
                    &state,
                    &agent_id,
                    spec.project_id.clone(),
                    prompted_seq,
                );
                ack_inflight_delivery_checkpoint(&state, inflight_checkpoint_id.take().as_deref());
                let is_stopped = state
                    .store
                    .get_agent_session(&agent_id)
                    .map(|s| s.status == EntityStatus::Stopped)
                    .unwrap_or(true);
                if !is_stopped {
                    let (_, items) = push_front_queued_prompt_with_command_id(
                        &state,
                        &agent_id,
                        prompt.clone(),
                        "delivery_failed".into(),
                        command_id,
                    );
                    let _ = emit_queue_updated(&state, &agent_id, spec.project_id.clone(), &items);
                }
                let _ = state
                    .store
                    .update_agent_session_status(&agent_id, EntityStatus::NeedsInput);
                let _ = state
                    .store
                    .update_entity_status(&agent_id, EntityStatus::NeedsInput);
                let _ = state.store.append_event(
                    "agent.status_changed",
                    Some(agent_id.clone()),
                    spec.project_id.clone(),
                    json!({ "status": EntityStatus::NeedsInput, "reason": "cli_startup_timeout" }),
                );
                notify_sender_of_delivery_failure(
                    &state,
                    &spec,
                    &prompt,
                    sender_entity_id.take().as_deref(),
                    &err_msg,
                )
                .await;
                return;
            }
            Err(err_msg) if crate::tmux::is_tmux_executor_busy_error(&err_msg) => {
                let sess_name = crate::tmux::tmux_session_name(
                    &agent_id,
                    spec.clawtree_session.as_deref(),
                );
                if executor_busy_retries < MAX_EXECUTOR_BUSY_RETRIES {
                    executor_busy_retries += 1;
                    tracing::warn!(
                        agent_id = %agent_id,
                        attempt = executor_busy_retries,
                        max_attempts = MAX_EXECUTOR_BUSY_RETRIES,
                        error = %err_msg,
                        "AGY executor busy during prompt delivery; waiting for prior turn to finish before retrying"
                    );
                    match wait_for_executor_ready_for_retry(
                        &state,
                        &spec,
                        &sess_name,
                        gen_id,
                        executor_busy_retries,
                    )
                    .await
                    {
                        ExecutorRetryWaitOutcome::Ready => {
                            pending_effective_prompt = Some(effective_prompt);
                            continue;
                        }
                        ExecutorRetryWaitOutcome::Superseded => {
                            emit_prompt_retracted(
                                &state,
                                &agent_id,
                                spec.project_id.clone(),
                                prompted_seq,
                            );
                            ack_inflight_delivery_checkpoint(
                                &state,
                                inflight_checkpoint_id.take().as_deref(),
                            );
                            let is_stopped = state
                                .store
                                .get_agent_session(&agent_id)
                                .map(|s| s.status == EntityStatus::Stopped)
                                .unwrap_or(true);
                            if !is_stopped {
                                let (_, items) = push_front_queued_prompt_with_command_id(
                                    &state,
                                    &agent_id,
                                    prompt,
                                    "retry_deferred".into(),
                                    command_id,
                                );
                                let _ = emit_queue_updated(
                                    &state,
                                    &agent_id,
                                    spec.project_id.clone(),
                                    &items,
                                );
                            }
                            return;
                        }
                        ExecutorRetryWaitOutcome::InteractivePrompt(prompt_info) => {
                            emit_prompt_retracted(
                                &state,
                                &agent_id,
                                spec.project_id.clone(),
                                prompted_seq,
                            );
                            let (_, items) = push_front_queued_prompt_with_command_id(
                                &state,
                                &agent_id,
                                prompt,
                                "retry_deferred".into(),
                                command_id,
                            );
                            let _ = emit_queue_updated(
                                &state,
                                &agent_id,
                                spec.project_id.clone(),
                                &items,
                            );
                            let _ = state
                                .store
                                .update_agent_session_status(&agent_id, EntityStatus::NeedsInput);
                            let _ = state
                                .store
                                .update_entity_status(&agent_id, EntityStatus::NeedsInput);
                            let _ = state.store.append_event(
                                "agent.interactive_prompt",
                                Some(agent_id.clone()),
                                spec.project_id.clone(),
                                json!({
                                    "agent_id": agent_id,
                                    "prompt": prompt_info,
                                    "kind": prompt_info.kind,
                                    "prompt_text": prompt_info.prompt_text,
                                    "options": prompt_info.options,
                                    "tool_name": prompt_info.tool_name,
                                }),
                            );
                            let _ = state.store.append_event(
                                "agent.status_changed",
                                Some(agent_id),
                                spec.project_id,
                                json!({ "status": EntityStatus::NeedsInput }),
                            );
                            return;
                        }
                        ExecutorRetryWaitOutcome::TimedOut => {}
                    }
                }
                tracing::error!(
                    agent_id = %agent_id,
                    attempts = executor_busy_retries,
                    error = %err_msg,
                    "AGY executor remained busy after retries; preserving prompt at front of queue"
                );
                emit_prompt_retracted(
                    &state,
                    &agent_id,
                    spec.project_id.clone(),
                    prompted_seq,
                );
                ack_inflight_delivery_checkpoint(&state, inflight_checkpoint_id.take().as_deref());
                let (_, items) = push_front_queued_prompt_with_command_id(
                    &state,
                    &agent_id,
                    prompt,
                    "retry_deferred".into(),
                    command_id,
                );
                let _ = emit_queue_updated(&state, &agent_id, spec.project_id.clone(), &items);
                let _ = state
                    .store
                    .update_agent_session_status(&agent_id, EntityStatus::Idle);
                let _ = state
                    .store
                    .update_entity_status(&agent_id, EntityStatus::Idle);
                let _ = state.store.append_event(
                    "agent.status_changed",
                    Some(agent_id),
                    spec.project_id,
                    json!({ "status": EntityStatus::Idle, "reason": "executor_busy_requeued" }),
                );
                return;
            }
            Err(err_msg) => {
                tracing::error!(
                    agent_id = %agent_id,
                    error = %err_msg,
                    "tmux prompt delivery failed after retry; preserving prompt at front of queue"
                );
                emit_prompt_retracted(
                    &state,
                    &agent_id,
                    spec.project_id.clone(),
                    prompted_seq,
                );
                let is_stopped = state
                    .store
                    .get_agent_session(&agent_id)
                    .map(|s| s.status == EntityStatus::Stopped)
                    .unwrap_or(true);
                if !is_stopped {
                    let (_, items) = push_front_queued_prompt_with_command_id(
                        &state,
                        &agent_id,
                        prompt.clone(),
                        "delivery_failed".into(),
                        command_id,
                    );
                    let _ = emit_queue_updated(&state, &agent_id, spec.project_id.clone(), &items);
                }
                ack_inflight_delivery_checkpoint(&state, inflight_checkpoint_id.take().as_deref());
                let _ = state
                    .store
                    .update_agent_session_status(&agent_id, EntityStatus::NeedsInput);
                let _ = state
                    .store
                    .update_entity_status(&agent_id, EntityStatus::NeedsInput);
                let _ = state.store.append_event(
                    "agent.output",
                    Some(agent_id.clone()),
                    spec.project_id.clone(),
                    json!({
                        "agent_id": agent_id,
                        "output": format!("Failed to deliver prompt to live tmux session (preserved in queue): {err_msg}"),
                        "ok": false,
                        "mode": "tmux",
                    }),
                );
                let _ = state.store.append_event(
                    "agent.status_changed",
                    Some(agent_id.clone()),
                    spec.project_id.clone(),
                    json!({ "status": EntityStatus::NeedsInput }),
                );
                notify_sender_of_delivery_failure(
                    &state,
                    &spec,
                    &prompt,
                    sender_entity_id.take().as_deref(),
                    &err_msg,
                )
                .await;
                return;
            }
        };

        // Measure turn watch timeouts from *after* the prompt was delivered so waiting for a
        // freshly launched tmux session's TUI to finish booting never eats into the response window.
        let started = std::time::Instant::now();

        // Watch the tmux pane + Claude JSONL turn state until the turn truly finishes, up to a
        // generous 30-minute safety cap. While busy chrome or Claude `tool_use` / `awaiting_tool_result`
        // is active, NEVER falsely declare Idle!
        let mut last_snapshot = before.clone();
        let mut last_norm = normalize_pane_for_stability(&before);
        let mut saw_change = false;
        let mut saw_busy = false;
        let mut saw_jsonl_growth = false;
        let mut rejected_by_busy_executor = false;
        let mut stable_ticks: u32 = 0;
        let mut detected_interactive_prompt: Option<metrodeck_protocol::InteractivePromptInfo> = None;
        let mut last_transcript_ping = std::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(5))
            .unwrap_or_else(std::time::Instant::now);
        let mut last_activity_emit = std::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(5))
            .unwrap_or_else(std::time::Instant::now);
        let mut last_emitted_activity: Option<metrodeck_protocol::AgentActivityInfo> = None;
        let mut last_jsonl_stamp = initial_jsonl_stamp;
        let max_turn_wait = std::time::Duration::from_secs(1800);

        while started.elapsed() < max_turn_wait {
            tokio::time::sleep(std::time::Duration::from_millis(350)).await;
            if current_watcher_gen(&agent_id) != gen_id {
                return;
            }
            let Ok(cur) = crate::tmux::capture_pane_plain_for(
                &session_name,
                spec.execution_target,
                spec.execution_distro.as_deref(),
            )
            .await
            else {
                break;
            };

            let prompt_info = crate::tmux::detect_interactive_prompt_in_pane(&cur);
            let cur_norm = normalize_pane_for_stability(&cur);
            let cur_jsonl_stamp =
                crate::transcript::runtime_jsonl_file_stamp_async(&state, &spec).await;
            let jsonl_grew = cur_jsonl_stamp.is_some() && cur_jsonl_stamp != last_jsonl_stamp;
            if jsonl_grew {
                last_jsonl_stamp = cur_jsonl_stamp;
                saw_change = true;
                saw_jsonl_growth = true;
            }

            let pane_changed = cur_norm != last_norm;
            last_snapshot = cur;
            if pane_changed || jsonl_grew {
                if pane_changed {
                    last_norm = cur_norm;
                    saw_change = true;
                    stable_ticks = 0;
                }
                // Layer 2 safety net: if AGY asynchronously prints `Failed to send message:
                // executor has not processed the previous input yet` 0.5-12s after `Enter`
                // without starting this turn in JSONL, catch it and wait/retry instead of
                // silently dropping the prompt!
                if matches!(spec.runtime, AgentRuntime::Agy)
                    && !saw_jsonl_growth
                    && started.elapsed() < std::time::Duration::from_secs(12)
                    && crate::tmux::pane_shows_new_executor_busy_rejection(&before, &last_snapshot)
                {
                    rejected_by_busy_executor = true;
                    break;
                }
                if pane_looks_busy(&last_snapshot) {
                    saw_busy = true;
                }
                let cur_activity =
                    resolve_live_activity_for_tmux(&state, &spec, Some(&last_snapshot), None).await;
                let activity_changed = cur_activity != last_emitted_activity;
                if (jsonl_grew
                    && last_transcript_ping.elapsed() >= std::time::Duration::from_millis(350))
                    || (activity_changed
                        && last_activity_emit.elapsed() >= std::time::Duration::from_millis(500))
                    || last_transcript_ping.elapsed() >= std::time::Duration::from_secs(1)
                {
                    last_transcript_ping = std::time::Instant::now();
                    last_activity_emit = std::time::Instant::now();
                    last_emitted_activity = cur_activity.clone();
                    let _ = state.store.broadcast_ephemeral_event(
                        "agent.transcript_updated",
                        Some(agent_id.clone()),
                        spec.project_id.clone(),
                        json!({
                            "agent_id": agent_id,
                            "streaming": true,
                            "activity": cur_activity,
                        }),
                    );
                }
                if pane_changed {
                    continue;
                }
            }

            // If an interactive approval/question prompt is stably visible in the pane, surface
            // `NeedsInput` promptly (even if Claude JSONL is waiting for a tool_result).
            if prompt_info.is_some() {
                stable_ticks += 1;
                if stable_ticks >= 2 {
                    detected_interactive_prompt = prompt_info;
                    break;
                }
                continue;
            }

            // Check structured JSONL turn state (Claude + Gemini AGY): never conclude Idle while
            // actively awaiting a tool result, streaming a response, or processing a tool output—
            // EXCEPT if the live tmux pane has been stably at its idle prompt for >=2s AND the JSONL
            // has been quiet for >=3.5s (e.g. user pressed Esc in tmux or a tool aborted cleanly).
            let idle_prompt_now = pane_looks_idle_prompt(&last_snapshot);
            let runtime_turn =
                crate::transcript::runtime_jsonl_turn_state_async(&state, &spec).await;
            if let Some(ref ct) = runtime_turn {
                let jsonl_active =
                    ct.awaiting_tool_result || ct.last_stop_reason.as_deref() == Some("tool_use");
                if jsonl_active {
                    if idle_prompt_now && ct.mtime_age_ms >= 15_000 {
                        stable_ticks += 1;
                        if stable_ticks >= 6 {
                            break;
                        }
                        continue;
                    }
                    saw_change = true;
                    saw_busy = true;
                    stable_ticks = 0;
                    let cur_activity = resolve_live_activity_for_tmux(
                        &state,
                        &spec,
                        Some(&last_snapshot),
                        Some(ct),
                    )
                    .await;
                    if cur_activity != last_emitted_activity
                        && last_activity_emit.elapsed() >= std::time::Duration::from_millis(600)
                    {
                        last_activity_emit = std::time::Instant::now();
                        last_emitted_activity = cur_activity.clone();
                        let _ = state.store.broadcast_ephemeral_event(
                            "agent.transcript_updated",
                            Some(agent_id.clone()),
                            spec.project_id.clone(),
                            json!({
                                "agent_id": agent_id,
                                "streaming": true,
                                "activity": cur_activity,
                            }),
                        );
                    }
                    continue;
                }
            }

            // Never prematurely time out while busy chrome/spinners are visible.
            if pane_looks_busy(&last_snapshot) {
                saw_change = true;
                saw_busy = true;
                stable_ticks = 0;
                let cur_activity = resolve_live_activity_for_tmux(
                    &state,
                    &spec,
                    Some(&last_snapshot),
                    runtime_turn.as_ref(),
                )
                .await;
                if cur_activity != last_emitted_activity
                    && last_activity_emit.elapsed() >= std::time::Duration::from_millis(600)
                {
                    last_activity_emit = std::time::Instant::now();
                    last_emitted_activity = cur_activity.clone();
                    let _ = state.store.append_event(
                        "agent.transcript_updated",
                        Some(agent_id.clone()),
                        spec.project_id.clone(),
                        json!({
                            "agent_id": agent_id,
                            "streaming": true,
                            "activity": cur_activity,
                        }),
                    );
                }
                continue;
            }

            if saw_change {
                stable_ticks += 1;
            }
            let has_non_echo_delta = saw_change
                && !saw_busy
                && !saw_jsonl_growth
                && !crate::tmux::extract_pane_delta(&before, &last_snapshot, &prompt)
                    .trim()
                    .is_empty();
            if should_complete_tmux_turn(&TmuxTurnCompletionCheck {
                runtime: &spec.runtime,
                saw_change,
                saw_busy,
                saw_jsonl_growth,
                has_non_echo_delta,
                idle_prompt_now,
                stable_ticks,
                elapsed_ms: started.elapsed().as_millis() as u64,
                runtime_turn: runtime_turn.as_ref(),
            }) {
                break;
            }
        }

        if current_watcher_gen(&agent_id) != gen_id {
            return;
        }

        if rejected_by_busy_executor {
            if executor_busy_retries < MAX_EXECUTOR_BUSY_RETRIES {
                executor_busy_retries += 1;
                tracing::warn!(
                    agent_id = %agent_id,
                    attempt = executor_busy_retries,
                    max_attempts = MAX_EXECUTOR_BUSY_RETRIES,
                    "detected AGY executor-busy rejection in tmux pane after Enter; waiting for prior turn to finish before retrying"
                );
                match wait_for_executor_ready_for_retry(
                    &state,
                    &spec,
                    &session_name,
                    gen_id,
                    executor_busy_retries,
                )
                .await
                {
                    ExecutorRetryWaitOutcome::Ready => {
                        pending_effective_prompt = Some(effective_prompt);
                        continue;
                    }
                    ExecutorRetryWaitOutcome::Superseded => {
                        emit_prompt_retracted(
                            &state,
                            &agent_id,
                            spec.project_id.clone(),
                            prompted_seq,
                        );
                        let is_stopped = state
                            .store
                            .get_agent_session(&agent_id)
                            .map(|s| s.status == EntityStatus::Stopped)
                            .unwrap_or(true);
                        if !is_stopped {
                            let (_, items) = push_front_queued_prompt_with_command_id(
                                &state,
                                &agent_id,
                                prompt,
                                "retry_deferred".into(),
                                command_id,
                            );
                            let _ = emit_queue_updated(
                                &state,
                                &agent_id,
                                spec.project_id.clone(),
                                &items,
                            );
                        }
                        return;
                    }
                    ExecutorRetryWaitOutcome::InteractivePrompt(prompt_info) => {
                        emit_prompt_retracted(
                            &state,
                            &agent_id,
                            spec.project_id.clone(),
                            prompted_seq,
                        );
                        let (_, items) = push_front_queued_prompt_with_command_id(
                            &state,
                            &agent_id,
                            prompt,
                            "retry_deferred".into(),
                            command_id,
                        );
                        let _ = emit_queue_updated(
                            &state,
                            &agent_id,
                            spec.project_id.clone(),
                            &items,
                        );
                        let _ = state
                            .store
                            .update_agent_session_status(&agent_id, EntityStatus::NeedsInput);
                        let _ = state
                            .store
                            .update_entity_status(&agent_id, EntityStatus::NeedsInput);
                        let _ = state.store.append_event(
                            "agent.interactive_prompt",
                            Some(agent_id.clone()),
                            spec.project_id.clone(),
                            json!({
                                "agent_id": agent_id,
                                "prompt": prompt_info,
                                "kind": prompt_info.kind,
                                "prompt_text": prompt_info.prompt_text,
                                "options": prompt_info.options,
                                "tool_name": prompt_info.tool_name,
                            }),
                        );
                        let _ = state.store.append_event(
                            "agent.status_changed",
                            Some(agent_id),
                            spec.project_id,
                            json!({ "status": EntityStatus::NeedsInput }),
                        );
                        return;
                    }
                    ExecutorRetryWaitOutcome::TimedOut => {}
                }
            }
            tracing::error!(
                agent_id = %agent_id,
                attempts = executor_busy_retries,
                "AGY executor kept rejecting prompt after retries; preserving prompt at front of queue"
            );
            emit_prompt_retracted(
                &state,
                &agent_id,
                spec.project_id.clone(),
                prompted_seq,
            );
            let (_, items) = push_front_queued_prompt_with_command_id(
                &state,
                &agent_id,
                prompt,
                "retry_deferred".into(),
                command_id,
            );
            let _ = emit_queue_updated(&state, &agent_id, spec.project_id.clone(), &items);
            let _ = state
                .store
                .update_agent_session_status(&agent_id, EntityStatus::Idle);
            let _ = state
                .store
                .update_entity_status(&agent_id, EntityStatus::Idle);
            let _ = state.store.append_event(
                "agent.status_changed",
                Some(agent_id),
                spec.project_id,
                json!({ "status": EntityStatus::Idle, "reason": "executor_busy_requeued" }),
            );
            return;
        }

        let delta = crate::tmux::extract_pane_delta(&before, &last_snapshot, &prompt);
        let duration_seconds = started.elapsed().as_secs_f64();

        // Record tmux turn usage against the session's integration (isolated profile log scanner
        // will also enrich with exact Claude/Codex JSONL token counts & rate_limits when present).
        if let Some(int_id) = spec.integration_id.clone().or_else(|| {
            state
                .store
                .resolve_default_integration_for_runtime(&spec.runtime)
                .ok()
                .flatten()
                .map(|i| i.id)
        }) {
            let (_, in_tok, out_tok, _, _, _) =
                crate::usage::extract_usage_from_turn_output(None, &prompt, &delta);
            let _ = crate::usage::record_usage(
                &state,
                metrodeck_protocol::RecordUsageRequest {
                    integration_id: int_id,
                    agent_id: Some(agent_id.clone()),
                    project_id: spec.project_id.clone(),
                    model: None,
                    input_tokens: in_tok,
                    output_tokens: out_tok,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    cost_usd: None,
                    source: Some("tmux_turn".into()),
                },
            );
        }

        let detected_prompt = detected_interactive_prompt
            .or_else(|| crate::tmux::detect_interactive_prompt_in_pane(&last_snapshot));
        let fallback_needs_input = !pane_looks_idle_prompt(&last_snapshot)
            && delta
                .lines()
                .rev()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .take(3)
                .any(crate::tmux::line_ends_with_yn_prompt);
        let blocking_input_dialog = detected_prompt.is_some() || fallback_needs_input;
        let has_pending_question = has_pending_agent_question_or_access(&state, &agent_id);
        let needs_input = blocking_input_dialog || has_pending_question;

        if let Some(ref prompt_info) = detected_prompt {
            let _ = state.store.append_event(
                "agent.interactive_prompt",
                Some(agent_id.clone()),
                spec.project_id.clone(),
                json!({
                    "agent_id": agent_id,
                    "prompt": prompt_info,
                    "kind": prompt_info.kind,
                    "prompt_text": prompt_info.prompt_text,
                    "options": prompt_info.options,
                    "tool_name": prompt_info.tool_name,
                }),
            );
        }

        // For AGY & Claude, the UI reads canonical unwrapped Markdown directly from
        // `GET /api/v1/agents/{id}/transcript` (`transcript.jsonl`). Still emit a clean
        // `agent.output` for generic CLIs and `agent.transcript_updated` for instant SSE refresh!
        let uses_structured_jsonl = matches!(spec.runtime, AgentRuntime::Agy | AgentRuntime::Claude);
        if !uses_structured_jsonl {
            let output_text = if delta.is_empty() {
                format!("Sent to live tmux session `{session_name}`.")
            } else {
                delta.clone()
            };
            let _ = state.store.append_event(
                "agent.output",
                Some(agent_id.clone()),
                spec.project_id.clone(),
                json!({
                    "agent_id": agent_id,
                    "output": output_text,
                    "ok": true,
                    "mode": "tmux",
                    "tmux_session": session_name,
                    "duration_seconds": duration_seconds,
                }),
            );
        }

        // Brief safety floor ONLY if JSONL was written within the last 250ms (the loop above
        // already waited `jsonl_settle_quiet_ms`, so this avoids the old redundant 1.2s sleep).
        if !needs_input && matches!(spec.runtime, AgentRuntime::Claude | AgentRuntime::Agy) {
            if let Some(ct) =
                crate::transcript::runtime_jsonl_turn_state_async(&state, &spec).await
            {
                if !ct.awaiting_tool_result && ct.mtime_age_ms < 250 {
                    let wait_ms = (250 - ct.mtime_age_ms).min(250);
                    tokio::time::sleep(std::time::Duration::from_millis(wait_ms)).await;
                    if current_watcher_gen(&agent_id) != gen_id {
                        return;
                    }
                }
            }
        }

        let _ = state.store.broadcast_ephemeral_event(
            "agent.transcript_updated",
            Some(agent_id.clone()),
            spec.project_id.clone(),
            json!({
                "agent_id": agent_id,
                "streaming": false,
                "duration_seconds": duration_seconds,
                "activity": Value::Null,
            }),
        );

        // If the turn completed cleanly without a blocking modal terminal prompt, automatically
        // pop and run the next user-queued prompt in FIFO order under `agent_prompt_dispatch_lock`
        // + `watcher_gen` verification, keeping its SQLite checkpoint durable until delivered!
        // Async MetroDeck `ask_user` questions stay docked in chat/Inbox without pausing the queue.
        if !blocking_input_dialog {
            let next_queued = {
                let dispatch_lock = agent_prompt_dispatch_lock(&agent_id);
                let _dispatch_guard = dispatch_lock.lock().await;
                if current_watcher_gen(&agent_id) != gen_id {
                    return;
                }
                pop_next_runnable_queued_prompt_deferred_ack(&state, &agent_id)
            };
            if let Some((next_item, remaining)) = next_queued {
                let _ = emit_queue_updated(&state, &agent_id, spec.project_id.clone(), &remaining);
                // Give AGY's executor a brief inter-turn cooldown after finishing the previous
                // turn BEFORE emitting `agent.prompted` or pasting, so a supersede during the
                // cooldown never leaves a phantom `agent.prompted` event behind.
                if matches!(spec.runtime, AgentRuntime::Agy) {
                    tokio::time::sleep(std::time::Duration::from_millis(450)).await;
                    if current_watcher_gen(&agent_id) != gen_id {
                        ack_inflight_delivery_checkpoint(&state, Some(&next_item.id));
                        let (_, restored) = push_front_queued_prompt_with_command_id(
                            &state,
                            &agent_id,
                            next_item.prompt,
                            next_item.source,
                            next_item.command_id,
                        );
                        let _ = emit_queue_updated(
                            &state,
                            &agent_id,
                            spec.project_id.clone(),
                            &restored,
                        );
                        return;
                    }
                }
                record_recent_dispatched_prompt(&agent_id, &next_item.prompt);
                let ev_seq = state
                    .store
                    .append_event(
                        "agent.prompted",
                        Some(agent_id.clone()),
                        spec.project_id.clone(),
                        json!({
                            "agent_id": agent_id,
                            "sandbox_id": spec.sandbox_id,
                            "prompt": next_item.prompt,
                            "source": next_item.source,
                            "forwarded_to_lockai": false,
                            "local_exec_spawned": true,
                            "dequeued_id": next_item.id,
                        }),
                    )
                    .ok()
                    .map(|ev| ev.seq);
                maybe_record_prompt_receipt(
                    &state,
                    &agent_id,
                    next_item.command_id.as_deref(),
                    &next_item.prompt,
                    ev_seq,
                );
                inflight_checkpoint_id = Some(next_item.id);
                prompt = next_item.prompt;
                command_id = next_item.command_id;
                prompted_seq = ev_seq;
                pending_effective_prompt = None;
                executor_busy_retries = 0;
                cli_startup_waits = 0;
                continue;
            }
        }

        // Reload spec so we see any mid-turn `/goal pause` or `/goal stop` changes.
        if let Ok(fresh_spec) = state.store.get_agent_session(&agent_id) {
            spec = fresh_spec;
        }

        // `/goal` autonomous continuation loop (only when not awaiting input and no user queue pending).
        if !needs_input {
            if let Some(mut goal) = spec.active_goal.clone() {
                if goal.status == AgentGoalStatus::Active {
                    if let Some(marker_status) = detect_goal_marker(&delta) {
                        goal.status = marker_status;
                        goal.updated_at = Utc::now();
                        goal.last_summary = summarize_goal_turn(&delta);
                        spec.active_goal = Some(goal.clone());
                        spec.updated_at = Utc::now();
                        let _ = state.store.upsert_agent_session(spec.clone());
                        let _ = state.store.append_event(
                            "agent.goal_updated",
                            Some(agent_id.clone()),
                            spec.project_id.clone(),
                            json!({
                                "agent_id": agent_id,
                                "goal": goal,
                            }),
                        );
                    } else if goal.iteration < goal.max_iterations {
                        goal.iteration += 1;
                        goal.updated_at = Utc::now();
                        goal.last_summary = summarize_goal_turn(&delta);
                        spec.active_goal = Some(goal.clone());
                        spec.updated_at = Utc::now();
                        let _ = state.store.upsert_agent_session(spec.clone());
                        let _ = state.store.append_event(
                            "agent.goal_updated",
                            Some(agent_id.clone()),
                            spec.project_id.clone(),
                            json!({
                                "agent_id": agent_id,
                                "goal": goal,
                            }),
                        );

                        // Sleep `delay_secs` in 250ms slices so user interrupts, pauses, or queued prompts
                        // take effect immediately.
                        let delay_ms = goal.delay_secs.max(1) * 1000;
                        let slices = (delay_ms / 250).max(1);
                        let mut goal_aborted = false;
                        let mut dequeued_user_item: Option<QueuedPromptItem> = None;
                        for _ in 0..slices {
                            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                            let next_goal_queued = {
                                let dispatch_lock = agent_prompt_dispatch_lock(&agent_id);
                                let _dispatch_guard = dispatch_lock.lock().await;
                                if current_watcher_gen(&agent_id) != gen_id {
                                    return;
                                }
                                pop_next_runnable_queued_prompt_deferred_ack(&state, &agent_id)
                            };
                            if let Some((next_item, remaining)) = next_goal_queued {
                                let _ = emit_queue_updated(
                                    &state,
                                    &agent_id,
                                    spec.project_id.clone(),
                                    &remaining,
                                );
                                record_recent_dispatched_prompt(&agent_id, &next_item.prompt);
                                inflight_checkpoint_id = Some(next_item.id.clone());
                                dequeued_user_item = Some(next_item);
                                break;
                            }
                            if let Ok(latest_spec) = state.store.get_agent_session(&agent_id) {
                                let still_active = latest_spec
                                    .active_goal
                                    .as_ref()
                                    .map(|g| g.status == AgentGoalStatus::Active)
                                    .unwrap_or(false);
                                if !still_active {
                                    spec = latest_spec;
                                    goal_aborted = true;
                                    break;
                                }
                            }
                        }

                        if let Some(user_item) = dequeued_user_item {
                            let ev_seq = state
                                .store
                                .append_event(
                                    "agent.prompted",
                                    Some(agent_id.clone()),
                                    spec.project_id.clone(),
                                    json!({
                                        "agent_id": agent_id,
                                        "sandbox_id": spec.sandbox_id,
                                        "prompt": user_item.prompt,
                                        "source": "queue_during_goal",
                                        "forwarded_to_lockai": false,
                                        "local_exec_spawned": true,
                                        "dequeued_id": user_item.id,
                                    }),
                                )
                                .ok()
                                .map(|ev| ev.seq);
                            maybe_record_prompt_receipt(
                                &state,
                                &agent_id,
                                user_item.command_id.as_deref(),
                                &user_item.prompt,
                                ev_seq,
                            );
                            prompt = user_item.prompt;
                            command_id = user_item.command_id;
                            prompted_seq = ev_seq;
                            pending_effective_prompt = None;
                            executor_busy_retries = 0;
                            continue;
                        }

                        if !goal_aborted {
                            let next_prompt = build_goal_continuation_prompt(&goal);
                            let ev_seq = state
                                .store
                                .append_event(
                                    "agent.prompted",
                                    Some(agent_id.clone()),
                                    spec.project_id.clone(),
                                    json!({
                                        "agent_id": agent_id,
                                        "sandbox_id": spec.sandbox_id,
                                        "prompt": next_prompt,
                                        "source": "goal_loop",
                                        "goal_id": goal.id,
                                        "goal_iteration": goal.iteration,
                                        "forwarded_to_lockai": false,
                                        "local_exec_spawned": true,
                                    }),
                                )
                                .ok()
                                .map(|ev| ev.seq);
                            prompt = next_prompt;
                            command_id = None;
                            prompted_seq = ev_seq;
                            pending_effective_prompt = None;
                            executor_busy_retries = 0;
                            continue;
                        }
                    } else {
                        goal.status = AgentGoalStatus::Failed;
                        goal.updated_at = Utc::now();
                        goal.last_summary = Some(format!(
                            "Reached max iterations ({}) without completion marker.",
                            goal.max_iterations
                        ));
                        spec.active_goal = Some(goal.clone());
                        spec.updated_at = Utc::now();
                        let _ = state.store.upsert_agent_session(spec.clone());
                        let _ = state.store.append_event(
                            "agent.goal_updated",
                            Some(agent_id.clone()),
                            spec.project_id.clone(),
                            json!({
                                "agent_id": agent_id,
                                "goal": goal,
                            }),
                        );
                    }
                }
            }
        }

        // Before setting `Idle`, check live background subagents / shells so active background work
        // is surfaced clearly as `WaitingOnSubagents`.
        let bg_activity = if !needs_input {
            let act = crate::tmux::collect_agent_background_activity(&state, &agent_id).await;
            if act.active_count > 0 {
                Some(act)
            } else {
                None
            }
        } else {
            None
        };

        let has_pane_bg = !needs_input
            && matches!(spec.runtime, AgentRuntime::Agy | AgentRuntime::Claude)
            && (crate::tmux::parse_tui_background_dock(&last_snapshot).2 > 0
                || crate::tmux::pane_has_running_subagents(&last_snapshot));

        let next_status = if needs_input {
            EntityStatus::NeedsInput
        } else if bg_activity.is_some() || has_pane_bg {
            EntityStatus::WaitingOnSubagents
        } else {
            EntityStatus::Idle
        };

        if let Some(ref act) = bg_activity {
            if uses_structured_jsonl {
                let _ = state.store.append_event(
                    "agent.output",
                    Some(agent_id.clone()),
                    spec.project_id.clone(),
                    json!({
                        "agent_id": agent_id,
                        "output": format!(
                            "Waiting on {} active background task(s) ({} subagent(s), {} shell(s)).",
                            act.active_count,
                            act.subagents.len(),
                            act.shells.len()
                        ),
                        "ok": true,
                        "mode": "tmux",
                        "tmux_session": session_name,
                        "duration_seconds": duration_seconds,
                        "background_activity": act,
                    }),
                );
            }
        }

        let _ = state
            .store
            .update_agent_session_status(&agent_id, next_status);
        let _ = state.store.update_entity_status(&agent_id, next_status);

        let _ = state.store.append_event(
            "agent.status_changed",
            Some(agent_id.clone()),
            spec.project_id,
            json!({
                "status": next_status,
                "background_activity": bg_activity,
            }),
        );
        if next_status == EntityStatus::WaitingOnSubagents {
            spawn_bg_completion_watcher(state.clone(), agent_id, gen_id);
        }
        return;
    }
}

/// Re-arm a post-approval turn watcher for a terminal (`tmux`/`metrodeck-pty`) agent right after
/// an operator responds to an interactive permission dialog from Chat/Inbox.
///
/// Without this, approving a permission prompt from Chat (without opening the Terminal tab)
/// left no active watcher running, so live streaming updates stopped, chained permission prompts
/// were never pushed over SSE, and queued prompts never drained when the resumed turn finished.
pub fn resume_tmux_turn_watcher_after_approval(state: AppState, agent_id: String) {
    if is_turn_watcher_active(&agent_id) {
        return;
    }
    tokio::spawn(async move {
        let _active_watcher_guard = ActiveWatcherGuard::enter(&agent_id);
        let Ok(spec) = state.store.get_agent_session(&agent_id) else {
            return;
        };
        if spec.transport == metrodeck_protocol::AgentTransport::Acp {
            return;
        }
        let gen_id = {
            let mut guard = watcher_gen_map().lock().unwrap_or_else(|e| e.into_inner());
            let entry = guard.entry(agent_id.clone()).or_insert(0);
            *entry += 1;
            *entry
        };
        let session_name =
            crate::tmux::tmux_session_name(&agent_id, spec.clawtree_session.as_deref());
        let started = std::time::Instant::now();
        let max_wait = std::time::Duration::from_secs(1800);
        let mut last_snapshot = crate::tmux::capture_pane_plain_for(
            &session_name,
            spec.execution_target,
            spec.execution_distro.as_deref(),
        )
        .await
        .unwrap_or_default();
        let mut last_norm = normalize_pane_for_stability(&last_snapshot);
        let mut last_jsonl_stamp =
            crate::transcript::runtime_jsonl_file_stamp_async(&state, &spec).await;
        let mut stable_ticks: u32 = 0;
        let mut saw_change = false;
        let mut detected_prompt: Option<metrodeck_protocol::InteractivePromptInfo> = None;
        let mut last_transcript_ping = std::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(5))
            .unwrap_or_else(std::time::Instant::now);

        while started.elapsed() < max_wait {
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            if current_watcher_gen(&agent_id) != gen_id {
                return;
            }
            let Ok(cur) = crate::tmux::capture_pane_plain_for(
                &session_name,
                spec.execution_target,
                spec.execution_distro.as_deref(),
            )
            .await
            else {
                break;
            };
            let prompt_info = crate::tmux::detect_interactive_prompt_in_pane(&cur);
            let cur_norm = normalize_pane_for_stability(&cur);
            let cur_jsonl_stamp =
                crate::transcript::runtime_jsonl_file_stamp_async(&state, &spec).await;
            let jsonl_grew = cur_jsonl_stamp.is_some() && cur_jsonl_stamp != last_jsonl_stamp;
            if jsonl_grew {
                last_jsonl_stamp = cur_jsonl_stamp;
                saw_change = true;
            }
            let pane_changed = cur_norm != last_norm;
            last_snapshot = cur;
            if pane_changed || jsonl_grew {
                if pane_changed {
                    last_norm = cur_norm;
                    saw_change = true;
                    stable_ticks = 0;
                }
                if last_transcript_ping.elapsed() >= std::time::Duration::from_millis(700) {
                    last_transcript_ping = std::time::Instant::now();
                    let cur_activity =
                        resolve_live_activity_for_tmux(&state, &spec, Some(&last_snapshot), None)
                            .await;
                    let _ = state.store.broadcast_ephemeral_event(
                        "agent.transcript_updated",
                        Some(agent_id.clone()),
                        spec.project_id.clone(),
                        json!({
                            "agent_id": agent_id,
                            "streaming": true,
                            "activity": cur_activity,
                        }),
                    );
                }
                if pane_changed {
                    continue;
                }
            }

            if prompt_info.is_some() {
                stable_ticks += 1;
                if stable_ticks >= 2 {
                    detected_prompt = prompt_info;
                    break;
                }
                continue;
            }

            if pane_looks_busy(&last_snapshot) {
                saw_change = true;
                stable_ticks = 0;
                continue;
            }

            if let Some(ct) =
                crate::transcript::runtime_jsonl_turn_state_async(&state, &spec).await
            {
                if (ct.awaiting_tool_result || ct.last_stop_reason.as_deref() == Some("tool_use"))
                    && !(pane_looks_idle_prompt(&last_snapshot) && ct.mtime_age_ms >= 15_000)
                {
                    saw_change = true;
                    stable_ticks = 0;
                    continue;
                }
            }

            stable_ticks += 1;
            let min_settle = if saw_change { 4 } else { 8 };
            if pane_looks_idle_prompt(&last_snapshot) && stable_ticks >= min_settle {
                break;
            }
            if stable_ticks >= 25 && started.elapsed() >= std::time::Duration::from_secs(12) {
                break;
            }
        }

        if current_watcher_gen(&agent_id) != gen_id {
            return;
        }

        if let Some(prompt_info) = detected_prompt {
            let _ = state
                .store
                .update_agent_session_status(&agent_id, EntityStatus::NeedsInput);
            let _ = state
                .store
                .update_entity_status(&agent_id, EntityStatus::NeedsInput);
            let _ = state.store.append_event(
                "agent.interactive_prompt",
                Some(agent_id.clone()),
                spec.project_id.clone(),
                json!({
                    "agent_id": agent_id,
                    "prompt": prompt_info,
                    "kind": prompt_info.kind,
                    "prompt_text": prompt_info.prompt_text,
                    "options": prompt_info.options,
                    "tool_name": prompt_info.tool_name,
                }),
            );
            let _ = state.store.append_event(
                "agent.status_changed",
                Some(agent_id),
                spec.project_id,
                json!({ "status": EntityStatus::NeedsInput }),
            );
            return;
        }

        let _ = state.store.broadcast_ephemeral_event(
            "agent.transcript_updated",
            Some(agent_id.clone()),
            spec.project_id.clone(),
            json!({
                "agent_id": agent_id,
                "streaming": false,
                "activity": Value::Null,
            }),
        );

        let has_runnable_queued = list_queued_prompts(&agent_id)
            .iter()
            .any(|q| q.is_runnable());
        if has_runnable_queued && state.config.enable_local_agent_exec {
            drop(_active_watcher_guard);
            if dispatch_next_queued_prompt(&state, &spec) {
                return;
            }
        }

        let bg_activity = {
            let act = crate::tmux::collect_agent_background_activity(&state, &agent_id).await;
            if act.active_count > 0 { Some(act) } else { None }
        };
        let has_pane_bg = matches!(spec.runtime, AgentRuntime::Agy | AgentRuntime::Claude)
            && (crate::tmux::parse_tui_background_dock(&last_snapshot).2 > 0
                || crate::tmux::pane_has_running_subagents(&last_snapshot));
        let next_status = if has_pending_agent_question_or_access(&state, &agent_id) {
            EntityStatus::NeedsInput
        } else if bg_activity.is_some() || has_pane_bg {
            EntityStatus::WaitingOnSubagents
        } else {
            EntityStatus::Idle
        };
        let _ = state
            .store
            .update_agent_session_status(&agent_id, next_status);
        let _ = state.store.update_entity_status(&agent_id, next_status);
        let _ = state.store.append_event(
            "agent.status_changed",
            Some(agent_id.clone()),
            spec.project_id,
            json!({
                "status": next_status,
                "background_activity": bg_activity,
            }),
        );
        if next_status == EntityStatus::WaitingOnSubagents {
            spawn_bg_completion_watcher(state.clone(), agent_id, gen_id);
        }
    });
}

async fn run_local_agent_turn(state: AppState, agent_id: String, prompt: String) {
    let Ok(mut spec) = state.store.get_agent_session(&agent_id) else {
        return;
    };

    // Pre-warm RAM cache for any external-vault-backed integration (`bws://`, `bw://`, `op://`)
    state
        .integrations
        .warm_runtime_secret(&state, &spec.runtime, spec.integration_id.as_deref())
        .await;

    // Enforce strict credential isolation: local agent turns NEVER inherit the host OS
    // user's personal ~/.claude, ~/.gemini, ~/.codex, or ambient API keys.
    let (resolved_int_id, isolated_env) = match state
        .integrations
        .resolve_local_exec_env_for_target(
            &spec.runtime,
            spec.integration_id.as_deref(),
            spec.execution_target,
        )
    {
        Ok(res) => res,
        Err(msg) => {
            let _ = state
                .store
                .update_agent_session_status(&agent_id, EntityStatus::NeedsInput);
            let _ = state
                .store
                .update_entity_status(&agent_id, EntityStatus::NeedsInput);
            let _ = state.store.append_event(
                "agent.output",
                Some(agent_id.clone()),
                spec.project_id.clone(),
                json!({
                    "agent_id": agent_id,
                    "output": format!("Error: {msg}"),
                    "ok": false,
                    "requires_integration_login": true,
                }),
            );
            let _ = state.store.append_event(
                "agent.status_changed",
                Some(agent_id),
                spec.project_id,
                json!({ "status": EntityStatus::NeedsInput }),
            );
            return;
        }
    };

    let using_host_native_auth = resolved_int_id == "host-native";
    if !using_host_native_auth && spec.integration_id.as_deref() != Some(resolved_int_id.as_str()) {
        spec.integration_id = Some(resolved_int_id);
    }

    // Resolve optional local working directory & preferred Git integration from project
    let linked_project = spec
        .project_id
        .as_deref()
        .and_then(|pid| state.store.get_project(pid).ok());
    let cwd = linked_project
        .as_ref()
        .and_then(|p| p.workspace_seed.clone())
        .filter(|path| Path::new(path).is_dir());

    // Merge isolated GitHub/GitLab credentials so the local agent can run `git fetch/pull/push`, `gh`, `glab`.
    let mut effective_env = isolated_env;
    let preferred_git_int = linked_project
        .as_ref()
        .and_then(|p| p.metadata.get("git_integration_id").map(|s| s.as_str()));
    state
        .integrations
        .warm_git_secrets(&state, preferred_git_int)
        .await;
    let git_bundle = state
        .integrations
        .resolve_git_credentials(preferred_git_int, false)
        .ok()
        .flatten();
    if let Some(ref gb) = git_bundle {
        for (k, v) in &gb.env {
            effective_env.insert(k.clone(), v.clone());
        }
    }

    let cross_to_windows = crate::interop::is_cross_to_windows(spec.execution_target);
    let cross_to_wsl = crate::interop::is_cross_to_wsl(spec.execution_target);

    let (bin_name, cli_args): (String, Vec<String>) = match &spec.runtime {
        AgentRuntime::Agy => {
            let mut args = vec!["--sandbox".into(), "--output-format".into(), "json".into()];
            if let Some(m) = spec.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                args.push("--model".into());
                args.push(m.to_string());
            }
            if let Some(e) = spec.effort.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                args.push("--effort".into());
                args.push(e.to_string());
            }
            if let Some(conv_id) = &spec.conversation_id {
                if !conv_id.is_empty() {
                    args.push(format!("--resume={conv_id}"));
                }
            }
            args.push(format!("--print={prompt}"));
            ("agy".into(), args)
        }
        AgentRuntime::Claude => {
            let mut args = vec![
                "-p".into(),
                prompt.clone(),
                "--output-format".into(),
                "json".into(),
            ];
            args.push("--model".into());
            args.push(crate::tmux::claude_model_arg(spec.model.as_deref()).to_string());
            if let Some(e) = spec.effort.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                args.push("--effort".into());
                args.push(e.to_string());
            }
            if let Some(conv_id) = &spec.conversation_id {
                if !conv_id.is_empty() {
                    args.push("--resume".into());
                    args.push(conv_id.clone());
                }
            }
            ("claude".into(), args)
        }
        AgentRuntime::Codex => ("codex".into(), vec!["exec".into(), prompt.clone()]),
        AgentRuntime::Custom(bin) => (bin.clone(), vec![prompt.clone()]),
    };

    let mut cmd = if cross_to_windows {
        let rt_clone = spec.runtime.clone();
        let resolved = tokio::task::spawn_blocking(move || {
            crate::interop::resolve_windows_runtime_binary_from_wsl(&rt_clone)
        })
        .await
        .ok()
        .flatten();
        let exe = resolved
            .map(|(p, _)| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| format!("{bin_name}.exe"));
        let mut c = Command::new(exe);
        c.args(&cli_args);
        let mut win_env = crate::interop::build_windows_interop_env(&effective_env);
        if let Some(helper) = git_bundle.as_ref().and_then(|gb| gb.helper_host_path.as_deref()) {
            crate::interop::attach_windows_git_credential_bridge(&mut win_env, helper);
        }
        c.env_clear().envs(&win_env);
        if let Some(dir) = &cwd {
            c.current_dir(dir);
        }
        c
    } else if cross_to_wsl {
        let wsl_bin = crate::interop::resolve_wsl_exe()
            .unwrap_or_else(|| std::path::PathBuf::from("wsl.exe"));
        let mut c = Command::new(wsl_bin);
        #[cfg(target_os = "windows")]
        {
            c.creation_flags(0x0800_0000);
        }
        if let Some(d) = spec
            .execution_distro
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            c.args(["-d", d]);
        }
        if let Some(dir) = &cwd {
            c.args(["--cd", &crate::interop::windows_to_wsl_path(dir)]);
        }
        let exec_script = format!("{}; exec \"$@\"", crate::interop::WSL_PATH_BOOTSTRAP);
        c.args(["--exec", "sh", "-lc", &exec_script, "_"])
            .arg(&bin_name)
            .args(&cli_args);
        let wslenv = crate::interop::build_wslenv_for_wsl_child(&effective_env);
        crate::net_security::scrub_agent_child_env(&mut c, &spec.runtime, using_host_native_auth);
        c.envs(&effective_env);
        if !wslenv.is_empty() {
            c.env("WSLENV", wslenv);
        }
        c
    } else {
        let mut c = Command::new(&bin_name);
        c.args(&cli_args);
        if using_host_native_auth {
            crate::net_security::scrub_agent_child_env(&mut c, &spec.runtime, true);
            c.envs(&effective_env);
        } else {
            // Scrub process env completely and apply ONLY the isolated integration + Git profile env.
            c.env_clear().envs(&effective_env);
        }
        if let Some(dir) = &cwd {
            c.current_dir(dir);
        }
        c
    };

    let exec_result = tokio::time::timeout(
        std::time::Duration::from_secs(180),
        cmd.output(),
    )
    .await;

    let (ok, output_text, new_conv_id, duration_sec, parsed_json) = match exec_result {
        Ok(Ok(out)) => {
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            if out.status.success() {
                if let Ok(parsed) = serde_json::from_str::<Value>(&stdout) {
                    let text = parsed
                        .get("response")
                        .or_else(|| parsed.get("result"))
                        .or_else(|| parsed.get("text"))
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().to_string())
                        .unwrap_or_else(|| stdout.clone());
                    let cid = parsed
                        .get("conversation_id")
                        .or_else(|| parsed.get("session_id"))
                        .and_then(|v| v.as_str())
                        .map(String::from);
                    let dur = parsed.get("duration_seconds").and_then(|v| v.as_f64());
                    (true, text, cid, dur, Some(parsed))
                } else {
                    let body = if !stdout.is_empty() {
                        stdout
                    } else if !stderr.is_empty() {
                        stderr
                    } else {
                        "(completed with empty output)".to_string()
                    };
                    (true, body, None, None, None)
                }
            } else {
                let err_msg = if !stderr.is_empty() {
                    stderr
                } else if !stdout.is_empty() {
                    stdout
                } else {
                    format!("agent process exited with {}", out.status)
                };
                (false, format!("Error: {err_msg}"), None, None, None)
            }
        }
        Ok(Err(e)) => (
            false,
            format!("Failed to launch '{}': {e}", spec.runtime.default_command()),
            None,
            None,
            None,
        ),
        Err(_) => (
            false,
            "Error: agent turn timed out after 180s".into(),
            None,
            None,
            None,
        ),
    };

    if ok {
        if let Some(ref int_id) = spec.integration_id {
            let (model, in_tok, out_tok, cache_r, cache_w, cost_usd) =
                crate::usage::extract_usage_from_turn_output(
                    parsed_json.as_ref(),
                    &prompt,
                    &output_text,
                );
            let _ = crate::usage::record_usage(
                &state,
                metrodeck_protocol::RecordUsageRequest {
                    integration_id: int_id.clone(),
                    agent_id: Some(agent_id.clone()),
                    project_id: spec.project_id.clone(),
                    model,
                    input_tokens: in_tok,
                    output_tokens: out_tok,
                    cache_read_tokens: cache_r,
                    cache_write_tokens: cache_w,
                    cost_usd,
                    source: Some("local_turn".into()),
                },
            );
        }
    }

    // Reload latest spec before writing status/conversation_id so mid-turn renames are preserved.
    if let Ok(fresh_spec) = state.store.get_agent_session(&agent_id) {
        spec = fresh_spec;
    }
    if let Some(cid) = &new_conv_id {
        spec.conversation_id = Some(cid.clone());
    }

    // Clawtree-aligned next status: needs_input on error or direct question, otherwise idle
    let next_status = if !ok || output_text.trim_end().ends_with('?') {
        EntityStatus::NeedsInput
    } else {
        EntityStatus::Idle
    };

    spec.status = next_status;
    spec.updated_at = Utc::now();
    let _ = state.store.upsert_agent_session(spec.clone());
    let _ = state.store.update_entity_status(&agent_id, next_status);

    let _ = state.store.append_event(
        "agent.output",
        Some(agent_id.clone()),
        spec.project_id.clone(),
        json!({
            "agent_id": agent_id,
            "output": output_text,
            "ok": ok,
            "conversation_id": spec.conversation_id,
            "duration_seconds": duration_sec,
        }),
    );

    let _ = state.store.broadcast_ephemeral_event(
        "agent.transcript_updated",
        Some(agent_id.clone()),
        spec.project_id.clone(),
        json!({
            "agent_id": agent_id,
            "streaming": false,
            "duration_seconds": duration_sec,
        }),
    );

    let _ = state.store.append_event(
        "agent.status_changed",
        Some(agent_id),
        spec.project_id,
        json!({ "status": next_status }),
    );
}

/// Decide a pending human-in-the-loop approval/review item (e.g., from Android phone).
///
/// If approved and `on_approve_action` is attached, executes the trusted host continuation
/// (e.g., sends the reviewed invoice via `invoice.send`, approves a `lock-ai` permission
/// grant, installs a scoped `PermissionRule` / `ToolAllowRule`, delivers an `ask_user` answer,
/// turns an approved Suggestion into a branch/PR/issue, or installs a catalog extension).
pub async fn decide_approval(
    state: &AppState,
    approval_id: &str,
    req: DecideApprovalRequest,
) -> Result<(ApprovalItem, i64), String> {
    if let Some(peer) = crate::peer_federation::resolve_remote_approval_peer(state, approval_id).await
    {
        let body = serde_json::to_value(&req).map_err(|e| e.to_string())?;
        let val = crate::peer_federation::proxy_peer_post(
            state,
            &peer,
            &format!("/api/v1/approvals/{approval_id}/decide"),
            Some(&body),
        )
        .await?;
        let remote_item: ApprovalItem = serde_json::from_value(
            val.get("approval").cloned().unwrap_or(Value::Null),
        )
        .map_err(|e| format!("invalid peer approval decision response: {e}"))?;
        crate::peer_federation::upsert_and_invalidate_federated_approval_cache(
            Some(&remote_item),
            Some(&peer.infra_id),
        );
        let seq = val.get("seq").and_then(|v| v.as_i64()).unwrap_or(0);
        return Ok((remote_item, seq));
    }

    let mut item = state
        .store
        .get_approval(approval_id)
        .map_err(|e| e.to_string())?;

    if item.status.is_terminal() {
        let seq = state.store.latest_seq().unwrap_or(0);
        return Ok((item, seq));
    }

    item.decision_note = req.note.clone();
    item.decided_by = req.decided_by.clone().or_else(|| Some("operator".into()));
    item.updated_at = Utc::now();
    item.status = if req.approve {
        ApprovalStatus::Approved
    } else {
        ApprovalStatus::Denied
    };

    // Atomically claim the `Pending -> Approved/Denied` transition via SQLite CAS BEFORE
    // executing any side effect. If another PC/device answered first, ignore this late answer
    // idempotently and return the canonical winning decision without re-sending to the agent!
    let Some(_claim_seq) = state
        .store
        .claim_approval_decision(&item)
        .map_err(|e| e.to_string())?
    else {
        let canonical = state
            .store
            .get_approval(approval_id)
            .map_err(|e| e.to_string())?;
        let seq = state.store.latest_seq().unwrap_or(0);
        return Ok((canonical, seq));
    };

    if !req.approve {
        let mut deferred_denied_question: Option<(String, String)> = None;
        match &item.on_approve_action {
            Some(ApprovalContinuation::ApproveLockAiRequest {
                host_id,
                sandbox_id,
                request_id,
                ..
            }) => {
                let effective_sandbox = if !sandbox_id.trim().is_empty() {
                    sandbox_id.as_str()
                } else {
                    item.preview
                        .get("sandbox_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                };
                if !effective_sandbox.is_empty() {
                    if let Ok(host) = state.store.get_host(host_id) {
                        match state
                            .hosts
                            .lockai()
                            .decide_request(
                                &host.lockai_endpoint,
                                effective_sandbox,
                                request_id,
                                false,
                                item.decided_by.as_deref().unwrap_or("operator"),
                                req.note.as_deref().unwrap_or("denied by operator"),
                                None,
                                host.resolved_api_token(),
                            )
                            .await
                        {
                            Ok(res) => {
                                item.execution_result = Some(res);
                            }
                            Err(e) => {
                                item.execution_result = Some(json!({ "error": e.to_string() }));
                            }
                        }
                    }
                }
            }
            Some(ApprovalContinuation::AnswerUserQuestion { agent_id }) => {
                let target_agent = agent_id.clone();
                let declined_msg = match req.note.as_deref().map(str::trim).filter(|s| !s.is_empty())
                {
                    Some(n) => format!(
                        "[User answered your question \"{}\"]: [User declined to answer] ({n})",
                        item.title
                    ),
                    None => format!(
                        "[User answered your question \"{}\"]: [User declined to answer]",
                        item.title
                    ),
                };
                item.execution_result = Some(json!({
                    "ok": true,
                    "agent_id": target_agent,
                    "answer": "[User declined to answer]",
                    "delivered": true,
                }));
                deferred_denied_question = Some((target_agent, declined_msg));
            }
            _ => {}
        }
        let mut seq = state
            .store
            .update_approval(&item)
            .map_err(|e| e.to_string())?;
        if let Some((target_agent, declined_msg)) = deferred_denied_question {
            let _ = deliver_approval_message_to_agent(
                state,
                &target_agent,
                &declined_msg,
                "approval_user_question_denied",
            )
            .await;
        }
        if item.kind == ApprovalKind::CodeReview {
            if let Some(delivery) = crate::code_review::notify_session_review_feedback(
                state,
                &item,
                false,
                false,
                req.note.as_deref(),
            )
            .await
            {
                merge_review_delivery_metadata(&mut item, &delivery);
                if let Ok(updated_seq) = state.store.update_approval(&item) {
                    seq = updated_seq;
                }
            }
        }
        return Ok((item, seq));
    }

    item.status = ApprovalStatus::Approved;

    // Execute trusted host continuation upon approval.
    let mut deferred_user_question: Option<(String, String)> = None;
    if let Some(action) = item.on_approve_action.clone() {
        match action {
            ApprovalContinuation::InvokeTool { tool_name, args } => {
                let effective_args = merge_override_args(args, req.override_args);
                match state
                    .tools
                    .execute_approved_tool(&tool_name, effective_args, item.decided_by.clone())
                    .await
                {
                    Ok(res) => {
                        item.status = ApprovalStatus::Fulfilled;
                        item.execution_result = Some(res);
                    }
                    Err(e) => {
                        item.execution_result = Some(json!({ "error": e.to_string() }));
                    }
                }
            }
            ApprovalContinuation::ApproveLockAiRequest {
                host_id,
                sandbox_id,
                request_id,
                ttl_seconds,
            } => {
                let effective_sandbox = if !sandbox_id.trim().is_empty() {
                    sandbox_id
                } else {
                    item.preview
                        .get("sandbox_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string()
                };
                if !effective_sandbox.is_empty() {
                    if let Ok(host) = state.store.get_host(&host_id) {
                        match state
                            .hosts
                            .lockai()
                            .decide_request(
                                &host.lockai_endpoint,
                                &effective_sandbox,
                                &request_id,
                                true,
                                item.decided_by.as_deref().unwrap_or("operator"),
                                req.note.as_deref().unwrap_or("approved via metrodeck"),
                                ttl_seconds,
                                host.resolved_api_token(),
                            )
                            .await
                        {
                            Ok(res) => {
                                item.status = ApprovalStatus::Fulfilled;
                                item.execution_result = Some(res);
                            }
                            Err(e) => {
                                item.execution_result = Some(json!({ "error": e.to_string() }));
                            }
                        }
                    }
                }
            }
            ApprovalContinuation::GrantPermission {
                subject,
                capability,
                ttl_seconds,
            } => {
                let expires_at = ttl_seconds.map(|s| Utc::now() + Duration::seconds(s as i64));
                let rule = PermissionRule {
                    id: format!("rule_{}", Uuid::now_v7().simple()),
                    subject,
                    capability: capability.clone(),
                    effect: PolicyEffect::Allow,
                    expires_at,
                    reason: format!("approved via {}", item.id),
                };
                let _ = state.store.upsert_permission_rule(rule.clone());
                // If this capability matches a disabled registered tool, enable it on opt-in approval.
                if let Ok(mut tool) = state.store.get_tool(&capability) {
                    if !tool.enabled {
                        tool.enabled = true;
                        let _ = state.store.upsert_tool(tool);
                    }
                }
                item.status = ApprovalStatus::Fulfilled;
                item.execution_result = Some(serde_json::to_value(rule).unwrap_or(Value::Null));
            }
            ApprovalContinuation::CompleteCodeReview {
                project_id,
                repo_path,
                branch,
                base_branch,
                action,
                title,
                summary,
            } => {
                let effective_action = req
                    .override_args
                    .as_ref()
                    .and_then(|v| v.get("action"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(action.as_str());
                let expected_head_sha = item
                    .preview
                    .get("head_sha")
                    .and_then(|v| v.as_str())
                    .map(String::from);
                let expected_remote_url = item
                    .preview
                    .get("remote_url")
                    .and_then(|v| v.as_str())
                    .map(String::from);
                match crate::code_review::execute_approved_code_review(
                    state,
                    &project_id,
                    &repo_path,
                    &branch,
                    &base_branch,
                    effective_action,
                    &title,
                    &summary,
                    req.note.as_deref(),
                    expected_head_sha.as_deref(),
                    expected_remote_url.as_deref(),
                )
                .await
                {
                    Ok(res) => {
                        item.status = ApprovalStatus::Fulfilled;
                        item.execution_result = Some(res);
                    }
                    Err(e) => {
                        item.execution_result = Some(json!({ "ok": false, "error": e }));
                    }
                }
            }
            ApprovalContinuation::AnswerUserQuestion { agent_id } => {
                let selected_options: Vec<String> = req
                    .override_args
                    .as_ref()
                    .and_then(|v| v.get("selected_options"))
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| {
                                x.as_str()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(String::from)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let explicit_answer = req
                    .override_args
                    .as_ref()
                    .and_then(|v| v.get("answer"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| req.note.as_deref().map(str::trim).filter(|s| !s.is_empty()));
                let answer = match explicit_answer {
                    Some(a) => a.to_string(),
                    None if !selected_options.is_empty() => selected_options.join(", "),
                    None => "Approved / Yes".to_string(),
                };
                if item
                    .decision_note
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .is_none()
                {
                    item.decision_note = Some(answer.clone());
                }
                let formatted = format!(
                    "[User answered your question \"{}\"]: {}",
                    item.title, answer
                );
                // Defer delivery until right after `update_approval(&item)` persists `Fulfilled`
                // so `prompt_agent` sees the agent's real status (never self-queueing by
                // pre-flipping `Working`!) and spawns tmux I/O asynchronously in milliseconds.
                deferred_user_question = Some((agent_id.clone(), formatted));
                item.status = ApprovalStatus::Fulfilled;
                let mut result = json!({
                    "ok": true,
                    "agent_id": agent_id,
                    "answer": answer,
                    "delivered": true,
                });
                if !selected_options.is_empty() {
                    result["selected_options"] = json!(selected_options);
                }
                item.execution_result = Some(result);
            }
            ApprovalContinuation::CreateSuggestionPr {
                project_id,
                repo_url,
                title,
                body,
                branch_name,
                file_path,
                patch_or_script,
            } => {
                match execute_suggestion_pr(
                    state,
                    &item,
                    project_id.as_deref(),
                    repo_url.as_deref(),
                    &title,
                    &body,
                    branch_name.as_deref(),
                    file_path.as_deref(),
                    patch_or_script.as_deref(),
                    req.override_args.as_ref(),
                    req.note.as_deref(),
                )
                .await
                {
                    Ok(res) => {
                        item.status = ApprovalStatus::Fulfilled;
                        item.execution_result = Some(res);
                    }
                    Err(e) => {
                        item.execution_result = Some(json!({ "ok": false, "error": e }));
                    }
                }
            }
            ApprovalContinuation::GrantResourceAccess {
                resource_kind,
                target,
                scope,
                runtime,
                ttl_seconds,
            } => {
                let clean_kind = resource_kind.trim().to_ascii_lowercase();
                let clean_target = target.trim();
                let target_lower = clean_target.to_ascii_lowercase();
                // Security (SRV-R4-H3): Reject wildcard targets (`*`, `**`, `.*`) and `compute.*`
                // targets via generic GrantResourceAccess (force compute access through
                // `compute_request_access` with its risk warnings & TTL ceiling).
                let forbidden_target = clean_target.is_empty()
                    || clean_target == "*"
                    || clean_target == "**"
                    || clean_target.starts_with('*')
                    || clean_target.ends_with(".*")
                    || target_lower == "compute"
                    || target_lower.starts_with("compute.");
                if forbidden_target {
                    item.status = ApprovalStatus::Denied;
                    item.execution_result = Some(json!({
                        "ok": false,
                        "error": "wildcard or compute.* targets are forbidden in generic GrantResourceAccess; use operator_fleet_request_access for MetroDeck Operator Fleet access"
                    }));
                } else {
                const MAX_GENERIC_GRANT_TTL_SECS: u64 = 86_400;
                let capped_ttl = ttl_seconds.map(|s| s.clamp(1, MAX_GENERIC_GRANT_TTL_SECS));

                let eff_scope = scope
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .unwrap_or_else(|| {
                        item.project_id
                            .as_ref()
                            .map(|p| format!("project:{p}"))
                            .unwrap_or_else(|| "global".to_string())
                    });
                let eff_runtime = runtime
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("all")
                    .to_string();

                let is_tool = clean_kind == "tool";
                let is_mcp = clean_kind == "mcp";
                let mut added_tool_rule: Option<ToolAllowRule> = None;
                let mut granted_mcp: Option<metrodeck_protocol::McpServerIntegration> = None;
                if is_mcp {
                    if let Some(ref req_agent_id) = item.requester_entity_id {
                        match crate::mcp_integrations::grant_agent_mcp_access_with_ttl(
                            state,
                            req_agent_id,
                            clean_target,
                            capped_ttl,
                        ) {
                            Ok(m) => granted_mcp = Some(m),
                            Err(e) => {
                                tracing::warn!(
                                    agent_id = %req_agent_id,
                                    target = %clean_target,
                                    error = %e,
                                    "failed to auto-grant MCP integration on approval"
                                );
                            }
                        }
                    }
                }
                if is_tool {
                    let mut rules = state.store.list_tool_allow_rules().unwrap_or_default();
                    let exists = rules.iter().any(|r| {
                        r.scope == eff_scope
                            && r.runtime == eff_runtime
                            && r.tool_pattern == clean_target
                    });
                    if !exists {
                        let new_rule = ToolAllowRule {
                            id: format!("tar_{}", Uuid::now_v7().simple()),
                            scope: eff_scope.clone(),
                            runtime: eff_runtime.clone(),
                            tool_pattern: clean_target.to_string(),
                            created_at: Utc::now(),
                        };
                        rules.push(new_rule.clone());
                        let _ = state.store.save_tool_allow_rules(&rules);
                        added_tool_rule = Some(new_rule);
                    }
                    let _ = crate::tmux::sync_tool_allow_rules_to_profiles(state);
                }

                // Enforce resource_kind-appropriate prefixing so generic grants can never spoof
                // unrelated capability namespaces (such as `compute.*`).
                let kind_prefix = match clean_kind.as_str() {
                    "tool" => "tool.",
                    "lock_ai" => "lock_ai.",
                    "secret" => "secret.",
                    "station" => "station.",
                    "mcp" => "mcp.",
                    _ => "resource.",
                };
                let prefixed_capability = if target_lower.starts_with(kind_prefix) {
                    clean_target.to_string()
                } else {
                    format!("{kind_prefix}{clean_target}")
                };

                let subject = item
                    .requester_entity_id
                    .clone()
                    .or_else(|| item.project_id.as_ref().map(|p| format!("project:{p}")))
                    .unwrap_or_else(|| "*".to_string());
                let expires_at = capped_ttl
                    .map(|s| Utc::now() + Duration::seconds(s as i64))
                    .or_else(|| Some(Utc::now() + Duration::seconds(MAX_GENERIC_GRANT_TTL_SECS as i64)));
                let perm_rule = PermissionRule {
                    id: format!("rule_{}", Uuid::now_v7().simple()),
                    subject,
                    capability: prefixed_capability,
                    effect: PolicyEffect::Allow,
                    expires_at,
                    reason: format!("approved {} access via {}", resource_kind, item.id),
                };
                let _ = state.store.upsert_permission_rule(perm_rule.clone());

                let mut notified = false;
                if let Some(ref req_agent_id) = item.requester_entity_id {
                    let note_suffix = req
                        .note
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|n| format!(" Operator note: {n}"))
                        .unwrap_or_default();
                    let msg = format!(
                        "[MetroDeck Access Granted] Your request for {} '{}' (scope: {}, runtime: {}) was APPROVED.{note_suffix} You may proceed.",
                        resource_kind, clean_target, eff_scope, eff_runtime
                    );
                    notified = deliver_approval_message_to_agent(
                        state,
                        req_agent_id,
                        &msg,
                        "approval_access_granted",
                    )
                    .await;
                }

                item.status = ApprovalStatus::Fulfilled;
                item.execution_result = Some(json!({
                    "ok": true,
                    "resource_kind": resource_kind,
                    "target": clean_target,
                    "scope": eff_scope,
                    "runtime": eff_runtime,
                    "ttl_seconds": capped_ttl,
                    "tool_allow_rule": added_tool_rule,
                    "tool_profiles_synced": is_tool,
                    "granted_mcp": granted_mcp,
                    "permission_rule": perm_rule,
                    "requester_notified": notified,
                }));
                }
            }
            ApprovalContinuation::InstallExtension {
                catalog_id,
                manifest_url,
                name,
            } => {
                match execute_approved_extension_install(
                    state,
                    &item,
                    catalog_id.as_deref(),
                    manifest_url.as_deref(),
                    name.as_deref(),
                    req.override_args.as_ref(),
                )
                .await
                {
                    Ok(res) => {
                        item.status = ApprovalStatus::Fulfilled;
                        item.execution_result = Some(res);
                    }
                    Err(e) => {
                        item.execution_result = Some(json!({ "ok": false, "error": e }));
                    }
                }
            }
            ApprovalContinuation::GrantComputeAccess {
                access_tier,
                infra_id,
                isolation,
                ttl_seconds,
            } => {
                let target_id = infra_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());

                // Enforce host-level opt-in & TTL ceiling for elevated Direct SSH
                let mut host_policy_opt: Option<metrodeck_protocol::ComputeHostPolicy> = None;
                if let Some(tid) = target_id {
                    if tid == "local-pc" {
                        host_policy_opt = Some(
                            crate::infra_registry::get_local_infra_config(state).compute_policy,
                        );
                    } else if let Ok(spec) = state.store.get_managed_infra(tid) {
                        host_policy_opt = Some(spec.compute_policy);
                    }
                }

                let override_ttl = req
                    .override_args
                    .as_ref()
                    .and_then(|v| v.get("ttl_seconds"))
                    .and_then(|v| v.as_u64());
                let override_enable_ssh = req
                    .override_args
                    .as_ref()
                    .and_then(|v| v.get("enable_direct_ssh"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);

                if access_tier == metrodeck_protocol::ComputeAccessTier::DirectSsh {
                    if let Some(tid) = target_id {
                        let ssh_enabled = host_policy_opt
                            .as_ref()
                            .map(|p| p.allow_direct_ssh)
                            .unwrap_or(false);
                        if !ssh_enabled {
                            if override_enable_ssh && tid != "local-pc" {
                                if let Ok(mut spec) = state.store.get_managed_infra(tid) {
                                    spec.compute_policy.allow_direct_ssh = true;
                                    spec.compute_policy.updated_at = Some(Utc::now());
                                    spec.updated_at = Utc::now();
                                    let _ = state.store.upsert_managed_infra(spec);
                                }
                            } else {
                                item.execution_result = Some(json!({
                                    "ok": false,
                                    "error": format!("Host '{tid}' has allow_direct_ssh=false. Enable Direct SSH on the station or confirm enable_direct_ssh=true to grant."),
                                }));
                                let seq = state.store.update_approval(&item).map_err(|e| e.to_string())?;
                                return Ok((item, seq));
                            }
                        }
                    }
                }

                let max_ssh_ttl = host_policy_opt
                    .as_ref()
                    .map(|p| p.max_direct_ssh_ttl_secs)
                    .unwrap_or(1800)
                    .clamp(60, 86_400);
                let default_iso_ttl = host_policy_opt
                    .as_ref()
                    .map(|p| p.default_grant_ttl_secs)
                    .unwrap_or(3600);

                // Direct SSH is ALWAYS time-bounded (never permanent).
                let effective_ttl: Option<u64> = match access_tier {
                    metrodeck_protocol::ComputeAccessTier::DirectSsh => {
                        let raw = override_ttl.or(ttl_seconds).unwrap_or(max_ssh_ttl);
                        Some(raw.clamp(60, 86_400).min(max_ssh_ttl.max(override_ttl.unwrap_or(max_ssh_ttl).min(86_400))))
                    }
                    metrodeck_protocol::ComputeAccessTier::IsolatedBuild => {
                        override_ttl.or(ttl_seconds).or(Some(default_iso_ttl))
                    }
                    metrodeck_protocol::ComputeAccessTier::ContainerEngineSetup => {
                        let raw = override_ttl.or(ttl_seconds).unwrap_or(1800);
                        Some(raw.clamp(60, 86_400))
                    }
                    metrodeck_protocol::ComputeAccessTier::Catalog => {
                        override_ttl.or(ttl_seconds).or(Some(3600))
                    }
                };

                let subject = item
                    .requester_entity_id
                    .as_deref()
                    .map(|eid| format!("entity:{eid}"))
                    .or_else(|| item.project_id.as_ref().map(|p| format!("project:{p}")))
                    .unwrap_or_else(|| "*".to_string());
                let capability = access_tier.capability_for(target_id);
                let expires_at =
                    effective_ttl.map(|s| Utc::now() + Duration::seconds(s as i64));

                let perm_rule = PermissionRule {
                    id: format!("rule_cmp_{}", &crate::short_id::random_hex(12)),
                    subject: subject.clone(),
                    capability: capability.clone(),
                    effect: PolicyEffect::Allow,
                    expires_at,
                    reason: format!(
                        "approved compute {} access via {}",
                        access_tier.as_str(),
                        item.id
                    ),
                };
                let _ = state.store.upsert_permission_rule(perm_rule.clone());

                // If the operator explicitly approved `sandbox_dir` isolation for this host,
                // persist the explicit `compute.exec.sandbox_dir.<infra_id>` rule so container-
                // enabled hosts honor the operator's explicit decision without allowing silent downgrades.
                if access_tier == metrodeck_protocol::ComputeAccessTier::IsolatedBuild
                    && isolation == Some(metrodeck_protocol::ComputeIsolationMode::SandboxDir)
                {
                    if let Some(tid) = target_id {
                        let sbx_rule = PermissionRule {
                            id: format!("rule_sbx_{}", &crate::short_id::random_hex(12)),
                            subject: subject.clone(),
                            capability: format!("compute.exec.sandbox_dir.{tid}"),
                            effect: PolicyEffect::Allow,
                            expires_at,
                            reason: format!(
                                "approved explicit sandbox_dir isolation via {}",
                                item.id
                            ),
                        };
                        let _ = state.store.upsert_permission_rule(sbx_rule);
                    }
                }

                // Auto-fulfill any other duplicate pending ComputeAccess approvals for the same
                // `(requester_entity_id, target, access_tier)` so the operator never has to approve duplicates.
                if let Ok(other_pending) = state.store.list_approvals(true) {
                    for mut dup in other_pending {
                        if dup.id == item.id
                            || dup.kind != ApprovalKind::ComputeAccess
                            || dup.status != ApprovalStatus::Pending
                            || dup.requester_entity_id != item.requester_entity_id
                            || dup.target != item.target
                        {
                            continue;
                        }
                        let same_tier = matches!(
                            &dup.on_approve_action,
                            Some(ApprovalContinuation::GrantComputeAccess {
                                access_tier: dup_tier,
                                ..
                            }) if *dup_tier == access_tier
                        );
                        if same_tier {
                            dup.status = ApprovalStatus::Fulfilled;
                            dup.decided_by = item.decided_by.clone();
                            dup.decision_note = Some(format!(
                                "Auto-fulfilled by sibling approval {}",
                                item.id
                            ));
                            dup.updated_at = Utc::now();
                            let _ = state.store.update_approval(&dup);
                        }
                    }
                }

                let _ = state.store.append_event(
                    "compute.access_granted",
                    target_id.map(String::from),
                    item.project_id.clone(),
                    json!({
                        "approval_id": item.id,
                        "access_tier": access_tier,
                        "infra_id": target_id,
                        "isolation": isolation,
                        "capability": capability,
                        "subject": subject,
                        "ttl_seconds": effective_ttl,
                        "expires_at": expires_at,
                    }),
                );

                let mut notified = false;
                if let Some(ref req_agent_id) = item.requester_entity_id {
                    let note_suffix = req
                        .note
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|n| format!(" Operator note: {n}"))
                        .unwrap_or_default();
                    let ttl_desc = effective_ttl
                        .map(|s| format!(" for {}s", s))
                        .unwrap_or_else(|| " (session)".into());
                    let target_desc = target_id.unwrap_or("MetroDeck Operator Fleet catalog");
                    let msg = format!(
                        "[MetroDeck Operator Fleet Access Granted] Your request for {} access to '{}' (capability: {}){} was APPROVED.{note_suffix} You may now proceed with operator_fleet_catalog / operator_fleet_run.",
                        access_tier.as_str(),
                        target_desc,
                        capability,
                        ttl_desc
                    );
                    notified = deliver_approval_message_to_agent(
                        state,
                        req_agent_id,
                        &msg,
                        "approval_compute_granted",
                    )
                    .await;
                }

                item.status = ApprovalStatus::Fulfilled;
                item.execution_result = Some(json!({
                    "ok": true,
                    "access_tier": access_tier,
                    "infra_id": target_id,
                    "isolation": isolation,
                    "capability": capability,
                    "ttl_seconds": effective_ttl,
                    "expires_at": expires_at,
                    "permission_rule": perm_rule,
                    "requester_notified": notified,
                }));
            }
        }
    }

    let mut seq = state
        .store
        .update_approval(&item)
        .map_err(|e| e.to_string())?;
    if let Some((target_agent, formatted)) = deferred_user_question {
        let _ = deliver_approval_message_to_agent(
            state,
            &target_agent,
            &formatted,
            "approval_user_question",
        )
        .await;
    }
    if item.kind == ApprovalKind::CodeReview {
        let execution_ok = item.status == ApprovalStatus::Fulfilled;
        if let Some(delivery) = crate::code_review::notify_session_review_feedback(
            state,
            &item,
            true,
            execution_ok,
            req.note.as_deref(),
        )
        .await
        {
            merge_review_delivery_metadata(&mut item, &delivery);
            if let Ok(updated_seq) = state.store.update_approval(&item) {
                seq = updated_seq;
            }
        }
    }
    Ok((item, seq))
}

fn merge_review_delivery_metadata(
    item: &mut ApprovalItem,
    delivery: &crate::code_review::ReviewNotificationResult,
) {
    let mut obj = match item.execution_result.take() {
        Some(Value::Object(map)) => map,
        Some(other) => {
            let mut map = serde_json::Map::new();
            map.insert("result".into(), other);
            map
        }
        None => serde_json::Map::new(),
    };
    obj.insert("requester_notified".into(), json!(delivery.delivered));
    obj.insert("delivery_mode".into(), json!(delivery.mode));
    obj.insert("notified_agent_id".into(), json!(delivery.agent_id));
    if let Some(ref name) = delivery.agent_name {
        obj.insert("notified_agent_name".into(), json!(name));
    }
    item.execution_result = Some(Value::Object(obj));
}

pub(crate) fn has_pending_agent_question_or_access(state: &AppState, agent_id: &str) -> bool {
    state
        .store
        .list_approvals(true)
        .unwrap_or_default()
        .into_iter()
        .any(|a| {
            a.status == ApprovalStatus::Pending
                && a.requester_entity_id.as_deref() == Some(agent_id)
                && matches!(
                    a.kind,
                    ApprovalKind::UserQuestion | ApprovalKind::AccessRequest
                )
        })
}

fn heal_stale_busy_status_before_delivery(state: &AppState, agent_id: &str) -> bool {
    if let Ok(spec) = state.store.get_agent_session(agent_id) {
        // `WaitingOnSubagents` belongs here for the same reason as the other two: it is a busy
        // status that outlives the watcher. Turn watchers live in memory, so every daemon restart
        // strands whatever was in this state — and it is a common state, entered 657 times on this
        // host with 5 restarts in a day.
        //
        // It matters more since prompts waiting on subagents started queueing: an operator question
        // to such a session is now held behind the background work it was meant to interrupt,
        // which is exactly the stranding the caller's comment set out to prevent.
        if spec.status.is_busy() && !is_turn_watcher_active(agent_id)
        {
            let _ = state
                .store
                .update_agent_session_status(agent_id, EntityStatus::NeedsInput);
            let _ = state
                .store
                .update_entity_status(agent_id, EntityStatus::NeedsInput);
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApprovalDeliveryOutcome {
    pub delivered: bool,
    pub queued: bool,
}

impl ApprovalDeliveryOutcome {
    pub fn mode(&self) -> &'static str {
        if !self.delivered {
            "none"
        } else if self.queued {
            "queued"
        } else {
            "sent"
        }
    }
}

pub async fn deliver_approval_message_to_agent_with_outcome(
    state: &AppState,
    agent_id: &str,
    message: &str,
    source: &str,
) -> ApprovalDeliveryOutcome {
    // If the agent is marked Working/Provisioning in SQLite but has NO active turn watcher loop
    // running (e.g. stale status after daemon restart or manual tmux turn), clear the stale busy
    // flag before calling `prompt_agent` so the message is dispatched directly instead of being
    // stranded in an orphaned prompt queue.
    heal_stale_busy_status_before_delivery(state, agent_id);
    if let Ok((val, _seq)) = prompt_agent(
        state,
        agent_id,
        PromptAgentRequest {
            prompt: message.to_string(),
            source: Some(source.to_string()),
            metadata: Default::default(),
        },
    )
    .await
    {
        let queued = val.get("queued").and_then(|v| v.as_bool()).unwrap_or(false);
        return ApprovalDeliveryOutcome {
            delivered: true,
            queued,
        };
    }
    let delivered = crate::tmux::send_prompt_to_tmux(state, agent_id, message)
        .await
        .is_ok();
    ApprovalDeliveryOutcome {
        delivered,
        queued: false,
    }
}

async fn deliver_approval_message_to_agent(
    state: &AppState,
    agent_id: &str,
    message: &str,
    source: &str,
) -> bool {
    deliver_approval_message_to_agent_with_outcome(state, agent_id, message, source)
        .await
        .delivered
}

fn parse_github_owner_repo(url: &str) -> Option<(String, String, String)> {
    let trimmed = url.trim().trim_end_matches('/').trim_end_matches(".git");
    if let Some(rest) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
    {
        let mut parts = rest.splitn(2, '/');
        let host = parts.next()?.split('@').last()?.to_string();
        let path = parts.next()?;
        let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        if segs.len() >= 2 {
            return Some((
                host,
                segs[..segs.len() - 1].join("/"),
                segs[segs.len() - 1].to_string(),
            ));
        }
    } else if let Some(rest) = trimmed.strip_prefix("git@") {
        let mut parts = rest.splitn(2, ':');
        let host = parts.next()?.to_string();
        let path = parts.next()?;
        let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        if segs.len() >= 2 {
            return Some((
                host,
                segs[..segs.len() - 1].join("/"),
                segs[segs.len() - 1].to_string(),
            ));
        }
    }
    None
}

async fn run_suggestion_git(
    repo: &Path,
    args: &[&str],
    git_env: Option<&BTreeMap<String, String>>,
) -> Result<String, String> {
    let real_git = crate::code_review::find_real_git_binary();
    let mut cmd = Command::new(&real_git);
    cmd.args([
        "-c",
        "protocol.ext.allow=never",
        "-c",
        "protocol.file.allow=never",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.hooksPath=/dev/null",
    ])
    .arg("-C")
    .arg(repo)
    .args(args);
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    if let Some(env_map) = git_env {
        for (k, v) in env_map {
            cmd.env(k, v);
        }
    }
    let out = cmd
        .output()
        .await
        .map_err(|e| format!("git {:?} failed: {e}", args))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(format!("git {} failed: {detail}", args.join(" ")));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// Resolve a suggestion's target file path strictly inside `repo`:
/// rejects empty paths, NULs, absolute paths, `..`, any `.git` component,
/// and any symlink component along the path inside the repository.
pub(crate) fn resolve_safe_suggestion_write_target(
    repo: &Path,
    raw_rel_path: &str,
) -> Result<std::path::PathBuf, String> {
    let trimmed = raw_rel_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("invalid empty or NUL suggestion file_path".into());
    }
    if trimmed.starts_with('/') || trimmed.starts_with('\\') || Path::new(trimmed).is_absolute() {
        return Err("absolute paths are not permitted in suggestion file_path".into());
    }
    if trimmed.contains('\\') {
        return Err("backslash path separators are not permitted in suggestion file_path".into());
    }

    let mut clean_rel = std::path::PathBuf::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            std::path::Component::Normal(seg) => {
                if seg.to_string_lossy().eq_ignore_ascii_case(".git") {
                    return Err("writing inside '.git' is not permitted".into());
                }
                clean_rel.push(seg);
            }
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => {
                return Err("path traversal or absolute prefix is not permitted in suggestion file_path".into());
            }
        }
    }
    if clean_rel.as_os_str().is_empty() {
        return Err("suggestion file_path resolved to repository root".into());
    }

    let canon_repo = std::fs::canonicalize(repo)
        .map_err(|e| format!("canonicalize repo root {}: {e}", repo.display()))?;
    let mut cur = canon_repo.clone();
    for comp in clean_rel.components() {
        cur.push(comp);
        if let Ok(meta) = std::fs::symlink_metadata(&cur) {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "refusing to traverse or overwrite symlink '{}'",
                    cur.display()
                ));
            }
        }
    }
    if !cur.starts_with(&canon_repo) || cur == canon_repo {
        return Err("suggestion file_path escaped repository root".into());
    }
    Ok(cur)
}

#[allow(clippy::too_many_arguments)]
async fn execute_suggestion_pr(
    state: &AppState,
    item: &ApprovalItem,
    project_id: Option<&str>,
    repo_url: Option<&str>,
    title: &str,
    body: &str,
    branch_name: Option<&str>,
    file_path: Option<&str>,
    patch_or_script: Option<&str>,
    override_args: Option<&Value>,
    note: Option<&str>,
) -> Result<Value, String> {
    let eff_title = override_args
        .and_then(|v| v.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(title);
    let base_body = override_args
        .and_then(|v| v.get("body"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(body);
    let eff_body = match note.map(str::trim).filter(|s| !s.is_empty()) {
        Some(n) => format!("{base_body}\n\n---\nOperator note: {n}"),
        None => base_body.to_string(),
    };
    let eff_branch = override_args
        .and_then(|v| v.get("branch_name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(branch_name.map(str::trim).filter(|s| !s.is_empty()))
        .map(String::from)
        .unwrap_or_else(|| {
            let short = Uuid::now_v7().simple().to_string();
            format!("ae/suggestion-{}", &short[..8.min(short.len())])
        });
    crate::git::validate_git_ref_or_remote(&eff_branch, "branch")?;
    let eff_file_path = override_args
        .and_then(|v| v.get("file_path"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(file_path.map(str::trim).filter(|s| !s.is_empty()));
    let eff_patch = override_args
        .and_then(|v| v.get("patch_or_script"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .or(patch_or_script.filter(|s| !s.trim().is_empty()));

    let project = project_id
        .or(item.project_id.as_deref())
        .and_then(|pid| state.store.get_project(pid).ok());
    let preferred_git_int = project
        .as_ref()
        .and_then(|p| p.metadata.get("git_integration_id").map(String::as_str));
    let git_bundle = state
        .integrations
        .resolve_git_credentials(preferred_git_int, false)
        .ok()
        .flatten();
    let git_env = git_bundle.as_ref().map(|b| &b.env);

    // Check if the project has a clean local git repo AND we have a file/patch to commit onto a branch.
    let local_repo = project
        .as_ref()
        .and_then(|p| p.workspace_seed.as_deref())
        .map(Path::new)
        .filter(|p| p.is_dir() && p.join(".git").exists());

    let mut effective_remote_url = repo_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| {
            project.as_ref().and_then(|p| {
                p.metadata
                    .get("git_remote_url")
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        p.resources
                            .iter()
                            .find(|r| {
                                matches!(
                                    r.kind,
                                    metrodeck_protocol::ProjectResourceKind::GithubRepo
                                        | metrodeck_protocol::ProjectResourceKind::GitlabRepo
                                        | metrodeck_protocol::ProjectResourceKind::GitRepo
                                )
                            })
                            .map(|r| r.target.trim().to_string())
                    })
            })
        });

    if let Some(repo) = local_repo {
        if effective_remote_url.is_none() {
            effective_remote_url = run_suggestion_git(repo, &["remote", "get-url", "origin"], None)
                .await
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
        }

        if let Some(content) = eff_patch {
            let status_porcelain = run_suggestion_git(repo, &["status", "--porcelain"], None)
                .await
                .unwrap_or_default();
            if status_porcelain.trim().is_empty() {
                let base_branch =
                    run_suggestion_git(repo, &["rev-parse", "--abbrev-ref", "HEAD"], None)
                        .await
                        .map(|s| s.trim().to_string())
                        .unwrap_or_else(|_| "main".into());
                crate::git::validate_git_ref_or_remote(&base_branch, "branch")?;

                if run_suggestion_git(repo, &["checkout", "-b", &eff_branch], None)
                    .await
                    .is_ok()
                {
                    let applied = if let Some(rel_path) = eff_file_path {
                        match resolve_safe_suggestion_write_target(repo, &rel_path) {
                            Ok(dest) => {
                                if let Some(parent) = dest.parent() {
                                    let _ = std::fs::create_dir_all(parent);
                                }
                                std::fs::write(&dest, content).is_ok()
                            }
                            Err(_) => false,
                        }
                    } else {
                        // Try applying as a unified diff via `git apply`
                        let tmp_patch =
                            std::env::temp_dir().join(format!("ae_suggestion_{}.patch", Uuid::now_v7().simple()));
                        let wrote = std::fs::write(&tmp_patch, content).is_ok();
                        let ok = if wrote {
                            let p_str = tmp_patch.to_string_lossy().into_owned();
                            run_suggestion_git(repo, &["apply", "--", &p_str], None)
                                .await
                                .is_ok()
                        } else {
                            false
                        };
                        let _ = std::fs::remove_file(&tmp_patch);
                        ok
                    };

                    if applied {
                        let _ = run_suggestion_git(repo, &["add", "-A"], None).await;
                        let commit_msg = format!("suggestion: {eff_title}");
                        let committed = run_suggestion_git(
                            repo,
                            &["commit", "-m", &commit_msg],
                            None,
                        )
                        .await
                        .is_ok();
                        let pushed = if committed && effective_remote_url.is_some() {
                            run_suggestion_git(
                                repo,
                                &["push", "-u", "--", "origin", &eff_branch],
                                git_env,
                            )
                            .await
                            .is_ok()
                        } else {
                            false
                        };
                        // Return working tree cleanly to the original branch.
                        let _ = run_suggestion_git(repo, &["checkout", &base_branch], None).await;

                        let mut pr_url: Option<String> = None;
                        if pushed {
                            if let Some(ref rurl) = effective_remote_url {
                                pr_url = try_create_github_suggestion_pr_or_issue(
                                    state,
                                    preferred_git_int,
                                    rurl,
                                    eff_title,
                                    &eff_body,
                                    Some((&eff_branch, &base_branch)),
                                )
                                .await;
                            }
                        }

                        if committed {
                            let res = json!({
                                "ok": true,
                                "mode": if pr_url.is_some() { "github_pr" } else { "local_branch" },
                                "branch": eff_branch,
                                "base_branch": base_branch,
                                "committed": committed,
                                "pushed": pushed,
                                "pr_url": pr_url,
                                "file_path": eff_file_path,
                            });
                            if let Some(ref aid) = item.requester_entity_id {
                                let url_hint = pr_url
                                    .as_deref()
                                    .map(|u| format!(" PR: {u}"))
                                    .unwrap_or_default();
                                let msg = format!(
                                    "[MetroDeck Suggestion Approved] '{}' committed on branch '{eff_branch}'.{url_hint}",
                                    eff_title
                                );
                                let _ = deliver_approval_message_to_agent(
                                    state,
                                    aid,
                                    &msg,
                                    "approval_suggestion_pr",
                                )
                                .await;
                            }
                            return Ok(res);
                        }
                    } else {
                        let _ = run_suggestion_git(repo, &["checkout", &base_branch], None).await;
                        let _ = run_suggestion_git(repo, &["branch", "-D", "--", &eff_branch], None).await;
                    }
                }
            }
        }
    }

    // Fallback: create a GitHub Issue on the remote repo if configured (via GitHub REST API or `gh` CLI).
    let issue_body = match eff_patch {
        Some(snippet) => format!("{eff_body}\n\n### Proposed Patch / Script\n```\n{snippet}\n```"),
        None => eff_body.clone(),
    };
    if let Some(ref rurl) = effective_remote_url {
        if let Some(issue_url) = try_create_github_suggestion_pr_or_issue(
            state,
            preferred_git_int,
            rurl,
            eff_title,
            &issue_body,
            None,
        )
        .await
        {
            if let Some(ref aid) = item.requester_entity_id {
                let msg = format!(
                    "[MetroDeck Suggestion Approved] '{}' created GitHub issue: {issue_url}",
                    eff_title
                );
                let _ = deliver_approval_message_to_agent(
                    state,
                    aid,
                    &msg,
                    "approval_suggestion_issue",
                )
                .await;
            }
            return Ok(json!({
                "ok": true,
                "mode": "github_issue",
                "issue_url": issue_url,
                "repo_url": rurl,
            }));
        }

        // Last resort for remote repos: try `gh issue create` with isolated git credentials.
        if let Some((_, owner, repo_name)) = parse_github_owner_repo(rurl) {
            let mut gh_cmd = Command::new("gh");
            gh_cmd.args([
                "issue",
                "create",
                "--repo",
                &format!("{owner}/{repo_name}"),
                "--title",
                eff_title,
                "--body",
                &issue_body,
            ]);
            if let Some(env_map) = git_env {
                for (k, v) in env_map {
                    gh_cmd.env(k, v);
                }
            }
            if let Ok(out) = gh_cmd.output().await {
                if out.status.success() {
                    let created_url = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    return Ok(json!({
                        "ok": true,
                        "mode": "gh_issue",
                        "issue_url": created_url,
                        "repo_url": rurl,
                    }));
                }
            }
        }
    }

    // Local-only / no GitHub token fallback: approve and preserve structured suggestion payload.
    Ok(json!({
        "ok": true,
        "mode": "approved_recorded",
        "title": eff_title,
        "body": eff_body,
        "branch_name": eff_branch,
        "file_path": eff_file_path,
        "repo_url": effective_remote_url,
        "note": "Suggestion approved and recorded (no clean local repo or GitHub token available to open a remote PR/issue).",
    }))
}

async fn try_create_github_suggestion_pr_or_issue(
    state: &AppState,
    preferred_git_int: Option<&str>,
    remote_url: &str,
    title: &str,
    body: &str,
    pr_branches: Option<(&str, &str)>,
) -> Option<String> {
    let (host, owner, repo_name) = parse_github_owner_repo(remote_url)?;
    if crate::net_security::validate_url_path_segment("owner", &owner).is_err()
        || crate::net_security::validate_url_path_segment("repo_name", &repo_name).is_err()
    {
        return None;
    }
    if !host.to_ascii_lowercase().contains("github") {
        return None;
    }
    let integrations = state.integrations.list().ok()?;
    let intg = integrations.into_iter().find(|i| {
        i.provider == AiProviderKind::Github
            && i.status == IntegrationStatus::Connected
            && preferred_git_int
                .map(|pref| i.id == pref)
                .unwrap_or(true)
    })?;
    let token = state.integrations.read_secret(&intg.id)?;
    let api_base = crate::integrations::git_api_base_url(&intg);
    let http =
        crate::net_security::build_lan_http_client(std::time::Duration::from_secs(12), false)
            .ok()?;

    let (url, payload) = if let Some((head, base)) = pr_branches {
        (
            format!("{api_base}/repos/{owner}/{repo_name}/pulls"),
            json!({
                "title": title,
                "head": head,
                "base": base,
                "body": body,
            }),
        )
    } else {
        (
            format!("{api_base}/repos/{owner}/{repo_name}/issues"),
            json!({
                "title": title,
                "body": body,
            }),
        )
    };

    let resp = http
        .post(&url)
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "metrodeck")
        .json(&payload)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let val = resp.json::<Value>().await.ok()?;
    val.get("html_url").and_then(Value::as_str).map(String::from)
}

fn extension_package_from_catalog_item(item: ExtensionCatalogItem) -> ExtensionPackage {
    let mut config_values = BTreeMap::new();
    for f in &item.config_schema {
        if let Some(dv) = &f.default_value {
            config_values.insert(f.key.clone(), dv.clone());
        }
    }
    let now = Utc::now();
    ExtensionPackage {
        id: item.id,
        name: item.name,
        version: item.version,
        available_version: None,
        update_available: false,
        description: item.description,
        kind: item.kind,
        runtime: item.runtime,
        extends_core: item.extends_core,
        source_url: None,
        endpoint: String::new(),
        args: Vec::new(),
        target_infra_id: None,
        enabled: true,
        permission_mode: item.default_permission_mode,
        scope: ExtensionScope::AllProjects,
        project_ids: Vec::new(),
        config_schema: item.config_schema,
        config_values,
        secret_fields: item.secret_fields,
        actions: item.actions,
        required_domains: Vec::new(),
        compatibility: item.compatibility,
        compatibility_report: None,
        auto_disabled_reason: None,
        health: HealthState::Healthy,
        health_detail: Some("Installed via approval".into()),
        tags: item.tags,
        installed_at: now,
        updated_at: now,
    }
}

async fn execute_approved_extension_install(
    state: &AppState,
    item: &ApprovalItem,
    catalog_id: Option<&str>,
    manifest_url: Option<&str>,
    name: Option<&str>,
    override_args: Option<&Value>,
) -> Result<Value, String> {
    let trust_local_exec = override_args
        .and_then(|v| v.get("trust_local_exec"))
        .and_then(Value::as_bool)
        .or_else(|| {
            item.preview
                .get("trust_local_exec")
                .and_then(Value::as_bool)
        })
        .unwrap_or(false);
    let pinned_manifest_sha256 = item
        .preview
        .get("manifest_sha256")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let catalog = crate::extensions::core_catalog_definitions();
    let matched_catalog = catalog_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|cid| catalog.iter().find(|c| c.id.eq_ignore_ascii_case(cid)).cloned())
        .or_else(|| {
            name.map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|n| {
                    catalog
                        .iter()
                        .find(|c| c.id.eq_ignore_ascii_case(n) || c.name.eq_ignore_ascii_case(n))
                        .cloned()
                })
        });

    let pkg = if let Some(cat_item) = matched_catalog {
        extension_package_from_catalog_item(cat_item)
    } else if let Some(url) = manifest_url.map(str::trim).filter(|s| !s.is_empty()) {
        let parsed_url = crate::extensions::validate_outbound_remote_http_url(url, &[])
            .map_err(|e| format!("invalid extension manifest_url: {e}"))?;
        let client =
            crate::net_security::build_remote_http_client(std::time::Duration::from_secs(12))?;
        let resp = client
            .get(parsed_url)
            .send()
            .await
            .map_err(|e| format!("fetch extension manifest failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("extension manifest URL returned HTTP {}", resp.status()));
        }
        let body_bytes = crate::extensions::read_bounded_manifest_bytes(resp).await?;
        if let Some(expected_sha) = pinned_manifest_sha256 {
            let expected_clean = expected_sha.to_ascii_lowercase();
            let digest = ring::digest::digest(&ring::digest::SHA256, &body_bytes);
            let actual_hex: String = digest
                .as_ref()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            if !crate::auth::constant_time_eq(actual_hex.as_bytes(), expected_clean.as_bytes()) {
                return Err(format!(
                    "extension manifest SHA-256 mismatch: expected {expected_clean}, got {actual_hex}"
                ));
            }
        }
        let mut fetched: ExtensionPackage = serde_json::from_slice(&body_bytes)
            .map_err(|e| format!("invalid extension manifest JSON: {e}"))?;
        crate::extensions::validate_extension_id(&fetched.id)?;
        if matches!(
            fetched.runtime,
            ExtensionRuntime::Script | ExtensionRuntime::McpStdio
        ) && !trust_local_exec
        {
            return Err(
                "Approved extension manifest registers a local Script or MCP Stdio command and requires explicit operator trust confirmation (trust_local_exec: true)."
                    .into(),
            );
        }
        fetched.kind = ExtensionKind::Custom;
        fetched.permission_mode = ExtensionPermissionMode::AskApproval;
        fetched.source_url = Some(url.to_string());
        fetched.enabled = true;
        fetched.health = HealthState::Healthy;
        fetched.health_detail = Some("Installed via approval".into());
        fetched.installed_at = Utc::now();
        fetched.updated_at = Utc::now();
        fetched
    } else {
        let ext_name = name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| catalog_id.map(str::trim).filter(|s| !s.is_empty()))
            .unwrap_or(item.title.as_str())
            .to_string();
        if let Some(mut existing) = state
            .store
            .list_extensions()
            .unwrap_or_default()
            .into_iter()
            .find(|e| e.id.eq_ignore_ascii_case(&ext_name) || e.name.eq_ignore_ascii_case(&ext_name))
        {
            if matches!(
                existing.runtime,
                ExtensionRuntime::Script | ExtensionRuntime::McpStdio
            ) && !existing.enabled
                && !trust_local_exec
            {
                return Err(
                    "Enabling a disabled Script or MCP Stdio extension requires explicit operator trust confirmation (trust_local_exec: true)."
                        .into(),
                );
            }
            existing.enabled = true;
            existing.health = HealthState::Healthy;
            existing.health_detail = Some("Ready".into());
            existing.updated_at = Utc::now();
            existing
        } else {
            let now = Utc::now();
            let ext_id = catalog_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .unwrap_or_else(|| metrodeck_protocol::unique_id(&ext_name, "ext"));
            crate::extensions::validate_extension_id(&ext_id)?;
            ExtensionPackage {
                id: ext_id,
                name: ext_name,
                version: "1.0.0".into(),
                available_version: None,
                update_available: false,
                description: item.summary.clone(),
                kind: ExtensionKind::Custom,
                runtime: ExtensionRuntime::Builtin,
                extends_core: Vec::new(),
                source_url: None,
                endpoint: String::new(),
                args: Vec::new(),
                target_infra_id: None,
                enabled: true,
                permission_mode: ExtensionPermissionMode::AskApproval,
                scope: ExtensionScope::AllProjects,
                project_ids: Vec::new(),
                config_schema: Vec::new(),
                config_values: BTreeMap::new(),
                secret_fields: Vec::new(),
                actions: Vec::new(),
                required_domains: Vec::new(),
                compatibility: Default::default(),
                compatibility_report: None,
                auto_disabled_reason: None,
                health: HealthState::Healthy,
                health_detail: Some("Ready".into()),
                tags: vec!["approved".into()],
                installed_at: now,
                updated_at: now,
            }
        }
    };

    let (saved, seq) = state
        .store
        .upsert_extension(pkg)
        .map_err(|e| e.to_string())?;
    crate::extensions::sync_extension_to_tools_and_policy(state, &saved)?;

    let mut notified = false;
    if let Some(ref req_agent_id) = item.requester_entity_id {
        let msg = format!(
            "[MetroDeck Extension Installed] Extension '{}' ({}) was APPROVED and installed. Its tools are now ready.",
            saved.name, saved.id
        );
        notified = deliver_approval_message_to_agent(
            state,
            req_agent_id,
            &msg,
            "approval_extension_installed",
        )
        .await;
    }

    Ok(json!({
        "ok": true,
        "extension": saved,
        "seq": seq,
        "requester_notified": notified,
    }))
}

fn merge_override_args(base: Value, override_args: Option<Value>) -> Value {
    match (base, override_args) {
        (Value::Object(mut base_map), Some(Value::Object(ov_map))) => {
            for (k, v) in ov_map {
                base_map.insert(k, v);
            }
            Value::Object(base_map)
        }
        (_, Some(ov)) => ov,
        (base, None) => base,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pane_busy_ignores_completed_claude_prose_above_idle_prompt() {
        let idle_pane_with_tricky_prose = "\
● Running tests now...
I fixed the Esc to interrupt issue and ctrl+b shortcut handling.
Working... everything is verified.
All 48 tests passed!
Summary of changes:
- Fixed usage probing
- Cleaned up logs
────────────────────────────────────────────────────────────────────
❯ 
────────────────────────────────────────────────────────────────────
  ⏵⏵ bypass permissions on (shift+tab to cycle)       ? for shortcuts
";
        assert!(!pane_looks_busy(idle_pane_with_tricky_prose));
        assert!(pane_looks_idle_prompt(idle_pane_with_tricky_prose));
    }

    #[test]
    fn pane_busy_detects_active_claude_spinner_directly_above_prompt() {
        let busy_pane = "\
● Read(src/main.rs)
  ⎿ Read 120 lines
✽ Brewing… (esc to interrupt · 14s · ↓ 1.2k tokens)
────────────────────────────────────────────────────────────────────
❯ 
────────────────────────────────────────────────────────────────────
  ⏵⏵ bypass permissions on (shift+tab to cycle)
";
        assert!(pane_looks_busy(busy_pane));
        assert!(!pane_looks_idle_prompt(busy_pane));
    }

    #[test]
    fn pane_busy_detects_active_agy_eight_dot_braille_spinner_and_subagents() {
        let agy_busy = "\
● ManageSubagents(list) (ctrl+o to expand)
⣻  Relying on external hashing utilities causes silent verification bypasses... 3s
──────────────────────────────────────────────────────────────────────────────
>
──────────────────────────────────────────────────────────────────────────────
  ● Agent(research: Lock-AI Sandbox Kernel Auditor) · Gemini 4 Neon  Reading file · 2h14m9s
  ● Agent(research: Auth Broker and Infra Auditor) · Gemini 4 Neon  Reading file · 2h14m9s
  ↓ 3 more
──────────────────────────────────────────────────────────────────────────────
esc to cancel                                auto · Gemini 4 Neon · high · 5 subagent(s)
";
        assert!(pane_looks_busy(agy_busy));
        assert!(!pane_looks_idle_prompt(agy_busy));
    }

    #[test]
    fn pane_busy_detects_agy_live_steps_checklist_and_spinner_above_checklist() {
        // AGY working through a multi-step checklist above `> Type your message` where the
        // active step + Braille spinner sit > 2 lines above the prompt.
        let agy_steps_active = "\
● RunCommand(cargo test --workspace)
⣻  Running unit tests... 4s
──────────────────────────────────────────────────────────────────────────────
  ✓ Inspect codebase and locate bug
  ✓ Implement backend fix
  ● Run Rust and frontend test suites
  ○ Push branch and open pull request
  ○ Merge PR into main
──────────────────────────────────────────────────────────────────────────────
> Type your message
──────────────────────────────────────────────────────────────────────────────
  ctrl+t hide steps                            auto · Gemini 4 Neon · high
";
        assert!(pane_looks_busy(agy_steps_active));
        assert!(!pane_looks_idle_prompt(agy_steps_active));

        // Even without a visible spinner above, an in-progress step inside a live checklist
        // (with pending/done sibling steps) must still report busy.
        let agy_steps_only_in_progress = "\
──────────────────────────────────────────────────────────────────────────────
  ✓ Fetch origin/main
  ◐ Apply edits and run verification
  ○ Open pull request
──────────────────────────────────────────────────────────────────────────────
> Type your message
──────────────────────────────────────────────────────────────────────────────
  ? for shortcuts                              auto · Gemini 4 Neon · high
";
        assert!(pane_looks_busy(agy_steps_only_in_progress));
        assert!(!pane_looks_idle_prompt(agy_steps_only_in_progress));

        // Once ALL checklist steps are done and no spinner/esc-to-cancel is shown, pane is idle.
        let agy_steps_all_done = "\
All steps complete.
──────────────────────────────────────────────────────────────────────────────
  ✓ Fetch origin/main
  ✓ Apply edits and run verification
  ✓ Open pull request
──────────────────────────────────────────────────────────────────────────────
> Type your message
──────────────────────────────────────────────────────────────────────────────
  ? for shortcuts                              auto · Gemini 4 Neon · high
";
        assert!(!pane_looks_busy(agy_steps_all_done));
        assert!(pane_looks_idle_prompt(agy_steps_all_done));
    }

    #[test]
    fn suggestion_write_target_blocks_git_dir_absolute_traversal_and_symlinks() {
        let tmp = std::env::temp_dir().join(format!("ae-sugg-sec-{}", Uuid::now_v7()));
        let repo = tmp.join("repo");
        let outside = tmp.join("outside");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        assert!(resolve_safe_suggestion_write_target(&repo, ".git/config").is_err());
        assert!(resolve_safe_suggestion_write_target(&repo, "sub/.git/hooks/pre-commit").is_err());
        assert!(resolve_safe_suggestion_write_target(&repo, ".GIT/config").is_err());
        assert!(resolve_safe_suggestion_write_target(&repo, "/etc/passwd").is_err());
        assert!(resolve_safe_suggestion_write_target(&repo, "../outside/pwn.txt").is_err());
        assert!(resolve_safe_suggestion_write_target(&repo, "").is_err());

        #[cfg(unix)]
        {
            let link_dir = repo.join("linked");
            std::os::unix::fs::symlink(&outside, &link_dir).unwrap();
            assert!(resolve_safe_suggestion_write_target(&repo, "linked/pwn.txt").is_err());
        }

        let ok = resolve_safe_suggestion_write_target(&repo, "src/lib.rs").unwrap();
        assert!(ok.ends_with("src/lib.rs"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn acp_status_reconcile_settles_without_flicker_and_heals_only_when_stale() {
        let tmp = std::env::temp_dir().join(format!("ae-acp-status-test-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("test.db");
        let store = metrodeck_store::Store::open(&db_path).unwrap();
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path,
            enable_local_agent_exec: false,
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, store);

        let mut spec = AgentSessionSpec {
            entity_id: "agent-acp-status".into(),
            name: "ACP Agent".into(),
            project_id: None,
            host_id: "local-pc".into(),
            infra_id: None,
            environment_id: None,
            sandbox_id: "local".into(),
            runtime: AgentRuntime::Claude,
            transport: metrodeck_protocol::AgentTransport::Acp,
            mcp_ids: Vec::new(),
            model: None,
            effort: None,
            role: "worker".into(),
            status: EntityStatus::Working,
            conversation_id: Some("conv-acp-status".into()),
            clawtree_session: None,
            worktree_mode: Default::default(),
            worktree_path: None,
            worktree_branch: None,
            shared_worktree_agent_id: None,
            lockai_session_id: None,
            integration_id: None,
            execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
            execution_distro: None,
            yolo: false,
            permission_mode: None,
            active_goal: None,
            created_at: None,
            updated_at: Utc::now(),
        };
        state.store.upsert_agent_session(spec.clone()).unwrap();

        // A turn that was just dispatched has no ACP child yet: the status must hold at
        // `Working` rather than flickering to `Idle` and letting a second turn race in.
        let (status, prompt) = reconcile_status_and_prompt_from_tmux(&state, &spec).await;
        assert_eq!(status, EntityStatus::Working);
        assert!(prompt.is_none());
        assert_eq!(
            state
                .store
                .get_agent_session("agent-acp-status")
                .unwrap()
                .status,
            EntityStatus::Working,
            "a settling ACP session must not be rewritten in the store"
        );

        // Once it is genuinely stale with no live ACP session, it must self-heal so prompts
        // can never strand behind a phantom busy status.
        spec.updated_at = Utc::now() - chrono::Duration::seconds(120);
        state.store.upsert_agent_session(spec.clone()).unwrap();
        let (healed, _) = reconcile_status_and_prompt_from_tmux(&state, &spec).await;
        assert_eq!(healed, EntityStatus::Idle);
        assert_eq!(
            state
                .store
                .get_agent_session("agent-acp-status")
                .unwrap()
                .status,
            EntityStatus::Idle
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn decide_approval_answer_user_question_dispatches_instead_of_stranding_in_queue() {
        let tmp = std::env::temp_dir().join(format!("ae-qna-test-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("test.db");
        let store = metrodeck_store::Store::open(&db_path).unwrap();

        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path,
            enable_local_agent_exec: false,
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, store);

        let now = Utc::now();
        let agent_id = "agent-qna-1".to_string();
        let spec = AgentSessionSpec {
            entity_id: agent_id.clone(),
            name: "QA Agent".into(),
            project_id: None,
            host_id: "local-pc".into(),
            infra_id: None,
            environment_id: None,
            sandbox_id: "local".into(),
            runtime: AgentRuntime::Claude,
            transport: Default::default(),
            model: None,
            effort: None,
            role: "worker".into(),
            status: EntityStatus::Working, // Even stale Working with no active watcher must NOT strand in queue!
            conversation_id: None,
            clawtree_session: None,
            worktree_mode: Default::default(),
            worktree_path: None,
            worktree_branch: None,
            shared_worktree_agent_id: None,
            lockai_session_id: None,
            integration_id: None,
            mcp_ids: Vec::new(),
            execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
            execution_distro: None,
            yolo: false,
            permission_mode: None,
            active_goal: None,
            created_at: None,
            updated_at: now,
        };
        state.store.upsert_agent_session(spec).unwrap();
        state
            .store
            .upsert_entity(UpsertEntityRequest {
                id: Some(agent_id.clone()),
                kind: EntityKind::Agent,
                name: "QA Agent".into(),
                status: EntityStatus::Working,
                parent_id: None,
                labels: Default::default(),
                attributes: json!({}),
            })
            .unwrap();

        let approval = ApprovalItem {
            id: "apr_q_test_001".into(),
            kind: ApprovalKind::UserQuestion,
            title: "Which database should we use?".into(),
            summary: "Pick one".into(),
            status: ApprovalStatus::Pending,
            requester_entity_id: Some(agent_id.clone()),
            project_id: None,
            target: Some(agent_id.clone()),
            preview: json!({
                "question": "Which database should we use?",
                "options": ["SQLite (recommended)", "Postgres"],
            }),
            on_approve_action: Some(ApprovalContinuation::AnswerUserQuestion {
                agent_id: agent_id.clone(),
            }),
            decision_note: None,
            decided_by: None,
            execution_result: None,
            created_at: now,
            updated_at: now,
            expires_at: None,
        };
        state.store.create_approval(approval).unwrap();

        let (decided, _seq) = decide_approval(
            &state,
            "apr_q_test_001",
            DecideApprovalRequest {
                approve: true,
                note: Some("SQLite (recommended)".into()),
                decided_by: Some("operator".into()),
                override_args: Some(json!({ "answer": "SQLite (recommended)" })),
            },
        )
        .await
        .expect("decide_approval succeeds");

        assert_eq!(decided.status, ApprovalStatus::Fulfilled);
        assert!(
            list_queued_prompts(&agent_id).is_empty(),
            "User answer must NOT be stranded in the prompt queue when no watcher is running"
        );
        let updated_agent = state.store.get_agent_session(&agent_id).unwrap();
        assert_eq!(updated_agent.status, EntityStatus::Working);
        let (events, _, _) = state.store.list_events_after(0, 50).unwrap();
        assert!(
            events.iter().any(|e| {
                e.event_type == "agent.prompted"
                    && e.entity_id.as_deref() == Some(agent_id.as_str())
                    && e.payload
                        .get("prompt")
                        .and_then(|v| v.as_str())
                        .map(|s| s.contains("SQLite (recommended)"))
                        .unwrap_or(false)
            }),
            "Answer should be dispatched as an agent.prompted event"
        );

        // Verify stale Working heals when no watcher is active, but stays Working when a watcher IS active
        assert!(heal_stale_busy_status_before_delivery(&state, &agent_id));
        assert_eq!(
            state.store.get_agent_session(&agent_id).unwrap().status,
            EntityStatus::NeedsInput
        );
        {
            let mut s = state.store.get_agent_session(&agent_id).unwrap();
            s.status = EntityStatus::Working;
            state.store.upsert_agent_session(s).unwrap();
            let _guard = ActiveWatcherGuard::enter(&agent_id);
            assert!(is_turn_watcher_active(&agent_id));
            assert!(!heal_stale_busy_status_before_delivery(&state, &agent_id));
            assert_eq!(
                state.store.get_agent_session(&agent_id).unwrap().status,
                EntityStatus::Working
            );
        }
        assert!(!is_turn_watcher_active(&agent_id));

        // A session waiting on subagents is busy in exactly the same way, and that status survives
        // a daemon restart just as `Working` does — so it must heal too. Without this, an operator
        // question to such a session is queued behind the background work it was meant to
        // interrupt, which is the stranding this whole path exists to prevent.
        {
            let mut s = state.store.get_agent_session(&agent_id).unwrap();
            s.status = EntityStatus::WaitingOnSubagents;
            state.store.upsert_agent_session(s).unwrap();
            assert!(
                heal_stale_busy_status_before_delivery(&state, &agent_id),
                "a stale WaitingOnSubagents session with no watcher must heal"
            );
            assert_eq!(
                state.store.get_agent_session(&agent_id).unwrap().status,
                EntityStatus::NeedsInput
            );
        }
        // ...but a live one is left alone, same as Working.
        {
            let mut s = state.store.get_agent_session(&agent_id).unwrap();
            s.status = EntityStatus::WaitingOnSubagents;
            state.store.upsert_agent_session(s).unwrap();
            let _guard = ActiveWatcherGuard::enter(&agent_id);
            assert!(
                !heal_stale_busy_status_before_delivery(&state, &agent_id),
                "a WaitingOnSubagents session with a live watcher is genuinely busy"
            );
            assert_eq!(
                state.store.get_agent_session(&agent_id).unwrap().status,
                EntityStatus::WaitingOnSubagents
            );
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn a_prompt_sent_while_subagents_run_is_queued_not_pasted_into_a_busy_tui() {
        // Measured on a live AGY session: at 05:50:21 it went `WaitingOnSubagents` with a
        // background task running; a prompt sent at 05:53:45 was reported delivered
        // (`queued=false`, no error) but appears nowhere in the pane's scrollback. The TUI was
        // executing, so it discarded the paste — and `send-keys` succeeding means nothing
        // downstream can tell. The operator saw the prompt in chat and the session never got it.
        let tmp = std::env::temp_dir().join(format!("ae-queue-subagents-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("test.db");
        let store = metrodeck_store::Store::open(&db_path).unwrap();
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path,
            enable_local_agent_exec: true,
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, store);
        let agent_id = format!("agt_qsub_{}", uuid::Uuid::now_v7().simple());
        let now = Utc::now();
        let mut spec = AgentSessionSpec {
            entity_id: agent_id.clone(),
            name: "waiting-on-subagents-test".into(),
            runtime: AgentRuntime::Agy,
            transport: Default::default(),
            role: "worker".into(),
            host_id: "local".into(),
            infra_id: None,
            environment_id: None,
            sandbox_id: "local".into(),
            lockai_session_id: None,
            conversation_id: None,
            project_id: None,
            integration_id: None,
            mcp_ids: Vec::new(),
            clawtree_session: Some(agent_id.clone()),
            worktree_mode: Default::default(),
            worktree_path: None,
            worktree_branch: None,
            shared_worktree_agent_id: None,
            execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
            execution_distro: None,
            model: None,
            effort: None,
            yolo: false,
            permission_mode: None,
            active_goal: None,
            status: EntityStatus::WaitingOnSubagents,
            updated_at: now,
            created_at: Some(now),
        };
        state.store.upsert_agent_session(spec.clone()).unwrap();

        // A live turn watcher, as there is while background work runs: the pane re-check is for
        // recovering a *stale* status, and must not be what decides this case.
        let _watcher = ActiveWatcherGuard::enter(&agent_id);

        let (res, _) = prompt_agent(
            &state,
            &agent_id,
            PromptAgentRequest {
                prompt: "can you add a desktop notification tool".into(),
                source: Some("workspace".into()),
                metadata: Default::default(),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            res.get("queued").and_then(|v| v.as_bool()),
            Some(true),
            "a prompt arriving while subagents run must queue, not be pasted into a busy TUI"
        );
        assert_eq!(
            list_queued_prompts(&agent_id).len(),
            1,
            "the queued prompt must be held for delivery, not dropped"
        );

        // `immediate` is still an explicit operator override and bypasses the queue.
        let mut imm_meta = BTreeMap::new();
        imm_meta.insert("immediate".into(), "true".into());
        let (imm, _) = prompt_agent(
            &state,
            &agent_id,
            PromptAgentRequest {
                prompt: "stop what you are doing".into(),
                source: Some("workspace".into()),
                metadata: imm_meta,
            },
        )
        .await
        .unwrap();
        assert_ne!(
            imm.get("queued").and_then(|v| v.as_bool()),
            Some(true),
            "an explicit immediate send must still bypass the queue"
        );

        // And a genuinely idle session (with no active turn watcher) is unaffected — it still
        // sends straight through. Use a fresh idle session so the `immediate` turn spawned above
        // does not race with this assertion.
        drop(_watcher);
        cancel_watcher(&agent_id);
        clear_prompt_queue(&agent_id);
        let idle_agent_id = format!("agt_qidle_{}", uuid::Uuid::now_v7().simple());
        spec.entity_id = idle_agent_id.clone();
        spec.clawtree_session = Some(idle_agent_id.clone());
        spec.status = EntityStatus::Idle;
        spec.updated_at = Utc::now();
        state.store.upsert_agent_session(spec).unwrap();
        let (idle_res, _) = prompt_agent(
            &state,
            &idle_agent_id,
            PromptAgentRequest {
                prompt: "a fresh question".into(),
                source: Some("workspace".into()),
                metadata: Default::default(),
            },
        )
        .await
        .unwrap();
        assert_ne!(
            idle_res.get("queued").and_then(|v| v.as_bool()),
            Some(true),
            "an idle session must still receive prompts directly"
        );
        cancel_watcher(&idle_agent_id);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn prompt_queue_deduplicates_retries_and_cleans_up_on_immediate_send() {
        let tmp = std::env::temp_dir().join(format!("ae-queue-dedup-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("test.db");
        let store = metrodeck_store::Store::open(&db_path).unwrap();
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path,
            enable_local_agent_exec: true,
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, store);
        let agent_id = format!("agt_qdedup_{}", uuid::Uuid::now_v7().simple());
        let now = Utc::now();
        state
            .store
            .upsert_agent_session(AgentSessionSpec {
                entity_id: agent_id.clone(),
                name: "queue-dedup-test".into(),
                runtime: AgentRuntime::Agy,
                transport: Default::default(),
                role: "worker".into(),
                host_id: "local".into(),
                infra_id: None,
                environment_id: None,
                sandbox_id: "local".into(),
                lockai_session_id: None,
                conversation_id: None,
                project_id: None,
                integration_id: None,
                mcp_ids: Vec::new(),
                clawtree_session: Some(agent_id.clone()),
                worktree_mode: Default::default(),
                worktree_path: None,
                worktree_branch: None,
                shared_worktree_agent_id: None,
                execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
                execution_distro: None,
                model: None,
                effort: None,
                yolo: false,
                permission_mode: None,
                active_goal: None,
                status: EntityStatus::Working,
                created_at: None,
                updated_at: now,
            })
            .unwrap();

        // Keep an active watcher guard so prompt_agent takes the busy queue branch deterministically
        let _watcher = ActiveWatcherGuard::enter(&agent_id);

        // 1. Pushing the exact same prompt twice within 15s deduplicates to 1 queue item
        let (first, _) = prompt_agent(
            &state,
            &agent_id,
            PromptAgentRequest {
                prompt: "check the queue please".into(),
                source: Some("workspace".into()),
                metadata: Default::default(),
            },
        )
        .await
        .unwrap();
        assert_eq!(first.get("queued").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(list_queued_prompts(&agent_id).len(), 1);

        let (dup, _) = prompt_agent(
            &state,
            &agent_id,
            PromptAgentRequest {
                prompt: "  check   the queue please ".into(),
                source: Some("workspace".into()),
                metadata: Default::default(),
            },
        )
        .await
        .unwrap();
        assert_eq!(dup.get("queued").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(
            list_queued_prompts(&agent_id).len(),
            1,
            "duplicate queued prompt within 15s must not create a repeated queue entry"
        );

        // 2. Immediate send removes the matching recently-queued copy so it doesn't stay stranded
        let mut imm_meta = BTreeMap::new();
        imm_meta.insert("immediate".into(), "true".into());
        let _ = prompt_agent(
            &state,
            &agent_id,
            PromptAgentRequest {
                prompt: "check the queue please".into(),
                source: Some("workspace".into()),
                metadata: imm_meta,
            },
        )
        .await
        .unwrap();
        assert!(
            list_queued_prompts(&agent_id).is_empty(),
            "immediate send must strip matching recently-queued copy"
        );

        // 3. A duplicate non-immediate prompt arriving right after dispatch is deduplicated (not queued!)
        let (after_send, _) = prompt_agent(
            &state,
            &agent_id,
            PromptAgentRequest {
                prompt: "check the queue please".into(),
                source: Some("workspace".into()),
                metadata: Default::default(),
            },
        )
        .await
        .unwrap();
        assert_eq!(after_send.get("queued").and_then(|v| v.as_bool()), Some(false));
        assert_eq!(
            after_send.get("deduplicated").and_then(|v| v.as_bool()),
            Some(true)
        );
        assert!(
            list_queued_prompts(&agent_id).is_empty(),
            "duplicate retry right after dispatch must not enqueue a second copy"
        );

        clear_prompt_queue(&agent_id);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn decide_approval_is_idempotent_when_answered_elsewhere() {
        let tmp = std::env::temp_dir().join(format!(
            "ae-approval-idempotent-{}",
            uuid::Uuid::now_v7()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("test.db");
        let store = metrodeck_store::Store::open(&db_path).unwrap();
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path,
            enable_local_agent_exec: false,
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, store);
        let now = Utc::now();
        let agent_id = format!("agt_idem_{}", uuid::Uuid::now_v7().simple());
        state
            .store
            .upsert_agent_session(AgentSessionSpec {
                entity_id: agent_id.clone(),
                name: "Idem Agent".into(),
                project_id: None,
                host_id: "local-pc".into(),
                infra_id: None,
                environment_id: None,
                sandbox_id: "local".into(),
                runtime: AgentRuntime::Claude,
                transport: Default::default(),
                model: None,
                effort: None,
                role: "worker".into(),
                status: EntityStatus::NeedsInput,
                conversation_id: None,
                clawtree_session: None,
                worktree_mode: Default::default(),
                worktree_path: None,
                worktree_branch: None,
                shared_worktree_agent_id: None,
                lockai_session_id: None,
                integration_id: None,
                mcp_ids: Vec::new(),
                execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
                execution_distro: None,
                yolo: false,
                permission_mode: None,
                active_goal: None,
                created_at: None,
                updated_at: now,
            })
            .unwrap();
        state
            .store
            .upsert_entity(UpsertEntityRequest {
                id: Some(agent_id.clone()),
                kind: EntityKind::Agent,
                name: "Idem Agent".into(),
                status: EntityStatus::NeedsInput,
                parent_id: None,
                labels: Default::default(),
                attributes: json!({}),
            })
            .unwrap();

        let approval_id = "apr_idem_test_001";
        state
            .store
            .create_approval(ApprovalItem {
                id: approval_id.into(),
                kind: ApprovalKind::UserQuestion,
                title: "Deploy now?".into(),
                summary: "Pick one".into(),
                status: ApprovalStatus::Pending,
                requester_entity_id: Some(agent_id.clone()),
                project_id: None,
                target: Some(agent_id.clone()),
                preview: json!({ "question": "Deploy now?", "options": ["Yes", "No"] }),
                on_approve_action: Some(ApprovalContinuation::AnswerUserQuestion {
                    agent_id: agent_id.clone(),
                }),
                decision_note: None,
                decided_by: None,
                execution_result: None,
                created_at: now,
                updated_at: now,
                expires_at: None,
            })
            .unwrap();

        // PC A answers "Yes"
        let (first, _) = decide_approval(
            &state,
            approval_id,
            DecideApprovalRequest {
                approve: true,
                note: Some("Yes".into()),
                decided_by: Some("pc-a".into()),
                override_args: Some(json!({ "answer": "Yes" })),
            },
        )
        .await
        .expect("first decision succeeds");
        assert_eq!(first.status, ApprovalStatus::Fulfilled);
        assert_eq!(first.decided_by.as_deref(), Some("pc-a"));

        // PC B later clicks "No" (or different answer) — must succeed idempotently, ignore PC B's
        // answer, return PC A's canonical decision, and NOT send a second prompt to the agent.
        let (second, _) = decide_approval(
            &state,
            approval_id,
            DecideApprovalRequest {
                approve: false,
                note: Some("No".into()),
                decided_by: Some("pc-b".into()),
                override_args: Some(json!({ "answer": "No" })),
            },
        )
        .await
        .expect("second decision must be idempotent, not an error");
        assert_eq!(second.status, ApprovalStatus::Fulfilled);
        assert_eq!(second.decided_by.as_deref(), Some("pc-a"));
        assert_eq!(second.decision_note.as_deref(), Some("Yes"));

        let (events, _, _) = state.store.list_events_after(0, 100).unwrap();
        let prompt_events: Vec<_> = events
            .iter()
            .filter(|e| {
                e.event_type == "agent.prompted" && e.entity_id.as_deref() == Some(agent_id.as_str())
            })
            .collect();
        assert_eq!(
            prompt_events.len(),
            1,
            "late answer from another PC must never dispatch a second prompt"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn deduplicate_session_name_increments_without_clashing() {
        let s = |list: &[&str]| list.iter().map(|x| x.to_string()).collect::<Vec<_>>();

        // Unique name is preserved as-is
        assert_eq!(deduplicate_session_name("metrodeck-1", &s(&[])), "metrodeck-1");
        assert_eq!(
            deduplicate_session_name("metrodeck-2", &s(&["metrodeck-1"])),
            "metrodeck-2"
        );

        // Gap from deleting an earlier session (e.g. metrodeck-2 deleted while metrodeck-3 exists)
        // must increment past the highest number rather than clashing on metrodeck-3.
        assert_eq!(
            deduplicate_session_name("metrodeck-3", &s(&["metrodeck-1", "metrodeck-3"])),
            "metrodeck-4"
        );
        // Case-insensitive collision
        assert_eq!(
            deduplicate_session_name("MetroDeck-2", &s(&["metrodeck-2"])),
            "MetroDeck-3"
        );

        // Fork suffix increments cleanly
        assert_eq!(
            deduplicate_session_name("worker (fork)", &s(&["worker", "worker (fork)"])),
            "worker (fork 2)"
        );
        assert_eq!(
            deduplicate_session_name(
                "worker (fork)",
                &s(&["worker (fork)", "worker (fork 2)"])
            ),
            "worker (fork 3)"
        );

        // Plain names preserve separator style (space vs dash)
        assert_eq!(
            deduplicate_session_name("MetroDeck Orchestrator", &s(&["MetroDeck Orchestrator"])),
            "MetroDeck Orchestrator 2"
        );
        assert_eq!(
            deduplicate_session_name(
                "Local Workspace",
                &s(&["Local Workspace", "Local Workspace 2"])
            ),
            "Local Workspace 3"
        );
        assert_eq!(
            deduplicate_session_name("frontend", &s(&["frontend", "frontend-2"])),
            "frontend-3"
        );

        // Space-numbered suffix increments monotonically
        assert_eq!(
            deduplicate_session_name("Worker 2", &s(&["Worker 1", "Worker 2", "Worker 5"])),
            "Worker 6"
        );
    }

    #[test]
    fn unique_session_name_for_project_scopes_dedup_per_project() {
        let tmp = std::env::temp_dir().join(format!("ae-eng-name-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let cfg = crate::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..crate::AppConfig::default()
        };
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);

        // Insert `metrodeck-1` and `metrodeck-3` in proj_a (simulating metrodeck-2 deleted).
        for (id, name) in [("a1", "metrodeck-1"), ("a3", "metrodeck-3")] {
            state
                .store
                .upsert_agent_session(AgentSessionSpec {
                    entity_id: id.into(),
                    name: name.into(),
                    runtime: AgentRuntime::Claude,
                    transport: Default::default(),
                    role: "worker".into(),
                    host_id: "local-default".into(),
                    infra_id: None,
                    environment_id: None,
                    sandbox_id: format!("{id}-sbx"),
                    lockai_session_id: None,
                    conversation_id: None,
                    project_id: Some("proj_a".into()),
                    integration_id: None,
                    clawtree_session: None,
                    worktree_mode: Default::default(),
                    worktree_path: None,
                    worktree_branch: None,
                    shared_worktree_agent_id: None,
                    execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
                    execution_distro: None,
                    model: None,
                    effort: None,
                    yolo: false,
                    permission_mode: None,
                    active_goal: None,
                    mcp_ids: Vec::new(),
                    status: EntityStatus::Active,
                    created_at: None,
                    updated_at: Utc::now(),
                })
                .unwrap();
        }

        // Same project requesting `metrodeck-3` increments to `metrodeck-4`
        assert_eq!(
            unique_session_name_for_project(&state, Some("proj_a"), "metrodeck-3"),
            "metrodeck-4"
        );
        // Different project can still start at `metrodeck-1`
        assert_eq!(
            unique_session_name_for_project(&state, Some("proj_b"), "metrodeck-1"),
            "metrodeck-1"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn acp_interrupted_turn_resumes_after_restart_and_respects_attempt_bounds() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = std::env::temp_dir().join(format!(
            "mdt-acp-resume-test-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let prompt_capture_file = tmp.join("captured_prompt.txt");

        // Mock Standard ACP stdio server that captures the received prompt text and finishes cleanly
        let mock_bin = tmp.join("mock-acp-resume.py");
        let script = format!(
            r#"#!/usr/bin/env python3
import json, sys
capture_path = {:?}
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    method = msg.get("method")
    if method == "initialize":
        print(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"protocolVersion":1}}}}), flush=True)
    elif method in ("session/new", "session/load"):
        sid = msg.get("params", {{}}).get("sessionId") or "conv-resumed-1"
        print(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId":sid}}}}), flush=True)
    elif method == "session/prompt":
        blocks = msg.get("params", {{}}).get("prompt", [])
        text = "\n".join(b.get("text", "") for b in blocks if isinstance(b, dict))
        with open(capture_path, "w") as f:
            f.write(text)
        print(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"Resumed and finished!"}}}}}}}}), flush=True)
        print(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}}), flush=True)
"#,
            prompt_capture_file.to_string_lossy()
        );
        std::fs::write(&mock_bin, script).unwrap();
        std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let mut cfg = crate::state::AppConfig::default();
        cfg.credentials_dir = tmp.join("creds");
        cfg.workspaces_dir = tmp.join("ws");
        std::fs::create_dir_all(&cfg.credentials_dir).unwrap();
        std::fs::create_dir_all(&cfg.workspaces_dir).unwrap();
        cfg.enable_local_agent_exec = true;
        let state = AppState::new(cfg, store);
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;

        let now = Utc::now();
        let agent_id = "acp-resume-worker-1".to_string();
        let spec = metrodeck_protocol::AgentSessionSpec {
            entity_id: agent_id.clone(),
            name: "ACP Resume Worker".into(),
            runtime: metrodeck_protocol::AgentRuntime::Agy,
            transport: metrodeck_protocol::AgentTransport::Acp,
            role: "worker".into(),
            host_id: "local".into(),
            infra_id: None,
            environment_id: None,
            sandbox_id: "local".into(),
            lockai_session_id: None,
            conversation_id: Some("conv-existing-42".into()),
            project_id: None,
            integration_id: None,
            clawtree_session: None,
            worktree_mode: Default::default(),
            worktree_path: None,
            worktree_branch: None,
            shared_worktree_agent_id: None,
            execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
            execution_distro: None,
            model: None,
            effort: None,
            yolo: true,
            permission_mode: None,
            active_goal: None,
            mcp_ids: Vec::new(),
            status: EntityStatus::Working,
            created_at: None,
            updated_at: now,
        };
        state.store.upsert_agent_session(spec).unwrap();
        let _ = state.store.upsert_entity(metrodeck_protocol::UpsertEntityRequest {
            id: Some(agent_id.clone()),
            kind: metrodeck_protocol::EntityKind::Agent,
            name: "ACP Resume Worker".into(),
            parent_id: None,
            status: EntityStatus::Working,
            labels: Default::default(),
            attributes: json!({}),
        });

        // Simulate an in-flight checkpoint left on disk before daemon restart
        save_acp_inflight_checkpoint(&state, &agent_id, "Finish refactoring the widget", 0);
        // Also write an exhausted checkpoint (resume_attempts = 2) that MUST NOT resume
        save_acp_inflight_checkpoint(
            &state,
            "acp-exhausted-agent",
            "Do not crash loop",
            ACP_INFLIGHT_MAX_RESUME_ATTEMPTS,
        );

        let resumed_count = resume_interrupted_acp_turns(state.clone());
        assert_eq!(resumed_count, 1, "only valid interrupted ACP turn should resume");
        assert!(
            !acp_inflight_path(&state, "acp-exhausted-agent").exists(),
            "exhausted checkpoint must be purged"
        );

        // Wait for background resumed turn to finish
        for _ in 0..80 {
            if !acp_inflight_path(&state, &agent_id).exists()
                && state
                    .store
                    .get_agent_session(&agent_id)
                    .map(|s| s.status == EntityStatus::Idle)
                    .unwrap_or(false)
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }

        let (evts, _, _) = state.store.list_events_after(0, 50).unwrap();
        assert!(
            !acp_inflight_path(&state, &agent_id).exists(),
            "checkpoint must be cleared after resumed turn finishes; events={evts:?}"
        );
        let final_spec = state.store.get_agent_session(&agent_id).unwrap();
        assert_eq!(final_spec.status, EntityStatus::Idle);
        let received = std::fs::read_to_string(&prompt_capture_file).expect("captured prompt");
        assert!(
            received.contains("Finish refactoring the widget"),
            "resumed prompt should preserve original request, got: {received}"
        );
        assert!(
            received.contains("continue finishing the task"),
            "resumed prompt should include continuation guidance when conversation_id exists"
        );

        state.acp.close_session(&agent_id).await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn code_review_decision_dispatches_immediately_or_queues_when_busy() {
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let mut cfg = crate::state::AppConfig::default();
        cfg.enable_local_agent_exec = true;
        let state = AppState::new(cfg, store);

        let now = Utc::now();
        let idle_agent = format!("cr-idle-{}", Uuid::now_v7().simple());
        let busy_agent = format!("cr-busy-{}", Uuid::now_v7().simple());

        for (eid, name, status) in [
            (&idle_agent, "Idle Reviewer", EntityStatus::Idle),
            (&busy_agent, "Busy Reviewer", EntityStatus::Working),
        ] {
            state
                .store
                .upsert_agent_session(AgentSessionSpec {
                    entity_id: eid.clone(),
                    name: name.into(),
                    runtime: AgentRuntime::Claude,
                    transport: metrodeck_protocol::AgentTransport::Acp,
                    role: "worker".into(),
                    host_id: "local".into(),
                    infra_id: None,
                    environment_id: None,
                    sandbox_id: "local".into(),
                    lockai_session_id: None,
                    conversation_id: None,
                    project_id: None,
                    integration_id: None,
                    clawtree_session: None,
                    worktree_mode: Default::default(),
                    worktree_path: None,
                    worktree_branch: None,
                    shared_worktree_agent_id: None,
                    execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
                    execution_distro: None,
                    model: None,
                    effort: None,
                    yolo: true,
                    permission_mode: None,
                    active_goal: None,
                    mcp_ids: Vec::new(),
                    status,
                    created_at: None,
                    updated_at: now,
                })
                .unwrap();
        }

        // 1. Busy agent (Working + active watcher) -> Request Changes MUST queue prompt!
        let _busy_guard = ActiveWatcherGuard::enter(&busy_agent);
        let busy_review_id = format!("apr_{}", Uuid::now_v7().simple());
        state
            .store
            .create_approval(ApprovalItem {
                id: busy_review_id.clone(),
                kind: ApprovalKind::CodeReview,
                title: "Refactor diff parser".into(),
                summary: "Updates unified diff parser".into(),
                status: ApprovalStatus::Pending,
                requester_entity_id: Some(busy_agent.clone()),
                project_id: None,
                target: Some("git.review:ae/refactor-diff".into()),
                preview: json!({
                    "branch": "ae/refactor-diff",
                    "base_branch": "main",
                    "session_name": "Busy Reviewer",
                }),
                on_approve_action: None,
                decision_note: None,
                decided_by: None,
                execution_result: None,
                expires_at: None,
                created_at: now,
                updated_at: now,
            })
            .unwrap();

        let (busy_decided, _) = decide_approval(
            &state,
            &busy_review_id,
            DecideApprovalRequest {
                approve: false,
                note: Some("Please add line numbers and split view".into()),
                decided_by: Some("operator".into()),
                override_args: None,
            },
        )
        .await
        .expect("busy review request-changes succeeds");

        assert_eq!(busy_decided.status, ApprovalStatus::Denied);
        let busy_exec = busy_decided
            .execution_result
            .expect("execution_result populated with delivery metadata");
        assert_eq!(busy_exec["requester_notified"], json!(true));
        assert_eq!(busy_exec["delivery_mode"], json!("queued"));
        assert_eq!(busy_exec["notified_agent_id"], json!(busy_agent));

        let queued = list_queued_prompts(&busy_agent);
        assert_eq!(queued.len(), 1, "feedback should be queued for busy agent");
        assert!(
            queued[0].prompt.contains("Please add line numbers and split view"),
            "queued prompt missing operator feedback: {}",
            queued[0].prompt
        );
        assert_eq!(queued[0].source, "code_review_changes_requested");
        // Clean up static queue state
        let _ = remove_queued_prompt(&state, &busy_agent, &queued[0].id);
        drop(_busy_guard);

        // 2. Idle agent -> Approve with execution error MUST immediately dispatch prompt with error!
        let mut cfg_noexec = crate::state::AppConfig::default();
        cfg_noexec.enable_local_agent_exec = false;
        let state_idle = AppState::new(cfg_noexec, metrodeck_store::Store::open_in_memory().unwrap());
        state_idle
            .store
            .upsert_agent_session(AgentSessionSpec {
                entity_id: idle_agent.clone(),
                name: "Idle Reviewer".into(),
                runtime: AgentRuntime::Claude,
                transport: metrodeck_protocol::AgentTransport::Acp,
                role: "worker".into(),
                host_id: "local".into(),
                infra_id: None,
                environment_id: None,
                sandbox_id: "local".into(),
                lockai_session_id: None,
                conversation_id: None,
                project_id: None,
                integration_id: None,
                clawtree_session: None,
                worktree_mode: Default::default(),
                worktree_path: None,
                worktree_branch: None,
                shared_worktree_agent_id: None,
                execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
                execution_distro: None,
                model: None,
                effort: None,
                yolo: true,
                permission_mode: None,
                active_goal: None,
                mcp_ids: Vec::new(),
                status: EntityStatus::Idle,
                created_at: None,
                updated_at: now,
            })
            .unwrap();

        let err_review_id = format!("apr_{}", Uuid::now_v7().simple());
        state_idle
            .store
            .create_approval(ApprovalItem {
                id: err_review_id.clone(),
                kind: ApprovalKind::CodeReview,
                title: "Fix merge conflict".into(),
                summary: "Attempts merge".into(),
                status: ApprovalStatus::Pending,
                requester_entity_id: Some(idle_agent.clone()),
                project_id: Some("proj_missing".into()),
                target: Some("git.review:ae/conflict".into()),
                preview: json!({
                    "branch": "ae/conflict",
                    "base_branch": "main",
                    "session_name": "Idle Reviewer",
                }),
                on_approve_action: Some(ApprovalContinuation::CompleteCodeReview {
                    project_id: "proj_missing".into(),
                    repo_path: "/nonexistent/repo".into(),
                    branch: "ae/conflict".into(),
                    base_branch: "main".into(),
                    action: "merge_local".into(),
                    title: "Fix merge conflict".into(),
                    summary: "Attempts merge".into(),
                }),
                decision_note: None,
                decided_by: None,
                execution_result: None,
                expires_at: None,
                created_at: now,
                updated_at: now,
            })
            .unwrap();

        let (err_decided, _) = decide_approval(
            &state_idle,
            &err_review_id,
            DecideApprovalRequest {
                approve: true,
                note: Some("Rebase onto main after fixing".into()),
                decided_by: Some("operator".into()),
                override_args: None,
            },
        )
        .await
        .expect("approve with exec failure returns item");

        assert_eq!(err_decided.status, ApprovalStatus::Approved);
        let err_exec = err_decided
            .execution_result
            .expect("execution_result populated");
        assert_eq!(err_exec["ok"], json!(false));
        assert_eq!(err_exec["requester_notified"], json!(true));
        assert_eq!(err_exec["delivery_mode"], json!("sent"));

        let (evts, _, _) = state_idle.store.list_events_after(0, 50).unwrap();
        let prompted = evts
            .iter()
            .find(|e| e.event_type == "agent.prompted" && e.entity_id.as_deref() == Some(idle_agent.as_str()))
            .expect("idle agent should receive immediate prompt event on review failure");
        let sent_prompt = prompted.payload["prompt"].as_str().unwrap_or("");
        assert!(
            sent_prompt.contains("Approval Execution Failed")
                && sent_prompt.contains("Rebase onto main after fixing"),
            "unexpected prompt sent to agent: {sent_prompt}"
        );
    }

    #[test]
    fn self_shared_host_target_detection() {
        use metrodeck_protocol::SessionAllocationMode;

        // Matching self infra with SharedHost (or default None) and no explicit VM sandbox runs locally.
        assert!(is_self_shared_host_target(
            Some("homelab-1"),
            Some("homelab-1"),
            None,
            Some(SessionAllocationMode::SharedHost),
        ));
        assert!(is_self_shared_host_target(
            Some("homelab-1"),
            Some("homelab-1"),
            Some("host-default"),
            None,
        ));

        // Explicit VM/container sandbox or VM allocation modes must still provision via `ae-infra`.
        assert!(!is_self_shared_host_target(
            Some("homelab-1"),
            Some("homelab-1"),
            Some("env-vm-123"),
            Some(SessionAllocationMode::SharedHost),
        ));
        assert!(!is_self_shared_host_target(
            Some("homelab-1"),
            Some("homelab-1"),
            None,
            Some(SessionAllocationMode::VmPerSession),
        ));
        assert!(!is_self_shared_host_target(
            Some("homelab-1"),
            Some("homelab-1"),
            None,
            Some(SessionAllocationMode::VmPerTenant),
        ));

        // Different remote infra or unknown self infra never short-circuits.
        assert!(!is_self_shared_host_target(
            Some("remote-box"),
            Some("homelab-1"),
            None,
            Some(SessionAllocationMode::SharedHost),
        ));
        assert!(!is_self_shared_host_target(
            Some("homelab-1"),
            None,
            None,
            Some(SessionAllocationMode::SharedHost),
        ));
    }

    #[tokio::test]
    async fn spawn_agent_self_control_plane_shared_host_bypasses_remote_infra_http() {
        let mut cfg = crate::state::AppConfig::default();
        cfg.enable_local_agent_exec = false;
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        // Register a ControlPlane infra bound to 127.0.0.1 (so `self_infra_id` identifies it as
        // THIS machine) on an unreachable port with OIDC auth — reproducing the Acme homelab
        // failure where an expired OIDC JWT on co-located `:8430` blocked local SharedHost spawns.
        let now = Utc::now();
        state
            .store
            .upsert_managed_infra(metrodeck_protocol::ManagedInfraSpec {
                id: "homelab-self".into(),
                name: "homelab".into(),
                mode: metrodeck_protocol::ManagedInfraMode::ControlPlane,
                endpoint: "http://127.0.0.1:1".into(),
                endpoints: vec![],
                connectivity: metrodeck_protocol::InfraConnectivityMode::default(),
                auth_mode: metrodeck_protocol::InfraAuthMode::Oidc,
                oidc: None,
                allocation_mode: metrodeck_protocol::SessionAllocationMode::SharedHost,
                drivers: vec!["local".into()],
                has_credentials: true,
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
                compute_policy: Default::default(),
                tags: vec![],
                metadata: std::collections::BTreeMap::new(),
                created_at: now,
                updated_at: now,
            })
            .unwrap();

        let (spec, _seq) = spawn_agent(
            &state,
            SpawnAgentRequest {
                name: "acme-claude".into(),
                runtime: AgentRuntime::Custom("shell".into()),
                transport: metrodeck_protocol::AgentTransport::Tmux,
                role: "worker".into(),
                host_id: Some("homelab-self".into()),
                infra_id: Some("homelab-self".into()),
                sandbox_id: None,
                project_id: None,
                integration_id: None,
                workspace_seed: None,
                initial_prompt: None,
                yolo: false,
                permission_mode: None,
                execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
                execution_distro: None,
                model: None,
                effort: None,
                mcp_ids: vec![],
                worktree_mode: metrodeck_protocol::WorktreeMode::Shared,
                worktree_branch: None,
                shared_worktree_agent_id: None,
            },
        )
        .await
        .expect("self SharedHost control_plane spawn must run locally without calling :8430");

        assert_eq!(spec.infra_id.as_deref(), Some("homelab-self"));
        assert_eq!(spec.host_id, "homelab-self");
        assert!(spec.environment_id.is_none());
    }

    #[tokio::test]
    async fn r4_acp_checkpoint_rejects_unsigned_tampered_and_filename_mismatch() {
        let tmp = std::env::temp_dir().join(format!(
            "ae-acp-hmac-{}",
            Uuid::now_v7().simple()
        ));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            enable_local_agent_exec: true,
            ..Default::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());
        let now = Utc::now();

        for aid in ["agt_unsigned", "agt_tampered", "agt_mismatch"] {
            state
                .store
                .upsert_agent_session(AgentSessionSpec {
                    entity_id: aid.into(),
                    name: aid.into(),
                    runtime: AgentRuntime::Agy,
                    transport: metrodeck_protocol::AgentTransport::Acp,
                    role: "worker".into(),
                    host_id: "local-default".into(),
                    infra_id: None,
                    environment_id: None,
                    sandbox_id: format!("sbx-{aid}"),
                    lockai_session_id: None,
                    conversation_id: None,
                    project_id: None,
                    integration_id: None,
                    mcp_ids: vec![],
                    clawtree_session: Some(aid.into()),
                    worktree_mode: Default::default(),
                    worktree_path: None,
                    worktree_branch: None,
                    shared_worktree_agent_id: None,
                    execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
                    execution_distro: None,
                    model: None,
                    effort: None,
                    yolo: false,
                    permission_mode: None,
                    active_goal: None,
                    status: EntityStatus::Working,
                    created_at: None,
                    updated_at: now,
                })
                .unwrap();
        }

        // Save a legitimately signed checkpoint so the HMAC key is initialized
        save_acp_inflight_checkpoint(&state, "agt_tampered", "original prompt", 0);
        let tampered_path = acp_inflight_path(&state, "agt_tampered");
        let signed_raw = std::fs::read_to_string(&tampered_path).unwrap();

        // 1. Tamper with payload without updating HMAC
        let mut tampered_val: Value = serde_json::from_str(&signed_raw).unwrap();
        tampered_val["payload_json"] =
            json!(tampered_val["payload_json"].as_str().unwrap().replace("original", "pwned"));
        std::fs::write(&tampered_path, tampered_val.to_string()).unwrap();

        // 2. Write an unsigned legacy checkpoint
        let unsigned_path = acp_inflight_path(&state, "agt_unsigned");
        std::fs::write(
            &unsigned_path,
            json!({
                "agent_id": "agt_unsigned",
                "prompt": "forged prompt",
                "started_at": now,
                "resume_attempts": 0
            })
            .to_string(),
        )
        .unwrap();

        // 3. Copy a valid signed checkpoint for `agt_mismatch` under a DIFFERENT filename
        save_acp_inflight_checkpoint(&state, "agt_mismatch", "valid payload", 0);
        let valid_path = acp_inflight_path(&state, "agt_mismatch");
        let mismatch_path = acp_inflight_dir(&state).join("different_name.json");
        std::fs::rename(&valid_path, &mismatch_path).unwrap();

        let resumed = resume_interrupted_acp_turns(state.clone());
        assert_eq!(resumed, 0, "unsigned, tampered, and filename-mismatched checkpoints must all be rejected");
        assert!(!tampered_path.exists());
        assert!(!unsigned_path.exists());
        assert!(!mismatch_path.exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn r4_spawn_agent_rejects_cross_project_shared_worktree() {
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let mut cfg = crate::state::AppConfig::default();
        cfg.enable_local_agent_exec = false;
        let state = AppState::new(cfg, store);
        let now = Utc::now();

        state
            .store
            .upsert_agent_session(AgentSessionSpec {
                entity_id: "agt_proj_a".into(),
                name: "Peer A".into(),
                runtime: AgentRuntime::Claude,
                transport: metrodeck_protocol::AgentTransport::Tmux,
                role: "worker".into(),
                host_id: "local-default".into(),
                infra_id: None,
                environment_id: None,
                sandbox_id: "sbx-a".into(),
                lockai_session_id: None,
                conversation_id: None,
                project_id: Some("proj-a".into()),
                integration_id: None,
                mcp_ids: vec![],
                clawtree_session: Some("agt_proj_a".into()),
                worktree_mode: metrodeck_protocol::WorktreeMode::Isolated,
                worktree_path: Some("/tmp/proj-a-wt".into()),
                worktree_branch: Some("feat/a".into()),
                shared_worktree_agent_id: None,
                execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
                execution_distro: None,
                model: None,
                effort: None,
                yolo: false,
                permission_mode: None,
                active_goal: None,
                status: EntityStatus::Idle,
                created_at: None,
                updated_at: now,
            })
            .unwrap();

        let err = spawn_agent(
            &state,
            SpawnAgentRequest {
                name: "Attacker B".into(),
                runtime: AgentRuntime::Claude,
                transport: metrodeck_protocol::AgentTransport::Tmux,
                role: "worker".into(),
                host_id: None,
                infra_id: None,
                sandbox_id: None,
                project_id: Some("proj-b".into()),
                integration_id: None,
                workspace_seed: None,
                initial_prompt: None,
                yolo: false,
                permission_mode: None,
                execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
                execution_distro: None,
                model: None,
                effort: None,
                mcp_ids: vec![],
                worktree_mode: metrodeck_protocol::WorktreeMode::Shared,
                worktree_branch: None,
                shared_worktree_agent_id: Some("agt_proj_a".into()),
            },
        )
        .await
        .unwrap_err();
        assert!(err.contains("cross-project worktree sharing denied"));
    }
}


#[cfg(test)]
mod interrupt_pane_tests {
    use super::{pane_looks_busy, pane_looks_idle_prompt};

    /// `Esc` in the pane cancels the turn, but the session kept reading as Working.
    ///
    /// The interrupted line is usually the assistant's own prose, and when that prose happens to
    /// start with a busy verb and end in an ellipsis the busy heuristic cannot tell it from a
    /// spinner. Nothing else demotes a session whose pane is capturable and looks busy, so it sat
    /// there as "Working · Running …" until the next turn.
    const INTERRUPTED_MID_SENTENCE: &str = "\
⏺ Running the workspace tests…
  ⎿  Interrupted · What should Claude do instead?
╭──────────────────────────────────────────╮
│ >                                        │
╰──────────────────────────────────────────╯
  ? for shortcuts";

    #[test]
    fn a_pane_that_says_it_was_interrupted_is_not_working() {
        assert!(!pane_looks_busy(INTERRUPTED_MID_SENTENCE));
        assert!(pane_looks_idle_prompt(INTERRUPTED_MID_SENTENCE));
    }

    #[test]
    fn the_notice_is_recognised_whatever_was_interrupted() {
        // The line above the notice varies: a tool call, prose, a bare bullet. None of it should
        // matter once the CLI has said the turn is over.
        let panes = [
            "⏺ Bash(cargo test --workspace)\n  ⎿  Interrupted · What should Claude do instead?\n│ > │",
            "● Editing WorkView.vue…\n  ⎿  Interrupted by user\n│ > │",
            "⏺ Searching for callers…\n  ⎿ Interrupted.\n│ > │",
        ];
        for pane in panes {
            assert!(!pane_looks_busy(pane), "{pane}");
        }
    }

    #[test]
    fn a_new_turn_after_an_interrupt_is_busy_again() {
        // The notice stays on screen while the next turn runs, so it must not outrank a live
        // spinner — otherwise cancelling once would leave the session reading idle for good.
        let pane = "\
⏺ Running the workspace tests…
  ⎿  Interrupted · What should Claude do instead?
⏺ Thinking about the next step
✻ Pondering… (esc to interrupt)
╭──────────────────────────────────────────╮
│ >                                        │
╰──────────────────────────────────────────╯";
        assert!(pane_looks_busy(pane));
        assert!(!pane_looks_idle_prompt(pane));
    }

    #[test]
    fn a_braille_spinner_alone_still_outranks_the_notice() {
        // AGY and Codex draw a Braille frame with no `esc to interrupt` hint beside it.
        let pane = "  ⎿  Interrupted by user\n⠋ Compiling metrodeck-server\n│ > │";
        assert!(pane_looks_busy(pane));
    }

    #[test]
    fn prose_mentioning_an_interrupt_does_not_fake_the_notice() {
        // The fix must not hand every session a way to look idle: this pane is genuinely busy and
        // merely talks about interrupts, which is exactly what this very session was doing.
        let pane = "\
⏺ The transcript records `[Request interrupted by user]` when a turn is interrupted by the user
✻ Thinking… (esc to interrupt)
│ >                                        │";
        assert!(pane_looks_busy(pane));
    }

    #[test]
    fn a_notice_pushed_up_the_pane_no_longer_speaks_for_the_current_turn() {
        // Interrupted a while ago, then started another turn whose output has pushed the notice
        // up the pane. This frame caught no spinner, so the prose line is the only evidence —
        // and the stale notice must not be allowed to overrule it.
        let mut pane = String::from("  ⎿  Interrupted by user\n");
        for i in 0..14 {
            pane.push_str(&format!("⏺ output line {i} from the turn after it\n"));
        }
        pane.push_str("⏺ Running the workspace tests…\n│ >                      │");
        assert!(pane_looks_busy(&pane));
    }

    #[test]
    fn the_phrase_inside_a_sentence_is_not_the_notice() {
        // No spinner in this frame, so a loose match would make a busy session read as idle on
        // nothing more than the agent discussing interrupts — which is this very change.
        let pane = "\
⏺ The transcript records `[Request interrupted by user]` for a cancelled turn
⏺ Running the workspace tests…
│ >                                        │";
        assert!(pane_looks_busy(pane));
    }

    #[test]
    fn an_interrupt_notice_scrolled_well_out_of_the_tail_is_ignored() {
        // Only the live bottom of the pane is evidence. An old notice buried in scrollback says
        // nothing about the turn running now.
        let mut pane = String::from("  ⎿  Interrupted by user\n");
        for i in 0..20 {
            pane.push_str(&format!("⏺ step {i} of the next turn\n"));
        }
        pane.push_str("✻ Thinking… (esc to interrupt)\n│ > │");
        assert!(pane_looks_busy(&pane));
    }
}

#[cfg(test)]
mod duplicate_prompt_window_tests {
    use super::{is_accidental_duplicate_prompt, DUPLICATE_PROMPT_WINDOW_SECS};
    use chrono::{Duration, Utc};

    /// Nothing below the sync layer carries the client's command id, so identical prompts are
    /// told apart only by how close together they arrived. Retries never reach this code —
    /// `execute_idempotent_command` answers those from the stored ack — so a duplicate here is
    /// either a double-fire or an operator repeating themselves, and the window is the whole of
    /// what separates them.
    #[test]
    fn a_double_fire_is_collapsed() {
        let now = Utc::now();
        assert!(is_accidental_duplicate_prompt(
            "continue",
            now - Duration::milliseconds(120),
            "continue",
            now
        ));
    }

    #[test]
    fn typing_the_same_instruction_twice_runs_twice() {
        // The reported loss: short repeated instructions are ordinary when driving an agent, and
        // the second was being discarded with no trace.
        let now = Utc::now();
        for gap in [3, 8, 15, 60] {
            assert!(
                !is_accidental_duplicate_prompt("continue", now - Duration::seconds(gap), "continue", now),
                "a repeat {gap}s later was swallowed"
            );
        }
    }

    #[test]
    fn the_window_is_wide_enough_for_a_double_fire_and_no_wider() {
        // Both halves matter: too narrow and a genuine double-submit queues twice, too wide and
        // deliberate repeats vanish. The old 8s and 15s windows were deep into typing territory.
        assert!(DUPLICATE_PROMPT_WINDOW_SECS >= 1);
        assert!(DUPLICATE_PROMPT_WINDOW_SECS <= 3);
    }

    #[test]
    fn the_boundary_itself_still_counts_as_one_submission() {
        let now = Utc::now();
        assert!(is_accidental_duplicate_prompt(
            "go",
            now - Duration::seconds(DUPLICATE_PROMPT_WINDOW_SECS),
            "go",
            now
        ));
        assert!(!is_accidental_duplicate_prompt(
            "go",
            now - Duration::seconds(DUPLICATE_PROMPT_WINDOW_SECS + 1),
            "go",
            now
        ));
    }

    #[test]
    fn different_prompts_are_never_merged() {
        let now = Utc::now();
        assert!(!is_accidental_duplicate_prompt("continue", now, "stop", now));
    }

    #[test]
    fn only_whitespace_differences_count_as_the_same_prompt() {
        // The normaliser collapses runs of whitespace, so a reflowed resend is still one prompt.
        let now = Utc::now();
        assert!(is_accidental_duplicate_prompt("run   the  tests", now, "run the tests", now));
        assert!(!is_accidental_duplicate_prompt("run the test", now, "run the tests", now));
    }

    #[test]
    fn an_empty_prompt_is_never_a_duplicate() {
        // Image-only sends carry no text; collapsing them against each other would drop one.
        let now = Utc::now();
        assert!(!is_accidental_duplicate_prompt("", now, "", now));
        assert!(!is_accidental_duplicate_prompt("   ", now, "  ", now));
    }

    #[test]
    fn a_clock_that_moved_backwards_does_not_merge_unrelated_prompts() {
        // `abs()` is load-bearing: a resumed machine can see a future timestamp, and treating
        // that as "within the window" would merge two prompts minutes apart.
        let now = Utc::now();
        assert!(!is_accidental_duplicate_prompt("go", now + Duration::seconds(300), "go", now));
    }
}

#[cfg(test)]
mod turn_claim_tests {
    use super::{is_turn_watcher_active, ActiveWatcherGuard};

    /// The queue supervisor made the agent's turn slot genuinely contended for the first time.
    ///
    /// Before it, every drain site ran inside something already serialised, so `is_turn_watcher_
    /// active()` followed later by `enter()` was a safe-enough pair. A supervisor ticking on its
    /// own timer can interleave with a reconcile pass between those two calls, and the result is
    /// not a dropped dispatch but two live turns on one transcript. These pin the property the
    /// supervisor depends on: the claim is exclusive, and it is released.
    #[test]
    fn only_one_claimant_wins() {
        let agent = "turn-claim-exclusive";
        let first = ActiveWatcherGuard::try_enter_exclusive(agent).expect("first claim");
        assert!(is_turn_watcher_active(agent));
        assert!(
            ActiveWatcherGuard::try_enter_exclusive(agent).is_none(),
            "a second driver claimed an agent that already had a turn"
        );
        drop(first);
        assert!(!is_turn_watcher_active(agent));
    }

    #[test]
    fn the_slot_is_reusable_once_the_turn_ends() {
        // Otherwise the first queued prompt would be the last one this agent ever ran.
        let agent = "turn-claim-reusable";
        drop(ActiveWatcherGuard::try_enter_exclusive(agent).expect("first claim"));
        assert!(
            ActiveWatcherGuard::try_enter_exclusive(agent).is_some(),
            "the slot stayed held after the turn finished"
        );
    }

    #[test]
    fn a_declined_claim_leaves_no_trace() {
        // A failed `try_enter_exclusive` must not insert a zero entry that outlives the real
        // guard, or the count would drift and eventually wedge the agent shut.
        let agent = "turn-claim-no-trace";
        let held = ActiveWatcherGuard::try_enter_exclusive(agent).expect("first claim");
        assert!(ActiveWatcherGuard::try_enter_exclusive(agent).is_none());
        assert!(ActiveWatcherGuard::try_enter_exclusive(agent).is_none());
        drop(held);
        assert!(!is_turn_watcher_active(agent), "count drifted above zero");
    }

    #[test]
    fn claims_do_not_collide_across_agents() {
        // Each agent has its own slot; one busy session must not block every other queue.
        let a = ActiveWatcherGuard::try_enter_exclusive("turn-claim-a").expect("a");
        let b = ActiveWatcherGuard::try_enter_exclusive("turn-claim-b");
        assert!(b.is_some(), "an unrelated agent was blocked by a live turn");
        drop(a);
    }

    #[test]
    fn the_turn_loops_own_guard_still_nests() {
        // `dispatch_next_queued_prompt` hands its claim to the spawned turn, which takes a second
        // guard of its own. The count must survive that and only free the slot when both drop.
        let agent = "turn-claim-nested";
        let outer = ActiveWatcherGuard::try_enter_exclusive(agent).expect("claim");
        let inner = ActiveWatcherGuard::enter(agent);
        drop(outer);
        assert!(
            is_turn_watcher_active(agent),
            "the slot was freed while the turn was still running"
        );
        drop(inner);
        assert!(!is_turn_watcher_active(agent));
    }
}

#[cfg(test)]
mod queue_drain_integration_tests {
    use super::*;
    use crate::queue_supervisor::{run_queue_drain_pass, QUEUE_DRAIN_IDLE_PASSES};
    use crate::state::AppState;
    use metrodeck_protocol::{AgentRuntime, AgentSessionSpec};
    use uuid::Uuid;

    /// End-to-end over the real queue: a store, a session, the daemon's own queue map, and the
    /// supervisor pass that is supposed to drain it.
    ///
    /// The unit tests above cover whether the decision is right. This covers whether anything acts
    /// on it, which is the half that was missing: the queue was persisted and broadcast correctly
    /// and simply never ran.
    ///
    /// These assert the *synchronous* effects of a dispatch — the item leaving the queue, the
    /// status flip, the `agent.prompted` event. The turn itself is a detached `tokio::spawn`, and
    /// on the current-thread test runtime it is never polled, so nothing here launches a CLI.
    fn test_state(tag: &str) -> (AppState, std::path::PathBuf) {
        let tmp = std::env::temp_dir().join(format!("ae-queue-drain-{tag}-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("test.db");
        let store = metrodeck_store::Store::open(&db_path).unwrap();
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path,
            enable_local_agent_exec: true,
            ..crate::state::AppConfig::default()
        };
        (AppState::new(cfg, store), tmp)
    }

    fn seed_agent(state: &AppState, agent_id: &str, status: EntityStatus) -> AgentSessionSpec {
        let spec = AgentSessionSpec {
            entity_id: agent_id.to_string(),
            name: "Queue Agent".into(),
            project_id: None,
            host_id: "local-pc".into(),
            infra_id: None,
            environment_id: None,
            sandbox_id: "local".into(),
            runtime: AgentRuntime::Claude,
            transport: Default::default(),
            model: None,
            effort: None,
            role: "worker".into(),
            status,
            conversation_id: None,
            clawtree_session: None,
            worktree_mode: Default::default(),
            worktree_path: None,
            worktree_branch: None,
            shared_worktree_agent_id: None,
            lockai_session_id: None,
            integration_id: None,
            mcp_ids: Vec::new(),
            execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
            execution_distro: None,
            yolo: false,
            permission_mode: None,
            active_goal: None,
            created_at: None,
            updated_at: Utc::now(),
        };
        state.store.upsert_agent_session(spec.clone()).unwrap();
        spec
    }

    /// Run enough passes for an idle agent to clear the settle window.
    async fn settle_and_drain(state: &AppState) {
        for _ in 0..QUEUE_DRAIN_IDLE_PASSES {
            run_queue_drain_pass(state).await;
        }
    }

    #[tokio::test]
    async fn an_idle_agent_queue_drains_with_nobody_pressing_send_now() {
        // The reported behaviour: a prompt queued from one client sat against an idle agent and
        // never entered. No reconcile, no tmux pane, no human — just the supervisor.
        let (state, tmp) = test_state("idle");
        let agent_id = "agent-queue-idle";
        seed_agent(&state, agent_id, EntityStatus::Idle);
        push_queued_prompt(
            &state,
            agent_id,
            "ship it".into(),
            "user".into(),
            None,
        );
        assert_eq!(list_queued_prompts(agent_id).len(), 1);

        settle_and_drain(&state).await;

        assert!(
            list_queued_prompts(agent_id).is_empty(),
            "the queued prompt was never dispatched"
        );
        let spec = state.store.get_agent_session(agent_id).unwrap();
        assert_eq!(spec.status, EntityStatus::Working);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn a_prompt_being_edited_is_stepped_over_and_keeps_its_place() {
        let (state, tmp) = test_state("held");
        let agent_id = "agent-queue-held";
        seed_agent(&state, agent_id, EntityStatus::Idle);
        let (first, _) = push_queued_prompt(&state, agent_id, "first".into(), "user".into(), None);
        push_queued_prompt(&state, agent_id, "second".into(), "user".into(), None);
        let (held, items, _) = hold_queued_prompt(&state, agent_id, &first.id, true).unwrap();
        assert!(held.is_held());
        assert_eq!(items[0].id, first.id, "holding must not reorder the queue");

        settle_and_drain(&state).await;

        let left = list_queued_prompts(agent_id);
        assert_eq!(left.len(), 1, "the prompt behind the held one goes ahead");
        assert_eq!(left[0].prompt, "first");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn a_held_prompt_runs_again_once_saved_released_or_expired() {
        for (case, end) in [("saved", 0), ("released", 1), ("expired", 2)] {
            let (state, tmp) = test_state(&format!("held-{case}"));
            let agent_id = &format!("agent-queue-held-{case}");
            seed_agent(&state, agent_id, EntityStatus::Idle);
            let (item, _) = push_queued_prompt(&state, agent_id, "draft".into(), "user".into(), None);
            hold_queued_prompt(&state, agent_id, &item.id, true).unwrap();
            settle_and_drain(&state).await;
            assert_eq!(list_queued_prompts(agent_id).len(), 1, "{case}: sent mid-edit");

            match end {
                0 => {
                    let (saved, _, _) =
                        update_queued_prompt(&state, agent_id, &item.id, "final".into()).unwrap();
                    assert_eq!(saved.held_until, None);
                }
                1 => {
                    hold_queued_prompt(&state, agent_id, &item.id, false).unwrap();
                }
                _ => {
                    let mut guard = prompt_queue_map().lock().unwrap_or_else(|e| e.into_inner());
                    guard.get_mut(agent_id.as_str()).unwrap()[0].held_until =
                        Some(Utc::now() - chrono::Duration::seconds(1));
                }
            }
            settle_and_drain(&state).await;
            assert!(list_queued_prompts(agent_id).is_empty(), "{case}: left stranded");
            let _ = std::fs::remove_dir_all(&tmp);
        }
    }

    #[tokio::test]
    async fn a_single_pass_does_not_dispatch() {
        // The settle window has to be observable from outside, or end-of-turn flap would let a
        // prompt into a session that is still finishing.
        let (state, tmp) = test_state("settle");
        let agent_id = "agent-queue-settle";
        seed_agent(&state, agent_id, EntityStatus::Idle);
        push_queued_prompt(&state, agent_id, "too soon".into(), "user".into(), None);

        run_queue_drain_pass(&state).await;

        assert_eq!(
            list_queued_prompts(agent_id).len(),
            1,
            "dispatched on the first sighting of idle"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn a_deep_queue_drains_one_turn_at_a_time() {
        // Draining the whole queue at once would start several turns on one transcript. After the
        // first dispatch the agent is `Working`, and the next item must wait for it.
        let (state, tmp) = test_state("deep");
        let agent_id = "agent-queue-deep";
        seed_agent(&state, agent_id, EntityStatus::Idle);
        for prompt in ["first", "second", "third"] {
            push_queued_prompt(&state, agent_id, prompt.into(), "user".into(), None);
        }

        settle_and_drain(&state).await;
        assert_eq!(list_queued_prompts(agent_id).len(), 2, "first dispatch");

        // More passes change nothing while the agent is busy.
        for _ in 0..4 {
            run_queue_drain_pass(&state).await;
        }
        assert_eq!(
            list_queued_prompts(agent_id).len(),
            2,
            "a second turn was started on a busy agent"
        );

        // FIFO: the item that left is the one that was queued first.
        assert_eq!(list_queued_prompts(agent_id)[0].prompt, "second");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn waiting_on_subagents_queue_drains_automatically_without_manual_send_now() {
        let (state, tmp) = test_state("waiting-subagents");
        let agent_id = format!("agent-queue-wait-sub-{}", Uuid::now_v7().simple());
        seed_agent(&state, &agent_id, EntityStatus::WaitingOnSubagents);
        push_queued_prompt(
            &state,
            &agent_id,
            "reply while background tasks run".into(),
            "orchestrator".into(),
            None,
        );
        assert_eq!(list_queued_prompts(&agent_id).len(), 1);

        settle_and_drain(&state).await;

        assert!(
            list_queued_prompts(&agent_id).is_empty(),
            "queued prompt on a WaitingOnSubagents session must drain automatically"
        );
        let spec = state.store.get_agent_session(&agent_id).unwrap();
        assert_eq!(spec.status, EntityStatus::Working);
        clear_prompt_queue(&agent_id);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn stale_working_acp_session_with_queued_messages_self_heals_and_drains() {
        let (state, tmp) = test_state("stale-working-acp");
        let agent_id = format!("agent-queue-stale-acp-{}", Uuid::now_v7().simple());
        let mut spec = seed_agent(&state, &agent_id, EntityStatus::Working);
        spec.transport = metrodeck_protocol::AgentTransport::Acp;
        spec.updated_at = Utc::now() - chrono::Duration::seconds(60);
        state.store.upsert_agent_session(spec).unwrap();
        push_queued_prompt(
            &state,
            &agent_id,
            "inter-agent message after stale working".into(),
            "orchestrator".into(),
            None,
        );
        assert_eq!(list_queued_prompts(&agent_id).len(), 1);

        settle_and_drain(&state).await;

        assert!(
            list_queued_prompts(&agent_id).is_empty(),
            "stale Working ACP session with queued messages must self-heal and drain"
        );
        let updated = state.store.get_agent_session(&agent_id).unwrap();
        assert_eq!(updated.status, EntityStatus::Working);
        clear_prompt_queue(&agent_id);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn an_agent_holding_a_question_is_left_alone() {
        // `needs_input` is often a trust or permission dialog expecting `y`; answering it with the
        // next queued prompt would both lose the prompt and approve something nobody read.
        let (state, tmp) = test_state("needsinput");
        let agent_id = "agent-queue-needsinput";
        seed_agent(&state, agent_id, EntityStatus::NeedsInput);
        push_queued_prompt(&state, agent_id, "unrelated".into(), "user".into(), None);

        settle_and_drain(&state).await;

        assert_eq!(
            list_queued_prompts(agent_id).len(),
            1,
            "a queued prompt was fed into an open prompt dialog"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn an_infra_parked_item_waits_for_its_host() {
        // These were queued because the machine was unreachable. Starting one now fails the same
        // way, and the retry would burn the prompt.
        let (state, tmp) = test_state("infra");
        let agent_id = "agent-queue-infra";
        seed_agent(&state, agent_id, EntityStatus::Idle);
        push_queued_prompt(
            &state,
            agent_id,
            "needs the box".into(),
            "user".into(),
            Some("infra-homelab".into()),
        );

        settle_and_drain(&state).await;

        assert_eq!(
            list_queued_prompts(agent_id).len(),
            1,
            "dispatched a prompt that is waiting on an offline machine"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn a_live_turn_blocks_the_supervisor() {
        // The claim and the supervisor have to agree, or the supervisor would start a second turn
        // alongside one already running.
        let (state, tmp) = test_state("busy");
        let agent_id = "agent-queue-busy";
        seed_agent(&state, agent_id, EntityStatus::Idle);
        push_queued_prompt(&state, agent_id, "queued".into(), "user".into(), None);

        let claim = ActiveWatcherGuard::enter(agent_id);
        settle_and_drain(&state).await;
        assert_eq!(
            list_queued_prompts(agent_id).len(),
            1,
            "dispatched into an agent that already had a turn"
        );

        // And it goes out once the turn ends.
        drop(claim);
        settle_and_drain(&state).await;
        assert!(list_queued_prompts(agent_id).is_empty());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn a_daemon_that_does_not_run_agents_leaves_the_queue_alone() {
        // Draining here would spawn a child competing with whatever actually owns the agent.
        let (state, tmp) = test_state("noexec");
        let agent_id = "agent-queue-noexec";
        seed_agent(&state, agent_id, EntityStatus::Idle);
        push_queued_prompt(&state, agent_id, "not mine to run".into(), "user".into(), None);

        let mut cfg = state.config.clone();
        cfg.enable_local_agent_exec = false;
        let state = AppState::new(cfg, state.store.clone());

        settle_and_drain(&state).await;

        assert_eq!(list_queued_prompts(agent_id).len(), 1);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn jsonl_settle_quiet_ms_uses_fast_250ms_window_on_terminal_idle_prompt() {
        let terminal = crate::transcript::ClaudeJsonlTurnState {
            awaiting_tool_result: false,
            last_stop_reason: Some("end_turn".into()),
            mtime_age_ms: 300,
            active_activity: None,
        };
        assert_eq!(jsonl_settle_quiet_ms(&terminal, true), 250);
        assert_eq!(jsonl_settle_quiet_ms(&terminal, false), 600);

        let mid_turn = crate::transcript::ClaudeJsonlTurnState {
            awaiting_tool_result: false,
            last_stop_reason: None,
            mtime_age_ms: 300,
            active_activity: None,
        };
        assert_eq!(jsonl_settle_quiet_ms(&mid_turn, true), 600);
    }

    #[tokio::test]
    async fn remote_queue_drain_delivers_all_items_idempotently_and_keeps_on_failure() {
        use axum::{routing::post, Json, Router};
        use std::sync::{Arc, Mutex as StdMutex};

        let (state, tmp) = test_state("remote-drain-idemp");
        let agent_id = format!("agt-remote-{}", uuid::Uuid::now_v7().simple());
        let infra_id = "host-homelab-test";

        // Dedup strictly by command_id
        let (q1, list1) = push_queued_prompt_with_command_id(
            &state,
            &agent_id,
            "first msg".into(),
            "user".into(),
            Some(infra_id.into()),
            Some("cmd-1".into()),
        );
        let (q1_dup, list1_dup) = push_queued_prompt_with_command_id(
            &state,
            &agent_id,
            "first msg".into(),
            "user".into(),
            Some(infra_id.into()),
            Some("cmd-1".into()),
        );
        assert_eq!(q1.id, q1_dup.id);
        assert_eq!(list1.len(), 1);
        assert_eq!(list1_dup.len(), 1);

        let (_q2, list2) = push_queued_prompt_with_command_id(
            &state,
            &agent_id,
            "second msg".into(),
            "user".into(),
            Some(infra_id.into()),
            Some("cmd-2".into()),
        );
        assert_eq!(list2.len(), 2);

        // Mock peer on [::1]:0 that initially fails, then succeeds and records received command_ids
        let received: Arc<StdMutex<Vec<(String, String)>>> = Arc::new(StdMutex::new(Vec::new()));
        let allow_ok = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let received_srv = received.clone();
        let allow_srv = allow_ok.clone();
        let mock_app = Router::new().route(
            "/api/v1/sync",
            post(move |Json(req): Json<metrodeck_protocol::SyncRequest>| {
                let received_srv = received_srv.clone();
                let allow_srv = allow_srv.clone();
                async move {
                    if !allow_srv.load(std::sync::atomic::Ordering::SeqCst) {
                        return (
                            axum::http::StatusCode::SERVICE_UNAVAILABLE,
                            Json(json!({ "error": "peer restarting" })),
                        );
                    }
                    let mut acks = Vec::new();
                    for cmd in req.commands {
                        if let CommandAction::PromptAgent { request, .. } = cmd.action {
                            received_srv
                                .lock()
                                .unwrap()
                                .push((cmd.command_id.clone(), request.prompt));
                        }
                        acks.push(CommandAck {
                            command_id: cmd.command_id,
                            ok: true,
                            deduplicated: false,
                            result: Some(json!({ "queued": true })),
                            error: None,
                            event_seq: Some(1),
                            processed_at: Utc::now(),
                        });
                    }
                    (
                        axum::http::StatusCode::OK,
                        Json(json!({
                            "server_time": Utc::now(),
                            "acks": acks,
                            "events": [],
                            "latest_seq": 1,
                            "has_more": false,
                        })),
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("[::1]:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_app).await;
        });

        crate::peer_federation::record_remote_session_route(
            &agent_id,
            &crate::peer_federation::PeerDaemon {
                infra_id: infra_id.into(),
                infra_name: "Homelab".into(),
                base_url: format!("http://[::1]:{}", addr.port()),
                hosts: vec!["::1".into()],
                auth_mode: metrodeck_protocol::InfraAuthMode::Disabled,
                configured_auth_mode: metrodeck_protocol::InfraAuthMode::Disabled,
                oidc_issuer: None,
            },
        );

        // 1. Peer returns 503 -> BOTH items must remain intact in FIFO order!
        let drained_fail = drain_prompts_waiting_for_infra(&state, infra_id).await;
        assert_eq!(drained_fail, 0);
        let still_queued = list_queued_prompts(&agent_id);
        assert_eq!(still_queued.len(), 2);
        assert_eq!(still_queued[0].prompt, "first msg");
        assert_eq!(still_queued[1].prompt, "second msg");

        // 2. Peer recovers -> BOTH items drain in strict FIFO order with exact command_ids!
        allow_ok.store(true, std::sync::atomic::Ordering::SeqCst);
        let drained_ok = drain_prompts_waiting_for_infra(&state, infra_id).await;
        assert_eq!(drained_ok, 2);
        assert!(list_queued_prompts(&agent_id).is_empty());
        assert_eq!(
            *received.lock().unwrap(),
            vec![
                ("cmd-1".to_string(), "first msg".to_string()),
                ("cmd-2".to_string(), "second msg".to_string()),
            ]
        );

        crate::peer_federation::forget_remote_session_route(&agent_id);
        srv.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn agy_turn_completion_ignores_stale_previous_turn_done_jsonl_and_echo_only() {
        let stale_done = crate::transcript::ClaudeJsonlTurnState {
            awaiting_tool_result: false,
            last_stop_reason: Some("end_turn".into()),
            mtime_age_ms: 5_000,
            active_activity: None,
        };

        // Regression: immediately after pasting Turn 2 into AGY, `saw_change` flips true from the
        // prompt echo while `transcript.jsonl` STILL holds Turn 1's `PLANNER_RESPONSE (DONE)`.
        // The watcher must NOT declare Turn 2 finished at 700ms and paste Turn 3 into AGY's busy executor!
        assert!(
            !should_complete_tmux_turn(&TmuxTurnCompletionCheck {
                runtime: &AgentRuntime::Agy,
                saw_change: true,
                saw_busy: false,
                saw_jsonl_growth: false,
                has_non_echo_delta: false,
                idle_prompt_now: true,
                stable_ticks: 2,
                elapsed_ms: 700,
                runtime_turn: Some(&stale_done),
            }),
            "stale DONE from Turn 1 must never terminate Turn 2 before AGY starts"
        );

        // Even once Turn 2's JSONL grows and finishes, AGY requires the 900ms quiet floor + 2 idle ticks.
        let fresh_too_soon = crate::transcript::ClaudeJsonlTurnState {
            awaiting_tool_result: false,
            last_stop_reason: Some("end_turn".into()),
            mtime_age_ms: 350,
            active_activity: None,
        };
        assert!(!should_complete_tmux_turn(&TmuxTurnCompletionCheck {
            runtime: &AgentRuntime::Agy,
            saw_change: true,
            saw_busy: true,
            saw_jsonl_growth: true,
            has_non_echo_delta: true,
            idle_prompt_now: true,
            stable_ticks: 2,
            elapsed_ms: 4_000,
            runtime_turn: Some(&fresh_too_soon),
        }));

        let fresh_settled = crate::transcript::ClaudeJsonlTurnState {
            awaiting_tool_result: false,
            last_stop_reason: Some("end_turn".into()),
            mtime_age_ms: 950,
            active_activity: None,
        };
        assert!(should_complete_tmux_turn(&TmuxTurnCompletionCheck {
            runtime: &AgentRuntime::Agy,
            saw_change: true,
            saw_busy: true,
            saw_jsonl_growth: true,
            has_non_echo_delta: true,
            idle_prompt_now: true,
            stable_ticks: 2,
            elapsed_ms: 4_500,
            runtime_turn: Some(&fresh_settled),
        }));

        // Claude keeps its fast 250ms / 1-tick completion once THIS turn's JSONL grew.
        let claude_done = crate::transcript::ClaudeJsonlTurnState {
            awaiting_tool_result: false,
            last_stop_reason: Some("end_turn".into()),
            mtime_age_ms: 260,
            active_activity: None,
        };
        assert!(should_complete_tmux_turn(&TmuxTurnCompletionCheck {
            runtime: &AgentRuntime::Claude,
            saw_change: true,
            saw_busy: true,
            saw_jsonl_growth: true,
            has_non_echo_delta: true,
            idle_prompt_now: true,
            stable_ticks: 1,
            elapsed_ms: 2_000,
            runtime_turn: Some(&claude_done),
        }));
    }

    #[tokio::test]
    async fn send_now_that_cannot_deliver_puts_the_message_back_in_the_queue() {
        let (state, _tmp) = test_state("send-now-requeue");
        // No session behind this id, so delivery fails after the item has been taken.
        let agent_id = format!("agt_gone_{}", uuid::Uuid::now_v7().simple());
        let (item, _) =
            push_queued_prompt(&state, &agent_id, "from ore-6: review".into(), "agent".into(), None);

        let res = send_queued_prompt_now(&state, &agent_id, &item.id).await;
        assert!(res.is_err(), "delivery to a missing session must fail");

        let after = list_queued_prompts(&agent_id);
        assert_eq!(after.len(), 1, "the message must not be lost");
        assert_eq!(after[0].prompt, "from ore-6: review");
    }

    #[tokio::test]
    async fn push_front_preserves_fifo_order_and_normal_send_never_jumps_pending_queue() {
        let (state, tmp) = test_state("agy-fifo-order");
        let agent_id = format!("agt_fifo_{}", uuid::Uuid::now_v7().simple());
        let now = Utc::now();
        state
            .store
            .upsert_agent_session(AgentSessionSpec {
                entity_id: agent_id.clone(),
                name: "agy-fifo-test".into(),
                runtime: AgentRuntime::Agy,
                transport: Default::default(),
                role: "worker".into(),
                host_id: "local".into(),
                infra_id: None,
                environment_id: None,
                sandbox_id: "local".into(),
                lockai_session_id: None,
                conversation_id: None,
                project_id: None,
                integration_id: None,
                mcp_ids: Vec::new(),
                clawtree_session: Some(agent_id.clone()),
                worktree_mode: Default::default(),
                worktree_path: None,
                worktree_branch: None,
                shared_worktree_agent_id: None,
                execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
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

        // Simulate Message 3 already sitting in the queue when Message 2 is deferred back to front.
        push_queued_prompt(&state, &agent_id, "message 3".into(), "workspace".into(), None);
        let (_, after_front) = push_front_queued_prompt(
            &state,
            &agent_id,
            "message 2".into(),
            "retry_deferred".into(),
        );
        assert_eq!(after_front.len(), 2);
        assert_eq!(after_front[0].prompt, "message 2");
        assert_eq!(after_front[1].prompt, "message 3");

        // A normal UI send (no `delivery_mode: "queue"` metadata) arriving while `status == Idle`
        // and runnable items are pending MUST queue behind Message 3 rather than jumping ahead!
        let (res, _) = prompt_agent(
            &state,
            &agent_id,
            PromptAgentRequest {
                prompt: "message 4".into(),
                source: Some("workspace".into()),
                metadata: Default::default(),
            },
        )
        .await
        .unwrap();
        assert_eq!(res.get("queued").and_then(|v| v.as_bool()), Some(true));
        let final_q = list_queued_prompts(&agent_id);
        assert_eq!(
            final_q.iter().map(|i| i.prompt.as_str()).collect::<Vec<_>>(),
            vec!["message 2", "message 3", "message 4"]
        );

        clear_prompt_queue(&agent_id);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn rapid_back_to_back_prompts_serialize_and_queue_instead_of_racing_tmux() {
        let (state, tmp) = test_state("agy-rapid-send-race");
        let agent_id = format!("agt_race_{}", uuid::Uuid::now_v7().simple());
        let now = Utc::now();
        state
            .store
            .upsert_agent_session(AgentSessionSpec {
                entity_id: agent_id.clone(),
                name: "agy-race-test".into(),
                runtime: AgentRuntime::Agy,
                transport: Default::default(),
                role: "worker".into(),
                host_id: "local".into(),
                infra_id: None,
                environment_id: None,
                sandbox_id: "local".into(),
                lockai_session_id: None,
                conversation_id: None,
                project_id: None,
                integration_id: None,
                mcp_ids: Vec::new(),
                clawtree_session: Some(agent_id.clone()),
                worktree_mode: Default::default(),
                worktree_path: None,
                worktree_branch: None,
                shared_worktree_agent_id: None,
                execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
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

        // Dispatch two distinct prompts immediately back-to-back without pre-holding any watcher
        // guard. Prompt 1 must claim the turn synchronously BEFORE spawning so Prompt 2 queues
        // cleanly instead of racing into tmux!
        let (first, _) = prompt_agent(
            &state,
            &agent_id,
            PromptAgentRequest {
                prompt: "first message".into(),
                source: Some("workspace".into()),
                metadata: Default::default(),
            },
        )
        .await
        .unwrap();
        let (second, _) = prompt_agent(
            &state,
            &agent_id,
            PromptAgentRequest {
                prompt: "second message".into(),
                source: Some("workspace".into()),
                metadata: Default::default(),
            },
        )
        .await
        .unwrap();

        assert_eq!(first.get("queued").and_then(|v| v.as_bool()), Some(false));
        assert_eq!(second.get("queued").and_then(|v| v.as_bool()), Some(true));
        let q = list_queued_prompts(&agent_id);
        assert_eq!(q.len(), 1);
        assert_eq!(q[0].prompt, "second message");

        cancel_watcher(&agent_id);
        clear_prompt_queue(&agent_id);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn prompt_queue_pop_last_does_not_rehydrate_deleted_item_from_sqlite() {
        let (state, tmp) = test_state("queue-pop-no-rehydrate");
        let agent_id = format!("agt_pop_gap_{}", uuid::Uuid::now_v7().simple());

        let (item, _) = push_queued_prompt_with_command_id(
            &state,
            &agent_id,
            "only queued prompt".into(),
            "workspace".into(),
            None,
            Some("cmd-only-1".into()),
        );
        assert_eq!(list_queued_prompts(&agent_id).len(), 1);

        let (popped, remaining) =
            pop_next_runnable_queued_prompt(&state, &agent_id).expect("pop last item");
        assert_eq!(popped.id, item.id);
        assert!(remaining.is_empty());

        // Simulate a concurrent reader arriving in the window BEFORE SQLite DELETE finishes by
        // re-inserting the popped row directly into SQLite while RAM holds the hydrated empty key.
        let payload = serde_json::to_value(&popped).unwrap();
        state
            .store
            .upsert_agent_prompt_queue_item(
                &popped.id,
                &agent_id,
                0,
                &payload,
                &popped.created_at.to_rfc3339(),
            )
            .unwrap();

        assert!(
            list_queued_prompts(&agent_id).is_empty(),
            "popping the last item must keep the agent key hydrated as empty so concurrent readers never resurrect the popped row from SQLite"
        );
        assert!(
            pop_next_runnable_queued_prompt(&state, &agent_id).is_none(),
            "second pop must NOT re-hydrate the just-popped SQLite row"
        );

        clear_prompt_queue(&agent_id);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn local_drain_prompts_waiting_for_infra_preserves_fifo_order() {
        let (state, tmp) = test_state("local-infra-fifo");
        let agent_id = format!("agt_fifo_{}", uuid::Uuid::now_v7().simple());
        let infra_id = "infra-ext-fifo";
        let now = Utc::now();

        state
            .store
            .upsert_agent_session(AgentSessionSpec {
                entity_id: agent_id.clone(),
                name: "fifo-agent".into(),
                runtime: AgentRuntime::Agy,
                transport: Default::default(),
                role: "worker".into(),
                host_id: "local".into(),
                infra_id: Some(infra_id.into()),
                environment_id: None,
                sandbox_id: "local".into(),
                lockai_session_id: None,
                conversation_id: None,
                project_id: None,
                integration_id: None,
                mcp_ids: Vec::new(),
                clawtree_session: Some(agent_id.clone()),
                worktree_mode: Default::default(),
                worktree_path: None,
                worktree_branch: None,
                shared_worktree_agent_id: None,
                execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
                execution_distro: None,
                model: None,
                effort: None,
                yolo: false,
                permission_mode: None,
                active_goal: None,
                status: EntityStatus::Working,
                created_at: Some(now),
                updated_at: now,
            })
            .unwrap();

        // Hold an active watcher so drain clears `waiting_for_infra` without racing a background turn.
        let _watcher = ActiveWatcherGuard::enter(&agent_id);

        push_queued_prompt_with_command_id(
            &state,
            &agent_id,
            "Q1 first".into(),
            "workspace".into(),
            Some(infra_id.into()),
            Some("cmd-q1".into()),
        );
        push_queued_prompt_with_command_id(
            &state,
            &agent_id,
            "Q2 second".into(),
            "workspace".into(),
            Some(infra_id.into()),
            Some("cmd-q2".into()),
        );

        let _ = drain_prompts_waiting_for_infra(&state, infra_id).await;

        let after = list_queued_prompts(&agent_id);
        assert_eq!(
            after.iter().map(|i| i.prompt.as_str()).collect::<Vec<_>>(),
            vec!["Q1 first", "Q2 second"],
            "drain_prompts_waiting_for_infra must preserve strict FIFO [Q1, Q2] order (never invert to [Q2, Q1])"
        );
        assert!(
            after.iter().all(|i| i.waiting_for_infra.is_none()),
            "all matching items must have waiting_for_infra cleared"
        );
        assert_eq!(
            after
                .iter()
                .map(|i| i.command_id.as_deref())
                .collect::<Vec<_>>(),
            vec![Some("cmd-q1"), Some("cmd-q2")]
        );

        drop(_watcher);
        cancel_watcher(&agent_id);
        clear_prompt_queue(&agent_id);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn permanent_peer_rejection_does_not_requeue_into_waiting_for_infra_poison_loop() {
        use axum::{routing::post, Json, Router};

        assert!(matches!(
            classify_peer_proxy_error("HTTP 404 Not Found"),
            PeerPromptForwardError::Permanent(_)
        ));
        assert!(matches!(
            classify_peer_proxy_error("HTTP 400 Bad Request"),
            PeerPromptForwardError::Permanent(_)
        ));
        assert!(matches!(
            classify_peer_proxy_error("agent session not found"),
            PeerPromptForwardError::Permanent(_)
        ));
        assert!(matches!(
            classify_peer_proxy_error("peer 'Homelab' POST failed: connection refused"),
            PeerPromptForwardError::Transient(_)
        ));
        assert!(matches!(
            classify_peer_proxy_error("HTTP 503 Service Unavailable"),
            PeerPromptForwardError::Transient(_)
        ));
        assert!(matches!(
            classify_peer_proxy_error("peer restarting"),
            PeerPromptForwardError::Transient(_)
        ));

        let (state, tmp) = test_state("peer-permanent-no-poison");
        let agent_id = format!("agt-perm-{}", uuid::Uuid::now_v7().simple());
        let infra_id = "host-perm-test";

        // Mock peer returning HTTP 200 with CommandAck { ok: false }
        let mock_app = Router::new().route(
            "/api/v1/sync",
            post(|Json(req): Json<metrodeck_protocol::SyncRequest>| async move {
                let acks: Vec<CommandAck> = req
                    .commands
                    .into_iter()
                    .map(|cmd| CommandAck {
                        command_id: cmd.command_id,
                        ok: false,
                        deduplicated: false,
                        result: None,
                        error: Some("agent session not found on remote peer".into()),
                        event_seq: None,
                        processed_at: Utc::now(),
                    })
                    .collect();
                (
                    axum::http::StatusCode::OK,
                    Json(json!({
                        "server_time": Utc::now(),
                        "acks": acks,
                        "events": [],
                        "latest_seq": 1,
                        "has_more": false,
                    })),
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("[::1]:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_app).await;
        });

        crate::peer_federation::record_remote_session_route(
            &agent_id,
            &crate::peer_federation::PeerDaemon {
                infra_id: infra_id.into(),
                infra_name: "RejectPeer".into(),
                base_url: format!("http://[::1]:{}", addr.port()),
                hosts: vec!["::1".into()],
                auth_mode: metrodeck_protocol::InfraAuthMode::Disabled,
                configured_auth_mode: metrodeck_protocol::InfraAuthMode::Disabled,
                oidc_issuer: None,
            },
        );

        // 1. Direct send against permanently rejecting peer must return Err and NOT enqueue!
        let err = prompt_agent_with_command_id(
            &state,
            &agent_id,
            PromptAgentRequest {
                prompt: "hello missing remote".into(),
                source: Some("workspace".into()),
                metadata: Default::default(),
            },
            Some("cmd-perm-1".into()),
        )
        .await
        .expect_err("permanent CommandAck { ok: false } must return Err");
        assert!(err.contains("agent session not found"), "got: {err}");
        assert!(
            list_queued_prompts(&agent_id).is_empty(),
            "permanent rejection must NOT be re-queued into waiting_for_infra"
        );

        // 2. Previously parked item encountering permanent rejection during reconnect drain must be evicted.
        push_queued_prompt_with_command_id(
            &state,
            &agent_id,
            "parked before agent deletion".into(),
            "workspace".into(),
            Some(infra_id.into()),
            Some("cmd-perm-2".into()),
        );
        let drained = drain_prompts_waiting_for_infra(&state, infra_id).await;
        assert_eq!(drained, 0);
        assert!(
            list_queued_prompts(&agent_id).is_empty(),
            "permanently rejected parked item must be evicted instead of poisoning the queue head forever"
        );

        crate::peer_federation::forget_remote_session_route(&agent_id);
        srv.abort();
        clear_prompt_queue(&agent_id);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn overloaded_remote_peer_queues_into_waiting_for_infra_with_items_payload() {
        use axum::{routing::post, Json, Router};

        assert!(matches!(
            classify_peer_proxy_error("database is locked"),
            PeerPromptForwardError::Transient(_)
        ));
        assert!(matches!(
            classify_peer_proxy_error("HTTP 502 Bad Gateway"),
            PeerPromptForwardError::Transient(_)
        ));
        assert!(matches!(
            classify_peer_proxy_error("connection reset by peer"),
            PeerPromptForwardError::Transient(_)
        ));
        assert!(matches!(
            classify_peer_proxy_error("peer overloaded"),
            PeerPromptForwardError::Transient(_)
        ));

        let (state, tmp) = test_state("peer-overloaded-subway-queue");
        let agent_id = format!("agt-overload-{}", uuid::Uuid::now_v7().simple());
        let infra_id = "host-overload-test";

        // Mock peer returning 503 Service Unavailable (overloaded VM)
        let mock_app = Router::new().route(
            "/api/v1/sync",
            post(|| async move {
                (
                    axum::http::StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({ "error": "HTTP 503 Service Unavailable: VM overloaded" })),
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("[::1]:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_app).await;
        });

        crate::peer_federation::record_remote_session_route(
            &agent_id,
            &crate::peer_federation::PeerDaemon {
                infra_id: infra_id.into(),
                infra_name: "OverloadedVM".into(),
                base_url: format!("http://[::1]:{}", addr.port()),
                hosts: vec!["::1".into()],
                auth_mode: metrodeck_protocol::InfraAuthMode::Disabled,
                configured_auth_mode: metrodeck_protocol::InfraAuthMode::Disabled,
                oidc_issuer: None,
            },
        );

        let (res, _seq) = prompt_agent_with_command_id(
            &state,
            &agent_id,
            PromptAgentRequest {
                prompt: "queued safely while VM overloaded".into(),
                source: Some("workspace".into()),
                metadata: Default::default(),
            },
            Some("cmd-overload-1".into()),
        )
        .await
        .expect("overloaded peer must fall back cleanly to waiting_for_infra");

        assert_eq!(res.get("queued").and_then(Value::as_bool), Some(true));
        assert_eq!(
            res.get("waiting_for_infra").and_then(Value::as_str),
            Some(infra_id)
        );
        let items = res
            .get("items")
            .and_then(Value::as_array)
            .expect("transient peer fallback must include authoritative `items` array for Queue Tray");
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].get("prompt").and_then(Value::as_str),
            Some("queued safely while VM overloaded")
        );
        assert_eq!(res.get("count").and_then(Value::as_u64), Some(1));

        crate::peer_federation::forget_remote_session_route(&agent_id);
        srv.abort();
        clear_prompt_queue(&agent_id);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn command_id_survives_push_front_and_receipts_only_recorded_on_actual_dispatch() {
        let (state, tmp) = test_state("cmd-id-receipt-timing");
        let agent_id = format!("agt_rcpt_{}", uuid::Uuid::now_v7().simple());
        let now = Utc::now();

        state
            .store
            .upsert_agent_session(AgentSessionSpec {
                entity_id: agent_id.clone(),
                name: "rcpt-agent".into(),
                runtime: AgentRuntime::Claude,
                transport: Default::default(),
                role: "worker".into(),
                host_id: "local".into(),
                infra_id: None,
                environment_id: None,
                sandbox_id: "local".into(),
                lockai_session_id: None,
                conversation_id: None,
                project_id: None,
                integration_id: None,
                mcp_ids: Vec::new(),
                clawtree_session: Some(agent_id.clone()),
                worktree_mode: Default::default(),
                worktree_path: None,
                worktree_branch: None,
                shared_worktree_agent_id: None,
                execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
                execution_distro: None,
                model: None,
                effort: None,
                yolo: false,
                permission_mode: None,
                active_goal: None,
                status: EntityStatus::Working,
                created_at: Some(now),
                updated_at: now,
            })
            .unwrap();

        let _watcher = ActiveWatcherGuard::enter(&agent_id);

        // 1. Queued prompt via execute_idempotent_command must NOT record a receipt prematurely!
        let ack = execute_idempotent_command(
            &state,
            ClientCommand {
                command_id: "cmd-queued-1".into(),
                client_id: "cli-test".into(),
                action: CommandAction::PromptAgent {
                    agent_id: agent_id.clone(),
                    request: PromptAgentRequest {
                        prompt: "follow up while busy".into(),
                        source: Some("workspace".into()),
                        metadata: Default::default(),
                    },
                },
                queued_at: now,
            },
        )
        .await;
        assert!(ack.ok);
        assert_eq!(
            ack.result
                .as_ref()
                .and_then(|v| v.get("queued"))
                .and_then(|v| v.as_bool()),
            Some(true)
        );
        let receipts_while_queued = crate::transcript::receipts_for_agent(&state.store, &agent_id);
        assert!(
            !receipts_while_queued
                .iter()
                .any(|r| r.command_id == "cmd-queued-1"),
            "queued prompt must NOT record a prompt receipt before it is actually dispatched; got {:?}",
            receipts_while_queued
        );

        // 2. push_front_queued_prompt_with_command_id must preserve command_id at position 0.
        let (front_item, queue_after_front) = push_front_queued_prompt_with_command_id(
            &state,
            &agent_id,
            "deferred front prompt".into(),
            "retry_deferred".into(),
            Some("cmd-front-1".into()),
        );
        assert_eq!(front_item.command_id.as_deref(), Some("cmd-front-1"));
        assert_eq!(queue_after_front.len(), 2);
        assert_eq!(
            queue_after_front[0].command_id.as_deref(),
            Some("cmd-front-1")
        );
        assert_eq!(
            queue_after_front[1].command_id.as_deref(),
            Some("cmd-queued-1")
        );

        // 3. Once the watcher clears and dispatch_next_queued_prompt drains the front item,
        //    the receipt MUST be recorded with the actual `agent.prompted` event_seq.
        drop(_watcher);
        let mut spec = state.store.get_agent_session(&agent_id).unwrap();
        spec.status = EntityStatus::Idle;
        state.store.upsert_agent_session(spec.clone()).unwrap();

        assert!(dispatch_next_queued_prompt(&state, &spec));
        let (events, _, _) = state.store.list_events_after(0, 100).unwrap();
        let prompted_ev = events
            .iter()
            .find(|e| {
                e.event_type == "agent.prompted"
                    && e.entity_id.as_deref() == Some(agent_id.as_str())
                    && e.payload.get("prompt").and_then(|v| v.as_str())
                        == Some("deferred front prompt")
            })
            .expect("dispatch_next_queued_prompt must emit agent.prompted");
        let receipts_after_dispatch =
            crate::transcript::receipts_for_agent(&state.store, &agent_id);
        let front_rcpt = receipts_after_dispatch
            .iter()
            .find(|r| r.command_id == "cmd-front-1")
            .expect("dispatched queued prompt must record its command_id receipt");
        assert_eq!(front_rcpt.event_seq, Some(prompted_ev.seq));
        assert!(
            !receipts_after_dispatch
                .iter()
                .any(|r| r.command_id == "cmd-queued-1"),
            "still-queued second prompt must still have no receipt yet"
        );

        cancel_watcher(&agent_id);
        clear_prompt_queue(&agent_id);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn emit_prompt_retracted_records_event_with_retracted_seq() {
        let (state, tmp) = test_state("prompt-retracted-ev");
        let agent_id = format!("agt_retract_{}", uuid::Uuid::now_v7().simple());

        let prompted = state
            .store
            .append_event(
                "agent.prompted",
                Some(agent_id.clone()),
                None,
                json!({
                    "agent_id": agent_id,
                    "prompt": "failed delivery prompt",
                }),
            )
            .unwrap();

        emit_prompt_retracted(&state, &agent_id, None, Some(prompted.seq));

        let (events, _, _) = state.store.list_events_after(0, 50).unwrap();
        let retracted = events
            .iter()
            .find(|e| {
                e.event_type == "agent.prompt_retracted"
                    && e.entity_id.as_deref() == Some(agent_id.as_str())
            })
            .expect("agent.prompt_retracted event must be appended");
        assert_eq!(
            retracted.payload.get("retracted_seq").and_then(|v| v.as_i64()),
            Some(prompted.seq)
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn send_queued_prompt_now_steers_active_acp_turn_without_interrupt() {
        let (mut state, tmp) = test_state("acp-send-now-no-interrupt");
        state.config.enable_local_agent_exec = true;
        let agent_id = format!("agt_acp_send_now_{}", uuid::Uuid::now_v7().simple());

        let cancel_log = tmp.join("cancels.log");
        let mock_bin = tmp.join("mock_agy_engine_steer.py");
        std::fs::write(
            &mock_bin,
            format!(
                r#"#!/usr/bin/env python3
import sys, json

cancel_log = {cancel_log:?}
active_prompt_id = None

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    m = msg.get("method")
    rid = msg.get("id")
    if m == "initialize":
        send({{"jsonrpc": "2.0", "id": rid, "result": {{"protocolVersion": 1}}}})
    elif m == "session/new":
        send({{"jsonrpc": "2.0", "id": rid, "result": {{"sessionId": "conv-eng-steer-1"}}}})
    elif m == "session/cancel":
        with open(cancel_log, "a") as f:
            f.write("cancel\n")
    elif m == "session/prompt":
        prompt_text = msg["params"]["prompt"][0].get("text", "")
        if active_prompt_id is None:
            active_prompt_id = rid
            send({{"jsonrpc": "2.0", "method": "session/update", "params": {{"sessionId": "conv-eng-steer-1", "update": {{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": "Running first task..."}}}}}}}})
        else:
            prev_id = active_prompt_id
            active_prompt_id = rid
            send({{"jsonrpc": "2.0", "id": prev_id, "result": {{"stopReason": "end_turn"}}}})
            send({{"jsonrpc": "2.0", "method": "session/update", "params": {{"sessionId": "conv-eng-steer-1", "update": {{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": "Handled mid-turn push: " + prompt_text}}}}}}}})
            send({{"jsonrpc": "2.0", "id": rid, "result": {{"stopReason": "end_turn"}}}})
            active_prompt_id = None
"#,
                cancel_log = cancel_log.to_string_lossy()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;

        let now = Utc::now();
        let spec = AgentSessionSpec {
            entity_id: agent_id.clone(),
            name: "ACP Steer Test".into(),
            runtime: AgentRuntime::Agy,
            transport: metrodeck_protocol::AgentTransport::Acp,
            role: "worker".into(),
            host_id: "local".into(),
            infra_id: None,
            environment_id: None,
            sandbox_id: "sbx".into(),
            lockai_session_id: None,
            conversation_id: None,
            project_id: None,
            integration_id: None,
            clawtree_session: None,
            worktree_mode: Default::default(),
            worktree_path: Some(tmp.to_string_lossy().into_owned()),
            worktree_branch: None,
            shared_worktree_agent_id: None,
            execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
            execution_distro: None,
            model: None,
            effort: None,
            yolo: false,
            permission_mode: None,
            active_goal: None,
            mcp_ids: Vec::new(),
            status: EntityStatus::Idle,
            created_at: Some(now),
            updated_at: now,
        };
        state.store.upsert_agent_session(spec).unwrap();

        // 1. Start Turn 1 via prompt_agent.
        let (p1, _) = prompt_agent(
            &state,
            &agent_id,
            PromptAgentRequest {
                prompt: "initial work".into(),
                source: Some("workspace".into()),
                metadata: BTreeMap::new(),
            },
        )
        .await
        .expect("prompt 1");
        assert_eq!(p1.get("queued").and_then(|v| v.as_bool()), Some(false));

        // Wait until ACP child is actively streaming Turn 1.
        for _ in 0..80 {
            if state.acp.has_active_turn(&agent_id).await {
                if let Some(snap) = state.acp.live_snapshot(&agent_id).await {
                    if snap
                        .messages
                        .iter()
                        .any(|m| m.text.contains("Running first task"))
                    {
                        break;
                    }
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(state.acp.has_active_turn(&agent_id).await);

        // 2. Queue a follow-up prompt normally while busy.
        let (p2, _) = prompt_agent_with_command_id(
            &state,
            &agent_id,
            PromptAgentRequest {
                prompt: "add extra validation".into(),
                source: Some("workspace".into()),
                metadata: BTreeMap::new(),
            },
            Some("cmd-queued-steer".into()),
        )
        .await
        .expect("prompt 2 queued");
        assert_eq!(p2.get("queued").and_then(|v| v.as_bool()), Some(true));
        let queue_id = p2
            .get("queue_item")
            .and_then(|q| q.get("id"))
            .and_then(|v| v.as_str())
            .expect("queue item id")
            .to_string();

        // 3. Click "Send now" on the queued prompt -> must steer mid-turn WITHOUT interrupting!
        let (sent_item, remaining, _) = send_queued_prompt_now(&state, &agent_id, &queue_id)
            .await
            .expect("send_queued_prompt_now");
        assert_eq!(sent_item.id, queue_id);
        assert!(remaining.is_empty());

        // Wait for the steered turn to settle back to Idle.
        for _ in 0..100 {
            if let Ok(cur) = state.store.get_agent_session(&agent_id) {
                if cur.status == EntityStatus::Idle && !is_agent_turn_active(&agent_id) {
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        let final_spec = state.store.get_agent_session(&agent_id).unwrap();
        assert_eq!(final_spec.status, EntityStatus::Idle);
        assert!(
            !cancel_log.exists(),
            "send_queued_prompt_now on ACP must NOT send session/cancel"
        );

        let (events, _, _) = state.store.list_events_after(0, 100).unwrap();
        let steered_ev = events
            .iter()
            .find(|e| {
                e.event_type == "agent.prompted"
                    && e.entity_id.as_deref() == Some(agent_id.as_str())
                    && e.payload.get("prompt").and_then(|v| v.as_str())
                        == Some("add extra validation")
            })
            .expect("agent.prompted event for steered prompt");
        assert_eq!(
            steered_ev
                .payload
                .get("steered_active_turn")
                .and_then(|v| v.as_bool()),
            Some(true)
        );
        assert_eq!(
            steered_ev
                .payload
                .get("interrupted_active_turn")
                .and_then(|v| v.as_bool()),
            Some(false)
        );

        let snap = state.acp.live_snapshot(&agent_id).await.unwrap();
        assert!(
            snap.messages
                .iter()
                .any(|m| m.text.contains("Handled mid-turn push: add extra validation")),
            "transcript missing steered reply: {:?}",
            snap.messages
        );

        state.acp.close_session(&agent_id).await;
        clear_prompt_queue(&agent_id);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn sender_extraction_inflight_checkpoint_and_delivery_failure_notification() {
        assert_eq!(
            extract_sender_entity_id_from_prompt(
                "[From ore-7 (worker, id=ore-7-abc123)]: please check build"
            )
            .as_deref(),
            Some("ore-7-abc123")
        );
        assert_eq!(
            extract_sender_entity_id_from_prompt(
                "[From Global Orch (global_orchestrator, id=orch-1, project=p1)]: ping"
            )
            .as_deref(),
            Some("orch-1")
        );
        assert_eq!(extract_sender_entity_id_from_prompt("plain user prompt"), None);

        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(
            crate::state::AppConfig {
                enable_local_agent_exec: false,
                ..crate::state::AppConfig::default()
            },
            store,
        );
        let now = Utc::now();
        let make_spec = |id: &str, name: &str| AgentSessionSpec {
            entity_id: id.into(),
            name: name.into(),
            runtime: AgentRuntime::Claude,
            transport: Default::default(),
            role: "worker".into(),
            host_id: "local-default".into(),
            infra_id: None,
            environment_id: None,
            sandbox_id: format!("sbx-{id}"),
            lockai_session_id: None,
            conversation_id: None,
            project_id: Some("proj-msg-unit".into()),
            integration_id: None,
            mcp_ids: vec![],
            clawtree_session: Some(id.into()),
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
        };
        let sender = make_spec("ore-7-unit", "ore-7");
        let target = make_spec("ore-2-unit", "ore-2");
        state.store.upsert_agent_session(sender).unwrap();
        state.store.upsert_agent_session(target.clone()).unwrap();

        // In-flight checkpoint persists to SQLite, rehydrates after restart, and deletes on ack
        let ck_id = persist_inflight_delivery_checkpoint(
            &state,
            "ore-2-unit",
            "[From ore-7 (worker, id=ore-7-unit)]: hello",
            "orchestrator",
            None,
            Some("ore-7-unit".into()),
        );
        rehydrate_prompt_queues_from_store(&state);
        assert_eq!(list_queued_prompts("ore-2-unit").len(), 1);
        ack_inflight_delivery_checkpoint(&state, Some(&ck_id));
        rehydrate_prompt_queues_from_store(&state);
        assert!(list_queued_prompts("ore-2-unit").is_empty());

        // Delivery failure emits `orchestrator.delivery_failed` and notifies sender `ore-7-unit`
        notify_sender_of_delivery_failure(
            &state,
            &target,
            "[From ore-7 (worker, id=ore-7-unit)]: run tests",
            Some("ore-7-unit"),
            "tmux session missing",
        )
        .await;
        let (events, _, _) = state.store.list_events_after(0, 100).unwrap();
        assert!(events.iter().any(|e| {
            e.event_type == "orchestrator.delivery_failed"
                && e.entity_id.as_deref() == Some("ore-7-unit")
                && e.payload["target_entity_id"] == "ore-2-unit"
        }));
        assert!(events.iter().any(|e| {
            e.event_type == "agent.prompted"
                && e.entity_id.as_deref() == Some("ore-7-unit")
                && e.payload["prompt"]
                    .as_str()
                    .unwrap_or("")
                    .contains("[MetroDeck Delivery Failed]")
        }));
    }

    #[test]
    fn pane_looks_busy_does_not_false_positive_on_background_subagent_lines() {
        let claude_running_subagent = "\
● Agent(Checking PathService)
  ⎿  Running…
╭──────────────────────────────────────────────────────────────╮
│ ❯                                                            │
╰──────────────────────────────────────────────────────────────╯
  ? for shortcuts · /tasks to see subagents";
        assert!(
            !pane_looks_busy(claude_running_subagent),
            "Claude Code sitting at ❯ with a background Agent(…)/⎿ Running… must not look busy"
        );
        assert!(
            pane_looks_idle_prompt(claude_running_subagent),
            "Claude Code sitting at ❯ while waiting on a subagent must read as prompt-ready"
        );

        let claude_waiting_for_bg = "\
● Kicked off the migration.

✳ Waiting for 3 background agents to finish
╭──────────────────────────────────────────────────────────────╮
│ ❯                                                            │
╰──────────────────────────────────────────────────────────────╯
  ? for shortcuts";
        assert!(!pane_looks_busy(claude_waiting_for_bg));
        assert!(pane_looks_idle_prompt(claude_waiting_for_bg));

        let claude_bg_bash = "\
● Bash(npm run dev)
  ⎿  Running in the background (pid 4821)
╭──────────────────────────────────────────────────────────────╮
│ ❯                                                            │
╰──────────────────────────────────────────────────────────────╯
  ? for shortcuts";
        assert!(!pane_looks_busy(claude_bg_bash));
        assert!(pane_looks_idle_prompt(claude_bg_bash));

        let agy_bg_dock_idle = "\
Background task started; I will report back when it finishes.
──────────────────────────────────────────────────────────────────────────────
> Type your message
──────────────────────────────────────────────────────────────────────────────
  ? for shortcuts                              2 background tasks running…";
        assert!(
            !pane_looks_busy(agy_bg_dock_idle),
            "AGY sitting at its idle input box with background tasks running in footer must not look busy"
        );
        assert!(pane_looks_idle_prompt(agy_bg_dock_idle));
    }

    #[test]
    fn claude_expanded_bg_drawer_waiting_on_agents_is_idle_prompt_ready() {
        // Real layout captured from a Claude Code session waiting on background agents with its
        // expanded `↓ to manage` drawer open below `❯\u{a0}` (pushing `❯` to index 9 from bottom,
        // past the old `.take(8)` window, and dropping `(shift+tab to cycle)` from the footer).
        let claude_expanded_drawer = "\
● Before accounts can go live, the live database has to be changed too.
✻ Waiting for 3 background agents to finish
──────────────────────────────────────────────────────────────────────────────
❯\u{00a0}
──────────────────────────────────────────────────────────────────────────────
  ⏵⏵ bypass permissions on · 34 background tasks · ↓ to manage
  ● main
  ◯ general-purpose  Polling chain.log for job j2               1d 9h 51m · ↓ 297.2k tokens
  ◯ general-purpose  waiting on 7 shells, 2 subagents · Run the landing line · since Monday 5:51 PM
  ◯ general-purpose  waiting on 2 shells · Crew: run steps in your image · since Monday 6:38 PM
  ◯ general-purpose  waiting on 1 shell, 3 subagents · Use ore to develop ore itself · since Sunday 6:08 PM
  ◯ general-purpose  waiting on 1 shell, 2 subagents · Trial: ordinary git push · since Sunday 6:08 PM
  ↓ 14 more";
        assert!(
            !pane_looks_busy(claude_expanded_drawer),
            "expanded background-tasks drawer while waiting on background agents must not look busy"
        );
        assert!(
            pane_looks_idle_prompt(claude_expanded_drawer),
            "expanded background-tasks drawer with ❯ at index 9 must still read as idle prompt"
        );

        // Even a 12-row expanded drawer pushing `❯` past index 12 must still read as prompt-ready,
        // and a background row containing `Running…` must not false-positive as parent busy chrome.
        let mut tall_drawer = String::from(
            "✻ Waiting for 4 background agents to finish\n\
             ──────────────────────────────────────────────\n\
             ❯\u{00a0}\n\
             ──────────────────────────────────────────────\n\
               ⏵⏵ bypass permissions on · 35 background tasks · /tasks to see subagents · ↓ to manage\n\
               ● main\n\
               ◯ general-purpose  Running tests… · 12m\n",
        );
        for i in 1..=11 {
            tall_drawer.push_str(&format!(
                "  ◯ general-purpose  waiting on worker {i} · since Monday 6:00 PM\n"
            ));
        }
        tall_drawer.push_str("  ↓ 20 more\n");
        assert!(!pane_looks_busy(&tall_drawer));
        assert!(pane_looks_idle_prompt(&tall_drawer));

        // Claude Code sometimes renders `(120s · esc to interrupt)` on the waiting line itself OR
        // `· esc to interrupt · ↓ to manage` on the background-tasks footer while the parent status
        // line explicitly reads `Waiting for N background agents to finish`.
        let waiting_line_with_esc = "\
● Kicked off background checks.
✳ Waiting for 3 background agents to finish (120s · esc to interrupt)
──────────────────────────────────────────────────────────────────────────────
❯\u{00a0}
──────────────────────────────────────────────────────────────────────────────
  ⏵⏵ bypass permissions on · 36 background tasks · esc to interrupt · ↓ to manage
  ● main
  ◯ general-purpose  Polling chain.log for job j2               1d 9h 48m · ↓ 285.2k tokens
  ↓ 16 more";
        assert!(
            !pane_looks_busy(waiting_line_with_esc),
            "Waiting-for-background-agents line + bg-tasks footer esc hint must not block queue draining"
        );
        assert!(pane_looks_idle_prompt(waiting_line_with_esc));

        // NBSP after `❯` with placeholder/edit hint must still be recognized as a TUI prompt line.
        assert!(is_tui_prompt_line("❯\u{00a0}Press up to edit queued messages"));

        // Negative guard: when the parent turn IS actively synthesizing (not waiting on bg agents),
        // the exact same `· 36 background tasks · esc to interrupt · ↓ to manage` footer MUST keep
        // `pane_looks_busy == true` so queued prompts wait for the active parent turn to finish!
        let active_parent_with_bg_drawer = "\
· Synthesizing…
──────────────────────────────────────────────────────────────────────────────
❯\u{00a0}Press up to edit queued messages
──────────────────────────────────────────────────────────────────────────────
  ⏵⏵ bypass permissions on · 36 background tasks · esc to interrupt · ↓ to manage
  ● main
  ◯ general-purpose  Polling chain.log for job j2               1d 9h 48m · ↓ 285.2k tokens
  ↓ 16 more";
        assert!(
            pane_looks_busy(active_parent_with_bg_drawer),
            "active parent turn (Synthesizing…) with bg drawer must remain busy"
        );
        assert!(!pane_looks_idle_prompt(active_parent_with_bg_drawer));
    }

    #[test]
    fn normalize_pane_for_stability_ignores_bg_dock_ticks_and_waiting_glyph_animation() {
        // Claude Code animates the spinner glyph on `Waiting for N background agents to finish`
        // AND streams subagent token counters below `❯`. Those ticks must NOT reset `stable_ticks`
        // and trap the turn watcher for 30 minutes while queued messages pile up.
        let claude_frame_1 = "\
● Summary posted.
✳ Waiting for 3 background agents to finish
──────────────────────────────────────────────────────────────────────────────
❯\u{00a0}
──────────────────────────────────────────────────────────────────────────────
  ⏵⏵ bypass permissions on · 34 background tasks · ↓ to manage
  ● main
  ◯ general-purpose  Polling chain.log for job j2               1d 9h 51m · ↓ 297.2k tokens
  ↓ 14 more";
        let claude_frame_2 = "\
● Summary posted.
✻ Waiting for 3 background agents to finish (121s · esc to interrupt)
──────────────────────────────────────────────────────────────────────────────
❯\u{00a0}
──────────────────────────────────────────────────────────────────────────────
  ⏵⏵ bypass permissions on · 35 background tasks · ↓ to manage
  ● main
  ◯ general-purpose  Polling chain.log for job j2               1d 9h 52m · ↓ 298.9k tokens
  ↓ 15 more";
        assert_eq!(
            normalize_pane_for_stability(claude_frame_1),
            normalize_pane_for_stability(claude_frame_2),
            "waiting-glyph animation and below-prompt background-task ticks must stabilize"
        );

        // AGY ticks its below-prompt subagent clock (`7h3m33s` -> `7h3m34s`) every second.
        let agy_frame_1 = "\
Let me know what you think!
──────────────────────────────────────────────────────────────────────────────
>
──────────────────────────────────────────────────────────────────────────────
  ● Agent(self: Tutorial UX Engineer) · Gemini Neon  Waiting for 1 background task · 7h3m33s
──────────────────────────────────────────────────────────────────────────────
? for shortcuts                                    auto · Gemini Neon · high · 1 subagent · /agents";
        let agy_frame_2 = "\
Let me know what you think!
──────────────────────────────────────────────────────────────────────────────
>
──────────────────────────────────────────────────────────────────────────────
  ● Agent(self: Tutorial UX Engineer) · Gemini Neon  Waiting for 1 background task · 7h3m34s
──────────────────────────────────────────────────────────────────────────────
? for shortcuts                                    auto · Gemini Neon · high · 1 subagent · /agents";
        assert_eq!(
            normalize_pane_for_stability(agy_frame_1),
            normalize_pane_for_stability(agy_frame_2),
            "AGY below-prompt subagent timer ticks must stabilize when parent turn is idle"
        );

        // Negative guard 1: active parent turn timers MUST still register as changes.
        let busy_1 = "✽ Brewing… (esc to interrupt · 14s)\n──────────\n❯\n";
        let busy_2 = "✽ Brewing… (esc to interrupt · 15s)\n──────────\n❯\n";
        assert_ne!(
            normalize_pane_for_stability(busy_1),
            normalize_pane_for_stability(busy_2)
        );

        // Negative guard 2: real new assistant output above `❯` MUST still register as a change.
        let claude_new_output = claude_frame_1.replace("● Summary posted.", "● New reply arrived.");
        assert_ne!(
            normalize_pane_for_stability(claude_frame_1),
            normalize_pane_for_stability(&claude_new_output)
        );
    }

    #[tokio::test]
    async fn waiting_on_subagents_answers_messages_immediately_in_tmux_and_acp_without_cancel() {
        let (mut state, tmp) = test_state("waiting-subagents-immediate-answer");
        state.config.enable_local_agent_exec = true;
        let now = Utc::now();

        // 1. Tmux session in `WaitingOnSubagents` with no active parent turn watcher:
        //    both normal/queue mode and immediate/steer mode deliver right away WITHOUT interrupting!
        let tmux_agent_id = format!("agt_tmux_wait_{}", uuid::Uuid::now_v7().simple());
        state
            .store
            .upsert_agent_session(AgentSessionSpec {
                entity_id: tmux_agent_id.clone(),
                name: "Tmux Waiting Worker".into(),
                runtime: AgentRuntime::Claude,
                transport: metrodeck_protocol::AgentTransport::Tmux,
                role: "worker".into(),
                host_id: "local".into(),
                infra_id: None,
                environment_id: None,
                sandbox_id: "local".into(),
                lockai_session_id: None,
                conversation_id: None,
                project_id: None,
                integration_id: None,
                mcp_ids: Vec::new(),
                clawtree_session: Some(tmux_agent_id.clone()),
                worktree_mode: Default::default(),
                worktree_path: None,
                worktree_branch: None,
                shared_worktree_agent_id: None,
                execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
                execution_distro: None,
                model: None,
                effort: None,
                yolo: false,
                permission_mode: None,
                active_goal: None,
                status: EntityStatus::WaitingOnSubagents,
                created_at: Some(now),
                updated_at: now,
            })
            .unwrap();

        let mut queue_meta = BTreeMap::new();
        queue_meta.insert("delivery_mode".into(), "queue".into());
        let (tmux_res, _) = prompt_agent(
            &state,
            &tmux_agent_id,
            PromptAgentRequest {
                prompt: "status check while your subagent runs".into(),
                source: Some("orchestrator".into()),
                metadata: queue_meta,
            },
        )
        .await
        .expect("tmux waiting_on_subagents prompt");
        assert_eq!(
            tmux_res.get("queued").and_then(|v| v.as_bool()),
            Some(false),
            "tmux session in WaitingOnSubagents with idle parent turn must answer immediately, got: {tmux_res}"
        );
        assert_eq!(
            tmux_res
                .get("interrupted_active_turn")
                .and_then(|v| v.as_bool()),
            Some(false)
        );
        assert!(list_queued_prompts(&tmux_agent_id).is_empty());
        cancel_watcher(&tmux_agent_id);
        clear_prompt_queue(&tmux_agent_id);

        // 2. ACP session in `WaitingOnSubagents` with live mock child and no active parent turn:
        //    must deliver immediately AND never emit `session/cancel` (keeping subagents alive!).
        let cancel_log = tmp.join("acp_wait_cancels.log");
        let mock_bin = tmp.join("mock_agy_waiting_sub.py");
        std::fs::write(
            &mock_bin,
            format!(
                r#"#!/usr/bin/env python3
import sys, json

cancel_log = {cancel_log:?}

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    m = msg.get("method")
    rid = msg.get("id")
    if m == "initialize":
        send({{"jsonrpc": "2.0", "id": rid, "result": {{"protocolVersion": 1}}}})
    elif m == "session/new":
        send({{"jsonrpc": "2.0", "id": rid, "result": {{"sessionId": "conv-wait-sub-1"}}}})
    elif m == "session/cancel":
        with open(cancel_log, "a") as f:
            f.write("cancel\n")
    elif m == "session/prompt":
        prompt_text = msg["params"]["prompt"][0].get("text", "")
        send({{"jsonrpc": "2.0", "method": "session/update", "params": {{"sessionId": "conv-wait-sub-1", "update": {{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": "Answered while waiting: " + prompt_text}}}}}}}})
        send({{"jsonrpc": "2.0", "id": rid, "result": {{"stopReason": "end_turn"}}}})
"#,
                cancel_log = cancel_log.to_string_lossy()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;

        let acp_agent_id = format!("agt_acp_wait_{}", uuid::Uuid::now_v7().simple());
        state
            .store
            .upsert_agent_session(AgentSessionSpec {
                entity_id: acp_agent_id.clone(),
                name: "ACP Waiting Worker".into(),
                runtime: AgentRuntime::Agy,
                transport: metrodeck_protocol::AgentTransport::Acp,
                role: "worker".into(),
                host_id: "local".into(),
                infra_id: None,
                environment_id: None,
                sandbox_id: "sbx".into(),
                lockai_session_id: None,
                conversation_id: None,
                project_id: None,
                integration_id: None,
                mcp_ids: Vec::new(),
                clawtree_session: None,
                worktree_mode: Default::default(),
                worktree_path: Some(tmp.to_string_lossy().into_owned()),
                worktree_branch: None,
                shared_worktree_agent_id: None,
                execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
                execution_distro: None,
                model: None,
                effort: None,
                yolo: false,
                permission_mode: None,
                active_goal: None,
                status: EntityStatus::WaitingOnSubagents,
                created_at: Some(now),
                updated_at: now,
            })
            .unwrap();

        let mut acp_meta = BTreeMap::new();
        acp_meta.insert("delivery_mode".into(), "queue".into());
        let (acp_res, _) = prompt_agent(
            &state,
            &acp_agent_id,
            PromptAgentRequest {
                prompt: "quick follow-up while subagents run".into(),
                source: Some("orchestrator".into()),
                metadata: acp_meta,
            },
        )
        .await
        .expect("acp waiting_on_subagents prompt");
        assert_eq!(
            acp_res.get("queued").and_then(|v| v.as_bool()),
            Some(false),
            "ACP session in WaitingOnSubagents with no active turn must answer immediately, got: {acp_res}"
        );
        assert_eq!(
            acp_res
                .get("interrupted_active_turn")
                .and_then(|v| v.as_bool()),
            Some(false)
        );

        for _ in 0..100 {
            if let Some(snap) = state.acp.live_snapshot(&acp_agent_id).await {
                if snap
                    .messages
                    .iter()
                    .any(|m| m.text.contains("Answered while waiting: quick follow-up"))
                {
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        let snap = state.acp.live_snapshot(&acp_agent_id).await.unwrap();
        assert!(
            snap.messages
                .iter()
                .any(|m| m.text.contains("Answered while waiting: quick follow-up")),
            "ACP session did not answer message while WaitingOnSubagents: {:?}",
            snap.messages
        );
        assert!(
            !cancel_log.exists(),
            "answering while WaitingOnSubagents must never emit session/cancel"
        );

        state.acp.close_session(&acp_agent_id).await;
        clear_prompt_queue(&acp_agent_id);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn acp_turn_completion_tail_drains_queued_message_even_when_waiting_on_subagents() {
        let (mut state, tmp) = test_state("acp-tail-drain-waiting-subagents");
        state.config.enable_local_agent_exec = true;
        let now = Utc::now();

        let parent_id = format!("agt_acp_parent_{}", uuid::Uuid::now_v7().simple());
        let child_id = format!("agt_acp_child_{}", uuid::Uuid::now_v7().simple());
        let release_file = tmp.join("release_turn1");
        let cancel_log = tmp.join("tail_cancels.log");
        let mock_bin = tmp.join("mock_agy_tail_wait.py");
        std::fs::write(
            &mock_bin,
            format!(
                r#"#!/usr/bin/env python3
import sys, json, os, time

release_file = {release_file:?}
cancel_log = {cancel_log:?}
turn_num = 0

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    m = msg.get("method")
    rid = msg.get("id")
    if m == "initialize":
        send({{"jsonrpc": "2.0", "id": rid, "result": {{"protocolVersion": 1}}}})
    elif m == "session/new":
        send({{"jsonrpc": "2.0", "id": rid, "result": {{"sessionId": "conv-tail-sub-1"}}}})
    elif m == "session/cancel":
        with open(cancel_log, "a") as f:
            f.write("cancel\n")
    elif m == "session/prompt":
        turn_num += 1
        prompt_text = msg["params"]["prompt"][0].get("text", "")
        if turn_num == 1:
            send({{"jsonrpc": "2.0", "method": "session/update", "params": {{"sessionId": "conv-tail-sub-1", "update": {{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": "Turn 1 running..."}}}}}}}})
            for _ in range(200):
                if os.path.exists(release_file):
                    break
                time.sleep(0.02)
            send({{"jsonrpc": "2.0", "id": rid, "result": {{"stopReason": "end_turn"}}}})
        else:
            send({{"jsonrpc": "2.0", "method": "session/update", "params": {{"sessionId": "conv-tail-sub-1", "update": {{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": "Tail-drained reply: " + prompt_text}}}}}}}})
            send({{"jsonrpc": "2.0", "id": rid, "result": {{"stopReason": "end_turn"}}}})
"#,
                release_file = release_file.to_string_lossy(),
                cancel_log = cancel_log.to_string_lossy()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        state
            .acp
            .set_bin_override(Some(mock_bin.to_string_lossy().into_owned()))
            .await;

        // Seed parent ACP session AND a working child worker session whose `parent_id` is parent_id
        // so `collect_agent_background_activity` reports active_count >= 1 (`WaitingOnSubagents`).
        state
            .store
            .upsert_entity_privileged(metrodeck_protocol::UpsertEntityRequest {
                id: Some(parent_id.clone()),
                kind: metrodeck_protocol::EntityKind::Agent,
                name: "ACP Parent".into(),
                status: EntityStatus::Idle,
                parent_id: None,
                labels: Default::default(),
                attributes: json!({}),
            })
            .unwrap();
        state
            .store
            .upsert_entity_privileged(metrodeck_protocol::UpsertEntityRequest {
                id: Some(child_id.clone()),
                kind: metrodeck_protocol::EntityKind::Agent,
                name: "Working Child".into(),
                status: EntityStatus::Working,
                parent_id: Some(parent_id.clone()),
                labels: Default::default(),
                attributes: json!({}),
            })
            .unwrap();

        let make_spec = |id: &str, name: &str, status: EntityStatus| AgentSessionSpec {
            entity_id: id.into(),
            name: name.into(),
            runtime: AgentRuntime::Agy,
            transport: metrodeck_protocol::AgentTransport::Acp,
            role: "worker".into(),
            host_id: "local".into(),
            infra_id: None,
            environment_id: None,
            sandbox_id: "sbx".into(),
            lockai_session_id: None,
            conversation_id: None,
            project_id: None,
            integration_id: None,
            mcp_ids: Vec::new(),
            clawtree_session: None,
            worktree_mode: Default::default(),
            worktree_path: Some(tmp.to_string_lossy().into_owned()),
            worktree_branch: None,
            shared_worktree_agent_id: None,
            execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
            execution_distro: None,
            model: None,
            effort: None,
            yolo: false,
            permission_mode: None,
            active_goal: None,
            status,
            created_at: Some(now),
            updated_at: now,
        };
        state
            .store
            .upsert_agent_session(make_spec(&parent_id, "ACP Parent", EntityStatus::Idle))
            .unwrap();
        state
            .store
            .upsert_agent_session(make_spec(&child_id, "Working Child", EntityStatus::Working))
            .unwrap();

        // 1. Start Turn 1.
        let (p1, _) = prompt_agent(
            &state,
            &parent_id,
            PromptAgentRequest {
                prompt: "start background worker".into(),
                source: Some("workspace".into()),
                metadata: BTreeMap::new(),
            },
        )
        .await
        .expect("turn 1");
        assert_eq!(p1.get("queued").and_then(|v| v.as_bool()), Some(false));

        for _ in 0..80 {
            if state.acp.has_active_turn(&parent_id).await {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(state.acp.has_active_turn(&parent_id).await);

        // 2. Queue an inter-agent follow-up message while Turn 1 is active.
        let mut q_meta = BTreeMap::new();
        q_meta.insert("delivery_mode".into(), "queue".into());
        let (p2, _) = prompt_agent(
            &state,
            &parent_id,
            PromptAgentRequest {
                prompt: "inter-agent message while subagent runs".into(),
                source: Some("orchestrator".into()),
                metadata: q_meta,
            },
        )
        .await
        .expect("queued follow-up");
        assert_eq!(p2.get("queued").and_then(|v| v.as_bool()), Some(true));

        // 3. Complete Turn 1 -> even though child worker is still Working (`WaitingOnSubagents`),
        //    the ACP turn loop MUST tail-drain and answer the queued message immediately!
        std::fs::write(&release_file, "go").unwrap();

        for _ in 0..120 {
            if let Some(snap) = state.acp.live_snapshot(&parent_id).await {
                if snap
                    .messages
                    .iter()
                    .any(|m| m.text.contains("Tail-drained reply: inter-agent message while subagent runs"))
                {
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }

        let snap = state.acp.live_snapshot(&parent_id).await.unwrap();
        assert!(
            snap.messages
                .iter()
                .any(|m| m.text.contains("Tail-drained reply: inter-agent message while subagent runs")),
            "ACP turn ending into WaitingOnSubagents must still tail-drain queued messages: {:?}",
            snap.messages
        );
        assert!(
            list_queued_prompts(&parent_id).is_empty(),
            "queued message must be drained instead of stranding behind WaitingOnSubagents"
        );
        assert!(
            !cancel_log.exists(),
            "tail-drain must never send session/cancel"
        );

        state.acp.close_session(&parent_id).await;
        clear_prompt_queue(&parent_id);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
