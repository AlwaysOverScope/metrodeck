use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::HealthState;

/// Operating role of a registered MetroDeck Infra (`metrodeck-infra` or Local PC Host Mode).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagedInfraMode {
    /// Single VM, homelab server, or workstation running agents, monitoring, and power/UPS locally.
    HostNode,
    /// Hypervisor / cloud controller spinning up VMs or containers per-session or per-tenant.
    ControlPlane,
    /// Embedded Infra mode hosted directly by the user's local `ae-daemon` (1-button toggle).
    LocalHosted,
}

impl Default for ManagedInfraMode {
    fn default() -> Self {
        Self::HostNode
    }
}

/// Authentication & multi-tenancy mode enforced by an Infra.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InfraAuthMode {
    /// Open/shared mode (e.g. trusted LAN / Tailscale) — anyone connected sees & manages everything.
    Disabled,
    /// Single-operator shared bearer token generated during 1-click install or pairing.
    PairingToken,
    /// Multi-tenant OIDC authentication isolating VMs/sessions per verified OIDC `sub` tenant.
    Oidc,
}

impl Default for InfraAuthMode {
    fn default() -> Self {
        Self::Disabled
    }
}

/// Network transport kind for an Infra endpoint candidate (used for automatic LAN -> Tailscale/NetBird -> Public racing).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InfraEndpointKind {
    Localhost,
    Lan,
    Tailscale,
    Netbird,
    Public,
}

/// Ordered reachable endpoint candidate advertised by an Infra.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InfraEndpointCandidate {
    pub kind: InfraEndpointKind,
    pub url: String,
    /// Lower priority number is preferred when racing (e.g. 10 = LAN, 20 = Tailscale, 30 = Public).
    #[serde(default = "default_endpoint_priority")]
    pub priority: u8,
}

fn default_endpoint_priority() -> u8 {
    20
}

/// How an Infra is exposed to remote clients (phone / remote laptops).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InfraConnectivityMode {
    /// Local Wi-Fi / LAN only (no Tailscale, NetBird, or public port opening).
    LanOnly,
    /// Private Tailscale mesh (recommended — zero open firewall/router ports).
    Tailscale,
    /// Private NetBird WireGuard mesh (cloud or self-hosted management server — zero open ports).
    Netbird,
    /// Public IP / domain / reverse proxy (requires opening TCP port in firewall/router).
    PublicPort,
}

impl Default for InfraConnectivityMode {
    fn default() -> Self {
        Self::Tailscale
    }
}

/// Additional trusted OAuth/OIDC provider accepted by an Infra.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TrustedInfraOidcProvider {
    pub provider: String,
    #[serde(default)]
    pub issuer_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jwks_uri: Option<String>,
    #[serde(default = "default_true_flag")]
    pub enabled: bool,
}

/// OIDC & multi-OAuth RBAC configuration for a multi-tenant or single-owner Infra.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InfraOidcSettings {
    #[serde(default)]
    pub issuer_url: String,
    #[serde(default)]
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience: Option<String>,
    #[serde(default)]
    pub admin_groups: Vec<String>,
    /// Explicit admin subject IDs (`sub` or `github:<id>`).
    #[serde(default)]
    pub admin_subjects: Vec<String>,
    /// Explicit admin email addresses (case-insensitive).
    #[serde(default)]
    pub admin_emails: Vec<String>,
    /// Optional allowlist of OIDC `sub` values (sandboxed members when `admin_*` is set).
    #[serde(default)]
    pub allowed_subjects: Vec<String>,
    /// Optional allowlist of verified OIDC emails (e.g. your Google email or invited members).
    #[serde(default)]
    pub allowed_emails: Vec<String>,
    /// Additional trusted OAuth/OIDC providers (Google, GitHub, GitLab, Microsoft, Authentik, etc.).
    #[serde(default)]
    pub trusted_providers: Vec<TrustedInfraOidcProvider>,
    /// Enable verifying GitHub OAuth bearer tokens directly via GitHub API.
    #[serde(default)]
    pub allow_github_oauth: bool,
}

/// How agent compute environments are allocated on an Infra.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionAllocationMode {
    /// Fast shared-host tmux / lock-ai sandbox sessions.
    SharedHost,
    /// Persistent isolated VM/container per logged-in OIDC tenant.
    VmPerTenant,
    /// Ephemeral isolated VM/container spun up per agent session.
    VmPerSession,
}

impl Default for SessionAllocationMode {
    fn default() -> Self {
        Self::SharedHost
    }
}

/// Provisioning / installation lifecycle state of a Managed Station (Infra).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InfraSetupState {
    Installing,
    Ready,
    Failed,
}

/// Portable, secret-free record of a registered Station (Managed Infra) in `metrodeck`.
/// Raw bearer tokens, SSH keys, and OIDC secrets live strictly in the local `vault/` directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManagedInfraSpec {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub mode: ManagedInfraMode,
    /// Base HTTP(S) URL for `/infra/v1/*`, e.g. `http://192.168.1.50:8430` or `https://infra.box.ts.net`.
    pub endpoint: String,
    /// Ordered candidate endpoints (LAN, Tailscale, Public) raced automatically by Desktop & Android clients.
    #[serde(default)]
    pub endpoints: Vec<InfraEndpointCandidate>,
    #[serde(default)]
    pub connectivity: InfraConnectivityMode,
    #[serde(default)]
    pub auth_mode: InfraAuthMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oidc: Option<InfraOidcSettings>,
    #[serde(default)]
    pub allocation_mode: SessionAllocationMode,
    /// Provisioner drivers available on this Infra (e.g. `["local", "docker", "proxmox"]`).
    #[serde(default)]
    pub drivers: Vec<String>,
    /// True when local `vault/infra-auth/<id>` holds a stored token/credential (never exports secret).
    #[serde(default)]
    pub has_credentials: bool,
    #[serde(default)]
    pub health: HealthState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<DateTime<Utc>>,
    /// Persistent setup/installation progress state (`installing`, `ready`, `failed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup_state: Option<InfraSetupState>,
    /// Last installation/provisioning error message (editable & retryable in place).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup_error: Option<String>,
    /// Step-by-step log lines from the most recent installation run.
    #[serde(default)]
    pub setup_steps: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_setup_at: Option<DateTime<Utc>>,
    /// When enabled, deeper tool/secret/station resource access requires explicit operator approval.
    #[serde(default)]
    pub strict_mode: bool,
    /// Saved SSH target (`user@host`) for 1-click install retries & remote management.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_port: Option<u16>,
    /// Saved Vault secret ID holding the SSH key/credential for this station.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_secret_id: Option<String>,
    /// Compute availability mode, resource quotas, isolation policy, and emergency kill switch state.
    #[serde(default)]
    pub compute_policy: crate::ComputeHostPolicy,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Binding linking a Project to one of its target Infras (projects may bind multiple Infras!).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectInfraBinding {
    pub infra_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Optional workspace path specific to this Infra (e.g. `/srv/work/repo` vs `/mnt/m/...`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allocation_mode: Option<SessionAllocationMode>,
    #[serde(default)]
    pub tags: Vec<String>,
}

/// Configuration for the 1-button "Host this PC as Infra" mode embedded in `ae-daemon`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalHostInfraConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub auth_mode: InfraAuthMode,
    #[serde(default = "default_local_infra_bind")]
    pub bind_addr: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_url: Option<String>,
    #[serde(default)]
    pub connectivity: InfraConnectivityMode,
    #[serde(default)]
    pub endpoints: Vec<InfraEndpointCandidate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oidc: Option<InfraOidcSettings>,
    /// Masked hint (e.g. `aei_••••9f2a`) — full token is stored only in `vault/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairing_token_hint: Option<String>,
    #[serde(default = "default_true_flag")]
    pub monitoring_enabled: bool,
    #[serde(default)]
    pub ups_policy_enabled: bool,
    /// Compute availability mode (Active / IdleOnly / Draining / Paused), resource quotas, and emergency kill switch.
    #[serde(default)]
    pub compute_policy: crate::ComputeHostPolicy,
    pub updated_at: DateTime<Utc>,
}

fn default_local_infra_bind() -> String {
    "0.0.0.0:8420".into()
}

fn default_true_flag() -> bool {
    true
}

impl Default for LocalHostInfraConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            auth_mode: InfraAuthMode::PairingToken,
            bind_addr: default_local_infra_bind(),
            public_url: None,
            connectivity: InfraConnectivityMode::Tailscale,
            endpoints: Vec::new(),
            oidc: None,
            pairing_token_hint: None,
            monitoring_enabled: true,
            ups_policy_enabled: false,
            compute_policy: crate::ComputeHostPolicy::default(),
            updated_at: Utc::now(),
        }
    }
}

/// Unified 3-tier deployment, data sync, and vault model across MetroDeck:
/// - `Tier1Local`: Local-only client connecting directly to local/remote VMs & Stations; data and secrets stay strictly on this host.
/// - `Tier2Hosted`: Self-hosted or cloud synced data & E2EE vault (Homelab Peer, Replicated Dir / NAS, Google Drive, opt-in Private Git, BYO vaults) enabling Mobile & multi-device access.
/// - `Tier3Enterprise`: Pluggable Enterprise / Scale layer (multi-tenant orgs, RBAC, SAML/SCIM, KMS/HSM, HA Postgres/S3, SIEM audit streaming).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncTier {
    Tier1Local,
    Tier2Hosted,
    Tier3Enterprise,
}

impl Default for SyncTier {
    fn default() -> Self {
        Self::Tier1Local
    }
}

/// Supported portable state storage & backup backends (strictly excluding raw plaintext `vault/` credentials).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageBackendKind {
    /// Tier 1: Local-only storage on this host (no external data or secret sync).
    Local,
    /// Tier 2: Replicated directory (Syncthing, NFS, SMB/NAS, iCloud/Dropbox folder).
    ReplicatedDir,
    /// Tier 2: Private Git repository (Gitea, Forgejo, GitLab, GitHub).
    PrivateGit,
    /// Tier 2: Google Drive hidden `appDataFolder` for zero-server Desktop <-> Mobile sync.
    GoogleDrive,
    /// Tier 2: Generic pluggable cloud sync vault (Apple iCloud / CloudKit, OneDrive, S3, etc.).
    CloudVault,
    /// Tier 2: Self-hosted Homelab / Peer MetroDeck daemon over LAN / Tailscale / NetBird.
    HomelabPeer,
    /// Tier 3: Enterprise external HA database / plugin-backed storage.
    ExternalDb,
}

impl StorageBackendKind {
    /// Maps each storage backend cleanly to its unified 3-tier classification.
    pub fn tier(self) -> SyncTier {
        match self {
            Self::Local => SyncTier::Tier1Local,
            Self::ReplicatedDir
            | Self::PrivateGit
            | Self::GoogleDrive
            | Self::CloudVault
            | Self::HomelabPeer => SyncTier::Tier2Hosted,
            Self::ExternalDb => SyncTier::Tier3Enterprise,
        }
    }

    /// Returns true when portable user notes/SpecFlow state live in an external cloud vault
    /// (client-owned + cloud-synced) rather than persisted on worker daemon disks.
    pub fn is_cloud_vault(self) -> bool {
        matches!(self, Self::GoogleDrive | Self::CloudVault)
    }
}

impl Default for StorageBackendKind {
    fn default() -> Self {
        Self::Local
    }
}

/// Active storage, backup, and secret-free / E2EE sync configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageBackendConfig {
    #[serde(default)]
    pub backend: StorageBackendKind,
    /// Explicit or derived 3-tier classification (`tier1_local`, `tier2_hosted`, `tier3_enterprise`).
    #[serde(default)]
    pub sync_tier: SyncTier,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replicated_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_repo_url: Option<String>,
    #[serde(default = "default_git_branch")]
    pub git_branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_integration_id: Option<String>,
    /// Tier 2 self-hosted Homelab / Peer daemon URL (e.g. `http://homelab.netbird.cloud:8420`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_db_label: Option<String>,
    /// Active pluggable cloud provider identifier (`"google_drive"`, `"apple_icloud"`, `"onedrive"`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_provider: Option<String>,
    /// Google Drive `appDataFolder` file ID (non-secret pointer for Desktop <-> Android discovery).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub google_drive_file_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub google_drive_email: Option<String>,
    /// Tier 2 opt-in: sync authenticated E2EE `vault-e2ee/` envelopes alongside portable data.
    /// Always disabled in Tier 1 (Local-Only).
    #[serde(default)]
    pub include_e2ee_vault: bool,
    /// Optional Tier 3 Enterprise organization/tenant scope (invisible to Tier 1/2 users when `None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<String>,
    #[serde(default)]
    pub auto_sync_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync_status: Option<String>,
    #[serde(default)]
    pub last_exported_files: usize,
    pub updated_at: DateTime<Utc>,
}

fn default_git_branch() -> String {
    "main".into()
}

impl Default for StorageBackendConfig {
    fn default() -> Self {
        Self {
            backend: StorageBackendKind::Local,
            sync_tier: SyncTier::Tier1Local,
            replicated_dir: None,
            git_repo_url: None,
            git_branch: default_git_branch(),
            git_integration_id: None,
            peer_endpoint: None,
            external_db_label: None,
            cloud_provider: None,
            google_drive_file_id: None,
            google_drive_email: None,
            include_e2ee_vault: false,
            org_id: None,
            auto_sync_enabled: false,
            last_sync_at: None,
            last_sync_status: None,
            last_exported_files: 0,
            updated_at: Utc::now(),
        }
    }
}

/// Request to connect an already-running `ae-infra` node or control plane.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectInfraRequest {
    pub name: String,
    pub endpoint: String,
    #[serde(default)]
    pub endpoints: Vec<InfraEndpointCandidate>,
    #[serde(default)]
    pub connectivity: Option<InfraConnectivityMode>,
    #[serde(default)]
    pub mode: Option<ManagedInfraMode>,
    #[serde(default)]
    pub auth_mode: Option<InfraAuthMode>,
    /// Reuse the signed-in Google / OIDC Setup Account automatically for authenticating to this Infra.
    #[serde(default)]
    pub use_account_oidc: bool,
    /// Optional bearer/pairing token or OIDC access token (saved strictly in local `vault/`).
    #[serde(default)]
    pub auth_token: Option<String>,
    #[serde(default)]
    pub oidc: Option<InfraOidcSettings>,
    #[serde(default)]
    pub allocation_mode: Option<SessionAllocationMode>,
    #[serde(default)]
    pub tags: Vec<String>,
}

/// Request for 1-click SSH auto-installation of `ae-infra` onto a Linux host/VM.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallInfraSshRequest {
    pub name: String,
    /// SSH target (`user@host` or `host`).
    pub ssh_target: String,
    #[serde(default = "default_ssh_port")]
    pub ssh_port: u16,
    /// Preferred authentication method: `"auto"` | `"ssh_key"` | `"password"`.
    #[serde(default)]
    pub ssh_auth_mode: Option<String>,
    /// Explicit linked Vault SSH key secret ID (`kind == SshKey`).
    #[serde(default)]
    pub ssh_secret_id: Option<String>,
    /// Optional local filesystem path to an SSH private key (e.g. `~/.ssh/id_ed25519`).
    #[serde(default)]
    pub ssh_key_path: Option<String>,
    /// Optional inline PEM private key pasted or uploaded before running (never logged).
    #[serde(default)]
    pub ssh_private_key: Option<String>,
    /// Optional label when saving an inline pasted/uploaded key to the Host-Brokered Vault.
    #[serde(default)]
    pub ssh_key_name: Option<String>,
    /// Optional passphrase for an encrypted SSH key (transient, never persisted).
    #[serde(default)]
    pub ssh_key_passphrase: Option<String>,
    /// Transient SSH password for password-based 1-click install (never persisted to disk/DB).
    #[serde(default)]
    pub ssh_password: Option<String>,
    /// Persist an inline `ssh_private_key` into MetroDeck's isolated Host-Brokered Vault
    /// (or into `ssh_key_vault_source` such as Bitwarden / 1Password / HashiCorp Vault / Infisical).
    #[serde(default)]
    pub save_ssh_key_to_vault: bool,
    /// Destination vault when saving an inline or password-bootstrapped SSH key
    /// (`local_vault`, `bitwarden`, `one_password`, `hashicorp_vault`, `infisical`).
    #[serde(default)]
    pub ssh_key_vault_source: Option<crate::SecretSource>,
    /// Optional external vault target (Bitwarden project_id, 1Password vault name, Vault `path#field`, or Infisical `env/KEY`).
    #[serde(default)]
    pub ssh_key_vault_target: Option<String>,
    /// Optional direct external secret URI (`bws://...`, `bw://...`, `op://...`, `vault://...`, `infisical://...`)
    /// to resolve an existing SSH private key from Bitwarden or another secret manager.
    #[serde(default)]
    pub ssh_external_ref: Option<String>,
    /// When authenticating via password, automatically generate an isolated Ed25519 SSH keypair,
    /// add its public key to remote `~/.ssh/authorized_keys`, and store it in the chosen Vault.
    #[serde(default)]
    pub bootstrap_ssh_key: bool,
    #[serde(default)]
    pub mode: ManagedInfraMode,
    #[serde(default)]
    pub auth_mode: InfraAuthMode,
    /// Automatically configure OIDC on the remote Infra using the operator's signed-in Setup Account (e.g. Google OIDC).
    #[serde(default)]
    pub use_account_oidc: bool,
    #[serde(default)]
    pub oidc: Option<InfraOidcSettings>,
    #[serde(default = "default_infra_port")]
    pub infra_port: u16,
    #[serde(default)]
    pub connectivity: InfraConnectivityMode,
    /// Multi-select connectivity paths enabled for this host (`"tailscale"`, `"lan"`, `"public_port"`).
    #[serde(default)]
    pub connectivity_methods: Vec<String>,
    /// Preferred primary connectivity method (`"tailscale"`, `"lan"`, or `"public_port"`).
    #[serde(default)]
    pub preferred_connectivity: Option<String>,
    /// Optional explicit Tailscale endpoint URL (e.g. `http://100.x.y.z:8430` or `http://node.ts.net:8430`).
    #[serde(default)]
    pub tailscale_endpoint: Option<String>,
    /// Optional explicit LAN endpoint URL (e.g. `http://192.168.1.50:8430`).
    #[serde(default)]
    pub lan_endpoint: Option<String>,
    /// Configure Tailscale access on the host (zero open firewall ports).
    #[serde(default)]
    pub enable_tailscale: bool,
    /// Automatically install Tailscale and join tailnet over SSH during 1-click install.
    #[serde(default)]
    pub tailscale_auto_install: bool,
    /// Configure the host as a Tailscale LAN subnet router (auto-detects local CIDR + enables IP forwarding & UDP GRO).
    #[serde(default)]
    pub tailscale_advertise_subnet: bool,
    /// Optional transient Tailscale auth key (`tskey-auth-...`) for unattended join (never persisted or logged).
    #[serde(default)]
    pub tailscale_auth_key: Option<String>,
    /// Optional explicit NetBird endpoint URL (e.g. `http://100.x.y.z:8430` or `http://node.netbird.cloud:8430`).
    #[serde(default)]
    pub netbird_endpoint: Option<String>,
    /// Configure NetBird WireGuard mesh access on the host (zero open firewall ports).
    #[serde(default)]
    pub enable_netbird: bool,
    /// Automatically install NetBird and join peer network over SSH during 1-click install.
    #[serde(default)]
    pub netbird_auto_install: bool,
    /// Optional transient NetBird setup key for unattended join (never persisted or logged).
    #[serde(default)]
    pub netbird_setup_key: Option<String>,
    /// Optional self-hosted NetBird management URL (e.g. `https://netbird.example.com:443`).
    #[serde(default)]
    pub netbird_management_url: Option<String>,
    /// Optional transient sudo password for root steps like installing Tailscale (piped strictly via stdin, never stored).
    #[serde(default)]
    pub sudo_password: Option<String>,
    /// Open `infra_port/tcp` in the host firewall (`ufw` / `firewall-cmd`) for public exposure.
    #[serde(default)]
    pub open_firewall_port: bool,
    #[serde(default)]
    pub public_url: Option<String>,
    #[serde(default)]
    pub allocation_mode: SessionAllocationMode,
    #[serde(default)]
    pub enable_ups: bool,
    #[serde(default)]
    pub tags: Vec<String>,
}

fn default_ssh_port() -> u16 {
    22
}

fn default_infra_port() -> u16 {
    8430
}

/// Request for 1-click Provider API deployment of an `ae-infra` node or control plane.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallInfraProviderRequest {
    pub name: String,
    /// `proxmox` | `docker` | `digitalocean` | `cloud_vm`
    pub provider: String,
    #[serde(default)]
    pub mode: ManagedInfraMode,
    #[serde(default)]
    pub auth_mode: InfraAuthMode,
    /// Automatically inject the signed-in Google / OIDC Setup Account into cloud-init bootstrap.
    #[serde(default)]
    pub use_account_oidc: bool,
    #[serde(default)]
    pub oidc: Option<InfraOidcSettings>,
    #[serde(default)]
    pub connectivity: InfraConnectivityMode,
    #[serde(default)]
    pub enable_tailscale: bool,
    #[serde(default)]
    pub enable_netbird: bool,
    #[serde(default)]
    pub netbird_setup_key: Option<String>,
    #[serde(default)]
    pub netbird_management_url: Option<String>,
    #[serde(default)]
    pub open_firewall_port: bool,
    #[serde(default)]
    pub public_url: Option<String>,
    #[serde(default)]
    pub allocation_mode: SessionAllocationMode,
    /// Provider-specific non-secret endpoint/region/template parameters.
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub region: Option<String>,
    #[serde(default)]
    pub template_or_image: Option<String>,
    /// Secret provider token/API key (saved strictly in local `vault/`, never exported).
    #[serde(default)]
    pub api_token: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

/// Request to update a project's multi-Infra bindings & default Infra.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateProjectInfrasRequest {
    #[serde(default)]
    pub default_infra_id: Option<String>,
    #[serde(default)]
    pub infra_bindings: Vec<ProjectInfraBinding>,
}

/// Request to migrate or configure portable state storage & backups.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MigrateStorageRequest {
    pub backend: StorageBackendKind,
    #[serde(default)]
    pub sync_tier: Option<SyncTier>,
    #[serde(default)]
    pub replicated_dir: Option<String>,
    #[serde(default)]
    pub git_repo_url: Option<String>,
    #[serde(default)]
    pub git_branch: Option<String>,
    #[serde(default)]
    pub git_integration_id: Option<String>,
    /// Optional Tier 2 self-hosted Homelab / Peer daemon URL (e.g. `http://homelab.netbird.cloud:8420`).
    #[serde(default)]
    pub peer_endpoint: Option<String>,
    /// Optional peer pairing/bearer token stored strictly in local `vault/`.
    #[serde(default)]
    pub peer_auth_token: Option<String>,
    #[serde(default)]
    pub external_db_label: Option<String>,
    /// Optional DB connection string stored strictly in local `vault/` (never in `portable/`).
    #[serde(default)]
    pub external_db_uri: Option<String>,
    /// Optional Google Drive OAuth access token stored strictly in local `vault/google-drive.json` (never in `portable/`).
    #[serde(default)]
    pub google_drive_access_token: Option<String>,
    #[serde(default)]
    pub google_drive_email: Option<String>,
    /// Tier 2 opt-in: sync E2EE `vault-e2ee/` envelopes alongside portable state.
    #[serde(default)]
    pub include_e2ee_vault: Option<bool>,
    /// Optional Tier 3 Enterprise organization/tenant scope.
    #[serde(default)]
    pub org_id: Option<String>,
    #[serde(default)]
    pub auto_sync_enabled: bool,
    /// Run an immediate export/sync after updating the backend config.
    #[serde(default = "default_true_flag")]
    pub sync_now: bool,
}

/// Request for 1-click Tailscale installation, subnet router setup, and tailnet join
/// (used for both the local host PC and SSH-managed remote Infras).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SetupTailscaleRequest {
    /// Advertise the host's primary LAN CIDR (e.g. `192.168.1.0/24`) as a Tailscale subnet router
    /// and persist IPv4/IPv6 forwarding + UDP GRO tuning.
    #[serde(default = "default_true_flag")]
    pub advertise_lan_subnet: bool,
    /// Optional explicit comma-separated subnet routes override (e.g. `192.168.1.0/24`).
    #[serde(default)]
    pub custom_routes: Option<String>,
    /// Optional transient Tailscale auth key (`tskey-auth-...`) for unattended login (never persisted).
    #[serde(default)]
    pub auth_key: Option<String>,
    /// Optional transient `sudo` password (piped strictly via stdin to `sudo -S`, never stored/logged).
    #[serde(default)]
    pub sudo_password: Option<String>,
    /// Optional SSH login override when setting up a remote Infra whose SSH key isn't linked yet.
    #[serde(default)]
    pub ssh_password: Option<String>,
    /// Optional Tailscale SSH (`--ssh`) flag.
    #[serde(default)]
    pub enable_ssh: bool,
    /// On WSL2 hosts, install the Windows Tailscale desktop client via `winget.exe` instead of Linux tailscaled.
    #[serde(default)]
    pub install_windows_client: bool,
}

/// Result of a 1-click Tailscale setup attempt (local or remote Infra).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupTailscaleResponse {
    pub ok: bool,
    pub installed: bool,
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dns_name: Option<String>,
    /// Interactive browser login URL (`https://login.tailscale.com/a/...`) when no auth key was provided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_url: Option<String>,
    /// LAN subnet CIDR advertised by the host (e.g. `192.168.1.0/24`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advertised_subnet: Option<String>,
    /// True when the remote/local host requires a `sudo` password to complete installation.
    #[serde(default)]
    pub needs_sudo_password: bool,
    pub admin_console_url: String,
    pub output: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub infra: Option<ManagedInfraSpec>,
}

/// Request for 1-click NetBird installation and mesh join (local host PC or SSH-managed remote Station).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SetupNetbirdRequest {
    /// Optional transient NetBird setup key for unattended login (never persisted or logged).
    #[serde(default)]
    pub setup_key: Option<String>,
    /// Optional self-hosted NetBird management server URL (defaults to NetBird Cloud when omitted).
    #[serde(default)]
    pub management_url: Option<String>,
    /// Optional transient `sudo` password (piped strictly via stdin to `sudo -S`, never stored/logged).
    #[serde(default)]
    pub sudo_password: Option<String>,
    /// Optional SSH login override when setting up a remote Station whose SSH key isn't linked yet.
    #[serde(default)]
    pub ssh_password: Option<String>,
    /// On WSL2 hosts, install the Windows NetBird desktop client via `winget.exe` instead of Linux netbird.
    #[serde(default)]
    pub install_windows_client: bool,
}

/// Result of a 1-click NetBird setup attempt (local or remote Station).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupNetbirdResponse {
    pub ok: bool,
    pub installed: bool,
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fqdn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub management_url: Option<String>,
    /// Interactive browser SSO login URL when no setup key was provided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_url: Option<String>,
    /// True when the host requires a `sudo` password to complete installation.
    #[serde(default)]
    pub needs_sudo_password: bool,
    pub admin_console_url: String,
    pub output: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub infra: Option<ManagedInfraSpec>,
}
