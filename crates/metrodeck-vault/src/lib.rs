//! MetroDeck Pluggable E2EE Vault & 3-Tier Sync Core (`metrodeck-vault`).
//!
//! Designed around MetroDeck's unified 3-tier Data + Secrets model:
//! - **Tier 1 (`SyncTier::Tier1Local`)**: Local-only client connecting to local/remote VMs.
//! - **Tier 2 (`SyncTier::Tier2Hosted`)**: Self-hosted or cloud synced Data + E2EE Vault
//!   (Homelab Peer daemon, Replicated Dir / Syncthing / NAS, Google Drive `appDataFolder`,
//!   opt-in Private Git, or BYO vaults) enabling Mobile & multi-device access.
//! - **Tier 3 (`SyncTier::Tier3Enterprise`)**: Expandable plugin seam (`VaultCryptoProvider`,
//!   `VaultSyncTransport`, `VaultAuditHook`, `EnterprisePlugin`) so an Enterprise crate can
//!   register org KMS/HSM keys, HA Postgres/S3 sync, RBAC/SCIM, and SIEM audit hooks at startup
//!   without modifying Core.

pub mod crypto;
pub mod envelope;
pub mod plugin;
pub mod transport;

pub use crypto::{
    PassphraseArgon2Provider, VaultCryptoProvider, DEFAULT_ARGON2_M_COST_KIB,
    DEFAULT_ARGON2_P_COST, DEFAULT_ARGON2_T_COST, LEGACY_PBKDF2_ITERATIONS,
};
pub use envelope::{
    entry_id_for_rel_path, merge_envelopes, EncryptedVaultArchive, EncryptedVaultEntry,
    KdfParams, MergeReport,
};
pub use plugin::{
    EnterprisePlugin, PluginCapabilityDescriptor, VaultAuditEvent, VaultAuditHook,
    VaultPluginRegistry,
};
pub use transport::{
    FilesystemEnvelopeTransport, PeerHttpEnvelopeTransport, VaultSyncTransport,
};

#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    #[error("crypto error: {0}")]
    Crypto(String),
    #[error("invalid envelope: {0}")]
    InvalidEnvelope(String),
    #[error("wrong passphrase or corrupted ciphertext (AEAD verification failed)")]
    AuthenticationFailed,
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("transport error: {0}")]
    Transport(String),
    #[error("plugin error: {0}")]
    Plugin(String),
}

pub type VaultResult<T> = Result<T, VaultError>;
