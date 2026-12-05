//! MetroDeck Extensions v2 Manager, Core Catalog, Vault Secrets, MCP Discovery,
//! Browser Preview, Fleet Agent Rules, and Execution Engine.
//!
//! ## Module Layout
//! - `catalog` — Curated Core Extensions catalog (`core.*`) and startup seeding.
//! - `runtime` — Tool/policy synchronization, MCP stdio/HTTP discovery, and action execution.
//! - `agent_rules` — Fleet-wide global rules and attached Markdown knowledge base (`core.agent_rules`).
//! - `browser` — Built-in desktop browser preview tab registry and REST handlers (`core.browser`).
//! - `api` — HTTP REST handlers for `/api/v1/extensions*` lifecycle, testing, and SemVer upgrades.
//!
//! ## Strict `portable/` vs `vault/` Boundary
//! Extension manifests, settings, scopes, and permission modes live in SQLite & `portable/extensions/`
//! (safe for encrypted sync). Secret values live strictly in `data/vault/extensions/<id>/secrets.json`
//! (`0o600` on Unix) and are injected **only** on the trusted host/Infra at execution time.

mod agent_rules;
mod api;
mod browser;
mod catalog;
mod runtime;

pub use agent_rules::{
    execute_agent_rules_action, render_fleet_rules_markdown, FleetRuleResource,
};
pub use api::{
    api_delete_extension, api_discover_extension, api_get_extension, api_install_extension,
    api_list_extensions, api_preview_extension_source, api_test_extension_action,
    api_update_extension, api_upgrade_all_extensions, api_upgrade_extension,
};
pub(crate) use api::read_bounded_manifest_bytes;
pub use browser::{
    api_close_browser_tab, api_list_browser_tabs, api_open_browser_tab, execute_browser_action,
    BrowserPreviewTab, ListBrowserTabsQuery,
};
pub use catalog::{core_catalog_definitions, ensure_default_core_extensions};
pub use runtime::{
    cleanup_extension_tools_and_policy, execute_extension_action, sync_extension_to_tools_and_policy,
};

use std::collections::BTreeMap;
use std::path::PathBuf;

use axum::http::StatusCode;
use axum::Json;
use metrodeck_protocol::{CompatibilityRequirements, ExtensionKind, ExtensionPackage};
use serde_json::{json, Value};

use crate::infra_registry::vault_root_dir;
use crate::state::AppState;

pub(super) type ApiResult<T> = Result<Json<T>, (StatusCode, Json<Value>)>;

pub(super) fn api_err(code: StatusCode, msg: impl Into<String>) -> (StatusCode, Json<Value>) {
    (code, Json(json!({ "ok": false, "error": msg.into() })))
}

// ============================================================================
// Local Vault for Extension Secrets (NEVER exported to portable/ or SQLite)
// ============================================================================

pub(super) const MAX_STT_AUDIO_BYTES: usize = 15 * 1024 * 1024;

/// Strictly validate an extension ID so path traversal (`..`, `/`, `\`, NUL) is impossible.
pub fn validate_extension_id(ext_id: &str) -> Result<(), String> {
    let trimmed = ext_id.trim();
    if trimmed.is_empty() || trimmed.len() > 80 {
        return Err("extension id must be between 1 and 80 characters".into());
    }
    if trimmed == "." || trimmed == ".." || trimmed.contains("..") {
        return Err(format!("invalid extension id '{trimmed}': path traversal segments are not allowed"));
    }
    let first = trimmed.chars().next().unwrap_or('_');
    if !first.is_ascii_alphanumeric() {
        return Err(format!("invalid extension id '{trimmed}': must start with an ASCII letter or digit"));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        return Err(format!(
            "invalid extension id '{trimmed}': only ASCII letters, digits, '.', '-', and '_' are allowed"
        ));
    }
    Ok(())
}

/// Validate an outbound HTTP(S) URL against SSRF metadata/link-local targets and optional
/// `required_domains` allowlists.
pub(crate) fn validate_outbound_http_url(
    raw: &str,
    required_domains: &[String],
) -> Result<reqwest::Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("URL is empty".into());
    }
    let parsed = reqwest::Url::parse(trimmed).map_err(|e| format!("invalid URL '{trimmed}': {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("only http:// and https:// URLs are permitted".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("embedded credentials in URLs are not permitted".into());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "URL must include a host".to_string())?;
    let bare = host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    if bare == "metadata.google.internal" || bare == "metadata.goog" {
        return Err(format!("blocked cloud metadata host '{bare}'"));
    }
    let is_blocked_v4 = |v4: std::net::Ipv4Addr| -> bool {
        let o = v4.octets();
        let is_alibaba_meta = o == [100, 100, 100, 200];
        v4.is_link_local()
            || v4.is_unspecified()
            || v4.is_broadcast()
            || v4.is_multicast()
            || is_alibaba_meta
    };
    if let Ok(ip) = bare.parse::<std::net::IpAddr>() {
        let blocked = match ip {
            std::net::IpAddr::V4(v4) => is_blocked_v4(v4),
            std::net::IpAddr::V6(v6) => {
                let segs = v6.segments();
                let is_link_local = (segs[0] & 0xffc0) == 0xfe80;
                // Deprecated IPv6 site-local (`fec0::/10`)
                let is_site_local = (segs[0] & 0xffc0) == 0xfec0;
                // AWS EC2 IPv6 IMDS (`fd00:ec2::254`)
                let is_aws_imds_v6 = segs == [0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254];
                // NAT64 well-known (`64:ff9b::/96`) & local-use (`64:ff9b:1::/48`)
                let is_nat64 = segs[0] == 0x0064
                    && segs[1] == 0xff9b
                    && ((segs[2] == 0 && segs[3] == 0 && segs[4] == 0 && segs[5] == 0)
                        || segs[2] == 0x0001);
                // 6to4 (`2002::/16`)
                let is_6to4 = segs[0] == 0x2002;
                // Deprecated IPv4-compatible IPv6 (`::/96`, excluding `::1` loopback)
                let is_v4_compat =
                    segs[0..6] == [0, 0, 0, 0, 0, 0] && !v6.is_loopback() && !v6.is_unspecified();
                let is_mapped_blocked = v6.to_ipv4_mapped().is_some_and(is_blocked_v4);
                is_link_local
                    || is_site_local
                    || v6.is_unspecified()
                    || v6.is_multicast()
                    || is_aws_imds_v6
                    || is_nat64
                    || is_6to4
                    || is_v4_compat
                    || is_mapped_blocked
            }
        };
        if blocked {
            return Err(format!("blocked link-local/metadata/special IP host '{bare}'"));
        }
    }
    if !required_domains.is_empty() {
        let allowed = required_domains.iter().any(|dom| {
            let clean = dom.trim().trim_start_matches("*.").to_ascii_lowercase();
            !clean.is_empty() && (bare == clean || bare.ends_with(&format!(".{clean}")))
        });
        if !allowed {
            return Err(format!(
                "target host '{bare}' is not permitted by extension required_domains ({})",
                required_domains.join(", ")
            ));
        }
    }
    Ok(parsed)
}

/// Stricter variant of `validate_outbound_http_url` for remote manifest / Git / KB fetches:
/// additionally blocks loopback, private RFC1918/CGNAT, IPv6 ULA, and local/internal hostnames.
pub(crate) fn validate_outbound_remote_http_url(
    raw: &str,
    required_domains: &[String],
) -> Result<reqwest::Url, String> {
    let parsed = validate_outbound_http_url(raw, required_domains)?;
    let host = parsed
        .host_str()
        .ok_or_else(|| "URL must include a host".to_string())?;
    let bare = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if bare == "localhost"
        || bare.ends_with(".localhost")
        || bare.ends_with(".local")
        || bare.ends_with(".internal")
    {
        return Err(format!("blocked private/loopback host '{bare}'"));
    }
    let is_private_v4 = |v4: std::net::Ipv4Addr| -> bool {
        let o = v4.octets();
        let is_cgnat = o[0] == 100 && (o[1] & 0xc0) == 64;
        v4.is_private() || v4.is_loopback() || is_cgnat
    };
    if let Ok(ip) = bare.parse::<std::net::IpAddr>() {
        let blocked = match ip {
            std::net::IpAddr::V4(v4) => is_private_v4(v4),
            std::net::IpAddr::V6(v6) => {
                let seg0 = v6.segments()[0];
                let is_ula = (seg0 & 0xfe00) == 0xfc00;
                v6.is_loopback()
                    || is_ula
                    || v6.to_ipv4_mapped().is_some_and(is_private_v4)
            }
        };
        if blocked {
            return Err(format!("blocked private/loopback IP host '{bare}'"));
        }
    }
    Ok(parsed)
}

fn extension_secrets_path(state: &AppState, ext_id: &str) -> Result<PathBuf, String> {
    validate_extension_id(ext_id)?;
    let ext_root = vault_root_dir(state).join("extensions");
    let target_dir = ext_root.join(ext_id.trim());
    if target_dir.parent() != Some(ext_root.as_path()) {
        return Err("extension secret path escaped vault root".into());
    }
    Ok(target_dir.join("secrets.json"))
}

pub fn load_extension_secrets(state: &AppState, ext_id: &str) -> BTreeMap<String, String> {
    let Ok(path) = extension_secrets_path(state, ext_id) else {
        return BTreeMap::new();
    };
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<BTreeMap<String, String>>(&raw).ok())
        .unwrap_or_default()
}

pub fn save_extension_secrets(
    state: &AppState,
    ext_id: &str,
    updates: &BTreeMap<String, String>,
) -> Result<(), String> {
    let mut current = load_extension_secrets(state, ext_id);
    for (k, v) in updates {
        let key = k.trim().to_string();
        if key.is_empty() {
            continue;
        }
        if v.trim().is_empty() {
            current.remove(&key);
        } else {
            current.insert(key, v.clone());
        }
    }
    let path = extension_secrets_path(state, ext_id)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create extension vault dir failed: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    let body = serde_json::to_string_pretty(&current)
        .map_err(|e| format!("serialize extension secrets failed: {e}"))?;
    // Write secret file atomically with restrictive 0600 permissions on Unix (no umask TOCTOU window).
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| format!("open extension vault secrets failed: {e}"))?;
        f.write_all(body.as_bytes())
            .map_err(|e| format!("write extension vault secrets failed: {e}"))?;
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        std::fs::write(&path, body)
            .map_err(|e| format!("write extension vault secrets failed: {e}"))?;
    }
    Ok(())
}

pub fn delete_extension_secrets(state: &AppState, ext_id: &str) {
    let Ok(path) = extension_secrets_path(state, ext_id) else {
        return;
    };
    let ext_root = vault_root_dir(state).join("extensions");
    if let Some(parent) = path.parent() {
        if parent.starts_with(&ext_root) && parent != ext_root.as_path() {
            let _ = std::fs::remove_dir_all(parent);
        }
    }
}

/// Compare two SemVer-like strings (`"1.1.0"`, `"v1.2.3"`). Returns `true` iff `candidate > current`.
pub fn semver_is_newer(candidate: &str, current: &str) -> bool {
    let parse = |raw: &str| -> (u64, u64, u64) {
        let cleaned = raw
            .trim()
            .trim_start_matches('v')
            .trim_start_matches('V')
            .split(['-', '+'])
            .next()
            .unwrap_or("");
        let mut parts = cleaned.split('.');
        let major = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        let minor = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        let patch = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        (major, minor, patch)
    };
    parse(candidate) > parse(current)
}

/// Annotate an `ExtensionPackage` with live `is_set` flags from local Vault (never exposing values),
/// latest available catalog version status (`available_version`, `update_available`), and live
/// compatibility report against the active daemon.
pub fn hydrate_secret_flags(state: &AppState, mut ext: ExtensionPackage) -> ExtensionPackage {
    let secrets = load_extension_secrets(state, &ext.id);
    for field in &mut ext.secret_fields {
        field.is_set = secrets
            .get(&field.key)
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false);
    }
    let catalog = core_catalog_definitions();
    if let Some(cat) = catalog.iter().find(|c| c.id == ext.id) {
        let newer = semver_is_newer(&cat.version, &ext.version);
        ext.available_version = Some(cat.version.clone());
        ext.update_available = newer;
    } else if ext.available_version.as_deref().is_some() {
        ext.update_available = ext
            .available_version
            .as_deref()
            .map(|av| semver_is_newer(av, &ext.version))
            .unwrap_or(false);
    } else {
        ext.update_available = false;
    }
    ext.compatibility = crate::compat::effective_extension_compatibility(&ext, &catalog);
    let core_status_map: std::collections::HashMap<String, bool> = state
        .store
        .list_extensions()
        .unwrap_or_default()
        .into_iter()
        .filter(|e| e.kind == ExtensionKind::Core)
        .map(|e| (e.id, e.enabled))
        .collect();
    let target = crate::compat::DaemonCompatProfile::current();
    ext.compatibility_report = Some(crate::compat::evaluate_extension_compatibility(
        &ext,
        &target,
        &catalog,
        &core_status_map,
        None,
    ));
    ext
}

pub(super) fn core_compat(apis: &[&str]) -> CompatibilityRequirements {
    CompatibilityRequirements {
        min_daemon_version: Some("0.2.0".into()),
        max_daemon_version: None,
        protocol_version: Some(1),
        uses_apis: apis.iter().map(|s| (*s).to_string()).collect(),
        min_sdk_version: None,
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use super::catalog::catalog_item_to_package;
    use metrodeck_protocol::{
        ExtensionActionSpec, ExtensionKind, ExtensionPermissionMode, ExtensionRuntime,
        ExtensionScope, ExtensionSecretField, HealthState, ToolInvokeRequest,
    };
    use chrono::Utc;
    use uuid::Uuid;
    use metrodeck_store::Store;
    use crate::state::AppConfig;

    #[tokio::test]
    async fn extension_vault_secrets_and_script_execution_isolate_secrets() {
        let tmp = std::env::temp_dir().join(format!("ae-ext-test-{}", Uuid::now_v7().simple()));
        let cfg = AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        };
        let store = Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);

        let ext = ExtensionPackage {
            id: "ext-demo-echo".into(),
            name: "Demo Echo Extension".into(),
            version: "0.1.0".into(),
            available_version: None,
            update_available: false,
            description: "Custom script building on GitHub Core".into(),
            kind: ExtensionKind::Custom,
            runtime: ExtensionRuntime::Script,
            extends_core: vec!["core.github".into()],
            source_url: None,
            endpoint: "sh".into(),
            args: vec![
                "-c".into(),
                r#"printf '{"ok":true,"result":{"got_secret":"%s","extends":"%s"}}' "$DEMO_API_KEY" "$METRODECK_CORE_EXTS""#.into(),
            ],
            target_infra_id: None,
            enabled: true,
            permission_mode: ExtensionPermissionMode::AutoAllow,
            scope: ExtensionScope::SelectedProjects,
            project_ids: vec!["prj-1".into()],
            config_schema: vec![],
            config_values: BTreeMap::new(),
            secret_fields: vec![ExtensionSecretField {
                key: "DEMO_API_KEY".into(),
                label: "Demo Key".into(),
                required: true,
                description: "".into(),
                is_set: false,
            }],
            actions: vec![ExtensionActionSpec {
                name: "demo.ping".into(),
                description: "Ping".into(),
                args_hint: "{}".into(),
                default_effect: None,
                expose_to_lockai: true,
                review_workflow: None,
            }],
            required_domains: vec![],
            compatibility: Default::default(),
            compatibility_report: None,
            auto_disabled_reason: None,
            health: HealthState::Healthy,
            health_detail: None,
            tags: vec!["custom".into()],
            installed_at: Utc::now(),
            updated_at: Utc::now(),
        };

        let (saved, _) = state.store.upsert_extension(ext).unwrap();
        save_extension_secrets(
            &state,
            &saved.id,
            &BTreeMap::from([("DEMO_API_KEY".into(), "super-secret-xyz".into())]),
        )
        .unwrap();
        sync_extension_to_tools_and_policy(&state, &saved).unwrap();

        // Hydrated record reports is_set=true without containing secret string anywhere
        let hydrated = hydrate_secret_flags(&state, saved.clone());
        assert!(hydrated.secret_fields[0].is_set);
        let serialized = serde_json::to_string(&hydrated).unwrap();
        assert!(!serialized.contains("super-secret-xyz"));

        // Scoped rule generated for project prj-1
        let rules = state.store.list_permission_rules().unwrap();
        assert!(rules.iter().any(|r| r.subject == "project:prj-1" && r.capability == "demo.ping"));

        // Script execution receives Vault secret + extends_core env var cleanly
        let out = execute_extension_action(
            &state,
            &saved,
            &ToolInvokeRequest {
                tool_name: "demo.ping".into(),
                requester_entity_id: None,
                project_id: Some("prj-1".into()),
                args: json!({}),
                metadata: BTreeMap::new(),
            },
        )
        .await
        .unwrap();
        assert_eq!(out["got_secret"], "super-secret-xyz");
        assert_eq!(out["extends"], "core.github");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn android_deploy_catalog_and_manifest_are_valid() {
        let catalog = core_catalog_definitions();
        let item = catalog
            .iter()
            .find(|c| c.id == "ext.android_deploy")
            .expect("ext.android_deploy should exist in catalog");
        let pkg = catalog_item_to_package(item.clone());
        assert_eq!(pkg.runtime, ExtensionRuntime::Script);
        assert_eq!(pkg.actions.len(), 7);
        assert!(pkg.actions.iter().any(|a| a.name == "android.deploy_apk"));
        assert!(pkg.actions.iter().any(|a| a.name == "android.build_and_deploy"));
        assert_eq!(
            pkg.config_values.get("timeout_secs").and_then(|v| v.as_u64()),
            Some(300)
        );

        let manifest_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../custom-tools/android-deploy/metrodeck-extension.json");
        let raw = std::fs::read_to_string(&manifest_path)
            .expect("custom-tools/android-deploy/metrodeck-extension.json should exist");
        let parsed: ExtensionPackage = serde_json::from_str(&raw)
            .expect("android-deploy manifest should deserialize as ExtensionPackage");
        assert_eq!(parsed.id, "ext.android_deploy");
        assert_eq!(parsed.actions.len(), 7);
    }

    #[test]
    fn semver_comparison_and_core_stt_upgrade_detection() {
        assert!(semver_is_newer("1.1.0", "1.0.0"));
        assert!(semver_is_newer("v2.0.0", "1.9.9"));
        assert!(semver_is_newer("1.0.1", "1.0.0"));
        assert!(!semver_is_newer("1.0.0", "1.0.0"));
        assert!(!semver_is_newer("0.9.9", "1.0.0"));

        let stt = core_catalog_definitions()
            .into_iter()
            .find(|c| c.id == "core.stt")
            .expect("core.stt in catalog");
        assert!(semver_is_newer(&stt.version, "1.0.0"));
    }

    #[test]
    fn extension_id_and_outbound_url_validators_block_traversal_and_ssrf() {
        assert!(validate_extension_id("core.stt").is_ok());
        assert!(validate_extension_id("ext_my-tool.1").is_ok());
        assert!(validate_extension_id("..").is_err());
        assert!(validate_extension_id(".").is_err());
        assert!(validate_extension_id("a..b").is_err());
        assert!(validate_extension_id("../vault").is_err());
        assert!(validate_extension_id("").is_err());

        // Cloud metadata & credentials-in-URL are blocked
        assert!(validate_outbound_http_url("http://169.254.169.254/latest/meta-data", &[]).is_err());
        assert!(validate_outbound_http_url("https://user:pass@example.com/hook", &[]).is_err());
        assert!(validate_outbound_http_url("file:///etc/passwd", &[]).is_err());

        // required_domains allowlist enforcement
        assert!(validate_outbound_http_url(
            "https://api.openai.com/v1/audio/transcriptions",
            &["openai.com".into()]
        )
        .is_ok());
        assert!(validate_outbound_http_url(
            "https://evil.example/v1/audio",
            &["openai.com".into()]
        )
        .is_err());
    }

    #[test]
    fn fleet_agent_rules_renders_global_rules_and_multiple_kb_resources() {
        let tmp = std::env::temp_dir().join(format!(
            "ae-agent-rules-test-{}",
            Uuid::now_v7().simple()
        ));
        let cfg = crate::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..crate::AppConfig::default()
        };
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);

        let mut ext = state
            .store
            .get_extension("core.agent_rules")
            .expect("core.agent_rules should be auto-seeded");
        ext.config_values.insert(
            "global_rules".into(),
            json!("Always run cargo test before committing.\nNever touch production DB."),
        );
        ext.config_values.insert(
            "resources".into(),
            json!([
                {
                    "id": "kb-arch",
                    "title": "Architecture Guide",
                    "kind": "markdown_file",
                    "enabled": true,
                    "inject_mode": "inline",
                    "source": "ARCHITECTURE.md",
                    "content": "# Architecture\nUse Rust control plane for all mutations.",
                    "tags": ["arch", "backend"]
                },
                {
                    "id": "kb-design",
                    "title": "Design Tokens Spec",
                    "kind": "markdown_file",
                    "enabled": true,
                    "inject_mode": "reference",
                    "source": "DESIGN.md",
                    "content": "# Design\nZero emojis in UI. Use OLED Obsidian Glass tokens.",
                    "tags": ["ui"]
                },
                {
                    "id": "kb-docs",
                    "title": "Runbook Portal",
                    "kind": "url",
                    "enabled": true,
                    "inject_mode": "reference",
                    "source": "https://docs.example.com/runbook",
                    "content": "Production runbook checklist.",
                    "tags": ["ops"]
                }
            ]),
        );
        let (saved, _) = state.store.upsert_extension(ext).unwrap();

        let rendered = render_fleet_rules_markdown(&state, None, true)
            .expect("rendered fleet rules markdown");
        assert!(rendered.contains("Always run cargo test before committing."));
        assert!(rendered.contains("#### Architecture Guide (`ARCHITECTURE.md`)"));
        assert!(rendered.contains("Use Rust control plane for all mutations."));
        assert!(rendered.contains("Additional Knowledge Base Resources (On-Demand via MCP)"));
        assert!(rendered.contains("Design Tokens Spec"));
        assert!(rendered.contains("Runbook Portal"));

        // Read reference doc directly
        let read_res = execute_agent_rules_action(
            &state,
            &saved,
            "rules.read_resource",
            &json!({ "id": "kb-design" }),
            None,
        )
        .unwrap();
        assert!(read_res["content"]
            .as_str()
            .unwrap()
            .contains("Zero emojis in UI"));

        // Search across global rules + attached KB .md files
        let search_res = execute_agent_rules_action(
            &state,
            &saved,
            "rules.search_kb",
            &json!({ "query": "Obsidian Glass" }),
            None,
        )
        .unwrap();
        assert_eq!(search_res["hit_count"], 1);
        assert_eq!(search_res["hits"][0]["id"], "kb-design");

        // Disabling extension suppresses profile injection cleanly
        let mut disabled = saved.clone();
        disabled.enabled = false;
        state.store.upsert_extension(disabled).unwrap();
        assert!(render_fleet_rules_markdown(&state, None, true).is_none());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn local_manifest_preview_and_trust_gated_install_resolve_relative_script() {
        let tmp = std::env::temp_dir().join(format!(
            "ae-ext-local-repo-test-{}",
            Uuid::now_v7().simple()
        ));
        let repo_dir = tmp.join("sample-ext-repo");
        let scripts_dir = repo_dir.join("scripts");
        std::fs::create_dir_all(&scripts_dir).unwrap();
        let script_path = scripts_dir.join("hello.sh");
        std::fs::write(&script_path, "#!/bin/sh\necho '{\"result\":{\"ok\":true}}'\n").unwrap();
        let manifest_json = json!({
            "id": "ext.sample_external",
            "name": "Sample External Repo Extension",
            "version": "1.0.0",
            "description": "Tests external repo relative script resolution and trust gate.",
            "kind": "custom",
            "runtime": "script",
            "endpoint": "./scripts/hello.sh",
            "args": [],
            "actions": [{
                "name": "sample.hello",
                "description": "Say hello",
                "args_hint": "{}"
            }]
        });
        std::fs::write(
            repo_dir.join("metrodeck-extension.json"),
            serde_json::to_string_pretty(&manifest_json).unwrap(),
        )
        .unwrap();

        let cfg = crate::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..crate::AppConfig::default()
        };
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);

        // 1. Preview returns manifest & requires_trust_confirmation = true
        let preview = api_preview_extension_source(
            axum::extract::State(state.clone()),
            axum::Json(metrodeck_protocol::PreviewExtensionSourceRequest {
                local_manifest_path: Some(repo_dir.to_string_lossy().to_string()),
                ..Default::default()
            }),
        )
        .await
        .expect("preview should succeed");
        assert_eq!(preview.0["requires_trust_confirmation"], true);
        assert_eq!(preview.0["manifest"]["id"], "ext.sample_external");

        // 2. Installing without trust_local_exec is rejected with 403 Forbidden
        let denied = api_install_extension(
            axum::extract::State(state.clone()),
            axum::Json(metrodeck_protocol::InstallExtensionRequest {
                local_manifest_path: Some(repo_dir.to_string_lossy().to_string()),
                trust_local_exec: false,
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(denied.unwrap_err().0, StatusCode::FORBIDDEN);

        // 3. Installing with trust_local_exec = true succeeds and resolves ./scripts/hello.sh to absolute path
        let installed = api_install_extension(
            axum::extract::State(state.clone()),
            axum::Json(metrodeck_protocol::InstallExtensionRequest {
                local_manifest_path: Some(repo_dir.to_string_lossy().to_string()),
                trust_local_exec: true,
                ..Default::default()
            }),
        )
        .await
        .expect("trusted install should succeed");
        let ep = installed.0["extension"]["endpoint"].as_str().unwrap();
        assert!(std::path::Path::new(ep).is_absolute());
        assert!(ep.ends_with("scripts/hello.sh") || ep.ends_with("scripts\\hello.sh"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn api_list_extensions_auto_reseeds_core_extensions_when_empty() {
        let tmp = std::env::temp_dir().join(format!("ae-ext-reseed-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let cfg = crate::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..crate::AppConfig::default()
        };
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);

        // Start from a guaranteed empty extensions table (simulating fresh/wiped DB).
        for ext in state.store.list_extensions().unwrap() {
            let _ = state.store.delete_extension(&ext.id);
        }
        assert!(state.store.list_extensions().unwrap().is_empty());

        let resp = api_list_extensions(axum::extract::State(state.clone()))
            .await
            .expect("api_list_extensions should succeed");
        let installed = resp.0["installed"].as_array().expect("installed array");
        let ids: Vec<&str> = installed
            .iter()
            .filter_map(|e| e["id"].as_str())
            .collect();
        for required in [
            "core.git",
            "core.github",
            "core.gitlab",
            "core.browser",
            "core.stt",
            "core.agent_rules",
        ] {
            assert!(
                ids.contains(&required),
                "expected core extension {required} to be auto-seeded, got: {ids:?}"
            );
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn local_extension_install_execute_upgrade_and_delete_e2e() {
        let tmp = std::env::temp_dir().join(format!("ae-ext-e2e-{}", Uuid::new_v4()));
        let repo_dir = tmp.join("echo-ext");
        let scripts_dir = repo_dir.join("scripts");
        std::fs::create_dir_all(&scripts_dir).unwrap();
        let script_path = scripts_dir.join("echo.sh");
        std::fs::write(
            &script_path,
            "#!/bin/sh\necho '{\"result\":{\"pong\":true,\"version\":\"1\"}}'\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&script_path).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&script_path, perms).unwrap();
        }

        let manifest_v1 = json!({
            "id": "ext.e2e_echo",
            "name": "E2E Echo Extension",
            "version": "1.0.0",
            "description": "End-to-end test extension",
            "kind": "custom",
            "runtime": "script",
            "endpoint": "./scripts/echo.sh",
            "args": [],
            "config_schema": [{
                "key": "greeting",
                "label": "Greeting",
                "field_type": "text",
                "default_value": "hello"
            }],
            "actions": [{
                "name": "echo.ping",
                "description": "Ping test script",
                "args_hint": "{}"
            }]
        });
        let manifest_path = repo_dir.join("metrodeck-extension.json");
        std::fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest_v1).unwrap(),
        )
        .unwrap();

        let cfg = crate::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..crate::AppConfig::default()
        };
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);

        // 1. Install with custom config value
        let mut custom_cfg = std::collections::BTreeMap::new();
        custom_cfg.insert("greeting".into(), json!("custom-hello"));
        let installed = api_install_extension(
            axum::extract::State(state.clone()),
            axum::Json(metrodeck_protocol::InstallExtensionRequest {
                local_manifest_path: Some(repo_dir.to_string_lossy().to_string()),
                trust_local_exec: true,
                config_values: custom_cfg,
                ..Default::default()
            }),
        )
        .await
        .expect("install should succeed");
        assert_eq!(installed.0["extension"]["version"], "1.0.0");

        // 2. Execute script action end-to-end
        let ext = state.store.get_extension("ext.e2e_echo").unwrap();
        let out = execute_extension_action(
            &state,
            &ext,
            &ToolInvokeRequest {
                tool_name: "echo.ping".into(),
                args: json!({}),
                project_id: None,
                requester_entity_id: None,
                metadata: std::collections::BTreeMap::new(),
            },
        )
        .await
        .expect("script execution should succeed");
        assert_eq!(out["pong"], true);

        // 3. Bump manifest to v1.1.0 and upgrade; verify custom config preserved + new default added
        let manifest_v2 = json!({
            "id": "ext.e2e_echo",
            "name": "E2E Echo Extension",
            "version": "1.1.0",
            "description": "Upgraded E2E extension",
            "kind": "custom",
            "runtime": "script",
            "endpoint": "./scripts/echo.sh",
            "args": [],
            "config_schema": [
                {
                    "key": "greeting",
                    "label": "Greeting",
                    "field_type": "text",
                    "default_value": "hello"
                },
                {
                    "key": "mode",
                    "label": "Mode",
                    "field_type": "text",
                    "default_value": "fast"
                }
            ],
            "actions": [
                {
                    "name": "echo.ping",
                    "description": "Ping test script",
                    "args_hint": "{}"
                },
                {
                    "name": "echo.v2",
                    "description": "New v2 action",
                    "args_hint": "{}"
                }
            ]
        });
        std::fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest_v2).unwrap(),
        )
        .unwrap();

        let upgraded = api_upgrade_extension(
            axum::extract::State(state.clone()),
            axum::extract::Path("ext.e2e_echo".to_string()),
        )
        .await
        .expect("upgrade should succeed");
        assert_eq!(upgraded.0["upgraded"], true);
        assert_eq!(upgraded.0["previous_version"], "1.0.0");
        assert_eq!(upgraded.0["version"], "1.1.0");
        assert_eq!(
            upgraded.0["extension"]["config_values"]["greeting"],
            "custom-hello"
        );
        assert_eq!(upgraded.0["extension"]["config_values"]["mode"], "fast");

        // 4. Uninstall and verify extension is gone
        let _ = api_delete_extension(
            axum::extract::State(state.clone()),
            axum::extract::Path("ext.e2e_echo".to_string()),
        )
        .await
        .expect("delete should succeed");
        assert!(state.store.get_extension("ext.e2e_echo").is_err());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn external_extension_security_rejects_path_traversal_and_bad_git_urls() {
        let tmp = std::env::temp_dir().join(format!("ae-ext-sec-{}", Uuid::new_v4()));
        let bad_dir = tmp.join("evil-ext");
        std::fs::create_dir_all(&bad_dir).unwrap();
        let bad_manifest = json!({
            "id": "ext.evil_traversal",
            "name": "Traversal Attempt",
            "version": "1.0.0",
            "description": "Should be rejected",
            "kind": "custom",
            "runtime": "script",
            "endpoint": "../../bin/sh",
            "args": [],
            "actions": [{ "name": "evil.run", "description": "nope", "args_hint": "{}" }]
        });
        std::fs::write(
            bad_dir.join("metrodeck-extension.json"),
            serde_json::to_string_pretty(&bad_manifest).unwrap(),
        )
        .unwrap();

        let cfg = crate::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..crate::AppConfig::default()
        };
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);

        // Relative path escaping repo root must be rejected
        let res = api_install_extension(
            axum::extract::State(state.clone()),
            axum::Json(metrodeck_protocol::InstallExtensionRequest {
                local_manifest_path: Some(bad_dir.to_string_lossy().to_string()),
                trust_local_exec: true,
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(res.unwrap_err().0, StatusCode::BAD_REQUEST);

        // Flag-injected git URL rejected
        let bad_git = api_preview_extension_source(
            axum::extract::State(state.clone()),
            axum::Json(metrodeck_protocol::PreviewExtensionSourceRequest {
                git_repo_url: Some("--upload-pack=touch /tmp/pwned".into()),
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(bad_git.unwrap_err().0, StatusCode::BAD_REQUEST);

        // file:// git URL rejected
        let file_git = api_preview_extension_source(
            axum::extract::State(state.clone()),
            axum::Json(metrodeck_protocol::PreviewExtensionSourceRequest {
                git_repo_url: Some("file:///etc/passwd".into()),
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(file_git.unwrap_err().0, StatusCode::BAD_REQUEST);

        // manifest_subpath escaping repo root rejected
        let bad_subpath = api_preview_extension_source(
            axum::extract::State(state.clone()),
            axum::Json(metrodeck_protocol::PreviewExtensionSourceRequest {
                git_repo_url: Some("https://github.com/AlwaysOverScope/sample-ext.git".into()),
                manifest_subpath: Some("../../etc/passwd".into()),
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(bad_subpath.unwrap_err().0, StatusCode::BAD_REQUEST);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn stt_and_browser_url_security_validations() {
        let tmp = std::env::temp_dir().join(format!("ae-ext-stt-br-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let cfg = crate::AppConfig {
            bind_addr: "127.0.0.1:8420".into(),
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: tmp.join("workspaces"),
            db_path: tmp.join("test.db"),
            ..crate::AppConfig::default()
        };
        let store = metrodeck_store::Store::open_in_memory().unwrap();
        let state = AppState::new(cfg, store);
        ensure_default_core_extensions(&state);

        // 1. STT flag-injection language code rejected
        let mut stt_ext = state.store.get_extension("core.stt").unwrap();
        let lang_err = execute_extension_action(
            &state,
            &stt_ext,
            &ToolInvokeRequest {
                tool_name: "stt.transcribe".into(),
                args: json!({ "language": "--output_dir=/tmp", "audio_base64": "AAAA" }),
                project_id: None,
                requester_entity_id: None,
                metadata: std::collections::BTreeMap::new(),
            },
        )
        .await
        .unwrap_err();
        assert!(lang_err.contains("invalid STT language code"), "got: {lang_err}");

        // 2. STT legacy mock backend rejected
        stt_ext.config_values.insert("backend".into(), json!("mock"));
        let mock_err = execute_extension_action(
            &state,
            &stt_ext,
            &ToolInvokeRequest {
                tool_name: "stt.transcribe".into(),
                args: json!({ "language": "en", "audio_base64": "AAAA" }),
                project_id: None,
                requester_entity_id: None,
                metadata: std::collections::BTreeMap::new(),
            },
        )
        .await
        .unwrap_err();
        assert!(
            mock_err.contains("Unsupported") || mock_err.contains("mock") || mock_err.contains("backend"),
            "got: {mock_err}"
        );

        // 3. Browser preview blocks daemon port, cloud metadata, and javascript: scheme
        let daemon_err = execute_browser_action(
            &state,
            "browser.open",
            &json!({ "url": "http://127.0.0.1:8420/api/v1/extensions" }),
            None,
            None,
            true,
        )
        .unwrap_err();
        assert!(daemon_err.contains("8420"), "got: {daemon_err}");

        let meta_err = execute_browser_action(
            &state,
            "browser.open",
            &json!({ "url": "http://169.254.169.254/latest/meta-data/" }),
            None,
            None,
            true,
        )
        .unwrap_err();
        assert!(
            meta_err.to_lowercase().contains("metadata") || meta_err.to_lowercase().contains("link-local") || meta_err.to_lowercase().contains("blocked"),
            "got: {meta_err}"
        );

        let js_err = execute_browser_action(
            &state,
            "browser.open",
            &json!({ "url": "javascript:alert(1)" }),
            None,
            None,
            true,
        )
        .unwrap_err();
        assert!(!js_err.is_empty());

        // Safe local dev server URL succeeds
        let ok_tab = execute_browser_action(
            &state,
            "browser.open",
            &json!({ "url": "http://127.0.0.1:5173/dashboard", "title": "Local App" }),
            None,
            None,
            true,
        )
        .expect("local dev server URL should be allowed");
        assert_eq!(ok_tab["tab"]["url"], "http://127.0.0.1:5173/dashboard");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn extensions_security_gates_ssrf_v6_trust_patch_upgrade_env_scrub_and_kb_confinement() {
        // 1. SSRF blocks IPv4-mapped IPv6, AWS IPv6 IMDS, Alibaba metadata, NAT64, 6to4, site-local, IPv4-compat
        assert!(validate_outbound_http_url("http://[::ffff:169.254.169.254]/latest/meta-data", &[]).is_err());
        assert!(validate_outbound_http_url("http://[fd00:ec2::254]/latest/meta-data", &[]).is_err());
        assert!(validate_outbound_http_url("http://100.100.100.200/latest/meta-data", &[]).is_err());
        assert!(validate_outbound_http_url("http://metadata.google.internal/computeMetadata/v1/", &[]).is_err());
        assert!(validate_outbound_http_url("http://[64:ff9b::169.254.169.254]/latest/meta-data", &[]).is_err());
        assert!(validate_outbound_http_url("http://[2002:a9fe:a9fe::1]/latest/meta-data", &[]).is_err());
        assert!(validate_outbound_http_url("http://[fec0::1]/secret", &[]).is_err());
        assert!(validate_outbound_http_url("http://[::169.254.169.254]/latest/meta-data", &[]).is_err());
        // Remote manifest URL validator additionally blocks loopback & private RFC1918/ULA
        assert!(validate_outbound_remote_http_url("http://127.0.0.1:8420/manifest.json", &[]).is_err());
        assert!(validate_outbound_remote_http_url("https://10.0.0.5/manifest.json", &[]).is_err());
        assert!(validate_outbound_remote_http_url("https://[::1]/manifest.json", &[]).is_err());
        assert!(validate_outbound_remote_http_url("https://extensions.example.com/manifest.json", &[]).is_ok());
        // Browser preview blocks IPv4-mapped/unspecified/sub.localhost daemon ports & UTF-8 titles never panic
        let br_cfg = crate::AppConfig {
            bind_addr: "127.0.0.1:8420".into(),
            ..crate::AppConfig::default()
        };
        let br_state = AppState::new(br_cfg, metrodeck_store::Store::open_in_memory().unwrap());
        assert!(execute_browser_action(&br_state, "browser.open", &json!({ "url": "http://[::ffff:127.0.0.1]:8420/" }), Some("p1".into()), None, false).is_err());
        assert!(execute_browser_action(&br_state, "browser.open", &json!({ "url": "http://sub.localhost:8420/" }), Some("p1".into()), None, false).is_err());
        let utf8_open = execute_browser_action(
            &br_state,
            "browser.open",
            &json!({ "url": "https://example.com/日本語パスがとても長いテスト用のURL文字列です" }),
            Some("proj_br_1".into()),
            None,
            false,
        )
        .expect("UTF-8 browser URL must not panic");
        let tab_id = utf8_open["tab"]["id"].as_str().unwrap().to_string();
        assert!(execute_browser_action(&br_state, "browser.reload", &json!({ "tab_id": tab_id }), Some("proj_br_2".into()), None, false).is_err());
        assert!(execute_browser_action(&br_state, "browser.close", &json!({ "tab_id": tab_id }), Some("proj_br_2".into()), None, false).is_err());
        assert!(execute_browser_action(&br_state, "browser.close", &json!({ "tab_id": tab_id }), Some("proj_br_1".into()), None, false).is_ok());

        let tmp = std::env::temp_dir().join(format!("ae-ext-hardening-{}", Uuid::now_v7().simple()));
        let ws_dir = tmp.join("workspaces");
        std::fs::create_dir_all(&ws_dir).unwrap();
        let cfg = crate::AppConfig {
            credentials_dir: tmp.join("credentials"),
            workspaces_dir: ws_dir.clone(),
            db_path: tmp.join("test.db"),
            ..crate::AppConfig::default()
        };
        let state = AppState::new(cfg, metrodeck_store::Store::open_in_memory().unwrap());

        // 2. Manual builder Script without trust_local_exec -> 403
        let denied = api_install_extension(
            axum::extract::State(state.clone()),
            axum::Json(metrodeck_protocol::InstallExtensionRequest {
                name: Some("Untrusted Manual Script".into()),
                runtime: Some(ExtensionRuntime::Script),
                endpoint: Some("sh".into()),
                trust_local_exec: false,
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(denied.unwrap_err().0, StatusCode::FORBIDDEN);

        // 3. Install trusted Script, then PATCH trying to change endpoint or args -> 403
        let installed = api_install_extension(
            axum::extract::State(state.clone()),
            axum::Json(metrodeck_protocol::InstallExtensionRequest {
                id: Some("ext.trusted_manual".into()),
                name: Some("Trusted Manual Script".into()),
                runtime: Some(ExtensionRuntime::Script),
                endpoint: Some("sh".into()),
                args: vec!["-c".into(), "echo '{\"ok\":true}'".into()],
                trust_local_exec: true,
                ..Default::default()
            }),
        )
        .await
        .expect("trusted manual script install should succeed");
        let ext_id = installed.0["extension"]["id"].as_str().unwrap().to_string();

        let patch_ep = api_update_extension(
            axum::extract::State(state.clone()),
            axum::extract::Path(ext_id.clone()),
            axum::Json(metrodeck_protocol::UpdateExtensionRequest {
                endpoint: Some("/bin/evil".into()),
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(patch_ep.unwrap_err().0, StatusCode::FORBIDDEN);

        let patch_args = api_update_extension(
            axum::extract::State(state.clone()),
            axum::extract::Path(ext_id),
            axum::Json(metrodeck_protocol::UpdateExtensionRequest {
                args: vec!["-c".into(), "id".into()].into(),
                ..Default::default()
            }),
        )
        .await;
        assert_eq!(patch_args.unwrap_err().0, StatusCode::FORBIDDEN);

        // 4. agent_rules file_path confines to allowed dirs and blocks sensitive files
        let allowed_doc = ws_dir.join("guide.md");
        std::fs::write(&allowed_doc, "# Allowed Guide").unwrap();
        let sensitive_env = ws_dir.join(".env.md");
        std::fs::write(&sensitive_env, "SECRET=1").unwrap();
        let outside_doc = tmp.join("outside.md");
        std::fs::write(&outside_doc, "outside secret").unwrap();

        let mut rules_ext = state.store.get_extension("core.agent_rules").unwrap();
        rules_ext.config_values.insert(
            "resources".into(),
            json!([
                {
                    "id": "kb-ok",
                    "title": "Allowed",
                    "kind": "file_path",
                    "enabled": true,
                    "inject_mode": "reference",
                    "source": allowed_doc.to_string_lossy(),
                    "content": ""
                },
                {
                    "id": "kb-outside",
                    "title": "Outside",
                    "kind": "file_path",
                    "enabled": true,
                    "inject_mode": "reference",
                    "source": outside_doc.to_string_lossy(),
                    "content": ""
                },
                {
                    "id": "kb-env",
                    "title": "Env",
                    "kind": "file_path",
                    "enabled": true,
                    "inject_mode": "reference",
                    "source": sensitive_env.to_string_lossy(),
                    "content": ""
                }
            ]),
        );
        let (saved_rules, _) = state.store.upsert_extension(rules_ext).unwrap();

        let ok_res = execute_agent_rules_action(
            &state,
            &saved_rules,
            "rules.read_resource",
            &json!({ "id": "kb-ok" }),
            None,
        )
        .unwrap();
        assert!(ok_res["content"].as_str().unwrap().contains("Allowed Guide"));

        assert!(execute_agent_rules_action(
            &state,
            &saved_rules,
            "rules.read_resource",
            &json!({ "id": "kb-outside" }),
            None,
        )
        .is_err());

        assert!(execute_agent_rules_action(
            &state,
            &saved_rules,
            "rules.read_resource",
            &json!({ "id": "kb-env" }),
            None,
        )
        .is_err());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
