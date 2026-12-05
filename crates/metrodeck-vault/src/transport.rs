use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use metrodeck_protocol::SyncTier;
use ring::rand::{SecureRandom as _, SystemRandom};
use serde_json::{json, Value};

use crate::envelope::{entry_id_for_rel_path, merge_envelopes, EncryptedVaultEntry, MergeReport};
use crate::{VaultError, VaultResult};

const MAX_PEER_HTTP_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
const MAX_ENVELOPE_FILE_BYTES: u64 = 4 * 1024 * 1024;
static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

fn is_canonical_entry_id(id: &str) -> bool {
    id.len() == 21
        && id.starts_with("e2ee_")
        && id[5..]
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn read_regular_file_no_symlink(path: &Path) -> VaultResult<String> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(VaultError::Transport(format!(
            "refusing to read symlink or non-regular envelope file {}",
            path.display()
        )));
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(path)?;
    let fd_meta = file.metadata()?;
    if !fd_meta.is_file() {
        return Err(VaultError::Transport(format!(
            "envelope path {} is not a regular file",
            path.display()
        )));
    }
    if fd_meta.len() > MAX_ENVELOPE_FILE_BYTES {
        return Err(VaultError::Transport(format!(
            "envelope file {} exceeds maximum allowed size",
            path.display()
        )));
    }
    let mut buf = Vec::new();
    file.take(MAX_ENVELOPE_FILE_BYTES + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > MAX_ENVELOPE_FILE_BYTES {
        return Err(VaultError::Transport(format!(
            "envelope file {} exceeds maximum allowed size",
            path.display()
        )));
    }
    String::from_utf8(buf)
        .map_err(|_| VaultError::InvalidEnvelope("envelope file is not valid UTF-8".into()))
}

fn ensure_private_dir(dir: &Path) -> VaultResult<()> {
    if let Ok(meta) = std::fs::symlink_metadata(dir) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(VaultError::Transport(format!(
                "refusing to use symlink or non-directory envelope dir {}",
                dir.display()
            )));
        }
    } else {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true).mode(0o700);
            builder.create(dir)?;
        }
        #[cfg(not(unix))]
        {
            std::fs::create_dir_all(dir)?;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn unique_tmp_path(dir: &Path, entry_id: &str) -> PathBuf {
    let mut rnd = [0u8; 8];
    let _ = SystemRandom::new().fill(&mut rnd);
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let hex: String = rnd.iter().map(|b| format!("{b:02x}")).collect();
    dir.join(format!(".{entry_id}.{}.{seq}.{hex}.enc.tmp", std::process::id()))
}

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
        let Ok(dir_meta) = std::fs::symlink_metadata(&self.dir) else {
            return Ok(Vec::new());
        };
        if dir_meta.file_type().is_symlink() {
            return Err(VaultError::Transport(format!(
                "refusing to read envelopes from symlinked directory {}",
                self.dir.display()
            )));
        }
        if !dir_meta.is_dir() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for entry in std::fs::read_dir(&self.dir)? {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("enc") {
                continue;
            }
            let Ok(raw) = read_regular_file_no_symlink(&path) else {
                continue;
            };
            if let Ok(env) = serde_json::from_str::<EncryptedVaultEntry>(&raw) {
                if is_canonical_entry_id(&env.entry_id)
                    && env.entry_id == entry_id_for_rel_path(&env.rel_path)
                {
                    out.push(env);
                }
            }
        }
        Ok(out)
    }

    pub fn write_merged_sync(&self, incoming: &[EncryptedVaultEntry]) -> VaultResult<MergeReport> {
        for env in incoming {
            if !is_canonical_entry_id(&env.entry_id)
                || env.entry_id != entry_id_for_rel_path(&env.rel_path)
            {
                return Err(VaultError::InvalidEnvelope(format!(
                    "rejecting non-canonical or mismatched entry_id '{}'",
                    env.entry_id
                )));
            }
        }
        let existing = self.read_all_sync()?;
        let (merged, report) = merge_envelopes(&existing, incoming);
        ensure_private_dir(&self.dir)?;
        for env in &merged {
            if !is_canonical_entry_id(&env.entry_id)
                || env.entry_id != entry_id_for_rel_path(&env.rel_path)
            {
                return Err(VaultError::InvalidEnvelope(format!(
                    "rejecting non-canonical entry_id '{}'",
                    env.entry_id
                )));
            }
            let dst = self.dir.join(format!("{}.enc", env.entry_id));
            if let Ok(dst_meta) = std::fs::symlink_metadata(&dst) {
                if dst_meta.file_type().is_symlink() {
                    return Err(VaultError::Transport(format!(
                        "refusing to overwrite symlink at {}",
                        dst.display()
                    )));
                }
            }
            let tmp = unique_tmp_path(&self.dir, &env.entry_id);
            let body = serde_json::to_string_pretty(env)?;
            let mut opts = std::fs::OpenOptions::new();
            opts.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let write_res = (|| -> std::io::Result<()> {
                let mut f = opts.open(&tmp)?;
                f.write_all(body.as_bytes())?;
                f.flush()?;
                Ok(())
            })();
            if let Err(e) = write_res {
                let _ = std::fs::remove_file(&tmp);
                return Err(e.into());
            }
            if let Err(e) = std::fs::rename(&tmp, &dst) {
                let _ = std::fs::remove_file(&tmp);
                return Err(e.into());
            }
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
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| VaultError::Transport(format!("http client init: {e}")))?;
        Ok(Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            bearer_token,
            http,
        })
    }

    async fn read_capped_json(mut resp: reqwest::Response) -> VaultResult<Value> {
        if let Some(len) = resp.content_length() {
            if len > MAX_PEER_HTTP_RESPONSE_BYTES as u64 {
                return Err(VaultError::Transport(format!(
                    "peer response exceeds maximum size ({MAX_PEER_HTTP_RESPONSE_BYTES} bytes)"
                )));
            }
        }
        let mut buf = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| VaultError::Transport(format!("read peer response: {e}")))?
        {
            if buf.len().saturating_add(chunk.len()) > MAX_PEER_HTTP_RESPONSE_BYTES {
                return Err(VaultError::Transport(format!(
                    "peer response exceeds maximum size ({MAX_PEER_HTTP_RESPONSE_BYTES} bytes)"
                )));
            }
            buf.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&buf)
            .map_err(|e| VaultError::Transport(format!("invalid peer JSON: {e}")))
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
        let val: Value = Self::read_capped_json(resp).await?;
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
        let val: Value = Self::read_capped_json(resp).await?;
        let report: MergeReport = val
            .get("report")
            .cloned()
            .map(serde_json::from_value)
            .transpose()?
            .unwrap_or_default();
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{PassphraseArgon2Provider, VaultCryptoProvider};
    use chrono::Utc;

    #[test]
    fn filesystem_transport_rejects_non_canonical_ids_and_symlinks() {
        let dir = std::env::temp_dir().join(format!(
            "mdt-vault-transport-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let fs = FilesystemEnvelopeTransport::new(&dir, SyncTier::Tier2Hosted);
        let prov = PassphraseArgon2Provider::with_params("pw", 8192, 1, 1).unwrap();
        let mut bad = prov
            .seal_entry("project-secrets/a.secret", b"secret", None, Utc::now())
            .unwrap();
        bad.entry_id = "../escape".into();
        assert!(fs.write_merged_sync(&[bad]).is_err());

        let good = prov
            .seal_entry("project-secrets/a.secret", b"secret", None, Utc::now())
            .unwrap();
        fs.write_merged_sync(&[good.clone()]).unwrap();
        assert_eq!(fs.read_all_sync().unwrap().len(), 1);

        #[cfg(unix)]
        {
            use std::os::unix::fs::{symlink, PermissionsExt};
            let dir_mode = std::fs::metadata(fs.envelopes_dir())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
            let file_path = fs.envelopes_dir().join(format!("{}.enc", good.entry_id));
            let file_mode = std::fs::metadata(&file_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(file_mode, 0o600);

            // Symlink at target path must be rejected on write and skipped on read
            let decoy = dir.join("decoy.txt");
            std::fs::write(&decoy, "decoy").unwrap();
            let sym_id = entry_id_for_rel_path("project-secrets/sym.secret");
            let sym_path = fs.envelopes_dir().join(format!("{sym_id}.enc"));
            symlink(&decoy, &sym_path).unwrap();

            let sym_env = prov
                .seal_entry("project-secrets/sym.secret", b"secret2", None, Utc::now())
                .unwrap();
            assert!(fs.write_merged_sync(&[sym_env]).is_err());
            assert_eq!(fs.read_all_sync().unwrap().len(), 1);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
