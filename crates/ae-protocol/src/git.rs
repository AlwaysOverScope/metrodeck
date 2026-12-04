//! Git & Forge (GitHub / GitLab) repository contracts, project hookups, and operations.

use serde::{Deserialize, Serialize};

/// Canonical Git hosting provider kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitProviderKind {
    Github,
    Gitlab,
    Generic,
}

impl GitProviderKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Github => "github",
            Self::Gitlab => "gitlab",
            Self::Generic => "generic",
        }
    }
}

/// Summary of a remote GitHub or GitLab repository returned by `/api/v1/integrations/{id}/repos`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitRepoSummary {
    pub provider: GitProviderKind,
    pub full_name: String,
    pub name: String,
    #[serde(default)]
    pub owner: String,
    pub clone_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
    #[serde(default)]
    pub private: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Request to create a new remote repository on a connected GitHub or GitLab integration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateRemoteRepoRequest {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_true")]
    pub private: bool,
    /// Optional GitHub organization login or GitLab group namespace ID/path.
    #[serde(default)]
    pub namespace: Option<String>,
    /// Whether the remote forge should initialize the repository with a README.
    #[serde(default)]
    pub auto_init: bool,
}

/// How a new or existing project should be hooked up to Git.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectGitMode {
    /// Clone an existing GitHub, GitLab, or generic Git repository into the project workspace.
    Clone,
    /// Initialize a new local Git repository, create a new remote repo on GitHub/GitLab,
    /// add `origin`, and push the initial commit.
    CreateRemote,
    /// Initialize a fresh local Git repository (`git init`) and optionally configure `origin`.
    InitLocal,
}

/// Optional Git setup block accepted by `CreateProjectRequest` and `POST /api/v1/projects/{id}/git/init`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectGitSetup {
    pub mode: ProjectGitMode,
    /// Specific GitHub/GitLab integration ID to use (auto-resolves default connected provider if omitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration_id: Option<String>,
    /// Remote repository URL (required for `clone`, optional for `init_local`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
    /// Additional remote repository URLs to clone into sibling `.bare` worktrees and link to the project.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_remote_urls: Vec<String>,
    /// Remote repository name for `create_remote` (defaults to slugified project name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_name: Option<String>,
    /// Optional GitHub org or GitLab group namespace for `create_remote`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Visibility for newly created remote repositories (default: private = true).
    #[serde(default = "default_true")]
    pub private: bool,
    /// Default branch name (defaults to `"main"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
    /// Optional explicit local filesystem path for the repo (defaults to `<workspaces_dir>/<slug>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_path: Option<String>,
    /// Seed a starter `README.md` + `.gitignore` and initial commit when initializing a new repo.
    #[serde(default = "default_true")]
    pub create_readme: bool,
    /// Automatically push the initial commit to `origin` after `create_remote`.
    #[serde(default = "default_true")]
    pub push_initial_commit: bool,
}

/// Per-repository live Git status entry (for projects linked to multiple repositories).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectRepoGitStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_id: Option<String>,
    pub label: String,
    #[serde(default)]
    pub is_primary: bool,
    pub configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<GitProviderKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration_id: Option<String>,
    #[serde(default)]
    pub ahead: u32,
    #[serde(default)]
    pub behind: u32,
    #[serde(default)]
    pub dirty: bool,
    #[serde(default)]
    pub changed_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Live Git working-tree and remote status for a project workspace.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitStatusResponse {
    pub project_id: String,
    pub configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<GitProviderKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration_id: Option<String>,
    #[serde(default)]
    pub ahead: u32,
    #[serde(default)]
    pub behind: u32,
    #[serde(default)]
    pub dirty: bool,
    #[serde(default)]
    pub changed_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// All repositories bound to this project (primary + linked Git resources).
    #[serde(default)]
    pub repos: Vec<ProjectRepoGitStatus>,
}

/// Request body for `POST /api/v1/projects/{id}/git/fetch`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GitFetchRequest {
    #[serde(default)]
    pub remote: Option<String>,
    #[serde(default = "default_true")]
    pub prune: bool,
    #[serde(default)]
    pub integration_id: Option<String>,
    #[serde(default)]
    pub resource_id: Option<String>,
}

/// Request body for `POST /api/v1/projects/{id}/git/pull`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GitPullRequest {
    #[serde(default)]
    pub remote: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub rebase: bool,
    #[serde(default)]
    pub integration_id: Option<String>,
    #[serde(default)]
    pub resource_id: Option<String>,
}

/// Request body for `POST /api/v1/projects/{id}/git/push`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GitPushRequest {
    #[serde(default)]
    pub remote: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default = "default_true")]
    pub set_upstream: bool,
    #[serde(default)]
    pub force_with_lease: bool,
    #[serde(default)]
    pub integration_id: Option<String>,
    #[serde(default)]
    pub resource_id: Option<String>,
}

/// Structured output of a host-executed Git operation (`fetch`, `pull`, `push`, `clone`, `init`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitOperationResponse {
    pub ok: bool,
    pub operation: String,
    pub local_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    #[serde(default)]
    pub stdout: String,
    #[serde(default)]
    pub stderr: String,
    pub exit_code: i32,
}

fn default_true() -> bool {
    true
}
