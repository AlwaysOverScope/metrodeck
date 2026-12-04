use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use metrodeck_protocol::SyncTier;
use serde_json::{json, Value};

use crate::envelope::{merge_envelopes, EncryptedVaultEntry, MergeReport};
use crate::{VaultError, VaultResult};

/// Pluggable opaque-ciphertext sync transport for E2EE vault envelopes.
///
/// - Tier 2 built-ins: `FilesystemEnvelopeTransport` (Replicated Dir / NAS / Private Git),
///   `PeerHttpEnvelopeTransport` (self-hosted Homelab MetroDeck daemon over LAN / Tailscale / NetBird).
/// - Tier 3 Enterprise plugin: S3 / GCS / HA Postgres / Multi-region KMS-backed blob sync.
#[async_trait]
pub trait VaultSyncTransport: Send + Sync {
    fn transport_id(&self) -> &'static str;
    fn tier(&self) -> SyncTier;

    /// Fetch all opaque E2EE envelopes currently stored in this transport.
    async fn list_envelopes(&self) -> VaultResult<Vec<EncryptedVaultEntry>>;

    /// Push / merge opaque E2EE envelopes into this transport (conflict-free LWW).
    async fn push_envelopes(&self, entries: &[EncryptedVaultEntry]) -> VaultResult<MergeReport>;
}

/// Atomic filesystem transport storing per-secret `.enc` envelopes under `<root>/vault-e2ee/`.
/// Works identically for Local snapshots, Replicated Dir (Syncthing/NAS/NFS), and opt-in Private Git.
pub struct FilesystemEnvelopeTransport {
    dir: PathBuf,
    tier: SyncTier,
}

impl FilesystemEnvelopeTransport {
    pub fn new(base_dir: impl AsRef<Path>, tier: SyncTier) -> Self {
        Self {
            dir: base_dir.as_ref().join("vault-e2ee"),
            tier,
        }
    }

    pub fn envelopes_dir(&self) -> &Path {
        &self.dir
    }

    pub fn read_all_sync(&self) -> VaultResult<Vec<EncryptedVaultEntry>> {
        if !self.dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for entry in std::fs::read_dir(&self.dir)? {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("enc") {
                continue;
            }
            if let Ok(raw) = std::fs::read_to_string(&path) {
                if let Ok(env) = serde_json::from_str::<EncryptedVaultEntry>(&raw) {
                    out.push(env);
                }
            }
        }
        Ok(out)
    }

    pub fn write_merged_sync(&self, incoming: &[EncryptedVaultEntry]) -> VaultResult<MergeReport> {
        let existing = self.read_all_sync()?;
        let (merged, report) = merge_envelopes(&existing, incoming);
        std::fs::create_dir_all(&self.dir)?;
        for env in &merged {
            let safe_id: String = env
                .entry_id
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .collect();
            if safe_id.is_empty() {
                continue;
            }
            let dst = self.dir.join(format!("{safe_id}.enc"));
            let tmp = self.dir.join(format!(".{safe_id}.enc.tmp"));
            let body = serde_json::to_string_pretty(env)?;
            std::fs::write(&tmp, body)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
            }
            std::fs::rename(&tmp, &dst)?;
        }
        Ok(report)
    }
}

#[async_trait]
impl VaultSyncTransport for FilesystemEnvelopeTransport {
    fn transport_id(&self) -> &'static str {
        "filesystem_envelopes"
    }

    fn tier(&self) -> SyncTier {
        self.tier
    }

    async fn list_envelopes(&self) -> VaultResult<Vec<EncryptedVaultEntry>> {
        self.read_all_sync()
    }

    async fn push_envelopes(&self, entries: &[EncryptedVaultEntry]) -> VaultResult<MergeReport> {
        self.write_merged_sync(entries)
    }
}

/// Self-hosted Tier 2 Peer transport syncing opaque E2EE envelopes directly with a Homelab
/// or peer MetroDeck daemon over LAN / Tailscale / NetBird (`GET/POST /api/v1/secrets/vault/e2ee/envelopes`).
pub struct PeerHttpEnvelopeTransport {
    base_url: String,
    bearer_token: Option<String>,
    http: reqwest::Client,
}

impl PeerHttpEnvelopeTransport {
    pub fn new(base_url: impl Into<String>, bearer_token: Option<String>) -> VaultResult<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| VaultError::Transport(format!("http client init: {e}")))?;
        Ok(Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            bearer_token,
            http,
        })
    }
}

#[async_trait]
impl VaultSyncTransport for PeerHttpEnvelopeTransport {
    fn transport_id(&self) -> &'static str {
        "homelab_peer_http"
    }

    fn tier(&self) -> SyncTier {
        SyncTier::Tier2Hosted
    }

    async fn list_envelopes(&self) -> VaultResult<Vec<EncryptedVaultEntry>> {
        let url = format!("{}/api/v1/secrets/vault/e2ee/envelopes", self.base_url);
        let mut req = self.http.get(&url);
        if let Some(ref tok) = self.bearer_token {
            req = req.bearer_auth(tok);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| VaultError::Transport(format!("GET {url}: {e}")))?;
        if !resp.status().is_success() {
            return Err(VaultError::Transport(format!(
                "peer returned HTTP {}",
                resp.status()
            )));
        }
        let val: Value = resp
            .json()
            .await
            .map_err(|e| VaultError::Transport(format!("invalid peer JSON: {e}")))?;
        let envelopes: Vec<EncryptedVaultEntry> = val
            .get("envelopes")
            .cloned()
            .map(serde_json::from_value)
            .transpose()?
            .unwrap_or_default();
        Ok(envelopes)
    }

    async fn push_envelopes(&self, entries: &[EncryptedVaultEntry]) -> VaultResult<MergeReport> {
        let url = format!("{}/api/v1/secrets/vault/e2ee/envelopes", self.base_url);
        let mut req = self.http.post(&url).json(&json!({ "envelopes": entries }));
        if let Some(ref tok) = self.bearer_token {
            req = req.bearer_auth(tok);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| VaultError::Transport(format!("POST {url}: {e}")))?;
        if !resp.status().is_success() {
            return Err(VaultError::Transport(format!(
                "peer returned HTTP {}",
                resp.status()
            )));
        }
        let val: Value = resp
            .json()
            .await
            .map_err(|e| VaultError::Transport(format!("invalid peer JSON: {e}")))?;
        let report: MergeReport = val
            .get("report")
            .cloned()
            .map(serde_json::from_value)
            .transpose()?
            .unwrap_or_default();
        Ok(report)
    }
}
