//! AI Provider Integrations & Isolated Credential Contracts.
//!
//! `auto-entity` NEVER inherits or reuses the host OS user's personal CLI login files
//! (`~/.claude`, `~/.gemini`, `~/.codex`) or ambient shell API keys. Instead, operators
//! explicitly authenticate each AI provider integration (via interactive login such as
//! `claude auth login`, `codex login`, or Gemini/AGY OAuth, or via an explicit API key)
//! into an isolated `auto-entity`-managed credential profile, which is then wired into
//! `agy`, `claude`, and `codex` sessions spawned inside `lock-ai` sandboxes.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::AgentRuntime;

/// Supported AI coding-agent and Git forge providers that can be integrated in Configuration.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiProviderKind {
    Anthropic,
    Gemini,
    #[serde(rename = "openai")]
    OpenAi,
    Github,
    Gitlab,
    Custom(String),
}

impl AiProviderKind {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
            Self::OpenAi => "openai",
            Self::Github => "github",
            Self::Gitlab => "gitlab",
            Self::Custom(s) => s.as_str(),
        }
    }

    pub fn display_name(&self) -> &str {
        match self {
            Self::Anthropic => "Claude Code",
            Self::Gemini => "Gemini Antigravity",
            Self::OpenAi => "OpenAI Codex",
            Self::Github => "GitHub",
            Self::Gitlab => "GitLab",
            Self::Custom(s) => s.as_str(),
        }
    }

    pub fn is_git_provider(&self) -> bool {
        matches!(self, Self::Github | Self::Gitlab)
    }

    pub fn default_hostname(&self) -> Option<&'static str> {
        match self {
            Self::Github => Some("github.com"),
            Self::Gitlab => Some("gitlab.com"),
            _ => None,
        }
    }

    pub fn default_cli_binary(&self) -> Option<&'static str> {
        match self {
            Self::Anthropic => Some("claude"),
            Self::Gemini => Some("agy"),
            Self::OpenAi => Some("codex"),
            Self::Github => Some("gh"),
            Self::Gitlab => Some("glab"),
            Self::Custom(_) => None,
        }
    }

    pub fn default_runtimes(&self) -> Vec<AgentRuntime> {
        match self {
            Self::Anthropic => vec![AgentRuntime::Claude],
            Self::Gemini => vec![AgentRuntime::Agy],
            Self::OpenAi => vec![AgentRuntime::Codex],
            Self::Github | Self::Gitlab => Vec::new(),
            Self::Custom(s) => vec![AgentRuntime::Custom(s.clone())],
        }
    }

    pub fn for_runtime(runtime: &AgentRuntime) -> Option<Self> {
        match runtime {
            AgentRuntime::Claude => Some(Self::Anthropic),
            AgentRuntime::Agy => Some(Self::Gemini),
            AgentRuntime::Codex => Some(Self::OpenAi),
            AgentRuntime::Custom(_) => None,
        }
    }
}

/// How an operator authenticated this AI provider integration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationAuthMethod {
    /// Interactive CLI/OAuth login (e.g., `claude auth login`, `codex login --device-auth`, `agy` / Gemini OAuth).
    #[serde(rename = "cli_oauth", alias = "cli_o_auth")]
    CliOAuth,
    /// Explicit API key or access token stored exclusively in auto-entity's isolated credential store.
    ApiKey,
}

impl Default for IntegrationAuthMethod {
    fn default() -> Self {
        Self::CliOAuth
    }
}

/// Connection / authentication status of a provider integration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationStatus {
    Disconnected,
    LoggingIn,
    Connected,
    Expired,
    Error,
}

impl Default for IntegrationStatus {
    fn default() -> Self {
        Self::Disconnected
    }
}

/// Sanitized, API-safe record of a configured AI Provider Integration.
///
/// Raw tokens, OAuth refresh cookies, and API keys are NEVER stored in this struct
/// or exposed over REST/SSE APIs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderIntegration {
    pub id: String,
    pub name: String,
    pub provider: AiProviderKind,
    #[serde(default)]
    pub auth_method: IntegrationAuthMethod,
    #[serde(default)]
    pub status: IntegrationStatus,
    /// If true, newly spawned sessions for matching runtimes automatically select this integration.
    #[serde(default)]
    pub is_default: bool,
    /// Authenticated account display (e.g., email, org, or subscription tier).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_label: Option<String>,
    /// Masked credential indicator (e.g. `"OAuth profile"` or `"sk-ant-•••9f2a"`). Never the raw secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_hint: Option<String>,
    /// Optional explicit CLI binary path/name used for login and verification (e.g., `"claude"`, `"agy"`, `"codex"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_binary: Option<String>,
    /// Optional default model passed to sessions using this integration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    /// Always true by default: strictly isolates this profile from the host OS user's personal login creds.
    #[serde(default = "default_true")]
    pub isolate_from_host_user: bool,
    /// Runtimes that can consume this integration's credentials.
    #[serde(default)]
    pub supported_runtimes: Vec<AgentRuntime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_verified_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

fn default_true() -> bool {
    true
}

/// Request to create or update an AI Provider Integration definition.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpsertProviderIntegrationRequest {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    pub provider: AiProviderKind,
    #[serde(default)]
    pub auth_method: IntegrationAuthMethod,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub cli_binary: Option<String>,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub supported_runtimes: Vec<AgentRuntime>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

/// Request to start an interactive provider login flow (e.g. `claude auth login`, `codex login`, `gh auth login`, `glab auth login`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StartProviderLoginRequest {
    /// Optional provider-specific login mode:
    /// - Anthropic: `"claudeai"` (default), `"console"`, `"sso"`
    /// - OpenAI: `"device_auth"` (default), `"browser"`
    /// - Gemini/AGY: `"oauth"` (default), `"device_auth"`
    /// - GitHub: `"https"` (default), `"ssh"`
    /// - GitLab: `"web"` (default), `"device_auth"`
    #[serde(default)]
    pub mode: Option<String>,
    /// Optional email hint forwarded to login commands that support it (e.g., `claude auth login --email`).
    #[serde(default)]
    pub email: Option<String>,
    /// Optional hostname for GitHub Enterprise / self-hosted GitLab (defaults to `github.com` / `gitlab.com`).
    #[serde(default)]
    pub hostname: Option<String>,
    /// True when initiated from Android / remote client: suppresses popping a browser window on the
    /// daemon's host desktop so the mobile/remote client opens `auth_url` in its own browser (Chrome Custom Tabs).
    #[serde(default)]
    pub remote_client: bool,
}

/// Request to send interactive stdin input (e.g. pasted OAuth authorization code) to an active login flow.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderLoginInputRequest {
    pub input: String,
}

/// Request to store an explicit API key or OAuth/Personal Access Token into the integration's isolated credential vault,
/// OR bind it to an External Secret Manager reference (`op://`, `bw://`, `vault://`, `infisical://`, `env://`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetProviderCredentialsRequest {
    /// Explicit API key or personal access token (never read from host user's ambient environment).
    /// May be empty when `external_secret_ref` is supplied instead.
    #[serde(default)]
    pub secret: String,
    /// Optional External Secret Manager URI (`op://Vault/Item/field`, `bw://...`, `vault://...`, `infisical://...`, `env://VAR`).
    /// Syncs safely in `portable/integrations/` and resolves lazily on the trusted host!
    #[serde(default)]
    pub external_secret_ref: Option<String>,
    #[serde(default)]
    pub account_label: Option<String>,
    #[serde(default)]
    pub default_model: Option<String>,
    /// Optional hostname for GitHub Enterprise / self-hosted GitLab (e.g. `github.com`, `gitlab.company.com`).
    #[serde(default)]
    pub hostname: Option<String>,
    /// Optional Git commit author name (`user.name`) associated with this GitHub/GitLab account.
    #[serde(default)]
    pub git_user_name: Option<String>,
    /// Optional Git commit author email (`user.email`) associated with this GitHub/GitLab account.
    #[serde(default)]
    pub git_user_email: Option<String>,
}

/// Request to assign or change the isolated AI provider account used by a single agent session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetAgentIntegrationRequest {
    /// Target connected integration ID, or `None` to follow the provider's default account.
    #[serde(default)]
    pub integration_id: Option<String>,
    /// If true (default), restart any live local tmux session so the new account takes effect immediately.
    #[serde(default = "default_true")]
    pub restart_tmux: bool,
}

/// Request to sync all matching sessions of a provider (e.g., all Claude or all AGY sessions)
/// onto a specific logged-in integration account.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncIntegrationSessionsRequest {
    /// Also mark this account as the default for newly spawned sessions (default: true).
    #[serde(default = "default_true")]
    pub set_as_default: bool,
    /// Restart any live local tmux sessions that were updated so they pick up the new account.
    #[serde(default = "default_true")]
    pub restart_tmux: bool,
}

impl Default for SyncIntegrationSessionsRequest {
    fn default() -> Self {
        Self {
            set_as_default: true,
            restart_tmux: true,
        }
    }
}

/// Lifecycle state of an interactive CLI/OAuth login flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginFlowStatus {
    Starting,
    AwaitingUser,
    Succeeded,
    Failed,
    Cancelled,
}

/// Live snapshot of an active or recently completed interactive provider login session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderLoginSession {
    pub session_id: String,
    pub integration_id: String,
    pub provider: AiProviderKind,
    pub status: LoginFlowStatus,
    pub command: Vec<String>,
    /// Extracted OAuth/browser sign-in URL for the operator to open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_url: Option<String>,
    /// Extracted device authorization code (if device-code flow is used).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_code: Option<String>,
    /// Sanitized recent stdout/stderr lines from the isolated login process.
    #[serde(default)]
    pub output_lines: Vec<String>,
    pub started_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
