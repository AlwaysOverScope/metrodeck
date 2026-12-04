use std::sync::{Arc, RwLock};

use chrono::{DateTime, Utc};
use metrodeck_protocol::SyncTier;
use serde::{Deserialize, Serialize};

use crate::crypto::VaultCryptoProvider;
use crate::transport::VaultSyncTransport;

/// Public descriptor advertised by `/api/v1/tiers/capabilities` so the UI knows
/// which Tier 3 Enterprise plugins (KMS, HA Postgres/S3 sync, RBAC/SCIM, SIEM) are installed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginCapabilityDescriptor {
    pub id: String,
    pub name: String,
    pub version: String,
    pub tier: SyncTier,
    pub capabilities: Vec<String>,
}

/// Structured audit event emitted whenever E2EE vault or tier-sync operations occur.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultAuditEvent {
    pub action: String,
    pub tier: SyncTier,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<String>,
    pub entry_count: usize,
    pub detail: String,
    pub timestamp: DateTime<Utc>,
}

/// Tier 3 Enterprise audit hook seam (e.g., Splunk / Datadog / S3 Object Lock SIEM export).
pub trait VaultAuditHook: Send + Sync {
    fn hook_id(&self) -> &'static str;
    fn record(&self, event: &VaultAuditEvent);
}

/// Top-level Tier 3 Enterprise expansion plugin trait.
///
/// An external `metrodeck-enterprise` crate implements this trait and registers it
/// into `VaultPluginRegistry` at daemon startup to expand crypto, data/vault sync,
/// and compliance auditing without modifying MetroDeck Core.
pub trait EnterprisePlugin: Send + Sync {
    fn descriptor(&self) -> PluginCapabilityDescriptor;

    fn crypto_provider(&self) -> Option<Arc<dyn VaultCryptoProvider>> {
        None
    }

    fn sync_transport(&self) -> Option<Arc<dyn VaultSyncTransport>> {
        None
    }

    fn audit_hook(&self) -> Option<Arc<dyn VaultAuditHook>> {
        None
    }
}

/// Thread-safe plugin registry held by `AppState` (zero plugins in Tier 1/2 Core;
/// populated dynamically when a Tier 3 Enterprise plugin is attached).
#[derive(Default)]
pub struct VaultPluginRegistry {
    plugins: RwLock<Vec<Arc<dyn EnterprisePlugin>>>,
}

impl VaultPluginRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_plugin(&self, plugin: Arc<dyn EnterprisePlugin>) {
        if let Ok(mut guard) = self.plugins.write() {
            let id = plugin.descriptor().id;
            guard.retain(|p| p.descriptor().id != id);
            guard.push(plugin);
        }
    }

    pub fn list_descriptors(&self) -> Vec<PluginCapabilityDescriptor> {
        self.plugins
            .read()
            .map(|g| g.iter().map(|p| p.descriptor()).collect())
            .unwrap_or_default()
    }

    pub fn has_enterprise_plugins(&self) -> bool {
        self.plugins
            .read()
            .map(|g| g.iter().any(|p| p.descriptor().tier == SyncTier::Tier3Enterprise))
            .unwrap_or(false)
    }

    pub fn emit_audit(&self, event: &VaultAuditEvent) {
        if let Ok(guard) = self.plugins.read() {
            for p in guard.iter() {
                if let Some(hook) = p.audit_hook() {
                    hook.record(event);
                }
            }
        }
    }

    pub fn enterprise_sync_transport(&self) -> Option<Arc<dyn VaultSyncTransport>> {
        self.plugins
            .read()
            .ok()?
            .iter()
            .find_map(|p| p.sync_transport())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{PassphraseArgon2Provider, VaultCryptoProvider};
    use crate::envelope::{merge_envelopes, EncryptedVaultArchive};
    use crate::transport::{FilesystemEnvelopeTransport, VaultSyncTransport};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn argon2id_per_entry_roundtrip_and_wrong_passphrase_fails() {
        let prov = PassphraseArgon2Provider::with_params("correct-horse-battery", 8192, 1, 1).unwrap();
        let now = Utc::now();
        let sealed = prov
            .seal_entry("project-secrets/ssh_prod.secret", b"PRIVATE_KEY_DATA", None, now)
            .unwrap();
        assert_eq!(sealed.version, 2);
        assert_eq!(sealed.kdf, "argon2id");
        assert!(!sealed.ciphertext_b64.is_empty());

        let opened = prov.open_entry(&sealed).unwrap();
        assert_eq!(opened, b"PRIVATE_KEY_DATA");

        let wrong = PassphraseArgon2Provider::with_params("wrong-passphrase", 8192, 1, 1).unwrap();
        assert!(wrong.open_entry(&sealed).is_err());
    }

    #[test]
    fn archive_roundtrip_v2_and_legacy_v1_compat() {
        let prov = PassphraseArgon2Provider::with_params("super-secret-pass", 8192, 1, 1).unwrap();
        let payload = br#"{"project-secrets/a.secret":"MTIz"}"#;
        let arch = prov.seal_archive(payload, 1, None).unwrap();
        assert_eq!(arch.version, 2);
        assert_eq!(arch.kdf, "argon2id");
        assert_eq!(prov.open_archive(&arch).unwrap(), payload);

        // Verify v1 PBKDF2 envelope format still opens cleanly
        use base64::Engine as _;
        use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305};
        use ring::pbkdf2;
        use std::num::NonZeroU32;
        let salt = [7u8; 16];
        let nonce = [9u8; 12];
        let mut key_bytes = [0u8; 32];
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA256,
            NonZeroU32::new(100_000).unwrap(),
            &salt,
            b"super-secret-pass",
            &mut key_bytes,
        );
        let key = LessSafeKey::new(UnboundKey::new(&CHACHA20_POLY1305, &key_bytes).unwrap());
        let mut ct = payload.to_vec();
        key.seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(b"auto-entity-vault-v1"),
            &mut ct,
        )
        .unwrap();
        let legacy = EncryptedVaultArchive {
            version: 1,
            org_id: None,
            kdf: "pbkdf2-hmac-sha256".into(),
            kdf_params: None,
            iterations: 100_000,
            cipher: "chacha20-poly1305".into(),
            salt_b64: base64::engine::general_purpose::STANDARD.encode(salt),
            nonce_b64: base64::engine::general_purpose::STANDARD.encode(nonce),
            ciphertext_b64: base64::engine::general_purpose::STANDARD.encode(ct),
            created_at: Utc::now().to_rfc3339(),
            entry_count: 1,
        };
        assert_eq!(prov.open_archive(&legacy).unwrap(), payload);
    }

    #[tokio::test]
    async fn filesystem_transport_merges_without_clobbering_and_respects_tombstones() {
        let dir = std::env::temp_dir().join(format!(
            "mdt-vault-test-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let prov = PassphraseArgon2Provider::with_params("merge-passphrase", 8192, 1, 1).unwrap();
        let t1 = Utc::now();
        let t2 = t1 + chrono::Duration::seconds(10);

        let a_v1 = prov.seal_entry("project-secrets/a.secret", b"old_a", None, t1).unwrap();
        let b_v1 = prov.seal_entry("project-secrets/b.secret", b"val_b", None, t1).unwrap();
        let a_v2 = prov.seal_entry("project-secrets/a.secret", b"new_a", None, t2).unwrap();
        let b_del = prov.seal_tombstone("project-secrets/b.secret", None, t2).unwrap();
        let c_v1 = prov.seal_entry("project-secrets/c.secret", b"val_c", None, t1).unwrap();

        let (merged, report) = merge_envelopes(&[a_v1.clone(), b_v1.clone()], &[a_v2.clone(), b_del.clone(), c_v1.clone()]);
        assert_eq!(report.total_entries, 3);
        assert_eq!(report.tombstones, 1);
        assert_eq!(report.updated_from_remote, 3);

        let fs = FilesystemEnvelopeTransport::new(&dir, SyncTier::Tier2Hosted);
        fs.push_envelopes(&merged).await.unwrap();
        let loaded = fs.list_envelopes().await.unwrap();
        assert_eq!(loaded.len(), 3);
        let a_loaded = loaded.iter().find(|e| e.rel_path == "project-secrets/a.secret").unwrap();
        assert_eq!(prov.open_entry(a_loaded).unwrap(), b"new_a");
        let b_loaded = loaded.iter().find(|e| e.rel_path == "project-secrets/b.secret").unwrap();
        assert!(b_loaded.deleted);

        let _ = std::fs::remove_dir_all(&dir);
    }

    struct DummyAuditHook(Arc<AtomicUsize>);
    impl VaultAuditHook for DummyAuditHook {
        fn hook_id(&self) -> &'static str {
            "dummy_siem"
        }
        fn record(&self, _event: &VaultAuditEvent) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct DummyEnterprisePlugin(Arc<AtomicUsize>);
    impl EnterprisePlugin for DummyEnterprisePlugin {
        fn descriptor(&self) -> PluginCapabilityDescriptor {
            PluginCapabilityDescriptor {
                id: "enterprise-kms-siem".into(),
                name: "Enterprise KMS & SIEM".into(),
                version: "1.0.0".into(),
                tier: SyncTier::Tier3Enterprise,
                capabilities: vec!["kms".into(), "siem".into(), "rbac".into()],
            }
        }
        fn audit_hook(&self) -> Option<Arc<dyn VaultAuditHook>> {
            Some(Arc::new(DummyAuditHook(self.0.clone())))
        }
    }

    #[test]
    fn tier3_enterprise_plugin_registry_seam_works() {
        let reg = VaultPluginRegistry::new();
        assert!(!reg.has_enterprise_plugins());
        let counter = Arc::new(AtomicUsize::new(0));
        reg.register_plugin(Arc::new(DummyEnterprisePlugin(counter.clone())));
        assert!(reg.has_enterprise_plugins());
        assert_eq!(reg.list_descriptors().len(), 1);
        reg.emit_audit(&VaultAuditEvent {
            action: "vault.sync".into(),
            tier: SyncTier::Tier3Enterprise,
            org_id: Some("org_acme".into()),
            entry_count: 4,
            detail: "synced".into(),
            timestamp: Utc::now(),
        });
        assert_eq!(counter.load(Ordering::SeqCst), 1);
    }
}
