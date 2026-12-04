use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Category of project or shared secret (e.g. SSH key for VM/cross-project access, API token, env var).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretKind {
    SshKey,
    ApiToken,
    EnvVar,
    Certificate,
    Generic,
}

impl Default for SecretKind {
    fn default() -> Self {
        Self::ApiToken
    }
}

/// Where the raw secret value is resolved from on the trusted host/Infra.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretSource {
    /// Stored strictly in local `data/vault/project-secrets/` (`0600`), never exported in plaintext.
    LocalVault,
    /// 1Password CLI reference (`op://Vault/Item/field`), resolved lazily on the host via `op read`.
    OnePassword,
    /// Bitwarden CLI reference (`bw://<item-id-or-name>[#field]`), resolved lazily on the host via `bw`.
    Bitwarden,
    /// HashiCorp Vault reference (`vault://<mount/path>#<field>`), resolved lazily via `vault kv get`.
    HashicorpVault,
    /// Infisical CLI reference (`infisical://<env>/<secret-name>`), resolved lazily via `infisical`.
    Infisical,
    /// Host OS environment variable (`env://<VAR_NAME>`), never persisted on disk.
    HostEnv,
}

impl Default for SecretSource {
    fn default() -> Self {
        Self::LocalVault
    }
}

impl SecretSource {
    /// Unified 3-tier classification for a secret backend:
    /// - Tier 1 (`LocalVault`, `HostEnv`): strictly local host-to-VM usage.
    /// - Tier 2 (`OnePassword`, `Bitwarden`, `HashicorpVault`, `Infisical`): hosted/synced vaults for mobile & multi-device.
    pub fn tier(self) -> crate::SyncTier {
        match self {
            Self::LocalVault | Self::HostEnv => crate::SyncTier::Tier1Local,
            Self::OnePassword | Self::Bitwarden | Self::HashicorpVault | Self::Infisical => {
                crate::SyncTier::Tier2Hosted
            }
        }
    }
}

/// How the secret is exposed when a project session or cross-project workflow uses it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretInjectionMode {
    /// Strongest default (recommended for SSH keys & prod tokens): stays strictly on host/Infra;
    /// agents never see the raw bytes and invoke host-side VM Terminals / Extensions instead.
    HostBrokerOnly,
    /// Ephemeral scoped `ssh-agent` socket exposing ONLY the granted SSH key(s) for signing,
    /// without ever exposing the private key file inside the agent workspace.
    SshAgentForward,
    /// Injected as an environment variable ONLY into authorized sessions of owning/shared projects.
    ScopedAgentEnv,
}

impl Default for SecretInjectionMode {
    fn default() -> Self {
        Self::HostBrokerOnly
    }
}

/// Portable, secret-free metadata record for a Project Secret or Shared Vault Secret.
/// Raw secret values are NEVER stored in this struct or exported to `portable/`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectSecretSpec {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub kind: SecretKind,
    #[serde(default)]
    pub source: SecretSource,
    /// External manager URI (e.g. `op://Homelab/ProdVM/private_key`, `bw://ProdVM`, `vault://secret/prod#ssh_key`).
    /// Safe to store in SQLite & `portable/` because it is a pointer, not the secret value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_ref: Option<String>,
    #[serde(default)]
    pub injection_mode: SecretInjectionMode,
    /// Optional env var name when `injection_mode == ScopedAgentEnv` (e.g. `DEPLOY_API_KEY`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_var_name: Option<String>,
    /// Owning project ID (`None` = Shared Vault accessible to any explicitly granted project).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_project_id: Option<String>,
    /// Explicit cross-project grants: other project IDs permitted to use this secret without duplicating it!
    #[serde(default)]
    pub shared_with_projects: Vec<String>,
    /// Optional target Infra ID where this secret is used (e.g. a specific VM/Proxmox host).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_infra_id: Option<String>,
    /// Optional SSH host hint (e.g. `ubuntu@10.0.0.50`) for SSH key secrets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_host_hint: Option<String>,
    /// Require human approval on Desktop/Android before an agent uses this secret.
    #[serde(default)]
    pub require_approval: bool,
    /// Optional Tier 3 Enterprise organization/tenant scope (`None` for single-owner Tier 1/2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<String>,
    /// Computed live on read: true when local Vault has a stored value OR `external_ref` is configured.
    #[serde(default)]
    pub is_set: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Request to create a Project Secret or External Secret Manager reference.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateProjectSecretRequest {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub kind: SecretKind,
    #[serde(default)]
    pub source: SecretSource,
    #[serde(default)]
    pub external_ref: Option<String>,
    /// Raw secret value when `source == LocalVault` (stored strictly in local `vault/`, never in SQLite).
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub injection_mode: SecretInjectionMode,
    #[serde(default)]
    pub env_var_name: Option<String>,
    #[serde(default)]
    pub owner_project_id: Option<String>,
    #[serde(default)]
    pub shared_with_projects: Vec<String>,
    #[serde(default)]
    pub target_infra_id: Option<String>,
    #[serde(default)]
    pub ssh_host_hint: Option<String>,
    #[serde(default)]
    pub require_approval: bool,
}

/// Partial update for a Project Secret (rotate value, update external ref, or grant/revoke cross-project access).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateProjectSecretRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub kind: Option<SecretKind>,
    #[serde(default)]
    pub source: Option<SecretSource>,
    #[serde(default)]
    pub external_ref: Option<String>,
    /// Optional rotated raw value stored strictly in local `vault/`.
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub injection_mode: Option<SecretInjectionMode>,
    #[serde(default)]
    pub env_var_name: Option<String>,
    #[serde(default)]
    pub shared_with_projects: Option<Vec<String>>,
    #[serde(default)]
    pub target_infra_id: Option<String>,
    #[serde(default)]
    pub ssh_host_hint: Option<String>,
    #[serde(default)]
    pub require_approval: Option<bool>,
}

/// Request to export an optional E2EE passphrase-locked `vault.enc` archive of local Vault secrets.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportEncryptedVaultRequest {
    pub passphrase: String,
    /// When true, places the authenticated ciphertext `vault.enc` inside `portable/` so Google Drive / Git / NAS syncs it safely.
    #[serde(default = "default_true_flag")]
    pub copy_to_portable: bool,
}

fn default_true_flag() -> bool {
    true
}

/// Request to unlock & restore an E2EE `vault.enc` archive on a new machine.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportEncryptedVaultRequest {
    pub passphrase: String,
    #[serde(default)]
    pub path: Option<String>,
}
