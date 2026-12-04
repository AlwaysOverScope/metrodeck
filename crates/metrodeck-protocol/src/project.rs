use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::{ProjectGitSetup, ProjectInfraBinding};

/// Lifecycle state of a project (e.g., "Contract A", "Side Project Game B", "Home Automation").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectStatus {
    Active,
    Paused,
    Completed,
    Archived,
}

impl Default for ProjectStatus {
    fn default() -> Self {
        Self::Active
    }
}

/// Category of external or internal resource linked to a Project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectResourceKind {
    GithubRepo,
    GitlabRepo,
    GitRepo,
    LockAiHost,
    LockAiSandbox,
    Tool,
    Url,
    Custom(String),
}

/// A resource linked to a Project (e.g. a GitHub repo, `lock-ai` host/sandbox, custom tool, or doc link).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectResource {
    pub id: String,
    pub kind: ProjectResourceKind,
    /// Short display label, e.g. `"org/contract-a-api"` or `"pve-lockai-01"`.
    pub label: String,
    /// Target URI, repo URL, host/sandbox ID, or tool name.
    pub target: String,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// Category such as "contract", "side_project", "homelab", "personal", "ops".
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub status: ProjectStatus,
    /// Optional git repo / workspace seed directory used when spawning sandboxes for this project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_seed: Option<String>,
    /// Default host provider / node preference for agents working on this project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_host_id: Option<String>,
    /// Default managed Infra ID for 1-click session creation on this project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_infra_id: Option<String>,
    /// Multiple Infras bound to this project (with optional per-Infra workspace paths & modes).
    #[serde(default)]
    pub infra_bindings: Vec<ProjectInfraBinding>,
    /// Explicit baseline capability allowlist for this project (empty = deny all external capabilities).
    #[serde(default)]
    pub allowed_capabilities: Vec<String>,
    /// Resources linked to this project (GitHub repos, `lock-ai` hosts/sandboxes, tools, URLs).
    #[serde(default)]
    pub resources: Vec<ProjectResource>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateProjectRequest {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub workspace_seed: Option<String>,
    #[serde(default)]
    pub default_host_id: Option<String>,
    #[serde(default)]
    pub allowed_capabilities: Vec<String>,
    #[serde(default)]
    pub resources: Vec<ProjectResource>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    /// Optional Git bootstrap configuration so the newly created project starts already hooked up to Git.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<ProjectGitSetup>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkProjectResourceRequest {
    pub kind: ProjectResourceKind,
    pub label: String,
    pub target: String,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

/// Todo / Task status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Todo,
    Queued,
    InProgress,
    WaitingApproval,
    Blocked,
    Done,
    Cancelled,
}

impl Default for TaskStatus {
    fn default() -> Self {
        Self::Todo
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskPriority {
    Low,
    Normal,
    High,
    Urgent,
}

impl Default for TaskPriority {
    fn default() -> Self {
        Self::Normal
    }
}

/// A Todo / Task item inside a Project, assignable to an AI agent entity or a human operator.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskItem {
    pub id: String,
    pub project_id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub status: TaskStatus,
    #[serde(default)]
    pub priority: TaskPriority,
    /// Optional assigned Entity ID (e.g., an Agent entity or Person entity).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee_entity_id: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateTaskRequest {
    pub project_id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub priority: TaskPriority,
    #[serde(default)]
    pub assignee_entity_id: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub due_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateTaskRequest {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub status: Option<TaskStatus>,
    #[serde(default)]
    pub priority: Option<TaskPriority>,
    #[serde(default)]
    pub assignee_entity_id: Option<Option<String>>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
}
