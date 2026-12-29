//! `metrodeck-cli` — Offline-capable command-line client for `metrodeck-daemon`.
//!
//! Maintains a local SQLite outbox so commands, approvals, and prompt dispatches queue durably
//! while offline and replay idempotently once connectivity returns.

mod outbox;

use std::io::Read as _;
use std::net::IpAddr;
use std::path::PathBuf;
use std::time::Duration;

use metrodeck_protocol::{
    AgentRuntime, CommandAction, CreateProjectRequest, CreateTaskRequest, DecideApprovalRequest,
    GitFetchRequest, GitPullRequest, GitPushRequest, ProjectGitMode, ProjectGitSetup,
    PromptAgentRequest, RecordUsageRequest, SetProviderCredentialsRequest, SpawnAgentRequest,
    StartProviderLoginRequest, SyncRequest, SyncResponse, TaskPriority, UpdateUsageConfigRequest,
};
use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use serde_json::Value;
use zeroize::Zeroize as _;

use crate::outbox::LocalOutbox;

fn default_outbox_db_path() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_STATE_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed)
                .join("metrodeck")
                .join("cli-outbox.db");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed)
                .join(".local")
                .join("state")
                .join("metrodeck")
                .join("cli-outbox.db");
        }
    }
    PathBuf::from(".metrodeck-cli-outbox.db")
}

/// Validate a URL path segment identifier (`project_id`, `integration_id`) against traversal
/// and URL injection (`/`, `..`, `?`, `#`, whitespace, control chars).
fn validate_path_id<'a>(label: &str, raw: &'a str) -> Result<&'a str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 || trimmed.contains("..") {
        bail!("invalid {label}: empty, too long, or contains '..'");
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        bail!("invalid {label}: must contain only ASCII alphanumeric, '.', '_' or '-'");
    }
    Ok(trimmed)
}

fn is_loopback_host(host: &str) -> bool {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    if lower == "localhost" {
        return true;
    }
    let unbracketed = lower
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&lower);
    unbracketed
        .parse::<IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

/// Require `https://` before transmitting secrets to any non-loopback daemon URL.
fn ensure_https_for_non_loopback_secret(server_url: &str) -> Result<()> {
    let parsed = reqwest::Url::parse(server_url.trim()).context("invalid --server URL")?;
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow::anyhow!("--server URL missing host"))?;
    match parsed.scheme() {
        "https" => Ok(()),
        "http" if is_loopback_host(host) => Ok(()),
        "http" => bail!(
            "refusing to send credentials over plaintext http:// to non-loopback server '{host}'; use https://"
        ),
        other => bail!("unsupported --server URL scheme '{other}'"),
    }
}

const CLI_LONG_VERSION: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    " (",
    env!("AE_GIT_SHA"),
    " ",
    env!("AE_GIT_BRANCH"),
    " ",
    env!("AE_BUILD_PROFILE"),
    " ",
    env!("AE_TARGET_TRIPLE"),
    " built ",
    env!("AE_BUILD_TIME"),
    ")"
);

#[derive(Debug, Parser)]
#[command(
    name = "metrodeck",
    about = "MetroDeck Offline-Resilient Operator CLI",
    version = env!("CARGO_PKG_VERSION"),
    long_version = CLI_LONG_VERSION
)]
struct Cli {
    /// Core daemon base URL.
    #[arg(long, env = "METRODECK_SERVER_URL", default_value = "http://127.0.0.1:8420")]
    server: String,

    /// Client identifier for durable sync outbox.
    #[arg(long, env = "METRODECK_CLIENT_ID", default_value = "metrodeck-cli")]
    client_id: String,

    /// Path to local SQLite offline outbox database (defaults to `$XDG_STATE_HOME/metrodeck/cli-outbox.db` or `~/.local/state/metrodeck/cli-outbox.db`).
    #[arg(long, env = "METRODECK_OUTBOX_DB")]
    outbox_db: Option<PathBuf>,

    /// Queue the command in the local outbox without contacting the server yet (offline mode).
    #[arg(long)]
    offline: bool,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Print CLI and connected daemon version / build metadata.
    Version,
    /// Check for updates, change release channel, apply updates, roll back, or restart daemon.
    Update {
        /// Force a fresh update check (default if no action flag is given).
        #[arg(long)]
        check: bool,
        /// Download/pull and install or rebuild the latest update.
        #[arg(long)]
        apply: bool,
        /// Also rebuild the sibling dashboard when applying a git source update.
        #[arg(long)]
        rebuild_dashboard: bool,
        /// Automatically restart metrodeck-daemon after applying an update.
        #[arg(long)]
        auto_restart: bool,
        /// Restore the previous metrodeck-daemon backup binary.
        #[arg(long)]
        rollback: bool,
        /// Gracefully restart metrodeck-daemon.
        #[arg(long)]
        restart: bool,
        /// Change update channel (`stable`, `beta`, `nightly`, or `git`).
        #[arg(long)]
        channel: Option<String>,
        /// Set or clear a custom self-hosted release manifest URL.
        #[arg(long)]
        manifest_url: Option<String>,
    },
    /// Fetch dashboard overview (infra + entities + pending approvals).
    Status,
    /// Flush queued offline commands and pull missed events via durable `/api/v1/sync`.
    Sync,
    /// Create a project (e.g., "Contract A", "Side Project Game B"), optionally hooked up to Git.
    ProjectCreate {
        name: String,
        #[arg(long, default_value = "")]
        category: String,
        #[arg(long, default_value = "")]
        description: String,
        #[arg(long)]
        workspace_seed: Option<String>,
        /// Optional Git bootstrap mode: `clone`, `create_remote`, or `init_local`.
        #[arg(long)]
        git_mode: Option<String>,
        /// Remote Git URL (for `--git-mode clone` or `init_local`).
        #[arg(long)]
        git_remote: Option<String>,
        /// Connected GitHub/GitLab integration ID (e.g. `int_github`, `int_gitlab`).
        #[arg(long)]
        git_integration: Option<String>,
        /// Remote repository name for `--git-mode create_remote` (defaults to slug of project name).
        #[arg(long)]
        git_repo_name: Option<String>,
        /// Make newly created remote repository public instead of private.
        #[arg(long)]
        git_public: bool,
        /// Default branch name (default: `main`).
        #[arg(long)]
        git_branch: Option<String>,
    },
    /// Inspect Git status for a project workspace.
    ProjectGitStatus { project_id: String },
    /// Fetch remote refs for a project using isolated GitHub/GitLab credentials.
    ProjectGitFetch {
        project_id: String,
        #[arg(long)]
        remote: Option<String>,
    },
    /// Pull latest commits for a project using isolated GitHub/GitLab credentials.
    ProjectGitPull {
        project_id: String,
        #[arg(long)]
        remote: Option<String>,
        #[arg(long)]
        branch: Option<String>,
        #[arg(long)]
        rebase: bool,
    },
    /// Push commits for a project using isolated GitHub/GitLab credentials.
    ProjectGitPush {
        project_id: String,
        #[arg(long)]
        remote: Option<String>,
        #[arg(long)]
        branch: Option<String>,
    },
    /// Add a todo/task item under a project.
    TaskCreate {
        project_id: String,
        title: String,
        #[arg(long, default_value = "")]
        description: String,
        #[arg(long)]
        assignee: Option<String>,
    },
    /// Spawn an AI agent shell (`agy`, `claude`, `codex`, or custom) inside a `lock-ai` sandbox.
    AgentSpawn {
        name: String,
        #[arg(long, default_value = "agy")]
        runtime: String,
        #[arg(long, default_value = "worker")]
        role: String,
        #[arg(long)]
        project_id: Option<String>,
        #[arg(long)]
        host_id: Option<String>,
        #[arg(long)]
        sandbox_id: Option<String>,
        #[arg(long)]
        integration_id: Option<String>,
    },
    /// Send a prompt to an agent entity (durable & deduplicated).
    AgentPrompt { agent_id: String, prompt: String },
    /// List configured AI & Git provider integrations (Anthropic, Gemini/AGY, OpenAI, GitHub, GitLab, custom).
    Integrations,
    /// Start an isolated interactive login flow (e.g., `claude auth login`, `gh auth login`, `glab auth login`).
    IntegrationLogin {
        /// Integration ID (e.g. `int_anthropic`, `int_gemini`, `int_openai`, `int_github`, `int_gitlab`).
        integration_id: String,
        /// Optional provider login mode (`claudeai`, `console`, `sso`, `device_auth`, `browser`, `web`, `https`, `ssh`).
        #[arg(long)]
        mode: Option<String>,
        /// Optional email hint for the login flow.
        #[arg(long)]
        email: Option<String>,
        /// Optional hostname for GitHub Enterprise / self-hosted GitLab.
        #[arg(long)]
        hostname: Option<String>,
    },
    /// Store an explicit API key or Personal Access Token into an integration's isolated credential vault.
    IntegrationSetKey {
        integration_id: String,
        /// Deprecated positional secret (exposes credentials in process argv; prefer `--secret-stdin`, `--secret-file`, or `METRODECK_SECRET`).
        secret: Option<String>,
        /// Read the secret from standard input (trimmed of trailing newlines).
        #[arg(long)]
        secret_stdin: bool,
        /// Read the secret from a regular (non-symlink) file on disk (trimmed of trailing newlines).
        #[arg(long)]
        secret_file: Option<PathBuf>,
        #[arg(long)]
        label: Option<String>,
        #[arg(long)]
        model: Option<String>,
        /// Optional hostname for GitHub Enterprise / self-hosted GitLab.
        #[arg(long)]
        hostname: Option<String>,
        /// Optional Git commit author name (`user.name`).
        #[arg(long)]
        git_name: Option<String>,
        /// Optional Git commit author email (`user.email`).
        #[arg(long)]
        git_email: Option<String>,
    },
    /// List remote repositories accessible via a connected GitHub or GitLab integration.
    IntegrationRepos { integration_id: String },
    /// Show subscription session limits remaining & unified multi-provider API spend bar.
    Usage,
    /// Set the monthly API spend budget (in USD) for the unified API cost bar.
    UsageBudget { budget_usd: f64 },
    /// Record token/cost usage for an integration.
    UsageRecord {
        integration_id: String,
        #[arg(long, default_value_t = 0)]
        input_tokens: u64,
        #[arg(long, default_value_t = 0)]
        output_tokens: u64,
        #[arg(long)]
        cost_usd: Option<f64>,
        #[arg(long)]
        model: Option<String>,
    },
    /// Verify isolated provider credentials without touching host user login state.
    IntegrationVerify { integration_id: String },
    /// Log out of an integration and wipe its isolated credentials.
    IntegrationLogout { integration_id: String },
    /// List pending approvals/reviews (invoices, lock-ai permission requests).
    Approvals,
    /// Approve or deny a pending review/approval item.
    Approve {
        approval_id: String,
        #[arg(long)]
        deny: bool,
        #[arg(long)]
        note: Option<String>,
    },
    /// List infra & UPS telemetry snapshots.
    Infra,
    /// List sessions via the Clawtree alternative view.
    ClawtreeSessions,
    /// Send a message via the Clawtree alternative view.
    ClawtreeSend { to: String, message: String },
    /// Generate a hybrid Post-Quantum (`Ed25519 + ML-DSA-65`) release signing keypair.
    PqcKeygen {
        /// Optional path to write the private signing key (`mdk_hsk1:...`, mode 0600).
        #[arg(long)]
        out_secret: Option<PathBuf>,
    },
    /// Sign a release binary or artifact with a hybrid `Ed25519 + ML-DSA-65` signing key.
    PqcSign {
        /// File to sign.
        file: PathBuf,
        /// Path to the `mdk_hsk1:...` private signing key file (or set `METRODECK_RELEASE_SIGNING_KEY`).
        #[arg(long, env = "METRODECK_RELEASE_SIGNING_KEY_FILE")]
        key_file: Option<PathBuf>,
    },
    /// Verify a hybrid `Ed25519 + ML-DSA-65` release signature against a file.
    PqcVerify {
        /// File to verify.
        file: PathBuf,
        /// Hybrid signature string (`mdk_hsig1:...`).
        #[arg(long)]
        signature: String,
        /// Hybrid verifying public key (`mdk_hpk1:...`).
        #[arg(long)]
        public_key: String,
    },
    /// Attach interactively to a persistent `metrodeck-pty` session (falling back to legacy `tmux`).
    Attach {
        /// Session name (e.g. `ae_agent_1234` or bare agent id).
        session: String,
        /// Override `metrodeck-pty` socket/endpoint path.
        #[arg(long, env = "METRODECK_PTY_SOCKET")]
        socket: Option<PathBuf>,
    },
    /// Inspect `metrodeck-pty` sidecar health, active PTY sessions, and legacy `tmux` sessions.
    TerminalStatus,
    /// Migrate idle legacy `tmux` agent sessions over to `metrodeck-pty` atomically.
    TerminalMigrate {
        /// Optional single agent entity ID to migrate.
        #[arg(long)]
        agent_id: Option<String>,
        /// Bypass busy/attached/non-resumable safety guards.
        #[arg(long)]
        force: bool,
        /// Inspect what would migrate without spawning or killing any sessions.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Debug, Clone)]
struct ClientOpts {
    server: String,
    client_id: String,
    outbox_db: PathBuf,
    offline: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    // Enable pure-Rust hybrid Post-Quantum TLS 1.3 (`X25519MLKEM768`) for all outbound CLI HTTPS.
    let pqc_tls_active = metrodeck_vault::install_pqc_rustls_provider();

    let Cli {
        server,
        client_id,
        outbox_db,
        offline,
        cmd,
    } = Cli::parse();
    let opts = ClientOpts {
        server,
        client_id,
        outbox_db: outbox_db.unwrap_or_else(default_outbox_db_path),
        offline,
    };
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()?;
    let outbox = LocalOutbox::open(&opts.outbox_db)?;

    match cmd {
        Cmd::Version => {
            let cli_info = serde_json::json!({
                "version": env!("CARGO_PKG_VERSION"),
                "git_sha": env!("AE_GIT_SHA"),
                "git_branch": env!("AE_GIT_BRANCH"),
                "build_profile": env!("AE_BUILD_PROFILE"),
                "target": env!("AE_TARGET_TRIPLE"),
                "build_time": env!("AE_BUILD_TIME"),
                "pqc_tls_active": pqc_tls_active,
                "tls_kx_groups": metrodeck_vault::active_tls_kx_group_names(),
            });
            let url = format!("{}/api/v1/system/version", opts.server.trim_end_matches('/'));
            let daemon_info = match http.get(&url).send().await {
                Ok(r) if r.status().is_success() => r.json::<Value>().await.ok(),
                _ => None,
            };
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "cli": cli_info,
                    "daemon": daemon_info
                        .as_ref()
                        .and_then(|v| v.get("version_info"))
                        .cloned()
                        .unwrap_or_else(|| serde_json::json!({ "reachable": false })),
                }))?
            );
        }
        Cmd::Update {
            check,
            apply,
            rebuild_dashboard,
            auto_restart,
            rollback,
            restart,
            channel,
            manifest_url,
        } => {
            let base = opts.server.trim_end_matches('/');
            if channel.is_some() || manifest_url.is_some() {
                let mut patch = serde_json::Map::new();
                if let Some(ch) = channel {
                    patch.insert("channel".into(), Value::String(ch));
                }
                if let Some(mu) = manifest_url {
                    patch.insert("custom_manifest_url".into(), Value::String(mu));
                }
                let v: Value = http
                    .put(format!("{base}/api/v1/system/update/config"))
                    .json(&Value::Object(patch))
                    .send()
                    .await?
                    .json()
                    .await?;
                println!("{}", serde_json::to_string_pretty(&v)?);
                if !check && !apply && !rollback && !restart {
                    return Ok(());
                }
            }
            if rollback {
                let v: Value = http
                    .post(format!("{base}/api/v1/system/update/rollback"))
                    .send()
                    .await?
                    .json()
                    .await?;
                println!("{}", serde_json::to_string_pretty(&v)?);
                return Ok(());
            }
            if restart && !apply {
                let v: Value = http
                    .post(format!("{base}/api/v1/system/restart"))
                    .send()
                    .await?
                    .json()
                    .await?;
                println!("{}", serde_json::to_string_pretty(&v)?);
                return Ok(());
            }
            if apply {
                let v: Value = http
                    .post(format!("{base}/api/v1/system/update/apply"))
                    .json(&serde_json::json!({
                        "rebuild_dashboard": rebuild_dashboard,
                        "auto_restart": auto_restart || restart,
                    }))
                    .send()
                    .await?
                    .json()
                    .await?;
                println!("{}", serde_json::to_string_pretty(&v)?);
                return Ok(());
            }
            // Default / --check
            let v: Value = http
                .post(format!("{base}/api/v1/system/update/check"))
                .send()
                .await?
                .json()
                .await?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Cmd::Status => {
            let url = format!("{}/api/v1/dashboard/overview", opts.server.trim_end_matches('/'));
            let v: Value = http.get(&url).send().await?.json().await?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Cmd::Sync => {
            flush_and_sync(&http, &opts.server, &opts.client_id, &outbox).await?;
        }
        Cmd::ProjectCreate {
            name,
            category,
            description,
            workspace_seed,
            git_mode,
            git_remote,
            git_integration,
            git_repo_name,
            git_public,
            git_branch,
        } => {
            let git = match git_mode.as_deref() {
                Some("clone") => Some(ProjectGitSetup {
                    mode: ProjectGitMode::Clone,
                    integration_id: git_integration,
                    remote_url: git_remote,
                    additional_remote_urls: Vec::new(),
                    repo_name: None,
                    namespace: None,
                    private: !git_public,
                    default_branch: git_branch,
                    local_path: workspace_seed.clone(),
                    create_readme: false,
                    push_initial_commit: false,
                }),
                Some("create_remote") => Some(ProjectGitSetup {
                    mode: ProjectGitMode::CreateRemote,
                    integration_id: git_integration,
                    remote_url: None,
                    additional_remote_urls: Vec::new(),
                    repo_name: git_repo_name,
                    namespace: None,
                    private: !git_public,
                    default_branch: git_branch,
                    local_path: workspace_seed.clone(),
                    create_readme: true,
                    push_initial_commit: true,
                }),
                Some("init_local") => Some(ProjectGitSetup {
                    mode: ProjectGitMode::InitLocal,
                    integration_id: git_integration,
                    remote_url: git_remote,
                    additional_remote_urls: Vec::new(),
                    repo_name: None,
                    namespace: None,
                    private: !git_public,
                    default_branch: git_branch,
                    local_path: workspace_seed.clone(),
                    create_readme: true,
                    push_initial_commit: false,
                }),
                Some(other) => anyhow::bail!(
                    "unknown --git-mode '{other}'; expected clone, create_remote, or init_local"
                ),
                None => None,
            };
            enqueue_or_sync(
                &http,
                &opts,
                &outbox,
                CommandAction::CreateProject(CreateProjectRequest {
                    name,
                    description,
                    category,
                    workspace_seed,
                    default_host_id: None,
                    allowed_capabilities: Vec::new(),
                    resources: Vec::new(),
                    metadata: Default::default(),
                    git,
                }),
            )
            .await?;
        }
        Cmd::ProjectGitStatus { project_id } => {
            let pid = validate_path_id("project_id", &project_id)?;
            let url = format!(
                "{}/api/v1/projects/{pid}/git/status",
                opts.server.trim_end_matches('/')
            );
            let v: Value = http.get(&url).send().await?.json().await?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Cmd::ProjectGitFetch { project_id, remote } => {
            let pid = validate_path_id("project_id", &project_id)?;
            let url = format!(
                "{}/api/v1/projects/{pid}/git/fetch",
                opts.server.trim_end_matches('/')
            );
            let v: Value = http
                .post(&url)
                .json(&GitFetchRequest {
                    remote,
                    prune: true,
                    integration_id: None,
                    resource_id: None,
                })
                .send()
                .await?
                .json()
                .await?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Cmd::ProjectGitPull {
            project_id,
            remote,
            branch,
            rebase,
        } => {
            let pid = validate_path_id("project_id", &project_id)?;
            let url = format!(
                "{}/api/v1/projects/{pid}/git/pull",
                opts.server.trim_end_matches('/')
            );
            let v: Value = http
                .post(&url)
                .json(&GitPullRequest {
                    remote,
                    branch,
                    rebase,
                    integration_id: None,
                    resource_id: None,
                })
                .send()
                .await?
                .json()
                .await?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Cmd::ProjectGitPush {
            project_id,
            remote,
            branch,
        } => {
            let pid = validate_path_id("project_id", &project_id)?;
            let url = format!(
                "{}/api/v1/projects/{pid}/git/push",
                opts.server.trim_end_matches('/')
            );
            let v: Value = http
                .post(&url)
                .json(&GitPushRequest {
                    remote,
                    branch,
                    set_upstream: true,
                    force_with_lease: false,
                    integration_id: None,
                    resource_id: None,
                })
                .send()
                .await?
                .json()
                .await?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Cmd::TaskCreate {
            project_id,
            title,
            description,
            assignee,
        } => {
            enqueue_or_sync(
                &http,
                &opts,
                &outbox,
                CommandAction::CreateTask(CreateTaskRequest {
                    project_id,
                    title,
                    description,
                    priority: TaskPriority::Normal,
                    assignee_entity_id: assignee,
                    tags: Vec::new(),
                    due_at: None,
                }),
            )
            .await?;
        }
        Cmd::AgentSpawn {
            name,
            runtime,
            role,
            project_id,
            host_id,
            sandbox_id,
            integration_id,
        } => {
            let rt = match runtime.to_lowercase().as_str() {
                "agy" => AgentRuntime::Agy,
                "claude" => AgentRuntime::Claude,
                "codex" => AgentRuntime::Codex,
                other => AgentRuntime::Custom(other.to_string()),
            };
            enqueue_or_sync(
                &http,
                &opts,
                &outbox,
                CommandAction::SpawnAgent(SpawnAgentRequest {
                    name,
                    runtime: rt,
                    role,
                    host_id,
                    infra_id: None,
                    sandbox_id,
                    project_id,
                    integration_id,
                    mcp_ids: Vec::new(),
                    workspace_seed: None,
                    initial_prompt: None,
                    yolo: false,
                    permission_mode: None,
                    execution_target: Default::default(),
                    execution_distro: None,
                    model: None,
                    effort: None,
                    transport: Default::default(),
                    worktree_mode: Default::default(),
                    worktree_branch: None,
                    shared_worktree_agent_id: None,
                }),
            )
            .await?;
        }
        Cmd::AgentPrompt { agent_id, prompt } => {
            enqueue_or_sync(
                &http,
                &opts,
                &outbox,
                CommandAction::PromptAgent {
                    agent_id,
                    request: PromptAgentRequest {
                        prompt,
                        source: Some(opts.client_id.clone()),
                        metadata: Default::default(),
                    },
                },
            )
            .await?;
        }
        Cmd::Integrations => {
            let url = format!("{}/api/v1/integrations", opts.server.trim_end_matches('/'));
            let v: Value = http.get(&url).send().await?.json().await?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Cmd::IntegrationLogin {
            integration_id,
            mode,
            email,
            hostname,
        } => {
            let iid = validate_path_id("integration_id", &integration_id)?;
            let url = format!(
                "{}/api/v1/integrations/{iid}/login",
                opts.server.trim_end_matches('/')
            );
            let v: Value = http
                .post(&url)
                .json(&StartProviderLoginRequest {
                    mode,
                    email,
                    hostname,
                    remote_client: false,
                })
                .send()
                .await?
                .json()
                .await?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Cmd::IntegrationSetKey {
            integration_id,
            secret,
            secret_stdin,
            secret_file,
            label,
            model,
            hostname,
            git_name,
            git_email,
        } => {
            let iid = validate_path_id("integration_id", &integration_id)?;
            ensure_https_for_non_loopback_secret(&opts.server)?;
            let mut secret_val = resolve_cli_secret(secret_stdin, secret_file.as_deref(), secret)?;
            let url = format!(
                "{}/api/v1/integrations/{iid}/credentials",
                opts.server.trim_end_matches('/')
            );
            let mut req_body = SetProviderCredentialsRequest {
                secret: secret_val.clone(),
                external_secret_ref: None,
                account_label: label,
                default_model: model,
                hostname,
                git_user_name: git_name,
                git_user_email: git_email,
            };
            secret_val.zeroize();
            let send_res = http.post(&url).json(&req_body).send().await;
            req_body.secret.zeroize();
            let v: Value = send_res?.json().await?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Cmd::IntegrationRepos { integration_id } => {
            let iid = validate_path_id("integration_id", &integration_id)?;
            let url = format!(
                "{}/api/v1/integrations/{iid}/repos",
                opts.server.trim_end_matches('/')
            );
            let v: Value = http.get(&url).send().await?.json().await?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Cmd::Usage => {
            let url = format!("{}/api/v1/usage/summary", opts.server.trim_end_matches('/'));
            let v: Value = http.get(&url).send().await?.json().await?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Cmd::UsageBudget { budget_usd } => {
            let url = format!("{}/api/v1/usage/config", opts.server.trim_end_matches('/'));
            let v: Value = http
                .put(&url)
                .json(&UpdateUsageConfigRequest {
                    monthly_api_budget_usd: Some(budget_usd),
                    ..Default::default()
                })
                .send()
                .await?
                .json()
                .await?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Cmd::UsageRecord {
            integration_id,
            input_tokens,
            output_tokens,
            cost_usd,
            model,
        } => {
            let url = format!("{}/api/v1/usage/record", opts.server.trim_end_matches('/'));
            let v: Value = http
                .post(&url)
                .json(&RecordUsageRequest {
                    integration_id,
                    agent_id: None,
                    project_id: None,
                    model,
                    input_tokens,
                    output_tokens,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    cost_usd,
                    source: Some("cli".into()),
                })
                .send()
                .await?
                .json()
                .await?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Cmd::IntegrationVerify { integration_id } => {
            let iid = validate_path_id("integration_id", &integration_id)?;
            let url = format!(
                "{}/api/v1/integrations/{iid}/verify",
                opts.server.trim_end_matches('/')
            );
            let v: Value = http.post(&url).send().await?.json().await?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Cmd::IntegrationLogout { integration_id } => {
            let iid = validate_path_id("integration_id", &integration_id)?;
            let url = format!(
                "{}/api/v1/integrations/{iid}/logout",
                opts.server.trim_end_matches('/')
            );
            let v: Value = http.post(&url).send().await?.json().await?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Cmd::Approvals => {
            let url = format!(
                "{}/api/v1/approvals?pending_only=true",
                opts.server.trim_end_matches('/')
            );
            let v: Value = http.get(&url).send().await?.json().await?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Cmd::Approve {
            approval_id,
            deny,
            note,
        } => {
            enqueue_or_sync(
                &http,
                &opts,
                &outbox,
                CommandAction::DecideApproval {
                    approval_id,
                    decision: DecideApprovalRequest {
                        approve: !deny,
                        note,
                        decided_by: Some(opts.client_id.clone()),
                        override_args: None,
                    },
                },
            )
            .await?;
        }
        Cmd::Infra => {
            let url = format!("{}/api/v1/infra", opts.server.trim_end_matches('/'));
            let v: Value = http.get(&url).send().await?.json().await?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Cmd::ClawtreeSessions => {
            let url = format!(
                "{}/api/v1/clawtree/sessions",
                opts.server.trim_end_matches('/')
            );
            let v: Value = http.get(&url).send().await?.json().await?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Cmd::ClawtreeSend { to, message } => {
            enqueue_or_sync(
                &http,
                &opts,
                &outbox,
                CommandAction::ClawtreeSend { to, message },
            )
            .await?;
        }
        Cmd::PqcKeygen { out_secret } => {
            use std::io::Write as _;
            use zeroize::Zeroize as _;

            let kp = metrodeck_vault::HybridSigningKeypair::generate()?;
            let pub_encoded = kp.verifying_key().to_encoded();
            let mut sec_encoded = kp.to_encoded()?;
            if let Some(path) = out_secret {
                let mut opts = std::fs::OpenOptions::new();
                opts.create_new(true).write(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    opts.mode(0o600);
                }
                let write_res = (|| -> std::io::Result<()> {
                    let mut f = opts.open(&path)?;
                    f.write_all(sec_encoded.as_bytes())?;
                    f.write_all(b"\n")?;
                    f.flush()?;
                    Ok(())
                })();
                sec_encoded.zeroize();
                write_res?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "algorithm": "Ed25519 + ML-DSA-65 (NIST FIPS 204)",
                        "public_key": pub_encoded,
                        "secret_key_path": path.display().to_string(),
                    }))?
                );
            } else {
                let output = serde_json::to_string_pretty(&serde_json::json!({
                    "algorithm": "Ed25519 + ML-DSA-65 (NIST FIPS 204)",
                    "public_key": pub_encoded,
                    "secret_key": sec_encoded,
                }))?;
                sec_encoded.zeroize();
                println!("{output}");
            }
        }
        Cmd::PqcSign { file, key_file } => {
            let mut key_raw = if let Some(path) = key_file {
                std::fs::read_to_string(&path)?
            } else if let Ok(env_key) = std::env::var("METRODECK_RELEASE_SIGNING_KEY") {
                env_key
            } else {
                anyhow::bail!("Provide --key-file or set METRODECK_RELEASE_SIGNING_KEY");
            };
            let kp_res = metrodeck_vault::HybridSigningKeypair::from_encoded(&key_raw);
            key_raw.zeroize();
            let kp = kp_res?;
            let bytes = std::fs::read(&file)?;
            let sig = kp.sign(&bytes)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "file": file.display().to_string(),
                    "bytes": bytes.len(),
                    "algorithm": "Ed25519 + ML-DSA-65 (NIST FIPS 204)",
                    "public_key": kp.verifying_key().to_encoded(),
                    "signature": sig.to_encoded(),
                }))?
            );
        }
        Cmd::PqcVerify {
            file,
            signature,
            public_key,
        } => {
            let vk = metrodeck_vault::HybridVerifyingKey::from_encoded(&public_key)?;
            let sig = metrodeck_vault::HybridSignature::from_encoded(&signature)?;
            let bytes = std::fs::read(&file)?;
            let valid = vk.verify(&bytes, &sig);
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "file": file.display().to_string(),
                    "valid": valid,
                    "algorithm": "Ed25519 + ML-DSA-65 (NIST FIPS 204)",
                }))?
            );
            if !valid {
                anyhow::bail!("Hybrid Ed25519 + ML-DSA-65 signature verification FAILED");
            }
        }
        Cmd::Attach { session, socket } => {
            use std::io::Write as _;
            let bare = session.trim().trim_start_matches('=').trim_end_matches(':');
            let sock = socket.unwrap_or_else(metrodeck_pty::default_socket_path);
            let ep = metrodeck_pty::client::Endpoint::from_socket_path(&sock);

            let mut attached_opt = None;
            if let Ok(mut probe) = metrodeck_pty::PtyClient::connect(&ep).await {
                if probe.info(bare).await.ok().flatten().is_some() {
                    if let Ok(client) = metrodeck_pty::PtyClient::connect(&ep).await {
                        attached_opt = Some(client.attach(bare, true).await?);
                    }
                }
            }

            if let Some(attached) = attached_opt {
                eprintln!("[metrodeck attach: connected to metrodeck-pty session '{bare}' — press Ctrl-] to detach]");
                let (mut reader, mut writer) = attached.split();
                let stdin_task = tokio::task::spawn_blocking(move || -> Result<()> {
                    let mut stdin = std::io::stdin();
                    let mut buf = [0u8; 1024];
                    loop {
                        let n = stdin.read(&mut buf)?;
                        if n == 0 {
                            break;
                        }
                        if buf[..n].contains(&0x1d) {
                            let _ = tokio::runtime::Handle::current().block_on(writer.detach());
                            break;
                        }
                        if tokio::runtime::Handle::current()
                            .block_on(writer.send_bytes(&buf[..n]))
                            .is_err()
                        {
                            break;
                        }
                    }
                    Ok(())
                });
                while let Some(ev) = reader.next_event().await? {
                    match ev {
                        metrodeck_pty::AttachedEvent::Snapshot { ansi, .. } => {
                            let mut out = std::io::stdout();
                            out.write_all(b"\x1b[2J\x1b[H")?;
                            out.write_all(&ansi)?;
                            out.flush()?;
                        }
                        metrodeck_pty::AttachedEvent::Output(data) => {
                            let mut out = std::io::stdout();
                            out.write_all(&data)?;
                            out.flush()?;
                        }
                        metrodeck_pty::AttachedEvent::SessionEvent(
                            metrodeck_pty::SessionEvent::Exited { exit_code, .. },
                        ) => {
                            eprintln!("\r\n[metrodeck-pty: session exited ({exit_code:?})]");
                            break;
                        }
                        metrodeck_pty::AttachedEvent::SessionEvent(_) => {}
                    }
                }
                stdin_task.abort();
            } else {
                // Fall back to legacy tmux attach when session is not yet migrated to metrodeck-pty.
                let mut cmd = std::process::Command::new("tmux");
                if let Some(tmux_sock) = std::env::var("AE_TMUX_SOCKET")
                    .ok()
                    .or_else(|| std::env::var("METRODECK_TMUX_SOCKET").ok())
                {
                    let trimmed = tmux_sock.trim();
                    if !trimmed.is_empty() {
                        cmd.args(["-L", trimmed]);
                    }
                }
                cmd.args(["attach-session", "-t", &format!("={bare}")]);
                let status = cmd
                    .status()
                    .with_context(|| format!("session '{bare}' not found in metrodeck-pty and failed to invoke legacy tmux"))?;
                if !status.success() {
                    bail!("tmux attach exited with status {status}");
                }
            }
        }
        Cmd::TerminalStatus => {
            let url = format!(
                "{}/api/v1/system/terminal/status",
                opts.server.trim_end_matches('/')
            );
            let resp: Value = http
                .get(&url)
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            println!("{}", serde_json::to_string_pretty(&resp)?);
        }
        Cmd::TerminalMigrate {
            agent_id,
            force,
            dry_run,
        } => {
            let url = format!(
                "{}/api/v1/system/terminal/migrate",
                opts.server.trim_end_matches('/')
            );
            let resp: Value = http
                .post(&url)
                .json(&serde_json::json!({
                    "agent_id": agent_id,
                    "force": force,
                    "dry_run": dry_run,
                }))
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            println!("{}", serde_json::to_string_pretty(&resp)?);
        }
    }

    Ok(())
}

fn read_secret_from_file(path: &std::path::Path) -> Result<String> {
    let meta = std::fs::symlink_metadata(path)
        .with_context(|| format!("inspect secret file '{}'", path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        bail!(
            "refusing symlink or non-regular secret file '{}'",
            path.display()
        );
    }
    let mut buf = std::fs::read_to_string(path)
        .with_context(|| format!("read secret file '{}'", path.display()))?;
    let trimmed = buf.trim_end_matches(['\r', '\n']).to_string();
    buf.zeroize();
    if trimmed.trim().is_empty() {
        bail!("secret file '{}' must not be empty", path.display());
    }
    Ok(trimmed)
}

fn resolve_cli_secret(
    secret_stdin: bool,
    secret_file: Option<&std::path::Path>,
    positional_secret: Option<String>,
) -> Result<String> {
    let explicit_sources =
        usize::from(secret_stdin) + usize::from(secret_file.is_some()) + usize::from(positional_secret.is_some());
    if explicit_sources > 1 {
        bail!("specify only one of --secret-stdin, --secret-file, or positional secret");
    }

    let mut secret_val = if secret_stdin {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .context("read secret from stdin")?;
        let trimmed = buf.trim_end_matches(['\r', '\n']).to_string();
        buf.zeroize();
        trimmed
    } else if let Some(path) = secret_file {
        read_secret_from_file(path)?
    } else if let Some(s) = positional_secret {
        eprintln!(
            "warning: passing a secret as a positional CLI argument exposes it in process argv; prefer --secret-stdin, --secret-file, or METRODECK_SECRET"
        );
        s
    } else if let Ok(mut env_secret) = std::env::var("METRODECK_SECRET") {
        let trimmed = env_secret.trim_end_matches(['\r', '\n']).to_string();
        env_secret.zeroize();
        trimmed
    } else {
        bail!("provide a secret via --secret-stdin, --secret-file <PATH>, or METRODECK_SECRET env var");
    };

    if secret_val.trim().is_empty() {
        secret_val.zeroize();
        bail!("secret must not be empty");
    }
    Ok(secret_val)
}

async fn enqueue_or_sync(
    http: &reqwest::Client,
    opts: &ClientOpts,
    outbox: &LocalOutbox,
    action: CommandAction,
) -> Result<()> {
    let cmd = outbox.enqueue(&opts.client_id, action)?;
    if opts.offline {
        println!(
            "Queued offline command {} in {} (run `metrodeck sync` when online)",
            cmd.command_id,
            opts.outbox_db.display()
        );
        return Ok(());
    }
    match flush_and_sync(http, &opts.server, &opts.client_id, outbox).await {
        Ok(()) => Ok(()),
        Err(e) => {
            eprintln!(
                "Network unavailable ({e}); command {} safely persisted in local outbox for retry via `metrodeck sync`.",
                cmd.command_id
            );
            Ok(())
        }
    }
}

async fn flush_and_sync(
    http: &reqwest::Client,
    server: &str,
    client_id: &str,
    outbox: &LocalOutbox,
) -> Result<()> {
    let commands = outbox.pending()?;
    let after_seq = outbox.last_seq()?;
    let url = format!("{}/api/v1/sync", server.trim_end_matches('/'));
    let resp: SyncResponse = http
        .post(&url)
        .json(&SyncRequest {
            client_id: client_id.to_string(),
            after_seq,
            limit: 200,
            commands,
        })
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    let acked_ids: Vec<String> = resp.acks.iter().map(|a| a.command_id.clone()).collect();
    outbox.remove_acked(&acked_ids)?;
    if let Some(last) = resp.events.last() {
        outbox.set_last_seq(last.seq)?;
    } else if resp.latest_seq > after_seq {
        outbox.set_last_seq(resp.latest_seq)?;
    }

    println!("{}", serde_json::to_string_pretty(&resp)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_path_id_and_https_secret_checks() {
        assert!(validate_path_id("project_id", "proj_alpha-1.0").is_ok());
        assert!(validate_path_id("project_id", "../admin").is_err());
        assert!(validate_path_id("integration_id", "int_a/b").is_err());
        assert!(validate_path_id("integration_id", "int_a?x=1").is_err());

        assert!(ensure_https_for_non_loopback_secret("https://daemon.example.com:8420").is_ok());
        assert!(ensure_https_for_non_loopback_secret("http://127.0.0.1:8420").is_ok());
        assert!(ensure_https_for_non_loopback_secret("http://localhost:8420").is_ok());
        assert!(ensure_https_for_non_loopback_secret("http://[::1]:8420").is_ok());
        assert!(ensure_https_for_non_loopback_secret("http://10.0.0.5:8420").is_err());
    }

    #[test]
    fn secret_file_reads_regular_file_and_rejects_symlinks_and_conflicts() {
        let tmp = std::env::temp_dir().join(format!(
            "mdt-cli-secret-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&tmp);
        let secret_file = tmp.join("api.key");
        std::fs::write(&secret_file, "sk-test-12345\n").unwrap();

        let loaded = resolve_cli_secret(false, Some(&secret_file), None).unwrap();
        assert_eq!(loaded, "sk-test-12345");

        // Conflicting sources must fail
        assert!(resolve_cli_secret(true, Some(&secret_file), None).is_err());
        assert!(resolve_cli_secret(false, Some(&secret_file), Some("pos".into())).is_err());

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let sym = tmp.join("sym.key");
            let _ = std::fs::remove_file(&sym);
            symlink(&secret_file, &sym).unwrap();
            assert!(resolve_cli_secret(false, Some(&sym), None).is_err());
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
