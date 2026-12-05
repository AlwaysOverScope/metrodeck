//! `mdt-cli` — Unified command-line helper for registering and checking host-side MetroDeck tools.
//!
//! Loads JSON/TOML tool manifests from disk (such as `custom-tools/`), validates their schema,
//! registers them with `metrodeck-daemon`, and probes health of companion tool services.

use mdt_sdk::{ServiceHealthCheck, ToolManifest, check_health};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};

/// Return all built-in tool manifests from `mdt-invoice` and `mdt-stt`.
pub fn builtin_manifests(invoice_url: &str, stt_url: &str) -> Vec<ToolManifest> {
    let mut manifests = Vec::new();
    manifests.extend(mdt_invoice::default_manifests(invoice_url));
    manifests.extend(mdt_stt::default_manifests(stt_url));
    manifests
}

#[derive(Debug, Deserialize)]
struct ManifestBundle {
    tools: Vec<ToolManifest>,
}

/// Load a single `.json` or `.toml` custom tool manifest file.
///
/// JSON files may contain either a single `ToolManifest` object, a JSON array of
/// `ToolManifest` objects, or `{ "tools": [ ... ] }`.
/// TOML files may contain a single `ToolManifest` table or `{ tools = [ ... ] }`.
pub fn load_manifests_from_file(path: &Path) -> Result<Vec<ToolManifest>> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("read manifest file {}", path.display()))?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    let manifests = match ext.as_str() {
        "json" => {
            let trimmed = raw.trim_start();
            if trimmed.starts_with('[') {
                serde_json::from_str::<Vec<ToolManifest>>(&raw)
                    .with_context(|| format!("parse JSON manifest array {}", path.display()))?
            } else {
                let value: serde_json::Value = serde_json::from_str(&raw)
                    .with_context(|| format!("parse JSON manifest {}", path.display()))?;
                if value.get("tools").is_some() {
                    serde_json::from_value::<ManifestBundle>(value)
                        .with_context(|| format!("parse JSON manifest bundle {}", path.display()))?
                        .tools
                } else {
                    vec![
                        serde_json::from_value::<ToolManifest>(value)
                            .with_context(|| format!("parse ToolManifest {}", path.display()))?,
                    ]
                }
            }
        }
        "toml" => {
            if let Ok(bundle) = toml::from_str::<ManifestBundle>(&raw) {
                bundle.tools
            } else {
                vec![
                    toml::from_str::<ToolManifest>(&raw)
                        .with_context(|| format!("parse TOML ToolManifest {}", path.display()))?,
                ]
            }
        }
        other => bail!(
            "unsupported manifest extension '.{other}' for {}",
            path.display()
        ),
    };

    for m in &manifests {
        validate_manifest(m, path)?;
    }

    Ok(manifests)
}

/// Scan `dir` for `.json` and `.toml` custom tool manifest files in sorted filename order.
pub fn load_manifests_from_dir(dir: &Path) -> Result<Vec<(PathBuf, ToolManifest)>> {
    if !dir.is_dir() {
        bail!("manifest directory '{}' does not exist or is not a directory", dir.display());
    }

    let mut files = Vec::new();
    for entry in fs::read_dir(dir).with_context(|| format!("read directory {}", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let is_manifest = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("json") || e.eq_ignore_ascii_case("toml"));
        if is_manifest {
            files.push(path);
        }
    }
    files.sort();

    let mut loaded = Vec::new();
    for path in files {
        for manifest in load_manifests_from_file(&path)? {
            loaded.push((path.clone(), manifest));
        }
    }
    Ok(loaded)
}

fn validate_manifest(m: &ToolManifest, source: &Path) -> Result<()> {
    if m.name.trim().is_empty() {
        bail!("manifest in {} has empty 'name'", source.display());
    }
    if m.provider_id.trim().is_empty() {
        bail!(
            "manifest '{}' in {} has empty 'provider_id'",
            m.name,
            source.display()
        );
    }
    Ok(())
}

/// Concurrently probe `/health` on `metrodeck` core and the standard tool providers.
pub async fn probe_services(
    core_url: &str,
    invoice_url: &str,
    stt_url: &str,
) -> Vec<ServiceHealthCheck> {
    let (core, invoice, stt) = tokio::join!(
        check_health("metrodeck-core", core_url),
        check_health("mdt-invoice", invoice_url),
        check_health("mdt-stt", stt_url),
    );
    vec![core, invoice, stt]
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdt_sdk::{PolicyEffect, health_router, register_tools};
    use axum::{Json, Router, routing::post};
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    #[test]
    fn loads_example_custom_tool_manifest_from_repo() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../custom-tools");
        let loaded = load_manifests_from_dir(&dir).expect("load custom-tools dir");
        assert!(!loaded.is_empty(), "expected at least one example custom tool");
        for (_, m) in &loaded {
            assert_eq!(m.default_effect, PolicyEffect::Deny);
            assert!(m.declared_permissions.requires_operator_opt_in);
        }
    }

    #[tokio::test]
    async fn registers_builtin_manifests_and_probes_health() {
        let registered: Arc<Mutex<Vec<ToolManifest>>> = Arc::new(Mutex::new(Vec::new()));
        let reg_clone = registered.clone();

        let mock_core = Router::new()
            .route(
                "/api/v1/tools",
                post(move |Json(tool): Json<ToolManifest>| async move {
                    let name = tool.name.clone();
                    reg_clone.lock().unwrap().push(tool);
                    Json(json!({ "tool": { "name": name } }))
                }),
            )
            .merge(health_router("metrodeck-core", "0.1.0"));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, mock_core).await.unwrap();
        });

        let core_url = format!("http://{addr}");
        let manifests = builtin_manifests(
            mdt_invoice::DEFAULT_ENDPOINT,
            mdt_stt::DEFAULT_ENDPOINT,
        );
        assert!(manifests.len() >= 5);

        let resps = register_tools(&core_url, &manifests).await.unwrap();
        assert_eq!(resps.len(), manifests.len());
        assert_eq!(registered.lock().unwrap().len(), manifests.len());

        let checks = probe_services(&core_url, "http://127.0.0.1:1", "http://127.0.0.1:1").await;
        assert!(checks[0].reachable);
        assert!(!checks[1].reachable);

        server.abort();
    }
}
