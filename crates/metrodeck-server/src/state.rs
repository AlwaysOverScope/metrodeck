use std::path::PathBuf;
use std::sync::Arc;

use metrodeck_clawtree::ClawtreeBridge;
use metrodeck_host::HostManager;
use metrodeck_protocol::{
    DeclaredToolPermissions, GitFetchRequest, GitPullRequest, GitPushRequest, PolicyEffect,
    ToolDefinition, ToolInvokeRequest, ToolTransport,
};
use metrodeck_store::Store;
use metrodeck_tools_bridge::{BuiltinToolDelegate, ToolBridgeError, ToolsBridge};
use async_trait::async_trait;
use chrono::Utc;
use serde_json::Value;
use serde::{Deserialize, Serialize};

use crate::compute::ComputeManager;
use crate::integrations::IntegrationManager;
use crate::vm_terminal::VmTerminalManager;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default = "default_bind")]
    pub bind_addr: String,
    #[serde(default = "default_db_path")]
    pub db_path: PathBuf,
    /// Isolated root directory for AI provider & Git forge login profiles & credentials.
    /// MetroDeck NEVER reads the host OS user's personal `~/.claude`, `~/.gemini`, `~/.codex`,
    /// `~/.config/gh`, or `~/.git-credentials`.
    #[serde(default = "default_credentials_dir")]
    pub credentials_dir: PathBuf,
    /// Root directory where newly created or cloned Git project workspaces are stored by default.
    #[serde(default = "default_workspaces_dir")]
    pub workspaces_dir: PathBuf,
    /// Optional external push webhook for Android notifications (e.g., ntfy / Gotify / FCM gateway).
    #[serde(default)]
    pub push_webhook_url: Option<String>,
    /// Optional external Clawtree HTTP bridge URL.
    #[serde(default)]
    pub clawtree_endpoint: Option<String>,
    /// Public/LAN base URL that `lock-ai` daemons use to reach this server's `/spi/lockai` endpoints.
    #[serde(default = "default_spi_base_url")]
    pub spi_base_url: String,
    /// Shared bearer token for `lock-ai` SPI calls (optional in local dev, recommended in prod).
    #[serde(default)]
    pub spi_auth_token: String,
    /// When no remote `lock-ai` session is attached, execute local agent CLIs (`agy`, `claude`, `codex`)
    /// using ONLY isolated credentials from Configuration -> Integrations (never host user creds).
    #[serde(default = "default_enable_local_agent_exec")]
    pub enable_local_agent_exec: bool,
    /// Client-only (read-only local hosting) mode for mobile/thin-client cores that own local
    /// account state, cloud sync, durable subway outbox, and peer federation, but never spawn or
    /// host local agent sessions on this device.
    #[serde(default)]
    pub client_only: bool,
    /// Headless Standalone Machine mode for servers/homelabs running `metrodeck-daemon` without a
    /// local desktop shell: exposes `/infra/v1/*` telemetry, environments, and self-update by
    /// default and advertises itself as a `host_node` (`metrodeck-daemon`).
    #[serde(default)]
    pub headless: bool,
    /// Authentication mode for remote (non-loopback) requests to this daemon (`disabled`, `pairing_token`, `oidc`).
    #[serde(default)]
    pub auth_mode: metrodeck_protocol::InfraAuthMode,
    /// OIDC issuer URL (e.g. `https://accounts.google.com`) when `auth_mode == Oidc`.
    #[serde(default)]
    pub oidc_issuer: Option<String>,
    /// Allowed OIDC user emails (case-insensitive) when `auth_mode == Oidc`.
    #[serde(default)]
    pub oidc_allowed_emails: Vec<String>,
    /// Allowed OIDC subject (`sub`) identifiers when `auth_mode == Oidc`.
    #[serde(default)]
    pub oidc_allowed_subs: Vec<String>,
    /// Expected OIDC audience (`aud` / OAuth client ID) values when `auth_mode == Oidc`.
    #[serde(default)]
    pub oidc_audiences: Vec<String>,
    /// Optional shared pairing bearer token when `auth_mode == PairingToken` (or machine override in OIDC mode).
    #[serde(default)]
    pub pairing_token: Option<String>,
    /// Optional Control Plane Hub URL for remote Stations running on per-infra auto-rotating leases.
    #[serde(default)]
    pub hub_url: Option<String>,
    /// Optional initial bootstrap refresh token (`mdk_irt_...`) for enrolling with the Control Plane Hub.
    #[serde(default)]
    pub hub_refresh_token: Option<String>,
    /// Optional PEM certificate chain path for native PQ TLS 1.3 (`X25519MLKEM768`) server termination.
    #[serde(default)]
    pub tls_cert_path: Option<PathBuf>,
    /// Optional PEM private key path paired with `tls_cert_path` for native PQ TLS 1.3 server termination.
    #[serde(default)]
    pub tls_key_path: Option<PathBuf>,
    /// Set the agent CLIs' documented telemetry opt-out variables when launching them.
    ///
    /// On by default: opting out costs nothing functionally, and a privacy default that has to be
    /// found and switched on is one most people never get. Note what it cannot do — whether a
    /// provider may train on your prompts is an account and plan setting on their side, with no
    /// client-side switch. See `crate::privacy`.
    #[serde(default = "default_disable_provider_telemetry")]
    pub disable_provider_telemetry: bool,
}

fn default_disable_provider_telemetry() -> bool {
    true
}

fn default_enable_local_agent_exec() -> bool {
    true
}

fn default_bind() -> String {
    "127.0.0.1:8420".into()
}

fn default_db_path() -> PathBuf {
    PathBuf::from("data/metrodeck.db")
}

fn default_credentials_dir() -> PathBuf {
    PathBuf::from("data/credentials")
}

fn default_workspaces_dir() -> PathBuf {
    PathBuf::from("data/workspaces")
}

fn default_spi_base_url() -> String {
    "http://127.0.0.1:8420/spi/lockai".into()
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            bind_addr: default_bind(),
            db_path: default_db_path(),
            credentials_dir: default_credentials_dir(),
            workspaces_dir: default_workspaces_dir(),
            push_webhook_url: None,
            clawtree_endpoint: None,
            spi_base_url: default_spi_base_url(),
            spi_auth_token: String::new(),
            enable_local_agent_exec: default_enable_local_agent_exec(),
            client_only: false,
            headless: false,
            auth_mode: metrodeck_protocol::InfraAuthMode::Disabled,
            oidc_issuer: None,
            oidc_allowed_emails: Vec::new(),
            oidc_allowed_subs: Vec::new(),
            oidc_audiences: Vec::new(),
            pairing_token: None,
            hub_url: None,
            hub_refresh_token: None,
            tls_cert_path: None,
            tls_key_path: None,
            disable_provider_telemetry: default_disable_provider_telemetry(),
        }
    }
}

impl AppConfig {
    /// Whether this daemon can spawn and host local agent sessions on this machine.
    pub fn can_host_local_sessions(&self) -> bool {
        !self.client_only && self.enable_local_agent_exec
    }
}

#[derive(Clone)]
pub struct AppState {
    /// Per-instance unique daemon identifier returned by `/health` for peer federation self-loop prevention.
    pub instance_id: String,
    pub config: AppConfig,
    pub store: Store,
    pub hosts: HostManager,
    pub tools: ToolsBridge,
    pub clawtree: ClawtreeBridge,
    pub integrations: IntegrationManager,
    pub vm_terminals: VmTerminalManager,
    /// Compute infrastructure catalog, host yield mode, kill switch & offloaded build job manager.
    pub compute: ComputeManager,
    /// Native Agent Client Protocol (ACP) stdio session manager (`agy acp --stdio`).
    pub acp: Arc<crate::acp::AcpManager>,
    /// Tier 3 Enterprise plugin registry (empty in Tier 1/2 Core; plugins attach at startup).
    pub vault_plugins: Arc<metrodeck_vault::VaultPluginRegistry>,
    /// Client-side auto-rotating per-infra lease manager (active on remote Stations enrolled with a Control Plane).
    pub hub_lease: Arc<crate::infra_leases::HubLeaseClient>,
    /// Persistent daemon HMAC-SHA256 signing key for per-session MCP tokens (survives restarts
    /// so long-lived detached tmux/ACP agent sessions keep valid MCP tokens across upgrades,
    /// while supporting live atomic rotation if a token is ever exposed).
    pub mcp_signing_key: Arc<std::sync::RwLock<[u8; 32]>>,
    /// Provider-agnostic cloud sync vault & in-memory notes/SpecFlow cache (zero daemon disk notes in cloud mode).
    pub cloud_vault: Arc<crate::cloud_vault::CloudVaultManager>,
    /// Optional WebSocket realtime collaboration hub (presence, live prompt drafts, live note overlay).
    pub collab: Arc<crate::collab::CollabHub>,
    /// Hot-startable authenticated peer listener manager for Desktop Local Hosting over LAN/Tailscale.
    pub peer_listener: Arc<crate::peer_listener::PeerListenerManager>,
    /// Consecutive idle observations per agent, used by the prompt queue supervisor to tell a
    /// finished turn from the status flap at the end of one.
    ///
    /// Scoped to the daemon rather than held in a `static`, because each pass garbage-collects
    /// streaks for agents missing from `store`: two states sharing one global would have every
    /// pass wipe the other's agents, and the supervisor would never reach its settle threshold.
    pub queue_idle_streaks: Arc<std::sync::Mutex<std::collections::HashMap<String, u32>>>,
    /// Per-daemon cached effective OIDC audiences keyed by `store.system_settings_version()`.
    /// Eliminates synchronous SQLite locks and disk vault reads on `GET /health` and every
    /// authenticated request in `daemon_auth_middleware`.
    pub oidc_audiences_cache: Arc<std::sync::RwLock<Option<(u64, Vec<String>)>>>,
}

fn generate_random_32_bytes() -> [u8; 32] {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut key = [0u8; 32];
    if SystemRandom::new().fill(&mut key).is_err() {
        let u1 = uuid::Uuid::new_v4();
        let u2 = uuid::Uuid::new_v4();
        key[..16].copy_from_slice(u1.as_bytes());
        key[16..].copy_from_slice(u2.as_bytes());
    }
    key
}

fn mcp_signing_key_path(credentials_dir: &std::path::Path) -> PathBuf {
    let abs_dir = if credentials_dir.is_absolute() {
        credentials_dir.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(credentials_dir))
            .unwrap_or_else(|_| credentials_dir.to_path_buf())
    };
    abs_dir.join(".mcp_signing_key")
}

/// Load the daemon's persisted 32-byte MCP HMAC signing key from `credentials_dir/.mcp_signing_key`,
/// or generate and atomically persist a new `0600` key on first boot.
/// Persisting this key ensures detached tmux/ACP agent sessions that survive a daemon restart or
/// update do not get rejected with `"invalid or tampered MCP session token"`.
fn load_or_create_mcp_signing_key(credentials_dir: &std::path::Path) -> Arc<std::sync::RwLock<[u8; 32]>> {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};

    let key_path = mcp_signing_key_path(credentials_dir);
    if let Ok(meta) = std::fs::symlink_metadata(&key_path) {
        if meta.file_type().is_file() {
            if let Ok(raw) = std::fs::read_to_string(&key_path) {
                if let Ok(bytes) = URL_SAFE_NO_PAD.decode(raw.trim()) {
                    if bytes.len() == 32 {
                        let mut key = [0u8; 32];
                        key.copy_from_slice(&bytes);
                        return Arc::new(std::sync::RwLock::new(key));
                    }
                }
            }
        }
    }

    let key = generate_random_32_bytes();
    let encoded = URL_SAFE_NO_PAD.encode(key);
    let _ = crate::net_security::write_secret_file_atomic(&key_path, encoded.as_bytes());
    Arc::new(std::sync::RwLock::new(key))
}

impl AppState {
    pub fn mcp_signing_key_bytes(&self) -> [u8; 32] {
        *self
            .mcp_signing_key
            .read()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Atomically rotate the daemon's MCP HMAC signing key on disk (`0600`) and in memory,
    /// immediately invalidating every previously minted MCP session token.
    pub fn rotate_mcp_signing_key(&self) -> Result<(), String> {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
        let next_key = generate_random_32_bytes();
        let encoded = URL_SAFE_NO_PAD.encode(next_key);
        let key_path = mcp_signing_key_path(&self.config.credentials_dir);
        crate::net_security::write_secret_file_atomic(&key_path, encoded.as_bytes())
            .map_err(|e| format!("failed to persist rotated MCP signing key: {e}"))?;
        let mut guard = self
            .mcp_signing_key
            .write()
            .unwrap_or_else(|e| e.into_inner());
        *guard = next_key;
        Ok(())
    }
}

impl AppState {
    pub fn new(config: AppConfig, store: Store) -> Self {
        let hosts = HostManager::new();
        let scheme = if config.tls_cert_path.is_some() && config.tls_key_path.is_some() {
            "https"
        } else {
            "http"
        };
        let daemon_url = {
            let bind = config.bind_addr.trim();
            if bind.starts_with("http://") || bind.starts_with("https://") {
                bind.trim_end_matches('/').to_string()
            } else if let Some(rest) = bind.strip_prefix("0.0.0.0:") {
                format!("{scheme}://127.0.0.1:{rest}")
            } else if bind.starts_with(":::") || bind.starts_with("[::]:") {
                let port = bind.rsplit(':').next().unwrap_or("8420");
                format!("{scheme}://127.0.0.1:{port}")
            } else {
                format!("{scheme}://{bind}")
            }
        };
        let integrations = IntegrationManager::new(store.clone(), config.credentials_dir.clone())
            .with_daemon_url(daemon_url);
        let vm_terminals = VmTerminalManager::new();
        let compute = ComputeManager::new();
        let acp = Arc::new(crate::acp::AcpManager::new());
        let vault_plugins = Arc::new(metrodeck_vault::VaultPluginRegistry::new());
        let hub_lease = Arc::new(crate::infra_leases::HubLeaseClient::new(
            &config.db_path,
            config.hub_url.as_deref(),
            config.hub_refresh_token.as_deref(),
        ));
        let mcp_signing_key = load_or_create_mcp_signing_key(&config.credentials_dir);
        let cloud_vault = Arc::new(crate::cloud_vault::CloudVaultManager::new());
        let collab = Arc::new(crate::collab::CollabHub::new());
        let peer_listener = Arc::new(crate::peer_listener::PeerListenerManager::new());
        let git_delegate = Arc::new(GitBuiltinToolDelegate {
            config: config.clone(),
            store: store.clone(),
            hosts: hosts.clone(),
            integrations: integrations.clone(),
            vm_terminals: vm_terminals.clone(),
            compute: compute.clone(),
            acp: acp.clone(),
            vault_plugins: vault_plugins.clone(),
            hub_lease: hub_lease.clone(),
            mcp_signing_key: mcp_signing_key.clone(),
            cloud_vault: cloud_vault.clone(),
            collab: collab.clone(),
            peer_listener: peer_listener.clone(),
        });
        let tools = ToolsBridge::new(store.clone(), config.push_webhook_url.clone())
            .with_builtin_delegate(git_delegate);
        let clawtree = ClawtreeBridge::new(store.clone(), config.clawtree_endpoint.clone());
        seed_builtin_git_tools(&store);
        seed_builtin_notes_tools(&store);
        seed_builtin_orchestrator_tools(&store);
        seed_builtin_invoice_tools(&store);
        let app = Self {
            instance_id: format!("mdt-{}", uuid::Uuid::now_v7()),
            queue_idle_streaks: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            oidc_audiences_cache: Arc::new(std::sync::RwLock::new(None)),
            config,
            store,
            hosts,
            tools,
            clawtree,
            integrations,
            vm_terminals,
            compute,
            acp,
            vault_plugins,
            hub_lease,
            mcp_signing_key,
            cloud_vault,
            collab,
            peer_listener,
        };
        crate::extensions::ensure_default_core_extensions(&app);
        crate::compat::reconcile_compatibility_sync_on_startup(&app);
        app
    }
}

/// Host-side built-in executor for `git.status`, `git.fetch`, `git.pull`, and `git.push`
/// so both `lock-ai` zero-internet sandboxed agents (via SPI) and direct API callers
/// can run authenticated Git operations using isolated GitHub/GitLab credentials.
struct GitBuiltinToolDelegate {
    config: AppConfig,
    store: Store,
    hosts: HostManager,
    integrations: IntegrationManager,
    vm_terminals: VmTerminalManager,
    compute: ComputeManager,
    acp: Arc<crate::acp::AcpManager>,
    vault_plugins: Arc<metrodeck_vault::VaultPluginRegistry>,
    hub_lease: Arc<crate::infra_leases::HubLeaseClient>,
    mcp_signing_key: Arc<std::sync::RwLock<[u8; 32]>>,
    cloud_vault: Arc<crate::cloud_vault::CloudVaultManager>,
    collab: Arc<crate::collab::CollabHub>,
    peer_listener: Arc<crate::peer_listener::PeerListenerManager>,
}

#[async_trait]
impl BuiltinToolDelegate for GitBuiltinToolDelegate {
    async fn execute(
        &self,
        tool: &ToolDefinition,
        req: &ToolInvokeRequest,
    ) -> Option<Result<Value, ToolBridgeError>> {
        if !matches!(
            tool.name.as_str(),
            "git.status"
                | "git.fetch"
                | "git.pull"
                | "git.push"
                | "git.list_resources"
                | "git.link_resource"
                | "git.add_repo"
                | "git.unlink_resource"
                | "git.list_remote_repos"
                | "notes.list"
                | "notes.read"
                | "notes.write"
                | "notes.check"
                | "orchestrator.sessions"
                | "orchestrator.send"
                | "orchestrator.peek"
                | "orchestrator.spawn_worker"
        ) {
            // Delegate any Extension-managed tool (Core or Custom) directly to Extensions v2 runner
            // with host-side Vault secrets, Core context, MCP JSON-RPC, and optional Infra routing!
            if let Some(ext_id) = tool.metadata.get("extension_id") {
                if let Ok(ext) = self.store.get_extension(ext_id) {
                    let temp_state = AppState {
                        instance_id: crate::peer_federation::daemon_instance_id().to_string(),
                        // Short-lived and never swept by the queue supervisor, so an empty map.
                        queue_idle_streaks: Arc::new(std::sync::Mutex::new(
                            std::collections::HashMap::new(),
                        )),
                        oidc_audiences_cache: Arc::new(std::sync::RwLock::new(None)),
                        config: self.config.clone(),
                        store: self.store.clone(),
                        hosts: self.hosts.clone(),
                        tools: ToolsBridge::new(
                            self.store.clone(),
                            self.config.push_webhook_url.clone(),
                        ),
                        clawtree: ClawtreeBridge::new(
                            self.store.clone(),
                            self.config.clawtree_endpoint.clone(),
                        ),
                        integrations: self.integrations.clone(),
                        vm_terminals: self.vm_terminals.clone(),
                        compute: self.compute.clone(),
                        acp: self.acp.clone(),
                        vault_plugins: self.vault_plugins.clone(),
                        hub_lease: self.hub_lease.clone(),
                        mcp_signing_key: self.mcp_signing_key.clone(),
                        cloud_vault: self.cloud_vault.clone(),
                        collab: self.collab.clone(),
                        peer_listener: self.peer_listener.clone(),
                    };
                    return Some(
                        crate::extensions::execute_extension_action(&temp_state, &ext, req)
                            .await
                            .map_err(ToolBridgeError::Transport),
                    );
                }
            }
            return None;
        }

        let req_project_id = req
            .project_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let arg_project_id = req
            .args
            .get("project_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        if let (Some(rpid), Some(apid)) = (&req_project_id, &arg_project_id) {
            if rpid != apid {
                return Some(Err(ToolBridgeError::PolicyDenied(format!(
                    "tool '{}' argument project_id '{}' conflicts with authoritative request project_id '{}'",
                    tool.name, apid, rpid
                ))));
            }
        }
        let project_id = req_project_id.or(arg_project_id);

        let temp_state = AppState {
            instance_id: crate::peer_federation::daemon_instance_id().to_string(),
            // Short-lived and never swept by the queue supervisor, so an empty map.
            queue_idle_streaks: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            oidc_audiences_cache: Arc::new(std::sync::RwLock::new(None)),
            config: self.config.clone(),
            store: self.store.clone(),
            hosts: self.hosts.clone(),
            tools: ToolsBridge::new(self.store.clone(), self.config.push_webhook_url.clone()),
            clawtree: ClawtreeBridge::new(self.store.clone(), self.config.clawtree_endpoint.clone()),
            integrations: self.integrations.clone(),
            vm_terminals: self.vm_terminals.clone(),
            compute: self.compute.clone(),
            acp: self.acp.clone(),
            vault_plugins: self.vault_plugins.clone(),
            hub_lease: self.hub_lease.clone(),
            mcp_signing_key: self.mcp_signing_key.clone(),
            cloud_vault: self.cloud_vault.clone(),
            collab: self.collab.clone(),
            peer_listener: self.peer_listener.clone(),
        };

        if tool.name.starts_with("notes.") {
            // Resolve session display name & runtime for automatic edit attribution
            let actor_agent = req.requester_entity_id.as_deref().and_then(|eid| {
                self.store
                    .list_agent_sessions()
                    .ok()
                    .and_then(|list| list.into_iter().find(|a| a.entity_id == eid))
            });
            let author_label = actor_agent
                .as_ref()
                .and_then(|a| a.clawtree_session.clone())
                .or_else(|| req.requester_entity_id.clone())
                .unwrap_or_else(|| "Agent Session".into());
            let runtime_str = actor_agent
                .as_ref()
                .map(|a| serde_json::to_value(&a.runtime).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_else(|| "agent".into()));

            let use_cloud = temp_state.cloud_vault.is_cloud_notes_mode(&temp_state);
            let res = match tool.name.as_str() {
                "notes.list" => {
                    if use_cloud {
                        temp_state
                            .cloud_vault
                            .list_notes(&temp_state, project_id.as_deref())
                            .await
                            .map(|r| serde_json::to_value(r).unwrap_or(Value::Null))
                    } else {
                        crate::notes::list_notes(&temp_state, project_id.as_deref())
                            .map(|r| serde_json::to_value(r).unwrap_or(Value::Null))
                    }
                }
                "notes.read" => {
                    let path = req
                        .args
                        .get("path")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Scratchpad.md");
                    if use_cloud {
                        temp_state
                            .cloud_vault
                            .read_note(&temp_state, project_id.as_deref(), path)
                            .await
                            .map(|r| serde_json::to_value(r).unwrap_or(Value::Null))
                    } else {
                        crate::notes::read_note(&temp_state, project_id.as_deref(), path)
                            .map(|r| serde_json::to_value(r).unwrap_or(Value::Null))
                    }
                }
                "notes.write" => {
                    let path = req
                        .args
                        .get("path")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Scratchpad.md")
                        .to_string();
                    let content = req
                        .args
                        .get("content")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let wreq = crate::notes::WriteNoteRequest {
                        project_id: project_id.clone(),
                        path,
                        content,
                        author_kind: Some("session".into()),
                        author_label: Some(author_label),
                        session_id: req.requester_entity_id.clone(),
                        runtime: runtime_str,
                        summary: req.args.get("summary").and_then(|v| v.as_str()).map(String::from),
                        base_version: None,
                    };
                    if use_cloud {
                        temp_state
                            .cloud_vault
                            .write_note_checked(&temp_state, &wreq)
                            .await
                            .map_err(crate::notes::NoteWriteError::into_string)
                            .map(|r| serde_json::to_value(r).unwrap_or(Value::Null))
                    } else {
                        crate::notes::write_note_with_meta(&temp_state, &wreq)
                            .map(|r| serde_json::to_value(r).unwrap_or(Value::Null))
                    }
                }
                "notes.check" => {
                    let path = req
                        .args
                        .get("path")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Scratchpad.md")
                        .to_string();
                    let needle = req
                        .args
                        .get("needle")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let checked = req
                        .args
                        .get("checked")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true);
                    let creq = crate::notes::CheckNoteItemRequest {
                        project_id: project_id.clone(),
                        path,
                        needle,
                        checked,
                        author_label: Some(author_label),
                        session_id: req.requester_entity_id.clone(),
                        runtime: runtime_str,
                    };
                    if use_cloud {
                        temp_state
                            .cloud_vault
                            .check_note_item(&temp_state, &creq)
                            .await
                            .map(|r| serde_json::to_value(r).unwrap_or(Value::Null))
                    } else {
                        crate::notes::check_note_item(&temp_state, &creq)
                            .map(|r| serde_json::to_value(r).unwrap_or(Value::Null))
                    }
                }
                _ => return None,
            };
            return Some(res.map_err(ToolBridgeError::Transport));
        }

        if tool.name.starts_with("orchestrator.") {
            let Some(pid) = project_id.clone() else {
                return Some(Err(ToolBridgeError::Transport(
                    "project_id is required in args or request context for orchestrator tools"
                        .into(),
                )));
            };
            let res = match tool.name.as_str() {
                "orchestrator.sessions" => {
                    crate::orchestrator::list_project_orchestrator_sessions(&temp_state, &pid)
                        .await
                        .map(|r| serde_json::to_value(r).unwrap_or(Value::Null))
                }
                "orchestrator.peek" => {
                    let target = req.args.get("target").and_then(|v| v.as_str()).unwrap_or("");
                    let lines = req
                        .args
                        .get("lines")
                        .and_then(|v| v.as_u64())
                        .map(|n| n as usize)
                        .unwrap_or(40);
                    crate::orchestrator::orchestrator_peek_session(&temp_state, &pid, target, lines)
                        .await
                }
                "orchestrator.send" => {
                    let target = req
                        .args
                        .get("target")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let prompt = req
                        .args
                        .get("prompt")
                        .or_else(|| req.args.get("message"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let note_path = req
                        .args
                        .get("note_path")
                        .and_then(|v| v.as_str())
                        .map(String::from);
                    let allow_orch = req
                        .args
                        .get("allow_orchestrator_target")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let mode_res = match req
                        .args
                        .get("mode")
                        .or_else(|| req.args.get("delivery_mode"))
                        .and_then(|v| v.as_str())
                    {
                        Some(raw) => crate::orchestrator::MessageDeliveryMode::parse(raw),
                        None => Ok(crate::orchestrator::MessageDeliveryMode::Queue),
                    };
                    match mode_res {
                        Ok(mode) => crate::orchestrator::orchestrator_send_to_session(
                            &temp_state,
                            &pid,
                            crate::orchestrator::OrchestratorSendRequest {
                                target,
                                prompt,
                                from_orchestrator_id: req.requester_entity_id.clone(),
                                note_path,
                                allow_orchestrator_target: allow_orch,
                                mode,
                            },
                        )
                        .await
                        .map(|(v, _)| v),
                        Err(e) => Err(e),
                    }
                }
                "orchestrator.spawn_worker" => {
                    let name = req
                        .args
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let runtime = req
                        .args
                        .get("runtime")
                        .and_then(|v| serde_json::from_value(v.clone()).ok());
                    let role = req.args.get("role").and_then(|v| v.as_str()).map(String::from);
                    let initial_prompt = req
                        .args
                        .get("initial_prompt")
                        .and_then(|v| v.as_str())
                        .map(String::from);
                    crate::orchestrator::orchestrator_spawn_worker(
                        &temp_state,
                        &pid,
                        crate::orchestrator::OrchestratorSpawnWorkerRequest {
                            name,
                            runtime,
                            role,
                            initial_prompt,
                            integration_id: req
                                .args
                                .get("integration_id")
                                .and_then(|v| v.as_str())
                                .map(String::from),
                            from_orchestrator_id: req.requester_entity_id.clone(),
                            worktree_mode: match req.args.get("worktree_mode").and_then(|v| v.as_str()) {
                                Some(s) if s.eq_ignore_ascii_case("shared") => {
                                    metrodeck_protocol::WorktreeMode::Shared
                                }
                                _ => metrodeck_protocol::WorktreeMode::Isolated,
                            },
                            shared_worktree_agent_id: req
                                .args
                                .get("shared_worktree_agent_id")
                                .and_then(|v| v.as_str())
                                .map(String::from),
                        },
                    )
                    .await
                    .map(|(spec, _)| serde_json::to_value(spec).unwrap_or(Value::Null))
                }
                _ => return None,
            };
            return Some(res.map_err(ToolBridgeError::Transport));
        }

        if tool.name == "git.list_remote_repos" {
            let int_id = req
                .args
                .get("integration_id")
                .and_then(|v| v.as_str());
            let res = crate::git::list_connected_remote_repos(&temp_state, int_id).await;
            return Some(res.map_err(ToolBridgeError::Transport));
        }

        let Some(project_id) = project_id else {
            return Some(Err(ToolBridgeError::Transport(
                "project_id is required in args or request context for git tools".into(),
            )));
        };

        let res = match tool.name.as_str() {
            "git.status" => crate::git::project_git_status(&temp_state, &project_id)
                .await
                .map(|r| serde_json::to_value(r).unwrap_or(Value::Null)),
            "git.fetch" => {
                let fetch_req: GitFetchRequest =
                    serde_json::from_value(req.args.clone()).unwrap_or_default();
                crate::git::project_git_fetch(&temp_state, &project_id, fetch_req)
                    .await
                    .map(|(r, _)| serde_json::to_value(r).unwrap_or(Value::Null))
            }
            "git.pull" => {
                let pull_req: GitPullRequest =
                    serde_json::from_value(req.args.clone()).unwrap_or_default();
                crate::git::project_git_pull(&temp_state, &project_id, pull_req)
                    .await
                    .map(|(r, _)| serde_json::to_value(r).unwrap_or(Value::Null))
            }
            "git.push" => {
                let push_req: GitPushRequest =
                    serde_json::from_value(req.args.clone()).unwrap_or_default();
                crate::git::project_git_push(&temp_state, &project_id, push_req)
                    .await
                    .map(|(r, _)| serde_json::to_value(r).unwrap_or(Value::Null))
            }
            "git.list_resources" => {
                let include_all = req
                    .args
                    .get("include_all")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                crate::git::project_list_git_resources(&temp_state, &project_id, include_all)
            }
            "git.link_resource" => {
                let link_req: crate::git::LinkGitResourceRequest =
                    serde_json::from_value(req.args.clone())
                        .map_err(|e| format!("invalid git.link_resource args: {e}"))
                        .unwrap_or_default();
                crate::git::project_link_git_resource(&temp_state, &project_id, link_req)
                    .await
                    .map(|(project, resource, op, seq)| {
                        serde_json::json!({
                            "ok": true,
                            "project_id": project.id,
                            "resource": resource,
                            "operation": op,
                            "seq": seq,
                        })
                    })
            }
            "git.add_repo" => {
                let add_req: crate::git::AddGitRepoRequest =
                    serde_json::from_value(req.args.clone())
                        .map_err(|e| format!("invalid git.add_repo args: {e}"))
                        .unwrap_or_default();
                crate::git::project_add_git_repo(&temp_state, &project_id, add_req)
                    .await
                    .map(|(project, resource, op, seq)| {
                        serde_json::json!({
                            "ok": true,
                            "project_id": project.id,
                            "resource": resource,
                            "operation": op,
                            "seq": seq,
                        })
                    })
            }
            "git.unlink_resource" => {
                let needle = req
                    .args
                    .get("resource_id")
                    .or_else(|| req.args.get("target"))
                    .or_else(|| req.args.get("url"))
                    .or_else(|| req.args.get("label"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                crate::git::project_unlink_git_resource(&temp_state, &project_id, needle)
                    .map(|(project, removed_id, seq)| {
                        serde_json::json!({
                            "ok": true,
                            "project_id": project.id,
                            "removed_resource_id": removed_id,
                            "seq": seq,
                        })
                    })
            }
            _ => return None,
        };

        Some(res.map_err(ToolBridgeError::Transport))
    }
}

fn seed_builtin_git_tools(store: &Store) {
    let now = Utc::now();
    let specs = [
        (
            "git.status",
            "Inspect branch, ahead/behind counts, remote URL, and working tree status for a project.",
            r#"{"project_id":"<project_id>"}"#,
        ),
        (
            "git.fetch",
            "Fetch latest refs from remote GitHub/GitLab repositories using isolated credentials.",
            r#"{"project_id":"<project_id>","remote":"origin","prune":true}"#,
        ),
        (
            "git.pull",
            "Pull latest commits from remote GitHub/GitLab repositories using isolated credentials.",
            r#"{"project_id":"<project_id>","remote":"origin","branch":"main","rebase":false}"#,
        ),
        (
            "git.push",
            "Push commits to remote GitHub/GitLab repositories using isolated credentials.",
            r#"{"project_id":"<project_id>","remote":"origin","branch":"main","set_upstream":true}"#,
        ),
        (
            "git.list_resources",
            "List all linked Git repositories and resources on a project (including local .bare worktree paths and connected GitHub/GitLab integrations).",
            r#"{"project_id":"<project_id>","include_all":false}"#,
        ),
        (
            "git.link_resource",
            "Link another GitHub, GitLab, or generic Git repository (or local repo path) to a project, optionally cloning it into a Clawtree .bare worktree.",
            r#"{"project_id":"<project_id>","url":"https://github.com/org/repo.git","label":"org/repo","clone":false}"#,
        ),
        (
            "git.add_repo",
            "Add another Git repository to a project: clone an existing repo into a Clawtree .bare worktree, create a new remote GitHub/GitLab repo, or link-only.",
            r#"{"project_id":"<project_id>","mode":"clone","remote_url":"https://github.com/org/repo.git"}"#,
        ),
        (
            "git.unlink_resource",
            "Unlink a Git repository or resource from a project by resource_id, target URL, or label (non-destructive on disk).",
            r#"{"project_id":"<project_id>","resource_id":"<resource_id_or_url>"}"#,
        ),
        (
            "git.list_remote_repos",
            "List repositories accessible via connected GitHub and GitLab integrations so agents can discover repo URLs before linking or cloning them.",
            r#"{"integration_id":"<optional_integration_id>"}"#,
        ),
    ];

    for (name, description, args_hint) in specs {
        let def = ToolDefinition {
            name: name.into(),
            provider_id: "metrodeck-git".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            category: "git".into(),
            description: description.into(),
            args_hint: args_hint.into(),
            transport: ToolTransport::Builtin,
            endpoint: String::new(),
            args: Vec::new(),
            auth_token: None,
            timeout_ms: 120_000,
            default_effect: PolicyEffect::Allow,
            expose_to_lockai: true,
            declared_permissions: DeclaredToolPermissions {
                lockai_capabilities: vec![name.into()],
                required_domains: vec!["github.com".into(), "gitlab.com".into()],
                required_secrets: Vec::new(),
                requires_operator_opt_in: false,
            },
            review_workflow: None,
            compatibility: metrodeck_protocol::CompatibilityRequirements {
                min_daemon_version: Some("0.2.0".into()),
                max_daemon_version: None,
                protocol_version: Some(1),
                uses_apis: vec![
                    "daemon.protocol.v1".into(),
                    "runtime.builtin.v1".into(),
                    "api.git.workspace.v1".into(),
                    "tools.lockai_spi.v1".into(),
                ],
                min_sdk_version: None,
            },
            compatibility_report: None,
            auto_disabled_reason: None,
            enabled: true,
            metadata: Default::default(),
            registered_at: now,
        };
        let _ = store.seed_tool_quiet(def);
    }
}

fn seed_builtin_notes_tools(store: &Store) {
    let now = Utc::now();
    let specs = [
        (
            "notes.list",
            "List all Markdown spec notes and folders in a project's SDD notes vault, returning their disk paths.",
            r#"{"project_id":"<optional_project_id>"}"#,
        ),
        (
            "notes.read",
            "Read a Markdown spec/scratchpad note's full content and absolute file path for broader context.",
            r#"{"project_id":"<optional_project_id>","path":"Scratchpad.md"}"#,
        ),
        (
            "notes.write",
            "Create or update a Markdown spec/scratchpad note on disk.",
            r##"{"project_id":"<optional_project_id>","path":"Scratchpad.md","content":"# Spec..."}"##,
        ),
        (
            "notes.check",
            "Check or uncheck a Markdown task item (- [ ] -> - [x]) inside a spec note.",
            r#"{"project_id":"<optional_project_id>","path":"Scratchpad.md","needle":"test","checked":true}"#,
        ),
    ];

    for (name, description, args_hint) in specs {
        let def = ToolDefinition {
            name: name.into(),
            provider_id: "metrodeck-notes".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            category: "notes".into(),
            description: description.into(),
            args_hint: args_hint.into(),
            transport: ToolTransport::Builtin,
            endpoint: String::new(),
            args: Vec::new(),
            auth_token: None,
            timeout_ms: 15_000,
            default_effect: PolicyEffect::Allow,
            expose_to_lockai: true,
            declared_permissions: DeclaredToolPermissions {
                lockai_capabilities: vec![name.into()],
                required_domains: Vec::new(),
                required_secrets: Vec::new(),
                requires_operator_opt_in: false,
            },
            review_workflow: None,
            compatibility: metrodeck_protocol::CompatibilityRequirements {
                min_daemon_version: Some("0.2.0".into()),
                max_daemon_version: None,
                protocol_version: Some(1),
                uses_apis: vec![
                    "daemon.protocol.v1".into(),
                    "runtime.builtin.v1".into(),
                    "api.notes.v1".into(),
                    "tools.lockai_spi.v1".into(),
                ],
                min_sdk_version: None,
            },
            compatibility_report: None,
            auto_disabled_reason: None,
            enabled: true,
            metadata: Default::default(),
            registered_at: now,
        };
        let _ = store.seed_tool_quiet(def);
    }
}

fn seed_builtin_orchestrator_tools(store: &Store) {
    let now = Utc::now();
    let specs = [
        (
            "orchestrator.sessions",
            "List all agent sessions in a project with roles, live status, tmux session names, and recent terminal previews.",
            r#"{"project_id":"<project_id>"}"#,
        ),
        (
            "orchestrator.send",
            "Feed/type a prompt directly into a target project session's live Clawtree/tmux terminal.",
            r#"{"project_id":"<project_id>","target":"<name_or_entity_id>","prompt":"Implement X"}"#,
        ),
        (
            "orchestrator.peek",
            "Capture the recent terminal output lines from another session in the project.",
            r#"{"project_id":"<project_id>","target":"<name_or_entity_id>","lines":40}"#,
        ),
        (
            "orchestrator.spawn_worker",
            "Spawn a new worker agent session scoped to the project with an optional initial prompt.",
            r#"{"project_id":"<project_id>","name":"backend-api","runtime":"claude","initial_prompt":"..."}"#,
        ),
    ];

    for (name, description, args_hint) in specs {
        let def = ToolDefinition {
            name: name.into(),
            provider_id: "metrodeck-orchestrator".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            category: "orchestrator".into(),
            description: description.into(),
            args_hint: args_hint.into(),
            transport: ToolTransport::Builtin,
            endpoint: String::new(),
            args: Vec::new(),
            auth_token: None,
            timeout_ms: 30_000,
            default_effect: PolicyEffect::Allow,
            expose_to_lockai: true,
            declared_permissions: DeclaredToolPermissions {
                lockai_capabilities: vec![name.into()],
                required_domains: Vec::new(),
                required_secrets: Vec::new(),
                requires_operator_opt_in: false,
            },
            review_workflow: None,
            compatibility: metrodeck_protocol::CompatibilityRequirements {
                min_daemon_version: Some("0.2.0".into()),
                max_daemon_version: None,
                protocol_version: Some(1),
                uses_apis: vec![
                    "daemon.protocol.v1".into(),
                    "runtime.builtin.v1".into(),
                    "api.orchestrator.v1".into(),
                    "tools.lockai_spi.v1".into(),
                ],
                min_sdk_version: None,
            },
            compatibility_report: None,
            auto_disabled_reason: None,
            enabled: true,
            metadata: Default::default(),
            registered_at: now,
        };
        let _ = store.seed_tool_quiet(def);
    }
}

fn seed_builtin_invoice_tools(store: &Store) {
    let now = Utc::now();
    let create_draft = ToolDefinition {
        name: "invoice.create_draft".into(),
        provider_id: "metrodeck-tools-invoice".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        category: "billing".into(),
        description: "Generate a structured invoice draft for operator review before sending.".into(),
        args_hint: r#"{"client":"XYZ Corp","amount":4250,"currency":"USD","memo":"Sprint work"}"#
            .into(),
        transport: ToolTransport::Builtin,
        endpoint: String::new(),
        args: Vec::new(),
        auth_token: None,
        timeout_ms: 15_000,
        default_effect: PolicyEffect::Allow,
        expose_to_lockai: true,
        declared_permissions: DeclaredToolPermissions {
            lockai_capabilities: vec!["invoice.create_draft".into()],
            required_domains: Vec::new(),
            required_secrets: Vec::new(),
            requires_operator_opt_in: false,
        },
        review_workflow: Some(metrodeck_protocol::ReviewWorkflowSpec {
            follow_up_tool: "invoice.send".into(),
            review_title: "Review & Send Invoice".into(),
            notify_priority: "high".into(),
        }),
        compatibility: metrodeck_protocol::CompatibilityRequirements {
            min_daemon_version: Some("0.2.0".into()),
            max_daemon_version: None,
            protocol_version: Some(1),
            uses_apis: vec![
                "daemon.protocol.v1".into(),
                "runtime.builtin.v1".into(),
                "api.approvals.two_phase.v1".into(),
                "tools.lockai_spi.v1".into(),
            ],
            min_sdk_version: None,
        },
        compatibility_report: None,
        auto_disabled_reason: None,
        enabled: true,
        metadata: [("phase".to_string(), "1-draft".to_string())]
            .into_iter()
            .collect(),
        registered_at: now,
    };

    let send_invoice = ToolDefinition {
        name: "invoice.send".into(),
        provider_id: "metrodeck-tools-invoice".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        category: "billing".into(),
        description: "Trusted host-only follow-up tool that dispatches an approved invoice.".into(),
        args_hint: r#"{"draft_id":"INV-...","client":"XYZ Corp","amount":4250,"memo":"..."}"#
            .into(),
        transport: ToolTransport::Builtin,
        endpoint: String::new(),
        args: Vec::new(),
        auth_token: None,
        timeout_ms: 15_000,
        default_effect: PolicyEffect::RequireApproval,
        expose_to_lockai: false,
        declared_permissions: DeclaredToolPermissions {
            lockai_capabilities: Vec::new(),
            required_domains: vec!["api.stripe.com".into()],
            required_secrets: vec!["STRIPE_API_KEY".into()],
            requires_operator_opt_in: false,
        },
        review_workflow: None,
        compatibility: metrodeck_protocol::CompatibilityRequirements {
            min_daemon_version: Some("0.2.0".into()),
            max_daemon_version: None,
            protocol_version: Some(1),
            uses_apis: vec![
                "daemon.protocol.v1".into(),
                "runtime.builtin.v1".into(),
                "api.approvals.two_phase.v1".into(),
            ],
            min_sdk_version: None,
        },
        compatibility_report: None,
        auto_disabled_reason: None,
        enabled: true,
        metadata: [("phase".to_string(), "2-commit".to_string())]
            .into_iter()
            .collect(),
        registered_at: now,
    };

    let _ = store.seed_tool_quiet(create_draft);
    let _ = store.seed_tool_quiet(send_invoice);
}
