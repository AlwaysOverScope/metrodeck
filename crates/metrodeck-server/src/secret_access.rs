//! Bulk secret-access verification.
//!
//! After a vault is connected (or a new host restores a synced workspace), every stored secret
//! reference should still resolve on this host. This module walks all Project Secrets and every
//! vault-backed Integration, resolves each one through the same code path agents use at runtime,
//! and reports which ones fail — for every supported backend (Bitwarden `bws://` / `bw://`,
//! 1Password `op://`, HashiCorp Vault / OpenBao `vault://`, Infisical `infisical://`, host
//! `env://`, and the local Vault). Resolved values are dropped immediately and never returned.

use std::time::Duration;

use futures_util::stream::{self, StreamExt};
use metrodeck_protocol::{ProjectSecretSpec, ProviderIntegration, SecretSource};
use serde::Serialize;
use serde_json::{json, Value};

use crate::state::AppState;

/// Upper bound for resolving a single reference (the CLIs have their own shorter timeouts).
const PER_ITEM_TIMEOUT: Duration = Duration::from_secs(30);
/// How many references are resolved in parallel.
const CONCURRENCY: usize = 4;

/// Which stored object a reference belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessTargetKind {
    ProjectSecret,
    Integration,
}

/// One stored secret (or secret pointer) to verify.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessTarget {
    pub kind: AccessTargetKind,
    pub id: String,
    pub name: String,
    /// Backend family: `bitwarden`, `one_password`, `hashicorp_vault`, `infisical`, `host_env`,
    /// `local_vault`, or `unknown`.
    pub backend: &'static str,
    /// The external pointer (`bws://…`, `op://…`). Pointers are not secret values.
    pub reference: Option<String>,
}

/// Result of resolving one target.
#[derive(Debug, Clone, Serialize)]
pub struct AccessCheckItem {
    pub kind: AccessTargetKind,
    pub id: String,
    pub name: String,
    pub backend: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<&'static str>,
}

/// Map an external reference URI to its backend family by scheme.
pub fn backend_for_reference(reference: &str) -> &'static str {
    let r = reference.trim();
    if r.starts_with("bws://") || r.starts_with("bw://") {
        "bitwarden"
    } else if r.starts_with("op://") {
        "one_password"
    } else if r.starts_with("vault://") {
        "hashicorp_vault"
    } else if r.starts_with("infisical://") {
        "infisical"
    } else if r.starts_with("env://") {
        "host_env"
    } else {
        "unknown"
    }
}

fn backend_for_source(source: &SecretSource) -> &'static str {
    match source {
        SecretSource::LocalVault => "local_vault",
        SecretSource::HostEnv => "host_env",
        SecretSource::OnePassword => "one_password",
        SecretSource::Bitwarden => "bitwarden",
        SecretSource::HashicorpVault => "hashicorp_vault",
        SecretSource::Infisical => "infisical",
    }
}

fn non_empty(s: Option<&str>) -> Option<String> {
    s.map(str::trim).filter(|s| !s.is_empty()).map(String::from)
}

/// Collect every Project Secret and every vault-backed Integration that should resolve on this
/// host. Integrations without an `external_secret_ref` keep their credentials in this host's
/// local profile only, so there is nothing to resolve for them here.
pub fn collect_targets(
    secrets: &[ProjectSecretSpec],
    integrations: &[ProviderIntegration],
) -> Vec<AccessTarget> {
    let mut out = Vec::new();
    for s in secrets {
        let reference = non_empty(s.external_ref.as_deref());
        let backend = reference
            .as_deref()
            .map(backend_for_reference)
            .filter(|b| *b != "unknown")
            .unwrap_or_else(|| backend_for_source(&s.source));
        out.push(AccessTarget {
            kind: AccessTargetKind::ProjectSecret,
            id: s.id.clone(),
            name: s.name.clone(),
            backend,
            reference,
        });
    }
    for i in integrations {
        if let Some(reference) = non_empty(i.metadata.get("external_secret_ref").map(String::as_str)) {
            out.push(AccessTarget {
                kind: AccessTargetKind::Integration,
                id: i.id.clone(),
                name: i.name.clone(),
                backend: backend_for_reference(&reference),
                reference: Some(reference),
            });
        }
    }
    out
}

/// A short, backend-specific next step for a failed reference.
pub fn hint_for_failure(backend: &str, error: &str) -> Option<&'static str> {
    let e = error.to_ascii_lowercase();
    if e.contains("failed to launch") || e.contains("failed to run") || e.contains("not installed") {
        return Some("This vault's CLI is not installed (or not on PATH) for the MetroDeck daemon on this host.");
    }
    match backend {
        "bitwarden" => Some(
            "Make sure this host's Bitwarden machine account (Secrets Manager) or vault session has access to the project or item holding this secret.",
        ),
        "one_password" => Some("Sign in to the 1Password CLI (`op signin`) on this host and check the vault/item path."),
        "hashicorp_vault" => Some("Log in to Vault/OpenBao on this host (`vault login`) and check the path and field."),
        "infisical" => Some("Log in to the Infisical CLI on this host and check the environment and secret name."),
        "host_env" => Some("Set this environment variable for the MetroDeck daemon on this host."),
        "local_vault" => Some(
            "This secret's value is stored only in another host's local Vault. Re-enter it here, move it to a shared vault, or enable encrypted vault sync.",
        ),
        _ => None,
    }
}

async fn resolve_target(
    state: &AppState,
    target: &AccessTarget,
    secrets: &[ProjectSecretSpec],
) -> Result<(), String> {
    let fut = async {
        match target.kind {
            AccessTargetKind::ProjectSecret => {
                let spec = secrets
                    .iter()
                    .find(|s| s.id == target.id)
                    .ok_or_else(|| "secret no longer exists".to_string())?;
                crate::secrets::resolve_secret_value(state, spec).await.map(drop)
            }
            AccessTargetKind::Integration => {
                let reference = target.reference.as_deref().unwrap_or_default();
                crate::secrets::resolve_external_ref_for_state(Some(state), reference)
                    .await
                    .map(drop)
            }
        }
    };
    match tokio::time::timeout(PER_ITEM_TIMEOUT, fut).await {
        Ok(r) => r,
        Err(_) => Err(format!("timed out after {}s", PER_ITEM_TIMEOUT.as_secs())),
    }
}

/// Resolve the given targets and build the report. `backend_filter` limits the check to one
/// backend family (e.g. `bitwarden` right after Bitwarden is connected).
pub async fn verify_secret_access(state: &AppState, backend_filter: Option<&str>) -> Value {
    let secrets = state.store.list_project_secrets().unwrap_or_default();
    let integrations = state.store.list_provider_integrations().unwrap_or_default();
    let targets: Vec<AccessTarget> = collect_targets(&secrets, &integrations)
        .into_iter()
        .filter(|t| backend_filter.map(|b| t.backend == b).unwrap_or(true))
        .collect();

    // Iterate owned targets: a closure over `&AccessTarget` makes the handler future fail the
    // `Send` higher-ranked lifetime check that axum requires.
    let secrets_ref = &secrets;
    let items: Vec<AccessCheckItem> = stream::iter(targets.into_iter().map(|t| {
            async move {
                let res = resolve_target(state, &t, secrets_ref).await;
                let (ok, error) = match res {
                    Ok(()) => (true, None),
                    Err(e) => (false, Some(e)),
                };
                let hint = error.as_deref().and_then(|e| hint_for_failure(t.backend, e));
                AccessCheckItem {
                    kind: t.kind,
                    id: t.id,
                    name: t.name,
                    backend: t.backend,
                    reference: t.reference,
                    ok,
                    hint,
                    error,
                }
            }
        }))
        .buffer_unordered(CONCURRENCY)
        .collect()
        .await;

    build_report(items)
}

/// Summarise per-item results (pure; unit-tested).
pub fn build_report(mut items: Vec<AccessCheckItem>) -> Value {
    items.sort_by(|a, b| a.ok.cmp(&b.ok).then_with(|| a.name.cmp(&b.name)));
    let checked = items.len();
    let failed = items.iter().filter(|i| !i.ok).count();
    let mut by_backend = serde_json::Map::new();
    for i in &items {
        let entry = by_backend
            .entry(i.backend.to_string())
            .or_insert_with(|| json!({ "checked": 0, "failed": 0 }));
        entry["checked"] = json!(entry["checked"].as_u64().unwrap_or(0) + 1);
        if !i.ok {
            entry["failed"] = json!(entry["failed"].as_u64().unwrap_or(0) + 1);
        }
    }
    let message = if checked == 0 {
        "No stored secrets or vault-backed integrations to verify.".to_string()
    } else if failed == 0 {
        format!("All {checked} secret(s) resolve on this host.")
    } else {
        format!("{failed} of {checked} secret(s) cannot be resolved on this host.")
    };
    json!({
        "ok": failed == 0,
        "checked": checked,
        "passed": checked - failed,
        "failed": failed,
        "by_backend": by_backend,
        "items": items,
        "message": message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str, backend: &'static str, ok: bool) -> AccessCheckItem {
        AccessCheckItem {
            kind: AccessTargetKind::ProjectSecret,
            id: name.into(),
            name: name.into(),
            backend,
            reference: None,
            ok,
            error: if ok { None } else { Some("boom".into()) },
            hint: None,
        }
    }

    #[test]
    fn maps_every_supported_scheme() {
        assert_eq!(backend_for_reference("bws://c4021d3d-0000-0000-0000-000000000000"), "bitwarden");
        assert_eq!(backend_for_reference("bw://Homelab#notes"), "bitwarden");
        assert_eq!(backend_for_reference("op://Homelab/Prod/private_key"), "one_password");
        assert_eq!(backend_for_reference("vault://secret/prod#key"), "hashicorp_vault");
        assert_eq!(backend_for_reference("infisical://prod/API_KEY"), "infisical");
        assert_eq!(backend_for_reference("env://DEPLOY_KEY"), "host_env");
        assert_eq!(backend_for_reference("  bws://x  "), "bitwarden");
        assert_eq!(backend_for_reference("ftp://nope"), "unknown");
    }

    #[test]
    fn report_counts_failures_per_backend_and_lists_failures_first() {
        let r = build_report(vec![
            item("a", "bitwarden", true),
            item("b", "bitwarden", false),
            item("c", "one_password", true),
        ]);
        assert_eq!(r["ok"], json!(false));
        assert_eq!(r["checked"], json!(3));
        assert_eq!(r["failed"], json!(1));
        assert_eq!(r["by_backend"]["bitwarden"]["failed"], json!(1));
        assert_eq!(r["by_backend"]["one_password"]["checked"], json!(1));
        assert_eq!(r["items"][0]["name"], json!("b"));
    }

    #[test]
    fn empty_report_is_ok() {
        let r = build_report(vec![]);
        assert_eq!(r["ok"], json!(true));
        assert_eq!(r["checked"], json!(0));
    }

    #[test]
    fn every_backend_has_a_failure_hint() {
        for b in ["bitwarden", "one_password", "hashicorp_vault", "infisical", "host_env", "local_vault"] {
            assert!(hint_for_failure(b, "some error").is_some(), "{b}");
        }
    }

    #[test]
    fn report_never_contains_secret_values() {
        let r = build_report(vec![item("a", "bitwarden", true)]);
        let s = r.to_string();
        assert!(!s.contains("\"value\""));
    }
}
