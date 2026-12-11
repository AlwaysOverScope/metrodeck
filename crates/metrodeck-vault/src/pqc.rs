//! Pure-Rust Post-Quantum Cryptography (PQC) primitives for MetroDeck.
//!
//! Zero C / `cmake` / `aws-lc-rs` build dependencies — compiles cleanly across
//! Linux (`x86_64`, `aarch64`), macOS (`aarch64`), Windows MSVC, and Android NDK:
//!
//! 1. **Hybrid Post-Quantum TLS 1.3 Key Exchange (`X25519MLKEM768` & `SECP256R1MLKEM768`)**
//!    - Implements NIST FIPS 203 ML-KEM-768 (`fips203`) composed with `ring`'s X25519/P-256
//!      as a `rustls::crypto::SupportedKxGroup` matching `draft-ietf-tls-ecdhe-mlkem`.
//!    - Installs onto `rustls::crypto::ring::default_provider()` with `X25519MLKEM768` first,
//!      protecting all outbound HTTPS (`reqwest`) and native daemon TLS 1.3 listeners against
//!      Harvest-Now-Decrypt-Later (HNDL) quantum attacks while sending a classical fallback key
//!      share in the initial `ClientHello` (zero extra HRR round trips against legacy servers).
//! 2. **Hybrid Post-Quantum Digital Signatures (`Ed25519 + ML-DSA-65`, NIST FIPS 204)**
//!    - Dual-signature scheme requiring BOTH Ed25519 (`ring`) and ML-DSA-65 (`fips204`) to
//!      verify for release binary signing and high-assurance artifact attestation.
//!    - Standalone `verify_ml_dsa_65` / `verify_ml_dsa_87` helpers for crypto-agile OIDC JWTs.
//! 3. **Hybrid Post-Quantum Asymmetric Vault Envelope (`HybridPqEnvelopeProvider`)**
//!    - `X25519 + ML-KEM-768` -> `HKDF-SHA256` -> 256-bit `ChaCha20-Poly1305` implementing
//!      [`VaultCryptoProvider`] for multi-device, team, and Tier-3 enterprise secret sharing.

use std::path::Path;
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use chrono::{DateTime, Utc};
use fips203::ml_kem_768;
use fips203::traits::{Decaps as _, Encaps as _, KeyGen as KemKeyGen, SerDes as KemSerDes};
use fips204::traits::{KeyGen as DsaKeyGen, SerDes as DsaSerDes, Signer as _, Verifier as _};
use fips204::{ml_dsa_65, ml_dsa_87};
use metrodeck_protocol::SyncTier;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305};
use ring::hkdf::{self, HKDF_SHA256};
use ring::rand::{SecureRandom as _, SystemRandom};
use ring::signature::{Ed25519KeyPair, KeyPair as _, UnparsedPublicKey, ED25519};
use rustls::crypto::{
    ActiveKeyExchange, CompletedKeyExchange, CryptoProvider, SharedSecret, SupportedKxGroup,
};
use rustls::ffdhe_groups::FfdheGroup;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{Error as TlsError, NamedGroup, PeerMisbehaved, ProtocolVersion};
use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret as X25519StaticSecret};
use zeroize::{Zeroize, Zeroizing};

use crate::crypto::{archive_aad_v3, VaultCryptoProvider, TOMBSTONE_PLAINTEXT_V3};
use crate::envelope::{entry_id_for_rel_path, EncryptedVaultArchive, EncryptedVaultEntry};
use crate::{VaultError, VaultResult};

// =============================================================================
// 1. Pure-Rust Hybrid Post-Quantum TLS 1.3 Key Exchange (`X25519MLKEM768`)
// =============================================================================

const INVALID_KEY_SHARE: TlsError = TlsError::PeerMisbehaved(PeerMisbehaved::InvalidKeyShare);
const X25519_SHARE_LEN: usize = 32;
const SECP256R1_SHARE_LEN: usize = 65;

#[derive(Debug)]
struct MlKem768KxGroup;

struct ActiveMlKem768 {
    decaps_key: ml_kem_768::DecapsKey,
    encaps_key_bytes: Vec<u8>,
}

impl SupportedKxGroup for MlKem768KxGroup {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, TlsError> {
        let (ek, dk) = ml_kem_768::KG::try_keygen()
            .map_err(|_| TlsError::General("ML-KEM-768 keygen RNG failure".into()))?;
        Ok(Box::new(ActiveMlKem768 {
            decaps_key: dk,
            encaps_key_bytes: ek.into_bytes().to_vec(),
        }))
    }

    fn start_and_complete(&self, client_share: &[u8]) -> Result<CompletedKeyExchange, TlsError> {
        let ek_arr: [u8; ml_kem_768::EK_LEN] =
            client_share.try_into().map_err(|_| INVALID_KEY_SHARE)?;
        let ek = ml_kem_768::EncapsKey::try_from_bytes(ek_arr).map_err(|_| INVALID_KEY_SHARE)?;
        let (ssk, ct) = ek
            .try_encaps()
            .map_err(|_| TlsError::General("ML-KEM-768 encaps RNG failure".into()))?;
        let mut ssk_bytes = ssk.into_bytes();
        let secret = SharedSecret::from(ssk_bytes.as_slice());
        ssk_bytes.zeroize();
        Ok(CompletedKeyExchange {
            group: NamedGroup::MLKEM768,
            pub_key: ct.into_bytes().to_vec(),
            secret,
        })
    }

    fn ffdhe_group(&self) -> Option<FfdheGroup<'static>> {
        None
    }

    fn name(&self) -> NamedGroup {
        NamedGroup::MLKEM768
    }

    fn usable_for_version(&self, version: ProtocolVersion) -> bool {
        version == ProtocolVersion::TLSv1_3
    }
}

impl ActiveKeyExchange for ActiveMlKem768 {
    fn complete(self: Box<Self>, peer_pub_key: &[u8]) -> Result<SharedSecret, TlsError> {
        let ct_arr: [u8; ml_kem_768::CT_LEN] =
            peer_pub_key.try_into().map_err(|_| INVALID_KEY_SHARE)?;
        let ct = ml_kem_768::CipherText::try_from_bytes(ct_arr).map_err(|_| INVALID_KEY_SHARE)?;
        let ssk = self
            .decaps_key
            .try_decaps(&ct)
            .map_err(|_| INVALID_KEY_SHARE)?;
        let mut ssk_bytes = ssk.into_bytes();
        let secret = SharedSecret::from(ssk_bytes.as_slice());
        ssk_bytes.zeroize();
        Ok(secret)
    }

    fn pub_key(&self) -> &[u8] {
        &self.encaps_key_bytes
    }

    fn ffdhe_group(&self) -> Option<FfdheGroup<'static>> {
        None
    }

    fn group(&self) -> NamedGroup {
        NamedGroup::MLKEM768
    }
}

#[derive(Clone, Copy, Debug)]
struct HybridLayout {
    classical_share_len: usize,
    pq_client_share_len: usize,
    pq_server_share_len: usize,
    /// Per `draft-ietf-tls-ecdhe-mlkem`:
    /// - `X25519MLKEM768` places ML-KEM-768 FIRST (`post_quantum_first = true`).
    /// - `SecP256r1MLKEM768` places P-256 FIRST (`post_quantum_first = false`).
    post_quantum_first: bool,
}

impl HybridLayout {
    fn split<'a>(&self, share: &'a [u8], pq_len: usize) -> Option<(&'a [u8], &'a [u8])> {
        if share.len() != self.classical_share_len + pq_len {
            return None;
        }
        Some(if self.post_quantum_first {
            share.split_at(pq_len)
        } else {
            let (classical, pq) = share.split_at(self.classical_share_len);
            (pq, classical)
        })
    }

    fn concat(&self, pq: &[u8], classical: &[u8]) -> Vec<u8> {
        if self.post_quantum_first {
            [pq, classical].concat()
        } else {
            [classical, pq].concat()
        }
    }
}

#[derive(Debug)]
struct HybridKxGroup {
    classical: &'static dyn SupportedKxGroup,
    post_quantum: &'static dyn SupportedKxGroup,
    name: NamedGroup,
    layout: HybridLayout,
}

struct ActiveHybridKx {
    classical: Box<dyn ActiveKeyExchange>,
    post_quantum: Box<dyn ActiveKeyExchange>,
    name: NamedGroup,
    layout: HybridLayout,
    combined_pub_key: Vec<u8>,
}

impl SupportedKxGroup for HybridKxGroup {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, TlsError> {
        let classical = self.classical.start()?;
        let post_quantum = self.post_quantum.start()?;
        let combined_pub_key = self
            .layout
            .concat(post_quantum.pub_key(), classical.pub_key());
        Ok(Box::new(ActiveHybridKx {
            classical,
            post_quantum,
            name: self.name,
            layout: self.layout,
            combined_pub_key,
        }))
    }

    fn start_and_complete(&self, client_share: &[u8]) -> Result<CompletedKeyExchange, TlsError> {
        let (pq_share, classical_share) = self
            .layout
            .split(client_share, self.layout.pq_client_share_len)
            .ok_or(INVALID_KEY_SHARE)?;
        let cl = self.classical.start_and_complete(classical_share)?;
        let pq = self.post_quantum.start_and_complete(pq_share)?;
        let combined_pub_key = self.layout.concat(&pq.pub_key, &cl.pub_key);
        let mut combined_secret = self
            .layout
            .concat(pq.secret.secret_bytes(), cl.secret.secret_bytes());
        let secret = SharedSecret::from(combined_secret.as_slice());
        combined_secret.zeroize();
        Ok(CompletedKeyExchange {
            group: self.name,
            pub_key: combined_pub_key,
            secret,
        })
    }

    fn ffdhe_group(&self) -> Option<FfdheGroup<'static>> {
        None
    }

    fn name(&self) -> NamedGroup {
        self.name
    }

    fn usable_for_version(&self, version: ProtocolVersion) -> bool {
        version == ProtocolVersion::TLSv1_3
    }
}

impl ActiveKeyExchange for ActiveHybridKx {
    fn complete(self: Box<Self>, peer_pub_key: &[u8]) -> Result<SharedSecret, TlsError> {
        let (pq_share, classical_share) = self
            .layout
            .split(peer_pub_key, self.layout.pq_server_share_len)
            .ok_or(INVALID_KEY_SHARE)?;
        let cl = self.classical.complete(classical_share)?;
        let pq = self.post_quantum.complete(pq_share)?;
        let mut combined_secret = self.layout.concat(pq.secret_bytes(), cl.secret_bytes());
        let secret = SharedSecret::from(combined_secret.as_slice());
        combined_secret.zeroize();
        Ok(secret)
    }

    fn hybrid_component(&self) -> Option<(NamedGroup, &[u8])> {
        Some((self.classical.group(), self.classical.pub_key()))
    }

    fn complete_hybrid_component(
        self: Box<Self>,
        peer_pub_key: &[u8],
    ) -> Result<SharedSecret, TlsError> {
        self.classical.complete(peer_pub_key)
    }

    fn pub_key(&self) -> &[u8] {
        &self.combined_pub_key
    }

    fn ffdhe_group(&self) -> Option<FfdheGroup<'static>> {
        None
    }

    fn group(&self) -> NamedGroup {
        self.name
    }
}

/// Pure-Rust NIST FIPS 203 ML-KEM-768 standalone TLS 1.3 key exchange group.
pub static MLKEM768: &dyn SupportedKxGroup = &MlKem768KxGroup;

/// Pure-Rust `X25519MLKEM768` (`0x11ec`) hybrid post-quantum TLS 1.3 key exchange group.
///
/// Wire format matches `draft-ietf-tls-ecdhe-mlkem` (interoperable with Cloudflare,
/// Chrome, BoringSSL, OpenSSL 3.5+, and `aws-lc-rs`).
pub static X25519MLKEM768: &dyn SupportedKxGroup = &HybridKxGroup {
    classical: rustls::crypto::ring::kx_group::X25519,
    post_quantum: MLKEM768,
    name: NamedGroup::X25519MLKEM768,
    layout: HybridLayout {
        classical_share_len: X25519_SHARE_LEN,
        pq_client_share_len: ml_kem_768::EK_LEN,
        pq_server_share_len: ml_kem_768::CT_LEN,
        post_quantum_first: true,
    },
};

/// Pure-Rust `SecP256r1MLKEM768` (`0x11eb`) hybrid post-quantum TLS 1.3 key exchange group.
pub static SECP256R1MLKEM768: &dyn SupportedKxGroup = &HybridKxGroup {
    classical: rustls::crypto::ring::kx_group::SECP256R1,
    post_quantum: MLKEM768,
    name: NamedGroup::secp256r1MLKEM768,
    layout: HybridLayout {
        classical_share_len: SECP256R1_SHARE_LEN,
        pq_client_share_len: ml_kem_768::EK_LEN,
        pq_server_share_len: ml_kem_768::CT_LEN,
        post_quantum_first: false,
    },
};

/// Build a `rustls::crypto::CryptoProvider` backed by `ring` with hybrid PQ key exchange
/// (`X25519MLKEM768`, `SecP256r1MLKEM768`) prioritized ahead of classical ECDHE groups.
pub fn pqc_rustls_crypto_provider() -> CryptoProvider {
    #[allow(deprecated)]
    let mut provider = rustls::crypto::ring::default_provider();
    let mut kx_groups: Vec<&'static dyn SupportedKxGroup> =
        Vec::with_capacity(provider.kx_groups.len() + 2);
    kx_groups.push(X25519MLKEM768);
    kx_groups.push(SECP256R1MLKEM768);
    for g in provider.kx_groups {
        if g.name() != NamedGroup::X25519MLKEM768 && g.name() != NamedGroup::secp256r1MLKEM768 {
            kx_groups.push(g);
        }
    }
    provider.kx_groups = kx_groups;
    provider
}

/// Install MetroDeck's hybrid PQ `rustls` `CryptoProvider` as the process-wide default.
///
/// Safe to call multiple times (idempotent). Returns `true` if `X25519MLKEM768` is active
/// as the highest-priority TLS 1.3 key exchange group in the process default provider.
pub fn install_pqc_rustls_provider() -> bool {
    let _ = pqc_rustls_crypto_provider().install_default();
    is_pqc_rustls_provider_active()
}

/// Inspect the active process-default `rustls` `CryptoProvider` and report whether
/// `X25519MLKEM768` is prioritized first.
pub fn is_pqc_rustls_provider_active() -> bool {
    CryptoProvider::get_default()
        .and_then(|p| p.kx_groups.first().map(|g| g.name()))
        == Some(NamedGroup::X25519MLKEM768)
}

/// Return the human-readable names of all configured TLS key exchange groups in preference order.
pub fn active_tls_kx_group_names() -> Vec<String> {
    if let Some(p) = CryptoProvider::get_default() {
        p.kx_groups.iter().map(|g| format!("{:?}", g.name())).collect()
    } else {
        pqc_rustls_crypto_provider()
            .kx_groups
            .iter()
            .map(|g| format!("{:?}", g.name()))
            .collect()
    }
}

/// Load a PEM certificate chain + private key from disk and construct a `rustls::ServerConfig`
/// backed by MetroDeck's hybrid PQ TLS 1.3 provider (`X25519MLKEM768` first).
pub fn load_pqc_tls_server_config(
    cert_path: &Path,
    key_path: &Path,
) -> VaultResult<Arc<rustls::ServerConfig>> {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(cert_path)
        .map_err(|e| VaultError::Crypto(format!("failed reading TLS cert '{}': {e}", cert_path.display())))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| VaultError::Crypto(format!("invalid PEM certificate in '{}': {e}", cert_path.display())))?;
    if certs.is_empty() {
        return Err(VaultError::Crypto(format!(
            "TLS certificate file '{}' contains no certificates",
            cert_path.display()
        )));
    }
    let key = PrivateKeyDer::from_pem_file(key_path).map_err(|e| {
        VaultError::Crypto(format!(
            "failed reading TLS private key '{}': {e}",
            key_path.display()
        ))
    })?;
    let mut cfg = rustls::ServerConfig::builder_with_provider(Arc::new(pqc_rustls_crypto_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|e| VaultError::Crypto(format!("TLS protocol config error: {e}")))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| VaultError::Crypto(format!("invalid TLS cert/key pair: {e}")))?;
    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Arc::new(cfg))
}

// =============================================================================
// 2. Hybrid Post-Quantum Signatures (`Ed25519 + ML-DSA-65`, NIST FIPS 204)
// =============================================================================

/// Domain separation context for MetroDeck hybrid Ed25519 + ML-DSA-65 signatures.
pub const HYBRID_SIG_CONTEXT: &[u8] = b"metrodeck-hybrid-sig-v1";
const HYBRID_PK_PREFIX: &str = "mdk_hpk1:";
const HYBRID_SK_PREFIX: &str = "mdk_hsk1:";
const HYBRID_SIG_PREFIX: &str = "mdk_hsig1:";
const ED25519_PK_LEN: usize = 32;
const ED25519_SIG_LEN: usize = 64;

/// Standalone FIPS 204 ML-DSA-65 verifier (used for crypto-agile OIDC JWTs and artifact checks).
pub fn verify_ml_dsa_65(pk_bytes: &[u8], message: &[u8], sig_bytes: &[u8], ctx: &[u8]) -> bool {
    let Ok(pk_arr) = <[u8; ml_dsa_65::PK_LEN]>::try_from(pk_bytes) else {
        return false;
    };
    let Ok(sig_arr) = <[u8; ml_dsa_65::SIG_LEN]>::try_from(sig_bytes) else {
        return false;
    };
    let Ok(pk) = ml_dsa_65::PublicKey::try_from_bytes(pk_arr) else {
        return false;
    };
    pk.verify(message, &sig_arr, ctx)
}

/// Standalone FIPS 204 ML-DSA-87 verifier (CNSA 2.0 / NIST Level 5 for crypto-agile OIDC JWTs).
pub fn verify_ml_dsa_87(pk_bytes: &[u8], message: &[u8], sig_bytes: &[u8], ctx: &[u8]) -> bool {
    let Ok(pk_arr) = <[u8; ml_dsa_87::PK_LEN]>::try_from(pk_bytes) else {
        return false;
    };
    let Ok(sig_arr) = <[u8; ml_dsa_87::SIG_LEN]>::try_from(sig_bytes) else {
        return false;
    };
    let Ok(pk) = ml_dsa_87::PublicKey::try_from_bytes(pk_arr) else {
        return false;
    };
    pk.verify(message, &sig_arr, ctx)
}

/// Public verifying key for MetroDeck's hybrid `Ed25519 + ML-DSA-65` signature scheme.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HybridVerifyingKey {
    pub ed25519_pk: [u8; ED25519_PK_LEN],
    pub ml_dsa_65_pk: Vec<u8>,
}

impl HybridVerifyingKey {
    /// Encode as a portable `mdk_hpk1:<base64>` string for release configs & manifests.
    pub fn to_encoded(&self) -> String {
        let mut raw = Vec::with_capacity(ED25519_PK_LEN + self.ml_dsa_65_pk.len());
        raw.extend_from_slice(&self.ed25519_pk);
        raw.extend_from_slice(&self.ml_dsa_65_pk);
        format!("{HYBRID_PK_PREFIX}{}", B64.encode(raw))
    }

    /// Parse a `mdk_hpk1:<base64>` verifying key string.
    pub fn from_encoded(encoded: &str) -> VaultResult<Self> {
        let b64 = encoded
            .trim()
            .strip_prefix(HYBRID_PK_PREFIX)
            .ok_or_else(|| {
                VaultError::InvalidEnvelope("expected hybrid verifying key prefix 'mdk_hpk1:'".into())
            })?;
        let raw = B64
            .decode(b64)
            .map_err(|e| VaultError::InvalidEnvelope(format!("invalid hybrid verifying key base64: {e}")))?;
        if raw.len() != ED25519_PK_LEN + ml_dsa_65::PK_LEN {
            return Err(VaultError::InvalidEnvelope(format!(
                "invalid hybrid verifying key length: expected {}, got {}",
                ED25519_PK_LEN + ml_dsa_65::PK_LEN,
                raw.len()
            )));
        }
        let mut ed25519_pk = [0u8; ED25519_PK_LEN];
        ed25519_pk.copy_from_slice(&raw[..ED25519_PK_LEN]);
        let ml_dsa_65_pk = raw[ED25519_PK_LEN..].to_vec();
        // Validate ML-DSA-65 public key decoding eagerly
        let pk_arr: [u8; ml_dsa_65::PK_LEN] = ml_dsa_65_pk
            .as_slice()
            .try_into()
            .map_err(|_| VaultError::InvalidEnvelope("invalid ML-DSA-65 public key length".into()))?;
        ml_dsa_65::PublicKey::try_from_bytes(pk_arr)
            .map_err(|e| VaultError::InvalidEnvelope(format!("invalid ML-DSA-65 public key: {e}")))?;
        Ok(Self {
            ed25519_pk,
            ml_dsa_65_pk,
        })
    }

    /// Verify a hybrid signature over `message`. BOTH Ed25519 AND ML-DSA-65 MUST succeed.
    pub fn verify(&self, message: &[u8], signature: &HybridSignature) -> bool {
        let mut domain_msg = Vec::with_capacity(HYBRID_SIG_CONTEXT.len() + 1 + message.len());
        domain_msg.extend_from_slice(HYBRID_SIG_CONTEXT);
        domain_msg.push(0);
        domain_msg.extend_from_slice(message);

        let ed_ok = UnparsedPublicKey::new(&ED25519, &self.ed25519_pk)
            .verify(&domain_msg, &signature.ed25519_sig)
            .is_ok();
        let pq_ok = verify_ml_dsa_65(
            &self.ml_dsa_65_pk,
            message,
            &signature.ml_dsa_65_sig,
            HYBRID_SIG_CONTEXT,
        );
        ed_ok && pq_ok
    }
}

/// Composite hybrid signature (`Ed25519` + `ML-DSA-65`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HybridSignature {
    pub ed25519_sig: [u8; ED25519_SIG_LEN],
    pub ml_dsa_65_sig: Vec<u8>,
}

impl HybridSignature {
    /// Encode as a portable `mdk_hsig1:<base64>` string for release manifests.
    pub fn to_encoded(&self) -> String {
        let mut raw = Vec::with_capacity(ED25519_SIG_LEN + self.ml_dsa_65_sig.len());
        raw.extend_from_slice(&self.ed25519_sig);
        raw.extend_from_slice(&self.ml_dsa_65_sig);
        format!("{HYBRID_SIG_PREFIX}{}", B64.encode(raw))
    }

    /// Parse a `mdk_hsig1:<base64>` signature string.
    pub fn from_encoded(encoded: &str) -> VaultResult<Self> {
        let b64 = encoded
            .trim()
            .strip_prefix(HYBRID_SIG_PREFIX)
            .ok_or_else(|| {
                VaultError::InvalidEnvelope("expected hybrid signature prefix 'mdk_hsig1:'".into())
            })?;
        let raw = B64
            .decode(b64)
            .map_err(|e| VaultError::InvalidEnvelope(format!("invalid hybrid signature base64: {e}")))?;
        if raw.len() != ED25519_SIG_LEN + ml_dsa_65::SIG_LEN {
            return Err(VaultError::InvalidEnvelope(format!(
                "invalid hybrid signature length: expected {}, got {}",
                ED25519_SIG_LEN + ml_dsa_65::SIG_LEN,
                raw.len()
            )));
        }
        let mut ed25519_sig = [0u8; ED25519_SIG_LEN];
        ed25519_sig.copy_from_slice(&raw[..ED25519_SIG_LEN]);
        Ok(Self {
            ed25519_sig,
            ml_dsa_65_sig: raw[ED25519_SIG_LEN..].to_vec(),
        })
    }
}

/// Hybrid `Ed25519 + ML-DSA-65` signing keypair.
pub struct HybridSigningKeypair {
    ed25519_pkcs8: Vec<u8>,
    ed25519_kp: Ed25519KeyPair,
    ml_dsa_65_pk: Vec<u8>,
    ml_dsa_65_sk: ml_dsa_65::PrivateKey,
}

impl Drop for HybridSigningKeypair {
    fn drop(&mut self) {
        self.ed25519_pkcs8.zeroize();
    }
}

impl HybridSigningKeypair {
    /// Generate a fresh hybrid `Ed25519 + ML-DSA-65` signing keypair using OS entropy.
    pub fn generate() -> VaultResult<Self> {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng)
            .map_err(|_| VaultError::Crypto("Ed25519 keygen failure".into()))?;
        let ed25519_pkcs8 = pkcs8.as_ref().to_vec();
        let ed25519_kp = Ed25519KeyPair::from_pkcs8(&ed25519_pkcs8)
            .map_err(|_| VaultError::Crypto("Ed25519 PKCS#8 parse failure".into()))?;
        let (pq_pk, pq_sk) = ml_dsa_65::KG::try_keygen()
            .map_err(|e| VaultError::Crypto(format!("ML-DSA-65 keygen failure: {e}")))?;
        Ok(Self {
            ed25519_pkcs8,
            ed25519_kp,
            ml_dsa_65_pk: pq_pk.into_bytes().to_vec(),
            ml_dsa_65_sk: pq_sk,
        })
    }

    pub fn verifying_key(&self) -> HybridVerifyingKey {
        let mut ed25519_pk = [0u8; ED25519_PK_LEN];
        ed25519_pk.copy_from_slice(self.ed25519_kp.public_key().as_ref());
        HybridVerifyingKey {
            ed25519_pk,
            ml_dsa_65_pk: self.ml_dsa_65_pk.clone(),
        }
    }

    /// Sign `message` with BOTH Ed25519 and FIPS 204 ML-DSA-65.
    pub fn sign(&self, message: &[u8]) -> VaultResult<HybridSignature> {
        let mut domain_msg = Vec::with_capacity(HYBRID_SIG_CONTEXT.len() + 1 + message.len());
        domain_msg.extend_from_slice(HYBRID_SIG_CONTEXT);
        domain_msg.push(0);
        domain_msg.extend_from_slice(message);

        let ed_sig = self.ed25519_kp.sign(&domain_msg);
        let mut ed25519_sig = [0u8; ED25519_SIG_LEN];
        ed25519_sig.copy_from_slice(ed_sig.as_ref());

        let pq_sig = self
            .ml_dsa_65_sk
            .try_sign(message, HYBRID_SIG_CONTEXT)
            .map_err(|e| VaultError::Crypto(format!("ML-DSA-65 signing failed: {e}")))?;

        Ok(HybridSignature {
            ed25519_sig,
            ml_dsa_65_sig: pq_sig.to_vec(),
        })
    }

    /// Produce a standalone FIPS 204 ML-DSA-65 signature with a custom context (e.g. `b""` for JWS).
    pub fn sign_ml_dsa_65_raw(&self, message: &[u8], ctx: &[u8]) -> VaultResult<Vec<u8>> {
        self.ml_dsa_65_sk
            .try_sign(message, ctx)
            .map(|sig| sig.to_vec())
            .map_err(|e| VaultError::Crypto(format!("ML-DSA-65 raw signing failed: {e}")))
    }

    /// Serialize signing keypair into `mdk_hsk1:<base64>` (protect like a private key!).
    pub fn to_encoded(&self) -> VaultResult<String> {
        let mut sk_bytes = self.ml_dsa_65_sk.clone().into_bytes();
        let ed_len = match u16::try_from(self.ed25519_pkcs8.len()) {
            Ok(n) => n,
            Err(_) => {
                sk_bytes.zeroize();
                return Err(VaultError::Crypto("Ed25519 PKCS#8 length overflow".into()));
            }
        };
        let mut raw = Vec::with_capacity(2 + self.ed25519_pkcs8.len() + sk_bytes.len());
        raw.extend_from_slice(&ed_len.to_be_bytes());
        raw.extend_from_slice(&self.ed25519_pkcs8);
        raw.extend_from_slice(&sk_bytes);
        sk_bytes.zeroize();
        let encoded = format!("{HYBRID_SK_PREFIX}{}", B64.encode(&raw));
        raw.zeroize();
        Ok(encoded)
    }

    /// Deserialize signing keypair from `mdk_hsk1:<base64>`.
    pub fn from_encoded(encoded: &str) -> VaultResult<Self> {
        let b64 = encoded
            .trim()
            .strip_prefix(HYBRID_SK_PREFIX)
            .ok_or_else(|| {
                VaultError::InvalidEnvelope("expected hybrid signing key prefix 'mdk_hsk1:'".into())
            })?;
        let mut raw = B64
            .decode(b64)
            .map_err(|e| VaultError::InvalidEnvelope(format!("invalid hybrid signing key base64: {e}")))?;
        if raw.len() < 2 {
            raw.zeroize();
            return Err(VaultError::InvalidEnvelope("truncated hybrid signing key".into()));
        }
        let ed_len = u16::from_be_bytes([raw[0], raw[1]]) as usize;
        if raw.len() != 2 + ed_len + ml_dsa_65::SK_LEN {
            raw.zeroize();
            return Err(VaultError::InvalidEnvelope("invalid hybrid signing key length".into()));
        }
        let mut ed25519_pkcs8 = raw[2..2 + ed_len].to_vec();
        let mut pq_sk_arr = [0u8; ml_dsa_65::SK_LEN];
        pq_sk_arr.copy_from_slice(&raw[2 + ed_len..]);
        raw.zeroize();

        let ed25519_kp = match Ed25519KeyPair::from_pkcs8(&ed25519_pkcs8) {
            Ok(kp) => kp,
            Err(_) => {
                ed25519_pkcs8.zeroize();
                pq_sk_arr.zeroize();
                return Err(VaultError::InvalidEnvelope(
                    "invalid Ed25519 PKCS#8 in hybrid signing key".into(),
                ));
            }
        };
        let ml_dsa_65_sk = match ml_dsa_65::PrivateKey::try_from_bytes(pq_sk_arr) {
            Ok(sk) => {
                pq_sk_arr.zeroize();
                sk
            }
            Err(e) => {
                ed25519_pkcs8.zeroize();
                pq_sk_arr.zeroize();
                return Err(VaultError::InvalidEnvelope(format!(
                    "invalid ML-DSA-65 private key: {e}"
                )));
            }
        };
        let ml_dsa_65_pk = ml_dsa_65_sk.get_public_key().into_bytes().to_vec();
        Ok(Self {
            ed25519_pkcs8,
            ed25519_kp,
            ml_dsa_65_pk,
            ml_dsa_65_sk,
        })
    }
}

// =============================================================================
// 3. Hybrid Post-Quantum Asymmetric Vault Envelope (`X25519 + ML-KEM-768`)
// =============================================================================

pub const HYBRID_KEM_KDF_ID: &str = "hybrid-x25519-mlkem768-hkdf-sha256";
const HYBRID_VAULT_PK_PREFIX: &str = "mdk_hpqpk1:";
const HYBRID_VAULT_HKDF_INFO: &[u8] = b"metrodeck-vault-hybrid-kem-v1";
const HYBRID_ENCAP_LEN: usize = X25519_SHARE_LEN + ml_kem_768::CT_LEN; // 32 + 1088 = 1120

/// Public key for sealing MetroDeck vault entries/archives with hybrid `X25519 + ML-KEM-768`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HybridPqPublicKey {
    pub x25519_pk: [u8; 32],
    pub ml_kem_768_ek: Vec<u8>,
}

impl HybridPqPublicKey {
    pub fn to_encoded(&self) -> String {
        let mut raw = Vec::with_capacity(32 + self.ml_kem_768_ek.len());
        raw.extend_from_slice(&self.x25519_pk);
        raw.extend_from_slice(&self.ml_kem_768_ek);
        format!("{HYBRID_VAULT_PK_PREFIX}{}", B64.encode(raw))
    }

    pub fn from_encoded(encoded: &str) -> VaultResult<Self> {
        let b64 = encoded
            .trim()
            .strip_prefix(HYBRID_VAULT_PK_PREFIX)
            .ok_or_else(|| {
                VaultError::InvalidEnvelope("expected hybrid vault public key prefix 'mdk_hpqpk1:'".into())
            })?;
        let raw = B64
            .decode(b64)
            .map_err(|e| VaultError::InvalidEnvelope(format!("invalid hybrid vault public key base64: {e}")))?;
        if raw.len() != 32 + ml_kem_768::EK_LEN {
            return Err(VaultError::InvalidEnvelope(format!(
                "invalid hybrid vault public key length: expected {}, got {}",
                32 + ml_kem_768::EK_LEN,
                raw.len()
            )));
        }
        let mut x25519_pk = [0u8; 32];
        x25519_pk.copy_from_slice(&raw[..32]);
        let ml_kem_768_ek = raw[32..].to_vec();
        let ek_arr: [u8; ml_kem_768::EK_LEN] = ml_kem_768_ek
            .as_slice()
            .try_into()
            .map_err(|_| VaultError::InvalidEnvelope("invalid ML-KEM-768 encaps key length".into()))?;
        ml_kem_768::EncapsKey::try_from_bytes(ek_arr)
            .map_err(|e| VaultError::InvalidEnvelope(format!("invalid ML-KEM-768 encaps key: {e}")))?;
        Ok(Self {
            x25519_pk,
            ml_kem_768_ek,
        })
    }
}

/// Hybrid `X25519 + ML-KEM-768` recipient keypair for asymmetric PQ vault encryption.
pub struct HybridPqKeypair {
    x25519_sk: X25519StaticSecret,
    x25519_pk: X25519PublicKey,
    ml_kem_768_ek: Vec<u8>,
    ml_kem_768_dk: ml_kem_768::DecapsKey,
}

impl HybridPqKeypair {
    /// Generate a fresh `X25519 + ML-KEM-768` vault recipient keypair.
    pub fn generate() -> VaultResult<Self> {
        let mut sk_bytes = Zeroizing::new([0u8; 32]);
        SystemRandom::new()
            .fill(&mut *sk_bytes)
            .map_err(|_| VaultError::Crypto("RNG failure generating X25519 vault key".into()))?;
        let x25519_sk = X25519StaticSecret::from(*sk_bytes);
        drop(sk_bytes);
        let x25519_pk = X25519PublicKey::from(&x25519_sk);
        let (ek, dk) = ml_kem_768::KG::try_keygen()
            .map_err(|e| VaultError::Crypto(format!("ML-KEM-768 keygen failure: {e}")))?;
        Ok(Self {
            x25519_sk,
            x25519_pk,
            ml_kem_768_ek: ek.into_bytes().to_vec(),
            ml_kem_768_dk: dk,
        })
    }

    pub fn public_key(&self) -> HybridPqPublicKey {
        HybridPqPublicKey {
            x25519_pk: self.x25519_pk.to_bytes(),
            ml_kem_768_ek: self.ml_kem_768_ek.clone(),
        }
    }
}

/// Pluggable [`VaultCryptoProvider`] implementing asymmetric Hybrid Post-Quantum envelope
/// encryption (`X25519 + ML-KEM-768` -> `HKDF-SHA256` -> 256-bit `ChaCha20-Poly1305`).
///
/// Each sealed entry/archive uses a fresh ephemeral X25519 key + fresh ML-KEM-768 encapsulation
/// stored in `salt_b64` (`ephemeral_x25519_pk || ml_kem_768_ct`), guaranteeing forward secrecy
/// and resistance against both classical and quantum (Shor's algorithm) key recovery.
pub struct HybridPqEnvelopeProvider {
    recipient_pub: HybridPqPublicKey,
    keypair: Option<HybridPqKeypair>,
    tier: SyncTier,
}

impl HybridPqEnvelopeProvider {
    /// Construct a full read+write provider from a [`HybridPqKeypair`].
    pub fn new(keypair: HybridPqKeypair) -> Self {
        let recipient_pub = keypair.public_key();
        Self {
            recipient_pub,
            keypair: Some(keypair),
            tier: SyncTier::Tier3Enterprise,
        }
    }

    /// Construct a seal-only (encrypt-only) provider from a recipient's [`HybridPqPublicKey`].
    /// Useful for devices or teammates encrypting secrets to an org/device public key.
    pub fn encrypt_only(recipient_pub: HybridPqPublicKey) -> Self {
        Self {
            recipient_pub,
            keypair: None,
            tier: SyncTier::Tier3Enterprise,
        }
    }

    pub fn with_tier(mut self, tier: SyncTier) -> Self {
        self.tier = tier;
        self
    }

    pub fn public_key(&self) -> &HybridPqPublicKey {
        &self.recipient_pub
    }

    fn derive_hybrid_cek(
        mlkem_ss: &[u8; 32],
        x25519_ss: &[u8; 32],
        encap_blob: &[u8],
        aad: &[u8],
    ) -> VaultResult<Zeroizing<[u8; 32]>> {
        let mut ikm = Zeroizing::new([0u8; 64]);
        ikm[..32].copy_from_slice(mlkem_ss);
        ikm[32..].copy_from_slice(x25519_ss);
        let salt = hkdf::Salt::new(HKDF_SHA256, encap_blob);
        let prk = salt.extract(&*ikm);
        drop(ikm);
        let info = [HYBRID_VAULT_HKDF_INFO, aad];
        let okm = prk
            .expand(&info, HkdfKeyLen32)
            .map_err(|_| VaultError::Crypto("HKDF-SHA256 expand failed".into()))?;
        let mut cek = Zeroizing::new([0u8; 32]);
        okm.fill(&mut *cek)
            .map_err(|_| VaultError::Crypto("HKDF-SHA256 fill failed".into()))?;
        Ok(cek)
    }

    fn encapsulate_and_seal(&self, aad: &[u8], plaintext: &[u8]) -> VaultResult<(Vec<u8>, [u8; 12], Vec<u8>)> {
        let mut eph_bytes = Zeroizing::new([0u8; 32]);
        SystemRandom::new()
            .fill(&mut *eph_bytes)
            .map_err(|_| VaultError::Crypto("RNG failure generating ephemeral X25519 key".into()))?;
        let eph_sk = X25519StaticSecret::from(*eph_bytes);
        drop(eph_bytes);
        let eph_pk = X25519PublicKey::from(&eph_sk);
        let peer_x25519 = X25519PublicKey::from(self.recipient_pub.x25519_pk);
        let x25519_shared = eph_sk.diffie_hellman(&peer_x25519);
        if !x25519_shared.was_contributory() {
            return Err(VaultError::Crypto(
                "non-contributory X25519 shared secret".into(),
            ));
        }
        let x25519_ss = Zeroizing::new(x25519_shared.to_bytes());

        let ek_arr: [u8; ml_kem_768::EK_LEN] = self
            .recipient_pub
            .ml_kem_768_ek
            .as_slice()
            .try_into()
            .map_err(|_| VaultError::InvalidEnvelope("invalid ML-KEM-768 encaps key length".into()))?;
        let ek = ml_kem_768::EncapsKey::try_from_bytes(ek_arr)
            .map_err(|e| VaultError::Crypto(format!("invalid ML-KEM-768 encaps key: {e}")))?;
        let (ssk, ct) = ek
            .try_encaps()
            .map_err(|e| VaultError::Crypto(format!("ML-KEM-768 encaps failed: {e}")))?;
        let mlkem_ss = Zeroizing::new(ssk.into_bytes());

        let mut encap_blob = Vec::with_capacity(HYBRID_ENCAP_LEN);
        encap_blob.extend_from_slice(eph_pk.as_bytes());
        encap_blob.extend_from_slice(&ct.into_bytes());

        let cek = Self::derive_hybrid_cek(&mlkem_ss, &x25519_ss, &encap_blob, aad)?;
        drop(mlkem_ss);
        drop(x25519_ss);

        let mut nonce_bytes = [0u8; 12];
        SystemRandom::new()
            .fill(&mut nonce_bytes)
            .map_err(|_| VaultError::Crypto("RNG failure generating AEAD nonce".into()))?;
        let unbound = UnboundKey::new(&CHACHA20_POLY1305, &*cek)
            .map_err(|_| VaultError::Crypto("failed to init ChaCha20-Poly1305 key".into()))?;
        drop(cek);
        let key = LessSafeKey::new(unbound);
        let mut buf = plaintext.to_vec();
        key.seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(aad),
            &mut buf,
        )
        .map_err(|_| VaultError::Crypto("hybrid PQ AEAD seal failed".into()))?;

        Ok((encap_blob, nonce_bytes, buf))
    }

    fn decapsulate_and_open(
        &self,
        encap_blob: &[u8],
        nonce_vec: &[u8],
        aad: &[u8],
        ciphertext: &[u8],
    ) -> VaultResult<Vec<u8>> {
        let kp = self.keypair.as_ref().ok_or_else(|| {
            VaultError::Crypto("cannot decrypt with encrypt-only HybridPqEnvelopeProvider".into())
        })?;
        if encap_blob.len() != HYBRID_ENCAP_LEN {
            return Err(VaultError::InvalidEnvelope(format!(
                "invalid hybrid PQ encapsulation length: expected {HYBRID_ENCAP_LEN}, got {}",
                encap_blob.len()
            )));
        }
        if nonce_vec.len() != 12 {
            return Err(VaultError::InvalidEnvelope("invalid AEAD nonce length".into()));
        }
        let mut eph_pk_bytes = [0u8; 32];
        eph_pk_bytes.copy_from_slice(&encap_blob[..32]);
        let eph_pk = X25519PublicKey::from(eph_pk_bytes);
        let x25519_shared = kp.x25519_sk.diffie_hellman(&eph_pk);
        if !x25519_shared.was_contributory() {
            return Err(VaultError::AuthenticationFailed);
        }
        let x25519_ss = Zeroizing::new(x25519_shared.to_bytes());

        let ct_arr: [u8; ml_kem_768::CT_LEN] = encap_blob[32..]
            .try_into()
            .map_err(|_| VaultError::InvalidEnvelope("invalid ML-KEM-768 ciphertext length".into()))?;
        let ct = ml_kem_768::CipherText::try_from_bytes(ct_arr)
            .map_err(|e| VaultError::InvalidEnvelope(format!("invalid ML-KEM-768 ciphertext: {e}")))?;
        let mlkem_ss = Zeroizing::new(
            kp.ml_kem_768_dk
                .try_decaps(&ct)
                .map_err(|_| VaultError::AuthenticationFailed)?
                .into_bytes(),
        );

        let cek = Self::derive_hybrid_cek(&mlkem_ss, &x25519_ss, encap_blob, aad)?;
        drop(mlkem_ss);
        drop(x25519_ss);

        let mut nonce_arr = [0u8; 12];
        nonce_arr.copy_from_slice(nonce_vec);
        let unbound = UnboundKey::new(&CHACHA20_POLY1305, &*cek)
            .map_err(|_| VaultError::Crypto("failed to init ChaCha20-Poly1305 decrypt key".into()))?;
        drop(cek);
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

struct HkdfKeyLen32;
impl hkdf::KeyType for HkdfKeyLen32 {
    fn len(&self) -> usize {
        32
    }
}

/// Build unambiguous length-prefixed canonical v3 AAD for Hybrid PQ vault entries,
/// binding `(version, entry_id, rel_path, org_id, updated_at, deleted)`.
fn pq_entry_aad_v3(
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
    aad.extend_from_slice(b"metrodeck-vault-pq-entry-v3");
    for field in [ver.as_str(), entry_id, rel_path, org_present, org, ts.as_str(), del] {
        aad.extend_from_slice(&(field.len() as u32).to_be_bytes());
        aad.extend_from_slice(field.as_bytes());
    }
    aad
}

impl VaultCryptoProvider for HybridPqEnvelopeProvider {
    fn provider_id(&self) -> &'static str {
        "hybrid_x25519_mlkem768_chacha20poly1305"
    }

    fn tier(&self) -> SyncTier {
        self.tier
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
        let aad = pq_entry_aad_v3(3, &entry_id, &normalized, org_id.as_deref(), updated_at, false);
        let (encap_blob, nonce, ct) = self.encapsulate_and_seal(&aad, plaintext)?;
        Ok(EncryptedVaultEntry {
            version: 3,
            entry_id,
            rel_path: normalized,
            org_id,
            updated_at,
            deleted: false,
            kdf: HYBRID_KEM_KDF_ID.to_string(),
            kdf_params: None,
            cipher: "chacha20-poly1305".to_string(),
            salt_b64: B64.encode(encap_blob),
            nonce_b64: B64.encode(nonce),
            ciphertext_b64: B64.encode(ct),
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
        let aad = pq_entry_aad_v3(3, &entry_id, &normalized, org_id.as_deref(), updated_at, true);
        let (encap_blob, nonce, ct) = self.encapsulate_and_seal(&aad, TOMBSTONE_PLAINTEXT_V3)?;
        Ok(EncryptedVaultEntry {
            version: 3,
            entry_id,
            rel_path: normalized,
            org_id,
            updated_at,
            deleted: true,
            kdf: HYBRID_KEM_KDF_ID.to_string(),
            kdf_params: None,
            cipher: "chacha20-poly1305".to_string(),
            salt_b64: B64.encode(encap_blob),
            nonce_b64: B64.encode(nonce),
            ciphertext_b64: B64.encode(ct),
        })
    }

    fn open_entry(&self, entry: &EncryptedVaultEntry) -> VaultResult<Vec<u8>> {
        if entry.version != 3 {
            return Err(VaultError::InvalidEnvelope(format!(
                "unsupported hybrid PQ entry version {}",
                entry.version
            )));
        }
        if entry.kdf != HYBRID_KEM_KDF_ID {
            return Err(VaultError::InvalidEnvelope(format!(
                "expected kdf '{HYBRID_KEM_KDF_ID}', got '{}'",
                entry.kdf
            )));
        }
        if entry.cipher != "chacha20-poly1305" {
            return Err(VaultError::InvalidEnvelope(format!(
                "unsupported cipher '{}'",
                entry.cipher
            )));
        }
        let expected_id = entry_id_for_rel_path(&entry.rel_path);
        if expected_id != entry.entry_id {
            return Err(VaultError::AuthenticationFailed);
        }
        if entry.salt_b64.trim().is_empty()
            || entry.nonce_b64.trim().is_empty()
            || entry.ciphertext_b64.trim().is_empty()
        {
            return Err(VaultError::InvalidEnvelope(
                "unauthenticated or empty hybrid PQ envelope rejected".into(),
            ));
        }
        let encap_blob = B64
            .decode(entry.salt_b64.trim())
            .map_err(|_| VaultError::InvalidEnvelope("invalid hybrid KEM encapsulation base64".into()))?;
        let nonce = B64
            .decode(entry.nonce_b64.trim())
            .map_err(|_| VaultError::InvalidEnvelope("invalid nonce base64".into()))?;
        let ct = B64
            .decode(entry.ciphertext_b64.trim())
            .map_err(|_| VaultError::InvalidEnvelope("invalid ciphertext base64".into()))?;
        let aad = pq_entry_aad_v3(
            entry.version,
            &entry.entry_id,
            &entry.rel_path,
            entry.org_id.as_deref(),
            entry.updated_at,
            entry.deleted,
        );
        let pt = self.decapsulate_and_open(&encap_blob, &nonce, &aad, &ct)?;
        if entry.deleted {
            if pt.as_slice() != TOMBSTONE_PLAINTEXT_V3 {
                return Err(VaultError::AuthenticationFailed);
            }
            return Ok(Vec::new());
        }
        Ok(pt)
    }

    fn seal_archive(
        &self,
        entries_json: &[u8],
        entry_count: usize,
        org_id: Option<String>,
    ) -> VaultResult<EncryptedVaultArchive> {
        let created_at = Utc::now().to_rfc3339();
        let aad = archive_aad_v3(
            b"metrodeck-vault-pq-archive-v3",
            3,
            org_id.as_deref(),
            &created_at,
            entry_count,
        );
        let (encap_blob, nonce, ct) = self.encapsulate_and_seal(&aad, entries_json)?;
        Ok(EncryptedVaultArchive {
            version: 3,
            org_id,
            kdf: HYBRID_KEM_KDF_ID.to_string(),
            kdf_params: None,
            iterations: 0,
            cipher: "chacha20-poly1305".to_string(),
            salt_b64: B64.encode(encap_blob),
            nonce_b64: B64.encode(nonce),
            ciphertext_b64: B64.encode(ct),
            created_at,
            entry_count,
        })
    }

    fn open_archive(&self, archive: &EncryptedVaultArchive) -> VaultResult<Vec<u8>> {
        if archive.version != 3 {
            return Err(VaultError::InvalidEnvelope(format!(
                "unsupported hybrid PQ archive version {}",
                archive.version
            )));
        }
        if archive.kdf != HYBRID_KEM_KDF_ID {
            return Err(VaultError::InvalidEnvelope(format!(
                "expected kdf '{HYBRID_KEM_KDF_ID}', got '{}'",
                archive.kdf
            )));
        }
        if archive.cipher != "chacha20-poly1305" {
            return Err(VaultError::InvalidEnvelope(format!(
                "unsupported cipher '{}'",
                archive.cipher
            )));
        }
        let encap_blob = B64
            .decode(archive.salt_b64.trim())
            .map_err(|_| VaultError::InvalidEnvelope("invalid hybrid KEM encapsulation base64".into()))?;
        let nonce = B64
            .decode(archive.nonce_b64.trim())
            .map_err(|_| VaultError::InvalidEnvelope("invalid nonce base64".into()))?;
        let ct = B64
            .decode(archive.ciphertext_b64.trim())
            .map_err(|_| VaultError::InvalidEnvelope("invalid ciphertext base64".into()))?;
        let aad = archive_aad_v3(
            b"metrodeck-vault-pq-archive-v3",
            archive.version,
            archive.org_id.as_deref(),
            &archive.created_at,
            archive.entry_count,
        );
        self.decapsulate_and_open(&encap_blob, &nonce, &aad, &ct)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn x25519_mlkem768_kx_roundtrip_and_hybrid_fallback() {
        let client_kx = X25519MLKEM768.start().expect("client start");
        assert_eq!(client_kx.pub_key().len(), 1184 + 32);
        let (classical_group, classical_share) = client_kx
            .hybrid_component()
            .expect("hybrid classical fallback component");
        assert_eq!(classical_group, NamedGroup::X25519);
        assert_eq!(classical_share.len(), 32);

        let server_done = X25519MLKEM768
            .start_and_complete(client_kx.pub_key())
            .expect("server start_and_complete");
        assert_eq!(server_done.group, NamedGroup::X25519MLKEM768);
        assert_eq!(server_done.pub_key.len(), 1088 + 32);
        assert_eq!(server_done.secret.secret_bytes().len(), 64);

        let client_secret = client_kx
            .complete(&server_done.pub_key)
            .expect("client complete");
        assert_eq!(
            client_secret.secret_bytes(),
            server_done.secret.secret_bytes()
        );

        // Also test classical fallback path (legacy TLS 1.3 server choosing X25519)
        let client_kx2 = X25519MLKEM768.start().expect("client start 2");
        let (_, cl_pub) = client_kx2.hybrid_component().unwrap();
        let cl_server = rustls::crypto::ring::kx_group::X25519
            .start_and_complete(cl_pub)
            .expect("classical server complete");
        let cl_client_secret = client_kx2
            .complete_hybrid_component(&cl_server.pub_key)
            .expect("classical fallback complete");
        assert_eq!(
            cl_client_secret.secret_bytes(),
            cl_server.secret.secret_bytes()
        );
    }

    #[tokio::test]
    async fn tls13_loopback_handshake_negotiates_x25519_mlkem768() {
        let certified = rcgen::generate_simple_self_signed(vec!["localhost".to_string()])
            .expect("generate self-signed cert");
        let cert_der = CertificateDer::from(certified.cert.der().to_vec());
        let key_der = PrivateKeyDer::try_from(certified.key_pair.serialize_der())
            .expect("key der");

        let provider = Arc::new(pqc_rustls_crypto_provider());
        let server_cfg = Arc::new(
            rustls::ServerConfig::builder_with_provider(provider.clone())
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![cert_der.clone()], key_der)
                .unwrap(),
        );

        let mut root_store = rustls::RootCertStore::empty();
        root_store.add(cert_der).unwrap();
        let client_cfg = Arc::new(
            rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(root_store)
                .with_no_client_auth(),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let acceptor = tokio_rustls::TlsAcceptor::from(server_cfg);
        let server_task = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut tls = acceptor.accept(tcp).await.unwrap();
            let kx_name = tls
                .get_ref()
                .1
                .negotiated_key_exchange_group()
                .map(|g| g.name());
            let mut buf = [0u8; 4];
            tls.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"ping");
            tls.write_all(b"pong").await.unwrap();
            tls.flush().await.unwrap();
            kx_name
        });

        let connector = tokio_rustls::TlsConnector::from(client_cfg);
        let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        let server_name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
        let mut tls = connector.connect(server_name, tcp).await.unwrap();
        let client_kx_name = tls
            .get_ref()
            .1
            .negotiated_key_exchange_group()
            .map(|g| g.name());
        tls.write_all(b"ping").await.unwrap();
        tls.flush().await.unwrap();
        let mut resp = [0u8; 4];
        tls.read_exact(&mut resp).await.unwrap();
        assert_eq!(&resp, b"pong");

        let server_kx_name = server_task.await.unwrap();
        assert_eq!(client_kx_name, Some(NamedGroup::X25519MLKEM768));
        assert_eq!(server_kx_name, Some(NamedGroup::X25519MLKEM768));
    }

    #[test]
    fn hybrid_ed25519_ml_dsa_65_signature_roundtrip_and_tamper_rejection() {
        let kp = HybridSigningKeypair::generate().expect("generate hybrid signing keypair");
        let encoded_sk = kp.to_encoded().expect("encode sk");
        let kp_reloaded = HybridSigningKeypair::from_encoded(&encoded_sk).expect("decode sk");
        let vk = kp_reloaded.verifying_key();
        let vk_encoded = vk.to_encoded();
        let vk_reloaded = HybridVerifyingKey::from_encoded(&vk_encoded).expect("decode vk");

        let payload = b"metrodeck-daemon-v0.2.3-release-binary-bytes";
        let sig = kp_reloaded.sign(payload).expect("sign");
        let sig_encoded = sig.to_encoded();
        let sig_reloaded = HybridSignature::from_encoded(&sig_encoded).expect("decode sig");

        assert!(vk_reloaded.verify(payload, &sig_reloaded));
        // Tampered message fails
        assert!(!vk_reloaded.verify(b"tampered-binary-bytes", &sig_reloaded));

        // Tampered Ed25519 half fails even if ML-DSA-65 half is intact
        let mut bad_ed = sig_reloaded.clone();
        bad_ed.ed25519_sig[0] ^= 0xff;
        assert!(!vk_reloaded.verify(payload, &bad_ed));

        // Tampered ML-DSA-65 half fails even if Ed25519 half is intact
        let mut bad_pq = sig_reloaded.clone();
        bad_pq.ml_dsa_65_sig[0] ^= 0xff;
        assert!(!vk_reloaded.verify(payload, &bad_pq));
    }

    #[test]
    fn hybrid_pq_vault_envelope_roundtrip_encrypt_only_and_tamper() {
        let kp = HybridPqKeypair::generate().expect("generate hybrid pq keypair");
        let pub_encoded = kp.public_key().to_encoded();
        let pub_decoded = HybridPqPublicKey::from_encoded(&pub_encoded).expect("decode pubkey");

        let sealer = HybridPqEnvelopeProvider::encrypt_only(pub_decoded);
        let opener = HybridPqEnvelopeProvider::new(kp);

        let entry = sealer
            .seal_entry(
                "project-secrets/prod.secret",
                b"TOP_SECRET_QUANTUM_SAFE_TOKEN",
                Some("org_alpha".into()),
                Utc::now(),
            )
            .expect("seal entry");
        assert_eq!(entry.kdf, HYBRID_KEM_KDF_ID);
        assert_eq!(entry.version, 3);

        // Encrypt-only provider cannot decrypt
        assert!(sealer.open_entry(&entry).is_err());

        // Holder of private key decrypts cleanly
        let pt = opener.open_entry(&entry).expect("open entry");
        assert_eq!(pt, b"TOP_SECRET_QUANTUM_SAFE_TOKEN");

        // Wrong recipient key fails authentication
        let other = HybridPqEnvelopeProvider::new(HybridPqKeypair::generate().unwrap());
        assert!(matches!(
            other.open_entry(&entry),
            Err(VaultError::AuthenticationFailed)
        ));

        // Archive roundtrip & metadata AAD binding
        let archive = sealer
            .seal_archive(b"{\"k\":\"v\"}", 1, Some("org_alpha".into()))
            .expect("seal archive");
        let opened_arch = opener.open_archive(&archive).expect("open archive");
        assert_eq!(opened_arch, b"{\"k\":\"v\"}");

        let mut bad_ver_arch = archive.clone();
        bad_ver_arch.version = 2;
        assert!(opener.open_archive(&bad_ver_arch).is_err());

        let mut bad_count_arch = archive.clone();
        bad_count_arch.entry_count = 42;
        assert!(opener.open_archive(&bad_count_arch).is_err());

        let mut bad_created_arch = archive.clone();
        bad_created_arch.created_at = "2020-01-01T00:00:00Z".into();
        assert!(opener.open_archive(&bad_created_arch).is_err());

        // Tampering updated_at, org_id, rel_path, or deleted flag fails AEAD verification
        let mut bad_ts = entry.clone();
        bad_ts.updated_at = entry.updated_at + chrono::Duration::seconds(30);
        assert!(opener.open_entry(&bad_ts).is_err());

        let mut bad_del = entry.clone();
        bad_del.deleted = true;
        assert!(opener.open_entry(&bad_del).is_err());

        let mut bad_path = entry.clone();
        bad_path.rel_path = "project-secrets/other.secret".into();
        assert!(opener.open_entry(&bad_path).is_err());

        // Tombstones are authenticated; forged/empty tombstones are rejected
        let tomb = sealer
            .seal_tombstone("project-secrets/deleted.secret", Some("org_alpha".into()), Utc::now())
            .expect("seal tombstone");
        assert!(!tomb.ciphertext_b64.is_empty());
        assert_eq!(opener.open_entry(&tomb).expect("open tombstone"), Vec::<u8>::new());
        assert!(other.open_entry(&tomb).is_err());

        let mut empty_tomb = tomb;
        empty_tomb.salt_b64.clear();
        empty_tomb.nonce_b64.clear();
        empty_tomb.ciphertext_b64.clear();
        assert!(opener.open_entry(&empty_tomb).is_err());
    }
}
