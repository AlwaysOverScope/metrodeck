//! Pure-Rust Hybrid Post-Quantum TLS 1.3 (`X25519MLKEM768`, NIST FIPS 203) provider
//! for MetroDeck Desktop & Android (`ui/src-tauri`).
//!
//! Zero C / `cmake` / `aws-lc-rs` dependencies — compiles cleanly across Linux, macOS,
//! Windows MSVC, and Android NDK (`aarch64-linux-android`).

use fips203::ml_kem_768;
use fips203::traits::{Decaps as _, Encaps as _, KeyGen as _, SerDes as _};
use rustls::crypto::{
    ActiveKeyExchange, CompletedKeyExchange, CryptoProvider, SharedSecret, SupportedKxGroup,
};
use rustls::ffdhe_groups::FfdheGroup;
use rustls::{Error as TlsError, NamedGroup, PeerMisbehaved, ProtocolVersion};
use zeroize::Zeroize;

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

static MLKEM768: &dyn SupportedKxGroup = &MlKem768KxGroup;

static X25519MLKEM768: &dyn SupportedKxGroup = &HybridKxGroup {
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

static SECP256R1MLKEM768: &dyn SupportedKxGroup = &HybridKxGroup {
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

/// Install `X25519MLKEM768`-first hybrid PQ TLS 1.3 as the process-wide `rustls` default.
pub fn install_pqc_rustls_provider() -> bool {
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
    let _ = provider.install_default();
    is_pqc_rustls_provider_active()
}

pub fn is_pqc_rustls_provider_active() -> bool {
    CryptoProvider::get_default()
        .and_then(|p| p.kx_groups.first().map(|g| g.name()))
        == Some(NamedGroup::X25519MLKEM768)
}
