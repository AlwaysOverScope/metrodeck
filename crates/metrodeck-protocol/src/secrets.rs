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

// =============================================================================
// Per-Infra Rotating Auth & Secret Broker Leases
// =============================================================================

/// Lifecycle state of a per-infra rotating token family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InfraLeaseStatus {
    /// Active rotating family — current access & refresh tokens are valid until expiry.
    Active,
    /// Manually revoked by an operator (1-click per-infra revocation).
    Revoked,
    /// Automatically locked because a previously-rotated refresh token was replayed (leak tripwire).
    CompromisedReuseDetected,
}

impl Default for InfraLeaseStatus {
    fn default() -> Self {
        Self::Active
    }
}

/// Safe metadata describing one per-infra rotating token family (never contains raw token bytes).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InfraTokenFamilyInfo {
    pub family_id: String,
    pub infra_id: String,
    pub label: String,
    pub status: InfraLeaseStatus,
    /// Optional project IDs this infra lease is scoped to (`empty` = all projects unless `allowed_secret_ids` restricts).
    #[serde(default)]
    pub allowed_project_ids: Vec<String>,
    /// Optional explicit secret IDs this infra lease is allowed to resolve (`empty` = all project-scoped secrets).
    #[serde(default)]
    pub allowed_secret_ids: Vec<String>,
    /// Capability scopes granted to this lease (e.g. `["secrets:read"]`).
    #[serde(default)]
    pub allowed_scopes: Vec<String>,
    /// Short-lived access token lifetime in seconds (default 900s = 15m).
    pub access_ttl_secs: u64,
    /// Rotating refresh token lifetime in seconds (default 604800s = 7d).
    pub refresh_ttl_secs: u64,
    /// Number of successful refresh rotations completed in this family.
    pub rotation_count: u64,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_rotated_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_expires_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_expires_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_reason: Option<String>,
}

/// Operator request to mint a new per-infra rotating token family.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IssueInfraLeaseRequest {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub allowed_project_ids: Vec<String>,
    #[serde(default)]
    pub allowed_secret_ids: Vec<String>,
    #[serde(default)]
    pub allowed_scopes: Vec<String>,
    /// Access token TTL in seconds (clamped 60..=86400, default 900 = 15m).
    #[serde(default)]
    pub access_ttl_secs: Option<u64>,
    /// Refresh token TTL in seconds (clamped 300..=7776000, default 604800 = 7d).
    #[serde(default)]
    pub refresh_ttl_secs: Option<u64>,
}

/// Returned ONCE when a per-infra rotating token family is issued.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IssueInfraLeaseResponse {
    pub ok: bool,
    pub family: InfraTokenFamilyInfo,
    /// Short-lived bearer token (`mdk_iat_...`) held in memory by the infra.
    pub access_token: String,
    /// Single-use rotating refresh token (`mdk_irt_...`). Replaying an old refresh token trips reuse detection.
    pub refresh_token: String,
}

/// Infra request to rotate its single-use refresh token for a fresh access + refresh pair.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RotateInfraLeaseRequest {
    pub refresh_token: String,
}

/// Fresh rotated credentials returned by `POST /api/v1/infra-leases/rotate`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RotateInfraLeaseResponse {
    pub ok: bool,
    pub family: InfraTokenFamilyInfo,
    pub access_token: String,
    pub refresh_token: String,
}

/// Operator request to revoke a specific token family (or all active families for an infra).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RevokeInfraLeaseRequest {
    #[serde(default)]
    pub family_id: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// Response after revoking one or more per-infra token families.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RevokeInfraLeaseResponse {
    pub ok: bool,
    pub infra_id: String,
    pub revoked_count: usize,
    pub families: Vec<InfraTokenFamilyInfo>,
}

/// Scoped JIT secret resolution request made by an infra presenting `Authorization: Bearer mdk_iat_...`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BrokeredSecretResolveRequest {
    #[serde(default)]
    pub secret_id: Option<String>,
    #[serde(default)]
    pub secret_name: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
}

/// Ephemeral secret payload resolved by Homelab from ANY configured `SecretSource`
/// (Local/E2EE Vault, Bitwarden/Vaultwarden, 1Password, HashiCorp Vault/OpenBao, Infisical, HostEnv).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokeredSecretResolveResponse {
    pub ok: bool,
    pub secret_id: String,
    pub name: String,
    pub kind: SecretKind,
    pub source: SecretSource,
    pub value: String,
    pub access_expires_at: DateTime<Utc>,
    pub brokered_by_family_id: String,
}

/// Audit event action type for per-infra rotating leases & brokered secret access.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InfraLeaseAuditAction {
    Issued,
    Rotated,
    ReuseDetected,
    Revoked,
    SecretResolved,
    Denied,
}

/// Immutable security audit record for a per-infra lease event.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InfraLeaseAuditEvent {
    pub id: String,
    pub infra_id: String,
    pub family_id: String,
    pub action: InfraLeaseAuditAction,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_id: Option<String>,
    pub created_at: DateTime<Utc>,
}
