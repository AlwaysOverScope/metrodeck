//! Host-side Git & Forge (GitHub / GitLab) operations and Project Git bootstrap.
//!
//! All remote `git clone`, `fetch`, `pull`, and `push` calls execute with strictly isolated
//! `metrodeck` credentials (`GIT_CONFIG_COUNT` + `git-credential-ae`), never leaking tokens
//! into `.git/config` and never reading the host OS user's personal `~/.git-credentials`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use metrodeck_protocol::{
    AiProviderKind, CreateRemoteRepoRequest, GitFetchRequest, GitOperationResponse,
    GitProviderKind, GitPullRequest, GitPushRequest, GitRepoSummary, GitStatusResponse,
    IntegrationStatus, Project, ProjectGitMode, ProjectGitSetup, ProjectRepoGitStatus,
    ProjectResource, ProjectResourceKind, ProviderIntegration,
};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::process::Command;
use uuid::Uuid;

use crate::integrations::{git_api_base_url, integration_hostname, GitCredentialBundle};
use crate::state::AppState;

/// Result of hooking a project up to Git (`clone`, `create_remote`, or `init_local`).
#[derive(Debug, Clone)]
pub struct ProjectGitBootstrapResult {
    pub local_path: String,
    pub linked_resource: Option<ProjectResource>,
    pub additional_resources: Vec<ProjectResource>,
    pub metadata: BTreeMap<String, String>,
    pub operation: GitOperationResponse,
}

/// List remote repositories accessible via a connected GitHub or GitLab integration.
pub async fn list_remote_repos(
    state: &AppState,
    integration_id: &str,
) -> Result<Vec<GitRepoSummary>, String> {
    let integration_id = validate_integration_id(integration_id)?;
    let integration = state.integrations.get(integration_id)?;
    if !integration.provider.is_git_provider() {
        return Err(format!(
            "integration '{}' ({}) is not a GitHub or GitLab provider",
            integration.name, integration.id
        ));
    }
    if integration.status != IntegrationStatus::Connected {
        return Err(format!(
            "integration '{}' is not connected; sign in or add an API key first",
            integration.name
        ));
    }

    let secret = state
        .integrations
        .read_secret_async(state, integration_id)
        .await
        .ok()
        .flatten();
    match integration.provider {
        AiProviderKind::Github => {
            if let Some(tok) = secret {
                list_github_repos_http(&integration, &tok).await
            } else {
                list_github_repos_cli(state, &integration).await
            }
        }
        AiProviderKind::Gitlab => {
            if let Some(tok) = secret {
                list_gitlab_repos_http(&integration, &tok).await
            } else {
                list_gitlab_repos_cli(state, &integration).await
            }
        }
        _ => Err("unsupported git provider".into()),
    }
}

/// Create a brand-new remote repository on a connected GitHub or GitLab integration.
pub async fn create_remote_repo(
    state: &AppState,
    integration_id: &str,
    req: CreateRemoteRepoRequest,
) -> Result<GitRepoSummary, String> {
    let integration_id = validate_integration_id(integration_id)?;
    let name = req.name.trim();
    if name.is_empty() {
        return Err("repository name must not be empty".into());
    }
    let integration = state.integrations.get(integration_id)?;
    if !integration.provider.is_git_provider() {
        return Err(format!(
            "integration '{}' ({}) is not a GitHub or GitLab provider",
            integration.name, integration.id
        ));
    }
    if integration.status != IntegrationStatus::Connected {
        return Err(format!(
            "integration '{}' is not connected; sign in or add an API key first",
            integration.name
        ));
    }

    let secret = state
        .integrations
        .read_secret_async(state, integration_id)
        .await
        .ok()
        .flatten();
    match integration.provider {
        AiProviderKind::Github => {
            if let Some(tok) = secret {
                create_github_repo_http(&integration, &tok, &req).await
            } else {
                create_github_repo_cli(state, &integration, &req).await
            }
        }
        AiProviderKind::Gitlab => {
            if let Some(tok) = secret {
                create_gitlab_repo_http(&integration, &tok, &req).await
            } else {
                create_gitlab_repo_cli(state, &integration, &req).await
            }
        }
        _ => Err("unsupported git provider".into()),
    }
}

/// Bootstrap a Git workspace for a new or existing project (`clone`, `create_remote`, or `init_local`).
pub async fn setup_project_git(
    state: &AppState,
    project_name: &str,
    project_description: &str,
    setup: &ProjectGitSetup,
) -> Result<ProjectGitBootstrapResult, String> {
    if let Some(id) = setup.integration_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        validate_integration_id(id)?;
    }
    let requested_branch = setup
        .default_branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let default_branch = requested_branch.unwrap_or("main").to_string();
    validate_git_ref_or_remote(&default_branch, "branch")?;

    let local_dir = resolve_target_workspace_dir(state, project_name, setup.local_path.as_deref())?;
    let local_path_str = local_dir.to_string_lossy().into_owned();

    match setup.mode {
        ProjectGitMode::Clone => {
            // Collect primary + additional URLs (deduped in order; promote first extra URL if remote_url omitted).
            let mut all_urls: Vec<String> = Vec::new();
            if let Some(primary) = setup
                .remote_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                all_urls.push(primary.to_string());
            }
            for raw in &setup.additional_remote_urls {
                let u = raw.trim();
                if !u.is_empty() && !all_urls.iter().any(|existing| existing.eq_ignore_ascii_case(u)) {
                    all_urls.push(u.to_string());
                }
            }
            if all_urls.is_empty() {
                return Err("git.remote_url is required when git.mode is 'clone'".to_string());
            }

            let remote_url = all_urls.remove(0);
            let preferred_int = resolve_preferred_git_integration(
                state,
                setup.integration_id.as_deref(),
                Some(&remote_url),
            )?;
            let bundle = state
                .integrations
                .resolve_git_credentials(preferred_int.as_deref(), false)?;

            if let Some(parent) = local_dir.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("create workspace parent dir {}: {e}", parent.display()))?;
            }

            // Always construct cloned repositories using Clawtree's `.bare` + worktree layout:
            //   <repo_root>/.bare
            //   <repo_root>/.git          (`gitdir: ./.bare`)
            //   <repo_root>/<branch>/     (checked-out primary worktree)
            let cloned = clone_into_bare_worktree(
                &local_dir,
                &remote_url,
                requested_branch,
                &default_branch,
                bundle.as_ref(),
            )
            .await?;

            let worktree_path_str = cloned.worktree_dir.to_string_lossy().into_owned();
            let bare_root_str = cloned.bare_root.to_string_lossy().into_owned();
            let bare_dir_str = cloned.bare_dir.to_string_lossy().into_owned();
            let active_branch = cloned.branch;
            let provider = detect_git_provider(&remote_url, state, preferred_int.as_deref());
            let mut resource = build_repo_resource(provider, &remote_url, preferred_int.as_deref());
            resource
                .metadata
                .insert("git_layout".into(), "bare_worktree".into());
            resource
                .metadata
                .insert("local_path".into(), worktree_path_str.clone());
            resource
                .metadata
                .insert("bare_root".into(), bare_root_str.clone());
            resource
                .metadata
                .insert("bare_dir".into(), bare_dir_str.clone());
            resource
                .metadata
                .insert("branch".into(), active_branch.clone());

            // Clone any additional selected repositories into sibling Clawtree `.bare` worktrees
            // and link each one as a Git resource on the project.
            let mut additional_resources: Vec<ProjectResource> = Vec::new();
            for extra_url in all_urls {
                let extra_int = resolve_preferred_git_integration(
                    state,
                    setup.integration_id.as_deref(),
                    Some(&extra_url),
                )?;
                let extra_bundle = state
                    .integrations
                    .resolve_git_credentials(extra_int.as_deref(), false)?;
                let extra_label = label_from_repo_url(&extra_url);
                let extra_name_hint = extra_label
                    .rsplit('/')
                    .next()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&extra_label);
                let extra_root = resolve_sibling_workspace_dir(
                    state,
                    local_dir.parent(),
                    extra_name_hint,
                )?;
                let extra_cloned = clone_into_bare_worktree(
                    &extra_root,
                    &extra_url,
                    None,
                    &default_branch,
                    extra_bundle.as_ref(),
                )
                .await?;
                let extra_provider =
                    detect_git_provider(&extra_url, state, extra_int.as_deref());
                let mut extra_res =
                    build_repo_resource(extra_provider, &extra_url, extra_int.as_deref());
                extra_res
                    .metadata
                    .insert("git_layout".into(), "bare_worktree".into());
                extra_res.metadata.insert(
                    "local_path".into(),
                    extra_cloned.worktree_dir.to_string_lossy().into_owned(),
                );
                extra_res.metadata.insert(
                    "bare_root".into(),
                    extra_cloned.bare_root.to_string_lossy().into_owned(),
                );
                extra_res.metadata.insert(
                    "bare_dir".into(),
                    extra_cloned.bare_dir.to_string_lossy().into_owned(),
                );
                extra_res
                    .metadata
                    .insert("branch".into(), extra_cloned.branch);
                additional_resources.push(extra_res);
            }

            let mut meta = BTreeMap::new();
            meta.insert("git_provider".into(), provider.as_str().into());
            meta.insert("git_remote_url".into(), remote_url.clone());
            meta.insert("git_default_branch".into(), active_branch.clone());
            meta.insert("git_layout".into(), "bare_worktree".into());
            meta.insert("git_bare_root".into(), bare_root_str);
            meta.insert("git_bare_dir".into(), bare_dir_str);
            meta.insert("git_local_path".into(), worktree_path_str.clone());
            if let Some(int_id) = preferred_int {
                meta.insert("git_integration_id".into(), int_id);
            }

            Ok(ProjectGitBootstrapResult {
                local_path: worktree_path_str.clone(),
                linked_resource: Some(resource),
                additional_resources,
                metadata: meta,
                operation: GitOperationResponse {
                    ok: true,
                    operation: "clone".into(),
                    local_path: worktree_path_str,
                    branch: Some(active_branch),
                    remote: Some("origin".into()),
                    stdout: cloned.stdout,
                    stderr: cloned.stderr,
                    exit_code: 0,
                },
            })
        }

        ProjectGitMode::CreateRemote => {
            let integration = resolve_required_git_integration(state, setup.integration_id.as_deref())?;
            let repo_name = setup
                .repo_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .unwrap_or_else(|| metrodeck_protocol::slugify_name(project_name, "project"));

            let created_repo = create_remote_repo(
                state,
                &integration.id,
                CreateRemoteRepoRequest {
                    name: repo_name,
                    description: project_description.to_string(),
                    private: setup.private,
                    namespace: setup.namespace.clone(),
                    auto_init: false,
                },
            )
            .await?;

            let bundle = state
                .integrations
                .resolve_git_credentials(Some(&integration.id), false)?;

            std::fs::create_dir_all(&local_dir)
                .map_err(|e| format!("create workspace dir {}: {e}", local_dir.display()))?;

            init_local_repo_dir(
                &local_dir,
                project_name,
                project_description,
                &default_branch,
                setup.create_readme,
                bundle.as_ref(),
            )
            .await?;

            validate_git_remote_url(&created_repo.clone_url)?;
            let add_remote = run_git_cmd(
                Some(&local_dir),
                &["remote", "add", "--", "origin", &created_repo.clone_url],
                bundle.as_ref(),
            )
            .await?;
            if !add_remote.ok {
                return Err(format!(
                    "git remote add origin failed: {}",
                    first_non_empty(&add_remote.stderr, &add_remote.stdout)
                ));
            }

            let mut push_stdout = String::new();
            let mut push_stderr = String::new();
            if setup.push_initial_commit && has_any_commit(&local_dir).await {
                let push_out = run_git_cmd(
                    Some(&local_dir),
                    &["push", "-u", "--", "origin", &default_branch],
                    bundle.as_ref(),
                )
                .await?;
                if !push_out.ok {
                    return Err(format!(
                        "created remote repo '{}' at {}, but initial push failed: {}",
                        created_repo.full_name,
                        created_repo.clone_url,
                        first_non_empty(&push_out.stderr, &push_out.stdout)
                    ));
                }
                push_stdout = push_out.stdout;
                push_stderr = push_out.stderr;
            }

            let provider = created_repo.provider;
            let resource = build_repo_resource(
                provider,
                &created_repo.clone_url,
                Some(&integration.id),
            );

            let mut meta = BTreeMap::new();
            meta.insert("git_provider".into(), provider.as_str().into());
            meta.insert("git_integration_id".into(), integration.id.clone());
            meta.insert("git_remote_url".into(), created_repo.clone_url.clone());
            meta.insert("git_repo_full_name".into(), created_repo.full_name.clone());
            if let Some(html) = created_repo.html_url {
                meta.insert("git_html_url".into(), html);
            }
            meta.insert("git_default_branch".into(), default_branch.clone());
            meta.insert("git_local_path".into(), local_path_str.clone());

            Ok(ProjectGitBootstrapResult {
                local_path: local_path_str.clone(),
                linked_resource: Some(resource),
                additional_resources: Vec::new(),
                metadata: meta,
                operation: GitOperationResponse {
                    ok: true,
                    operation: "create_remote".into(),
                    local_path: local_path_str,
                    branch: Some(default_branch),
                    remote: Some("origin".into()),
                    stdout: push_stdout,
                    stderr: push_stderr,
                    exit_code: 0,
                },
            })
        }

        ProjectGitMode::InitLocal => {
            let remote_url = match setup
                .remote_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(raw_url) => Some(validate_git_remote_url(raw_url)?.to_string()),
                None => None,
            };

            let preferred_int = resolve_preferred_git_integration(
                state,
                setup.integration_id.as_deref(),
                remote_url.as_deref(),
            )?;
            let bundle = state
                .integrations
                .resolve_git_credentials(preferred_int.as_deref(), false)?;

            std::fs::create_dir_all(&local_dir)
                .map_err(|e| format!("create workspace dir {}: {e}", local_dir.display()))?;

            init_local_repo_dir(
                &local_dir,
                project_name,
                project_description,
                &default_branch,
                setup.create_readme,
                bundle.as_ref(),
            )
            .await?;

            let mut linked_resource = None;
            let mut meta = BTreeMap::new();
            meta.insert("git_default_branch".into(), default_branch.clone());
            meta.insert("git_local_path".into(), local_path_str.clone());
            if let Some(ref int_id) = preferred_int {
                meta.insert("git_integration_id".into(), int_id.clone());
            }

            if let Some(url) = remote_url {
                let _ = run_git_cmd(Some(&local_dir), &["remote", "remove", "origin"], None).await;
                let add_remote = run_git_cmd(
                    Some(&local_dir),
                    &["remote", "add", "--", "origin", &url],
                    bundle.as_ref(),
                )
                .await?;
                if !add_remote.ok {
                    return Err(format!(
                        "git remote add origin failed: {}",
                        first_non_empty(&add_remote.stderr, &add_remote.stdout)
                    ));
                }
                let provider = detect_git_provider(&url, state, preferred_int.as_deref());
                meta.insert("git_provider".into(), provider.as_str().into());
                meta.insert("git_remote_url".into(), url.clone());
                linked_resource = Some(build_repo_resource(
                    provider,
                    &url,
                    preferred_int.as_deref(),
                ));
            } else {
                meta.insert("git_provider".into(), GitProviderKind::Generic.as_str().into());
            }

            Ok(ProjectGitBootstrapResult {
                local_path: local_path_str.clone(),
                linked_resource,
                additional_resources: Vec::new(),
                metadata: meta,
                operation: GitOperationResponse {
                    ok: true,
                    operation: "init_local".into(),
                    local_path: local_path_str,
                    branch: Some(default_branch),
                    remote: None,
                    stdout: "Initialized local Git repository".into(),
                    stderr: String::new(),
                    exit_code: 0,
                },
            })
        }
    }
}

/// Hook up an existing project to Git and persist its updated `workspace_seed`, `resources`, and `metadata`.
pub async fn project_git_init(
    state: &AppState,
    project_id: &str,
    setup: ProjectGitSetup,
) -> Result<(Project, GitOperationResponse, i64), String> {
    let mut project = state
        .store
        .get_project(project_id)
        .map_err(|e| e.to_string())?;

    let boot = setup_project_git(state, &project.name, &project.description, &setup).await?;
    project.workspace_seed = Some(boot.local_path.clone());
    for (k, v) in boot.metadata {
        project.metadata.insert(k, v);
    }
    if let Some(res) = boot.linked_resource {
        if !project.resources.iter().any(|r| r.target == res.target) {
            project.resources.push(res);
        }
    }
    for res in boot.additional_resources {
        if !project.resources.iter().any(|r| r.target == res.target) {
            project.resources.push(res);
        }
    }

    let (updated, seq) = state
        .store
        .update_project(project)
        .map_err(|e| e.to_string())?;

    let _ = state.store.append_event(
        "project.git_initialized",
        Some(updated.id.clone()),
        Some(updated.id.clone()),
        serde_json::to_value(&boot.operation).unwrap_or(Value::Null),
    );

    Ok((updated, boot.operation, seq))
}

// -----------------------------------------------------------------------------
// Agent-Facing Git Resource Management (Link, Add/Clone, List, Unlink, Discover)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize)]
pub struct LinkGitResourceRequest {
    /// Repository URL (https/ssh/file) or local path to link. Also accepts `url` alias.
    #[serde(default, alias = "url", alias = "remote_url")]
    pub target: String,
    /// Optional display label (auto-derived as `owner/repo` when omitted).
    #[serde(default)]
    pub label: Option<String>,
    /// Optional explicit resource kind (`github_repo`, `gitlab_repo`, `git_repo`, etc.).
    #[serde(default)]
    pub kind: Option<ProjectResourceKind>,
    /// Optional connected GitHub/GitLab integration ID to use for credentials.
    #[serde(default)]
    pub integration_id: Option<String>,
    /// When true and `target` is a remote Git URL, also clone it into a Clawtree-style `.bare` worktree.
    #[serde(default)]
    pub clone: bool,
    /// Optional destination folder when `clone: true` (defaults to `<workspaces_dir>/<repo_slug>`).
    #[serde(default)]
    pub local_path: Option<String>,
    /// Optional branch to check out when `clone: true`.
    #[serde(default)]
    pub default_branch: Option<String>,
    /// Additional metadata key-value pairs to store on the linked resource.
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct AddGitRepoRequest {
    /// `"clone"` (default when `remote_url` is set), `"create_remote"`, or `"link_only"`.
    #[serde(default)]
    pub mode: Option<String>,
    /// Existing Git repository URL to clone or link.
    #[serde(default, alias = "url", alias = "target")]
    pub remote_url: Option<String>,
    /// Repository name when `mode == "create_remote"`.
    #[serde(default)]
    pub repo_name: Option<String>,
    /// Optional repository description when creating a new remote repo.
    #[serde(default)]
    pub description: Option<String>,
    /// Create private remote repo (defaults to true).
    #[serde(default = "default_private_true")]
    pub private: bool,
    /// Optional GitHub org or GitLab group namespace when creating a remote repo.
    #[serde(default)]
    pub namespace: Option<String>,
    /// Optional connected GitHub/GitLab integration ID.
    #[serde(default)]
    pub integration_id: Option<String>,
    /// Optional custom label on the project resource.
    #[serde(default)]
    pub label: Option<String>,
    /// Optional destination directory for the cloned/initialized repository.
    #[serde(default)]
    pub local_path: Option<String>,
    /// Optional branch name (defaults to remote HEAD when cloning, or `"main"` when creating).
    #[serde(default)]
    pub default_branch: Option<String>,
    /// Create initial README.md + commit when `mode == "create_remote"`.
    #[serde(default = "default_private_true")]
    pub create_readme: bool,
    /// Push initial commit when `mode == "create_remote"`.
    #[serde(default = "default_private_true")]
    pub push_initial_commit: bool,
}

fn default_private_true() -> bool {
    true
}

fn is_git_resource_kind(kind: &ProjectResourceKind) -> bool {
    matches!(
        kind,
        ProjectResourceKind::GithubRepo
            | ProjectResourceKind::GitlabRepo
            | ProjectResourceKind::GitRepo
    )
}

/// List linked Git repositories/resources on a project alongside connected GitHub/GitLab integrations.
pub fn project_list_git_resources(
    state: &AppState,
    project_id: &str,
    include_all_resources: bool,
) -> Result<Value, String> {
    let project = state
        .store
        .get_project(project_id)
        .map_err(|e| format!("project '{project_id}' not found: {e}"))?;

    let resources: Vec<&ProjectResource> = project
        .resources
        .iter()
        .filter(|r| include_all_resources || is_git_resource_kind(&r.kind))
        .collect();

    let git_integrations: Vec<Value> = state
        .store
        .list_connected_git_integrations()
        .unwrap_or_default()
        .into_iter()
        .map(|i| {
            json!({
                "id": i.id,
                "name": i.name,
                "provider": i.provider.as_str(),
                "hostname": integration_hostname(&i),
                "account_label": i.account_label,
                "is_default": i.is_default,
            })
        })
        .collect();

    Ok(json!({
        "ok": true,
        "project_id": project.id,
        "project_name": project.name,
        "workspace_seed": project.workspace_seed,
        "primary_remote_url": project.metadata.get("git_remote_url"),
        "resources": resources,
        "connected_git_integrations": git_integrations,
    }))
}

/// Link an existing Git repository (or resource) to a project, optionally cloning it into a
/// Clawtree-style `.bare` worktree so agents can immediately work across it too.
pub async fn project_link_git_resource(
    state: &AppState,
    project_id: &str,
    req: LinkGitResourceRequest,
) -> Result<(Project, ProjectResource, Option<GitOperationResponse>, i64), String> {
    let target = req.target.trim().to_string();
    if target.is_empty() {
        return Err("target (or url) is required to link a git resource".into());
    }
    if target.starts_with('-')
        || target.contains("://")
        || target.starts_with("git@")
        || target.to_ascii_lowercase().starts_with("ext::")
        || target.to_ascii_lowercase().starts_with("fd::")
    {
        validate_git_remote_url(&target)?;
    }
    if let Some(id) = req.integration_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        validate_integration_id(id)?;
    }
    crate::routes::api::validate_workspace_seed(state, &target)?;
    if let Some(ref lp) = req.local_path {
        let trimmed = lp.trim();
        if !trimmed.is_empty() {
            crate::routes::api::validate_workspace_seed(state, trimmed)?;
        }
    }
    for key in ["local_path", "bare_root", "bare_dir"] {
        if let Some(val) = req.metadata.get(key).map(|s| s.trim()).filter(|s| !s.is_empty()) {
            crate::routes::api::validate_workspace_seed(state, val)?;
        }
    }
    if let Some(b) = req.default_branch.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        validate_git_ref_or_remote(b, "branch")?;
    }

    let project = state
        .store
        .get_project(project_id)
        .map_err(|e| format!("project '{project_id}' not found: {e}"))?;

    let preferred_int = resolve_preferred_git_integration(
        state,
        req.integration_id.as_deref(),
        Some(&target),
    )?;
    let provider = detect_git_provider(&target, state, preferred_int.as_deref());
    let kind = req.kind.clone().unwrap_or(match provider {
        GitProviderKind::Github => ProjectResourceKind::GithubRepo,
        GitProviderKind::Gitlab => ProjectResourceKind::GitlabRepo,
        GitProviderKind::Generic => ProjectResourceKind::GitRepo,
    });
    let derived_label = label_from_repo_url(&target);
    let label = req
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| derived_label.clone());

    // Preserve existing resource ID & metadata if the same target is already linked (idempotent upsert).
    let existing = project
        .resources
        .iter()
        .find(|r| r.target.eq_ignore_ascii_case(&target))
        .cloned();
    let mut metadata = existing
        .as_ref()
        .map(|r| r.metadata.clone())
        .unwrap_or_default();
    metadata.insert("provider".into(), provider.as_str().into());
    if let Some(ref int_id) = preferred_int {
        metadata.insert("integration_id".into(), int_id.clone());
    }
    for (k, v) in req.metadata {
        metadata.insert(k, v);
    }

    let mut clone_op: Option<GitOperationResponse> = None;

    if req.clone {
        let bundle = state
            .integrations
            .resolve_git_credentials(preferred_int.as_deref(), false)?;
        let requested_branch = req
            .default_branch
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let fallback_branch = requested_branch.unwrap_or("main");

        let repo_name_hint = label
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or(&label);
        let local_root = resolve_target_workspace_dir(
            state,
            repo_name_hint,
            req.local_path.as_deref(),
        )?;
        if let Some(parent) = local_root.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create parent dir {}: {e}", parent.display()))?;
        }

        let cloned = clone_into_bare_worktree(
            &local_root,
            &target,
            requested_branch,
            fallback_branch,
            bundle.as_ref(),
        )
        .await?;

        let wt_path = cloned.worktree_dir.to_string_lossy().into_owned();
        metadata.insert("git_layout".into(), "bare_worktree".into());
        metadata.insert("local_path".into(), wt_path.clone());
        metadata.insert(
            "bare_root".into(),
            cloned.bare_root.to_string_lossy().into_owned(),
        );
        metadata.insert(
            "bare_dir".into(),
            cloned.bare_dir.to_string_lossy().into_owned(),
        );
        metadata.insert("branch".into(), cloned.branch.clone());

        clone_op = Some(GitOperationResponse {
            ok: true,
            operation: "clone".into(),
            local_path: wt_path,
            branch: Some(cloned.branch),
            remote: Some("origin".into()),
            stdout: cloned.stdout,
            stderr: cloned.stderr,
            exit_code: 0,
        });
    } else if Path::new(&target).is_dir() {
        // Linking an existing local repository path: record local_path & detected origin URL if available.
        let abs = std::fs::canonicalize(&target).unwrap_or_else(|_| PathBuf::from(&target));
        metadata.insert("local_path".into(), abs.to_string_lossy().into_owned());
        if let Ok(rem) = run_git_cmd(Some(&abs), &["remote", "get-url", "origin"], None).await {
            if rem.ok && !rem.stdout.trim().is_empty() {
                metadata.insert("remote_url".into(), rem.stdout.trim().to_string());
            }
        }
        if let Some(branch) = current_branch(&abs).await {
            metadata.insert("branch".into(), branch);
        }
    }

    let resource = ProjectResource {
        id: existing
            .map(|r| r.id)
            .unwrap_or_else(|| metrodeck_protocol::unique_id(&label, "repo")),
        kind,
        label,
        target,
        metadata,
    };

    let (updated, seq) = state
        .store
        .link_project_resource(project_id, resource.clone())
        .map_err(|e| e.to_string())?;

    let _ = state.store.append_event(
        "project.git_resource_linked",
        Some(updated.id.clone()),
        Some(updated.id.clone()),
        json!({
            "resource": resource,
            "cloned": clone_op.is_some(),
        }),
    );

    Ok((updated, resource, clone_op, seq))
}

/// Add another Git repository to a project: either clone an existing repo into a `.bare` worktree,
/// create a new remote GitHub/GitLab repo and link it, or link-only.
pub async fn project_add_git_repo(
    state: &AppState,
    project_id: &str,
    req: AddGitRepoRequest,
) -> Result<(Project, ProjectResource, Option<GitOperationResponse>, i64), String> {
    let mode = req
        .mode
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if req
                .remote_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_some()
            {
                "clone".into()
            } else {
                "create_remote".into()
            }
        });

    match mode.as_str() {
        "link" | "link_only" => {
            let url = req
                .remote_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "remote_url is required for link_only mode".to_string())?
                .to_string();
            project_link_git_resource(
                state,
                project_id,
                LinkGitResourceRequest {
                    target: url,
                    label: req.label,
                    kind: None,
                    integration_id: req.integration_id,
                    clone: false,
                    local_path: None,
                    default_branch: req.default_branch,
                    metadata: BTreeMap::new(),
                },
            )
            .await
        }
        "clone" => {
            let url = req
                .remote_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "remote_url is required for clone mode".to_string())?
                .to_string();
            project_link_git_resource(
                state,
                project_id,
                LinkGitResourceRequest {
                    target: url,
                    label: req.label,
                    kind: None,
                    integration_id: req.integration_id,
                    clone: true,
                    local_path: req.local_path,
                    default_branch: req.default_branch,
                    metadata: BTreeMap::new(),
                },
            )
            .await
        }
        "create_remote" | "create" => {
            let repo_name = req
                .repo_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "repo_name is required when mode is 'create_remote'".to_string())?
                .to_string();
            let integration =
                resolve_required_git_integration(state, req.integration_id.as_deref())?;
            let description = req.description.unwrap_or_default();
            let created = create_remote_repo(
                state,
                &integration.id,
                CreateRemoteRepoRequest {
                    name: repo_name.clone(),
                    description: description.clone(),
                    private: req.private,
                    namespace: req.namespace,
                    auto_init: false,
                },
            )
            .await?;

            let default_branch = req
                .default_branch
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("main")
                .to_string();
            validate_git_ref_or_remote(&default_branch, "branch")?;
            validate_git_ref_or_remote(&default_branch, "branch")?;
            let bundle = state
                .integrations
                .resolve_git_credentials(Some(&integration.id), false)?;

            let local_root = resolve_target_workspace_dir(
                state,
                &repo_name,
                req.local_path.as_deref(),
            )?;
            let cloned = clone_into_bare_worktree(
                &local_root,
                &created.clone_url,
                Some(&default_branch),
                &default_branch,
                bundle.as_ref(),
            )
            .await?;

            if req.create_readme {
                let wt = &cloned.worktree_dir;
                let readme_path = wt.join("README.md");
                if !readme_path.exists() {
                    let desc = if description.trim().is_empty() {
                        "Managed by metrodeck."
                    } else {
                        description.trim()
                    };
                    let _ = std::fs::write(&readme_path, format!("# {repo_name}\n\n{desc}\n"));
                }
                let _ = run_git_cmd(Some(wt), &["add", "-A"], bundle.as_ref()).await;
                if !has_any_commit(wt).await {
                    let _ = run_git_cmd(
                        Some(wt),
                        &["commit", "-m", "Initial commit"],
                        bundle.as_ref(),
                    )
                    .await;
                }
                if req.push_initial_commit && has_any_commit(wt).await {
                    let push = run_git_cmd(
                        Some(wt),
                        &["push", "-u", "--", "origin", &default_branch],
                        bundle.as_ref(),
                    )
                    .await?;
                    if !push.ok {
                        return Err(format!(
                            "created remote repo '{}' at {}, but initial push failed: {}",
                            created.full_name,
                            created.clone_url,
                            first_non_empty(&push.stderr, &push.stdout)
                        ));
                    }
                }
            }

            let wt_str = cloned.worktree_dir.to_string_lossy().into_owned();
            let mut extra_meta = BTreeMap::new();
            extra_meta.insert("git_layout".into(), "bare_worktree".into());
            extra_meta.insert("local_path".into(), wt_str.clone());
            extra_meta.insert(
                "bare_root".into(),
                cloned.bare_root.to_string_lossy().into_owned(),
            );
            extra_meta.insert(
                "bare_dir".into(),
                cloned.bare_dir.to_string_lossy().into_owned(),
            );
            extra_meta.insert("branch".into(), default_branch.clone());
            extra_meta.insert("full_name".into(), created.full_name.clone());
            if let Some(html) = created.html_url {
                extra_meta.insert("html_url".into(), html);
            }

            let (updated, resource, _, seq) = project_link_git_resource(
                state,
                project_id,
                LinkGitResourceRequest {
                    target: created.clone_url,
                    label: req.label.or(Some(created.full_name)),
                    kind: Some(match created.provider {
                        GitProviderKind::Github => ProjectResourceKind::GithubRepo,
                        GitProviderKind::Gitlab => ProjectResourceKind::GitlabRepo,
                        GitProviderKind::Generic => ProjectResourceKind::GitRepo,
                    }),
                    integration_id: Some(integration.id),
                    clone: false,
                    local_path: None,
                    default_branch: Some(default_branch.clone()),
                    metadata: extra_meta,
                },
            )
            .await?;

            let op = GitOperationResponse {
                ok: true,
                operation: "create_remote".into(),
                local_path: wt_str,
                branch: Some(default_branch),
                remote: Some("origin".into()),
                stdout: cloned.stdout,
                stderr: cloned.stderr,
                exit_code: 0,
            };
            Ok((updated, resource, Some(op), seq))
        }
        other => Err(format!(
            "unsupported git add_repo mode '{other}'; expected 'clone', 'create_remote', or 'link_only'"
        )),
    }
}

/// Unlink a Git resource from a project by resource ID, target URL, or label.
pub fn project_unlink_git_resource(
    state: &AppState,
    project_id: &str,
    resource_id_or_target: &str,
) -> Result<(Project, String, i64), String> {
    let needle = resource_id_or_target.trim();
    if needle.is_empty() {
        return Err("resource_id (or target URL / label) is required".into());
    }
    let project = state
        .store
        .get_project(project_id)
        .map_err(|e| format!("project '{project_id}' not found: {e}"))?;

    let matched = project
        .resources
        .iter()
        .find(|r| {
            r.id == needle
                || r.target.eq_ignore_ascii_case(needle)
                || r.label.eq_ignore_ascii_case(needle)
        })
        .ok_or_else(|| format!("no linked resource matching '{needle}' on project '{project_id}'"))?;
    let matched_id = matched.id.clone();

    let (updated, seq) = state
        .store
        .unlink_project_resource(project_id, &matched_id)
        .map_err(|e| e.to_string())?;
    Ok((updated, matched_id, seq))
}

/// List remote repositories accessible via a specific connected GitHub/GitLab integration
/// (or across all connected Git integrations when `integration_id` is omitted).
pub async fn list_connected_remote_repos(
    state: &AppState,
    integration_id: Option<&str>,
) -> Result<Value, String> {
    let targets = if let Some(id) = integration_id.map(str::trim).filter(|s| !s.is_empty()) {
        vec![state.integrations.get(id)?]
    } else {
        state
            .store
            .list_connected_git_integrations()
            .map_err(|e| e.to_string())?
    };

    if targets.is_empty() {
        return Ok(json!({
            "ok": true,
            "repos": [],
            "note": "No connected GitHub or GitLab integrations found. Connect one under Configuration -> Integrations."
        }));
    }

    let mut all_repos: Vec<Value> = Vec::new();
    let mut errors: Vec<Value> = Vec::new();
    for intg in targets {
        match list_remote_repos(state, &intg.id).await {
            Ok(repos) => {
                for r in repos {
                    let mut v = serde_json::to_value(&r).unwrap_or(Value::Null);
                    if let Some(obj) = v.as_object_mut() {
                        obj.insert("integration_id".into(), json!(intg.id));
                        obj.insert("integration_name".into(), json!(intg.name));
                    }
                    all_repos.push(v);
                }
            }
            Err(e) => {
                errors.push(json!({
                    "integration_id": intg.id,
                    "name": intg.name,
                    "error": e,
                }));
            }
        }
    }

    Ok(json!({
        "ok": true,
        "repos": all_repos,
        "errors": errors,
    }))
}

fn normalize_git_url_key(url: &str) -> String {
    url.trim()
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .to_ascii_lowercase()
}

fn canonical_path_key(path: &Path) -> String {
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

fn resolve_resource_repo_dir(resource: &ProjectResource) -> Option<PathBuf> {
    let default_branch = resource
        .metadata
        .get("branch")
        .or_else(|| resource.metadata.get("default_branch"))
        .map(String::as_str);

    for candidate in [
        resource.metadata.get("local_path").map(String::as_str),
        resource.metadata.get("bare_root").map(String::as_str),
        (!looks_like_remote_git_url(&resource.target)).then_some(resource.target.as_str()),
    ]
    .into_iter()
    .flatten()
    {
        let p = Path::new(candidate.trim());
        if p.is_dir() {
            return Some(resolve_bare_root_to_worktree(p, default_branch));
        }
    }
    None
}

async fn inspect_repo_git_status(
    state: &AppState,
    resource_id: Option<String>,
    label: String,
    is_primary: bool,
    repo_dir_opt: Option<PathBuf>,
    fallback_local_path: Option<String>,
    fallback_remote_url: Option<String>,
    fallback_provider: Option<GitProviderKind>,
    integration_id: Option<String>,
    pre_error: Option<String>,
) -> ProjectRepoGitStatus {
    let Some(repo_dir) = repo_dir_opt else {
        return ProjectRepoGitStatus {
            resource_id,
            label,
            is_primary,
            configured: false,
            local_path: fallback_local_path,
            branch: None,
            remote_name: None,
            remote_url: fallback_remote_url,
            provider: fallback_provider,
            integration_id,
            ahead: 0,
            behind: 0,
            dirty: false,
            changed_files: Vec::new(),
            last_commit: None,
            error: pre_error,
        };
    };

    let repo_str = repo_dir.to_string_lossy().into_owned();
    let check = match run_git_cmd(Some(&repo_dir), &["rev-parse", "--is-inside-work-tree"], None).await
    {
        Ok(c) => c,
        Err(e) => {
            return ProjectRepoGitStatus {
                resource_id,
                label,
                is_primary,
                configured: false,
                local_path: Some(repo_str),
                branch: None,
                remote_name: None,
                remote_url: fallback_remote_url,
                provider: fallback_provider,
                integration_id,
                ahead: 0,
                behind: 0,
                dirty: false,
                changed_files: Vec::new(),
                last_commit: None,
                error: Some(e),
            };
        }
    };

    if !check.ok || check.stdout.trim() != "true" {
        return ProjectRepoGitStatus {
            resource_id,
            label,
            is_primary,
            configured: false,
            local_path: Some(repo_str),
            branch: None,
            remote_name: None,
            remote_url: fallback_remote_url,
            provider: fallback_provider,
            integration_id,
            ahead: 0,
            behind: 0,
            dirty: false,
            changed_files: Vec::new(),
            last_commit: None,
            error: pre_error,
        };
    }

    let status_out = match run_git_cmd(
        Some(&repo_dir),
        &["status", "--porcelain=v2", "--branch"],
        None,
    )
    .await
    {
        Ok(o) => o,
        Err(e) => {
            return ProjectRepoGitStatus {
                resource_id,
                label,
                is_primary,
                configured: true,
                local_path: Some(repo_str),
                branch: None,
                remote_name: None,
                remote_url: fallback_remote_url,
                provider: fallback_provider,
                integration_id,
                ahead: 0,
                behind: 0,
                dirty: false,
                changed_files: Vec::new(),
                last_commit: None,
                error: Some(e),
            };
        }
    };

    let mut branch: Option<String> = None;
    let mut ahead: u32 = 0;
    let mut behind: u32 = 0;
    let mut changed_files: Vec<String> = Vec::new();

    for line in status_out.stdout.lines() {
        if let Some(rest) = line.strip_prefix("# branch.head ") {
            let b = rest.trim();
            if b != "(detached)" {
                branch = Some(b.to_string());
            } else {
                branch = Some("HEAD (detached)".into());
            }
        } else if let Some(rest) = line.strip_prefix("# branch.ab ") {
            for part in rest.split_whitespace() {
                if let Some(a) = part.strip_prefix('+') {
                    ahead = a.parse().unwrap_or(0);
                } else if let Some(b) = part.strip_prefix('-') {
                    behind = b.parse().unwrap_or(0);
                }
            }
        } else if !line.starts_with('#') && !line.trim().is_empty() {
            if let Some(path) = line.split_whitespace().last() {
                changed_files.push(path.to_string());
            }
        }
    }

    let remote_url = match run_git_cmd(Some(&repo_dir), &["remote", "get-url", "origin"], None).await
    {
        Ok(r) if r.ok && !r.stdout.trim().is_empty() => Some(r.stdout.trim().to_string()),
        _ => fallback_remote_url,
    };

    let last_commit = match run_git_cmd(Some(&repo_dir), &["log", "-1", "--oneline"], None).await {
        Ok(c) if c.ok && !c.stdout.trim().is_empty() => Some(c.stdout.trim().to_string()),
        _ => None,
    };

    let provider = remote_url
        .as_deref()
        .map(|u| detect_git_provider(u, state, integration_id.as_deref()))
        .or(fallback_provider);

    ProjectRepoGitStatus {
        resource_id,
        label,
        is_primary,
        configured: true,
        local_path: Some(repo_str),
        branch,
        remote_name: remote_url.as_ref().map(|_| "origin".to_string()),
        remote_url,
        provider,
        integration_id,
        ahead,
        behind,
        dirty: !changed_files.is_empty(),
        changed_files,
        last_commit,
        error: None,
    }
}

async fn resolve_target_repo_for_op(
    state: &AppState,
    project: &Project,
    resource_id: Option<&str>,
    explicit_integration_id: Option<&str>,
) -> Result<(PathBuf, Option<GitCredentialBundle>), String> {
    if let Some(rid) = resource_id.map(str::trim).filter(|s| !s.is_empty()) {
        let res = project
            .resources
            .iter()
            .find(|r| {
                is_git_resource_kind(&r.kind)
                    && (r.id == rid
                        || r.label.eq_ignore_ascii_case(rid)
                        || r.target.eq_ignore_ascii_case(rid))
            })
            .ok_or_else(|| {
                format!(
                    "linked Git repository resource '{}' not found on project '{}'",
                    rid, project.name
                )
            })?;

        let repo_dir = resolve_resource_repo_dir(res).ok_or_else(|| {
            format!(
                "linked Git repository '{}' has no local checkout path on this host",
                res.label
            )
        })?;
        let check =
            run_git_cmd(Some(&repo_dir), &["rev-parse", "--is-inside-work-tree"], None).await?;
        if !check.ok || check.stdout.trim() != "true" {
            return Err(format!(
                "linked repository '{}' ({}) is not a valid Git working tree",
                res.label,
                repo_dir.display()
            ));
        }
        let pref_int = explicit_integration_id
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                res.metadata
                    .get("integration_id")
                    .map(String::as_str)
                    .filter(|s| !s.trim().is_empty())
            });
        let bundle = resolve_bundle_for_project(state, project, pref_int)?;
        return Ok((repo_dir, bundle));
    }

    let repo_dir = require_project_git_repo(state, project).await?;
    let bundle = resolve_bundle_for_project(state, project, explicit_integration_id)?;
    Ok((repo_dir, bundle))
}

/// Inspect Git repository status for a project workspace (primary repo + all linked Git resources).
pub async fn project_git_status(
    state: &AppState,
    project_id: &str,
) -> Result<GitStatusResponse, String> {
    let project = state
        .store
        .get_project(project_id)
        .map_err(|e| e.to_string())?;

    let mut auto_clone_error: Option<String> = None;
    let local_path = match ensure_project_repo_cloned_for_host(state, &project).await {
        Ok(p) => p,
        Err(e) => {
            tracing::debug!(project_id = %project.id, error = %e, "auto-clone of synced project repo unavailable");
            auto_clone_error = Some(e);
            resolve_project_repo_dir_for_state(state, &project)
        }
    };

    let primary_remote_fallback = extract_project_remote_url(&project);
    let primary_provider_fallback = project
        .metadata
        .get("git_provider")
        .and_then(|s| parse_git_provider(s));
    let primary_integration_id = project.metadata.get("git_integration_id").cloned();

    // Match primary repo against linked resources to preserve its resource_id & label if linked.
    let primary_canon_path = local_path.as_deref().map(canonical_path_key);
    let primary_norm_url = primary_remote_fallback
        .as_deref()
        .map(normalize_git_url_key);
    let matched_primary_resource = project.resources.iter().find(|r| {
        if !is_git_resource_kind(&r.kind) {
            return false;
        }
        let path_match = primary_canon_path.as_deref().is_some_and(|pk| {
            resolve_resource_repo_dir(r)
                .map(|p| canonical_path_key(&p) == pk)
                .unwrap_or(false)
        });
        let url_match = primary_norm_url.as_deref().is_some_and(|uk| {
            let r_url = r
                .metadata
                .get("remote_url")
                .map(String::as_str)
                .unwrap_or(r.target.as_str());
            looks_like_remote_git_url(r_url) && normalize_git_url_key(r_url) == uk
        });
        path_match || url_match
    });

    let primary_label = matched_primary_resource
        .map(|r| r.label.clone())
        .or_else(|| {
            primary_remote_fallback
                .as_deref()
                .map(label_from_repo_url)
        })
        .unwrap_or_else(|| project.name.clone());

    let primary_status = inspect_repo_git_status(
        state,
        matched_primary_resource.map(|r| r.id.clone()),
        primary_label,
        true,
        local_path.clone(),
        project.workspace_seed.clone(),
        primary_remote_fallback,
        primary_provider_fallback,
        primary_integration_id,
        auto_clone_error,
    )
    .await;

    let mut repos: Vec<ProjectRepoGitStatus> = Vec::new();
    let mut seen_paths: HashSet<String> = HashSet::new();
    let mut seen_urls: HashSet<String> = HashSet::new();

    if let Some(ref lp) = primary_status.local_path {
        seen_paths.insert(canonical_path_key(Path::new(lp)));
    }
    if let Some(ref ru) = primary_status.remote_url {
        seen_urls.insert(normalize_git_url_key(ru));
    }
    if primary_status.configured
        || primary_status.local_path.is_some()
        || primary_status.remote_url.is_some()
    {
        repos.push(primary_status.clone());
    }

    for res in &project.resources {
        if !is_git_resource_kind(&res.kind) {
            continue;
        }
        if matched_primary_resource.is_some_and(|m| m.id == res.id) {
            continue;
        }

        let res_dir = resolve_resource_repo_dir(res);
        let res_remote = res
            .metadata
            .get("remote_url")
            .cloned()
            .or_else(|| looks_like_remote_git_url(&res.target).then(|| res.target.clone()));

        let path_key = res_dir.as_deref().map(canonical_path_key);
        let url_key = res_remote.as_deref().map(normalize_git_url_key);

        if path_key.as_ref().is_some_and(|k| seen_paths.contains(k))
            || url_key.as_ref().is_some_and(|k| seen_urls.contains(k))
        {
            continue;
        }

        let res_provider = res
            .metadata
            .get("provider")
            .and_then(|s| parse_git_provider(s))
            .or(match res.kind {
                ProjectResourceKind::GithubRepo => Some(GitProviderKind::Github),
                ProjectResourceKind::GitlabRepo => Some(GitProviderKind::Gitlab),
                ProjectResourceKind::GitRepo => Some(GitProviderKind::Generic),
                _ => None,
            });
        let res_int_id = res
            .metadata
            .get("integration_id")
            .cloned()
            .or_else(|| project.metadata.get("git_integration_id").cloned());
        let fallback_lp = res.metadata.get("local_path").cloned();

        let status = inspect_repo_git_status(
            state,
            Some(res.id.clone()),
            res.label.clone(),
            false,
            res_dir,
            fallback_lp,
            res_remote,
            res_provider,
            res_int_id,
            None,
        )
        .await;

        if let Some(ref lp) = status.local_path {
            seen_paths.insert(canonical_path_key(Path::new(lp)));
        }
        if let Some(ref ru) = status.remote_url {
            seen_urls.insert(normalize_git_url_key(ru));
        }
        repos.push(status);
    }

    Ok(GitStatusResponse {
        project_id: project.id,
        configured: primary_status.configured,
        local_path: primary_status.local_path,
        branch: primary_status.branch,
        remote_name: primary_status.remote_name,
        remote_url: primary_status.remote_url,
        provider: primary_status.provider,
        integration_id: primary_status.integration_id,
        ahead: primary_status.ahead,
        behind: primary_status.behind,
        dirty: primary_status.dirty,
        changed_files: primary_status.changed_files,
        last_commit: primary_status.last_commit,
        error: primary_status.error,
        repos,
    })
}

/// Run `git fetch` on a project's primary or linked Git repository using isolated GitHub/GitLab credentials.
pub async fn project_git_fetch(
    state: &AppState,
    project_id: &str,
    req: GitFetchRequest,
) -> Result<(GitOperationResponse, i64), String> {
    let project = state
        .store
        .get_project(project_id)
        .map_err(|e| e.to_string())?;
    let (repo_dir, bundle) = resolve_target_repo_for_op(
        state,
        &project,
        req.resource_id.as_deref(),
        req.integration_id.as_deref(),
    )
    .await?;

    let mut args = vec!["fetch"];
    if req.prune {
        args.push("--prune");
    }
    let remote = match req.remote.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(r) => Some(validate_git_ref_or_remote(r, "remote")?),
        None => None,
    };
    if let Some(r) = remote {
        args.push("--");
        args.push(r);
    } else {
        args.push("--all");
    }

    let mut op = run_git_cmd(Some(&repo_dir), &args, bundle.as_ref()).await?;
    op.operation = "fetch".into();
    op.remote = Some(remote.unwrap_or("all").to_string());
    op.branch = current_branch(&repo_dir).await;

    let ev = state
        .store
        .append_event(
            "project.git_fetched",
            Some(project.id.clone()),
            Some(project.id.clone()),
            serde_json::to_value(&op).unwrap_or(Value::Null),
        )
        .map_err(|e| e.to_string())?;

    if !op.ok {
        return Err(format!(
            "git fetch failed (exit {}): {}",
            op.exit_code,
            first_non_empty(&op.stderr, &op.stdout)
        ));
    }
    Ok((op, ev.seq))
}

/// Run `git pull` on a project's primary or linked Git repository using isolated GitHub/GitLab credentials.
pub async fn project_git_pull(
    state: &AppState,
    project_id: &str,
    req: GitPullRequest,
) -> Result<(GitOperationResponse, i64), String> {
    let project = state
        .store
        .get_project(project_id)
        .map_err(|e| e.to_string())?;
    let (repo_dir, bundle) = resolve_target_repo_for_op(
        state,
        &project,
        req.resource_id.as_deref(),
        req.integration_id.as_deref(),
    )
    .await?;

    let mut args = vec!["pull"];
    if req.rebase {
        args.push("--rebase");
    }
    let remote = match req.remote.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(r) => Some(validate_git_ref_or_remote(r, "remote")?),
        None => None,
    };
    let branch = match req.branch.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(b) => Some(validate_git_ref_or_remote(b, "branch")?),
        None => None,
    };
    if let Some(r) = remote {
        args.push("--");
        args.push(r);
        if let Some(b) = branch {
            args.push(b);
        }
    } else if let Some(b) = branch {
        args.push("--");
        args.push("origin");
        args.push(b);
    }

    let mut op = run_git_cmd(Some(&repo_dir), &args, bundle.as_ref()).await?;
    op.operation = "pull".into();
    op.remote = Some(remote.unwrap_or("origin").to_string());
    op.branch = current_branch(&repo_dir).await;

    let ev = state
        .store
        .append_event(
            "project.git_pulled",
            Some(project.id.clone()),
            Some(project.id.clone()),
            serde_json::to_value(&op).unwrap_or(Value::Null),
        )
        .map_err(|e| e.to_string())?;

    if !op.ok {
        return Err(format!(
            "git pull failed (exit {}): {}",
            op.exit_code,
            first_non_empty(&op.stderr, &op.stdout)
        ));
    }
    Ok((op, ev.seq))
}

/// Run `git push` on a project's primary or linked Git repository using isolated GitHub/GitLab credentials.
pub async fn project_git_push(
    state: &AppState,
    project_id: &str,
    req: GitPushRequest,
) -> Result<(GitOperationResponse, i64), String> {
    let project = state
        .store
        .get_project(project_id)
        .map_err(|e| e.to_string())?;
    let (repo_dir, bundle) = resolve_target_repo_for_op(
        state,
        &project,
        req.resource_id.as_deref(),
        req.integration_id.as_deref(),
    )
    .await?;

    let remote = match req.remote.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(r) => validate_git_ref_or_remote(r, "remote")?,
        None => "origin",
    };
    let detected_branch = current_branch(&repo_dir).await;
    let branch = match req.branch.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(b) => Some(validate_git_ref_or_remote(b, "branch")?.to_string()),
        None => detected_branch,
    };

    let mut args = vec!["push"];
    if req.set_upstream {
        args.push("-u");
    }
    if req.force_with_lease {
        args.push("--force-with-lease");
    }
    args.push("--");
    args.push(remote);
    if let Some(ref b) = branch {
        args.push(b.as_str());
    }

    let mut op = run_git_cmd(Some(&repo_dir), &args, bundle.as_ref()).await?;
    op.operation = "push".into();
    op.remote = Some(remote.to_string());
    op.branch = branch;

    let ev = state
        .store
        .append_event(
            "project.git_pushed",
            Some(project.id.clone()),
            Some(project.id.clone()),
            serde_json::to_value(&op).unwrap_or(Value::Null),
        )
        .map_err(|e| e.to_string())?;

    if !op.ok {
        return Err(format!(
            "git push failed (exit {}): {}",
            op.exit_code,
            first_non_empty(&op.stderr, &op.stdout)
        ));
    }
    Ok((op, ev.seq))
}

/// Switch the active GitHub / GitLab integration for a project, a specific linked Git resource,
/// or as the global default for that Git provider, regenerating isolated credentials & auditing.
pub async fn switch_project_git_account(
    state: &AppState,
    project_id: Option<&str>,
    integration_id: &str,
    scope: &str,
    resource_id: Option<&str>,
) -> Result<Value, String> {
    let int_id = validate_integration_id(integration_id)?;
    let mut integration = state.integrations.get(int_id)?;
    if !integration.provider.is_git_provider() {
        return Err(format!(
            "integration '{}' ({}) is not a GitHub or GitLab provider",
            integration.name, integration.id
        ));
    }

    let provider_str = match integration.provider {
        AiProviderKind::Github => "github",
        AiProviderKind::Gitlab => "gitlab",
        _ => "generic",
    };

    let scope_norm = match scope.trim().to_ascii_lowercase().as_str() {
        "" | "project" => "project",
        "default" => "default",
        "resource" => "resource",
        other => {
            return Err(format!(
                "invalid scope '{other}': expected 'project', 'default', or 'resource'"
            ))
        }
    };

    let clean_pid = project_id.map(str::trim).filter(|s| !s.is_empty());
    let clean_rid = resource_id.map(str::trim).filter(|s| !s.is_empty());

    let mut strict_mode = false;
    let mut updated_project_id: Option<String> = clean_pid.map(String::from);
    let mut updated_resource_id: Option<String> = clean_rid.map(String::from);

    if let Some(pid) = clean_pid {
        if let Ok(proj) = state.store.get_project(pid) {
            if let Some(ref iid) = proj.default_infra_id {
                if let Ok(infra) = state.store.get_managed_infra(iid) {
                    if infra.strict_mode {
                        strict_mode = true;
                    }
                }
            }
            if !strict_mode {
                for binding in &proj.infra_bindings {
                    if let Ok(infra) = state.store.get_managed_infra(&binding.infra_id) {
                        if infra.strict_mode {
                            strict_mode = true;
                            break;
                        }
                    }
                }
            }
        }
    }

    match scope_norm {
        "default" => {
            integration.is_default = true;
            integration.updated_at = chrono::Utc::now();
            let (saved, _) = state
                .store
                .upsert_provider_integration(integration.clone())
                .map_err(|e| e.to_string())?;
            integration = saved;
        }
        "resource" => {
            let pid = clean_pid.ok_or_else(|| "project_id is required for scope='resource'".to_string())?;
            let rid = clean_rid.ok_or_else(|| "resource_id is required for scope='resource'".to_string())?;
            let mut project = state
                .store
                .get_project(pid)
                .map_err(|e| format!("project '{pid}' not found: {e}"))?;
            let res = project
                .resources
                .iter_mut()
                .find(|r| {
                    is_git_resource_kind(&r.kind)
                        && (r.id == rid
                            || r.label.eq_ignore_ascii_case(rid)
                            || r.target.eq_ignore_ascii_case(rid))
                })
                .ok_or_else(|| format!("linked git resource '{rid}' not found on project '{pid}'"))?;
            res.metadata
                .insert("integration_id".into(), integration.id.clone());
            res.metadata.insert("provider".into(), provider_str.into());
            updated_resource_id = Some(res.id.clone());
            updated_project_id = Some(project.id.clone());
            state
                .store
                .update_project(project)
                .map_err(|e| e.to_string())?;
        }
        _ => {
            let pid = clean_pid.ok_or_else(|| "project_id is required for scope='project'".to_string())?;
            let mut project = state
                .store
                .get_project(pid)
                .map_err(|e| format!("project '{pid}' not found: {e}"))?;
            project
                .metadata
                .insert("git_integration_id".into(), integration.id.clone());
            project
                .metadata
                .insert("git_provider".into(), provider_str.into());
            if let Some(rid) = clean_rid {
                if let Some(res) = project.resources.iter_mut().find(|r| {
                    is_git_resource_kind(&r.kind)
                        && (r.id == rid
                            || r.label.eq_ignore_ascii_case(rid)
                            || r.target.eq_ignore_ascii_case(rid))
                }) {
                    res.metadata
                        .insert("integration_id".into(), integration.id.clone());
                    res.metadata.insert("provider".into(), provider_str.into());
                    updated_resource_id = Some(res.id.clone());
                }
            } else if let Some(primary_url) = extract_project_remote_url(&project) {
                let norm = normalize_git_url_key(&primary_url);
                for res in &mut project.resources {
                    if is_git_resource_kind(&res.kind)
                        && normalize_git_url_key(&res.target) == norm
                    {
                        res.metadata
                            .insert("integration_id".into(), integration.id.clone());
                        res.metadata.insert("provider".into(), provider_str.into());
                    }
                }
            }
            updated_project_id = Some(project.id.clone());
            state
                .store
                .update_project(project)
                .map_err(|e| e.to_string())?;
        }
    }

    // Warm external-vault secrets & regenerate isolated git credential helper bundle.
    state
        .integrations
        .warm_git_secrets(state, Some(&integration.id))
        .await;
    let bundle_res = state
        .integrations
        .resolve_git_credentials(Some(&integration.id), false);
    let (bundle_regenerated, bundle_warning) = match bundle_res {
        Ok(Some(_)) => (true, None),
        Ok(None) => (false, Some("no connected git credential bundle active".to_string())),
        Err(e) => (false, Some(e)),
    };

    crate::storage_sync::mark_storage_dirty("git_account_switch");

    let audit_payload = json!({
        "scope": scope_norm,
        "project_id": updated_project_id,
        "resource_id": updated_resource_id,
        "integration_id": integration.id,
        "integration_name": integration.name,
        "provider": integration.provider.as_str(),
        "account_label": integration.account_label,
        "hostname": integration_hostname(&integration),
        "strict_mode": strict_mode,
        "bundle_regenerated": bundle_regenerated,
        "bundle_warning": bundle_warning,
    });
    let ev = state
        .store
        .append_event(
            "git.account_switched",
            Some(integration.id.clone()),
            updated_project_id.clone(),
            audit_payload,
        )
        .map_err(|e| e.to_string())?;

    Ok(json!({
        "ok": true,
        "scope": scope_norm,
        "project_id": updated_project_id,
        "resource_id": updated_resource_id,
        "strict_mode": strict_mode,
        "bundle_regenerated": bundle_regenerated,
        "bundle_warning": bundle_warning,
        "integration": {
            "id": integration.id,
            "name": integration.name,
            "provider": integration.provider.as_str(),
            "status": integration.status,
            "account_label": integration.account_label,
            "hostname": integration_hostname(&integration),
            "is_default": integration.is_default,
            "git_user_name": integration.metadata.get("git_user_name"),
            "git_user_email": integration.metadata.get("git_user_email"),
        },
        "seq": ev.seq,
    }))
}

/// Resolve the best Git credential bundle for a project (used by both host git ops and spawned agents).
pub fn resolve_bundle_for_project(
    state: &AppState,
    project: &Project,
    explicit_integration_id: Option<&str>,
) -> Result<Option<GitCredentialBundle>, String> {
    let pref = explicit_integration_id
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            project
                .metadata
                .get("git_integration_id")
                .map(|s| s.as_str())
                .filter(|s| !s.trim().is_empty())
        });
    state.integrations.resolve_git_credentials(pref, false)
}

// -----------------------------------------------------------------------------
// Internal Forge HTTP & CLI Helpers (GitHub & GitLab)
// -----------------------------------------------------------------------------

async fn list_github_repos_http(
    integration: &ProviderIntegration,
    token: &str,
) -> Result<Vec<GitRepoSummary>, String> {
    let client = http_client()?;
    let api_base = git_api_base_url(integration);
    let url = format!("{api_base}/user/repos?sort=updated&per_page=100&affiliation=owner,collaborator,organization_member");
    let resp = client
        .get(&url)
        .header("Authorization", format!("Bearer {token}"))
        .header("User-Agent", "metrodeck")
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("GitHub API request failed: {e}"))?;
    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("decode GitHub repos response: {e}"))?;
    if !status.is_success() {
        return Err(format!(
            "GitHub list repos failed (HTTP {}): {}",
            status.as_u16(),
            body.get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown error")
        ));
    }
    Ok(parse_github_repos(&body))
}

async fn list_github_repos_cli(
    state: &AppState,
    integration: &ProviderIntegration,
) -> Result<Vec<GitRepoSummary>, String> {
    let bin = crate::integrations::validate_provider_cli_binary(
        &integration.provider,
        integration.cli_binary.as_deref().unwrap_or("gh"),
    )?;
    let host = integration_hostname(integration);
    let iso_env = state.integrations.isolated_cli_env_for(&integration.id)?;
    let out = Command::new(&bin)
        .args([
            "api",
            "--hostname",
            &host,
            "user/repos?sort=updated&per_page=100&affiliation=owner,collaborator,organization_member",
        ])
        .env_clear()
        .envs(&iso_env)
        .output()
        .await
        .map_err(|e| format!("run `{bin} api`: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "`{bin} api` failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let body: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("parse `{bin} api` output: {e}"))?;
    Ok(parse_github_repos(&body))
}

async fn create_github_repo_http(
    integration: &ProviderIntegration,
    token: &str,
    req: &CreateRemoteRepoRequest,
) -> Result<GitRepoSummary, String> {
    let client = http_client()?;
    let api_base = git_api_base_url(integration);
    let url = if let Some(org) = req
        .namespace
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let valid_org = crate::net_security::validate_url_path_segment("namespace", org)?;
        format!("{api_base}/orgs/{valid_org}/repos")
    } else {
        format!("{api_base}/user/repos")
    };
    let resp = client
        .post(&url)
        .header("Authorization", format!("Bearer {token}"))
        .header("User-Agent", "metrodeck")
        .header("Accept", "application/vnd.github+json")
        .json(&json!({
            "name": req.name.trim(),
            "description": req.description.trim(),
            "private": req.private,
            "auto_init": req.auto_init,
        }))
        .send()
        .await
        .map_err(|e| format!("GitHub create repo request failed: {e}"))?;
    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("decode GitHub create repo response: {e}"))?;
    if !status.is_success() {
        return Err(format!(
            "GitHub create repo failed (HTTP {}): {}",
            status.as_u16(),
            body.get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown error")
        ));
    }
    parse_github_repo_item(&body).ok_or_else(|| "GitHub returned incomplete repo metadata".into())
}

async fn create_github_repo_cli(
    state: &AppState,
    integration: &ProviderIntegration,
    req: &CreateRemoteRepoRequest,
) -> Result<GitRepoSummary, String> {
    let bin = crate::integrations::validate_provider_cli_binary(
        &integration.provider,
        integration.cli_binary.as_deref().unwrap_or("gh"),
    )?;
    let host = integration_hostname(integration);
    let iso_env = state.integrations.isolated_cli_env_for(&integration.id)?;
    let endpoint = if let Some(org) = req
        .namespace
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let valid_org = crate::net_security::validate_url_path_segment("namespace", org)?;
        format!("orgs/{valid_org}/repos")
    } else {
        "user/repos".to_string()
    };
    let mut args = vec![
        "api".to_string(),
        "--hostname".to_string(),
        host,
        "--method".to_string(),
        "POST".to_string(),
        endpoint,
        "-f".to_string(),
        format!("name={}", req.name.trim()),
        "-F".to_string(),
        format!("private={}", req.private),
        "-F".to_string(),
        format!("auto_init={}", req.auto_init),
    ];
    if !req.description.trim().is_empty() {
        args.push("-f".to_string());
        args.push(format!("description={}", req.description.trim()));
    }
    let out = Command::new(&bin)
        .args(&args)
        .env_clear()
        .envs(&iso_env)
        .output()
        .await
        .map_err(|e| format!("run `{bin} api`: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "`{bin} api` create repo failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let body: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("parse `{bin} api` output: {e}"))?;
    parse_github_repo_item(&body).ok_or_else(|| "GitHub CLI returned incomplete repo metadata".into())
}

async fn list_gitlab_repos_http(
    integration: &ProviderIntegration,
    token: &str,
) -> Result<Vec<GitRepoSummary>, String> {
    let client = http_client()?;
    let api_base = git_api_base_url(integration);
    let url = format!("{api_base}/projects?membership=true&order_by=updated_at&sort=desc&per_page=100");
    let resp = client
        .get(&url)
        .header("PRIVATE-TOKEN", token)
        .header("User-Agent", "metrodeck")
        .send()
        .await
        .map_err(|e| format!("GitLab API request failed: {e}"))?;
    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("decode GitLab projects response: {e}"))?;
    if !status.is_success() {
        return Err(format!(
            "GitLab list projects failed (HTTP {}): {}",
            status.as_u16(),
            body.get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown error")
        ));
    }
    Ok(parse_gitlab_repos(&body))
}

async fn list_gitlab_repos_cli(
    state: &AppState,
    integration: &ProviderIntegration,
) -> Result<Vec<GitRepoSummary>, String> {
    let bin = crate::integrations::validate_provider_cli_binary(
        &integration.provider,
        integration.cli_binary.as_deref().unwrap_or("glab"),
    )?;
    let host = integration_hostname(integration);
    let iso_env = state.integrations.isolated_cli_env_for(&integration.id)?;
    let out = Command::new(&bin)
        .args([
            "api",
            "--hostname",
            &host,
            "projects?membership=true&order_by=updated_at&sort=desc&per_page=100",
        ])
        .env_clear()
        .envs(&iso_env)
        .output()
        .await
        .map_err(|e| format!("run `{bin} api`: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "`{bin} api` failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let body: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("parse `{bin} api` output: {e}"))?;
    Ok(parse_gitlab_repos(&body))
}

async fn create_gitlab_repo_http(
    integration: &ProviderIntegration,
    token: &str,
    req: &CreateRemoteRepoRequest,
) -> Result<GitRepoSummary, String> {
    let client = http_client()?;
    let api_base = git_api_base_url(integration);
    let slug = metrodeck_protocol::slugify_name(&req.name, "project");
    let mut payload = json!({
        "name": req.name.trim(),
        "path": slug,
        "description": req.description.trim(),
        "visibility": if req.private { "private" } else { "public" },
        "initialize_with_readme": req.auto_init,
    });
    if let Some(ns) = req
        .namespace
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Ok(ns_id) = ns.parse::<u64>() {
            payload["namespace_id"] = json!(ns_id);
        } else {
            let valid_ns = crate::net_security::validate_url_subpath("namespace", ns)?;
            if let Ok(ns_resp) = client
                .get(format!("{api_base}/namespaces"))
                .query(&[("search", valid_ns)])
                .header("PRIVATE-TOKEN", token)
                .header("User-Agent", "metrodeck")
                .send()
                .await
            {
                if let Ok(arr) = ns_resp.json::<Value>().await {
                    if let Some(id) = arr
                        .as_array()
                        .and_then(|list| {
                            list.iter().find(|n| {
                                n.get("full_path")
                                    .and_then(|v| v.as_str())
                                    .map(|p| p.eq_ignore_ascii_case(valid_ns))
                                    .unwrap_or(false)
                                    || n.get("path")
                                        .and_then(|v| v.as_str())
                                        .map(|p| p.eq_ignore_ascii_case(valid_ns))
                                        .unwrap_or(false)
                            })
                        })
                        .and_then(|n| n.get("id"))
                        .and_then(|v| v.as_u64())
                    {
                        payload["namespace_id"] = json!(id);
                    }
                }
            }
        }
    }

    let url = format!("{api_base}/projects");
    let resp = client
        .post(&url)
        .header("PRIVATE-TOKEN", token)
        .header("User-Agent", "metrodeck")
        .json(&payload)
        .send()
        .await
        .map_err(|e| format!("GitLab create project request failed: {e}"))?;
    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("decode GitLab create project response: {e}"))?;
    if !status.is_success() {
        return Err(format!(
            "GitLab create project failed (HTTP {}): {}",
            status.as_u16(),
            body.get("message")
                .map(|v| v.to_string())
                .unwrap_or_else(|| "unknown error".into())
        ));
    }
    parse_gitlab_repo_item(&body).ok_or_else(|| "GitLab returned incomplete project metadata".into())
}

async fn create_gitlab_repo_cli(
    state: &AppState,
    integration: &ProviderIntegration,
    req: &CreateRemoteRepoRequest,
) -> Result<GitRepoSummary, String> {
    let bin = crate::integrations::validate_provider_cli_binary(
        &integration.provider,
        integration.cli_binary.as_deref().unwrap_or("glab"),
    )?;
    let host = integration_hostname(integration);
    let iso_env = state.integrations.isolated_cli_env_for(&integration.id)?;
    let slug = metrodeck_protocol::slugify_name(&req.name, "project");
    let mut args = vec![
        "api".to_string(),
        "--hostname".to_string(),
        host,
        "--method".to_string(),
        "POST".to_string(),
        "projects".to_string(),
        "-f".to_string(),
        format!("name={}", req.name.trim()),
        "-f".to_string(),
        format!("path={slug}"),
        "-f".to_string(),
        format!(
            "visibility={}",
            if req.private { "private" } else { "public" }
        ),
        "-F".to_string(),
        format!("initialize_with_readme={}", req.auto_init),
    ];
    if !req.description.trim().is_empty() {
        args.push("-f".to_string());
        args.push(format!("description={}", req.description.trim()));
    }
    let out = Command::new(&bin)
        .args(&args)
        .env_clear()
        .envs(&iso_env)
        .output()
        .await
        .map_err(|e| format!("run `{bin} api`: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "`{bin} api` create project failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let body: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("parse `{bin} api` output: {e}"))?;
    parse_gitlab_repo_item(&body)
        .ok_or_else(|| "GitLab CLI returned incomplete project metadata".into())
}

fn parse_github_repos(v: &Value) -> Vec<GitRepoSummary> {
    v.as_array()
        .map(|arr| arr.iter().filter_map(parse_github_repo_item).collect())
        .unwrap_or_default()
}

fn parse_github_repo_item(v: &Value) -> Option<GitRepoSummary> {
    let clone_url = v.get("clone_url")?.as_str()?.to_string();
    let full_name = v
        .get("full_name")
        .and_then(|s| s.as_str())
        .map(String::from)
        .unwrap_or_else(|| label_from_repo_url(&clone_url));
    let name = v
        .get("name")
        .and_then(|s| s.as_str())
        .map(String::from)
        .unwrap_or_else(|| full_name.rsplit('/').next().unwrap_or(&full_name).to_string());
    let owner = v
        .get("owner")
        .and_then(|o| o.get("login"))
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();
    Some(GitRepoSummary {
        provider: GitProviderKind::Github,
        full_name,
        name,
        owner,
        clone_url,
        ssh_url: v.get("ssh_url").and_then(|s| s.as_str()).map(String::from),
        html_url: v.get("html_url").and_then(|s| s.as_str()).map(String::from),
        default_branch: v
            .get("default_branch")
            .and_then(|s| s.as_str())
            .map(String::from),
        private: v.get("private").and_then(|b| b.as_bool()).unwrap_or(false),
        description: v
            .get("description")
            .and_then(|s| s.as_str())
            .map(String::from),
    })
}

fn parse_gitlab_repos(v: &Value) -> Vec<GitRepoSummary> {
    v.as_array()
        .map(|arr| arr.iter().filter_map(parse_gitlab_repo_item).collect())
        .unwrap_or_default()
}

fn parse_gitlab_repo_item(v: &Value) -> Option<GitRepoSummary> {
    let clone_url = v.get("http_url_to_repo")?.as_str()?.to_string();
    let full_name = v
        .get("path_with_namespace")
        .and_then(|s| s.as_str())
        .map(String::from)
        .unwrap_or_else(|| label_from_repo_url(&clone_url));
    let name = v
        .get("name")
        .and_then(|s| s.as_str())
        .map(String::from)
        .unwrap_or_else(|| full_name.rsplit('/').next().unwrap_or(&full_name).to_string());
    let owner = v
        .get("namespace")
        .and_then(|n| n.get("full_path"))
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();
    let private = v
        .get("visibility")
        .and_then(|s| s.as_str())
        .map(|vis| vis != "public")
        .unwrap_or(true);
    Some(GitRepoSummary {
        provider: GitProviderKind::Gitlab,
        full_name,
        name,
        owner,
        clone_url,
        ssh_url: v
            .get("ssh_url_to_repo")
            .and_then(|s| s.as_str())
            .map(String::from),
        html_url: v.get("web_url").and_then(|s| s.as_str()).map(String::from),
        default_branch: v
            .get("default_branch")
            .and_then(|s| s.as_str())
            .map(String::from),
        private,
        description: v
            .get("description")
            .and_then(|s| s.as_str())
            .map(String::from),
    })
}

// -----------------------------------------------------------------------------
// Low-level Git Execution & Path Helpers
// -----------------------------------------------------------------------------

fn http_client() -> Result<reqwest::Client, String> {
    crate::net_security::build_lan_http_client(std::time::Duration::from_secs(15), false)
        .map_err(|e| format!("build http client: {e}"))
}

pub(crate) fn validate_integration_id(raw: &str) -> Result<&str, String> {
    crate::net_security::validate_url_path_segment("integration_id", raw)
}

pub(crate) fn validate_git_ref_or_remote<'a>(value: &'a str, label: &str) -> Result<&'a str, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > 256 {
        return Err(format!("git {label} must be between 1 and 256 characters"));
    }
    if trimmed.starts_with('-') {
        return Err(format!("invalid git {label} '{trimmed}': leading '-' is not allowed"));
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!(
            "invalid git {label}: control characters and whitespace are not allowed"
        ));
    }
    if trimmed.contains("..") || trimmed.contains("@{") || trimmed.contains('\\') {
        return Err(format!(
            "invalid git {label} '{trimmed}': forbidden sequence"
        ));
    }
    if label == "remote" && (trimmed.contains('/') || trimmed.contains(':')) {
        return Err(format!(
            "invalid git remote '{trimmed}': '/' and ':' are not allowed in remote names"
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("ext::")
        || lower.starts_with("fd::")
        || lower.starts_with("file://")
        || lower.contains("::ext::")
    {
        return Err(format!("disallowed git protocol in {label}"));
    }
    Ok(trimmed)
}

pub(crate) fn validate_git_remote_url(raw: &str) -> Result<&str, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("git remote URL cannot be empty".into());
    }
    if trimmed.starts_with('-') {
        return Err("invalid git remote URL: leading '-' is not allowed".into());
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("invalid git remote URL: control characters are not allowed".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("ext::")
        || lower.starts_with("fd::")
        || lower.starts_with("file://")
        || lower.contains("::ext::")
    {
        return Err(format!("disallowed git remote protocol in '{trimmed}'"));
    }
    Ok(trimmed)
}

/// Resolve a candidate path without allowing `..` traversal or symlink escapes,
/// canonicalizing the deepest existing ancestor when the leaf does not exist yet.
fn canonicalize_candidate_path(path: &Path) -> Result<PathBuf, String> {
    for comp in path.components() {
        if matches!(comp, std::path::Component::ParentDir) {
            return Err("path traversal ('..') is not allowed in explicit_local_path".into());
        }
    }
    if path.exists() {
        return std::fs::canonicalize(path)
            .map_err(|e| format!("canonicalize path {}: {e}", path.display()));
    }
    let mut missing = Vec::new();
    let mut cur = path;
    loop {
        if cur.exists() {
            let mut base = std::fs::canonicalize(cur)
                .map_err(|e| format!("canonicalize ancestor {}: {e}", cur.display()))?;
            for seg in missing.into_iter().rev() {
                base.push(seg);
            }
            return Ok(base);
        }
        let Some(name) = cur.file_name() else {
            return Err(format!("cannot resolve workspace path '{}'", path.display()));
        };
        missing.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            return Err(format!("cannot resolve workspace path '{}'", path.display()));
        };
        cur = parent;
    }
}

fn resolve_target_workspace_dir(
    state: &AppState,
    project_name: &str,
    explicit_local_path: Option<&str>,
) -> Result<PathBuf, String> {
    let base = if state.config.workspaces_dir.is_absolute() {
        state.config.workspaces_dir.clone()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(&state.config.workspaces_dir))
            .unwrap_or_else(|_| state.config.workspaces_dir.clone())
    };
    std::fs::create_dir_all(&base)
        .map_err(|e| format!("create workspaces dir {}: {e}", base.display()))?;
    let canonical_base = std::fs::canonicalize(&base).unwrap_or_else(|_| base.clone());

    if let Some(raw) = explicit_local_path.map(str::trim).filter(|s| !s.is_empty()) {
        if raw.chars().any(|c| c.is_control()) {
            return Err("explicit local_path contains invalid control characters".into());
        }
        let p = PathBuf::from(raw);
        let abs = if p.is_absolute() {
            p
        } else {
            canonical_base.join(&p)
        };
        let resolved = canonicalize_candidate_path(&abs)?;
        let mut allowed_roots = vec![canonical_base.clone()];
        if let Ok(projects) = state.store.list_projects() {
            for prj in projects {
                let (_, root_opt) = crate::project_fs::resolve_project_local_root(&prj);
                if let Some(root) = root_opt {
                    if let Ok(canon_root) = std::fs::canonicalize(&root) {
                        allowed_roots.push(canon_root);
                    }
                }
            }
        }
        if !allowed_roots.iter().any(|root| resolved.starts_with(root)) {
            return Err(format!(
                "explicit local_path '{}' must reside within configured workspaces_dir ({}) or a registered project root",
                resolved.display(),
                canonical_base.display()
            ));
        }
        return Ok(resolved);
    }

    let slug = metrodeck_protocol::slugify_name(project_name, "project");
    let candidate = base.join(&slug);
    if !candidate.exists() {
        return Ok(candidate);
    }
    let suffix = &Uuid::now_v7().simple().to_string()[..6];
    Ok(base.join(format!("{slug}-{suffix}")))
}

fn resolve_sibling_workspace_dir(
    state: &AppState,
    sibling_parent: Option<&Path>,
    repo_name: &str,
) -> Result<PathBuf, String> {
    let base = if let Some(parent) = sibling_parent {
        parent.to_path_buf()
    } else if state.config.workspaces_dir.is_absolute() {
        state.config.workspaces_dir.clone()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(&state.config.workspaces_dir))
            .unwrap_or_else(|_| state.config.workspaces_dir.clone())
    };
    std::fs::create_dir_all(&base)
        .map_err(|e| format!("create sibling workspaces dir {}: {e}", base.display()))?;

    let slug = metrodeck_protocol::slugify_name(repo_name, "repo");
    let candidate = base.join(&slug);
    if !candidate.exists() {
        return Ok(candidate);
    }
    let suffix = &Uuid::now_v7().simple().to_string()[..6];
    Ok(base.join(format!("{slug}-{suffix}")))
}

fn resolve_project_repo_dir(project: &Project) -> Option<PathBuf> {
    let default_branch = project
        .metadata
        .get("git_default_branch")
        .map(String::as_str);
    if let Some(seed) = project.workspace_seed.as_deref() {
        let p = Path::new(seed);
        if p.is_dir() {
            return Some(resolve_bare_root_to_worktree(p, default_branch));
        }
    }
    if let Some(local) = project.metadata.get("git_local_path") {
        let p = Path::new(local);
        if p.is_dir() {
            return Some(resolve_bare_root_to_worktree(p, default_branch));
        }
    }
    None
}

fn looks_like_remote_git_url(raw: &str) -> bool {
    let t = raw.trim();
    t.starts_with("https://")
        || t.starts_with("http://")
        || t.starts_with("ssh://")
        || t.starts_with("git@")
}

pub fn extract_project_remote_url(project: &Project) -> Option<String> {
    if let Some(u) = project
        .metadata
        .get("git_remote_url")
        .map(|s| s.trim())
        .filter(|s| looks_like_remote_git_url(s))
    {
        return Some(u.to_string());
    }
    project
        .resources
        .iter()
        .find(|r| {
            matches!(
                r.kind,
                ProjectResourceKind::GithubRepo
                    | ProjectResourceKind::GitlabRepo
                    | ProjectResourceKind::GitRepo
            ) && looks_like_remote_git_url(&r.target)
        })
        .map(|r| r.target.trim().to_string())
}

/// Host-aware project repository resolver:
/// 1. Uses `workspace_seed` / `metadata.git_local_path` if that directory exists on THIS host.
/// 2. Otherwise checks THIS daemon's `config.workspaces_dir` (`<slug>` or `<project.id>`), resolving
///    Clawtree-style `.bare` worktrees so synced projects work across Desktop, Homelab, and Laptop
///    without overwriting each other's host-specific paths in Google Drive.
pub fn resolve_project_repo_dir_for_state(state: &AppState, project: &Project) -> Option<PathBuf> {
    if let Some(existing) = resolve_project_repo_dir(project) {
        return Some(existing);
    }
    let default_branch = project
        .metadata
        .get("git_default_branch")
        .map(String::as_str);
    let slug = metrodeck_protocol::slugify_name(&project.name, "project");
    for folder in [slug, project.id.clone()] {
        let cand = state.config.workspaces_dir.join(&folder);
        if cand.is_dir() {
            let resolved = resolve_bare_root_to_worktree(&cand, default_branch);
            if resolved.join(".git").exists() {
                return Some(resolved);
            }
        }
    }
    None
}

fn project_auto_clone_lock(project_id: &str) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
        OnceLock::new();
    let map = LOCKS.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(project_id.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

#[derive(Debug, Clone)]
struct AutoCloneBackoffEntry {
    failed_at: std::time::Instant,
    consecutive_failures: u32,
    error: String,
}

fn project_auto_clone_failure_backoff(
) -> &'static std::sync::Mutex<HashMap<(String, String), AutoCloneBackoffEntry>> {
    static BACKOFF: OnceLock<std::sync::Mutex<HashMap<(String, String), AutoCloneBackoffEntry>>> =
        OnceLock::new();
    BACKOFF.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

const AUTO_CLONE_FAILURE_BACKOFF_SECS: u64 = 60;
const AUTO_CLONE_FAILURE_BACKOFF_MAX_SECS: u64 = 600;

fn auto_clone_backoff_duration(consecutive_failures: u32) -> std::time::Duration {
    let shift = consecutive_failures.saturating_sub(1).min(4);
    let secs = AUTO_CLONE_FAILURE_BACKOFF_SECS
        .saturating_mul(1u64 << shift)
        .min(AUTO_CLONE_FAILURE_BACKOFF_MAX_SECS);
    std::time::Duration::from_secs(secs)
}

fn check_auto_clone_backoff(cache_key: &(String, String)) -> Option<String> {
    let guard = project_auto_clone_failure_backoff().lock().ok()?;
    let entry = guard.get(cache_key)?;
    if entry.failed_at.elapsed() < auto_clone_backoff_duration(entry.consecutive_failures) {
        Some(entry.error.clone())
    } else {
        None
    }
}

/// Ensures a synced project with a linked remote Git URL has a local bare+worktree clone on THIS
/// host (`state.config.workspaces_dir/<slug>`), cloning lazily on first access without mutating
/// the synced `workspace_seed` / `git_local_path` metadata stored in Google Drive.
pub async fn ensure_project_repo_cloned_for_host(
    state: &AppState,
    project: &Project,
) -> Result<Option<PathBuf>, String> {
    if let Some(existing) = resolve_project_repo_dir_for_state(state, project) {
        return Ok(Some(existing));
    }
    let Some(remote_url) = extract_project_remote_url(project) else {
        return Ok(None);
    };

    // Negative-cache backoff (60s -> 120s -> 240s -> 480s -> 600s) so broken/unreachable remote
    // URLs do not flood daemon logs or spawn repeated failing `git clone --bare` processes.
    let cache_key = (project.id.clone(), remote_url.clone());
    if let Some(err_msg) = check_auto_clone_backoff(&cache_key) {
        return Err(err_msg);
    }

    let lock = project_auto_clone_lock(&project.id);
    let _guard = lock.lock().await;

    // Re-check both repo existence and failure backoff after acquiring the per-project lock so
    // concurrent `GET /git/status` polls never stampede duplicate `git clone --bare` attempts.
    if let Some(existing) = resolve_project_repo_dir_for_state(state, project) {
        return Ok(Some(existing));
    }
    if let Some(err_msg) = check_auto_clone_backoff(&cache_key) {
        return Err(err_msg);
    }

    let slug = metrodeck_protocol::slugify_name(&project.name, "project");
    let target_root = state.config.workspaces_dir.join(&slug);
    if let Some(parent) = target_root.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create workspaces dir {}: {e}", parent.display()))?;
    }

    let preferred_int = resolve_preferred_git_integration(
        state,
        project.metadata.get("git_integration_id").map(String::as_str),
        Some(&remote_url),
    )
    .ok()
    .flatten();
    let bundle = state
        .integrations
        .resolve_git_credentials(preferred_int.as_deref(), false)
        .ok()
        .flatten();
    let default_branch = project
        .metadata
        .get("git_default_branch")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("main");

    tracing::info!(
        project_id = %project.id,
        remote_url = %remote_url,
        target = %target_root.display(),
        "auto-cloning synced Git repository onto host"
    );

    match clone_into_bare_worktree(
        &target_root,
        &remote_url,
        Some(default_branch),
        default_branch,
        bundle.as_ref(),
    )
    .await
    {
        Ok(cloned) => {
            if let Ok(mut guard) = project_auto_clone_failure_backoff().lock() {
                guard.remove(&cache_key);
            }
            Ok(Some(cloned.worktree_dir))
        }
        Err(err) => {
            let (failures, backoff_secs) =
                if let Ok(mut guard) = project_auto_clone_failure_backoff().lock() {
                    let prev = guard
                        .get(&cache_key)
                        .map(|e| e.consecutive_failures)
                        .unwrap_or(0);
                    let next_failures = prev.saturating_add(1);
                    let dur = auto_clone_backoff_duration(next_failures);
                    guard.insert(
                        cache_key,
                        AutoCloneBackoffEntry {
                            failed_at: std::time::Instant::now(),
                            consecutive_failures: next_failures,
                            error: err.clone(),
                        },
                    );
                    (next_failures, dur.as_secs())
                } else {
                    (1, AUTO_CLONE_FAILURE_BACKOFF_SECS)
                };
            tracing::warn!(
                project_id = %project.id,
                consecutive_failures = failures,
                retry_after_secs = backoff_secs,
                error = %err,
                "auto-clone of synced project repo failed; backing off"
            );
            Err(err)
        }
    }
}

/// If `dir` is a Clawtree-style `.bare` worktree parent (`<root>/.bare` + `<root>/.git`),
/// resolve it to the primary checked-out worktree directory (e.g., `<root>/main`).
pub(crate) fn resolve_bare_root_to_worktree(dir: &Path, default_branch: Option<&str>) -> PathBuf {
    if !(dir.join(".bare").is_dir() && dir.join(".git").is_file()) {
        return dir.to_path_buf();
    }

    if let Some(b) = default_branch.map(str::trim).filter(|s| !s.is_empty()) {
        let candidate = dir.join(sanitize_worktree_folder_name(b));
        if candidate.is_dir() && candidate.join(".git").exists() {
            return candidate;
        }
    }

    for common in ["main", "master", "develop"] {
        let candidate = dir.join(common);
        if candidate.is_dir() && candidate.join(".git").exists() {
            return candidate;
        }
    }

    if let Ok(entries) = std::fs::read_dir(dir) {
        let mut candidates: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_dir()
                    && p.file_name().and_then(|n| n.to_str()) != Some(".bare")
                    && p.join(".git").exists()
            })
            .collect();
        candidates.sort();
        if let Some(first) = candidates.into_iter().next() {
            return first;
        }
    }

    dir.to_path_buf()
}

struct BareWorktreeCloneResult {
    bare_root: PathBuf,
    bare_dir: PathBuf,
    worktree_dir: PathBuf,
    branch: String,
    stdout: String,
    stderr: String,
}

/// Clone a Git repository into Clawtree's `.bare` + worktree layout:
///
/// ```text
/// <repo_root>/
///   .bare/                  (bare clone with `remote.origin.fetch` configured)
///   .git                    (`gitdir: ./.bare`)
///   <default_branch>/       (primary worktree tracking `origin/<default_branch>`)
/// ```
async fn clone_into_bare_worktree(
    repo_root: &Path,
    remote_url: &str,
    requested_branch: Option<&str>,
    fallback_branch: &str,
    bundle: Option<&GitCredentialBundle>,
) -> Result<BareWorktreeCloneResult, String> {
    let remote_url = validate_git_remote_url(remote_url)?;
    if let Some(req_b) = requested_branch.map(str::trim).filter(|s| !s.is_empty()) {
        validate_git_ref_or_remote(req_b, "branch")?;
    }

    let bare_dir = repo_root.join(".bare");
    if bare_dir.exists() {
        return Err(format!(
            "target bare repository '{}' already exists",
            bare_dir.display()
        ));
    }

    let created_root = !repo_root.exists();
    std::fs::create_dir_all(repo_root)
        .map_err(|e| format!("create bare worktree root {}: {e}", repo_root.display()))?;
    // Always canonicalize `repo_root` so relative `workspaces_dir` paths (e.g. `data/workspaces/foo`)
    // never cause `git worktree add` (which runs with cwd=repo_root) to nest `data/workspaces/foo` twice!
    let repo_root_abs = std::fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf());
    let repo_root = repo_root_abs.as_path();
    let bare_dir = repo_root.join(".bare");

    let bare_dir_str = bare_dir.to_string_lossy().into_owned();
    let clone_out = run_git_cmd(
        None,
        &["clone", "--bare", "--", remote_url, &bare_dir_str],
        bundle,
    )
    .await?;
    if !clone_out.ok {
        if created_root {
            let _ = std::fs::remove_dir_all(repo_root);
        }
        return Err(format!(
            "git clone --bare failed (exit {}): {}",
            clone_out.exit_code,
            first_non_empty(&clone_out.stderr, &clone_out.stdout)
        ));
    }

    // Write Clawtree-compatible `.git` pointer at `<repo_root>/.git` -> `gitdir: ./.bare`.
    std::fs::write(repo_root.join(".git"), "gitdir: ./.bare\n")
        .map_err(|e| format!("write {}/.git pointer: {e}", repo_root.display()))?;

    // Bare clones omit `remote.origin.fetch` by default; set the standard refspec so
    // `git fetch`, `git pull`, and ahead/behind counts work across every worktree.
    let cfg_fetch = run_git_cmd(
        Some(repo_root),
        &[
            "config",
            "remote.origin.fetch",
            "+refs/heads/*:refs/remotes/origin/*",
        ],
        bundle,
    )
    .await?;
    if !cfg_fetch.ok {
        return Err(format!(
            "configure remote.origin.fetch failed: {}",
            first_non_empty(&cfg_fetch.stderr, &cfg_fetch.stdout)
        ));
    }

    let fetch_out = run_git_cmd(Some(repo_root), &["fetch", "origin"], bundle).await?;
    if !fetch_out.ok && has_any_branch_ref(repo_root).await {
        return Err(format!(
            "git fetch origin failed (exit {}): {}",
            fetch_out.exit_code,
            first_non_empty(&fetch_out.stderr, &fetch_out.stdout)
        ));
    }
    let _ = run_git_cmd(Some(repo_root), &["remote", "set-head", "origin", "-a"], bundle).await;

    // Resolve which branch should be checked out into the primary worktree.
    let mut chosen_branch: Option<String> = None;
    if let Some(req_b) = requested_branch.map(str::trim).filter(|s| !s.is_empty()) {
        if git_ref_exists(repo_root, &format!("refs/heads/{req_b}")).await
            || git_ref_exists(repo_root, &format!("refs/remotes/origin/{req_b}")).await
        {
            chosen_branch = Some(req_b.to_string());
        }
    }
    if chosen_branch.is_none() {
        if let Some(head_b) = current_branch(repo_root).await {
            if git_ref_exists(repo_root, &format!("refs/heads/{head_b}")).await
                || git_ref_exists(repo_root, &format!("refs/remotes/origin/{head_b}")).await
            {
                chosen_branch = Some(head_b);
            }
        }
    }
    if chosen_branch.is_none() {
        chosen_branch = first_local_or_remote_branch(repo_root).await;
    }

    let branch = match chosen_branch {
        Some(b) => b,
        None => {
            if let Some(req_b) = requested_branch.map(str::trim).filter(|s| !s.is_empty()) {
                req_b.to_string()
            } else if let Some(head_b) = current_branch(repo_root).await {
                head_b
            } else {
                fallback_branch.to_string()
            }
        }
    };

    validate_git_ref_or_remote(&branch, "branch")?;

    let worktree_folder = sanitize_worktree_folder_name(&branch);
    let worktree_dir = repo_root.join(&worktree_folder);
    let worktree_str = worktree_dir.to_string_lossy().into_owned();

    let has_local_ref = git_ref_exists(repo_root, &format!("refs/heads/{branch}")).await;
    let has_remote_ref = git_ref_exists(repo_root, &format!("refs/remotes/origin/{branch}")).await;

    if has_local_ref {
        let wt = run_git_cmd(
            Some(repo_root),
            &["worktree", "add", "--", &worktree_str, &branch],
            bundle,
        )
        .await?;
        if !wt.ok {
            return Err(format!(
                "git worktree add '{}' failed: {}",
                worktree_folder,
                first_non_empty(&wt.stderr, &wt.stdout)
            ));
        }
        if has_remote_ref {
            let upstream = format!("origin/{branch}");
            let _ = run_git_cmd(
                Some(&worktree_dir),
                &["branch", "--set-upstream-to", &upstream, "--", &branch],
                None,
            )
            .await;
        }
    } else if has_remote_ref {
        let upstream = format!("origin/{branch}");
        let wt = run_git_cmd(
            Some(repo_root),
            &[
                "worktree",
                "add",
                "--track",
                "-b",
                &branch,
                "--",
                &worktree_str,
                &upstream,
            ],
            bundle,
        )
        .await?;
        if !wt.ok {
            return Err(format!(
                "git worktree add '{}' from '{}' failed: {}",
                worktree_folder,
                upstream,
                first_non_empty(&wt.stderr, &wt.stdout)
            ));
        }
    } else {
        // Remote repository has 0 commits (unborn HEAD).
        // Prefer `git worktree add --orphan` (Git >= 2.42) with a clean fallback for Git < 2.42.
        let orphan = run_git_cmd(
            Some(repo_root),
            &["worktree", "add", "--orphan", "-b", &branch, "--", &worktree_str],
            bundle,
        )
        .await?;
        if !orphan.ok {
            register_unborn_worktree(&bare_dir, &worktree_dir, &worktree_folder, &branch)?;
        }
    }

    // Apply isolated author identity (written into `.bare/config`, shared across all worktrees).
    apply_repo_author_identity(&worktree_dir, bundle).await;

    Ok(BareWorktreeCloneResult {
        bare_root: repo_root.to_path_buf(),
        bare_dir,
        worktree_dir,
        branch,
        stdout: clone_out.stdout,
        stderr: clone_out.stderr,
    })
}

fn register_unborn_worktree(
    bare_dir: &Path,
    worktree_dir: &Path,
    worktree_name: &str,
    branch: &str,
) -> Result<(), String> {
    let wt_meta_dir = bare_dir.join("worktrees").join(worktree_name);
    std::fs::create_dir_all(&wt_meta_dir).map_err(|e| {
        format!(
            "create bare worktree metadata dir {}: {e}",
            wt_meta_dir.display()
        )
    })?;
    std::fs::create_dir_all(worktree_dir)
        .map_err(|e| format!("create worktree dir {}: {e}", worktree_dir.display()))?;

    let wt_git_file = worktree_dir.join(".git");
    std::fs::write(
        wt_meta_dir.join("gitdir"),
        format!("{}\n", wt_git_file.display()),
    )
    .map_err(|e| format!("write worktree gitdir: {e}"))?;
    std::fs::write(wt_meta_dir.join("commondir"), "../..\n")
        .map_err(|e| format!("write worktree commondir: {e}"))?;
    std::fs::write(
        wt_meta_dir.join("HEAD"),
        format!("ref: refs/heads/{branch}\n"),
    )
    .map_err(|e| format!("write worktree HEAD: {e}"))?;
    std::fs::write(&wt_git_file, format!("gitdir: {}\n", wt_meta_dir.display()))
        .map_err(|e| format!("write worktree .git file: {e}"))?;
    Ok(())
}

fn sanitize_worktree_folder_name(branch: &str) -> String {
    let cleaned: String = branch
        .trim()
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            _ => c,
        })
        .collect();
    let trimmed = cleaned.trim_matches(|c| c == '.' || c == '-' || c == ' ');
    if trimmed.is_empty() || trimmed == ".bare" || trimmed == ".git" {
        "main".to_string()
    } else {
        trimmed.to_string()
    }
}

async fn git_ref_exists(repo_dir: &Path, full_ref: &str) -> bool {
    run_git_cmd(Some(repo_dir), &["show-ref", "--verify", "--quiet", full_ref], None)
        .await
        .map(|r| r.ok)
        .unwrap_or(false)
}

async fn has_any_branch_ref(repo_dir: &Path) -> bool {
    run_git_cmd(
        Some(repo_dir),
        &["for-each-ref", "--count=1", "--format=%(refname)", "refs/heads", "refs/remotes"],
        None,
    )
    .await
    .map(|r| r.ok && !r.stdout.trim().is_empty())
    .unwrap_or(false)
}

async fn first_local_or_remote_branch(repo_dir: &Path) -> Option<String> {
    if let Ok(r) = run_git_cmd(
        Some(repo_dir),
        &["for-each-ref", "--count=1", "--format=%(refname:short)", "refs/heads"],
        None,
    )
    .await
    {
        let b = r.stdout.trim();
        if r.ok && !b.is_empty() {
            return Some(b.to_string());
        }
    }
    if let Ok(r) = run_git_cmd(
        Some(repo_dir),
        &["for-each-ref", "--format=%(refname:short)", "refs/remotes/origin"],
        None,
    )
    .await
    {
        if r.ok {
            for line in r.stdout.lines() {
                let s = line.trim();
                if let Some(branch) = s.strip_prefix("origin/") {
                    if !branch.is_empty() && branch != "HEAD" {
                        return Some(branch.to_string());
                    }
                }
            }
        }
    }
    None
}

async fn require_project_git_repo(state: &AppState, project: &Project) -> Result<PathBuf, String> {
    let dir = ensure_project_repo_cloned_for_host(state, project)
        .await?
        .ok_or_else(|| {
            format!(
                "project '{}' has no local Git workspace directory; hook up Git first",
                project.name
            )
        })?;
    let check = run_git_cmd(Some(&dir), &["rev-parse", "--is-inside-work-tree"], None).await?;
    if !check.ok || check.stdout.trim() != "true" {
        return Err(format!(
            "workspace '{}' for project '{}' is not a Git repository",
            dir.display(),
            project.name
        ));
    }
    Ok(dir)
}

async fn init_local_repo_dir(
    local_dir: &Path,
    project_name: &str,
    project_description: &str,
    default_branch: &str,
    create_readme: bool,
    bundle: Option<&GitCredentialBundle>,
) -> Result<(), String> {
    let default_branch = validate_git_ref_or_remote(default_branch, "branch")?;
    let init_res = run_git_cmd(Some(local_dir), &["init", "-b", default_branch], bundle).await?;
    if !init_res.ok {
        // Fallback for older git versions without `init -b`.
        let fallback = run_git_cmd(Some(local_dir), &["init"], bundle).await?;
        if !fallback.ok {
            return Err(format!(
                "git init failed: {}",
                first_non_empty(&fallback.stderr, &fallback.stdout)
            ));
        }
        let _ = run_git_cmd(
            Some(local_dir),
            &["checkout", "-B", default_branch],
            bundle,
        )
        .await;
    }

    apply_repo_author_identity(local_dir, bundle).await;

    if create_readme {
        let readme_path = local_dir.join("README.md");
        if !readme_path.exists() {
            let desc = if project_description.trim().is_empty() {
                "Managed by metrodeck."
            } else {
                project_description.trim()
            };
            let content = format!("# {project_name}\n\n{desc}\n");
            std::fs::write(&readme_path, content)
                .map_err(|e| format!("write README.md: {e}"))?;
        }
        let gitignore_path = local_dir.join(".gitignore");
        if !gitignore_path.exists() {
            let _ = std::fs::write(&gitignore_path, ".DS_Store\n*.log\n.env\n");
        }
        let _ = run_git_cmd(Some(local_dir), &["add", "-A"], bundle).await;
        if !has_any_commit(local_dir).await {
            let commit = run_git_cmd(
                Some(local_dir),
                &["commit", "-m", "Initial commit"],
                bundle,
            )
            .await?;
            if !commit.ok {
                return Err(format!(
                    "initial git commit failed: {}",
                    first_non_empty(&commit.stderr, &commit.stdout)
                ));
            }
        }
    }

    Ok(())
}

async fn apply_repo_author_identity(local_dir: &Path, bundle: Option<&GitCredentialBundle>) {
    let author_name = bundle
        .and_then(|b| b.primary_author_name.as_deref())
        .unwrap_or("metrodeck");
    let author_email = bundle
        .and_then(|b| b.primary_author_email.as_deref())
        .unwrap_or("metrodeck@local");
    let _ = run_git_cmd(Some(local_dir), &["config", "user.name", author_name], None).await;
    let _ = run_git_cmd(
        Some(local_dir),
        &["config", "user.email", author_email],
        None,
    )
    .await;
}

async fn has_any_commit(local_dir: &Path) -> bool {
    run_git_cmd(Some(local_dir), &["rev-parse", "--verify", "HEAD"], None)
        .await
        .map(|r| r.ok)
        .unwrap_or(false)
}

async fn current_branch(local_dir: &Path) -> Option<String> {
    let out = run_git_cmd(Some(local_dir), &["symbolic-ref", "--short", "HEAD"], None)
        .await
        .ok()?;
    let trimmed = out.stdout.trim();
    if out.ok && !trimmed.is_empty() {
        Some(trimmed.to_string())
    } else {
        None
    }
}

fn disabled_hooks_path_config() -> &'static str {
    if cfg!(windows) {
        // Git for Windows emits 4x `warning: encountered old-style '/dev/null'` if given
        // `/dev/null`; `NUL` disables hooks cleanly without warnings.
        "core.hooksPath=NUL"
    } else {
        "core.hooksPath=/dev/null"
    }
}

/// Preserve essential Windows OS runtime environment variables after `cmd.env_clear()` so
/// Winsock (`getaddrinfo()`), TLS certificate stores, and temp directories work inside isolated
/// `git` / `gh` / `glab` subprocesses instead of failing with `getaddrinfo() thread failed to start`.
fn apply_isolated_os_runtime_env(cmd: &mut Command) {
    #[cfg(windows)]
    {
        for key in [
            "SYSTEMROOT",
            "WINDIR",
            "COMSPEC",
            "PATHEXT",
            "TEMP",
            "TMP",
            "USERPROFILE",
            "HOMEDRIVE",
            "HOMEPATH",
            "PROGRAMFILES",
            "COMMONPROGRAMFILES",
            "LOCALAPPDATA",
        ] {
            if let Ok(val) = std::env::var(key) {
                if !val.is_empty() {
                    cmd.env(key, val);
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

pub(crate) async fn run_git_cmd(
    cwd: Option<&Path>,
    args: &[&str],
    bundle: Option<&GitCredentialBundle>,
) -> Result<GitOperationResponse, String> {
    let mut cmd = Command::new("git");
    cmd.args([
        "-c",
        "protocol.ext.allow=never",
        "-c",
        "protocol.file.allow=never",
        "-c",
        disabled_hooks_path_config(),
        "-c",
        "core.fsmonitor=false",
    ]);
    cmd.args(args);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }

    // Strict env isolation: preserve PATH/LANG (+ Windows OS runtime vars needed by Winsock)
    // and our isolated Git credential bundle.
    cmd.env_clear();
    apply_isolated_os_runtime_env(&mut cmd);
    let path_env =
        std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".into());
    cmd.env("PATH", path_env);
    cmd.env("LANG", "C.UTF-8");
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd.env("GIT_CONFIG_NOSYSTEM", "1");
    if let Some(b) = bundle {
        cmd.envs(&b.env);
    }

    let out = tokio::time::timeout(std::time::Duration::from_secs(120), cmd.output())
        .await
        .map_err(|_| "git command timed out after 120s".to_string())?
        .map_err(|e| format!("failed to launch git: {e}"))?;

    Ok(GitOperationResponse {
        ok: out.status.success(),
        operation: args.first().copied().unwrap_or("git").to_string(),
        local_path: cwd
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default(),
        branch: None,
        remote: None,
        stdout: String::from_utf8_lossy(&out.stdout).trim().to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        exit_code: out.status.code().unwrap_or(-1),
    })
}

fn resolve_required_git_integration(
    state: &AppState,
    explicit_id: Option<&str>,
) -> Result<ProviderIntegration, String> {
    if let Some(id) = explicit_id.filter(|s| !s.trim().is_empty()) {
        let item = state.integrations.get(id)?;
        if !item.provider.is_git_provider() {
            return Err(format!("integration '{}' is not GitHub or GitLab", item.name));
        }
        if item.status != IntegrationStatus::Connected {
            return Err(format!(
                "Git integration '{}' is not connected; sign in or add an API key first",
                item.name
            ));
        }
        return Ok(item);
    }

    state
        .store
        .list_connected_git_integrations()
        .map_err(|e| e.to_string())?
        .into_iter()
        .next()
        .ok_or_else(|| {
            "no connected GitHub or GitLab integration found; connect one under Configuration -> Integrations first".to_string()
        })
}

fn resolve_preferred_git_integration(
    state: &AppState,
    explicit_id: Option<&str>,
    remote_url: Option<&str>,
) -> Result<Option<String>, String> {
    if let Some(id) = explicit_id.filter(|s| !s.trim().is_empty()) {
        return Ok(Some(id.to_string()));
    }
    let connected = state
        .store
        .list_connected_git_integrations()
        .map_err(|e| e.to_string())?;
    if connected.is_empty() {
        return Ok(None);
    }
    if let Some(url) = remote_url {
        let lower = url.to_ascii_lowercase();
        if let Some(matched) = connected
            .iter()
            .find(|i| lower.contains(&integration_hostname(i)))
        {
            return Ok(Some(matched.id.clone()));
        }
    }
    Ok(Some(connected[0].id.clone()))
}

fn detect_git_provider(
    url: &str,
    state: &AppState,
    integration_id: Option<&str>,
) -> GitProviderKind {
    if let Some(id) = integration_id {
        if let Ok(intg) = state.integrations.get(id) {
            match intg.provider {
                AiProviderKind::Github => return GitProviderKind::Github,
                AiProviderKind::Gitlab => return GitProviderKind::Gitlab,
                _ => {}
            }
        }
    }
    let lower = url.to_ascii_lowercase();
    if lower.contains("github") {
        GitProviderKind::Github
    } else if lower.contains("gitlab") {
        GitProviderKind::Gitlab
    } else {
        GitProviderKind::Generic
    }
}

fn parse_git_provider(s: &str) -> Option<GitProviderKind> {
    match s {
        "github" => Some(GitProviderKind::Github),
        "gitlab" => Some(GitProviderKind::Gitlab),
        "generic" => Some(GitProviderKind::Generic),
        _ => None,
    }
}

fn build_repo_resource(
    provider: GitProviderKind,
    remote_url: &str,
    integration_id: Option<&str>,
) -> ProjectResource {
    let kind = match provider {
        GitProviderKind::Github => ProjectResourceKind::GithubRepo,
        GitProviderKind::Gitlab => ProjectResourceKind::GitlabRepo,
        GitProviderKind::Generic => ProjectResourceKind::GitRepo,
    };
    let label = label_from_repo_url(remote_url);
    let mut metadata = BTreeMap::new();
    metadata.insert("provider".into(), provider.as_str().into());
    if let Some(id) = integration_id {
        metadata.insert("integration_id".into(), id.to_string());
    }
    ProjectResource {
        id: metrodeck_protocol::unique_id(&label, "repo"),
        kind,
        label,
        target: remote_url.to_string(),
        metadata,
    }
}

fn label_from_repo_url(url: &str) -> String {
    let trimmed = url.trim().trim_end_matches('/').trim_end_matches(".git");
    if let Some(rest) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .or_else(|| trimmed.strip_prefix("ssh://"))
    {
        if let Some((_, path)) = rest.split_once('/') {
            if !path.is_empty() {
                return path.to_string();
            }
        }
    }
    if let Some((_, path)) = trimmed.split_once(':') {
        if !path.is_empty() && !trimmed.starts_with('/') {
            return path.trim_start_matches('/').to_string();
        }
    }
    trimmed
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("repository")
        .to_string()
}

fn first_non_empty<'a>(a: &'a str, b: &'a str) -> &'a str {
    if !a.trim().is_empty() {
        a.trim()
    } else if !b.trim().is_empty() {
        b.trim()
    } else {
        "no output"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppConfig;
    use metrodeck_store::Store;

    #[test]
    fn host_aware_repo_resolution_uses_local_workspaces_dir_when_synced_path_is_foreign() {
        let tmp = std::env::temp_dir().join(format!("ae-git-host-res-{}", Uuid::now_v7()));
        let ws_dir = tmp.join("workspaces");
        let bare_root = ws_dir.join("clawtree");
        let bare_dir = bare_root.join(".bare");
        let main_wt = bare_root.join("main");
        std::fs::create_dir_all(&bare_dir).unwrap();
        std::fs::create_dir_all(&main_wt).unwrap();
        std::fs::write(bare_root.join(".git"), "gitdir: ./.bare\n").unwrap();
        std::fs::write(main_wt.join(".git"), "gitdir: ../.bare/worktrees/main\n").unwrap();

        let mut cfg = AppConfig::default();
        cfg.workspaces_dir = ws_dir.clone();
        cfg.db_path = tmp.join("test.db");
        let store = Store::open(&cfg.db_path).unwrap();
        let state = AppState::new(cfg, store);

        let mut meta = BTreeMap::new();
        meta.insert(
            "git_local_path".into(),
            "/mnt/m/nonexistent-foreign-host/clawtree/main".into(),
        );
        meta.insert("git_default_branch".into(), "main".into());
        let project = Project {
            id: "clawtree-f5aed95e".into(),
            name: "ClawTree".into(),
            description: String::new(),
            category: String::new(),
            status: metrodeck_protocol::ProjectStatus::Active,
            workspace_seed: Some("/mnt/m/nonexistent-foreign-host/clawtree/main".into()),
            default_host_id: None,
            default_infra_id: None,
            infra_bindings: vec![],
            allowed_capabilities: vec![],
            resources: vec![ProjectResource {
                id: "repo-1".into(),
                kind: ProjectResourceKind::GithubRepo,
                label: "Sorrer/ClawTree".into(),
                target: "https://github.com/Sorrer/ClawTree.git".into(),
                metadata: BTreeMap::new(),
            }],
            metadata: meta,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };

        // 1. Foreign path is ignored; resolves cleanly to this host's bare-worktree `main` dir.
        let resolved = resolve_project_repo_dir_for_state(&state, &project)
            .expect("should resolve host-local bare worktree");
        assert_eq!(resolved, main_wt);

        // 2. Project FS resolver also resolves to this host's worktree.
        let (is_local, fs_root) =
            crate::project_fs::resolve_project_local_root_for_state(&state, &project);
        assert!(is_local);
        assert_eq!(fs_root, Some(main_wt));

        // 3. Remote URL falls back cleanly to ProjectResource when metadata.git_remote_url is absent.
        assert_eq!(
            extract_project_remote_url(&project).as_deref(),
            Some("https://github.com/Sorrer/ClawTree.git")
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn git_validators_and_workspace_dir_confinement_block_injection_and_escape() {
        assert!(validate_git_ref_or_remote("origin", "remote").is_ok());
        assert!(validate_git_ref_or_remote("feature/sec-1", "branch").is_ok());
        assert!(validate_git_ref_or_remote("--upload-pack=id", "remote").is_err());
        assert!(validate_git_ref_or_remote("ext::sh -c id", "remote").is_err());
        assert!(validate_git_ref_or_remote("file:///etc/passwd", "remote").is_err());
        assert!(validate_git_ref_or_remote("main\nid", "branch").is_err());

        assert!(validate_git_remote_url("https://github.com/AlwaysOverScope/metrodeck.git").is_ok());
        assert!(validate_git_remote_url("git@github.com:AlwaysOverScope/metrodeck.git").is_ok());
        assert!(validate_git_remote_url("-oProxyCommand=id").is_err());
        assert!(validate_git_remote_url("ext::sh -c touch /tmp/pwn").is_err());
        assert!(validate_git_remote_url("file:///tmp/repo").is_err());

        let tmp = std::env::temp_dir().join(format!("ae-git-ws-sec-{}", Uuid::now_v7()));
        let ws_dir = tmp.join("workspaces");
        std::fs::create_dir_all(&ws_dir).unwrap();
        let mut cfg = AppConfig::default();
        cfg.workspaces_dir = ws_dir.clone();
        cfg.db_path = tmp.join("test.db");
        let store = Store::open(&cfg.db_path).unwrap();
        let state = AppState::new(cfg, store);

        assert!(resolve_target_workspace_dir(&state, "demo", Some("/etc/shadow")).is_err());
        assert!(resolve_target_workspace_dir(&state, "demo", Some("../outside")).is_err());
        let inside = ws_dir.join("demo-repo");
        assert!(resolve_target_workspace_dir(&state, "demo", Some(&inside.to_string_lossy())).is_ok());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn auto_clone_backoff_scales_exponentially_and_hooks_path_is_platform_safe() {
        assert_eq!(auto_clone_backoff_duration(1).as_secs(), 60);
        assert_eq!(auto_clone_backoff_duration(2).as_secs(), 120);
        assert_eq!(auto_clone_backoff_duration(3).as_secs(), 240);
        assert_eq!(auto_clone_backoff_duration(4).as_secs(), 480);
        assert_eq!(auto_clone_backoff_duration(5).as_secs(), 600);
        assert_eq!(auto_clone_backoff_duration(99).as_secs(), 600);

        let hooks = disabled_hooks_path_config();
        #[cfg(windows)]
        assert_eq!(hooks, "core.hooksPath=NUL");
        #[cfg(not(windows))]
        assert_eq!(hooks, "core.hooksPath=/dev/null");
    }
}
