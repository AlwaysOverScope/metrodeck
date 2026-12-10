use std::collections::{HashMap, VecDeque};
use std::num::NonZeroU32;
use std::sync::{Condvar, Mutex, OnceLock};

use argon2::{Algorithm, Argon2, Params, Version};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use chrono::{DateTime, Utc};
use metrodeck_protocol::SyncTier;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305};
use ring::pbkdf2;
use ring::rand::{SecureRandom, SystemRandom};
use zeroize::Zeroize;

use crate::envelope::{
    entry_id_for_rel_path, EncryptedVaultArchive, EncryptedVaultEntry, KdfParams,
};
use crate::{VaultError, VaultResult};

/// 32 MiB memory-hard Argon2id cost — fast enough for Android phones (~40ms) while
/// heavily resisting offline GPU cracking.
pub const DEFAULT_ARGON2_M_COST_KIB: u32 = 32 * 1024;
pub const DEFAULT_ARGON2_T_COST: u32 = 3;
pub const DEFAULT_ARGON2_P_COST: u32 = 1;
pub const LEGACY_PBKDF2_ITERATIONS: u32 = 210_000;

/// Strict upper bounds on KDF parameters to prevent memory/CPU exhaustion DoS
/// from maliciously crafted untrusted envelopes.
pub const MAX_ARGON2_M_COST_KIB: u32 = 256 * 1024; // 256 MiB
pub const MAX_ARGON2_T_COST: u32 = 10;
pub const MAX_ARGON2_P_COST: u32 = 8;
pub const MIN_PBKDF2_ITERATIONS: u32 = 100_000;
pub const MAX_PBKDF2_ITERATIONS: u32 = 2_000_000;

/// Maximum number of derived keys held in the in-memory `key_cache`.
pub const MAX_KEY_CACHE_ENTRIES: usize = 32;

pub(crate) const TOMBSTONE_PLAINTEXT_V3: &[u8] = b"metrodeck-vault-tombstone-v3";

type KeyCacheKey = (String, Vec<u8>, Option<KdfParams>);

struct BoundedKeyCache {
    entries: HashMap<KeyCacheKey, [u8; 32]>,
    order: VecDeque<KeyCacheKey>,
    max_entries: usize,
}

impl BoundedKeyCache {
    fn new(max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            max_entries: max_entries.max(1),
        }
    }

    fn get(&self, key: &KeyCacheKey) -> Option<[u8; 32]> {
        self.entries.get(key).copied()
    }

    fn insert(&mut self, key: KeyCacheKey, val: [u8; 32]) {
        if let Some(slot) = self.entries.get_mut(&key) {
            *slot = val;
            return;
        }
        while self.entries.len() >= self.max_entries {
            if let Some(oldest) = self.order.pop_front() {
                if let Some(mut evicted) = self.entries.remove(&oldest) {
                    evicted.zeroize();
                }
            } else {
                break;
            }
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, val);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

impl Drop for BoundedKeyCache {
    fn drop(&mut self) {
        for (_, mut val) in self.entries.drain() {
            val.zeroize();
        }
        self.order.clear();
    }
}

/// Maximum concurrent Argon2id derivations process-wide to prevent memory exhaustion DoS.
const MAX_CONCURRENT_ARGON2: usize = 2;

struct Argon2ConcurrencyGate {
    active: Mutex<usize>,
    cv: Condvar,
}

struct Argon2Permit<'a>(&'a Argon2ConcurrencyGate);

impl Drop for Argon2Permit<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.0.active.lock() {
            *guard = guard.saturating_sub(1);
            self.0.cv.notify_one();
        }
    }
}

fn acquire_argon2_permit() -> Argon2Permit<'static> {
    static GATE: OnceLock<Argon2ConcurrencyGate> = OnceLock::new();
    let gate = GATE.get_or_init(|| Argon2ConcurrencyGate {
        active: Mutex::new(0),
        cv: Condvar::new(),
    });
    let mut guard = gate.active.lock().unwrap_or_else(|e| e.into_inner());
    while *guard >= MAX_CONCURRENT_ARGON2 {
        guard = gate.cv.wait(guard).unwrap_or_else(|e| e.into_inner());
    }
    *guard += 1;
    Argon2Permit(gate)
}

/// Build length-prefixed canonical v3 AAD binding all security-relevant envelope metadata:
/// `version`, `entry_id`, `rel_path`, `org_id_present`, `org_id`, `updated_at`, and `deleted`.
fn entry_aad_v3(
    version: u8,
    entry_id: &str,
    rel_path: &str,
    org_id: Option<&str>,
    updated_at: DateTime<Utc>,
    deleted: bool,
) -> Vec<u8> {
    let ver = version.to_string();
    let org_present = if org_id.is_some() { "1" } else { "0" };
    let org = org_id.unwrap_or("");
    let ts = updated_at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
    let del = if deleted { "1" } else { "0" };
    let mut aad = Vec::with_capacity(
        72 + ver.len() + entry_id.len() + rel_path.len() + org.len() + ts.len(),
    );
    aad.extend_from_slice(b"metrodeck-vault-entry-v3");
    for field in [ver.as_str(), entry_id, rel_path, org_present, org, ts.as_str(), del] {
        aad.extend_from_slice(&(field.len() as u32).to_be_bytes());
        aad.extend_from_slice(field.as_bytes());
    }
    aad
}

/// Build length-prefixed canonical v3 AAD for encrypted archives, binding:
/// `(version, org_id_present, org_id, created_at, entry_count)`.
pub(crate) fn archive_aad_v3(
    domain: &[u8],
    version: u8,
    org_id: Option<&str>,
    created_at: &str,
    entry_count: usize,
) -> Vec<u8> {
    let ver = version.to_string();
    let org_present = if org_id.is_some() { "1" } else { "0" };
    let org = org_id.unwrap_or("");
    let count = entry_count.to_string();
    let mut aad = Vec::with_capacity(
        domain.len() + 32 + ver.len() + org.len() + created_at.len() + count.len(),
    );
    aad.extend_from_slice(domain);
    for field in [ver.as_str(), org_present, org, created_at, count.as_str()] {
        aad.extend_from_slice(&(field.len() as u32).to_be_bytes());
        aad.extend_from_slice(field.as_bytes());
    }
    aad
}

/// Pluggable encryption engine trait.
///
/// - Tier 1 / Tier 2 built-in: `PassphraseArgon2Provider` (Argon2id + ChaCha20-Poly1305).
/// - Tier 3 Enterprise plugin: swap in AWS/GCP/Azure KMS or HSM envelope key wrapping.
pub trait VaultCryptoProvider: Send + Sync {
    fn provider_id(&self) -> &'static str;
    fn tier(&self) -> SyncTier;

    fn seal_entry(
        &self,
        rel_path: &str,
        plaintext: &[u8],
        org_id: Option<String>,
        updated_at: DateTime<Utc>,
    ) -> VaultResult<EncryptedVaultEntry>;

    fn seal_tombstone(
        &self,
        rel_path: &str,
        org_id: Option<String>,
        updated_at: DateTime<Utc>,
    ) -> VaultResult<EncryptedVaultEntry>;

    fn open_entry(&self, entry: &EncryptedVaultEntry) -> VaultResult<Vec<u8>>;

    fn seal_archive(
        &self,
        entries_json: &[u8],
        entry_count: usize,
        org_id: Option<String>,
    ) -> VaultResult<EncryptedVaultArchive>;

    fn open_archive(&self, archive: &EncryptedVaultArchive) -> VaultResult<Vec<u8>>;
}

/// Default MetroDeck E2EE crypto provider: Argon2id KDF + ChaCha20-Poly1305 AEAD,
/// with an in-memory per-salt key cache so encrypting/decrypting dozens of per-secret
/// envelopes in one batch runs in ~40ms total, plus automatic v1 PBKDF2 unlock support.
pub struct PassphraseArgon2Provider {
    passphrase: String,
    default_salt: [u8; 16],
    m_cost_kib: u32,
    t_cost: u32,
    p_cost: u32,
    key_cache: Mutex<BoundedKeyCache>,
}

impl Drop for PassphraseArgon2Provider {
    fn drop(&mut self) {
        self.passphrase.zeroize();
        self.default_salt.zeroize();
        if let Ok(mut guard) = self.key_cache.lock() {
            for (_, mut val) in guard.entries.drain() {
                val.zeroize();
            }
            guard.order.clear();
        }
    }
}

impl PassphraseArgon2Provider {
    pub fn new(passphrase: impl Into<String>) -> VaultResult<Self> {
        let mut default_salt = [0u8; 16];
        SystemRandom::new()
            .fill(&mut default_salt)
            .map_err(|_| VaultError::Crypto("RNG failure generating vault salt".into()))?;
        Ok(Self {
            passphrase: passphrase.into(),
            default_salt,
            m_cost_kib: DEFAULT_ARGON2_M_COST_KIB,
            t_cost: DEFAULT_ARGON2_T_COST,
            p_cost: DEFAULT_ARGON2_P_COST,
            key_cache: Mutex::new(BoundedKeyCache::new(MAX_KEY_CACHE_ENTRIES)),
        })
    }

    /// Useful in tests or constrained devices to configure explicit Argon2id parameters.
    pub fn with_params(
        passphrase: impl Into<String>,
        m_cost_kib: u32,
        t_cost: u32,
        p_cost: u32,
    ) -> VaultResult<Self> {
        if !(8..=MAX_ARGON2_M_COST_KIB).contains(&m_cost_kib) {
            return Err(VaultError::Crypto(format!(
                "Argon2id m_cost_kib {m_cost_kib} out of bounds (8..={MAX_ARGON2_M_COST_KIB})"
            )));
        }
        if !(1..=MAX_ARGON2_T_COST).contains(&t_cost) {
            return Err(VaultError::Crypto(format!(
                "Argon2id t_cost {t_cost} out of bounds (1..={MAX_ARGON2_T_COST})"
            )));
        }
        if !(1..=MAX_ARGON2_P_COST).contains(&p_cost) {
            return Err(VaultError::Crypto(format!(
                "Argon2id p_cost {p_cost} out of bounds (1..={MAX_ARGON2_P_COST})"
            )));
        }
        let mut p = Self::new(passphrase)?;
        p.m_cost_kib = m_cost_kib;
        p.t_cost = t_cost;
        p.p_cost = p_cost;
        Ok(p)
    }

    fn default_kdf_params(&self) -> KdfParams {
        KdfParams {
            m_cost_kib: Some(self.m_cost_kib),
            t_cost: Some(self.t_cost),
            p_cost: Some(self.p_cost),
            iterations: None,
        }
    }

    fn derive_key(
        &self,
        kdf: &str,
        salt: &[u8],
        params: Option<&KdfParams>,
        legacy_iterations: u32,
    ) -> VaultResult<[u8; 32]> {
        if salt.len() < 8 || salt.len() > 64 {
            return Err(VaultError::InvalidEnvelope(format!(
                "invalid KDF salt length {}",
                salt.len()
            )));
        }

        let cache_key = (kdf.to_string(), salt.to_vec(), params.cloned());
        if let Ok(guard) = self.key_cache.lock() {
            if let Some(cached) = guard.get(&cache_key) {
                return Ok(cached);
            }
        }

        let mut key_bytes = [0u8; 32];
        match kdf {
            "argon2id" => {
                let m = params.and_then(|p| p.m_cost_kib).unwrap_or(self.m_cost_kib);
                let t = params.and_then(|p| p.t_cost).unwrap_or(self.t_cost);
                let p = params.and_then(|p| p.p_cost).unwrap_or(self.p_cost);
                if !(8..=MAX_ARGON2_M_COST_KIB).contains(&m) {
                    return Err(VaultError::InvalidEnvelope(format!(
                        "Argon2id m_cost_kib {m} exceeds allowed bounds (8..={MAX_ARGON2_M_COST_KIB})"
                    )));
                }
                if !(1..=MAX_ARGON2_T_COST).contains(&t) {
                    return Err(VaultError::InvalidEnvelope(format!(
                        "Argon2id t_cost {t} exceeds allowed bounds (1..={MAX_ARGON2_T_COST})"
                    )));
                }
                if !(1..=MAX_ARGON2_P_COST).contains(&p) {
                    return Err(VaultError::InvalidEnvelope(format!(
                        "Argon2id p_cost {p} exceeds allowed bounds (1..={MAX_ARGON2_P_COST})"
                    )));
                }
                let a2_params = Params::new(m, t, p, Some(32))
                    .map_err(|e| VaultError::Crypto(format!("invalid Argon2id params: {e}")))?;
                let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, a2_params);
                let _permit = acquire_argon2_permit();
                argon2
                    .hash_password_into(self.passphrase.as_bytes(), salt, &mut key_bytes)
                    .map_err(|e| VaultError::Crypto(format!("Argon2id derivation failed: {e}")))?;
            }
            "pbkdf2-hmac-sha256" => {
                let iters = params.and_then(|p| p.iterations).unwrap_or(legacy_iterations);
                if !(MIN_PBKDF2_ITERATIONS..=MAX_PBKDF2_ITERATIONS).contains(&iters) {
                    return Err(VaultError::InvalidEnvelope(format!(
                        "PBKDF2 iterations {iters} outside allowed bounds ({MIN_PBKDF2_ITERATIONS}..={MAX_PBKDF2_ITERATIONS})"
                    )));
                }
                pbkdf2::derive(
                    pbkdf2::PBKDF2_HMAC_SHA256,
                    NonZeroU32::new(iters).unwrap(),
                    salt,
                    self.passphrase.as_bytes(),
                    &mut key_bytes,
                );
            }
            other => {
                return Err(VaultError::InvalidEnvelope(format!(
                    "unsupported KDF '{other}'"
                )));
            }
        }

        if let Ok(mut guard) = self.key_cache.lock() {
            guard.insert(cache_key, key_bytes);
        }
        Ok(key_bytes)
    }

    fn seal_bytes(key_bytes: &[u8; 32], aad: &[u8], plaintext: &[u8]) -> VaultResult<([u8; 12], Vec<u8>)> {
        let mut nonce_bytes = [0u8; 12];
        SystemRandom::new()
            .fill(&mut nonce_bytes)
            .map_err(|_| VaultError::Crypto("RNG failure generating nonce".into()))?;
        let unbound = UnboundKey::new(&CHACHA20_POLY1305, key_bytes)
            .map_err(|_| VaultError::Crypto("failed to init ChaCha20-Poly1305 key".into()))?;
        let key = LessSafeKey::new(unbound);
        let mut in_out = plaintext.to_vec();
        key.seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(aad),
            &mut in_out,
        )
        .map_err(|_| VaultError::Crypto("AEAD seal failed".into()))?;
        Ok((nonce_bytes, in_out))
    }

    fn open_bytes(
        key_bytes: &[u8; 32],
        aad: &[u8],
        nonce_vec: &[u8],
        ciphertext: &[u8],
    ) -> VaultResult<Vec<u8>> {
        if nonce_vec.len() != 12 {
            return Err(VaultError::InvalidEnvelope("invalid nonce length".into()));
        }
        let mut nonce_arr = [0u8; 12];
        nonce_arr.copy_from_slice(nonce_vec);
        let unbound = UnboundKey::new(&CHACHA20_POLY1305, key_bytes)
            .map_err(|_| VaultError::Crypto("failed to init decrypt key".into()))?;
        let key = LessSafeKey::new(unbound);
        let mut buf = ciphertext.to_vec();
        let res = match key.open_in_place(
            Nonce::assume_unique_for_key(nonce_arr),
            Aad::from(aad),
            &mut buf,
        ) {
            Ok(pt) => Ok(pt.to_vec()),
            Err(_) => Err(VaultError::AuthenticationFailed),
        };
        buf.zeroize();
        res
    }
}

impl VaultCryptoProvider for PassphraseArgon2Provider {
    fn provider_id(&self) -> &'static str {
        "passphrase_argon2id_chacha20poly1305"
    }

    fn tier(&self) -> SyncTier {
        SyncTier::Tier2Hosted
    }

    fn seal_entry(
        &self,
        rel_path: &str,
        plaintext: &[u8],
        org_id: Option<String>,
        updated_at: DateTime<Utc>,
    ) -> VaultResult<EncryptedVaultEntry> {
        let normalized = rel_path.replace('\\', "/");
        let entry_id = entry_id_for_rel_path(&normalized);
        let params = self.default_kdf_params();
        let mut key_bytes = self.derive_key("argon2id", &self.default_salt, Some(&params), 0)?;
        let aad = entry_aad_v3(3, &entry_id, &normalized, org_id.as_deref(), updated_at, false);
        let sealed = Self::seal_bytes(&key_bytes, &aad, plaintext);
        key_bytes.zeroize();
        let (nonce_bytes, ciphertext) = sealed?;

        Ok(EncryptedVaultEntry {
            version: 3,
            entry_id,
            rel_path: normalized,
            org_id,
            updated_at,
            deleted: false,
            kdf: "argon2id".into(),
            kdf_params: Some(params),
            cipher: "chacha20-poly1305".into(),
            salt_b64: B64.encode(self.default_salt),
            nonce_b64: B64.encode(nonce_bytes),
            ciphertext_b64: B64.encode(ciphertext),
        })
    }

    fn seal_tombstone(
        &self,
        rel_path: &str,
        org_id: Option<String>,
        updated_at: DateTime<Utc>,
    ) -> VaultResult<EncryptedVaultEntry> {
        let normalized = rel_path.replace('\\', "/");
        let entry_id = entry_id_for_rel_path(&normalized);
        let params = self.default_kdf_params();
        let mut key_bytes = self.derive_key("argon2id", &self.default_salt, Some(&params), 0)?;
        let aad = entry_aad_v3(3, &entry_id, &normalized, org_id.as_deref(), updated_at, true);
        let sealed = Self::seal_bytes(&key_bytes, &aad, TOMBSTONE_PLAINTEXT_V3);
        key_bytes.zeroize();
        let (nonce_bytes, ciphertext) = sealed?;

        Ok(EncryptedVaultEntry {
            version: 3,
            entry_id,
            rel_path: normalized,
            org_id,
            updated_at,
            deleted: true,
            kdf: "argon2id".into(),
            kdf_params: Some(params),
            cipher: "chacha20-poly1305".into(),
            salt_b64: B64.encode(self.default_salt),
            nonce_b64: B64.encode(nonce_bytes),
            ciphertext_b64: B64.encode(ciphertext),
        })
    }

    fn open_entry(&self, entry: &EncryptedVaultEntry) -> VaultResult<Vec<u8>> {
        if entry.version < 2 {
            return Err(VaultError::InvalidEnvelope(format!(
                "unsupported vault entry version {}",
                entry.version
            )));
        }

        if entry.cipher != "chacha20-poly1305" {
            return Err(VaultError::InvalidEnvelope(format!(
                "unsupported cipher '{}'",
                entry.cipher
            )));
        }

        if entry.deleted && entry.version < 3 {
            return Err(VaultError::InvalidEnvelope(
                "unauthenticated legacy v2 tombstones are rejected".into(),
            ));
        }

        // Unconditionally bind entry_id to rel_path for all versions (prevents path-swap attacks).
        let expected_id = entry_id_for_rel_path(&entry.rel_path);
        if expected_id != entry.entry_id {
            return Err(VaultError::AuthenticationFailed);
        }

        let salt = B64
            .decode(&entry.salt_b64)
            .map_err(|_| VaultError::InvalidEnvelope("invalid entry salt base64".into()))?;
        let nonce = B64
            .decode(&entry.nonce_b64)
            .map_err(|_| VaultError::InvalidEnvelope("invalid entry nonce base64".into()))?;
        let ct = B64
            .decode(&entry.ciphertext_b64)
            .map_err(|_| VaultError::InvalidEnvelope("invalid entry ciphertext base64".into()))?;

        let mut key_bytes = self.derive_key(
            &entry.kdf,
            &salt,
            entry.kdf_params.as_ref(),
            LEGACY_PBKDF2_ITERATIONS,
        )?;

        let result = if entry.version >= 3 {
            let aad = entry_aad_v3(
                entry.version,
                &entry.entry_id,
                &entry.rel_path,
                entry.org_id.as_deref(),
                entry.updated_at,
                entry.deleted,
            );
            let pt = Self::open_bytes(&key_bytes, &aad, &nonce, &ct)?;
            if entry.deleted {
                if pt.as_slice() != TOMBSTONE_PLAINTEXT_V3 {
                    return Err(VaultError::AuthenticationFailed);
                }
                Ok(Vec::new())
            } else {
                Ok(pt)
            }
        } else {
            // Backward-compatible decryption of existing v2 non-tombstone envelopes.
            let aad = format!("metrodeck-vault-entry-v2:{}", entry.entry_id);
            Self::open_bytes(&key_bytes, aad.as_bytes(), &nonce, &ct)
        };
        key_bytes.zeroize();
        result
    }

    fn seal_archive(
        &self,
        entries_json: &[u8],
        entry_count: usize,
        org_id: Option<String>,
    ) -> VaultResult<EncryptedVaultArchive> {
        let params = self.default_kdf_params();
        let created_at = Utc::now().to_rfc3339();
        let aad = archive_aad_v3(
            b"metrodeck-vault-archive-v3",
            3,
            org_id.as_deref(),
            &created_at,
            entry_count,
        );
        let mut key_bytes = self.derive_key("argon2id", &self.default_salt, Some(&params), 0)?;
        let sealed = Self::seal_bytes(&key_bytes, &aad, entries_json);
        key_bytes.zeroize();
        let (nonce_bytes, ciphertext) = sealed?;

        Ok(EncryptedVaultArchive {
            version: 3,
            org_id,
            kdf: "argon2id".into(),
            kdf_params: Some(params),
            iterations: 0,
            cipher: "chacha20-poly1305".into(),
            salt_b64: B64.encode(self.default_salt),
            nonce_b64: B64.encode(nonce_bytes),
            ciphertext_b64: B64.encode(ciphertext),
            created_at,
            entry_count,
        })
    }

    fn open_archive(&self, archive: &EncryptedVaultArchive) -> VaultResult<Vec<u8>> {
        if archive.cipher != "chacha20-poly1305" {
            return Err(VaultError::InvalidEnvelope(format!(
                "unsupported cipher '{}'",
                archive.cipher
            )));
        }
        let salt = B64
            .decode(&archive.salt_b64)
            .map_err(|_| VaultError::InvalidEnvelope("invalid salt base64".into()))?;
        let nonce = B64
            .decode(&archive.nonce_b64)
            .map_err(|_| VaultError::InvalidEnvelope("invalid nonce base64".into()))?;
        let ct = B64
            .decode(&archive.ciphertext_b64)
            .map_err(|_| VaultError::InvalidEnvelope("invalid ciphertext base64".into()))?;

        let mut key_bytes = self.derive_key(
            &archive.kdf,
            &salt,
            archive.kdf_params.as_ref(),
            archive.iterations.max(100_000),
        )?;

        let aad_buf: Vec<u8> = if archive.version >= 3 {
            archive_aad_v3(
                b"metrodeck-vault-archive-v3",
                archive.version,
                archive.org_id.as_deref(),
                &archive.created_at,
                archive.entry_count,
            )
        } else if archive.version == 2 {
            b"metrodeck-vault-v2".to_vec()
        } else {
            b"metrodeck-vault-v1".to_vec()
        };
        let res = Self::open_bytes(&key_bytes, &aad_buf, &nonce, &ct);
        key_bytes.zeroize();
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v3_entry_binds_all_metadata_and_detects_tampering() {
        let prov = PassphraseArgon2Provider::with_params("vault-pass", 8192, 1, 1).unwrap();
        let now = Utc::now();
        let entry = prov
            .seal_entry("project-secrets/api.secret", b"sk-live-123", Some("org-1".into()), now)
            .unwrap();
        assert_eq!(entry.version, 3);
        assert_eq!(prov.open_entry(&entry).unwrap(), b"sk-live-123");

        // Tampering rel_path fails
        let mut bad_path = entry.clone();
        bad_path.rel_path = "project-secrets/other.secret".into();
        assert!(prov.open_entry(&bad_path).is_err());

        // Tampering updated_at (rollback/LWW attack) fails
        let mut bad_ts = entry.clone();
        bad_ts.updated_at = now + chrono::Duration::seconds(60);
        assert!(prov.open_entry(&bad_ts).is_err());

        // Tampering org_id fails
        let mut bad_org = entry.clone();
        bad_org.org_id = Some("org-2".into());
        assert!(prov.open_entry(&bad_org).is_err());

        // Flipping deleted flag fails
        let mut bad_del = entry.clone();
        bad_del.deleted = true;
        assert!(prov.open_entry(&bad_del).is_err());

        // Tampering version fails
        let mut bad_ver = entry.clone();
        bad_ver.version = 4;
        assert!(prov.open_entry(&bad_ver).is_err());

        // v3 archive binds (version, org_id_present, org_id, created_at, entry_count)
        let arch = prov
            .seal_archive(b"[{\"k\":1}]", 1, Some("org-1".into()))
            .unwrap();
        assert_eq!(arch.version, 3);
        assert_eq!(prov.open_archive(&arch).unwrap(), b"[{\"k\":1}]");

        let mut bad_count = arch.clone();
        bad_count.entry_count = 99;
        assert!(prov.open_archive(&bad_count).is_err());

        let mut bad_created = arch.clone();
        bad_created.created_at = "2020-01-01T00:00:00Z".into();
        assert!(prov.open_archive(&bad_created).is_err());

        let mut bad_org_arch = arch.clone();
        bad_org_arch.org_id = None;
        assert!(prov.open_archive(&bad_org_arch).is_err());
    }

    #[test]
    fn tombstones_are_aead_authenticated_and_forgeries_rejected() {
        let prov = PassphraseArgon2Provider::with_params("vault-pass", 8192, 1, 1).unwrap();
        let wrong = PassphraseArgon2Provider::with_params("wrong-pass", 8192, 1, 1).unwrap();
        let now = Utc::now();

        let tomb = prov
            .seal_tombstone("project-secrets/deleted.secret", Some("org-1".into()), now)
            .unwrap();
        assert_eq!(tomb.version, 3);
        assert!(tomb.deleted);
        assert!(!tomb.nonce_b64.is_empty());
        assert!(!tomb.ciphertext_b64.is_empty());

        // Valid tombstone authenticates cleanly
        assert_eq!(prov.open_entry(&tomb).unwrap(), Vec::<u8>::new());
        // Wrong passphrase cannot verify tombstone
        assert!(wrong.open_entry(&tomb).is_err());

        // Tampering tombstone timestamp fails
        let mut forged_ts = tomb.clone();
        forged_ts.updated_at = now + chrono::Duration::hours(1);
        assert!(prov.open_entry(&forged_ts).is_err());

        // Forged v2 unauthenticated tombstone (empty nonce/ct) is rejected
        let mut forged_v2 = tomb;
        forged_v2.version = 2;
        forged_v2.nonce_b64 = String::new();
        forged_v2.ciphertext_b64 = String::new();
        assert!(prov.open_entry(&forged_v2).is_err());
    }

    #[test]
    fn legacy_v2_non_tombstone_envelopes_remain_decryptable() {
        let prov = PassphraseArgon2Provider::with_params("legacy-pass", 8192, 1, 1).unwrap();
        let params = prov.default_kdf_params();
        let key = prov
            .derive_key("argon2id", &prov.default_salt, Some(&params), 0)
            .unwrap();
        let rel_path = "project-secrets/legacy.secret";
        let entry_id = entry_id_for_rel_path(rel_path);
        let aad = format!("metrodeck-vault-entry-v2:{entry_id}");
        let (nonce, ct) = PassphraseArgon2Provider::seal_bytes(&key, aad.as_bytes(), b"legacy-val").unwrap();

        let legacy = EncryptedVaultEntry {
            version: 2,
            entry_id,
            rel_path: rel_path.into(),
            org_id: None,
            updated_at: Utc::now(),
            deleted: false,
            kdf: "argon2id".into(),
            kdf_params: Some(params),
            cipher: "chacha20-poly1305".into(),
            salt_b64: B64.encode(prov.default_salt),
            nonce_b64: B64.encode(nonce),
            ciphertext_b64: B64.encode(ct),
        };
        assert_eq!(prov.open_entry(&legacy).unwrap(), b"legacy-val");
    }

    #[test]
    fn kdf_upper_bounds_and_key_cache_cap_enforced() {
        assert!(PassphraseArgon2Provider::with_params("pw", MAX_ARGON2_M_COST_KIB + 1, 1, 1).is_err());
        assert!(PassphraseArgon2Provider::with_params("pw", 8192, MAX_ARGON2_T_COST + 1, 1).is_err());
        assert!(PassphraseArgon2Provider::with_params("pw", 8192, 1, MAX_ARGON2_P_COST + 1).is_err());

        let prov = PassphraseArgon2Provider::with_params("pw", 8192, 1, 1).unwrap();
        let malicious_params = KdfParams {
            m_cost_kib: Some(1024 * 1024), // 1 GiB DoS attempt
            t_cost: Some(1),
            p_cost: Some(1),
            iterations: None,
        };
        assert!(prov
            .derive_key("argon2id", &[1u8; 16], Some(&malicious_params), 0)
            .is_err());

        // Populate more than MAX_KEY_CACHE_ENTRIES distinct salts and verify bounded size
        let tiny_params = KdfParams {
            m_cost_kib: Some(8),
            t_cost: Some(1),
            p_cost: Some(1),
            iterations: None,
        };
        for i in 0..(MAX_KEY_CACHE_ENTRIES + 10) {
            let mut salt = [0u8; 16];
            salt[..8].copy_from_slice(&(i as u64).to_be_bytes());
            let _ = prov
                .derive_key("argon2id", &salt, Some(&tiny_params), 0)
                .unwrap();
        }
        let cache_len = prov.key_cache.lock().unwrap().len();
        assert_eq!(cache_len, MAX_KEY_CACHE_ENTRIES);
    }
}
