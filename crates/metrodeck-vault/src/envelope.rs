use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use ring::digest;
use serde::{Deserialize, Serialize};

/// Key-derivation parameters stored alongside each E2EE envelope so future
/// parameter upgrades remain 100% forward- and backward-compatible.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct KdfParams {
    /// Argon2id memory cost in KiB (e.g. 32768 = 32 MiB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub m_cost_kib: Option<u32>,
    /// Argon2id time cost (iterations).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t_cost: Option<u32>,
    /// Argon2id parallelism lanes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p_cost: Option<u32>,
    /// Legacy PBKDF2-HMAC-SHA256 iteration count (v1 compatibility).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iterations: Option<u32>,
}

/// Conflict-free per-secret / per-credential E2EE envelope (v2).
///
/// Each file in `vault-e2ee/<entry_id>.enc` is independently encrypted and carries
/// `updated_at` + `deleted` tombstone metadata so Syncthing, NAS, Homelab Peer,
/// Mobile, and Git can merge concurrent edits cleanly without clobbering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncryptedVaultEntry {
    pub version: u8,
    /// Stable deterministic ID derived from the vault-relative path (`SHA-256` hex prefix).
    pub entry_id: String,
    /// Relative path inside the host vault (`project-secrets/<id>.secret` or `__credentials__/...`).
    pub rel_path: String,
    /// Optional Tier 3 Enterprise organization/tenant scope (`None` in Tier 1/2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<String>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub deleted: bool,
    pub kdf: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kdf_params: Option<KdfParams>,
    pub cipher: String,
    pub salt_b64: String,
    pub nonce_b64: String,
    /// Empty when `deleted == true`; otherwise Base64(ChaCha20-Poly1305 ciphertext || tag).
    pub ciphertext_b64: String,
}

/// Full-vault E2EE snapshot archive (`vault.enc`), supporting both v2 Argon2id and legacy v1 PBKDF2.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncryptedVaultArchive {
    pub version: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<String>,
    pub kdf: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kdf_params: Option<KdfParams>,
    /// Legacy v1 PBKDF2 iterations field kept for seamless backward compatibility.
    #[serde(default)]
    pub iterations: u32,
    pub cipher: String,
    pub salt_b64: String,
    pub nonce_b64: String,
    pub ciphertext_b64: String,
    pub created_at: String,
    pub entry_count: usize,
}

/// Summary of a conflict-free LWW merge between two sets of E2EE envelopes.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MergeReport {
    pub total_entries: usize,
    pub updated_from_remote: usize,
    pub kept_local: usize,
    pub tombstones: usize,
}

/// Compute a deterministic filesystem-safe entry ID (`e2ee_<16-hex>`) from a vault-relative path.
pub fn entry_id_for_rel_path(rel_path: &str) -> String {
    let normalized = rel_path.replace('\\', "/");
    let hash = digest::digest(&digest::SHA256, normalized.as_bytes());
    let mut hex = String::with_capacity(21);
    hex.push_str("e2ee_");
    for b in &hash.as_ref()[..8] {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

/// Conflict-free Last-Write-Wins merge of per-entry E2EE envelopes.
///
/// For any `entry_id` present in both `local` and `remote`, the newer `updated_at` wins
/// (with tombstones `deleted == true` winning ties so deletions propagate deterministically).
pub fn merge_envelopes(
    local: &[EncryptedVaultEntry],
    remote: &[EncryptedVaultEntry],
) -> (Vec<EncryptedVaultEntry>, MergeReport) {
    let mut map: BTreeMap<String, EncryptedVaultEntry> = BTreeMap::new();
    for e in local {
        map.insert(e.entry_id.clone(), e.clone());
    }

    let mut report = MergeReport {
        kept_local: map.len(),
        ..Default::default()
    };

    for r in remote {
        match map.get(&r.entry_id) {
            None => {
                map.insert(r.entry_id.clone(), r.clone());
                report.updated_from_remote += 1;
            }
            Some(existing) => {
                let remote_wins = r.updated_at > existing.updated_at
                    || (r.updated_at == existing.updated_at && r.deleted && !existing.deleted);
                if remote_wins {
                    map.insert(r.entry_id.clone(), r.clone());
                    report.updated_from_remote += 1;
                    report.kept_local = report.kept_local.saturating_sub(1);
                }
            }
        }
    }

    let merged: Vec<EncryptedVaultEntry> = map.into_values().collect();
    report.total_entries = merged.len();
    report.tombstones = merged.iter().filter(|e| e.deleted).count();
    (merged, report)
}
