use std::io::{Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use metrodeck_protocol::SyncTier;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use ring::rand::{SecureRandom as _, SystemRandom};
use serde_json::{json, Value};

use zeroize::Zeroize as _;

use crate::crypto::VaultCryptoProvider;
use crate::envelope::{
    entry_id_for_rel_path, is_structurally_valid_envelope, merge_envelopes, EncryptedVaultEntry,
    MergeReport,
};
use crate::{VaultError, VaultResult};

const MAX_PEER_HTTP_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
const MAX_ENVELOPE_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_ENVELOPE_FILES: usize = 4096;
static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

fn is_blocked_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    ip.is_link_local()
        || ip == Ipv4Addr::new(100, 100, 100, 200)
        || octets[0] == 0
        || (octets[0] == 198 && (octets[1] & 0xfe) == 18)
        || ip.is_multicast()
        || ip.is_broadcast()
}

fn is_blocked_ipv6(ip: Ipv6Addr) -> bool {
    let segs = ip.segments();
    if (segs[0] & 0xffc0) == 0xfe80 || (segs[0] & 0xffc0) == 0xfec0 {
        return true;
    }
    if ip == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254) {
        return true;
    }
    if ip.is_unspecified() || ip.is_multicast() {
        return true;
    }
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_blocked_ipv4(v4);
    }
    // ::ffff:0:0:0/96 (RFC 2765 SIIT)
    if segs[0..6] == [0, 0, 0, 0, 0xffff, 0] {
        return true;
    }
    // ::/96 (deprecated IPv4-compatible IPv6; allow ::1)
    if segs[0..6] == [0, 0, 0, 0, 0, 0] && !ip.is_loopback() {
        return true;
    }
    // 64:ff9b::/96 & 64:ff9b:1::/48 (NAT64)
    if segs[0] == 0x0064
        && segs[1] == 0xff9b
        && (segs[2..6] == [0, 0, 0, 0] || segs[2] == 0x0001)
    {
        return true;
    }
    // 2001:0000::/32 (Teredo)
    if segs[0] == 0x2001 && segs[1] == 0x0000 {
        return true;
    }
    // 2002::/16 (6to4)
    if segs[0] == 0x2002 {
        return true;
    }
    false
}

fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_ipv4(v4),
        IpAddr::V6(v6) => is_blocked_ipv6(v6),
    }
}

fn is_blocked_host_str(host: &str) -> bool {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "metadata.google.internal" | "metadata.goog" | "metadata" | "instance-data"
    ) {
        return true;
    }
    let unbracketed = lower
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&lower);
    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        return is_blocked_ip(ip);
    }
    false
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

#[derive(Debug, Default)]
struct PeerSafeDnsResolver {
    loopback_only: bool,
}

impl Resolve for PeerSafeDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        let loopback_only = self.loopback_only;
        Box::pin(async move {
            if is_blocked_host_str(&host) {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("peer host '{host}' is blocked (metadata/reserved)"),
                )) as Box<dyn std::error::Error + Send + Sync>);
            }
            let unbracketed = host
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .unwrap_or(&host);
            let addrs: Vec<SocketAddr> = if let Ok(ip) = unbracketed.parse::<IpAddr>() {
                vec![SocketAddr::new(ip, 0)]
            } else {
                tokio::net::lookup_host((unbracketed, 0))
                    .await
                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?
                    .collect()
            };
            if addrs.is_empty() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("DNS returned no addresses for peer '{host}'"),
                )) as Box<dyn std::error::Error + Send + Sync>);
            }
            for addr in &addrs {
                let ip = addr.ip();
                if is_blocked_ip(ip) {
                    return Err(Box::new(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        format!("peer host '{host}' resolved to blocked address '{ip}'"),
                    )) as Box<dyn std::error::Error + Send + Sync>);
                }
                if loopback_only && !ip.is_loopback() {
                    return Err(Box::new(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        format!(
                            "peer HTTP host '{host}' resolved to non-loopback address '{ip}' with bearer_token set"
                        ),
                    )) as Box<dyn std::error::Error + Send + Sync>);
                }
            }
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

/// Validate a peer HTTP base URL for E2EE envelope sync:
/// - Strict `http` or `https` scheme
/// - No embedded credentials, query string, or fragment
/// - Blocks cloud metadata / link-local / NAT64 / tunneling IPs
/// - Requires `https://` for non-loopback hosts by default (and unconditionally when `has_bearer_token`
///   is true). Pass `allow_insecure_http = true` only for explicit local mesh tests without bearer tokens.
pub fn validate_peer_base_url_opts(
    raw: &str,
    has_bearer_token: bool,
    allow_insecure_http: bool,
) -> VaultResult<(String, bool)> {
    let parsed = reqwest::Url::parse(raw.trim())
        .map_err(|e| VaultError::Transport(format!("invalid peer base_url: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(VaultError::Transport(format!(
            "unsupported peer base_url scheme '{}'",
            parsed.scheme()
        )));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(VaultError::Transport(
            "peer base_url must not contain embedded credentials".into(),
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(VaultError::Transport(
            "peer base_url must not contain a query string or fragment".into(),
        ));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| VaultError::Transport("peer base_url missing host".into()))?;
    if is_blocked_host_str(host) {
        return Err(VaultError::Transport(format!(
            "peer base_url host '{host}' is blocked (metadata/link-local/reserved)"
        )));
    }
    let require_loopback = parsed.scheme() == "http" && (has_bearer_token || !allow_insecure_http);
    if require_loopback && !is_loopback_host(host) {
        let reason = if has_bearer_token {
            format!("non-loopback peer '{host}' must use https:// when bearer_token is configured")
        } else {
            format!("non-loopback peer '{host}' must use https:// by default")
        };
        return Err(VaultError::Transport(reason));
    }
    Ok((
        parsed.as_str().trim_end_matches('/').to_string(),
        require_loopback,
    ))
}

/// Validate a peer HTTP base URL for E2EE envelope sync (strict: requires `https://` for all
/// non-loopback hosts).
pub fn validate_peer_base_url(raw: &str, has_bearer_token: bool) -> VaultResult<(String, bool)> {
    validate_peer_base_url_opts(raw, has_bearer_token, false)
}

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
            if out.len() >= MAX_ENVELOPE_FILES {
                return Err(VaultError::Transport(format!(
                    "envelope directory {} exceeds maximum file cap ({MAX_ENVELOPE_FILES})",
                    self.dir.display()
                )));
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

    /// Authenticated LWW merge: cryptographically verifies EVERY incoming envelope with
    /// `verifier.open_entry` (checking AEAD tag + v3 metadata AAD) before merging and writing
    /// atomically to disk. Tampered timestamps, forged tombstones, wrong-key envelopes, or
    /// malformed ciphertext are rejected before any local `.enc` file is touched.
    pub fn write_merged_verified_sync(
        &self,
        incoming: &[EncryptedVaultEntry],
        verifier: &dyn VaultCryptoProvider,
    ) -> VaultResult<MergeReport> {
        if incoming.len() > MAX_ENVELOPE_FILES {
            return Err(VaultError::Transport(format!(
                "incoming envelope batch exceeds maximum cap ({MAX_ENVELOPE_FILES})"
            )));
        }
        for env in incoming {
            if env.version < 3 {
                return Err(VaultError::InvalidEnvelope(format!(
                    "rejecting legacy v{} envelope '{}' in verified sync (version >= 3 required)",
                    env.version, env.entry_id
                )));
            }
            if !is_canonical_entry_id(&env.entry_id)
                || env.entry_id != entry_id_for_rel_path(&env.rel_path)
            {
                return Err(VaultError::InvalidEnvelope(format!(
                    "rejecting non-canonical or mismatched entry_id '{}'",
                    env.entry_id
                )));
            }
            if !is_structurally_valid_envelope(env) {
                return Err(VaultError::InvalidEnvelope(format!(
                    "rejecting structurally invalid envelope '{}'",
                    env.entry_id
                )));
            }
            let mut pt = verifier.open_entry(env)?;
            pt.zeroize();
        }
        self.write_merged_inner(incoming)
    }

    /// Opaque LWW merge for sync relays that do not hold the vault decryption key.
    ///
    /// Callers that have a [`VaultCryptoProvider`] SHOULD prefer [`Self::write_merged_verified_sync`]
    /// so untrusted ciphertext/timestamps can never clobber valid local secrets. Even without a
    /// decryption key, this method enforces structural validity on all incoming envelopes and refuses
    /// to let malformed, empty-ciphertext, or legacy v2 envelopes supersede v3 local `.enc` envelopes.
    pub fn write_merged_sync(&self, incoming: &[EncryptedVaultEntry]) -> VaultResult<MergeReport> {
        self.write_merged_inner(incoming)
    }

    fn write_merged_inner(&self, incoming: &[EncryptedVaultEntry]) -> VaultResult<MergeReport> {
        if incoming.len() > MAX_ENVELOPE_FILES {
            return Err(VaultError::Transport(format!(
                "incoming envelope batch exceeds maximum cap ({MAX_ENVELOPE_FILES})"
            )));
        }
        for env in incoming {
            if !is_canonical_entry_id(&env.entry_id)
                || env.entry_id != entry_id_for_rel_path(&env.rel_path)
            {
                return Err(VaultError::InvalidEnvelope(format!(
                    "rejecting non-canonical or mismatched entry_id '{}'",
                    env.entry_id
                )));
            }
            if !is_structurally_valid_envelope(env) {
                return Err(VaultError::InvalidEnvelope(format!(
                    "rejecting structurally invalid envelope '{}'",
                    env.entry_id
                )));
            }
        }
        let existing = self.read_all_sync()?;
        let (merged, report) = merge_envelopes(&existing, incoming);
        if merged.len() > MAX_ENVELOPE_FILES {
            return Err(VaultError::Transport(format!(
                "merged envelope count ({}) exceeds maximum file cap ({MAX_ENVELOPE_FILES})",
                merged.len()
            )));
        }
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
    /// Create a peer HTTP transport requiring `https://` for all non-loopback peer URLs.
    pub fn new(base_url: impl Into<String>, bearer_token: Option<String>) -> VaultResult<Self> {
        Self::new_with_options(base_url, bearer_token, false)
    }

    /// Create a peer HTTP transport with an explicit `allow_insecure_http` opt-in for local mesh
    /// testing (still rejects cleartext HTTP whenever `bearer_token` is configured).
    pub fn new_with_options(
        base_url: impl Into<String>,
        bearer_token: Option<String>,
        allow_insecure_http: bool,
    ) -> VaultResult<Self> {
        let raw_url = base_url.into();
        let has_bearer = bearer_token
            .as_deref()
            .map(str::trim)
            .is_some_and(|t| !t.is_empty());
        let (validated_url, require_loopback) =
            validate_peer_base_url_opts(&raw_url, has_bearer, allow_insecure_http)?;
        let http = reqwest::Client::builder()
            .dns_resolver(Arc::new(PeerSafeDnsResolver {
                loopback_only: require_loopback,
            }))
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| VaultError::Transport(format!("http client init: {e}")))?;
        Ok(Self {
            base_url: validated_url,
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
        if envelopes.len() > MAX_ENVELOPE_FILES {
            return Err(VaultError::Transport(format!(
                "peer returned {} envelopes exceeding maximum cap ({MAX_ENVELOPE_FILES})",
                envelopes.len()
            )));
        }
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

    #[test]
    fn peer_transport_validates_url_blocks_ssrf_and_cleartext_tokens() {
        assert!(PeerHttpEnvelopeTransport::new("https://homelab.lan:8420", Some("tok".into())).is_ok());
        assert!(PeerHttpEnvelopeTransport::new("http://127.0.0.1:8420", Some("tok".into())).is_ok());
        assert!(PeerHttpEnvelopeTransport::new("http://[::1]:8420", Some("tok".into())).is_ok());
        // Non-loopback HTTP with or without bearer token must be rejected by default
        assert!(PeerHttpEnvelopeTransport::new("http://homelab.lan:8420", Some("tok".into())).is_err());
        assert!(PeerHttpEnvelopeTransport::new("http://homelab.lan:8420", None).is_err());
        // Explicit local mesh opt-in permits non-loopback HTTP only when bearer_token is None
        assert!(PeerHttpEnvelopeTransport::new_with_options("http://homelab.lan:8420", None, true).is_ok());
        assert!(PeerHttpEnvelopeTransport::new_with_options("http://homelab.lan:8420", Some("tok".into()), true).is_err());
        // Credentials, query, fragment, metadata, Teredo, RFC 2765 must be rejected
        assert!(PeerHttpEnvelopeTransport::new("https://user:pass@homelab.lan", None).is_err());
        assert!(PeerHttpEnvelopeTransport::new("https://homelab.lan?a=1", None).is_err());
        assert!(PeerHttpEnvelopeTransport::new("https://homelab.lan#frag", None).is_err());
        assert!(PeerHttpEnvelopeTransport::new("https://169.254.169.254", None).is_err());
        assert!(PeerHttpEnvelopeTransport::new("https://metadata.google.internal", None).is_err());
        assert!(PeerHttpEnvelopeTransport::new("https://[2001:0000:4136:e378:8000:63bf:3fff:fdd2]", None).is_err());
        assert!(PeerHttpEnvelopeTransport::new("https://[::ffff:0:169.254.169.254]", None).is_err());
        assert!(PeerHttpEnvelopeTransport::new("file:///etc/passwd", None).is_err());
    }

    #[test]
    fn verified_and_hardened_merge_prevent_invalid_envelopes_from_clobbering_valid_secrets() {
        let dir = std::env::temp_dir().join(format!(
            "mdt-vault-verified-merge-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let fs = FilesystemEnvelopeTransport::new(&dir, SyncTier::Tier2Hosted);
        let prov = PassphraseArgon2Provider::with_params("vault-pass", 8192, 1, 1).unwrap();
        let wrong = PassphraseArgon2Provider::with_params("wrong-pass", 8192, 1, 1).unwrap();
        let t0 = Utc::now();
        let t_future = t0 + chrono::Duration::hours(24);

        let valid = prov
            .seal_entry("project-secrets/prod.secret", b"real-secret", None, t0)
            .unwrap();
        fs.write_merged_verified_sync(&[valid.clone()], &prov)
            .unwrap();

        // 1. Forged empty-ciphertext tombstone with future timestamp cannot clobber valid local entry
        let mut empty_tomb = valid.clone();
        empty_tomb.updated_at = t_future;
        empty_tomb.deleted = true;
        empty_tomb.nonce_b64.clear();
        empty_tomb.ciphertext_b64.clear();
        assert!(fs.write_merged_sync(&[empty_tomb.clone()]).is_err());
        assert!(fs.write_merged_verified_sync(&[empty_tomb], &prov).is_err());

        // 2. Wrong-key envelope with future timestamp is rejected by write_merged_verified_sync
        let wrong_key_env = wrong
            .seal_entry("project-secrets/prod.secret", b"evil", None, t_future)
            .unwrap();
        assert!(fs.write_merged_verified_sync(&[wrong_key_env], &prov).is_err());

        // 3. Tampered timestamp on valid ciphertext is rejected by write_merged_verified_sync
        let mut tampered_ts = valid.clone();
        tampered_ts.updated_at = t_future;
        assert!(fs.write_merged_verified_sync(&[tampered_ts], &prov).is_err());

        // Local secret remains completely intact
        let stored = fs.read_all_sync().unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(prov.open_entry(&stored[0]).unwrap(), b"real-secret");

        // 4. Genuine newer update sealed by the real provider succeeds
        let legit_update = prov
            .seal_entry("project-secrets/prod.secret", b"rotated-secret", None, t_future)
            .unwrap();
        fs.write_merged_verified_sync(&[legit_update], &prov)
            .unwrap();
        let stored_after = fs.read_all_sync().unwrap();
        assert_eq!(prov.open_entry(&stored_after[0]).unwrap(), b"rotated-secret");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn crt_r5_h2_forged_future_v2_envelope_cannot_overwrite_v3_envelope() {
        use crate::envelope::merge_envelopes_verified;
        use base64::engine::general_purpose::STANDARD as B64;
        use base64::Engine as _;
        use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305};
        use ring::pbkdf2;
        use std::num::NonZeroU32;

        let dir = std::env::temp_dir().join(format!(
            "mdt-vault-r5-h2-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let fs = FilesystemEnvelopeTransport::new(&dir, SyncTier::Tier2Hosted);
        let prov = PassphraseArgon2Provider::with_params("vault-pass", 8192, 1, 1).unwrap();
        let t0 = Utc::now();
        let t_future = t0 + chrono::Duration::days(365);

        let rel_path = "project-secrets/rotated.secret";
        let v3_secret = prov
            .seal_entry(rel_path, b"fresh-v3-secret", None, t0)
            .unwrap();
        assert_eq!(v3_secret.version, 3);
        fs.write_merged_verified_sync(&[v3_secret.clone()], &prov)
            .unwrap();

        // Construct a genuinely decryptable legacy v2 envelope (with PBKDF2) whose unauthenticated
        // `updated_at` timestamp is forged 1 year into the future!
        let salt = [42u8; 16];
        let nonce = [7u8; 12];
        let mut key_bytes = [0u8; 32];
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA256,
            NonZeroU32::new(100_000).unwrap(),
            &salt,
            b"vault-pass",
            &mut key_bytes,
        );
        let entry_id = entry_id_for_rel_path(rel_path);
        let aad = format!("metrodeck-vault-entry-v2:{entry_id}");
        let key = LessSafeKey::new(UnboundKey::new(&CHACHA20_POLY1305, &key_bytes).unwrap());
        let mut ct = b"stale-compromised-v2-secret".to_vec();
        key.seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(aad.as_bytes()),
            &mut ct,
        )
        .unwrap();

        let forged_v2 = EncryptedVaultEntry {
            version: 2,
            entry_id,
            rel_path: rel_path.into(),
            org_id: None,
            updated_at: t_future,
            deleted: false,
            kdf: "pbkdf2-hmac-sha256".into(),
            kdf_params: Some(crate::envelope::KdfParams {
                m_cost_kib: None,
                t_cost: None,
                p_cost: None,
                iterations: Some(100_000),
            }),
            cipher: "chacha20-poly1305".into(),
            salt_b64: B64.encode(salt),
            nonce_b64: B64.encode(nonce),
            ciphertext_b64: B64.encode(ct),
        };
        // Sanity check: legacy v2 still decrypts via open_entry for backward compatibility
        assert_eq!(prov.open_entry(&forged_v2).unwrap(), b"stale-compromised-v2-secret");

        // 1. merge_envelopes MUST NOT let v2 supersede v3
        let (merged, report) = merge_envelopes(&[v3_secret.clone()], &[forged_v2.clone()]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].version, 3);
        assert_eq!(report.updated_from_remote, 0);
        assert_eq!(prov.open_entry(&merged[0]).unwrap(), b"fresh-v3-secret");

        // 2. merge_envelopes_verified rejects v2 completely (even against empty local)
        let (verified_empty, _) = merge_envelopes_verified(&[], &[forged_v2.clone()], &prov);
        assert!(verified_empty.is_empty());
        let (verified_merged, _) =
            merge_envelopes_verified(&[v3_secret.clone()], &[forged_v2.clone()], &prov);
        assert_eq!(verified_merged.len(), 1);
        assert_eq!(verified_merged[0].version, 3);

        // 3. write_merged_verified_sync rejects legacy v2 with Err
        assert!(fs
            .write_merged_verified_sync(&[forged_v2.clone()], &prov)
            .is_err());

        // 4. write_merged_sync keeps v3 intact on disk
        let _ = fs.write_merged_sync(&[forged_v2]).unwrap();
        let on_disk = fs.read_all_sync().unwrap();
        assert_eq!(on_disk.len(), 1);
        assert_eq!(on_disk[0].version, 3);
        assert_eq!(prov.open_entry(&on_disk[0]).unwrap(), b"fresh-v3-secret");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn crt_r5_m3_rejects_malformed_new_entries_and_prevents_two_batch_cap_overflow() {
        let dir = std::env::temp_dir().join(format!(
            "mdt-vault-r5-m3-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let fs = FilesystemEnvelopeTransport::new(&dir, SyncTier::Tier2Hosted);
        let prov = PassphraseArgon2Provider::with_params("vault-pass", 8192, 1, 1).unwrap();
        let now = Utc::now();

        // 1. Malformed brand-new envelope (empty ciphertext) is rejected on write and skipped in merge
        let new_rel = "project-secrets/brand-new-bad.secret";
        let malformed_new = EncryptedVaultEntry {
            version: 3,
            entry_id: entry_id_for_rel_path(new_rel),
            rel_path: new_rel.into(),
            org_id: None,
            updated_at: now,
            deleted: false,
            kdf: "argon2id".into(),
            kdf_params: None,
            cipher: "chacha20-poly1305".into(),
            salt_b64: "AAAAAAAAAAAAAAAA".into(),
            nonce_b64: "AAAAAAAAAAAAAAAA".into(),
            ciphertext_b64: String::new(),
        };
        assert!(fs.write_merged_sync(&[malformed_new.clone()]).is_err());
        let (merged_bad, _) = merge_envelopes(&[], &[malformed_new]);
        assert!(merged_bad.is_empty());

        // 2. Two-batch > MAX_ENVELOPE_FILES overflow must fail BEFORE writing any files from batch 2
        let batch1_len = 2500;
        let batch2_len = 2000; // 4500 > 4096
        let mut batch1 = Vec::with_capacity(batch1_len);
        for i in 0..batch1_len {
            batch1.push(
                prov.seal_entry(&format!("project-secrets/b1-{i}.secret"), b"v", None, now)
                    .unwrap(),
            );
        }
        fs.write_merged_sync(&batch1).unwrap();
        assert_eq!(fs.read_all_sync().unwrap().len(), batch1_len);

        let mut batch2 = Vec::with_capacity(batch2_len);
        for i in 0..batch2_len {
            batch2.push(
                prov.seal_entry(&format!("project-secrets/b2-{i}.secret"), b"v", None, now)
                    .unwrap(),
            );
        }
        assert!(fs.write_merged_sync(&batch2).is_err());
        // Directory must NOT be locked out and still contains only batch1 files
        assert_eq!(fs.read_all_sync().unwrap().len(), batch1_len);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
