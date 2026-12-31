//! Primary REST API handlers for `metrodeck`, Android app, CLI, and `-tools`.

use metrodeck_protocol::{
    AgentGoalStatus, ClawtreeSendRequest, CreateProjectRequest, CreateRemoteRepoRequest,
    CreateTaskRequest, DashboardOverview, DecideApprovalRequest, EntityStatus, GitFetchRequest,
    GitPullRequest, GitPushRequest, HostSpec, InfraTelemetryIngest, LinkProjectResourceRequest,
    PermissionRule, ProjectGitSetup, PromptAgentRequest, ProviderLoginInputRequest,
    RecordUsageRequest, SetAgentIntegrationRequest, SetProviderCredentialsRequest,
    SpawnAgentRequest, StartProviderLoginRequest, SyncIntegrationSessionsRequest, ToolAllowRule,
    ToolDefinition, ToolInvokeRequest, UpdateProjectInfrasRequest, UpdateTaskRequest,
    UpdateUsageConfigRequest, UpsertEntityRequest, UpsertProviderIntegrationRequest,
};
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::engine;
use crate::state::AppState;

type ApiResult<T> = Result<Json<T>, (StatusCode, Json<Value>)>;

fn err(code: StatusCode, msg: impl Into<String>) -> (StatusCode, Json<Value>) {
    (code, Json(json!({ "ok": false, "error": msg.into() })))
}

pub(crate) fn resolve_health_auth_summary(
    state: &AppState,
    is_non_loopback_peer: bool,
) -> (
    metrodeck_protocol::InfraAuthMode,
    Option<metrodeck_protocol::InfraAuthMode>,
    bool,
) {
    let local_cfg = crate::infra_registry::get_local_infra_config(state);
    let peer_listener_active = state.peer_listener.is_active();
    let peer_auth_mode = if state.config.auth_mode != metrodeck_protocol::InfraAuthMode::Disabled {
        Some(state.config.auth_mode)
    } else if local_cfg.enabled
        && local_cfg.auth_mode != metrodeck_protocol::InfraAuthMode::Disabled
    {
        Some(local_cfg.auth_mode)
    } else {
        None
    };
    let effective_auth_mode =
        if state.config.auth_mode != metrodeck_protocol::InfraAuthMode::Disabled {
            state.config.auth_mode
        } else if is_non_loopback_peer {
            peer_auth_mode.unwrap_or(metrodeck_protocol::InfraAuthMode::Disabled)
        } else {
            metrodeck_protocol::InfraAuthMode::Disabled
        };
    (effective_auth_mode, peer_auth_mode, peer_listener_active)
}

pub async fn health(
    State(state): State<AppState>,
    headers: HeaderMap,
    connect_info: Option<axum::extract::Extension<ConnectInfo<std::net::SocketAddr>>>,
) -> ApiResult<Value> {
    let latest_seq = state.store.latest_seq().unwrap_or(0);
    let has_forwarded = headers.contains_key("x-forwarded-for")
        || headers.contains_key("x-forwarded-host")
        || headers.contains_key("forwarded")
        || headers.contains_key("x-real-ip")
        || headers.contains_key("cf-connecting-ip");
    let is_non_loopback_peer = connect_info
        .as_ref()
        .is_some_and(|axum::extract::Extension(ConnectInfo(addr))| !addr.ip().is_loopback())
        || has_forwarded;

    let (auth_mode, peer_auth_mode, peer_listener_active) =
        resolve_health_auth_summary(&state, is_non_loopback_peer);
    let oidc_audience_configured = if auth_mode == metrodeck_protocol::InfraAuthMode::Oidc
        || peer_auth_mode == Some(metrodeck_protocol::InfraAuthMode::Oidc)
    {
        Some(crate::auth::daemon_oidc_audience_configured(&state))
    } else {
        None
    };
    let mut payload = json!({
        "ok": true,
        "service": "metrodeck",
        "instance_id": state.instance_id,
        "auth_mode": auth_mode,
        "auth_required": auth_mode != metrodeck_protocol::InfraAuthMode::Disabled,
        "peer_listener_active": peer_listener_active,
        "client_only": state.config.client_only,
        "headless": state.config.headless,
        "can_host_local_sessions": state.config.can_host_local_sessions(),
        "version": env!("CARGO_PKG_VERSION"),
        "git_sha": env!("AE_GIT_SHA"),
        "git_branch": env!("AE_GIT_BRANCH"),
        "build_profile": env!("AE_BUILD_PROFILE"),
        "build_time": env!("AE_BUILD_TIME"),
        "protocol_version": 1,
        "latest_seq": latest_seq,
        "time": Utc::now(),
    });
    if let Some(pm) = peer_auth_mode {
        payload["peer_auth_mode"] = json!(pm);
    }
    if let Some(configured) = oidc_audience_configured {
        payload["oidc_audience_configured"] = json!(configured);
    }
    Ok(Json(payload))
}

pub async fn dashboard_overview(State(state): State<AppState>) -> ApiResult<DashboardOverview> {
    let latest_seq = state
        .store
        .latest_seq()
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let store_bg = state.store.clone();
    let (
        infra_nodes,
        (pending_approvals, active_agents, active_projects, open_tasks, registered_tools),
    ) = tokio::task::spawn_blocking(move || {
        let infra_nodes = store_bg.list_infra_snapshots()?;
        let counts = store_bg.dashboard_overview_counts()?;
        Ok::<_, metrodeck_store::StoreError>((infra_nodes, counts))
    })
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("overview join error: {e}")))?
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(DashboardOverview {
        server_time: Utc::now(),
        latest_seq,
        infra_nodes,
        pending_approvals,
        active_agents,
        active_projects,
        open_tasks,
        registered_tools,
    }))
}

// -----------------------------------------------------------------------------
// Entities
// -----------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct EntityFilter {
    pub kind: Option<String>,
}

pub async fn list_entities(
    State(state): State<AppState>,
    Query(q): Query<EntityFilter>,
) -> ApiResult<Value> {
    let items = state
        .store
        .list_entities(q.kind.as_deref())
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "entities": items })))
}

pub async fn get_entity(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let item = state
        .store
        .get_entity(&id)
        .map_err(|e| err(StatusCode::NOT_FOUND, e.to_string()))?;
    Ok(Json(serde_json::to_value(item).unwrap_or(Value::Null)))
}

pub async fn upsert_entity(
    State(state): State<AppState>,
    Json(req): Json<UpsertEntityRequest>,
) -> ApiResult<Value> {
    let (entity, seq) = state
        .store
        .upsert_entity(req)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(json!({ "entity": entity, "seq": seq })))
}

// -----------------------------------------------------------------------------
// Projects & Tasks
// -----------------------------------------------------------------------------

pub async fn list_projects(
    State(state): State<AppState>,
    Query(q): Query<LocalOnlyQuery>,
) -> ApiResult<Value> {
    let mut items = state
        .store
        .list_projects()
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if !q.is_local_only() {
        let mut seen: std::collections::HashSet<String> =
            items.iter().map(|p| p.id.clone()).collect();
        for peer_proj in crate::peer_federation::federated_list_projects(&state).await {
            if seen.insert(peer_proj.id.clone()) {
                items.push(peer_proj);
            }
        }
    }
    Ok(Json(json!({ "projects": items })))
}

pub async fn create_project(
    State(state): State<AppState>,
    Json(req): Json<CreateProjectRequest>,
) -> ApiResult<Value> {
    let (project, seq) = engine::create_project(&state, req)
        .await
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "project": project, "seq": seq })))
}

#[derive(Debug, Deserialize)]
pub struct UpdateProjectBody {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub workspace_seed: Option<String>,
}

/// `PATCH /api/v1/projects/{id}` — Rename or update a project's display metadata without
/// changing its unique `<slug>-<randomhash>` ID.
pub async fn update_project(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<UpdateProjectBody>,
) -> ApiResult<Value> {
    let mut project = state
        .store
        .get_project(&id)
        .map_err(|e| err(StatusCode::NOT_FOUND, e.to_string()))?;

    if let Some(name) = body.name {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(err(StatusCode::BAD_REQUEST, "project name cannot be empty"));
        }
        project.name = trimmed.to_string();
    }
    if let Some(desc) = body.description {
        project.description = desc.trim().to_string();
    }
    if let Some(cat) = body.category {
        let trimmed = cat.trim();
        if !trimmed.is_empty() {
            project.category = trimmed.to_string();
        }
    }
    if let Some(seed) = body.workspace_seed {
        let trimmed = seed.trim();
        project.workspace_seed = if trimmed.is_empty() {
            None
        } else {
            let validated = validate_workspace_seed(&state, trimmed)
                .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
            Some(validated)
        };
    }

    let (saved, seq) = state
        .store
        .update_project(project)
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    crate::storage_sync::mark_storage_dirty("project_update");
    Ok(Json(json!({ "project": saved, "seq": seq })))
}

#[derive(Debug, Default, serde::Serialize)]
pub struct ProjectTeardownSummary {
    pub agents_stopped: usize,
    pub agents_deleted: usize,
    pub tmux_sessions_killed: usize,
    pub remote_environments_destroyed: usize,
    pub goals_cancelled: usize,
    pub queues_cleared: usize,
    pub vm_terminals_closed: usize,
    pub browser_tabs_closed: usize,
    pub approvals_closed: usize,
    pub secrets_deleted: usize,
    pub secrets_unshared: usize,
}

#[derive(Debug, Deserialize, Default)]
pub struct CloseProjectResourcesBody {
    /// When true, also remove agent session rows from the project (still preserves workspace files on disk).
    #[serde(default)]
    pub remove_sessions: bool,
}

async fn teardown_project_resources(
    state: &AppState,
    project_id: &str,
    delete_agent_records: bool,
    cleanup_secrets: bool,
    close_reason: &str,
) -> ProjectTeardownSummary {
    let mut summary = ProjectTeardownSummary::default();

    // 1. Collect and tear down every agent session belonging to this project
    let project_agents: Vec<metrodeck_protocol::AgentSessionSpec> = state
        .store
        .list_agent_sessions()
        .unwrap_or_default()
        .into_iter()
        .filter(|a| a.project_id.as_deref() == Some(project_id))
        .collect();
    let agent_ids: std::collections::HashSet<String> =
        project_agents.iter().map(|a| a.entity_id.clone()).collect();

    for agent in &project_agents {
        let aid = &agent.entity_id;

        // If hosted on a federated remote peer, shut down the remote session cleanly first
        if let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(state, aid).await {
            let _ = crate::peer_federation::proxy_peer_delete(
                state,
                &peer,
                &format!("/api/v1/agents/{aid}"),
            )
            .await;
            crate::peer_federation::forget_remote_session_route(aid);
        }

        // Destroy any remote ae-infra environment provisioned for this agent
        if let (Some(infra_id), Some(env_id)) = (&agent.infra_id, &agent.environment_id) {
            crate::infra_registry::remote_infra_destroy_environment(state, infra_id, env_id).await;
            summary.remote_environments_destroyed += 1;
        }

        // Cancel any active /goal loop
        if agent
            .active_goal
            .as_ref()
            .is_some_and(|g| matches!(g.status, metrodeck_protocol::AgentGoalStatus::Active | metrodeck_protocol::AgentGoalStatus::Paused))
        {
            if engine::stop_agent_goal(state, aid, metrodeck_protocol::AgentGoalStatus::Cancelled).is_ok() {
                summary.goals_cancelled += 1;
            }
        }

        // Cancel background watcher & drain/clear queued prompts (in-memory + SQLite)
        engine::cancel_watcher(aid);
        let had_queued = !engine::list_queued_prompts(aid).is_empty()
            || !state
                .store
                .list_agent_prompt_queue(aid)
                .unwrap_or_default()
                .is_empty();
        if had_queued {
            summary.queues_cleared += 1;
        }
        engine::clear_prompt_queue(aid);
        let _ = state.store.clear_agent_prompt_queue(aid);

        // Close any live ACP stdio child process so zero zombie ACP processes survive
        engine::clear_acp_inflight_checkpoint(&state, aid);
        state.acp.close_session(aid).await;

        // Kill persistent tmux session(s) so zero zombie agent CLIs survive
        let mut tmux_targets = vec![crate::tmux::tmux_session_name(aid, None)];
        if let Some(ref ct_name) = agent.clawtree_session {
            let trimmed = ct_name.trim();
            if !trimmed.is_empty() && !tmux_targets.iter().any(|t| t == trimmed) {
                tmux_targets.push(trimmed.to_string());
            }
        }
        for sess_name in tmux_targets {
            if crate::tmux::kill_session_for(
                &sess_name,
                agent.execution_target,
                agent.execution_distro.as_deref(),
            )
            .await
            {
                summary.tmux_sessions_killed += 1;
            }
        }

        crate::recovery::forget_session(state, aid);
        summary.agents_stopped += 1;

        if delete_agent_records {
            if state.store.delete_agent_session(aid).is_ok() {
                summary.agents_deleted += 1;
            }
        } else if let Ok(mut spec) = state.store.get_agent_session(aid) {
            spec.status = EntityStatus::Idle;
            spec.updated_at = Utc::now();
            let _ = state.store.upsert_agent_session(spec);
        }
    }

    // 2. Kill and remove every live VM/SSH terminal session for this project
    let closed_terms = state
        .vm_terminals
        .close_for_project_with_store(state, project_id);
    summary.vm_terminals_closed = closed_terms.len();
    for term_id in closed_terms {
        let _ = state.store.append_event(
            "vm_terminal.closed",
            Some(term_id.clone()),
            Some(project_id.to_string()),
            json!({ "terminal_id": term_id, "project_id": project_id }),
        );
    }

    // 3. Close every Browser Preview tab belonging to this project
    summary.browser_tabs_closed =
        crate::extensions::close_tabs_for_project(state, project_id);

    // 4. Expire any pending approvals / questions / code reviews tied to this project or its agents
    if let Ok(pending) = state.store.list_approvals(true) {
        let now = Utc::now();
        for mut item in pending {
            let matches_project = item.project_id.as_deref() == Some(project_id);
            let matches_agent = item
                .requester_entity_id
                .as_deref()
                .is_some_and(|eid| agent_ids.contains(eid));
            if matches_project || matches_agent {
                item.status = metrodeck_protocol::ApprovalStatus::Expired;
                item.decision_note = Some(close_reason.to_string());
                item.decided_by = Some("system:project-teardown".to_string());
                item.updated_at = now;
                if state.store.update_approval(&item).is_ok() {
                    summary.approvals_closed += 1;
                }
            }
        }
    }

    // 5. On project deletion, clean up project-scoped secrets & cross-project grants without breaking other projects
    if cleanup_secrets {
        if let Ok(secrets) = state.store.list_project_secrets() {
            for mut sec in secrets {
                let is_owner = sec.owner_project_id.as_deref() == Some(project_id);
                let had_share = sec.shared_with_projects.iter().any(|p| p == project_id);
                if is_owner && sec.shared_with_projects.is_empty() {
                    crate::secrets::delete_local_secret_value(state, &sec.id);
                    if state.store.delete_project_secret(&sec.id).is_ok() {
                        summary.secrets_deleted += 1;
                    }
                } else if is_owner || had_share {
                    if is_owner {
                        sec.owner_project_id = None;
                    }
                    sec.shared_with_projects.retain(|p| p != project_id);
                    if state.store.upsert_project_secret(sec).is_ok() {
                        summary.secrets_unshared += 1;
                    }
                }
            }
        }
    }

    summary
}

/// `POST /api/v1/projects/{id}/close-resources` — Stop & close all active runtime resources
/// (agent tmux sessions, watchers, queues, goals, remote environments, VM terminals, browser tabs,
/// and pending approvals) for a project without deleting the project itself.
pub async fn close_project_resources(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Option<Json<CloseProjectResourcesBody>>,
) -> ApiResult<Value> {
    let project = state
        .store
        .get_project(&id)
        .map_err(|e| err(StatusCode::NOT_FOUND, e.to_string()))?;
    let opts = body.map(|Json(b)| b).unwrap_or_default();

    let teardown = teardown_project_resources(
        &state,
        &id,
        opts.remove_sessions,
        false,
        "Project resources closed by user",
    )
    .await;

    let ev = state
        .store
        .append_event(
            "project.resources_closed",
            None,
            Some(id.clone()),
            json!({
                "project_id": id,
                "name": project.name,
                "teardown": teardown,
            }),
        )
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(json!({
        "ok": true,
        "project_id": id,
        "teardown": teardown,
        "seq": ev.seq,
    })))
}

/// `DELETE /api/v1/projects/{id}` — Tear down all active runtime resources (agents, tmux,
/// watchers, queues, goals, remote infra environments, VM terminals, browser tabs, pending
/// approvals, project-only secrets) so zero zombies remain, then delete the project record.
/// Preserves workspace files on disk.
pub async fn delete_project(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let _project = state
        .store
        .get_project(&id)
        .map_err(|e| err(StatusCode::NOT_FOUND, e.to_string()))?;

    let teardown = teardown_project_resources(
        &state,
        &id,
        true,
        true,
        "Project deleted — all resources closed",
    )
    .await;

    let (deleted_project, seq) = state
        .store
        .delete_project(&id)
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    crate::storage_sync::mark_storage_dirty("project_delete");

    Ok(Json(json!({
        "ok": true,
        "deleted_project_id": deleted_project.id,
        "name": deleted_project.name,
        "teardown": teardown,
        "seq": seq,
    })))
}

/// `PUT /api/v1/projects/{id}/infras` — Bind one or more Managed Infras to a project and set
/// its default Infra target for new agent sessions.
pub async fn update_project_infras(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(mut body): Json<UpdateProjectInfrasRequest>,
) -> ApiResult<Value> {
    // Security (APP-R7-H3): validate every per-infra binding `workspace_path` against sensitive
    // system/home/daemon directories and reject remote URLs.
    for binding in &mut body.infra_bindings {
        if let Some(raw_ws) = binding.workspace_path.as_deref() {
            let trimmed = raw_ws.trim();
            if trimmed.is_empty() {
                binding.workspace_path = None;
            } else {
                let lower = trimmed.to_ascii_lowercase();
                if lower.starts_with("http://")
                    || lower.starts_with("https://")
                    || lower.starts_with("ssh://")
                    || lower.starts_with("git@")
                    || lower.starts_with("git://")
                {
                    return Err(err(
                        StatusCode::BAD_REQUEST,
                        "infra binding workspace_path must be a local filesystem path, not a remote URL",
                    ));
                }
                let validated = validate_workspace_seed(&state, trimmed)
                    .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
                binding.workspace_path = Some(validated);
            }
        }
    }
    let (saved, seq) = state
        .store
        .set_project_infras(&id, body.default_infra_id, body.infra_bindings)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
    crate::storage_sync::mark_storage_dirty("project_infras");
    Ok(Json(json!({ "project": saved, "seq": seq })))
}

#[derive(Debug, Deserialize)]
pub struct ProjectFsQuery {
    #[serde(default)]
    pub subpath: Option<String>,
    #[serde(default)]
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ProjectCodeDiffQuery {
    #[serde(default)]
    pub subpath: Option<String>,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub sha: Option<String>,
}

pub async fn project_workspace_info(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<ProjectFsQuery>,
) -> ApiResult<Value> {
    if let Ok(project) = state.store.get_project(&id) {
        let _ = crate::git::ensure_project_repo_cloned_for_host(&state, &project).await;
    }
    let info = crate::project_fs::inspect_project_workspace(&state, &id, q.subpath.as_deref())
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(serde_json::to_value(info).unwrap_or(Value::Null)))
}

pub async fn project_code_overview(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<ProjectFsQuery>,
) -> ApiResult<Value> {
    if let Ok(project) = state.store.get_project(&id) {
        let _ = crate::git::ensure_project_repo_cloned_for_host(&state, &project).await;
    }
    let repo_owned = q.repo.clone();
    let state_bg = state.clone();
    let id_bg = id.clone();
    let overview = tokio::task::spawn_blocking(move || {
        crate::project_fs::inspect_project_code(&state_bg, &id_bg, repo_owned.as_deref())
    })
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(serde_json::to_value(overview).unwrap_or(Value::Null)))
}

pub async fn project_code_diff(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<ProjectCodeDiffQuery>,
) -> ApiResult<Value> {
    let sub = q.subpath.unwrap_or_default();
    if sub.trim().is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "subpath query parameter is required"));
    }
    let state_bg = state.clone();
    let id_bg = id.clone();
    let repo_owned = q.repo.clone();
    let scope_owned = q.scope.clone();
    let sha_owned = q.sha.clone();
    let diff = tokio::task::spawn_blocking(move || {
        crate::project_fs::read_project_code_diff(
            &state_bg,
            &id_bg,
            repo_owned.as_deref(),
            &sub,
            scope_owned.as_deref(),
            sha_owned.as_deref(),
        )
    })
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(serde_json::to_value(diff).unwrap_or(Value::Null)))
}

pub async fn project_read_file(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<ProjectFsQuery>,
) -> ApiResult<Value> {
    let sub = q.subpath.as_deref().unwrap_or("");
    if sub.trim().is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "subpath query parameter is required"));
    }
    let preview = crate::project_fs::read_project_file_in_repo(
        &state,
        &id,
        q.repo.as_deref(),
        sub,
    )
    .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(serde_json::to_value(preview).unwrap_or(Value::Null)))
}

#[derive(Debug, Deserialize)]
pub struct NotesQuery {
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
}

pub async fn notes_list(
    State(state): State<AppState>,
    Query(q): Query<NotesQuery>,
) -> ApiResult<Value> {
    let tree = if state.cloud_vault.is_cloud_notes_mode(&state) {
        state
            .cloud_vault
            .list_notes(&state, q.project_id.as_deref())
            .await
    } else {
        crate::notes::list_notes(&state, q.project_id.as_deref())
    }
    .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(serde_json::to_value(tree).unwrap_or(Value::Null)))
}

pub async fn notes_read_file(
    State(state): State<AppState>,
    Query(q): Query<NotesQuery>,
) -> ApiResult<Value> {
    let path = q.path.as_deref().unwrap_or("Scratchpad.md");
    let file = if state.cloud_vault.is_cloud_notes_mode(&state) {
        state
            .cloud_vault
            .read_note(&state, q.project_id.as_deref(), path)
            .await
    } else {
        crate::notes::read_note(&state, q.project_id.as_deref(), path)
    }
    .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(serde_json::to_value(file).unwrap_or(Value::Null)))
}

pub async fn notes_write_file(
    State(state): State<AppState>,
    Json(req): Json<crate::notes::WriteNoteRequest>,
) -> ApiResult<Value> {
    let write_res = if state.cloud_vault.is_cloud_notes_mode(&state) {
        state.cloud_vault.write_note_checked(&state, &req).await
    } else {
        crate::notes::write_note_with_meta_checked(&state, &req)
    };
    let file = write_res.map_err(|e| match e {
        crate::notes::NoteWriteError::Conflict {
            rel_path,
            current_version,
            base_version,
            current_content,
            latest_author_label,
            message,
        } => (
            StatusCode::CONFLICT,
            Json(json!({
                "ok": false,
                "conflict": true,
                "error": message,
                "rel_path": rel_path,
                "current_version": current_version,
                "base_version": base_version,
                "current_content": current_content,
                "latest_author_label": latest_author_label,
            })),
        ),
        crate::notes::NoteWriteError::Other(msg) => err(StatusCode::BAD_REQUEST, msg),
    })?;
    crate::storage_sync::mark_storage_dirty("notes_write");
    Ok(Json(serde_json::to_value(file).unwrap_or(Value::Null)))
}

pub async fn notes_history(
    State(state): State<AppState>,
    Query(q): Query<NotesQuery>,
) -> ApiResult<Value> {
    let path = q.path.as_deref().unwrap_or("Scratchpad.md");
    let history = if state.cloud_vault.is_cloud_notes_mode(&state) {
        state
            .cloud_vault
            .get_history(&state, q.project_id.as_deref(), path)
            .await
    } else {
        crate::notes::get_note_history(&state, q.project_id.as_deref(), path)
    }
    .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(serde_json::to_value(history).unwrap_or(Value::Null)))
}

pub async fn notes_checkpoint(
    State(state): State<AppState>,
    Json(req): Json<crate::notes::NoteCheckpointRequest>,
) -> ApiResult<Value> {
    let file = if state.cloud_vault.is_cloud_notes_mode(&state) {
        state.cloud_vault.checkpoint(&state, &req).await
    } else {
        crate::notes::checkpoint_for_session(&state, &req)
    }
    .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(serde_json::to_value(file).unwrap_or(Value::Null)))
}

pub async fn notes_restore(
    State(state): State<AppState>,
    Json(req): Json<crate::notes::RestoreNoteRequest>,
) -> ApiResult<Value> {
    let file = if state.cloud_vault.is_cloud_notes_mode(&state) {
        state.cloud_vault.restore_version(&state, &req).await
    } else {
        crate::notes::restore_note_version(&state, &req)
    }
    .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    crate::storage_sync::mark_storage_dirty("notes_restore");
    Ok(Json(serde_json::to_value(file).unwrap_or(Value::Null)))
}

pub async fn notes_undo(
    State(state): State<AppState>,
    Json(req): Json<crate::notes::UndoNoteRequest>,
) -> ApiResult<Value> {
    let file = if state.cloud_vault.is_cloud_notes_mode(&state) {
        state.cloud_vault.undo(&state, &req).await
    } else {
        crate::notes::undo_note(&state, &req)
    }
    .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    crate::storage_sync::mark_storage_dirty("notes_undo");
    Ok(Json(serde_json::to_value(file).unwrap_or(Value::Null)))
}

pub async fn notes_create_folder(
    State(state): State<AppState>,
    Json(req): Json<crate::notes::CreateFolderRequest>,
) -> ApiResult<Value> {
    let folder = if state.cloud_vault.is_cloud_notes_mode(&state) {
        state
            .cloud_vault
            .create_folder(&state, req.project_id.as_deref(), &req.path)
            .await
    } else {
        crate::notes::create_folder(&state, req.project_id.as_deref(), &req.path)
    }
    .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    crate::storage_sync::mark_storage_dirty("notes_create_folder");
    Ok(Json(serde_json::to_value(folder).unwrap_or(Value::Null)))
}

pub async fn notes_check_item(
    State(state): State<AppState>,
    Json(req): Json<crate::notes::CheckNoteItemRequest>,
) -> ApiResult<Value> {
    let file = if state.cloud_vault.is_cloud_notes_mode(&state) {
        state.cloud_vault.check_note_item(&state, &req).await
    } else {
        crate::notes::check_note_item(&state, &req)
    }
    .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    crate::storage_sync::mark_storage_dirty("notes_check");
    Ok(Json(serde_json::to_value(file).unwrap_or(Value::Null)))
}

pub async fn notes_delete_entry(
    State(state): State<AppState>,
    Query(q): Query<NotesQuery>,
) -> ApiResult<Value> {
    let path = q.path.as_deref().unwrap_or("");
    let res = if state.cloud_vault.is_cloud_notes_mode(&state) {
        state
            .cloud_vault
            .delete_entry(&state, q.project_id.as_deref(), path)
            .await
    } else {
        crate::notes::delete_entry(&state, q.project_id.as_deref(), path)
    };
    res.map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    crate::storage_sync::mark_storage_dirty("notes_delete");
    Ok(Json(json!({ "deleted": true, "path": path })))
}

pub async fn notes_move_entry(
    State(state): State<AppState>,
    Json(req): Json<crate::notes::MoveNoteEntryRequest>,
) -> ApiResult<Value> {
    let entry = if state.cloud_vault.is_cloud_notes_mode(&state) {
        state.cloud_vault.move_entry(&state, &req).await
    } else {
        crate::notes::move_entry(&state, &req)
    }
    .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    crate::storage_sync::mark_storage_dirty("notes_move");
    Ok(Json(serde_json::to_value(entry).unwrap_or(Value::Null)))
}

// -----------------------------------------------------------------------------
// Project Orchestrator (Clawtree-style live session routing)
// -----------------------------------------------------------------------------

pub async fn project_spawn_orchestrator(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Option<Json<crate::orchestrator::SpawnOrchestratorRequest>>,
) -> ApiResult<Value> {
    let req = body.map(|Json(r)| r).unwrap_or(crate::orchestrator::SpawnOrchestratorRequest {
        runtime: None,
        name: None,
        integration_id: None,
        force_new: false,
        extra_instructions: None,
    });
    let (agent, already_existed, seq) =
        crate::orchestrator::spawn_project_orchestrator(&state, &id, req)
            .await
            .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({
        "ok": true,
        "agent": agent,
        "already_existed": already_existed,
        "seq": seq,
    })))
}

pub async fn project_orchestrator_sessions(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let sessions = crate::orchestrator::list_project_orchestrator_sessions(&state, &id)
        .await
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "project_id": id, "sessions": sessions })))
}

pub async fn project_orchestrator_send(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<crate::orchestrator::OrchestratorSendRequest>,
) -> ApiResult<Value> {
    let (routed, seq) = crate::orchestrator::orchestrator_send_to_session(&state, &id, req)
        .await
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "ok": true, "routed": routed, "seq": seq })))
}

#[derive(Debug, Deserialize)]
pub struct OrchestratorPeekQuery {
    pub target: String,
    #[serde(default)]
    pub lines: Option<usize>,
}

pub async fn project_orchestrator_peek(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<OrchestratorPeekQuery>,
) -> ApiResult<Value> {
    let res = crate::orchestrator::orchestrator_peek_session(
        &state,
        &id,
        &q.target,
        q.lines.unwrap_or(40),
    )
    .await
    .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(res))
}

pub async fn project_orchestrator_spawn_worker(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<crate::orchestrator::OrchestratorSpawnWorkerRequest>,
) -> ApiResult<Value> {
    let (agent, seq) = crate::orchestrator::orchestrator_spawn_worker(&state, &id, req)
        .await
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "ok": true, "agent": agent, "seq": seq })))
}

pub async fn project_git_status(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let status = crate::git::project_git_status(&state, &id)
        .await
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(serde_json::to_value(status).unwrap_or(Value::Null)))
}

pub async fn project_git_init(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<ProjectGitSetup>,
) -> ApiResult<Value> {
    let (project, operation, seq) = crate::git::project_git_init(&state, &id, req)
        .await
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({
        "project": project,
        "operation": operation,
        "seq": seq,
    })))
}

pub async fn project_git_fetch(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Option<Json<GitFetchRequest>>,
) -> ApiResult<Value> {
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let (operation, seq) = crate::git::project_git_fetch(&state, &id, req)
        .await
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "operation": operation, "seq": seq })))
}

pub async fn project_git_pull(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Option<Json<GitPullRequest>>,
) -> ApiResult<Value> {
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let (operation, seq) = crate::git::project_git_pull(&state, &id, req)
        .await
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "operation": operation, "seq": seq })))
}

pub async fn project_git_push(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Option<Json<GitPushRequest>>,
) -> ApiResult<Value> {
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let (operation, seq) = crate::git::project_git_push(&state, &id, req)
        .await
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "operation": operation, "seq": seq })))
}

#[derive(Debug, Deserialize)]
pub struct SwitchGitAccountBody {
    pub integration_id: String,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub resource_id: Option<String>,
}

pub async fn project_git_switch_account(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<SwitchGitAccountBody>,
) -> ApiResult<Value> {
    let res = crate::git::switch_project_git_account(
        &state,
        Some(&id),
        &req.integration_id,
        req.scope.as_deref().unwrap_or("project"),
        req.resource_id.as_deref(),
    )
    .await
    .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(res))
}

pub async fn link_project_resource(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<LinkProjectResourceRequest>,
) -> ApiResult<Value> {
    let (project, seq) = engine::link_project_resource(&state, &id, req)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "project": project, "seq": seq })))
}

pub async fn unlink_project_resource(
    State(state): State<AppState>,
    Path((id, resource_id)): Path<(String, String)>,
) -> ApiResult<Value> {
    let (project, seq) = state
        .store
        .unlink_project_resource(&id, &resource_id)
        .map_err(|e| err(StatusCode::NOT_FOUND, e.to_string()))?;
    Ok(Json(json!({ "project": project, "seq": seq })))
}

#[derive(Debug, Deserialize)]
pub struct TaskFilter {
    pub project_id: Option<String>,
}

pub async fn list_tasks(
    State(state): State<AppState>,
    Query(q): Query<TaskFilter>,
) -> ApiResult<Value> {
    let items = state
        .store
        .list_tasks(q.project_id.as_deref())
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "tasks": items })))
}

pub async fn create_task(
    State(state): State<AppState>,
    Json(req): Json<CreateTaskRequest>,
) -> ApiResult<Value> {
    let (task, seq) =
        engine::create_task(&state, req).map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "task": task, "seq": seq })))
}

pub async fn update_task(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(patch): Json<UpdateTaskRequest>,
) -> ApiResult<Value> {
    let (task, seq) = state
        .store
        .update_task(&id, patch)
        .map_err(|e| err(StatusCode::NOT_FOUND, e.to_string()))?;
    crate::storage_sync::mark_storage_dirty("task_update");
    Ok(Json(json!({ "task": task, "seq": seq })))
}

// -----------------------------------------------------------------------------
// Managed Hosts (lock-ai Hosting Layer)
// -----------------------------------------------------------------------------

pub async fn list_hosts(State(state): State<AppState>) -> ApiResult<Value> {
    let hosts = state
        .store
        .list_hosts()
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "hosts": hosts })))
}

pub async fn upsert_host(
    State(state): State<AppState>,
    Json(mut spec): Json<HostSpec>,
) -> ApiResult<Value> {
    if !spec.lockai_endpoint.trim().is_empty() {
        crate::extensions::validate_outbound_http_url(&spec.lockai_endpoint, &[])
            .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid lockai_endpoint: {e}")))?;
    }
    // Security (SRV-R3-H1): If an existing host's endpoint origin changes, never reuse
    // previously stored credentials unless explicitly rotated in the request.
    if !spec.id.trim().is_empty() {
        if let Ok(existing) = state.store.get_host(&spec.id) {
            if crate::net_security::endpoint_origin_changed(
                Some(&existing.lockai_endpoint),
                Some(&spec.lockai_endpoint),
            ) {
                let prev_tok = existing.resolved_api_token().map(String::from);
                if prev_tok.is_some()
                    && spec.resolved_api_token().map(String::from) == prev_tok
                {
                    spec.api_token = None;
                    if let Some(obj) = spec.config.as_object_mut() {
                        obj.remove("api_token");
                    }
                }
            }
        }
    }
    let saved = state
        .store
        .upsert_host(spec)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(json!({ "host": saved })))
}

pub async fn host_spin_up(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let spec = state
        .store
        .get_host(&id)
        .map_err(|e| err(StatusCode::NOT_FOUND, e.to_string()))?;
    let status = state
        .hosts
        .spin_up(&spec)
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(serde_json::to_value(status).unwrap_or(Value::Null)))
}

pub async fn host_spin_down(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let spec = state
        .store
        .get_host(&id)
        .map_err(|e| err(StatusCode::NOT_FOUND, e.to_string()))?;
    let status = state
        .hosts
        .spin_down(&spec)
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(serde_json::to_value(status).unwrap_or(Value::Null)))
}

pub async fn host_status(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let spec = state
        .store
        .get_host(&id)
        .map_err(|e| err(StatusCode::NOT_FOUND, e.to_string()))?;
    let status = state
        .hosts
        .status(&spec)
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(serde_json::to_value(status).unwrap_or(Value::Null)))
}

pub async fn register_lockai_plugin(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let spec = state
        .store
        .get_host(&id)
        .map_err(|e| err(StatusCode::NOT_FOUND, e.to_string()))?;
    let manifest = state
        .tools
        .build_lockai_plugin_manifest(&state.config.spi_base_url, &state.config.spi_auth_token)
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let resp = state
        .hosts
        .lockai()
        .register_plugin_with_token(&spec.lockai_endpoint, &manifest, spec.resolved_api_token())
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, e.to_string()))?;
    // Security (SRV-R3-H1): Never echo `manifest.auth_token` back to HTTP clients.
    let mut redacted_manifest = manifest;
    if !redacted_manifest.auth_token.is_empty() {
        redacted_manifest.auth_token = "<redacted>".to_string();
    }
    Ok(Json(json!({ "ok": true, "manifest": redacted_manifest, "lockai_response": resp })))
}

// -----------------------------------------------------------------------------
// Agent Shells (agy, claude, codex, custom)
// -----------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
pub struct FederationQuery {
    #[serde(default)]
    pub local_only: Option<bool>,
}

pub async fn list_agents(
    State(state): State<AppState>,
    Query(q): Query<FederationQuery>,
) -> ApiResult<Value> {
    let mut agents = state
        .store
        .list_agent_sessions()
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    // Everything this daemon stores is its own; anything fetched from a peer is not.
    let mut federated: std::collections::HashSet<String> = std::collections::HashSet::new();
    if !q.local_only.unwrap_or(false) {
        let mut seen: std::collections::HashSet<String> =
            agents.iter().map(|a| a.entity_id.clone()).collect();
        for remote in crate::peer_federation::fetch_federated_agents(&state).await {
            if seen.insert(remote.entity_id.clone()) {
                federated.insert(remote.entity_id.clone());
                agents.push(remote);
            }
        }
    }

    // Say which daemon owns each session.
    //
    // This list merges peers' sessions with this daemon's into one array, and until now the two
    // were indistinguishable — a session running on another machine arrived looking exactly like a
    // local one. Acting on it then means driving a tmux session that does not exist here.
    //
    // Added as extra fields rather than a reshaped array so existing readers are unaffected.
    let self_infra = crate::self_host::self_infra_id(&state);
    let annotated: Vec<Value> = agents
        .into_iter()
        .map(|a| {
            let is_remote = federated.contains(&a.entity_id)
                || match (a.infra_id.as_deref(), self_infra.as_deref()) {
                    // A session naming an infra that is not us belongs to that machine.
                    (Some(theirs), Some(mine)) => theirs != mine,
                    // No infra recorded: it is this daemon's by default, which is what
                    // `backfill_local_default_sessions` already assumes.
                    (None, _) => false,
                    // We cannot identify ourselves, so we cannot call anything remote.
                    (Some(_), None) => false,
                };
            let owning_daemon = a
                .infra_id
                .clone()
                .unwrap_or_else(|| self_infra.clone().unwrap_or_else(|| a.host_id.clone()));
            let mut v = serde_json::to_value(&a).unwrap_or_else(|_| json!({}));
            if let Some(obj) = v.as_object_mut() {
                obj.insert("is_remote".into(), json!(is_remote));
                obj.insert("owning_daemon".into(), json!(owning_daemon));
            }
            v
        })
        .collect();
    Ok(Json(json!({ "agents": annotated })))
}

#[derive(Debug, Deserialize, serde::Serialize)]
pub struct UpdateAgentBody {
    #[serde(default)]
    pub name: Option<String>,
    /// Security profile for the session: `default` (Isolated), `auto` (Guarded), `plan`,
    /// or `yolo` (Spicy). Applied to the live ACP child on its next turn.
    #[serde(default)]
    pub permission_mode: Option<String>,
    /// Optional updated list of explicitly attached MCP integration IDs for this session.
    #[serde(default)]
    pub mcp_ids: Option<Vec<String>>,
    /// Optional explicit model/version (`""` clears back to the runtime's default model).
    #[serde(default)]
    pub model: Option<String>,
    /// Optional reasoning effort (`""` clears back to the runtime's default effort).
    #[serde(default)]
    pub effort: Option<String>,
    /// When `true` on a tmux session whose model/effort changed, kill and relaunch the tmux
    /// session immediately so the new `--model`/`--effort` flags take effect (preserving history).
    #[serde(default)]
    pub restart_tmux: Option<bool>,
}

/// Permission modes accepted by `PATCH /api/v1/agents/{id}` and honoured by the ACP spawner.
const AGENT_PERMISSION_MODES: [&str; 4] = ["default", "auto", "plan", "yolo"];

pub(crate) fn validate_agent_model_or_effort(field: &str, raw: &str) -> Result<Option<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > 128 {
        return Err(format!("{field} must be 128 characters or fewer"));
    }
    if trimmed.starts_with('-') {
        return Err(format!("{field} cannot start with '-'"));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':' | '/' | '@'))
    {
        return Err(format!(
            "{field} contains invalid characters (allowed: letters, digits, . _ - : / @)"
        ));
    }
    Ok(Some(trimmed.to_string()))
}

/// `PATCH /api/v1/agents/{id}` — Rename or update an agent session's display metadata,
/// security profile, and attached MCP servers without changing its unique `entity_id`.
///
/// Changing `permission_mode` or `mcp_ids` on an ACP session closes the live structured child so
/// the next turn respawns it with the updated flags/MCP servers (preserving `conversation_id`).
pub async fn update_agent(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<UpdateAgentBody>,
) -> ApiResult<Value> {
    if let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(&state, &id).await {
        let payload = serde_json::to_value(&body).unwrap_or_else(|_| json!({}));
        let res = crate::peer_federation::proxy_peer_patch(
            &state,
            &peer,
            &format!("/api/v1/agents/{id}"),
            Some(&payload),
        )
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, e))?;
        if let Some(agent_val) = res.get("agent") {
            if let Ok(mut updated_spec) =
                serde_json::from_value::<metrodeck_protocol::AgentSessionSpec>(agent_val.clone())
            {
                updated_spec.infra_id = Some(peer.infra_id.clone());
                updated_spec.host_id = peer.infra_id.clone();
                crate::peer_federation::update_cached_federated_agent(&updated_spec);
                let _ = state.store.append_event(
                    "agent.updated",
                    Some(id.clone()),
                    updated_spec.project_id.clone(),
                    json!({
                        "agent_id": id,
                        "name": updated_spec.name,
                        "permission_mode": updated_spec.permission_mode,
                        "model": updated_spec.model,
                        "effort": updated_spec.effort,
                        "agent": updated_spec,
                        "federated": true,
                    }),
                );
            }
        }
        return Ok(Json(res));
    }

    let mut spec = state
        .store
        .get_agent_session(&id)
        .map_err(|e| err(StatusCode::NOT_FOUND, e.to_string()))?;

    let mut seq = state.store.latest_seq().unwrap_or(0);
    if let Some(name) = body.name {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(err(StatusCode::BAD_REQUEST, "session name cannot be empty"));
        }
        spec.name = trimmed.to_string();
        spec.updated_at = chrono::Utc::now();
        state
            .store
            .upsert_agent_session(spec.clone())
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let _ = state.store.update_entity_name(&id, &spec.name);
        crate::storage_sync::mark_storage_dirty("agent_rename");
        let ev = state
            .store
            .append_event(
                "agent.updated",
                Some(id.clone()),
                spec.project_id.clone(),
                json!({
                    "agent_id": id,
                    "name": spec.name,
                    "agent": spec,
                }),
            )
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        seq = ev.seq;
    }

    let mut permission_mode_changed = false;
    if let Some(mode) = body.permission_mode {
        let trimmed = mode.trim().to_ascii_lowercase();
        if !AGENT_PERMISSION_MODES.contains(&trimmed.as_str()) {
            return Err(err(
                StatusCode::BAD_REQUEST,
                format!(
                    "unknown permission mode `{trimmed}` (expected one of {})",
                    AGENT_PERMISSION_MODES.join(", ")
                ),
            ));
        }
        permission_mode_changed = spec.permission_mode.as_deref() != Some(trimmed.as_str());
        spec.permission_mode = Some(trimmed.clone());
        spec.yolo = trimmed == "yolo";
        spec.updated_at = chrono::Utc::now();
        state
            .store
            .upsert_agent_session(spec.clone())
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let _ = state.store.update_entity_name(&id, &spec.name);
        crate::storage_sync::mark_storage_dirty("agent_permission_mode");
        let ev = state
            .store
            .append_event(
                "agent.updated",
                Some(id.clone()),
                spec.project_id.clone(),
                json!({
                    "agent_id": id,
                    "name": spec.name,
                    "permission_mode": spec.permission_mode,
                    "agent": spec,
                }),
            )
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        seq = ev.seq;
    }

    let mut mcp_ids_changed = false;
    if let Some(mcp_ids) = body.mcp_ids {
        let (updated_spec, mcp_seq) = crate::mcp_integrations::set_agent_mcps(&state, &id, mcp_ids)
            .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
        spec = updated_spec;
        seq = mcp_seq;
        mcp_ids_changed = true;
    }

    let mut model_changed = false;
    let mut effort_changed = false;
    if body.model.is_some() || body.effort.is_some() {
        if let Some(raw_model) = body.model.as_deref() {
            let next_model = validate_agent_model_or_effort("model", raw_model)
                .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
            if spec.model != next_model {
                spec.model = next_model;
                model_changed = true;
            }
        }
        if let Some(raw_effort) = body.effort.as_deref() {
            let next_effort = validate_agent_model_or_effort("effort", raw_effort)
                .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
            if spec.effort != next_effort {
                spec.effort = next_effort;
                effort_changed = true;
            }
        }
        if model_changed || effort_changed {
            spec.updated_at = chrono::Utc::now();
            state
                .store
                .upsert_agent_session(spec.clone())
                .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            crate::storage_sync::mark_storage_dirty("agent_model");
            let ev = state
                .store
                .append_event(
                    "agent.updated",
                    Some(id.clone()),
                    spec.project_id.clone(),
                    json!({
                        "agent_id": id,
                        "name": spec.name,
                        "model": spec.model,
                        "effort": spec.effort,
                        "agent": spec,
                    }),
                )
                .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            seq = ev.seq;
        }
    }

    // ACP children bake their permission flags and MCP server list at spawn time, so drop the live
    // child; `ensure_session` re-reads the stored spec (and resumes `conversation_id`) on next turn.
    // For model/effort changes on StandardAcp (AGY), try live `session/set_model` first so running
    // subagents stay intact; otherwise close the ACP child so the next turn respawns with new flags.
    let is_acp = spec.transport == metrodeck_protocol::AgentTransport::Acp;
    let model_or_effort_changed = model_changed || effort_changed;
    let mut model_applied_live_acp = false;
    if is_acp && model_or_effort_changed && !permission_mode_changed && !mcp_ids_changed {
        if spec.runtime == metrodeck_protocol::AgentRuntime::Agy && spec.model.is_some() {
            model_applied_live_acp = matches!(
                state.acp.set_session_model(&id, spec.model.as_deref()).await,
                Ok(true)
            );
        }
        if !model_applied_live_acp {
            state.acp.close_session(&id).await;
        }
    } else if (permission_mode_changed || mcp_ids_changed) && is_acp {
        state.acp.close_session(&id).await;
    }

    let tmux_restarted = if !is_acp
        && (model_or_effort_changed || permission_mode_changed)
        && body.restart_tmux.unwrap_or(false)
    {
        crate::tmux::relaunch_tmux_session_for_updated_spec(&state, &id).await
    } else {
        false
    };

    let has_live_terminal_session = if !is_acp && (permission_mode_changed || model_or_effort_changed) && !tmux_restarted {
        let sess_name = crate::tmux::tmux_session_name(&id, spec.clawtree_session.as_deref());
        crate::tmux::has_session_for(&sess_name, spec.execution_target, spec.execution_distro.as_deref()).await
    } else {
        false
    };

    Ok(Json(json!({
        "ok": true,
        "agent": spec,
        // `false` only when a live terminal session is already running with its launch-time flags.
        "permission_mode_applies_now": !permission_mode_changed || is_acp || tmux_restarted || !has_live_terminal_session,
        "model_applies_now": !model_or_effort_changed || is_acp || tmux_restarted || !has_live_terminal_session,
        "model_applied_live": model_applied_live_acp,
        "tmux_restarted": tmux_restarted,
        "seq": seq,
    })))
}

pub async fn shutdown_agent(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    if let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(&state, &id).await {
        let res = crate::peer_federation::proxy_peer_delete(
            &state,
            &peer,
            &format!("/api/v1/agents/{id}"),
        )
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, e))?;
        crate::peer_federation::forget_remote_session_route(&id);
        crate::peer_federation::evict_cached_federated_agent(&id);
        return Ok(Json(res));
    }
    let existing_spec = state.store.get_agent_session(&id).ok();

    // Immediately revoke MCP session tokens, delete per-session MCP config files, stop active
    // watchers/queues, and delete the session record so the UI sees instant deletion, then finish
    // heavy runtime/remote/worktree teardown in the background.
    let _ = crate::mcp::revoke_mcp_agent_tokens(&state, &id);
    crate::tmux::cleanup_session_mcp_config(&state, &id, existing_spec.as_ref());
    engine::clear_acp_inflight_checkpoint(&state, &id);
    crate::recovery::forget_session(&state, &id);
    engine::cancel_watcher(&id);
    engine::clear_prompt_queue(&id);

    let seq = state
        .store
        .delete_agent_session(&id)
        .map_err(|e| err(StatusCode::NOT_FOUND, e.to_string()))?;

    let sess_name = crate::tmux::tmux_session_name(&id, None);
    let bg_state = state.clone();
    let bg_id = id.clone();
    let bg_sess_name = sess_name.clone();
    tokio::spawn(async move {
        bg_state.acp.close_session(&bg_id).await;
        let (target, distro) = existing_spec
            .as_ref()
            .map(|s| (s.execution_target, s.execution_distro.as_deref()))
            .unwrap_or((metrodeck_protocol::SessionExecutionTarget::Native, None));
        let _ = crate::tmux::kill_session_for(&bg_sess_name, target, distro).await;
        if let Some(ref existing) = existing_spec {
            if let (Some(infra_id), Some(env_id)) = (&existing.infra_id, &existing.environment_id) {
                crate::infra_registry::remote_infra_destroy_environment(
                    &bg_state,
                    infra_id,
                    env_id,
                )
                .await;
            }
            let all_sessions = bg_state.store.list_agent_sessions().unwrap_or_default();
            crate::code_review::cleanup_session_worktree(existing, &all_sessions).await;
        }
    });

    Ok(Json(json!({
        "ok": true,
        "shutdown_id": id,
        "tmux_session_killed": sess_name,
        "seq": seq,
    })))
}

fn copy_dir_recursive(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let dst_path = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &dst_path)?;
        } else if ty.is_file() {
            let _ = std::fs::copy(entry.path(), dst_path);
        }
    }
    Ok(())
}

/// Replace all equal-length byte sequences `(old, new)` inside `buf`.
/// Equal-length replacement (e.g., 36-byte ASCII UUID -> 36-byte ASCII UUID) preserves
/// protobuf length prefixes and wire framing verbatim without needing schema decoding.
fn replace_equal_len_bytes(buf: &[u8], replacements: &[(&[u8], &[u8])]) -> Option<Vec<u8>> {
    let mut out: Option<Vec<u8>> = None;
    for &(needle, replacement) in replacements {
        if needle.is_empty() || needle.len() != replacement.len() || needle == replacement {
            continue;
        }
        let nlen = needle.len();
        let src: &[u8] = out.as_deref().unwrap_or(buf);
        if src.len() < nlen {
            continue;
        }
        let mut first_hit: Option<usize> = None;
        for i in 0..=src.len() - nlen {
            if &src[i..i + nlen] == needle {
                first_hit = Some(i);
                break;
            }
        }
        let Some(mut pos) = first_hit else {
            continue;
        };
        let target = out.get_or_insert_with(|| buf.to_vec());
        while pos + nlen <= target.len() {
            if &target[pos..pos + nlen] == needle {
                target[pos..pos + nlen].copy_from_slice(replacement);
                pos += nlen;
            } else {
                pos += 1;
            }
        }
    }
    out
}

fn sqlite_table_exists(conn: &rusqlite::Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1 LIMIT 1",
        rusqlite::params![table],
        |_| Ok(()),
    )
    .is_ok()
}

/// Snapshot an Antigravity (`agy`) SQLite conversation database cleanly via SQLite's Online
/// Backup API (merging any live `-wal` pages without torn copies) and rewrite its internal
/// `cascade_id` and `trajectory_id` (plus equal-length UUID references inside protobuf blobs)
/// to the forked conversation's new UUIDs.
///
/// Without rewriting `trajectory_meta.cascade_id` / `trajectory_id`, AGY loads the copied file
/// under the old source cascade_id and fails every turn with:
/// `trajectory <new_uuid> loaded but executor not found in map` / `not_found: trajectory not found`.
pub(crate) fn clone_agy_conversation_db(
    src_db: &std::path::Path,
    dst_db: &std::path::Path,
    src_cid: &str,
    new_cid: &str,
) -> Result<(), String> {
    if !src_db.is_file() {
        return Err("source AGY conversation DB does not exist".into());
    }
    if let Some(parent) = dst_db.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create conversations dir: {e}"))?;
    }

    // Write into a temporary staging file first and rename atomically once rewritten so AGY's
    // background directory watcher never indexes a half-written or un-rewritten DB.
    let tmp_db = dst_db.with_extension("db.forking");
    let _ = std::fs::remove_file(&tmp_db);
    let cleanup = |path: &std::path::Path| {
        let _ = std::fs::remove_file(path);
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut os = path.as_os_str().to_os_string();
            os.push(suffix);
            let _ = std::fs::remove_file(std::path::PathBuf::from(os));
        }
    };

    let result: Result<(), String> = (|| {
        let src_conn = rusqlite::Connection::open_with_flags(
            src_db,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| format!("open source AGY DB: {e}"))?;
        let _ = src_conn.busy_timeout(std::time::Duration::from_secs(5));

        let mut dst_conn = rusqlite::Connection::open_with_flags(
            &tmp_db,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
                | rusqlite::OpenFlags::SQLITE_OPEN_CREATE
                | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| format!("open staging AGY DB: {e}"))?;
        let _ = dst_conn.busy_timeout(std::time::Duration::from_secs(5));

        {
            let backup = rusqlite::backup::Backup::new(&src_conn, &mut dst_conn)
                .map_err(|e| format!("init SQLite backup: {e}"))?;
            backup
                .run_to_completion(1000, std::time::Duration::from_millis(5), None)
                .map_err(|e| format!("run SQLite backup: {e}"))?;
        }
        drop(src_conn);

        // Ensure standalone single-file mode (no lingering -wal/-shm sidecars) during rewrite.
        let _ = dst_conn.execute_batch("PRAGMA journal_mode = DELETE; PRAGMA synchronous = OFF;");

        let tx = dst_conn
            .transaction()
            .map_err(|e| format!("begin rewrite tx: {e}"))?;

        let mut owned_pairs: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        if src_cid.len() == new_cid.len() && src_cid != new_cid {
            owned_pairs.push((src_cid.as_bytes().to_vec(), new_cid.as_bytes().to_vec()));
        }

        if sqlite_table_exists(&tx, "trajectory_meta") {
            let meta_rows: Vec<(String, String)> = {
                let mut stmt = tx
                    .prepare("SELECT trajectory_id, cascade_id FROM trajectory_meta")
                    .map_err(|e| format!("prepare trajectory_meta select: {e}"))?;
                let rows = stmt
                    .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
                    .map_err(|e| format!("query trajectory_meta: {e}"))?;
                let mut out = Vec::new();
                for r in rows {
                    out.push(r.map_err(|e| format!("read trajectory_meta row: {e}"))?);
                }
                out
            };

            let mut update_meta = tx
                .prepare(
                    "UPDATE trajectory_meta SET trajectory_id = ?1, cascade_id = ?2 WHERE trajectory_id = ?3",
                )
                .map_err(|e| format!("prepare trajectory_meta update: {e}"))?;

            for (old_tid, old_cid) in meta_rows {
                let new_tid = uuid::Uuid::new_v4().to_string();
                update_meta
                    .execute(rusqlite::params![&new_tid, new_cid, &old_tid])
                    .map_err(|e| format!("update trajectory_meta: {e}"))?;
                if old_cid.len() == new_cid.len()
                    && old_cid != new_cid
                    && !owned_pairs.iter().any(|(o, _)| o.as_slice() == old_cid.as_bytes())
                {
                    owned_pairs.push((old_cid.as_bytes().to_vec(), new_cid.as_bytes().to_vec()));
                }
                if old_tid.len() == new_tid.len()
                    && old_tid != new_tid
                    && !owned_pairs.iter().any(|(o, _)| o.as_slice() == old_tid.as_bytes())
                {
                    owned_pairs.push((old_tid.as_bytes().to_vec(), new_tid.as_bytes().to_vec()));
                }
            }
        }

        let pairs: Vec<(&[u8], &[u8])> = owned_pairs
            .iter()
            .map(|(o, n)| (o.as_slice(), n.as_slice()))
            .collect();

        if !pairs.is_empty() {
            if sqlite_table_exists(&tx, "trajectory_metadata_blob") {
                let rows: Vec<(String, Option<Vec<u8>>)> = {
                    let mut stmt = tx
                        .prepare("SELECT id, data FROM trajectory_metadata_blob")
                        .map_err(|e| format!("prepare trajectory_metadata_blob select: {e}"))?;
                    let mapped = stmt
                        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<Vec<u8>>>(1)?)))
                        .map_err(|e| format!("query trajectory_metadata_blob: {e}"))?;
                    let mut out = Vec::new();
                    for item in mapped {
                        out.push(item.map_err(|e| format!("read trajectory_metadata_blob: {e}"))?);
                    }
                    out
                };
                let mut upd = tx
                    .prepare("UPDATE trajectory_metadata_blob SET data = ?1 WHERE id = ?2")
                    .map_err(|e| format!("prepare trajectory_metadata_blob update: {e}"))?;
                for (row_id, data) in rows {
                    if let Some(bytes) = data {
                        if let Some(rewritten) = replace_equal_len_bytes(&bytes, &pairs) {
                            upd.execute(rusqlite::params![rewritten, row_id])
                                .map_err(|e| format!("update trajectory_metadata_blob: {e}"))?;
                        }
                    }
                }
            }

            for tbl in [
                "gen_metadata",
                "executor_metadata",
                "parent_references",
                "battle_mode_infos",
            ] {
                if !sqlite_table_exists(&tx, tbl) {
                    continue;
                }
                let sel_sql = format!("SELECT idx, data FROM {tbl}");
                let upd_sql = format!("UPDATE {tbl} SET data = ?1 WHERE idx = ?2");
                let rows: Vec<(i64, Option<Vec<u8>>)> = {
                    let mut stmt = tx
                        .prepare(&sel_sql)
                        .map_err(|e| format!("prepare {tbl} select: {e}"))?;
                    let mapped = stmt
                        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<Vec<u8>>>(1)?)))
                        .map_err(|e| format!("query {tbl}: {e}"))?;
                    let mut out = Vec::new();
                    for item in mapped {
                        out.push(item.map_err(|e| format!("read {tbl}: {e}"))?);
                    }
                    out
                };
                let mut upd = tx
                    .prepare(&upd_sql)
                    .map_err(|e| format!("prepare {tbl} update: {e}"))?;
                for (idx, data) in rows {
                    if let Some(bytes) = data {
                        if let Some(rewritten) = replace_equal_len_bytes(&bytes, &pairs) {
                            upd.execute(rusqlite::params![rewritten, idx])
                                .map_err(|e| format!("update {tbl}: {e}"))?;
                        }
                    }
                }
            }

            if sqlite_table_exists(&tx, "steps") {
                const STEP_BLOB_COLS: [&str; 6] = [
                    "metadata",
                    "error_details",
                    "permissions",
                    "task_details",
                    "render_info",
                    "step_payload",
                ];
                let rows: Vec<(i64, [Option<Vec<u8>>; 6])> = {
                    let mut stmt = tx
                        .prepare(
                            "SELECT idx, metadata, error_details, permissions, task_details, render_info, step_payload FROM steps",
                        )
                        .map_err(|e| format!("prepare steps select: {e}"))?;
                    let mapped = stmt
                        .query_map([], |r| {
                            Ok((
                                r.get::<_, i64>(0)?,
                                [
                                    r.get::<_, Option<Vec<u8>>>(1)?,
                                    r.get::<_, Option<Vec<u8>>>(2)?,
                                    r.get::<_, Option<Vec<u8>>>(3)?,
                                    r.get::<_, Option<Vec<u8>>>(4)?,
                                    r.get::<_, Option<Vec<u8>>>(5)?,
                                    r.get::<_, Option<Vec<u8>>>(6)?,
                                ],
                            ))
                        })
                        .map_err(|e| format!("query steps: {e}"))?;
                    let mut out = Vec::new();
                    for item in mapped {
                        out.push(item.map_err(|e| format!("read steps: {e}"))?);
                    }
                    out
                };
                let mut upd = tx
                    .prepare(
                        "UPDATE steps SET metadata = ?1, error_details = ?2, permissions = ?3, task_details = ?4, render_info = ?5, step_payload = ?6 WHERE idx = ?7",
                    )
                    .map_err(|e| format!("prepare steps update: {e}"))?;
                for (idx, mut cols) in rows {
                    let mut changed = false;
                    for col in &mut cols {
                        if let Some(bytes) = col.as_ref() {
                            if let Some(rewritten) = replace_equal_len_bytes(bytes, &pairs) {
                                *col = Some(rewritten);
                                changed = true;
                            }
                        }
                    }
                    if changed {
                        let _ = STEP_BLOB_COLS;
                        upd.execute(rusqlite::params![
                            cols[0], cols[1], cols[2], cols[3], cols[4], cols[5], idx
                        ])
                        .map_err(|e| format!("update steps row {idx}: {e}"))?;
                    }
                }
            }
        }

        tx.commit().map_err(|e| format!("commit rewrite tx: {e}"))?;
        let _ = dst_conn.execute_batch("PRAGMA synchronous = NORMAL;");
        drop(dst_conn);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp_db, std::fs::Permissions::from_mode(0o600));
        }

        std::fs::rename(&tmp_db, dst_db).map_err(|e| format!("rename cloned AGY DB: {e}"))?;
        // Remove any stale WAL/SHM/journal sidecars on `dst_db` (critical for in-place repair:
        // the SQLite online backup already merged all live WAL pages into the new DELETE-mode DB).
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut os = dst_db.as_os_str().to_os_string();
            os.push(suffix);
            let _ = std::fs::remove_file(std::path::PathBuf::from(os));
        }
        Ok(())
    })();

    if result.is_err() {
        cleanup(&tmp_db);
    }
    result
}

/// Inspect an Antigravity (`agy`) SQLite conversation DB at `db_path` and atomically repair it
/// in-place if its `trajectory_meta.cascade_id` does not match `expected_cid` (e.g. a legacy
/// forked DB copied before `cascade_id`/`trajectory_id` rewriting was introduced).
///
/// Fast-path for healthy DBs: a single read-only `SELECT cascade_id FROM trajectory_meta` returns
/// `Ok(false)` in <1ms without taking a write lock or modifying the file.
pub(crate) fn repair_agy_conversation_db_if_mismatched(
    db_path: &std::path::Path,
    expected_cid: &str,
) -> Result<bool, String> {
    let expected = expected_cid.trim();
    if expected.is_empty() || !db_path.is_file() {
        return Ok(false);
    }
    let mismatched_cid: Option<String> = {
        let conn = rusqlite::Connection::open_with_flags(
            db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| format!("open AGY DB for cascade_id check: {e}"))?;
        let _ = conn.busy_timeout(std::time::Duration::from_secs(2));
        if !sqlite_table_exists(&conn, "trajectory_meta") {
            return Ok(false);
        }
        let mut stmt = conn
            .prepare("SELECT cascade_id FROM trajectory_meta")
            .map_err(|e| format!("prepare trajectory_meta cascade_id check: {e}"))?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| format!("query trajectory_meta cascade_id: {e}"))?;
        let mut found_mismatch = None;
        for row in rows {
            let cid = row.map_err(|e| format!("read trajectory_meta cascade_id: {e}"))?;
            if !cid.trim().is_empty() && cid != expected {
                found_mismatch = Some(cid);
                break;
            }
        }
        found_mismatch
    };

    let Some(old_cid) = mismatched_cid else {
        return Ok(false);
    };

    clone_agy_conversation_db(db_path, db_path, &old_cid, expected)?;
    tracing::info!(
        db_path = %db_path.display(),
        old_cascade_id = %old_cid,
        expected_cascade_id = %expected,
        "repaired mismatched AGY conversation DB trajectory_meta cascade_id before resume"
    );
    Ok(true)
}

/// Best-effort pre-launch check that repairs `<home>/.gemini/antigravity-cli/conversations/<cid>.db`
/// if its internal `trajectory_meta.cascade_id` disagrees with `expected_cid`.
pub(crate) fn maybe_repair_agy_conversation_db(home: Option<&str>, expected_cid: &str) {
    let Ok(cid) = crate::net_security::validate_conversation_id(expected_cid.trim()) else {
        return;
    };
    let home_dir = home
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(std::path::PathBuf::from));
    let Some(home_dir) = home_dir else {
        return;
    };
    let db_path = home_dir
        .join(".gemini")
        .join("antigravity-cli")
        .join("conversations")
        .join(format!("{cid}.db"));
    if let Err(err) = repair_agy_conversation_db_if_mismatched(&db_path, cid) {
        tracing::warn!(
            db_path = %db_path.display(),
            conversation_id = %cid,
            error = %err,
            "failed to auto-repair AGY conversation DB cascade_id"
        );
    }
}

/// `POST /api/v1/agents/{id}/fork` — Fork an existing agent session into a new unique agent ID
/// (`<name>-fork-<randomhash>`), cloning its Claude/AGY conversation transcript when available.
pub async fn fork_agent(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    if let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(&state, &id).await {
        let res = crate::peer_federation::proxy_peer_post(
            &state,
            &peer,
            &format!("/api/v1/agents/{id}/fork"),
            None,
        )
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, e))?;
        return Ok(Json(res));
    }
    let source = state
        .store
        .get_agent_session(&id)
        .map_err(|e| err(StatusCode::NOT_FOUND, e.to_string()))?;
    let source_entity = state.store.get_entity(&id).ok();

    let base_name = if !source.name.trim().is_empty() {
        source.name.trim().to_string()
    } else if let Some(ref e) = source_entity {
        e.name.trim().to_string()
    } else {
        source.runtime.default_command().to_string()
    };
    let display_name = crate::engine::unique_session_name_for_project(
        &state,
        source.project_id.as_deref(),
        &format!("{base_name} (fork)"),
    );
    let new_entity_id = metrodeck_protocol::unique_id(&format!("{base_name}-fork"), "agent");
    let new_sandbox_id = metrodeck_protocol::unique_id(&format!("{base_name}-fork-sbx"), "sbx");

    let mut forked_conv_id: Option<String> = None;

    if let Ok((_, env_map)) = state
        .integrations
        .resolve_local_exec_env(&source.runtime, source.integration_id.as_deref())
    {
        match &source.runtime {
            metrodeck_protocol::AgentRuntime::Claude => {
                if let (Some(src_cid), Some(claude_dir)) = (
                    source
                        .conversation_id
                        .as_deref()
                        .map(str::trim)
                        .and_then(|s| crate::net_security::validate_conversation_id(s).ok()),
                    env_map.get("CLAUDE_CONFIG_DIR"),
                ) {
                    let new_uuid = uuid::Uuid::new_v4().to_string();
                    let projects_dir = std::path::Path::new(claude_dir).join("projects");
                    let mut cloned = false;
                    if let Ok(entries) = std::fs::read_dir(&projects_dir) {
                        for entry in entries.flatten() {
                            let src_file = entry.path().join(format!("{src_cid}.jsonl"));
                            if src_file.is_file() {
                                if let Ok(raw) = std::fs::read_to_string(&src_file) {
                                    let rewritten = raw.replace(src_cid, &new_uuid);
                                    let dst_file = entry.path().join(format!("{new_uuid}.jsonl"));
                                    if std::fs::write(&dst_file, rewritten).is_ok() {
                                        cloned = true;
                                    }
                                }
                                break;
                            }
                        }
                    }
                    if cloned {
                        forked_conv_id = Some(new_uuid);
                    }
                }
            }
            metrodeck_protocol::AgentRuntime::Agy => {
                if let (Some(src_cid), Some(home)) = (
                    source
                        .conversation_id
                        .as_deref()
                        .map(str::trim)
                        .and_then(|s| crate::net_security::validate_conversation_id(s).ok()),
                    env_map.get("HOME"),
                ) {
                    let new_uuid = uuid::Uuid::new_v4().to_string();
                    let agy_root = std::path::Path::new(home)
                        .join(".gemini")
                        .join("antigravity-cli");
                    let src_db = agy_root.join("conversations").join(format!("{src_cid}.db"));
                    if src_db.is_file() {
                        let dst_db = agy_root.join("conversations").join(format!("{new_uuid}.db"));
                        let src_cid_owned = src_cid.to_string();
                        let new_uuid_clone = new_uuid.clone();
                        let agy_root_clone = agy_root.clone();
                        let clone_res = tokio::task::spawn_blocking(move || {
                            clone_agy_conversation_db(
                                &src_db,
                                &dst_db,
                                &src_cid_owned,
                                &new_uuid_clone,
                            )?;
                            // Copy companion annotation title and brain artifacts (never .lock files)
                            let src_ann = agy_root_clone
                                .join("annotations")
                                .join(format!("{src_cid_owned}.pbtxt"));
                            if src_ann.is_file() {
                                let dst_ann = agy_root_clone
                                    .join("annotations")
                                    .join(format!("{new_uuid_clone}.pbtxt"));
                                let _ = std::fs::copy(&src_ann, &dst_ann);
                            }
                            let src_brain = agy_root_clone.join("brain").join(&src_cid_owned);
                            if src_brain.is_dir() {
                                let dst_brain = agy_root_clone.join("brain").join(&new_uuid_clone);
                                let _ = copy_dir_recursive(&src_brain, &dst_brain);
                            }
                            Ok::<(), String>(())
                        })
                        .await;
                        match clone_res {
                            Ok(Ok(())) => {
                                forked_conv_id = Some(new_uuid);
                            }
                            Ok(Err(e)) => {
                                tracing::warn!(
                                    source_agent_id = %id,
                                    src_conversation_id = %src_cid,
                                    error = %e,
                                    "failed to clone AGY conversation DB during fork; starting fresh conversation"
                                );
                            }
                            Err(e) => {
                                tracing::warn!(
                                    source_agent_id = %id,
                                    src_conversation_id = %src_cid,
                                    error = %e,
                                    "AGY conversation clone task failed during fork; starting fresh conversation"
                                );
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let workspace_seed = source_entity
        .as_ref()
        .and_then(|e| e.attributes.get("workspace_seed"))
        .cloned()
        .unwrap_or(Value::Null);

    let mut labels = std::collections::BTreeMap::from([
        ("role".into(), source.role.clone()),
        ("runtime".into(), source.runtime.default_command().into()),
        ("host_id".into(), source.host_id.clone()),
        ("forked_from".into(), source.entity_id.clone()),
    ]);
    if let Some(int_id) = &source.integration_id {
        labels.insert("integration_id".into(), int_id.clone());
    }

    let _ = state.store.upsert_entity(metrodeck_protocol::UpsertEntityRequest {
        id: Some(new_entity_id.clone()),
        kind: metrodeck_protocol::EntityKind::Agent,
        name: display_name.clone(),
        status: metrodeck_protocol::EntityStatus::Idle,
        parent_id: source.project_id.clone(),
        labels,
        attributes: json!({
            "sandbox_id": new_sandbox_id,
            "workspace_seed": workspace_seed,
            "integration_id": source.integration_id,
            "forked_from": source.entity_id,
        }),
    });

    let (fork_wt_mode, fork_wt_path, fork_wt_branch, fork_shared_id) = if source.worktree_mode
        == metrodeck_protocol::WorktreeMode::Isolated
    {
        if let Some(proj) = source
            .project_id
            .as_deref()
            .and_then(|pid| state.store.get_project(pid).ok())
        {
            match crate::code_review::provision_session_worktree(&state, &proj, &display_name, None).await {
                Ok(Some((p, b))) => (
                    metrodeck_protocol::WorktreeMode::Isolated,
                    Some(p.to_string_lossy().into_owned()),
                    Some(b),
                    None,
                ),
                _ => (metrodeck_protocol::WorktreeMode::Isolated, None, None, None),
            }
        } else {
            (metrodeck_protocol::WorktreeMode::Isolated, None, None, None)
        }
    } else {
        let safe_wt = source
            .worktree_path
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty() && validate_workspace_seed(&state, p).is_ok())
            .map(String::from);
        (
            metrodeck_protocol::WorktreeMode::Shared,
            safe_wt,
            source.worktree_branch.clone(),
            source.shared_worktree_agent_id.clone(),
        )
    };

    let spec = metrodeck_protocol::AgentSessionSpec {
        entity_id: new_entity_id.clone(),
        name: display_name,
        runtime: source.runtime,
        transport: source.transport,
        role: source.role,
        host_id: source.host_id,
        infra_id: source.infra_id,
        environment_id: None,
        sandbox_id: new_sandbox_id,
        lockai_session_id: None,
        conversation_id: forked_conv_id,
        project_id: source.project_id.clone(),
        integration_id: source.integration_id,
        mcp_ids: source.mcp_ids.clone(),
        clawtree_session: Some(new_entity_id.clone()),
        worktree_mode: fork_wt_mode,
        worktree_path: fork_wt_path,
        worktree_branch: fork_wt_branch,
        shared_worktree_agent_id: fork_shared_id,
        execution_target: source.execution_target,
        execution_distro: source.execution_distro,
        model: source.model,
        effort: source.effort,
        yolo: source.yolo,
        permission_mode: source.permission_mode,
        active_goal: None,
        status: metrodeck_protocol::EntityStatus::Idle,
        // A fork is a new session, so it starts its own clock rather than inheriting one.
        created_at: Some(chrono::Utc::now()),
        updated_at: chrono::Utc::now(),
    };
    state
        .store
        .upsert_agent_session(spec.clone())
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let ev = state
        .store
        .append_event(
            "agent.spawned",
            Some(new_entity_id),
            source.project_id,
            serde_json::to_value(&spec).unwrap_or(Value::Null),
        )
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(json!({
        "ok": true,
        "agent": spec,
        "forked_from": id,
        "seq": ev.seq,
    })))
}

pub async fn spawn_agent(
    State(state): State<AppState>,
    Json(req): Json<SpawnAgentRequest>,
) -> ApiResult<Value> {
    let (agent, seq) = engine::spawn_agent(&state, req)
        .await
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "agent": agent, "seq": seq })))
}

pub async fn prompt_agent(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<PromptAgentRequest>,
) -> ApiResult<Value> {
    let (res, seq) = engine::prompt_agent(&state, &id, req)
        .await
        .map_err(|e| err(StatusCode::NOT_FOUND, e))?;
    Ok(Json(json!({ "ok": true, "result": res, "seq": seq })))
}

/// `GET /api/v1/agents/{id}/queue` — List queued follow-up prompts waiting for this agent
/// (merging local `waiting_for_infra` items with peer queue items when federated).
pub async fn list_agent_queue(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let local_items = engine::list_queued_prompts(&id);
    if let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(&state, &id).await {
        let mut merged: Vec<Value> = Vec::new();
        let mut seen_ids: std::collections::HashSet<String> = std::collections::HashSet::new();

        match crate::peer_federation::proxy_peer_get(
            &state,
            &peer,
            &format!("/api/v1/agents/{id}/queue"),
        )
        .await
        {
            Ok(res) => {
                if let Some(arr) = res.get("items").and_then(|v| v.as_array()) {
                    for item in arr {
                        if let Some(qid) = item.get("id").and_then(|v| v.as_str()) {
                            seen_ids.insert(qid.to_string());
                        }
                        merged.push(item.clone());
                    }
                }
            }
            Err(e) => {
                if local_items.is_empty() {
                    return Err(err(StatusCode::BAD_GATEWAY, e));
                }
            }
        }

        for local in local_items {
            if seen_ids.insert(local.id.clone()) {
                merged.push(serde_json::to_value(local).unwrap_or(Value::Null));
            }
        }

        return Ok(Json(json!({
            "ok": true,
            "agent_id": id,
            "items": merged,
            "count": merged.len(),
        })));
    }
    if local_items.is_empty() {
        let _ = state
            .store
            .get_agent_session(&id)
            .map_err(|e| err(StatusCode::NOT_FOUND, e.to_string()))?;
    }
    Ok(Json(json!({
        "ok": true,
        "agent_id": id,
        "items": local_items,
        "count": local_items.len(),
    })))
}

#[derive(Debug, Deserialize)]
pub struct UpdateQueuedPromptBody {
    pub prompt: String,
}

/// `PATCH /api/v1/agents/{id}/queue/{queue_id}` — Edit the text of a queued prompt in place.
pub async fn update_queued_prompt(
    State(state): State<AppState>,
    Path((id, queue_id)): Path<(String, String)>,
    Json(req): Json<UpdateQueuedPromptBody>,
) -> ApiResult<Value> {
    crate::net_security::validate_url_path_segment("agent_id", &id)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    crate::net_security::validate_url_path_segment("queue_id", &queue_id)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    let exists_locally = engine::list_queued_prompts(&id)
        .iter()
        .any(|q| q.id == queue_id);
    if !exists_locally {
        if let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(&state, &id).await {
            let payload = json!({ "prompt": req.prompt });
            let res = crate::peer_federation::proxy_peer_patch(
                &state,
                &peer,
                &format!("/api/v1/agents/{id}/queue/{queue_id}"),
                Some(&payload),
            )
            .await
            .map_err(|e| err(StatusCode::BAD_GATEWAY, e))?;
            return Ok(Json(res));
        }
    }
    let (item, items, seq) = engine::update_queued_prompt(&state, &id, &queue_id, req.prompt)
        .map_err(|e| err(StatusCode::NOT_FOUND, e))?;
    Ok(Json(json!({
        "ok": true,
        "agent_id": id,
        "item": item,
        "items": items,
        "count": items.len(),
        "seq": seq,
    })))
}

#[derive(Debug, Deserialize)]
pub struct HoldQueuedPromptBody {
    pub hold: bool,
}

/// `POST /api/v1/agents/{id}/queue/{queue_id}/hold` — Pause a queued prompt while it is edited
/// (renewing an existing hold), or release it.
pub async fn hold_queued_prompt(
    State(state): State<AppState>,
    Path((id, queue_id)): Path<(String, String)>,
    Json(req): Json<HoldQueuedPromptBody>,
) -> ApiResult<Value> {
    crate::net_security::validate_url_path_segment("agent_id", &id)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    crate::net_security::validate_url_path_segment("queue_id", &queue_id)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    let exists_locally = engine::list_queued_prompts(&id)
        .iter()
        .any(|q| q.id == queue_id);
    if !exists_locally {
        if let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(&state, &id).await {
            let res = crate::peer_federation::proxy_peer_post(
                &state,
                &peer,
                &format!("/api/v1/agents/{id}/queue/{queue_id}/hold"),
                Some(&json!({ "hold": req.hold })),
            )
            .await
            .map_err(|e| err(StatusCode::BAD_GATEWAY, e))?;
            return Ok(Json(res));
        }
    }
    let (item, items, seq) = engine::hold_queued_prompt(&state, &id, &queue_id, req.hold)
        .map_err(|e| err(StatusCode::NOT_FOUND, e))?;
    Ok(Json(json!({
        "ok": true,
        "agent_id": id,
        "item": item,
        "items": items,
        "count": items.len(),
        "seq": seq,
    })))
}

/// `POST /api/v1/agents/{id}/queue/{queue_id}/send_now` — Quick-send a queued prompt immediately
/// (interrupts the active turn if working, pops the item from the queue, and sends it now).
pub async fn send_queued_prompt_now(
    State(state): State<AppState>,
    Path((id, queue_id)): Path<(String, String)>,
) -> ApiResult<Value> {
    crate::net_security::validate_url_path_segment("agent_id", &id)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    crate::net_security::validate_url_path_segment("queue_id", &queue_id)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    // Check whether this queued item exists locally (e.g. a locally-held `waiting_for_infra`
    // prompt for a federated agent) BEFORE proxying to the remote peer.
    let exists_locally = engine::list_queued_prompts(&id)
        .iter()
        .any(|q| q.id == queue_id);
    if !exists_locally {
        if let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(&state, &id).await {
            // Sending now interrupts the agent's running turn first, which on a busy host can
            // take well past the usual 15 s; giving up early reported a failure for a message
            // the peer went on to deliver.
            let res = crate::peer_federation::proxy_peer_post_with_timeout(
                &state,
                &peer,
                &format!("/api/v1/agents/{id}/queue/{queue_id}/send_now"),
                None,
                std::time::Duration::from_secs(90),
            )
            .await
            .map_err(|e| err(StatusCode::BAD_GATEWAY, e))?;
            return Ok(Json(res));
        }
    }
    match engine::send_queued_prompt_now(&state, &id, &queue_id).await {
        Ok((item, remaining, seq)) => Ok(Json(json!({
            "ok": true,
            "agent_id": id,
            "sent_item": item,
            "items": remaining,
            "count": remaining.len(),
            "seq": seq,
        }))),
        Err(e) => {
            // Idempotent multi-PC handling: if another device already sent or removed this queued
            // item while the agent itself exists, return the current server queue instead of 404.
            if state.store.get_agent_session(&id).is_ok() {
                let remaining = engine::list_queued_prompts(&id);
                let seq = state.store.latest_seq().unwrap_or(0);
                return Ok(Json(json!({
                    "ok": true,
                    "agent_id": id,
                    "already_handled": true,
                    "items": remaining,
                    "count": remaining.len(),
                    "seq": seq,
                })));
            }
            Err(err(StatusCode::NOT_FOUND, e))
        }
    }
}

/// `DELETE /api/v1/agents/{id}/queue/{queue_id}` — Cancel/remove a queued prompt.
pub async fn delete_queued_prompt(
    State(state): State<AppState>,
    Path((id, queue_id)): Path<(String, String)>,
) -> ApiResult<Value> {
    crate::net_security::validate_url_path_segment("agent_id", &id)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    crate::net_security::validate_url_path_segment("queue_id", &queue_id)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    let exists_locally = engine::list_queued_prompts(&id)
        .iter()
        .any(|q| q.id == queue_id);
    if !exists_locally {
        if let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(&state, &id).await {
            let res = crate::peer_federation::proxy_peer_delete(
                &state,
                &peer,
                &format!("/api/v1/agents/{id}/queue/{queue_id}"),
            )
            .await
            .map_err(|e| err(StatusCode::BAD_GATEWAY, e))?;
            return Ok(Json(res));
        }
    }
    match engine::remove_queued_prompt(&state, &id, &queue_id) {
        Ok((remaining, seq)) => Ok(Json(json!({
            "ok": true,
            "agent_id": id,
            "items": remaining,
            "count": remaining.len(),
            "seq": seq,
        }))),
        Err(e) => {
            if state.store.get_agent_session(&id).is_ok() {
                let remaining = engine::list_queued_prompts(&id);
                let seq = state.store.latest_seq().unwrap_or(0);
                return Ok(Json(json!({
                    "ok": true,
                    "agent_id": id,
                    "already_handled": true,
                    "items": remaining,
                    "count": remaining.len(),
                    "seq": seq,
                })));
            }
            Err(err(StatusCode::NOT_FOUND, e))
        }
    }
}

/// `GET /api/v1/agents/{id}/goal` — Get the active `/goal` state attached to an agent session.
pub async fn get_agent_goal(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    if let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(&state, &id).await {
        let res = crate::peer_federation::proxy_peer_get(
            &state,
            &peer,
            &format!("/api/v1/agents/{id}/goal"),
        )
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, e))?;
        return Ok(Json(res));
    }
    let spec = state
        .store
        .get_agent_session(&id)
        .map_err(|e| err(StatusCode::NOT_FOUND, e.to_string()))?;
    Ok(Json(json!({
        "ok": true,
        "agent_id": id,
        "goal": spec.active_goal,
    })))
}

#[derive(Debug, Deserialize)]
pub struct SetAgentGoalBody {
    pub objective: String,
    #[serde(default)]
    pub criteria: Option<String>,
    #[serde(default)]
    pub max_iterations: Option<u32>,
}

/// `POST /api/v1/agents/{id}/goal` — Start or update an autonomous `/goal` continuation loop.
pub async fn set_agent_goal(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<SetAgentGoalBody>,
) -> ApiResult<Value> {
    if let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(&state, &id).await {
        let payload = json!({
            "objective": req.objective,
            "criteria": req.criteria,
            "max_iterations": req.max_iterations,
        });
        let res = crate::peer_federation::proxy_peer_post(
            &state,
            &peer,
            &format!("/api/v1/agents/{id}/goal"),
            Some(&payload),
        )
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, e))?;
        return Ok(Json(res));
    }
    let (goal, seq) =
        engine::set_agent_goal(&state, &id, req.objective, req.criteria, req.max_iterations)
            .await
            .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({
        "ok": true,
        "agent_id": id,
        "goal": goal,
        "seq": seq,
    })))
}

#[derive(Debug, Default, Deserialize)]
pub struct StopAgentGoalQuery {
    #[serde(default)]
    pub status: Option<AgentGoalStatus>,
}

/// `DELETE /api/v1/agents/{id}/goal` — Cancel, pause, or mark completed the active `/goal` loop.
pub async fn delete_agent_goal(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<StopAgentGoalQuery>,
) -> ApiResult<Value> {
    if let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(&state, &id).await {
        let res = crate::peer_federation::proxy_peer_delete(
            &state,
            &peer,
            &format!("/api/v1/agents/{id}/goal"),
        )
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, e))?;
        return Ok(Json(res));
    }
    let status = q.status.unwrap_or(AgentGoalStatus::Cancelled);
    let (goal, seq) = engine::stop_agent_goal(&state, &id, status)
        .map_err(|e| err(StatusCode::NOT_FOUND, e))?;
    Ok(Json(json!({
        "ok": true,
        "agent_id": id,
        "goal": goal,
        "seq": seq,
    })))
}

/// `GET /api/v1/agents/{id}/background` — Collect live background shells & subagents for an agent session.
pub async fn get_agent_background(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    if let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(&state, &id).await {
        let res = crate::peer_federation::proxy_peer_get(
            &state,
            &peer,
            &format!("/api/v1/agents/{id}/background"),
        )
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, e))?;
        // If remote peer confirms zero active background tasks, self-heal stale local mirror
        // stuck in `WaitingOnSubagents` so UI never shows phantom "waiting".
        let remote_active = res
            .get("active_count")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        if remote_active == 0 {
            if let Ok(mut spec) = state.store.get_agent_session(&id) {
                if spec.status == EntityStatus::WaitingOnSubagents {
                    spec.status = EntityStatus::Idle;
                    spec.updated_at = chrono::Utc::now();
                    let _ = state.store.upsert_agent_session(spec.clone());
                    let _ = state.store.update_entity_status(&id, EntityStatus::Idle);
                    let _ = state.store.append_event(
                        "agent.status_changed",
                        Some(id.clone()),
                        spec.project_id.clone(),
                        json!({
                            "status": EntityStatus::Idle,
                            "reconciled_from_peer_bg": true,
                            "background_activity": serde_json::Value::Null,
                        }),
                    );
                }
            }
        }
        return Ok(Json(res));
    }
    let activity = crate::tmux::collect_agent_background_activity(&state, &id).await;
    if let Ok(spec) = state.store.get_agent_session(&id) {
        if activity.active_count == 0 && spec.status == EntityStatus::WaitingOnSubagents {
            let _ = crate::engine::reconcile_working_status_from_tmux(&state, &spec).await;
        } else if activity.active_count > 0 && spec.status == EntityStatus::Idle {
            let _ = state
                .store
                .update_agent_session_status(&id, EntityStatus::WaitingOnSubagents);
            let _ = state
                .store
                .update_entity_status(&id, EntityStatus::WaitingOnSubagents);
            let _ = state.store.append_event(
                "agent.status_changed",
                Some(id.clone()),
                spec.project_id.clone(),
                json!({
                    "status": EntityStatus::WaitingOnSubagents,
                    "background_active_count": activity.active_count,
                }),
            );
            crate::engine::arm_bg_completion_watcher(state.clone(), id.clone());
        }
    }
    Ok(Json(serde_json::to_value(activity).unwrap_or(Value::Null)))
}

#[derive(Debug, Deserialize)]
pub struct AgentApprovalResponseBody {
    pub choice: String,
    #[serde(default)]
    pub always_allow: bool,
    #[serde(default)]
    pub tool_pattern: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub runtime: Option<String>,
    #[serde(default)]
    pub expected_prompt_text: Option<String>,
}

/// `POST /api/v1/agents/{id}/approval-response` — Deliver an interactive approval choice into an
/// agent's tmux pane, optionally saving a persistent always-allow `ToolAllowRule`.
/// Idempotent: if already answered on another PC, returns `delivered: false, already_resolved: true`
/// without typing keys into the pane or applying side effects.
pub async fn send_agent_approval_response(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<AgentApprovalResponseBody>,
) -> ApiResult<Value> {
    if let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(&state, &id).await {
        let payload = json!({
            "choice": req.choice,
            "always_allow": req.always_allow,
            "tool_pattern": req.tool_pattern,
            "scope": req.scope,
            "runtime": req.runtime,
            "expected_prompt_text": req.expected_prompt_text,
        });
        let res = crate::peer_federation::proxy_peer_post(
            &state,
            &peer,
            &format!("/api/v1/agents/{id}/approval-response"),
            Some(&payload),
        )
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, e))?;
        return Ok(Json(res));
    }

    let is_acp = state
        .store
        .get_agent_session(&id)
        .map(|s| s.transport == metrodeck_protocol::AgentTransport::Acp)
        .unwrap_or(false)
        || state.acp.has_pending_permission(&id).await;

    let delivered = if is_acp {
        state
            .acp
            .respond_permission(&state, &id, &req.choice, req.always_allow)
            .await
            .map_err(|e| err(StatusCode::BAD_REQUEST, e))?
    } else {
        crate::tmux::send_approval_response_to_tmux(
            &state,
            &id,
            &req.choice,
            req.expected_prompt_text.as_deref(),
        )
        .await
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?
    };

    let mut saved_rule: Option<ToolAllowRule> = None;
    if delivered && req.always_allow {
        if let Some(pattern) = req
            .tool_pattern
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let mut rules = state.store.list_tool_allow_rules().unwrap_or_default();
            let scope = req
                .scope
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .or_else(|| {
                    state
                        .store
                        .get_agent_session(&id)
                        .ok()
                        .and_then(|s| s.project_id)
                        .map(|pid| format!("project:{pid}"))
                })
                .unwrap_or_else(|| "global".to_string());
            let runtime = req
                .runtime
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .or_else(|| {
                    state
                        .store
                        .get_agent_session(&id)
                        .ok()
                        .map(|s| s.runtime.default_command().to_string())
                })
                .unwrap_or_else(|| "all".to_string());
            if !rules.iter().any(|r| {
                r.scope == scope && r.runtime == runtime && r.tool_pattern == pattern
            }) {
                let rule = ToolAllowRule {
                    id: format!("tar_{}", &crate::short_id::random_hex(12)),
                    scope,
                    runtime,
                    tool_pattern: pattern.to_string(),
                    created_at: Utc::now(),
                };
                rules.push(rule.clone());
                let _ = state.store.save_tool_allow_rules(&rules);
                crate::tmux::sync_tool_allow_rules_to_profiles(&state);
                crate::storage_sync::mark_storage_dirty("tool_permissions");
                saved_rule = Some(rule);
            }
        }
    }

    Ok(Json(json!({
        "ok": true,
        "agent_id": id,
        "choice": req.choice,
        "delivered": delivered,
        "already_resolved": !delivered,
        "transport": if is_acp { "acp" } else { "tmux" },
        "saved_rule": saved_rule,
    })))
}

#[derive(Debug, Deserialize)]
pub struct UploadAttachmentBody {
    #[serde(default)]
    pub filename: Option<String>,
    #[serde(default = "default_png_mime")]
    pub mime_type: String,
    pub data_base64: String,
}

fn default_png_mime() -> String {
    "image/png".into()
}

fn decode_base64_bytes(input: &str) -> Result<Vec<u8>, String> {
    let raw = input
        .trim()
        .split_once(";base64,")
        .map(|(_, b)| b)
        .unwrap_or_else(|| input.trim());

    let mut out = Vec::with_capacity((raw.len() * 3) / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;

    for b in raw.bytes() {
        if b.is_ascii_whitespace() || b == b'=' {
            continue;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return Err(format!("invalid base64 byte: {b}")),
        };
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Ok(out)
}

pub(crate) fn sanitize_path_segment(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim_matches('.')
        .to_string()
}

fn mime_for_ext(filename: &str) -> &'static str {
    let lower = filename.to_lowercase();
    if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else if lower.ends_with(".webp") {
        "image/webp"
    } else if lower.ends_with(".gif") {
        "image/gif"
    } else if lower.ends_with(".bmp") {
        "image/bmp"
    } else if lower.ends_with(".svg") {
        "image/svg+xml"
    } else {
        "image/png"
    }
}

pub fn uploads_root_dir(state: &AppState) -> std::path::PathBuf {
    let base = state
        .config
        .workspaces_dir
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| std::path::PathBuf::from("data"));
    let dir = base.join("uploads");
    if dir.is_absolute() {
        dir
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| std::path::PathBuf::from("."))
            .join(dir)
    }
}

/// Inspect image magic bytes for raster attachment uploads (TRM-R8-L1).
/// Rejects SVG, HTML, scripts, and mismatched/untrusted bytes before writing to disk.
fn detect_raster_image_ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("gif")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else if bytes.len() >= 2 && &bytes[0..2] == b"BM" {
        Some("bmp")
    } else {
        None
    }
}

fn validate_raster_attachment(
    bytes: &[u8],
    mime_type: &str,
    filename: Option<&str>,
) -> Result<&'static str, &'static str> {
    let lower_mime = mime_type.trim().to_ascii_lowercase();
    if lower_mime.contains("svg") || lower_mime.contains("html") || lower_mime.contains("javascript") {
        return Err("unsupported attachment MIME type; only raster PNG/JPEG/GIF/WebP/BMP images are permitted");
    }
    let detected = detect_raster_image_ext(bytes)
        .ok_or("attachment bytes do not match a valid PNG, JPEG, GIF, WebP, or BMP image header")?;

    // If the caller declared a specific raster MIME or filename extension, reject mismatched bytes.
    let declared_mime_ext = if lower_mime.contains("png") {
        Some("png")
    } else if lower_mime.contains("jpeg") || lower_mime.contains("jpg") {
        Some("jpg")
    } else if lower_mime.contains("gif") {
        Some("gif")
    } else if lower_mime.contains("webp") {
        Some("webp")
    } else if lower_mime.contains("bmp") {
        Some("bmp")
    } else {
        None
    };
    if let Some(expected) = declared_mime_ext {
        if expected != detected {
            return Err("attachment image bytes do not match declared MIME type");
        }
    }
    if let Some(name) = filename {
        let lower_name = name.trim().to_ascii_lowercase();
        if lower_name.ends_with(".svg") || lower_name.ends_with(".html") || lower_name.ends_with(".htm") {
            return Err("unsupported attachment filename extension; only raster images are permitted");
        }
    }
    Ok(detected)
}

/// `POST /api/v1/agents/{id}/attachments` — Save a pasted/dropped image to disk so both
/// Chat previews and live AGY/Claude/Codex CLI agents can inspect it directly.
/// When `{id}` lives on a federated peer machine (e.g. Homelab), forwards the upload directly
/// to that peer daemon so the screenshot lands inside the peer's own `uploads/` directory.
pub async fn upload_agent_attachment(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<LocalOnlyQuery>,
    Json(body): Json<UploadAttachmentBody>,
) -> ApiResult<Value> {
    let safe_agent = sanitize_path_segment(&id);
    if safe_agent.is_empty() || safe_agent != id {
        return Err(err(StatusCode::BAD_REQUEST, "invalid agent id"));
    }

    if !q.is_local_only() {
        if let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(&state, &id).await {
            let payload = json!({
                "filename": body.filename,
                "mime_type": body.mime_type,
                "data_base64": body.data_base64,
            });
            let res = crate::peer_federation::proxy_peer_post_with_timeout(
                &state,
                &peer,
                &format!("/api/v1/agents/{safe_agent}/attachments?local_only=true"),
                Some(&payload),
                std::time::Duration::from_secs(45),
            )
            .await
            .map_err(|e| err(StatusCode::BAD_GATEWAY, format!("failed forwarding attachment to peer '{}': {e}", peer.infra_name)))?;
            return Ok(Json(res));
        }
    }

    let bytes = decode_base64_bytes(&body.data_base64)
        .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid image data: {e}")))?;
    if bytes.is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "empty attachment payload"));
    }
    if bytes.len() > 20 * 1024 * 1024 {
        return Err(err(StatusCode::PAYLOAD_TOO_LARGE, "image exceeds 20 MB limit"));
    }

    // Security (TRM-R8-L1): Validate raster image magic bytes & reject untrusted/mismatched payloads.
    let ext = validate_raster_attachment(&bytes, &body.mime_type, body.filename.as_deref())
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    let short_id = &crate::short_id::random_hex(12);
    let ts = chrono::Utc::now().timestamp();
    let filename = format!("img-{ts}-{short_id}.{ext}");

    let uploads_root = uploads_root_dir(&state);
    let agent_dir = uploads_root.join(&safe_agent);

    // Security (TRM-R8-L1): Reject symlinks on `uploads_root` / `agent_dir` before creating or writing.
    for check_path in [&uploads_root, &agent_dir] {
        if let Ok(meta) = std::fs::symlink_metadata(check_path) {
            if meta.file_type().is_symlink() {
                return Err(err(
                    StatusCode::FORBIDDEN,
                    "symlinks are not permitted in attachments directory",
                ));
            }
        }
    }

    tokio::fs::create_dir_all(&agent_dir)
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("mkdir uploads: {e}")))?;

    for check_path in [&uploads_root, &agent_dir] {
        if let Ok(meta) = std::fs::symlink_metadata(check_path) {
            if meta.file_type().is_symlink() {
                return Err(err(
                    StatusCode::FORBIDDEN,
                    "symlinks are not permitted in attachments directory",
                ));
            }
        }
    }
    let canon_root = std::fs::canonicalize(&uploads_root)
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("canonicalize uploads root: {e}")))?;
    let canon_agent_dir = std::fs::canonicalize(&agent_dir)
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("canonicalize agent uploads dir: {e}")))?;
    if !canon_agent_dir.starts_with(&canon_root) {
        return Err(err(StatusCode::FORBIDDEN, "attachment directory escaped uploads root"));
    }

    let file_path = canon_agent_dir.join(&filename);
    if let Ok(meta) = std::fs::symlink_metadata(&file_path) {
        if meta.file_type().is_symlink() {
            return Err(err(StatusCode::FORBIDDEN, "symlinks are not permitted in attachments"));
        }
    }
    tokio::fs::write(&file_path, &bytes)
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("write image: {e}")))?;

    let abs_path = std::fs::canonicalize(&file_path).unwrap_or(file_path);
    let url = format!("/api/v1/attachments/{safe_agent}/{filename}");

    Ok(Json(json!({
        "ok": true,
        "agent_id": id,
        "filename": filename,
        "path": abs_path.to_string_lossy(),
        "url": url,
        "mime_type": mime_for_ext(&filename),
        "size_bytes": bytes.len(),
    })))
}

/// Validate a local path or Git remote URL against sensitive system, home, and daemon directories.
/// When `creds_dir` / `vault_dir` are provided, daemon credential and vault directories are also blocked.
pub(crate) fn validate_local_path_not_sensitive(
    raw: &str,
    creds_dir: Option<&std::path::Path>,
    vault_dir: Option<&std::path::Path>,
) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("workspace_seed contains invalid control characters".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("ext::") || lower.starts_with("fd::") || lower.starts_with("file://") {
        return Err("disallowed protocol in workspace_seed".into());
    }
    if lower.starts_with("https://")
        || lower.starts_with("http://")
        || lower.starts_with("ssh://")
        || lower.starts_with("git@")
        || lower.starts_with("git://")
    {
        crate::git::validate_git_remote_url(trimmed)?;
        return Ok(trimmed.to_string());
    }

    let expanded = if let Some(rest) = trimmed.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            std::path::PathBuf::from(home).join(rest)
        } else {
            std::path::PathBuf::from(trimmed)
        }
    } else if trimmed == "~" {
        if let Ok(home) = std::env::var("HOME") {
            std::path::PathBuf::from(home)
        } else {
            std::path::PathBuf::from(trimmed)
        }
    } else {
        let p = std::path::PathBuf::from(trimmed);
        if p.is_relative() {
            std::env::current_dir()
                .map(|cwd| cwd.join(&p))
                .unwrap_or(p)
        } else {
            p
        }
    };

    if expanded
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("workspace_seed cannot contain '..' path traversal components".into());
    }

    let resolved = if expanded.exists() {
        std::fs::canonicalize(&expanded)
            .map_err(|e| format!("invalid workspace_seed path: {e}"))?
    } else {
        // Canonicalize the deepest existing ancestor so symlinks like `/tmp/link_to_etc/foo`
        // cannot bypass sensitive-directory prefix checks before creation.
        let mut missing = Vec::new();
        let mut cur = expanded.as_path();
        let mut base_opt = None;
        while let Some(parent) = cur.parent() {
            if let Some(name) = cur.file_name() {
                missing.push(name.to_os_string());
            }
            if parent.exists() {
                if let Ok(mut base) = std::fs::canonicalize(parent) {
                    for seg in missing.into_iter().rev() {
                        base.push(seg);
                    }
                    base_opt = Some(base);
                }
                break;
            }
            cur = parent;
        }
        base_opt.unwrap_or(expanded)
    };

    let blocked_exact_or_prefix = [
        "/etc",
        "/proc",
        "/sys",
        "/dev",
        "/boot",
        "/root",
        "/run",
        "/var/run",
        "/sbin",
        "/bin",
        "/usr",
        "/lib",
        "/lib64",
    ];
    if resolved == std::path::Path::new("/") {
        return Err("workspace_seed cannot point to filesystem root '/'".into());
    }
    for prefix in blocked_exact_or_prefix {
        let bp = std::path::Path::new(prefix);
        if resolved == bp || resolved.starts_with(bp) {
            return Err(format!(
                "workspace_seed cannot target sensitive system directory '{prefix}'"
            ));
        }
    }

    if let Ok(home) = std::env::var("HOME") {
        let home_path =
            std::fs::canonicalize(&home).unwrap_or_else(|_| std::path::PathBuf::from(&home));
        for sensitive in [
            ".ssh",
            ".aws",
            ".gnupg",
            ".kube",
            ".docker",
            ".azure",
            ".config/gcloud",
        ] {
            let sp = home_path.join(sensitive);
            // Reject BOTH descendants of sensitive dirs AND ancestors that wrap them (e.g. `~` or `/home`).
            if resolved == sp || resolved.starts_with(&sp) || sp.starts_with(&resolved) {
                return Err(format!(
                    "workspace_seed cannot target or enclose sensitive user directory '~/{sensitive}'"
                ));
            }
        }
    }

    let normalize_sensitive = |p: &std::path::Path| -> std::path::PathBuf {
        let abs = if p.is_relative() {
            std::env::current_dir()
                .map(|cwd| cwd.join(p))
                .unwrap_or_else(|_| p.to_path_buf())
        } else {
            p.to_path_buf()
        };
        std::fs::canonicalize(&abs).unwrap_or(abs)
    };

    if let Some(cd) = creds_dir {
        let creds_canon = normalize_sensitive(cd);
        if resolved == creds_canon
            || resolved.starts_with(&creds_canon)
            || creds_canon.starts_with(&resolved)
        {
            return Err(
                "workspace_seed cannot target or enclose the daemon credentials directory".into(),
            );
        }
    }
    if let Some(vd) = vault_dir {
        let vault_canon = normalize_sensitive(vd);
        if resolved == vault_canon
            || resolved.starts_with(&vault_canon)
            || vault_canon.starts_with(&resolved)
        {
            return Err("workspace_seed cannot target or enclose the daemon vault directory".into());
        }
    }

    Ok(trimmed.to_string())
}

pub(crate) fn validate_workspace_seed(state: &AppState, raw: &str) -> Result<String, String> {
    let vault_dir = crate::infra_registry::vault_root_dir(state);
    let validated = validate_local_path_not_sensitive(
        raw,
        Some(state.integrations.credentials_dir()),
        Some(&vault_dir),
    )?;
    // Also ensure the path does not target or enclose the daemon's SQLite DB path.
    let trimmed = validated.trim();
    if !trimmed.is_empty()
        && !trimmed.starts_with("http://")
        && !trimmed.starts_with("https://")
        && !trimmed.starts_with("ssh://")
        && !trimmed.starts_with("git@")
    {
        let db_abs = if state.config.db_path.is_relative() {
            std::env::current_dir()
                .map(|cwd| cwd.join(&state.config.db_path))
                .unwrap_or_else(|_| state.config.db_path.clone())
        } else {
            state.config.db_path.clone()
        };
        let db_canon = std::fs::canonicalize(&db_abs).unwrap_or(db_abs);
        let candidate = if let Some(rest) = trimmed.strip_prefix("~/") {
            std::env::var("HOME")
                .map(|h| std::path::PathBuf::from(h).join(rest))
                .unwrap_or_else(|_| std::path::PathBuf::from(trimmed))
        } else {
            let p = std::path::PathBuf::from(trimmed);
            if p.is_relative() {
                std::env::current_dir()
                    .map(|cwd| cwd.join(&p))
                    .unwrap_or(p)
            } else {
                p
            }
        };
        let cand_canon = std::fs::canonicalize(&candidate).unwrap_or(candidate);
        if cand_canon == db_canon
            || cand_canon.starts_with(&db_canon)
            || db_canon.starts_with(&cand_canon)
        {
            return Err("workspace_seed cannot target or enclose the daemon database path".into());
        }
    }
    Ok(validated)
}

fn build_attachment_response(
    mime: &'static str,
    filename: &str,
    bytes: Vec<u8>,
) -> axum::response::Response {
    use axum::http::{header, HeaderValue};
    use axum::response::IntoResponse;

    if mime == "image/svg+xml" {
        let safe_name: String = filename
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            .collect();
        let disp_name = if safe_name.is_empty() {
            "attachment.svg"
        } else {
            safe_name.as_str()
        };
        let disp_val = HeaderValue::from_str(&format!("attachment; filename=\"{disp_name}\""))
            .unwrap_or_else(|_| HeaderValue::from_static("attachment"));
        return (
            [
                (header::CONTENT_TYPE, HeaderValue::from_static(mime)),
                (header::CONTENT_DISPOSITION, disp_val),
                (
                    header::CONTENT_SECURITY_POLICY,
                    HeaderValue::from_static("sandbox"),
                ),
                (
                    header::X_CONTENT_TYPE_OPTIONS,
                    HeaderValue::from_static("nosniff"),
                ),
                (
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("private, max-age=86400"),
                ),
            ],
            bytes,
        )
            .into_response();
    }

    (
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(mime)),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=86400"),
            ),
        ],
        bytes,
    )
        .into_response()
}

/// `GET /api/v1/attachments/{agent_id}/{filename}` — Serve a previously uploaded image preview.
pub async fn get_agent_attachment(
    State(state): State<AppState>,
    Path((agent_id, filename)): Path<(String, String)>,
    Query(q): Query<LocalOnlyQuery>,
) -> Result<axum::response::Response, (StatusCode, Json<Value>)> {
    let safe_agent = sanitize_path_segment(&agent_id);
    let safe_file = sanitize_path_segment(&filename);
    if safe_agent.is_empty()
        || safe_file.is_empty()
        || safe_agent != agent_id
        || safe_file != filename
        || filename.contains("..")
    {
        return Err(err(StatusCode::BAD_REQUEST, "invalid attachment path"));
    }

    let uploads_root = uploads_root_dir(&state);
    let agent_dir = uploads_root.join(&safe_agent);
    let path = agent_dir.join(&safe_file);

    if !q.is_local_only() && !path.is_file() {
        if let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(&state, &agent_id).await {
            let (bytes, content_type) = crate::peer_federation::proxy_peer_get_bytes(
                &state,
                &peer,
                &format!("/api/v1/attachments/{safe_agent}/{safe_file}?local_only=true"),
                25 * 1024 * 1024,
            )
            .await
            .map_err(|e| err(StatusCode::BAD_GATEWAY, e))?;
            let mime = match content_type
                .as_deref()
                .and_then(|ct| ct.split(';').next())
                .map(str::trim)
            {
                Some("image/png") => "image/png",
                Some("image/jpeg") => "image/jpeg",
                Some("image/webp") => "image/webp",
                Some("image/gif") => "image/gif",
                Some("image/bmp") => "image/bmp",
                Some("image/svg+xml") => "image/svg+xml",
                _ => mime_for_ext(&safe_file),
            };
            return Ok(build_attachment_response(mime, &safe_file, bytes));
        }
    }

    // Security (SRV-R3-H7): Reject symlinks at any segment and verify canonical containment
    // inside `uploads_root_dir` before reading.
    for check_path in [&uploads_root, &agent_dir, &path] {
        if let Ok(meta) = std::fs::symlink_metadata(check_path) {
            if meta.file_type().is_symlink() {
                return Err(err(StatusCode::FORBIDDEN, "symlinks are not permitted in attachments"));
            }
        }
    }
    let canon_root = std::fs::canonicalize(&uploads_root)
        .map_err(|_| err(StatusCode::NOT_FOUND, "attachment not found"))?;
    let canon_path = std::fs::canonicalize(&path)
        .map_err(|_| err(StatusCode::NOT_FOUND, "attachment not found"))?;
    if !canon_path.starts_with(&canon_root) || !canon_path.is_file() {
        return Err(err(StatusCode::FORBIDDEN, "attachment path escaped uploads root"));
    }

    let bytes = tokio::fs::read(&canon_path)
        .await
        .map_err(|_| err(StatusCode::NOT_FOUND, "attachment not found"))?;

    let mime = mime_for_ext(&safe_file);
    Ok(build_attachment_response(mime, &safe_file, bytes))
}

#[derive(Debug, Deserialize)]
pub struct MediaFileQuery {
    pub path: String,
    #[serde(default)]
    pub local_only: bool,
}

/// `GET /api/v1/agents/{id}/media?path=...` — Safely serve image files attached natively by
/// AGY (`.user_uploaded/uploaded_media_*`) or uploaded into `data/uploads/{id}/` for Chat previews.
pub async fn get_agent_media(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<MediaFileQuery>,
) -> Result<axum::response::Response, (StatusCode, Json<Value>)> {
    let safe_id = sanitize_path_segment(&id);
    if safe_id.is_empty() || safe_id != id || id.contains("..") {
        return Err(err(StatusCode::BAD_REQUEST, "invalid agent id"));
    }

    if !q.local_only {
        if let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(&state, &id).await {
            let encoded_path: String = q
                .path
                .trim()
                .bytes()
                .flat_map(|b| match b {
                    b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                        vec![b as char]
                    }
                    other => format!("%{other:02X}").chars().collect(),
                })
                .collect();
            let (bytes, content_type) = crate::peer_federation::proxy_peer_get_bytes(
                &state,
                &peer,
                &format!("/api/v1/agents/{safe_id}/media?path={encoded_path}&local_only=true"),
                16 * 1024 * 1024,
            )
            .await
            .map_err(|e| err(StatusCode::BAD_GATEWAY, e))?;
            let fname = std::path::Path::new(q.path.trim())
                .file_name()
                .and_then(|s| s.to_str())
                .map(sanitize_path_segment)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "media.png".to_string());
            let mime = match content_type
                .as_deref()
                .and_then(|ct| ct.split(';').next())
                .map(str::trim)
            {
                Some("image/png") => "image/png",
                Some("image/jpeg") => "image/jpeg",
                Some("image/webp") => "image/webp",
                Some("image/gif") => "image/gif",
                _ => mime_for_ext(&fname),
            };
            return Ok(build_attachment_response(mime, &fname, bytes));
        }
    }

    let requested = std::path::PathBuf::from(q.path.trim());
    if requested
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(err(StatusCode::FORBIDDEN, "path traversal is not permitted"));
    }
    if let Ok(meta) = std::fs::symlink_metadata(&requested) {
        if meta.file_type().is_symlink() {
            return Err(err(StatusCode::FORBIDDEN, "symlinks are not permitted in media paths"));
        }
    }

    let canonical = std::fs::canonicalize(&requested)
        .map_err(|_| err(StatusCode::NOT_FOUND, "media file not found"))?;
    if !canonical.is_file() {
        return Err(err(StatusCode::NOT_FOUND, "media file not found"));
    }

    let uploads_canon = std::fs::canonicalize(uploads_root_dir(&state))
        .unwrap_or_else(|_| uploads_root_dir(&state));
    let agent_uploads_canon = uploads_canon.join(&safe_id);
    let creds_canon = std::fs::canonicalize(state.integrations.credentials_dir())
        .unwrap_or_else(|_| state.integrations.credentials_dir().to_path_buf());

    // Security (SRV-R4-M2): Scope uploads strictly to `{id}`'s upload directory and require
    // `.user_uploaded` as an actual ancestor directory component (never a substring match).
    let in_uploads = canonical.starts_with(&agent_uploads_canon);
    let in_agy_uploaded = canonical
        .strip_prefix(&creds_canon)
        .ok()
        .and_then(|rel| rel.parent())
        .is_some_and(|parent| {
            parent
                .components()
                .any(|c| matches!(c, std::path::Component::Normal(os) if os == ".user_uploaded"))
        });

    if !in_uploads && !in_agy_uploaded {
        return Err(err(StatusCode::FORBIDDEN, "media path outside allowed attachment directories"));
    }

    // Security (SRV-R5-L1): Enforce allowed raster image extension, 15 MiB size cap, and
    // magic-byte signature verification (matching `acp::validate_and_read_attached_image`).
    let ext = canonical
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let mime: &'static str = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => {
            return Err(err(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "only png, jpg, jpeg, gif, and webp media files are permitted",
            ));
        }
    };

    let meta = tokio::fs::metadata(&canonical)
        .await
        .map_err(|_| err(StatusCode::NOT_FOUND, "failed to stat media file"))?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(err(StatusCode::BAD_REQUEST, "media file is empty"));
    }
    if meta.len() > crate::acp::MAX_ATTACHED_IMAGE_BYTES {
        return Err(err(
            StatusCode::PAYLOAD_TOO_LARGE,
            "media file exceeds 15 MiB limit",
        ));
    }

    use tokio::io::AsyncReadExt as _;
    let file = tokio::fs::File::open(&canonical)
        .await
        .map_err(|_| err(StatusCode::NOT_FOUND, "failed to read media file"))?;
    let mut bytes = Vec::with_capacity(meta.len().min(crate::acp::MAX_ATTACHED_IMAGE_BYTES) as usize);
    file.take(crate::acp::MAX_ATTACHED_IMAGE_BYTES + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| err(StatusCode::NOT_FOUND, "failed to read media file"))?;
    if bytes.is_empty() || (bytes.len() as u64) > crate::acp::MAX_ATTACHED_IMAGE_BYTES {
        return Err(err(
            StatusCode::PAYLOAD_TOO_LARGE,
            "media file exceeds 15 MiB limit",
        ));
    }
    if !crate::acp::image_magic_matches_ext(&ext, &bytes) {
        return Err(err(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "media file content does not match allowed image signature",
        ));
    }

    let fname = canonical
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("image.png");
    Ok(build_attachment_response(mime, fname, bytes))
}

/// `POST /api/v1/agents/{id}/interrupt` — Gracefully interrupt an in-flight agent turn
/// (`Escape` for AGY/Claude, `Ctrl+C` for Codex/custom) without killing the session.
pub async fn interrupt_agent(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    if let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(&state, &id).await {
        let res = crate::peer_federation::proxy_peer_post(
            &state,
            &peer,
            &format!("/api/v1/agents/{id}/interrupt"),
            None,
        )
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, e))?;
        return Ok(Json(res));
    }
    let dispatch_lock = engine::agent_prompt_dispatch_lock(&id);
    let _dispatch_guard = dispatch_lock.lock().await;

    let mut spec = state
        .store
        .get_agent_session(&id)
        .map_err(|e| err(StatusCode::NOT_FOUND, e.to_string()))?;

    engine::cancel_watcher(&id);
    engine::clear_acp_inflight_checkpoint(&state, &id);
    let sent_to_transport = if spec.transport == metrodeck_protocol::AgentTransport::Acp {
        state.acp.cancel_turn(&state, &id).await.unwrap_or(false)
    } else {
        crate::tmux::interrupt_tmux_session(&state, &id)
            .await
            .unwrap_or(false)
    };

    spec.status = metrodeck_protocol::EntityStatus::Idle;
    spec.updated_at = chrono::Utc::now();
    let _ = state.store.upsert_agent_session(spec.clone());
    let _ = state
        .store
        .update_entity_status(&id, metrodeck_protocol::EntityStatus::Idle);

    let ev = state
        .store
        .append_event(
            "agent.status_changed",
            Some(id.clone()),
            spec.project_id,
            json!({
                "agent_id": id,
                "status": metrodeck_protocol::EntityStatus::Idle,
                "interrupted": true,
            }),
        )
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(json!({
        "ok": true,
        "agent_id": id,
        "interrupted": true,
        "sent_to_tmux": sent_to_transport,
        "transport": spec.transport.as_str(),
        "seq": ev.seq,
    })))
}

#[derive(Debug, Deserialize)]
pub struct SetAgentTransportBody {
    pub transport: metrodeck_protocol::AgentTransport,
}

/// `POST /api/v1/agents/{id}/transport` — Hand off an agent session cleanly between
/// `acp` (`agy acp --stdio`) and `tmux` (`agy --resume <conversation_id>`), preserving
/// the shared conversation ID on disk.
pub async fn set_agent_transport(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<SetAgentTransportBody>,
) -> ApiResult<Value> {
    if let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(&state, &id).await {
        let payload = json!({ "transport": req.transport });
        let res = crate::peer_federation::proxy_peer_post(
            &state,
            &peer,
            &format!("/api/v1/agents/{id}/transport"),
            Some(&payload),
        )
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, e))?;
        return Ok(Json(res));
    }

    let mut spec = state
        .store
        .get_agent_session(&id)
        .map_err(|e| err(StatusCode::NOT_FOUND, e.to_string()))?;

    if req.transport == metrodeck_protocol::AgentTransport::Acp
        && !crate::acp::AcpManager::supports_runtime(&spec.runtime)
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!(
                "ACP mode is currently supported for AGY sessions (this session uses `{}`)",
                spec.runtime.default_command()
            ),
        ));
    }

    if spec.transport != req.transport {
        engine::cancel_watcher(&id);
        match req.transport {
            metrodeck_protocol::AgentTransport::Acp => {
                // Capture canonical AGY conversation_id before parking tmux so ACP resumes seamlessly.
                if spec.conversation_id.is_none() {
                    if let Ok((_, env_map)) = state
                        .integrations
                        .resolve_local_exec_env(&spec.runtime, spec.integration_id.as_deref())
                    {
                        if let Some(cid) =
                            crate::transcript::discover_conversation_id_for_agent(&state, &spec, &env_map)
                        {
                            spec.conversation_id = Some(cid);
                        }
                    }
                }
                let sess_name =
                    crate::tmux::tmux_session_name(&id, spec.clawtree_session.as_deref());
                let _ = crate::tmux::kill_session_for(
                    &sess_name,
                    spec.execution_target,
                    spec.execution_distro.as_deref(),
                )
                .await;
            }
            metrodeck_protocol::AgentTransport::Tmux => {
                engine::clear_acp_inflight_checkpoint(&state, &id);
                state.acp.close_session(&id).await;
            }
        }
        spec.transport = req.transport;
        spec.status = metrodeck_protocol::EntityStatus::Idle;
        spec.updated_at = chrono::Utc::now();
        state
            .store
            .upsert_agent_session(spec.clone())
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let _ = state
            .store
            .update_entity_status(&id, metrodeck_protocol::EntityStatus::Idle);
    }

    let ev = state
        .store
        .append_event(
            "agent.transport_updated",
            Some(id.clone()),
            spec.project_id.clone(),
            json!({
                "agent_id": id,
                "transport": spec.transport,
                "conversation_id": spec.conversation_id,
            }),
        )
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(json!({
        "ok": true,
        "agent": spec,
        "seq": ev.seq,
    })))
}

pub async fn set_agent_integration(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<SetAgentIntegrationRequest>,
) -> ApiResult<Value> {
    if let Some(peer) = crate::peer_federation::resolve_remote_agent_peer(&state, &id).await {
        let payload = serde_json::to_value(&req).unwrap_or_else(|_| json!({}));
        let res = crate::peer_federation::proxy_peer_patch(
            &state,
            &peer,
            &format!("/api/v1/agents/{id}/integration"),
            Some(&payload),
        )
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, e))?;
        return Ok(Json(res));
    }
    let (agent, seq) = engine::set_agent_integration(&state, &id, req)
        .await
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "ok": true, "agent": agent, "seq": seq })))
}

// -----------------------------------------------------------------------------
// Approvals & Notifications
// -----------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct ApprovalFilter {
    #[serde(default)]
    pub pending_only: bool,
    #[serde(default)]
    pub local_only: bool,
}

pub async fn list_approvals(
    State(state): State<AppState>,
    Query(q): Query<ApprovalFilter>,
) -> ApiResult<Value> {
    let mut items = state
        .store
        .list_approvals(q.pending_only)
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if !q.local_only {
        let mut seen: std::collections::HashSet<String> =
            items.iter().map(|a| a.id.clone()).collect();
        for remote in crate::peer_federation::fetch_federated_approvals(&state, q.pending_only).await
        {
            if seen.insert(remote.id.clone()) {
                items.push(remote);
            }
        }
        items.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    }
    Ok(Json(json!({ "approvals": items })))
}

pub async fn decide_approval(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<DecideApprovalRequest>,
) -> ApiResult<Value> {
    let (item, seq) = engine::decide_approval(&state, &id, req)
        .await
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "approval": item, "seq": seq })))
}

pub async fn list_notifications(State(state): State<AppState>) -> ApiResult<Value> {
    let items = state
        .store
        .list_notifications(false)
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "notifications": items })))
}

// -----------------------------------------------------------------------------
// Infra & UPS Monitoring
// -----------------------------------------------------------------------------

pub async fn list_infra(State(state): State<AppState>) -> ApiResult<Value> {
    let nodes = state
        .store
        .list_infra_snapshots()
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "nodes": nodes })))
}

pub async fn ingest_infra(
    State(state): State<AppState>,
    Json(ingest): Json<InfraTelemetryIngest>,
) -> ApiResult<Value> {
    let (snapshot, seq) = state
        .store
        .ingest_infra(ingest)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(json!({ "snapshot": snapshot, "seq": seq })))
}

// -----------------------------------------------------------------------------
// Tools (-tools) & Permissions
// -----------------------------------------------------------------------------

pub async fn list_tools(State(state): State<AppState>) -> ApiResult<Value> {
    let target = crate::compat::DaemonCompatProfile::current();
    let tools: Vec<ToolDefinition> = state
        .store
        .list_tools()
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .into_iter()
        .map(|mut t| {
            t.compatibility = crate::compat::effective_tool_compatibility(&t);
            t.compatibility_report = Some(crate::compat::evaluate_tool_compatibility(&t, &target));
            t
        })
        .collect();
    Ok(Json(json!({
        "tools": tools,
        "daemon_supported_apis": crate::compat::daemon_supported_apis(),
    })))
}

pub async fn register_tool(
    State(state): State<AppState>,
    Json(mut tool): Json<ToolDefinition>,
) -> ApiResult<Value> {
    let target = crate::compat::DaemonCompatProfile::current();
    tool.compatibility = crate::compat::effective_tool_compatibility(&tool);
    let report = crate::compat::evaluate_tool_compatibility(&tool, &target);
    if !report.compatible {
        tool.enabled = false;
        tool.auto_disabled_reason = Some(report.reasons.join("; "));
    } else {
        tool.auto_disabled_reason = None;
    }
    tool.compatibility_report = Some(report);
    let saved = state
        .tools
        .register_tool(tool)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(json!({ "tool": saved })))
}

pub async fn invoke_tool(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(mut req): Json<ToolInvokeRequest>,
) -> ApiResult<Value> {
    req.tool_name = name;
    match state.tools.invoke(req).await {
        Ok(resp) => Ok(Json(serde_json::to_value(resp).unwrap_or(Value::Null))),
        Err(metrodeck_tools_bridge::ToolBridgeError::PolicyDenied(msg)) => {
            Err(err(StatusCode::FORBIDDEN, msg))
        }
        Err(e) => Err(err(StatusCode::BAD_REQUEST, e.to_string())),
    }
}

pub async fn list_permissions(State(state): State<AppState>) -> ApiResult<Value> {
    let rules = state
        .store
        .list_permission_rules()
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "rules": rules })))
}

pub async fn upsert_permission(
    State(state): State<AppState>,
    Json(rule): Json<PermissionRule>,
) -> ApiResult<Value> {
    let saved = state
        .store
        .upsert_permission_rule(rule)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(json!({ "rule": saved })))
}

pub async fn delete_tool(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> ApiResult<Value> {
    let seq = state
        .store
        .delete_tool(&name)
        .map_err(|e| err(StatusCode::NOT_FOUND, e.to_string()))?;
    Ok(Json(json!({ "ok": true, "deleted": name, "seq": seq })))
}

#[derive(Debug, Deserialize)]
pub struct ExtendPermissionBody {
    /// Additional seconds to extend the rule's expiration by (clamped 300..=86400, default 7200).
    #[serde(default = "default_extend_permission_secs")]
    pub extend_secs: u64,
}

fn default_extend_permission_secs() -> u64 {
    7200
}

/// `POST /api/v1/permissions/{id}/extend` — 1-tap extension of an active time-bounded permission rule
/// (e.g. Operator Fleet `isolated_build` grant) without recreating the rule.
pub async fn extend_permission(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<ExtendPermissionBody>,
) -> ApiResult<Value> {
    let rules = state
        .store
        .list_permission_rules()
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut rule = rules
        .into_iter()
        .find(|r| r.id == id)
        .ok_or_else(|| err(StatusCode::NOT_FOUND, format!("permission rule '{id}' not found")))?;

    let extend_secs = body.extend_secs.clamp(300, 86_400);
    let now = chrono::Utc::now();
    let base = rule.expires_at.filter(|exp| *exp > now).unwrap_or(now);
    let max_horizon = now + chrono::Duration::days(7);
    let new_expiry = (base + chrono::Duration::seconds(extend_secs as i64)).min(max_horizon);
    rule.expires_at = Some(new_expiry);

    let saved = state
        .store
        .upsert_permission_rule(rule)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
    let _ = state.store.append_event(
        "permission.extended",
        None,
        None,
        json!({
            "rule_id": saved.id,
            "capability": saved.capability,
            "extend_secs": extend_secs,
            "expires_at": saved.expires_at,
        }),
    );
    Ok(Json(json!({ "ok": true, "rule": saved })))
}

pub async fn delete_permission(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let existing_rule = state
        .store
        .list_permission_rules()
        .ok()
        .and_then(|rules| rules.into_iter().find(|r| r.id == id));
    let seq = state
        .store
        .delete_permission_rule(&id)
        .map_err(|e| err(StatusCode::NOT_FOUND, e.to_string()))?;
    if let Some(rule) = existing_rule {
        crate::compute::notify_remote_delegated_grant_revoked(&state, &rule).await;
    }
    Ok(Json(json!({ "ok": true, "deleted": id, "seq": seq })))
}

/// `GET /api/v1/tool-permissions` — List persistent always-allow tool rules synced into agent profiles.
pub async fn list_tool_permissions(State(state): State<AppState>) -> ApiResult<Value> {
    let rules = state
        .store
        .list_tool_allow_rules()
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "ok": true, "rules": rules })))
}

#[derive(Debug, Deserialize)]
pub struct CreateToolPermissionBody {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub runtime: Option<String>,
    pub tool_pattern: String,
}

/// `POST /api/v1/tool-permissions` — Add or update a persistent always-allow tool rule & sync to profiles.
pub async fn create_tool_permission(
    State(state): State<AppState>,
    Json(req): Json<CreateToolPermissionBody>,
) -> ApiResult<Value> {
    let pattern = req.tool_pattern.trim().to_string();
    if pattern.is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "tool_pattern is required"));
    }
    let scope = req
        .scope
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("global")
        .to_string();
    let runtime = req
        .runtime
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("all")
        .to_string();

    let mut rules = state
        .store
        .list_tool_allow_rules()
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let rule = if let Some(existing) = rules
        .iter_mut()
        .find(|r| r.scope == scope && r.runtime == runtime && r.tool_pattern == pattern)
    {
        existing.clone()
    } else {
        let new_rule = ToolAllowRule {
            id: req
                .id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .unwrap_or_else(|| {
                    format!("tar_{}", &crate::short_id::random_hex(12))
                }),
            scope,
            runtime,
            tool_pattern: pattern,
            created_at: Utc::now(),
        };
        rules.retain(|r| r.id != new_rule.id);
        rules.push(new_rule.clone());
        state
            .store
            .save_tool_allow_rules(&rules)
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        crate::tmux::sync_tool_allow_rules_to_profiles(&state);
        crate::storage_sync::mark_storage_dirty("tool_permissions");
        new_rule
    };

    Ok(Json(json!({ "ok": true, "rule": rule, "rules": rules })))
}

/// `DELETE /api/v1/tool-permissions/{id}` — Remove a persistent always-allow tool rule & re-sync profiles.
pub async fn delete_tool_permission(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let mut rules = state
        .store
        .list_tool_allow_rules()
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let before = rules.len();
    rules.retain(|r| r.id != id);
    if rules.len() == before {
        return Err(err(
            StatusCode::NOT_FOUND,
            format!("tool permission rule '{id}' not found"),
        ));
    }
    state
        .store
        .save_tool_allow_rules(&rules)
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    crate::tmux::sync_tool_allow_rules_to_profiles(&state);
    crate::storage_sync::mark_storage_dirty("tool_permissions");
    Ok(Json(json!({ "ok": true, "deleted": id, "rules": rules })))
}

// -----------------------------------------------------------------------------
// Clawtree Alternative View
// -----------------------------------------------------------------------------

pub async fn clawtree_sessions(
    State(state): State<AppState>,
    Query(q): Query<FederationQuery>,
) -> ApiResult<Value> {
    let mut sessions = state.clawtree.list_sessions().await;
    if !q.local_only.unwrap_or(false) {
        let mut seen: std::collections::HashSet<String> = sessions
            .iter()
            .filter_map(|s| s.entity_id.clone())
            .collect();
        for remote in crate::peer_federation::fetch_federated_clawtree_sessions(&state).await {
            let is_new = remote
                .entity_id
                .as_ref()
                .map(|eid| seen.insert(eid.clone()))
                .unwrap_or(true);
            if is_new {
                sessions.push(remote);
            }
        }
    }
    Ok(Json(json!({ "sessions": sessions })))
}

pub async fn clawtree_send(
    State(state): State<AppState>,
    Json(req): Json<ClawtreeSendRequest>,
) -> ApiResult<Value> {
    let resp = state.clawtree.send_message(req).await;
    Ok(Json(serde_json::to_value(resp).unwrap_or(Value::Null)))
}

// -----------------------------------------------------------------------------
// AI Provider Integrations (Isolated Login & Credentials: Anthropic, Gemini/AGY, OpenAI)
// -----------------------------------------------------------------------------

#[derive(Debug, Deserialize, Default)]
pub struct LocalOnlyQuery {
    #[serde(default)]
    pub local_only: Option<String>,
}

impl LocalOnlyQuery {
    fn is_local_only(&self) -> bool {
        matches!(
            self.local_only
                .as_deref()
                .map(str::trim)
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("1" | "true" | "yes")
        )
    }
}

pub async fn list_integrations(
    State(state): State<AppState>,
    Query(q): Query<LocalOnlyQuery>,
) -> ApiResult<Value> {
    let mut items = state
        .integrations
        .list()
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let active_logins: Vec<_> = items
        .iter()
        .filter_map(|i| state.integrations.get_login_session(&i.id))
        .collect();
    let peer_integrations = if q.is_local_only() {
        Vec::new()
    } else {
        crate::peer_federation::federated_list_integrations(&state).await
    };
    // On a client-only core (e.g. mobile/thin client), surface connected remote-node integrations
    // directly whenever no local integrations are connected (SQLite seeds disconnected provider
    // stubs by default, so checking `items.is_empty()` alone would never trigger).
    let has_local_connected = items
        .iter()
        .any(|i| i.status == metrodeck_protocol::IntegrationStatus::Connected);
    if state.config.client_only && !has_local_connected && !peer_integrations.is_empty() {
        let mut promoted: Vec<metrodeck_protocol::ProviderIntegration> = Vec::new();
        for peer_block in &peer_integrations {
            let infra_id = peer_block
                .get("infra_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let infra_name = peer_block
                .get("infra_name")
                .and_then(Value::as_str)
                .unwrap_or(infra_id);
            if let Some(arr) = peer_block.get("integrations").and_then(Value::as_array) {
                for raw in arr {
                    if let Ok(mut intg) =
                        serde_json::from_value::<metrodeck_protocol::ProviderIntegration>(
                            raw.clone(),
                        )
                    {
                        if intg.status == metrodeck_protocol::IntegrationStatus::Connected {
                            intg.metadata
                                .insert("infra_id".into(), infra_id.to_string());
                            intg.metadata
                                .insert("infra_name".into(), infra_name.to_string());
                            intg.metadata.insert("read_only_peer".into(), "true".into());
                            promoted.push(intg);
                        }
                    }
                }
            }
        }
        if !promoted.is_empty() {
            // Replace disconnected local stubs whose provider is now backed by a connected peer.
            items.retain(|local| {
                local.status == metrodeck_protocol::IntegrationStatus::Connected
                    || !promoted.iter().any(|p| p.provider == local.provider)
            });
            items.extend(promoted);
        }
    }
    Ok(Json(json!({
        "integrations": items,
        "peer_integrations": peer_integrations,
        "active_logins": active_logins,
        "isolated_from_host_user": true,
        "client_only": state.config.client_only,
    })))
}

pub async fn get_integration(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let item = state
        .integrations
        .get(&id)
        .map_err(|e| err(StatusCode::NOT_FOUND, e))?;
    let login = state.integrations.get_login_session(&id);
    Ok(Json(json!({
        "integration": item,
        "login": login,
    })))
}

pub async fn upsert_integration(
    State(state): State<AppState>,
    Json(req): Json<UpsertProviderIntegrationRequest>,
) -> ApiResult<Value> {
    let (item, seq) = state
        .integrations
        .upsert(req)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "integration": item, "seq": seq })))
}

pub async fn delete_integration(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let seq = state
        .integrations
        .delete(&id)
        .map_err(|e| err(StatusCode::NOT_FOUND, e))?;
    Ok(Json(json!({ "ok": true, "deleted_id": id, "seq": seq })))
}

pub async fn start_integration_login(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Option<Json<StartProviderLoginRequest>>,
) -> ApiResult<Value> {
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let login = state
        .integrations
        .start_login(&id, req)
        .await
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "login": login })))
}

pub async fn get_integration_login(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let item = state
        .integrations
        .get(&id)
        .map_err(|e| err(StatusCode::NOT_FOUND, e))?;
    let login = state.integrations.get_login_session(&id);
    Ok(Json(json!({
        "integration": item,
        "login": login,
    })))
}

pub async fn send_integration_login_input(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<ProviderLoginInputRequest>,
) -> ApiResult<Value> {
    state
        .integrations
        .send_login_input(&id, req.input)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn cancel_integration_login(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    state
        .integrations
        .cancel_login(&id)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn open_integration_login_browser(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let url = state
        .integrations
        .open_login_browser(&id)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "ok": true, "url": url })))
}

pub async fn set_integration_credentials(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<SetProviderCredentialsRequest>,
) -> ApiResult<Value> {
    let (item, seq) = state
        .integrations
        .set_credentials_with_state(Some(&state), &id, req)
        .await
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "integration": item, "seq": seq })))
}

pub async fn list_integration_repos(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let repos = crate::git::list_remote_repos(&state, &id)
        .await
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "repos": repos })))
}

pub async fn create_integration_repo(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<CreateRemoteRepoRequest>,
) -> ApiResult<Value> {
    let repo = crate::git::create_remote_repo(&state, &id, req)
        .await
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "repo": repo })))
}

pub async fn verify_integration(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let (item, seq) = state
        .integrations
        .verify_with_state(Some(&state), &id)
        .await
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "integration": item, "seq": seq })))
}

pub async fn logout_integration(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let (item, seq) = state
        .integrations
        .logout(&id)
        .await
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "integration": item, "seq": seq })))
}

#[derive(Debug, Deserialize, Default)]
pub struct ApplySessionsQuery {
    /// Machine whose sessions and account this applies to. Absent, empty, or this machine's own
    /// id means the local daemon; any other id is forwarded to that peer.
    #[serde(default)]
    pub infra_id: Option<String>,
}

/// True when `infra_id` names this daemon (or names nothing), so the request runs here.
fn apply_sessions_target_is_local(state: &AppState, infra_id: Option<&str>) -> bool {
    match infra_id.map(str::trim).filter(|s| !s.is_empty()) {
        None => true,
        Some(id) => {
            id == crate::self_host::EMBEDDED_LOCAL_INFRA_ID
                || crate::self_host::self_infra_id(state).as_deref() == Some(id)
        }
    }
}

/// `POST /api/v1/integrations/{id}/apply-sessions[?infra_id=]` — switch every session of the
/// account's provider onto that account and make it the default.
///
/// Sessions and signed-in accounts belong to the daemon that runs them, and integration ids are
/// only unique per daemon (every daemon seeds `int_anthropic`). So a peer's account is applied by
/// forwarding to that peer, never by running locally: a local fallback would switch this
/// machine's sessions to whatever local account happens to share the id.
pub async fn apply_integration_to_sessions(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<ApplySessionsQuery>,
    body: Option<Json<SyncIntegrationSessionsRequest>>,
) -> ApiResult<Value> {
    let req = body.map(|Json(r)| r).unwrap_or_default();
    if !apply_sessions_target_is_local(&state, q.infra_id.as_deref()) {
        let infra_id = q.infra_id.as_deref().map(str::trim).unwrap_or_default();
        if id.is_empty()
            || !id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(err(StatusCode::BAD_REQUEST, format!("invalid integration id '{id}'")));
        }
        let peer = crate::peer_federation::find_peer_for_target_infra(&state, infra_id)
            .await
            .ok_or_else(|| {
                err(
                    StatusCode::BAD_GATEWAY,
                    format!("machine '{infra_id}' is not reachable right now"),
                )
            })?;
        let payload = serde_json::to_value(&req).unwrap_or_else(|_| json!({}));
        let res = crate::peer_federation::proxy_peer_post(
            &state,
            &peer,
            &format!("/api/v1/integrations/{id}/apply-sessions"),
            Some(&payload),
        )
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, e))?;
        return Ok(Json(res));
    }
    let (integration, updated_agent_ids, already_on_count, seq) =
        engine::sync_integration_sessions(&state, &id, req)
        .await
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({
        "ok": true,
        "integration": integration,
        "updated_count": updated_agent_ids.len(),
        "updated_agent_ids": updated_agent_ids,
        "already_on_count": already_on_count,
        "seq": seq,
    })))
}

// -----------------------------------------------------------------------------
// External MCP Server Integrations (Stdio & Streamable HTTP)
// -----------------------------------------------------------------------------

pub async fn list_mcp_integrations(State(state): State<AppState>) -> ApiResult<Value> {
    let mcps = crate::mcp_integrations::list_mcp_integrations(&state);
    Ok(Json(json!({ "mcps": mcps })))
}

pub async fn get_mcp_integration(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let mcp = crate::mcp_integrations::find_mcp_integration(&state, &id)
        .ok_or_else(|| err(StatusCode::NOT_FOUND, format!("MCP integration '{id}' not found")))?;
    Ok(Json(json!({ "mcp": mcp })))
}

pub async fn upsert_mcp_integration(
    State(state): State<AppState>,
    Json(req): Json<metrodeck_protocol::UpsertMcpIntegrationRequest>,
) -> ApiResult<Value> {
    let (mcp, seq) = crate::mcp_integrations::upsert_mcp_integration(&state, req)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "ok": true, "mcp": mcp, "seq": seq })))
}

pub async fn patch_mcp_integration(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<metrodeck_protocol::UpdateMcpIntegrationRequest>,
) -> ApiResult<Value> {
    let (mcp, seq) = crate::mcp_integrations::patch_mcp_integration(&state, &id, req)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "ok": true, "mcp": mcp, "seq": seq })))
}

pub async fn delete_mcp_integration(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    let seq = crate::mcp_integrations::delete_mcp_integration(&state, &id)
        .map_err(|e| err(StatusCode::NOT_FOUND, e))?;
    Ok(Json(json!({ "ok": true, "deleted": id, "seq": seq })))
}

// -----------------------------------------------------------------------------
// Session Limits (Subscriptions) & Unified API Spend Bar
// -----------------------------------------------------------------------------

pub async fn get_usage_summary(
    State(state): State<AppState>,
    Query(q): Query<LocalOnlyQuery>,
) -> ApiResult<Value> {
    let local = crate::usage::build_usage_summary_live(&state, false)
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let summary = if q.is_local_only() {
        local
    } else {
        crate::peer_federation::federated_merge_usage_summary(&state, local, false).await
    };
    Ok(Json(serde_json::to_value(summary).unwrap_or(Value::Null)))
}

pub async fn refresh_usage_summary(
    State(state): State<AppState>,
    Query(q): Query<LocalOnlyQuery>,
) -> ApiResult<Value> {
    let local = crate::usage::build_usage_summary_live(&state, true)
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let summary = if q.is_local_only() {
        local
    } else {
        crate::peer_federation::federated_merge_usage_summary(&state, local, true).await
    };
    Ok(Json(serde_json::to_value(summary).unwrap_or(Value::Null)))
}

pub async fn record_usage_event(
    State(state): State<AppState>,
    Json(req): Json<RecordUsageRequest>,
) -> ApiResult<Value> {
    let (record, seq) = crate::usage::record_usage(&state, req)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    let summary = crate::usage::build_usage_summary_live(&state, false)
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(json!({
        "record": record,
        "summary": summary,
        "seq": seq,
    })))
}

pub async fn update_usage_config(
    State(state): State<AppState>,
    Json(req): Json<UpdateUsageConfigRequest>,
) -> ApiResult<Value> {
    let _ = crate::usage::update_usage_config(&state, req)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e))?;
    let summary = crate::usage::build_usage_summary_live(&state, false)
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(serde_json::to_value(summary).unwrap_or(Value::Null)))
}

#[cfg(test)]
mod security_tests {
    use super::*;
    use crate::state::AppConfig;
    use metrodeck_store::Store;

    #[test]
    fn workspace_seed_blocks_sensitive_paths_and_svg_forces_attachment_sandbox() {
        let tmp = std::env::temp_dir().join(format!("ae-api-sec-{}", uuid::Uuid::now_v7().simple()));
        let ws = tmp.join("workspaces");
        std::fs::create_dir_all(&ws).unwrap();
        let cfg = AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: ws.clone(),
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        };
        let store = Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);

        assert!(validate_workspace_seed(&state, "/").is_err());
        assert!(validate_workspace_seed(&state, "/etc").is_err());
        assert!(validate_workspace_seed(&state, "/proc/self").is_err());
        assert!(validate_workspace_seed(&state, "~/.ssh").is_err());
        assert!(validate_workspace_seed(&state, "file:///etc/passwd").is_err());
        assert!(validate_workspace_seed(&state, "../escape").is_err());
        assert!(validate_workspace_seed(&state, "https://github.com/AlwaysOverScope/metrodeck.git").is_ok());
        assert!(validate_workspace_seed(&state, &ws.join("my-proj").to_string_lossy()).is_ok());

        // SVG response forces attachment + sandbox CSP + nosniff
        let resp = build_attachment_response("image/svg+xml", "icon.svg", b"<svg/>".to_vec());
        let h = resp.headers();
        assert_eq!(
            h.get(axum::http::header::CONTENT_SECURITY_POLICY)
                .and_then(|v| v.to_str().ok()),
            Some("sandbox")
        );
        assert_eq!(
            h.get(axum::http::header::X_CONTENT_TYPE_OPTIONS)
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        let disp = h
            .get(axum::http::header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(disp.starts_with("attachment;"), "got: {disp}");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn queue_actions_are_idempotent_when_already_handled_on_another_pc() {
        let tmp = std::env::temp_dir().join(format!(
            "ae-api-queue-idem-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let cfg = AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        };
        let store = Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);

        let agent_id = format!("agt_qapi_{}", uuid::Uuid::now_v7().simple());
        state
            .store
            .upsert_agent_session(metrodeck_protocol::AgentSessionSpec {
                entity_id: agent_id.clone(),
                name: "Queue Idem Agent".into(),
                project_id: None,
                host_id: "local-pc".into(),
                infra_id: None,
                environment_id: None,
                sandbox_id: "local".into(),
                runtime: metrodeck_protocol::AgentRuntime::Claude,
                transport: Default::default(),
                model: None,
                effort: None,
                role: "worker".into(),
                status: metrodeck_protocol::EntityStatus::Working,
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
            })
            .unwrap();

        // 1. Existing agent + missing queue item (already sent/removed on PC A) -> 200 OK idempotent
        let Json(send_res) = send_queued_prompt_now(
            State(state.clone()),
            Path((agent_id.clone(), "q_already_sent_elsewhere".into())),
        )
        .await
        .expect("send_queued_prompt_now should be idempotent for already-handled item");
        assert_eq!(send_res.get("ok").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(
            send_res.get("already_handled").and_then(|v| v.as_bool()),
            Some(true)
        );
        assert_eq!(send_res.get("count").and_then(|v| v.as_u64()), Some(0));

        let Json(del_res) = delete_queued_prompt(
            State(state.clone()),
            Path((agent_id.clone(), "q_already_deleted_elsewhere".into())),
        )
        .await
        .expect("delete_queued_prompt should be idempotent for already-handled item");
        assert_eq!(del_res.get("ok").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(
            del_res.get("already_handled").and_then(|v| v.as_bool()),
            Some(true)
        );
        assert_eq!(del_res.get("count").and_then(|v| v.as_u64()), Some(0));

        // 2. Non-existent agent still returns 404 Not Found
        let err_send = send_queued_prompt_now(
            State(state.clone()),
            Path(("agt_does_not_exist".into(), "q_missing".into())),
        )
        .await
        .expect_err("unknown agent should still return 404");
        assert_eq!(err_send.0, StatusCode::NOT_FOUND);

        let err_del = delete_queued_prompt(
            State(state),
            Path(("agt_does_not_exist".into(), "q_missing".into())),
        )
        .await
        .expect_err("unknown agent should still return 404");
        assert_eq!(err_del.0, StatusCode::NOT_FOUND);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn delete_project_tears_down_agents_queues_tabs_approvals_secrets_and_tasks() {
        let tmp = std::env::temp_dir().join(format!(
            "ae-project-teardown-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = crate::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..crate::AppConfig::default()
        };
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);

        // 1. Create a project
        let now = Utc::now();
        let proj_id = format!("zombie-free-{}", uuid::Uuid::now_v7().simple());
        let (proj, _) = state
            .store
            .create_project(metrodeck_protocol::Project {
                id: proj_id,
                name: "Zombie Free Project".into(),
                description: "test teardown".into(),
                category: "general".into(),
                status: metrodeck_protocol::ProjectStatus::Active,
                workspace_seed: None,
                default_host_id: None,
                default_infra_id: None,
                infra_bindings: Vec::new(),
                allowed_capabilities: Vec::new(),
                resources: Vec::new(),
                metadata: std::collections::BTreeMap::new(),
                created_at: now,
                updated_at: now,
            })
            .unwrap();

        // 2. Attach an agent session + queued prompt + pending approval + browser tab + project-only secret
        let aid = format!("agt-teardown-{}", uuid::Uuid::now_v7().simple());
        state
            .store
            .upsert_agent_session(metrodeck_protocol::AgentSessionSpec {
                entity_id: aid.clone(),
                name: "Worker".into(),
                project_id: Some(proj.id.clone()),
                host_id: "local".into(),
                infra_id: None,
                environment_id: None,
                sandbox_id: String::new(),
                runtime: metrodeck_protocol::AgentRuntime::Claude,
                model: None,
                effort: None,
                role: "worker".into(),
                status: EntityStatus::Working,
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
                transport: Default::default(),
                yolo: false,
                permission_mode: None,
                active_goal: None,
                created_at: None,
                updated_at: now,
            })
            .unwrap();
        state
            .store
            .upsert_agent_prompt_queue_item(
                "q-teardown-1",
                &aid,
                1,
                &json!({
                    "id": "q-teardown-1",
                    "agent_id": aid,
                    "prompt": "queued work",
                    "source": "user",
                    "created_at": now.to_rfc3339(),
                }),
                &now.to_rfc3339(),
            )
            .unwrap();
        engine::rehydrate_prompt_queues_from_store(&state);

        let (approval, _) = state
            .store
            .create_approval(metrodeck_protocol::ApprovalItem {
                id: format!("apr-{}", uuid::Uuid::now_v7().simple()),
                kind: metrodeck_protocol::ApprovalKind::ToolActionReview,
                title: "Pending Approval".into(),
                summary: "Should close on project delete".into(),
                status: metrodeck_protocol::ApprovalStatus::Pending,
                requester_entity_id: Some(aid.clone()),
                project_id: Some(proj.id.clone()),
                target: Some("test".into()),
                preview: json!({}),
                on_approve_action: None,
                decision_note: None,
                decided_by: None,
                execution_result: None,
                created_at: now,
                updated_at: now,
                expires_at: None,
            })
            .unwrap();

        let _ = crate::extensions::execute_browser_action(
            &state,
            "browser.open",
            &json!({ "url": "https://example.com", "title": "Preview" }),
            Some(proj.id.clone()),
            Some(aid.clone()),
            true,
        )
        .unwrap();

        let sec_id = format!("sec-{}", uuid::Uuid::now_v7().simple());
        let _ = state
            .store
            .upsert_project_secret(metrodeck_protocol::ProjectSecretSpec {
                id: sec_id.clone(),
                name: "ONLY_THIS_PROJECT".into(),
                description: String::new(),
                kind: metrodeck_protocol::SecretKind::ApiToken,
                source: metrodeck_protocol::SecretSource::LocalVault,
                external_ref: None,
                injection_mode: metrodeck_protocol::SecretInjectionMode::ScopedAgentEnv,
                env_var_name: Some("TEST_KEY".into()),
                owner_project_id: Some(proj.id.clone()),
                shared_with_projects: Vec::new(),
                target_infra_id: None,
                ssh_host_hint: None,
                require_approval: false,
                org_id: None,
                is_set: false,
                created_at: now,
                updated_at: now,
            })
            .unwrap();

        // 3. Delete project and verify zero-zombie teardown
        let Json(res) = delete_project(State(state.clone()), Path(proj.id.clone()))
            .await
            .expect("delete_project should succeed");
        assert_eq!(res.get("ok").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(res["teardown"]["agents_stopped"].as_u64(), Some(1));
        assert_eq!(res["teardown"]["agents_deleted"].as_u64(), Some(1));
        assert_eq!(res["teardown"]["queues_cleared"].as_u64(), Some(1));
        assert_eq!(res["teardown"]["browser_tabs_closed"].as_u64(), Some(1));
        assert_eq!(res["teardown"]["approvals_closed"].as_u64(), Some(1));
        assert_eq!(res["teardown"]["secrets_deleted"].as_u64(), Some(1));

        // Verify store & runtime state are completely clean
        assert!(state.store.get_project(&proj.id).is_err());
        assert!(state.store.get_agent_session(&aid).is_err());
        assert!(engine::list_queued_prompts(&aid).is_empty());
        assert_eq!(
            state.store.get_approval(&approval.id).unwrap().status,
            metrodeck_protocol::ApprovalStatus::Expired
        );
        assert!(state
            .store
            .list_project_secrets()
            .unwrap()
            .into_iter()
            .all(|s| s.id != sec_id));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn get_agent_media_enforces_extension_magic_bytes_and_size_cap() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-media-sec-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let ws = tmp.join("workspaces");
        let creds = tmp.join("credentials");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&creds).unwrap();
        let cfg = crate::state::AppConfig {
            workspaces_dir: ws,
            credentials_dir: creds,
            db_path: tmp.join("test.db"),
            ..Default::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());
        let agent_dir = uploads_root_dir(&state).join("agt-media");
        std::fs::create_dir_all(&agent_dir).unwrap();

        let png_hdr = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
        let valid_png = agent_dir.join("ok.png");
        std::fs::write(&valid_png, png_hdr).unwrap();

        let ok_resp = get_agent_media(
            State(state.clone()),
            Path("agt-media".into()),
            Query(MediaFileQuery {
                path: valid_png.to_string_lossy().into_owned(),
                local_only: false,
            }),
        )
        .await;
        assert!(ok_resp.is_ok(), "valid PNG must succeed");

        // Disallowed extension (.txt / .svg) rejected
        let txt_file = agent_dir.join("notes.txt");
        std::fs::write(&txt_file, b"hello secret").unwrap();
        let txt_err = get_agent_media(
            State(state.clone()),
            Path("agt-media".into()),
            Query(MediaFileQuery {
                path: txt_file.to_string_lossy().into_owned(),
                local_only: false,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(txt_err.0, StatusCode::UNSUPPORTED_MEDIA_TYPE);

        // Bad magic bytes in .png rejected
        let fake_png = agent_dir.join("fake.png");
        std::fs::write(&fake_png, b"NOT_A_PNG").unwrap();
        let fake_err = get_agent_media(
            State(state.clone()),
            Path("agt-media".into()),
            Query(MediaFileQuery {
                path: fake_png.to_string_lossy().into_owned(),
                local_only: false,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(fake_err.0, StatusCode::UNSUPPORTED_MEDIA_TYPE);

        // Oversized (> 15 MiB) .png rejected
        let huge_png = agent_dir.join("huge.png");
        let mut huge = Vec::with_capacity((crate::acp::MAX_ATTACHED_IMAGE_BYTES as usize) + 16);
        huge.extend_from_slice(png_hdr);
        huge.resize((crate::acp::MAX_ATTACHED_IMAGE_BYTES as usize) + 1, 0u8);
        std::fs::write(&huge_png, &huge).unwrap();
        let huge_err = get_agent_media(
            State(state.clone()),
            Path("agt-media".into()),
            Query(MediaFileQuery {
                path: huge_png.to_string_lossy().into_owned(),
                local_only: false,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(huge_err.0, StatusCode::PAYLOAD_TOO_LARGE);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn queued_prompt_handlers_reject_path_traversal_ids() {
        let tmp = std::env::temp_dir().join(format!(
            "ae-queue-trav-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let cfg = crate::state::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..crate::state::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        for bad_qid in ["..", "../secrets", "a/b", "q\\..\\x", "q?foo=1"] {
            let e1 = update_queued_prompt(
                State(state.clone()),
                Path(("agt-1".into(), bad_qid.into())),
                Json(UpdateQueuedPromptBody { prompt: "hi".into() }),
            )
            .await
            .unwrap_err();
            assert_eq!(e1.0, StatusCode::BAD_REQUEST);

            let e2 = send_queued_prompt_now(
                State(state.clone()),
                Path(("agt-1".into(), bad_qid.into())),
            )
            .await
            .unwrap_err();
            assert_eq!(e2.0, StatusCode::BAD_REQUEST);

            let e3 = delete_queued_prompt(
                State(state.clone()),
                Path(("agt-1".into(), bad_qid.into())),
            )
            .await
            .unwrap_err();
            assert_eq!(e3.0, StatusCode::BAD_REQUEST);
        }

        let bad_agent = delete_queued_prompt(
            State(state.clone()),
            Path(("../other".into(), "q_123".into())),
        )
        .await
        .unwrap_err();
        assert_eq!(bad_agent.0, StatusCode::BAD_REQUEST);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn clone_agy_conversation_db_merges_wal_and_rewrites_cascade_and_trajectory_ids() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-agy-fork-test-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();

        let src_cid = "0d71055d-83ce-4dca-96f8-60f0a36bfde4";
        let src_tid = "a4e3aeb4-ee60-4595-bee8-01b88dd245a6";
        let new_cid = "8bdb7508-9ca3-4df6-bd4a-97501e49e2d5";

        let src_db = tmp.join(format!("{src_cid}.db"));
        let dst_db = tmp.join(format!("{new_cid}.db"));

        // Seed a live WAL-mode AGY SQLite database with trajectory_meta + protobuf-like blobs
        let src_conn = rusqlite::Connection::open(&src_db).unwrap();
        src_conn
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 CREATE TABLE trajectory_meta (trajectory_id TEXT PRIMARY KEY, cascade_id TEXT, trajectory_type INTEGER, source INTEGER);
                 CREATE TABLE trajectory_metadata_blob (id TEXT PRIMARY KEY, data BLOB);
                 CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER NOT NULL DEFAULT 0, status INTEGER NOT NULL DEFAULT 0, has_subtrajectory NUMERIC NOT NULL DEFAULT 0, metadata BLOB, error_details BLOB, permissions BLOB, task_details BLOB, render_info BLOB, step_payload BLOB, step_format INTEGER NOT NULL DEFAULT 0);
                 CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB, size INTEGER NOT NULL DEFAULT 0);
                 CREATE TABLE executor_metadata (idx INTEGER PRIMARY KEY, data BLOB);
                 CREATE TABLE parent_references (idx INTEGER PRIMARY KEY, data BLOB);
                 CREATE TABLE battle_mode_infos (idx INTEGER PRIMARY KEY, data BLOB);",
            )
            .unwrap();
        src_conn
            .execute(
                "INSERT INTO trajectory_meta (trajectory_id, cascade_id, trajectory_type, source) VALUES (?1, ?2, 4, 17)",
                rusqlite::params![src_tid, src_cid],
            )
            .unwrap();
        let meta_blob = format!("\x12\x24{src_cid}\x1a\x04test").into_bytes();
        let step_meta_blob = format!("\x0a\x24{src_tid}\x12\x24{src_cid}").into_bytes();
        let step_payload_blob = format!("\x08\x01\x1a\x24{src_cid}\x22\x24{src_tid}").into_bytes();
        src_conn
            .execute(
                "INSERT INTO trajectory_metadata_blob (id, data) VALUES ('main', ?1)",
                rusqlite::params![&meta_blob],
            )
            .unwrap();
        src_conn
            .execute(
                "INSERT INTO steps (idx, metadata, step_payload) VALUES (0, ?1, ?2)",
                rusqlite::params![&step_meta_blob, &step_payload_blob],
            )
            .unwrap();
        // Keep `src_conn` open while cloning to exercise WAL-safe online backup!
        clone_agy_conversation_db(&src_db, &dst_db, src_cid, new_cid)
            .expect("cloning open WAL AGY DB must succeed");

        assert!(dst_db.is_file());
        assert!(!dst_db.with_extension("db.forking").exists());
        assert!(!tmp.join(format!("{new_cid}.db-wal")).exists());

        // Inspect cloned DB: cascade_id == new_cid, trajectory_id != src_tid, zero old UUIDs in blobs
        let dst_conn = rusqlite::Connection::open(&dst_db).unwrap();
        let (got_tid, got_cid): (String, String) = dst_conn
            .query_row(
                "SELECT trajectory_id, cascade_id FROM trajectory_meta LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(got_cid, new_cid);
        assert_ne!(got_tid, src_tid);
        assert_eq!(got_tid.len(), 36);

        let got_meta_blob: Vec<u8> = dst_conn
            .query_row(
                "SELECT data FROM trajectory_metadata_blob WHERE id = 'main'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(got_meta_blob.len(), meta_blob.len());
        assert!(got_meta_blob.windows(36).any(|w| w == new_cid.as_bytes()));
        assert!(!got_meta_blob.windows(36).any(|w| w == src_cid.as_bytes()));

        let (got_smeta, got_spayload): (Vec<u8>, Vec<u8>) = dst_conn
            .query_row(
                "SELECT metadata, step_payload FROM steps WHERE idx = 0",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(got_smeta.len(), step_meta_blob.len());
        assert_eq!(got_spayload.len(), step_payload_blob.len());
        assert!(got_smeta.windows(36).any(|w| w == new_cid.as_bytes()));
        assert!(got_smeta.windows(36).any(|w| w == got_tid.as_bytes()));
        assert!(!got_smeta.windows(36).any(|w| w == src_cid.as_bytes()));
        assert!(!got_smeta.windows(36).any(|w| w == src_tid.as_bytes()));
        assert!(got_spayload.windows(36).any(|w| w == new_cid.as_bytes()));
        assert!(got_spayload.windows(36).any(|w| w == got_tid.as_bytes()));

        // Original source DB remains completely untouched!
        let (orig_tid, orig_cid): (String, String) = src_conn
            .query_row(
                "SELECT trajectory_id, cascade_id FROM trajectory_meta LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(orig_tid, src_tid);
        assert_eq!(orig_cid, src_cid);

        drop(dst_conn);
        drop(src_conn);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn repair_agy_conversation_db_if_mismatched_fixes_legacy_fork_and_skips_healthy_db() {
        let tmp = std::env::temp_dir().join(format!("mdt-agy-repair-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let src_cid = "0d71055d-83ce-4dca-96f8-60f0a36bfde4";
        let src_tid = "a4e3aeb4-ee60-4595-bee8-01b88dd245a6";
        let expected_cid = "8bdb7508-9ca3-4df6-bd4a-97501e49e2d5";

        let db_path = tmp.join(format!("{expected_cid}.db"));
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "PRAGMA journal_mode = WAL;
                 CREATE TABLE trajectory_meta (trajectory_id TEXT PRIMARY KEY, cascade_id TEXT, trajectory_type INTEGER, source INTEGER);
                 CREATE TABLE trajectory_metadata_blob (id TEXT PRIMARY KEY, data BLOB);
                 CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER NOT NULL DEFAULT 0, status INTEGER NOT NULL DEFAULT 0, has_subtrajectory NUMERIC NOT NULL DEFAULT 0, metadata BLOB, error_details BLOB, permissions BLOB, task_details BLOB, render_info BLOB, step_payload BLOB, step_format INTEGER NOT NULL DEFAULT 0);",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO trajectory_meta (trajectory_id, cascade_id, trajectory_type, source) VALUES (?1, ?2, 4, 17)",
                rusqlite::params![src_tid, src_cid],
            )
            .unwrap();
            let blob = format!("pb:{src_cid}:{src_tid}").into_bytes();
            conn.execute(
                "INSERT INTO trajectory_metadata_blob (id, data) VALUES ('main', ?1)",
                rusqlite::params![&blob],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO steps (idx, metadata, step_payload) VALUES (0, ?1, ?1)",
                rusqlite::params![&blob],
            )
            .unwrap();
        }

        // First call detects cascade_id mismatch (0d71055d != 8bdb7508) and atomically repairs it.
        let repaired = repair_agy_conversation_db_if_mismatched(&db_path, expected_cid)
            .expect("repair should succeed");
        assert!(repaired, "legacy forked DB must be repaired in-place");

        // Sidecar -wal/-shm files must be cleaned so SQLite never replays old WAL pages.
        assert!(!tmp.join(format!("{expected_cid}.db-wal")).exists());

        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let (got_tid, got_cid): (String, String) = conn
            .query_row(
                "SELECT trajectory_id, cascade_id FROM trajectory_meta LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(got_cid, expected_cid);
        assert_ne!(got_tid, src_tid);

        let got_blob: Vec<u8> = conn
            .query_row(
                "SELECT step_payload FROM steps WHERE idx = 0",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(got_blob.windows(36).any(|w| w == expected_cid.as_bytes()));
        assert!(got_blob.windows(36).any(|w| w == got_tid.as_bytes()));
        assert!(!got_blob.windows(36).any(|w| w == src_cid.as_bytes()));
        drop(conn);

        // Second call sees healthy matching cascade_id and returns Ok(false) without rewriting.
        let repaired_again = repair_agy_conversation_db_if_mismatched(&db_path, expected_cid)
            .expect("second check should succeed");
        assert!(!repaired_again, "healthy DB must fast-path without rewriting");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn upload_and_get_agent_attachment_forwards_to_federated_peer() {
        use axum::routing::{get, post};
        use axum::Router;

        let tmp = std::env::temp_dir().join(format!(
            "mdt-peer-attach-test-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let local_ws = tmp.join("local").join("workspaces");
        let peer_ws = tmp.join("peer").join("workspaces");
        std::fs::create_dir_all(&local_ws).unwrap();
        std::fs::create_dir_all(&peer_ws).unwrap();

        let peer_state = AppState::new(
            crate::state::AppConfig {
                credentials_dir: tmp.join("peer").join("creds"),
                workspaces_dir: peer_ws.clone(),
                db_path: tmp.join("peer").join("peer.db"),
                ..Default::default()
            },
            metrodeck_store::Store::open_in_memory().unwrap(),
        );

        let peer_router = Router::new()
            .route("/api/v1/agents/{id}/attachments", post(upload_agent_attachment))
            .route(
                "/api/v1/attachments/{agent_id}/{filename}",
                get(get_agent_attachment),
            )
            .with_state(peer_state.clone());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let peer_addr = listener.local_addr().unwrap();
        let peer_task = tokio::spawn(async move {
            let _ = axum::serve(listener, peer_router).await;
        });

        let local_state = AppState::new(
            crate::state::AppConfig {
                credentials_dir: tmp.join("local").join("creds"),
                workspaces_dir: local_ws.clone(),
                db_path: tmp.join("local").join("local.db"),
                ..Default::default()
            },
            metrodeck_store::Store::open_in_memory().unwrap(),
        );

        let remote_agent_id = format!("agt-peer-shot-{}", &crate::short_id::random_hex(8));
        let peer_daemon = crate::peer_federation::PeerDaemon {
            infra_id: "homelab-peer-test".into(),
            infra_name: "homelab".into(),
            base_url: format!("http://{peer_addr}"),
            hosts: vec![],
            auth_mode: metrodeck_protocol::InfraAuthMode::default(),
            configured_auth_mode: metrodeck_protocol::InfraAuthMode::default(),
            oidc_issuer: None,
        };
        crate::peer_federation::record_remote_session_route(&remote_agent_id, &peer_daemon);

        // Minimal valid 1x1 PNG header bytes encoded as base64
        let png_bytes: &[u8] = b"\x89PNG\r\n\x1a\nFAKEPNGDATA";
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD.encode(png_bytes);

        let uploaded = upload_agent_attachment(
            State(local_state.clone()),
            Path(remote_agent_id.clone()),
            Query(LocalOnlyQuery { local_only: None }),
            Json(UploadAttachmentBody {
                filename: Some("screenshot.png".into()),
                mime_type: "image/png".into(),
                data_base64: b64,
            }),
        )
        .await
        .expect("peer upload must succeed")
        .0;

        let saved_path = uploaded["path"].as_str().unwrap();
        let saved_fname = uploaded["filename"].as_str().unwrap().to_string();
        assert!(
            saved_path.contains("/peer/uploads/"),
            "screenshot must land on the PEER machine uploads dir, got: {saved_path}"
        );
        assert!(
            std::path::Path::new(saved_path).is_file(),
            "peer file must exist on peer disk"
        );
        assert!(
            !uploads_root_dir(&local_state).join(&remote_agent_id).exists(),
            "local daemon must NOT hoard remote agent screenshots locally"
        );

        // Fetching preview via local daemon proxies the image bytes back from the peer!
        let resp = get_agent_attachment(
            State(local_state.clone()),
            Path((remote_agent_id.clone(), saved_fname)),
            Query(LocalOnlyQuery { local_only: None }),
        )
        .await
        .expect("peer preview fetch must succeed");
        assert_eq!(resp.status(), StatusCode::OK);
        let body_bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        assert_eq!(body_bytes.as_ref(), png_bytes);

        crate::peer_federation::forget_remote_session_route(&remote_agent_id);
        peer_task.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn update_agent_model_and_effort_validates_persists_and_clears() {
        let store = metrodeck_store::Store::open_in_memory().expect("store");
        let state = AppState::new(crate::state::AppConfig::default(), store);
        let now = chrono::Utc::now();
        let aid = format!("agt-model-{}", uuid::Uuid::now_v7().simple());
        state
            .store
            .upsert_agent_session(metrodeck_protocol::AgentSessionSpec {
                entity_id: aid.clone(),
                name: "Model Test".into(),
                runtime: metrodeck_protocol::AgentRuntime::Claude,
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
                mcp_ids: vec![],
                clawtree_session: Some(aid.clone()),
                worktree_mode: Default::default(),
                worktree_path: None,
                worktree_branch: None,
                shared_worktree_agent_id: None,
                execution_target: Default::default(),
                execution_distro: None,
                model: None,
                effort: None,
                yolo: false,
                permission_mode: Some("auto".into()),
                active_goal: None,
                status: metrodeck_protocol::EntityStatus::Idle,
                created_at: Some(now),
                updated_at: now,
            })
            .unwrap();

        // 1. Flag injection / whitespace is rejected with 400.
        let bad = update_agent(
            State(state.clone()),
            Path(aid.clone()),
            Json(UpdateAgentBody {
                name: None,
                permission_mode: None,
                mcp_ids: None,
                model: Some("--dangerously-skip-permissions".into()),
                effort: None,
                restart_tmux: None,
            }),
        )
        .await;
        assert!(bad.is_err());

        // 2. Setting explicit model + effort persists cleanly and applies now for ACP.
        let Json(res) = update_agent(
            State(state.clone()),
            Path(aid.clone()),
            Json(UpdateAgentBody {
                name: None,
                permission_mode: None,
                mcp_ids: None,
                model: Some("claude-opus-4-6".into()),
                effort: Some("high".into()),
                restart_tmux: None,
            }),
        )
        .await
        .expect("update_agent should succeed");
        assert_eq!(res["ok"], json!(true));
        assert_eq!(res["model_applies_now"], json!(true));
        assert_eq!(res["agent"]["model"], json!("claude-opus-4-6"));
        assert_eq!(res["agent"]["effort"], json!("high"));

        let stored = state.store.get_agent_session(&aid).unwrap();
        assert_eq!(stored.model.as_deref(), Some("claude-opus-4-6"));
        assert_eq!(stored.effort.as_deref(), Some("high"));

        // 3. Empty string clears back to None (runtime default).
        let Json(cleared) = update_agent(
            State(state.clone()),
            Path(aid.clone()),
            Json(UpdateAgentBody {
                name: None,
                permission_mode: None,
                mcp_ids: None,
                model: Some("".into()),
                effort: Some("".into()),
                restart_tmux: None,
            }),
        )
        .await
        .expect("clear should succeed");
        assert!(cleared["agent"]["model"].is_null());
        assert!(cleared["agent"]["effort"].is_null());
    }
}

#[cfg(test)]
mod apply_sessions_target_tests {
    use super::*;
    use crate::state::AppConfig;
    use metrodeck_store::Store;

    #[test]
    fn only_this_machine_runs_apply_sessions_locally() {
        let state = AppState::new(AppConfig::default(), Store::open_in_memory().unwrap());
        assert!(apply_sessions_target_is_local(&state, None));
        assert!(apply_sessions_target_is_local(&state, Some("  ")));
        assert!(apply_sessions_target_is_local(&state, Some("local-pc")));
        // A peer's id must be forwarded: running it here would switch this machine's sessions
        // to a local account that merely shares the id (every daemon seeds `int_anthropic`).
        assert!(!apply_sessions_target_is_local(&state, Some("labhost-daemon")));
    }

    #[tokio::test]
    async fn health_reports_effective_peer_oidc_auth_on_non_loopback_and_peer_auth_mode_on_loopback() {
        let state = AppState::new(AppConfig::default(), Store::open_in_memory().unwrap());
        // Simulate Desktop Local Hosting enabled with OIDC while primary loopback config is Disabled
        let mut local_cfg = crate::infra_registry::get_local_infra_config(&state);
        local_cfg.enabled = true;
        local_cfg.auth_mode = metrodeck_protocol::InfraAuthMode::Oidc;
        let _ = state.store.set_system_setting(
            crate::infra_registry::LOCAL_INFRA_SETTING_KEY,
            &local_cfg,
        );

        // 1. Loopback request (`127.0.0.1`) keeps `auth_required: false` for local Desktop UI
        //    while explicitly advertising `peer_auth_mode: "oidc"`.
        let loopback_resp = health(
            State(state.clone()),
            HeaderMap::new(),
            Some(axum::extract::Extension(ConnectInfo(
                "127.0.0.1:50000".parse().unwrap(),
            ))),
        )
        .await
        .expect("loopback health")
        .0;
        assert_eq!(loopback_resp["auth_mode"], "disabled");
        assert_eq!(loopback_resp["auth_required"], false);
        assert_eq!(loopback_resp["peer_auth_mode"], "oidc");

        // 2. Non-loopback peer request (`192.168.77.10`) reports the true peer OIDC enforcement!
        let peer_resp = health(
            State(state.clone()),
            HeaderMap::new(),
            Some(axum::extract::Extension(ConnectInfo(
                "192.168.77.10:50000".parse().unwrap(),
            ))),
        )
        .await
        .expect("peer health")
        .0;
        assert_eq!(peer_resp["auth_mode"], "oidc");
        assert_eq!(peer_resp["auth_required"], true);
        assert_eq!(peer_resp["peer_auth_mode"], "oidc");
    }

    #[tokio::test]
    async fn attachment_upload_and_response_enforce_private_cache_raster_magic_and_symlink_guard() {
        use base64::Engine;

        // 1. Response uses `private, max-age=86400` (TRM-R8-L1)
        let resp = build_attachment_response("image/png", "shot.png", b"\x89PNG\r\n\x1a\n1234".to_vec());
        assert_eq!(
            resp.headers()
                .get(axum::http::header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("private, max-age=86400")
        );

        let tmp = std::env::temp_dir().join(format!(
            "mdt-attach-sec-{}",
            uuid::Uuid::now_v7().simple()
        ));
        let ws = tmp.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let state = AppState::new(
            AppConfig {
                credentials_dir: tmp.join("creds"),
                workspaces_dir: ws,
                db_path: tmp.join("test.db"),
                ..Default::default()
            },
            Store::open_in_memory().unwrap(),
        );

        // 2. Reject HTML/SVG/non-raster bytes disguised as image/png
        let html_b64 = base64::engine::general_purpose::STANDARD.encode(b"<script>alert(1)</script>");
        let bad_bytes_res = upload_agent_attachment(
            State(state.clone()),
            Path("agt-1".into()),
            Query(LocalOnlyQuery { local_only: Some("true".into()) }),
            Json(UploadAttachmentBody {
                filename: Some("evil.png".into()),
                mime_type: "image/png".into(),
                data_base64: html_b64,
            }),
        )
        .await;
        assert!(bad_bytes_res.is_err(), "non-raster HTML bytes must be rejected");

        // 3. Reject MIME mismatch (JPEG bytes claiming image/png)
        let jpg_b64 = base64::engine::general_purpose::STANDARD.encode(&[0xFF, 0xD8, 0xFF, 0xE0, 0x00]);
        let mismatch_res = upload_agent_attachment(
            State(state.clone()),
            Path("agt-1".into()),
            Query(LocalOnlyQuery { local_only: Some("true".into()) }),
            Json(UploadAttachmentBody {
                filename: Some("fake.png".into()),
                mime_type: "image/png".into(),
                data_base64: jpg_b64.clone(),
            }),
        )
        .await;
        assert!(mismatch_res.is_err(), "mismatched MIME vs magic bytes must be rejected");

        // 4. Valid JPEG with matching MIME succeeds
        let ok_res = upload_agent_attachment(
            State(state.clone()),
            Path("agt-1".into()),
            Query(LocalOnlyQuery { local_only: Some("true".into()) }),
            Json(UploadAttachmentBody {
                filename: Some("ok.jpg".into()),
                mime_type: "image/jpeg".into(),
                data_base64: jpg_b64.clone(),
            }),
        )
        .await;
        assert!(ok_res.is_ok(), "valid JPEG upload should succeed");

        // 5. Reject symlinked agent_dir inside uploads root
        #[cfg(unix)]
        {
            let outside = tmp.join("outside");
            std::fs::create_dir_all(&outside).unwrap();
            let uploads = uploads_root_dir(&state);
            std::fs::create_dir_all(&uploads).unwrap();
            let link_dir = uploads.join("agt-symlink");
            std::os::unix::fs::symlink(&outside, &link_dir).unwrap();
            let sym_res = upload_agent_attachment(
                State(state.clone()),
                Path("agt-symlink".into()),
                Query(LocalOnlyQuery { local_only: Some("true".into()) }),
                Json(UploadAttachmentBody {
                    filename: Some("ok.jpg".into()),
                    mime_type: "image/jpeg".into(),
                    data_base64: jpg_b64,
                }),
            )
            .await;
            assert!(sym_res.is_err(), "symlinked agent_dir must be rejected");
            assert_eq!(sym_res.unwrap_err().0, StatusCode::FORBIDDEN);
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn app_r7_h3_update_project_infras_rejects_sensitive_workspace_paths() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-api-h3-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let creds = tmp.join("credentials");
        let valid_ws = tmp.join("workspaces/my-app");
        std::fs::create_dir_all(&creds).unwrap();
        std::fs::create_dir_all(&valid_ws).unwrap();
        let state = AppState::new(
            AppConfig {
                credentials_dir: creds.clone(),
                workspaces_dir: tmp.join("workspaces"),
                db_path: tmp.join("test.db"),
                ..AppConfig::default()
            },
            Store::open_in_memory().unwrap(),
        );
        let now = chrono::Utc::now();
        state
            .store
            .create_project(metrodeck_protocol::Project {
                id: "proj-api-h3".into(),
                name: "API H3".into(),
                description: String::new(),
                category: "app".into(),
                status: metrodeck_protocol::ProjectStatus::Active,
                workspace_seed: None,
                default_host_id: None,
                default_infra_id: None,
                infra_bindings: Vec::new(),
                allowed_capabilities: Vec::new(),
                resources: Vec::new(),
                metadata: std::collections::BTreeMap::new(),
                created_at: now,
                updated_at: now,
            })
            .unwrap();

        for bad_path in [
            "/etc".to_string(),
            "~/.ssh".to_string(),
            creds.to_string_lossy().into_owned(),
            "https://github.com/org/repo.git".to_string(),
        ] {
            let res = update_project_infras(
                State(state.clone()),
                Path("proj-api-h3".into()),
                Json(UpdateProjectInfrasRequest {
                    default_infra_id: Some("infra-1".into()),
                    infra_bindings: vec![metrodeck_protocol::ProjectInfraBinding {
                        infra_id: "infra-1".into(),
                        label: None,
                        workspace_path: Some(bad_path.clone()),
                        allocation_mode: None,
                        tags: Vec::new(),
                    }],
                }),
            )
            .await;
            assert!(
                res.is_err(),
                "update_project_infras must reject bad workspace_path '{bad_path}'"
            );
        }

        // Valid local workspace path succeeds
        let ok_res = update_project_infras(
            State(state.clone()),
            Path("proj-api-h3".into()),
            Json(UpdateProjectInfrasRequest {
                default_infra_id: Some("infra-1".into()),
                infra_bindings: vec![metrodeck_protocol::ProjectInfraBinding {
                    infra_id: "infra-1".into(),
                    label: None,
                    workspace_path: Some(valid_ws.to_string_lossy().into_owned()),
                    allocation_mode: None,
                    tags: Vec::new(),
                }],
            }),
        )
        .await;
        assert!(ok_res.is_ok(), "valid workspace_path should succeed");

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
