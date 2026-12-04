use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::Mutex;

use argon2::{Algorithm, Argon2, Params, Version};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use chrono::{DateTime, Utc};
use metrodeck_protocol::SyncTier;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305};
use ring::pbkdf2;
use ring::rand::{SecureRandom, SystemRandom};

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
    key_cache: Mutex<HashMap<(String, Vec<u8>, Option<KdfParams>), [u8; 32]>>,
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
            key_cache: Mutex::new(HashMap::new()),
        })
    }

    /// Useful in tests or constrained devices to configure explicit Argon2id parameters.
    pub fn with_params(
        passphrase: impl Into<String>,
        m_cost_kib: u32,
        t_cost: u32,
        p_cost: u32,
    ) -> VaultResult<Self> {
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
        let cache_key = (kdf.to_string(), salt.to_vec(), params.cloned());
        if let Ok(guard) = self.key_cache.lock() {
            if let Some(cached) = guard.get(&cache_key) {
                return Ok(*cached);
            }
        }

        let mut key_bytes = [0u8; 32];
        match kdf {
            "argon2id" => {
                let m = params
                    .and_then(|p| p.m_cost_kib)
                    .unwrap_or(self.m_cost_kib)
                    .max(8);
                let t = params.and_then(|p| p.t_cost).unwrap_or(self.t_cost).max(1);
                let p = params.and_then(|p| p.p_cost).unwrap_or(self.p_cost).max(1);
                let a2_params = Params::new(m, t, p, Some(32))
                    .map_err(|e| VaultError::Crypto(format!("invalid Argon2id params: {e}")))?;
                let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, a2_params);
                argon2
                    .hash_password_into(self.passphrase.as_bytes(), salt, &mut key_bytes)
                    .map_err(|e| VaultError::Crypto(format!("Argon2id derivation failed: {e}")))?;
            }
            "pbkdf2-hmac-sha256" => {
                let iters = params
                    .and_then(|p| p.iterations)
                    .unwrap_or(legacy_iterations)
                    .max(100_000);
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
        let pt = key
            .open_in_place(Nonce::assume_unique_for_key(nonce_arr), Aad::from(aad), &mut buf)
            .map_err(|_| VaultError::AuthenticationFailed)?;
        Ok(pt.to_vec())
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
        let entry_id = entry_id_for_rel_path(rel_path);
        let params = self.default_kdf_params();
        let key_bytes = self.derive_key("argon2id", &self.default_salt, Some(&params), 0)?;
        let aad = format!("metrodeck-vault-entry-v2:{entry_id}");
        let (nonce_bytes, ciphertext) = Self::seal_bytes(&key_bytes, aad.as_bytes(), plaintext)?;

        Ok(EncryptedVaultEntry {
            version: 2,
            entry_id,
            rel_path: rel_path.replace('\\', "/"),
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
        let entry_id = entry_id_for_rel_path(rel_path);
        Ok(EncryptedVaultEntry {
            version: 2,
            entry_id,
            rel_path: rel_path.replace('\\', "/"),
            org_id,
            updated_at,
            deleted: true,
            kdf: "argon2id".into(),
            kdf_params: Some(self.default_kdf_params()),
            cipher: "chacha20-poly1305".into(),
            salt_b64: B64.encode(self.default_salt),
            nonce_b64: String::new(),
            ciphertext_b64: String::new(),
        })
    }

    fn open_entry(&self, entry: &EncryptedVaultEntry) -> VaultResult<Vec<u8>> {
        if entry.deleted {
            return Ok(Vec::new());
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

        let key_bytes = self.derive_key(&entry.kdf, &salt, entry.kdf_params.as_ref(), LEGACY_PBKDF2_ITERATIONS)?;
        let aad = format!("metrodeck-vault-entry-v2:{}", entry.entry_id);
        Self::open_bytes(&key_bytes, aad.as_bytes(), &nonce, &ct)
    }

    fn seal_archive(
        &self,
        entries_json: &[u8],
        entry_count: usize,
        org_id: Option<String>,
    ) -> VaultResult<EncryptedVaultArchive> {
        let params = self.default_kdf_params();
        let key_bytes = self.derive_key("argon2id", &self.default_salt, Some(&params), 0)?;
        let (nonce_bytes, ciphertext) =
            Self::seal_bytes(&key_bytes, b"metrodeck-vault-v2", entries_json)?;

        Ok(EncryptedVaultArchive {
            version: 2,
            org_id,
            kdf: "argon2id".into(),
            kdf_params: Some(params),
            iterations: 0,
            cipher: "chacha20-poly1305".into(),
            salt_b64: B64.encode(self.default_salt),
            nonce_b64: B64.encode(nonce_bytes),
            ciphertext_b64: B64.encode(ciphertext),
            created_at: Utc::now().to_rfc3339(),
            entry_count,
        })
    }

    fn open_archive(&self, archive: &EncryptedVaultArchive) -> VaultResult<Vec<u8>> {
        let salt = B64
            .decode(&archive.salt_b64)
            .map_err(|_| VaultError::InvalidEnvelope("invalid salt base64".into()))?;
        let nonce = B64
            .decode(&archive.nonce_b64)
            .map_err(|_| VaultError::InvalidEnvelope("invalid nonce base64".into()))?;
        let ct = B64
            .decode(&archive.ciphertext_b64)
            .map_err(|_| VaultError::InvalidEnvelope("invalid ciphertext base64".into()))?;

        let key_bytes = self.derive_key(
            &archive.kdf,
            &salt,
            archive.kdf_params.as_ref(),
            archive.iterations.max(100_000),
        )?;

        let aad: &[u8] = if archive.version >= 2 {
            b"metrodeck-vault-v2"
        } else {
            b"auto-entity-vault-v1"
        };
        Self::open_bytes(&key_bytes, aad, &nonce, &ct)
    }
}
