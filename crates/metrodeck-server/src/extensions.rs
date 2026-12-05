//! MetroDeck Extensions v2 Manager, Core Catalog, Vault Secrets, MCP Discovery,
//! and Execution Engine.
//!
//! - **Core Extensions**: First-party extensions (`core.github`, `core.gitlab`, `core.git`,
//!   `core.invoicing`, `core.stt`, `core.wol`) that just work out of the box.
//! - **Custom Extensions**: User-created or imported extensions that can compose against Core
//!   extensions (`extends_core: ["core.github"]`), run local scripts/CLIs, call HTTP webhooks,
//!   or connect standard MCP (`stdio` / `http`) servers.
//! - **Strict `portable/` vs `vault/` boundary**: Extension manifests, settings, scopes, and
//!   permission modes live in SQLite & `portable/extensions/` (safe for Private GitHub sync).
//!   Secret values live strictly in `data/vault/extensions/<id>/secrets.json` and are injected
//!   ONLY on the trusted host/Infra at execution time.

use std::collections::BTreeMap;
use std::net::UdpSocket;
use std::path::PathBuf;
use std::time::Duration;

use metrodeck_protocol::{
    AiProviderKind, CompatibilityRequirements, CreateRemoteRepoRequest,
    DeclaredToolPermissions, ExtensionActionSpec, ExtensionCatalogItem, ExtensionConfigField,
    ExtensionKind, ExtensionPackage, ExtensionPermissionMode, ExtensionRuntime, ExtensionScope,
    ExtensionSecretField, HealthState, InstallExtensionRequest, PermissionRule, PolicyEffect,
    ReviewWorkflowSpec, TestExtensionActionRequest, ToolDefinition, ToolInvokeRequest,
    ToolTransport, UpdateExtensionRequest,
};
use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::Utc;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use uuid::Uuid;

use crate::infra_registry::vault_root_dir;
use crate::state::AppState;

type ApiResult<T> = Result<Json<T>, (StatusCode, Json<Value>)>;

fn api_err(code: StatusCode, msg: impl Into<String>) -> (StatusCode, Json<Value>) {
    (code, Json(json!({ "ok": false, "error": msg.into() })))
}

// ============================================================================
// Local Vault for Extension Secrets (NEVER exported to portable/ or SQLite)
// ============================================================================

const MAX_STT_AUDIO_BYTES: usize = 15 * 1024 * 1024;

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
fn validate_outbound_http_url(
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
    if let Ok(ip) = bare.parse::<std::net::IpAddr>() {
        let blocked = match ip {
            std::net::IpAddr::V4(v4) => v4.is_link_local() || v4.is_unspecified(),
            std::net::IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) == 0xfe80 || v6.is_unspecified(),
        };
        if blocked {
            return Err(format!("blocked link-local/metadata IP host '{bare}'"));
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

fn core_compat(apis: &[&str]) -> CompatibilityRequirements {
    CompatibilityRequirements {
        min_daemon_version: Some("0.2.0".into()),
        max_daemon_version: None,
        protocol_version: Some(1),
        uses_apis: apis.iter().map(|s| (*s).to_string()).collect(),
        min_sdk_version: None,
    }
}

// ============================================================================
// First-Party Core Extensions Catalog
// ============================================================================

pub fn core_catalog_definitions() -> Vec<ExtensionCatalogItem> {
    vec![
        ExtensionCatalogItem {
            id: "core.github".into(),
            name: "GitHub Core".into(),
            version: "1.0.0".into(),
            description: "First-party GitHub integration for listing & creating repos and providing authenticated GitHub context to custom extensions.".into(),
            kind: ExtensionKind::Core,
            runtime: ExtensionRuntime::Builtin,
            extends_core: vec![],
            default_permission_mode: ExtensionPermissionMode::AutoAllow,
            actions: vec![
                ExtensionActionSpec {
                    name: "github.list_repos".into(),
                    description: "List repositories accessible to a connected GitHub integration account.".into(),
                    args_hint: r#"{"integration_id": "optional", "query": "optional"}"#.into(),
                    default_effect: Some(PolicyEffect::Allow),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "github.create_repo".into(),
                    description: "Create a new GitHub repository under a connected GitHub account.".into(),
                    args_hint: r#"{"name": "my-repo", "private": true, "description": ""}"#.into(),
                    default_effect: Some(PolicyEffect::RequireApproval),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
            ],
            config_schema: vec![ExtensionConfigField {
                key: "default_owner".into(),
                label: "Default Org / Username".into(),
                field_type: "text".into(),
                required: false,
                description: "Optional default GitHub owner or organization for custom extensions.".into(),
                default_value: None,
                options: vec![],
            }],
            secret_fields: vec![],
            compatibility: core_compat(&[
                "daemon.protocol.v1",
                "runtime.builtin.v1",
                "api.git.remote_repos.v1",
                "api.integrations.github.v1",
                "tools.lockai_spi.v1",
            ]),
            tags: vec!["core".into(), "git".into(), "github".into()],
            installed: false,
            installed_version: None,
            update_available: false,
        },
        ExtensionCatalogItem {
            id: "core.gitlab".into(),
            name: "GitLab Core".into(),
            version: "1.0.0".into(),
            description: "First-party GitLab integration for listing & creating projects and providing GitLab context to custom extensions.".into(),
            kind: ExtensionKind::Core,
            runtime: ExtensionRuntime::Builtin,
            extends_core: vec![],
            default_permission_mode: ExtensionPermissionMode::AutoAllow,
            actions: vec![
                ExtensionActionSpec {
                    name: "gitlab.list_repos".into(),
                    description: "List GitLab projects accessible to a connected GitLab account.".into(),
                    args_hint: r#"{"integration_id": "optional", "query": "optional"}"#.into(),
                    default_effect: Some(PolicyEffect::Allow),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "gitlab.create_repo".into(),
                    description: "Create a new GitLab repository under a connected GitLab account.".into(),
                    args_hint: r#"{"name": "my-project", "private": true}"#.into(),
                    default_effect: Some(PolicyEffect::RequireApproval),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
            ],
            config_schema: vec![ExtensionConfigField {
                key: "default_namespace".into(),
                label: "Default Group / Namespace".into(),
                field_type: "text".into(),
                required: false,
                description: "Optional default GitLab namespace for custom extensions.".into(),
                default_value: None,
                options: vec![],
            }],
            secret_fields: vec![],
            compatibility: core_compat(&[
                "daemon.protocol.v1",
                "runtime.builtin.v1",
                "api.git.remote_repos.v1",
                "api.integrations.gitlab.v1",
                "tools.lockai_spi.v1",
            ]),
            tags: vec!["core".into(), "git".into(), "gitlab".into()],
            installed: false,
            installed_version: None,
            update_available: false,
        },
        ExtensionCatalogItem {
            id: "core.git".into(),
            name: "Local Git Core".into(),
            version: "1.0.0".into(),
            description: "Authenticated Git status, fetch, pull, and push across project workspaces using isolated forge credentials.".into(),
            kind: ExtensionKind::Core,
            runtime: ExtensionRuntime::Builtin,
            extends_core: vec![],
            default_permission_mode: ExtensionPermissionMode::AutoAllow,
            actions: vec![
                ExtensionActionSpec {
                    name: "git.status".into(),
                    description: "Inspect repository branch, ahead/behind, and working tree status.".into(),
                    args_hint: r#"{"project_id": "..."}"#.into(),
                    default_effect: Some(PolicyEffect::Allow),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "git.fetch".into(),
                    description: "Fetch remote refs using isolated credentials.".into(),
                    args_hint: r#"{"project_id": "..."}"#.into(),
                    default_effect: Some(PolicyEffect::Allow),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "git.pull".into(),
                    description: "Pull latest upstream commits into the project workspace.".into(),
                    args_hint: r#"{"project_id": "..."}"#.into(),
                    default_effect: Some(PolicyEffect::Allow),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "git.push".into(),
                    description: "Push branch commits to remote (gated in branch-approval mode).".into(),
                    args_hint: r#"{"project_id": "..."}"#.into(),
                    default_effect: Some(PolicyEffect::RequireApproval),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
            ],
            config_schema: vec![],
            secret_fields: vec![],
            compatibility: core_compat(&[
                "daemon.protocol.v1",
                "runtime.builtin.v1",
                "api.git.workspace.v1",
                "api.policy.v1",
                "tools.lockai_spi.v1",
            ]),
            tags: vec!["core".into(), "git".into()],
            installed: false,
            installed_version: None,
            update_available: false,
        },
        ExtensionCatalogItem {
            id: "core.invoicing".into(),
            name: "2-Phase Client Invoicing".into(),
            version: "1.0.0".into(),
            description: "Agents draft invoices safely; you review & approve on Desktop or Android before the host sends with Vault secrets.".into(),
            kind: ExtensionKind::Core,
            runtime: ExtensionRuntime::Builtin,
            extends_core: vec![],
            default_permission_mode: ExtensionPermissionMode::AutoAllow,
            actions: vec![
                ExtensionActionSpec {
                    name: "invoice.create_draft".into(),
                    description: "Create an invoice draft and push a review card to Desktop/Android before sending.".into(),
                    args_hint: r#"{"client": "Acme Corp", "amount": 1500, "currency": "USD", "memo": "Sprint work"}"#.into(),
                    default_effect: Some(PolicyEffect::Allow),
                    expose_to_lockai: true,
                    review_workflow: Some(ReviewWorkflowSpec {
                        follow_up_tool: "invoice.send".into(),
                        review_title: "Review & Send Invoice".into(),
                        notify_priority: "high".into(),
                    }),
                },
                ExtensionActionSpec {
                    name: "invoice.send".into(),
                    description: "Host-only commit action executed after human approval to dispatch the invoice.".into(),
                    args_hint: r#"{"draft_id": "INV-...", "client": "Acme Corp"}"#.into(),
                    default_effect: Some(PolicyEffect::Deny),
                    expose_to_lockai: false,
                    review_workflow: None,
                },
            ],
            config_schema: vec![ExtensionConfigField {
                key: "webhook_url".into(),
                label: "External Billing Webhook URL (Optional)".into(),
                field_type: "url".into(),
                required: false,
                description: "When set, approved invoices are POSTed to this endpoint with your Vault API key.".into(),
                default_value: None,
                options: vec![],
            }],
            secret_fields: vec![ExtensionSecretField {
                key: "INVOICE_API_KEY".into(),
                label: "Billing Webhook API Key".into(),
                required: false,
                description: "Host-only bearer token sent to your billing webhook on approved invoice.send.".into(),
                is_set: false,
            }],
            compatibility: core_compat(&[
                "daemon.protocol.v1",
                "runtime.builtin.v1",
                "api.approvals.two_phase.v1",
                "api.vault.extensions.v1",
                "tools.lockai_spi.v1",
            ]),
            tags: vec!["core".into(), "finance".into(), "2-phase".into()],
            installed: false,
            installed_version: None,
            update_available: false,
        },
        ExtensionCatalogItem {
            id: "core.stt".into(),
            name: "Voice & Speech (Mic / STT)".into(),
            version: "1.1.0".into(),
            description: "Push-to-talk and toggle microphone input in Chat and Tmux, plus speech-to-text transcription (stt.transcribe). Disable to hide mic controls and voice hotkeys.".into(),
            kind: ExtensionKind::Core,
            runtime: ExtensionRuntime::Builtin,
            extends_core: vec![],
            default_permission_mode: ExtensionPermissionMode::AutoAllow,
            actions: vec![ExtensionActionSpec {
                name: "stt.transcribe".into(),
                description: "Transcribe audio bytes/path into clean prompt text.".into(),
                args_hint: r#"{"text_hint": "optional test phrase", "language": "en"}"#.into(),
                default_effect: Some(PolicyEffect::Allow),
                expose_to_lockai: false,
                review_workflow: None,
            }],
            config_schema: vec![
                ExtensionConfigField {
                    key: "backend".into(),
                    label: "STT Backend".into(),
                    field_type: "select".into(),
                    required: true,
                    description: "whisper_cli = 100% offline local whisper-cli binary; openai_compat = OpenAI Whisper, Groq, or self-hosted faster-whisper HTTP endpoint.".into(),
                    default_value: Some(json!("whisper_cli")),
                    options: vec!["whisper_cli".into(), "openai_compat".into()],
                },
                ExtensionConfigField {
                    key: "openai_url".into(),
                    label: "OpenAI-Compatible Endpoint".into(),
                    field_type: "url".into(),
                    required: false,
                    description: "e.g. http://127.0.0.1:8000/v1/audio/transcriptions".into(),
                    default_value: None,
                    options: vec![],
                },
                ExtensionConfigField {
                    key: "model".into(),
                    label: "Model Name".into(),
                    field_type: "text".into(),
                    required: false,
                    description: "e.g. whisper-1 or Systran/faster-whisper-small".into(),
                    default_value: Some(json!("whisper-1")),
                    options: vec![],
                },
            ],
            secret_fields: vec![ExtensionSecretField {
                key: "STT_API_KEY".into(),
                label: "STT API Key (Optional)".into(),
                required: false,
                description: "Host-only API key for remote OpenAI-compatible transcription endpoints.".into(),
                is_set: false,
            }],
            compatibility: core_compat(&[
                "daemon.protocol.v1",
                "runtime.builtin.v1",
                "api.stt.transcribe.v1",
                "api.vault.extensions.v1",
                "ui.voice_input.v1",
            ]),
            tags: vec!["core".into(), "voice".into(), "mobile".into()],
            installed: false,
            installed_version: None,
            update_available: false,
        },
        ExtensionCatalogItem {
            id: "core.wol".into(),
            name: "Homelab Wake-on-LAN".into(),
            version: "1.0.0".into(),
            description: "Send UDP Wake-on-LAN magic packets to wake NAS/homelab servers (routable to any LAN Infra node).".into(),
            kind: ExtensionKind::Core,
            runtime: ExtensionRuntime::Builtin,
            extends_core: vec![],
            default_permission_mode: ExtensionPermissionMode::AskApproval,
            actions: vec![ExtensionActionSpec {
                name: "homelab.wake_nas".into(),
                description: "Send a Wake-on-LAN magic packet to a configured or specified MAC address.".into(),
                args_hint: r#"{"mac": "AA:BB:CC:DD:EE:FF", "broadcast": "255.255.255.255"}"#.into(),
                default_effect: Some(PolicyEffect::RequireApproval),
                expose_to_lockai: true,
                review_workflow: None,
            }],
            config_schema: vec![
                ExtensionConfigField {
                    key: "default_mac".into(),
                    label: "Default Target MAC Address".into(),
                    field_type: "text".into(),
                    required: false,
                    description: "e.g. AA:BB:CC:DD:EE:FF".into(),
                    default_value: None,
                    options: vec![],
                },
                ExtensionConfigField {
                    key: "broadcast_addr".into(),
                    label: "Broadcast Address".into(),
                    field_type: "text".into(),
                    required: false,
                    description: "Default 255.255.255.255:9".into(),
                    default_value: Some(json!("255.255.255.255:9")),
                    options: vec![],
                },
            ],
            secret_fields: vec![],
            compatibility: core_compat(&[
                "daemon.protocol.v1",
                "runtime.builtin.v1",
                "api.infra.routing.v1",
                "host.udp_broadcast.v1",
                "tools.lockai_spi.v1",
            ]),
            tags: vec!["core".into(), "infra".into(), "homelab".into()],
            installed: false,
            installed_version: None,
            update_available: false,
        },
        ExtensionCatalogItem {
            id: "ext.android_deploy".into(),
            name: "Android Dev Deploy".into(),
            version: "1.0.0".into(),
            description: "Build, push, launch, and inspect logcat for Android dev APKs over USB, Wi-Fi Wireless Debugging, or Tailscale/NetBird VPN.".into(),
            kind: ExtensionKind::Custom,
            runtime: ExtensionRuntime::Script,
            extends_core: vec![],
            default_permission_mode: ExtensionPermissionMode::AskApproval,
            actions: vec![
                ExtensionActionSpec {
                    name: "android.devices".into(),
                    description: "List connected USB, Wi-Fi mDNS, and VPN/TCP Android devices.".into(),
                    args_hint: r#"{}"#.into(),
                    default_effect: Some(PolicyEffect::Allow),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "android.connect".into(),
                    description: "Connect ADB to a Wi-Fi or VPN IP:port endpoint (or auto-discover mDNS).".into(),
                    args_hint: r#"{"target": "100.x.y.z:5555"}"#.into(),
                    default_effect: Some(PolicyEffect::RequireApproval),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "android.pair_wifi".into(),
                    description: "Pair Android Wireless Debugging using IP:port and 6-digit code.".into(),
                    args_hint: r#"{"address": "192.0.2.10:42813", "code": "123456"}"#.into(),
                    default_effect: Some(PolicyEffect::RequireApproval),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "android.enable_tcpip".into(),
                    description: "Enable fixed ADB TCP/IP port (5555) for remote VPN pushes.".into(),
                    args_hint: r#"{"port": 5555}"#.into(),
                    default_effect: Some(PolicyEffect::RequireApproval),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "android.deploy_apk".into(),
                    description: "Install an APK onto your phone, launch the activity, and check logcat.".into(),
                    args_hint: r#"{"apk_path": ".../app-debug.apk", "package_name": "dev.metrodeck.app"}"#.into(),
                    default_effect: Some(PolicyEffect::RequireApproval),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "android.build_and_deploy".into(),
                    description: "Build an Android project (Tauri/Gradle/custom), deploy to phone, and verify logcat.".into(),
                    args_hint: r#"{"project_dir": "/path/to/repo/ui", "package_name": "dev.metrodeck.app"}"#.into(),
                    default_effect: Some(PolicyEffect::RequireApproval),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "android.logcat".into(),
                    description: "Read filtered recent error/console logcat lines for a running app package.".into(),
                    args_hint: r#"{"package_name": "dev.metrodeck.app", "lines": 40}"#.into(),
                    default_effect: Some(PolicyEffect::Allow),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
            ],
            config_schema: vec![
                ExtensionConfigField {
                    key: "adb_path".into(),
                    label: "ADB Binary Path (Optional)".into(),
                    field_type: "text".into(),
                    required: false,
                    description: "Leave blank to auto-detect adb / adb.exe from ANDROID_HOME or PATH.".into(),
                    default_value: Some(json!("")),
                    options: vec![],
                },
                ExtensionConfigField {
                    key: "default_serial".into(),
                    label: "Default Device Serial / mDNS ID".into(),
                    field_type: "text".into(),
                    required: false,
                    description: "Optional preferred serial (blank auto-picks USB → Wi-Fi mDNS → VPN).".into(),
                    default_value: Some(json!("")),
                    options: vec![],
                },
                ExtensionConfigField {
                    key: "vpn_adb_target".into(),
                    label: "VPN ADB Target (IP:5555)".into(),
                    field_type: "text".into(),
                    required: false,
                    description: "Optional Tailscale or NetBird IP:port fallback (e.g. 100.x.y.z:5555).".into(),
                    default_value: Some(json!("")),
                    options: vec![],
                },
                ExtensionConfigField {
                    key: "default_package".into(),
                    label: "Default Android Package ID".into(),
                    field_type: "text".into(),
                    required: false,
                    description: "Package to auto-launch & inspect in logcat after install.".into(),
                    default_value: Some(json!("dev.metrodeck.app")),
                    options: vec![],
                },
                ExtensionConfigField {
                    key: "default_activity".into(),
                    label: "Default Launch Activity".into(),
                    field_type: "text".into(),
                    required: false,
                    description: "Activity to launch after install.".into(),
                    default_value: Some(json!(".MainActivity")),
                    options: vec![],
                },
                ExtensionConfigField {
                    key: "cargo_target_dir".into(),
                    label: "Fast Cargo Target Dir (WSL/Linux)".into(),
                    field_type: "text".into(),
                    required: false,
                    description: "Optional native ext4 cache directory for fast Tauri Android builds.".into(),
                    default_value: Some(json!("~/.cache/metrodeck-android-target")),
                    options: vec![],
                },
                ExtensionConfigField {
                    key: "timeout_secs".into(),
                    label: "Build/Deploy Timeout (Seconds)".into(),
                    field_type: "number".into(),
                    required: false,
                    description: "Max seconds for Gradle/Tauri builds & Wi-Fi installs (up to 600).".into(),
                    default_value: Some(json!(300)),
                    options: vec![],
                },
            ],
            secret_fields: vec![],
            compatibility: core_compat(&[
                "daemon.protocol.v1",
                "runtime.script.json_stdin.v1",
                "api.policy.v1",
                "tools.lockai_spi.v1",
            ]),
            tags: vec!["android".into(), "mobile".into(), "deploy".into(), "adb".into()],
            installed: false,
            installed_version: None,
            update_available: false,
        },
        ExtensionCatalogItem {
            id: "core.browser".into(),
            name: "Desktop Browser Preview".into(),
            version: "1.0.0".into(),
            description: "Built-in desktop browser rendering for live web previews. Lets agent sessions open, reload, and manage interactive browser tabs directly inside MetroDeck.".into(),
            kind: ExtensionKind::Core,
            runtime: ExtensionRuntime::Builtin,
            extends_core: vec![],
            default_permission_mode: ExtensionPermissionMode::AutoAllow,
            actions: vec![
                ExtensionActionSpec {
                    name: "browser.open".into(),
                    description: "Open or navigate an in-app desktop browser preview tab to an http(s) URL (e.g. a local dev server or web app built by the session).".into(),
                    args_hint: r#"{"url": "http://localhost:5173", "title": "App Preview", "viewport": "desktop", "focus": true}"#.into(),
                    default_effect: Some(PolicyEffect::Allow),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "browser.reload".into(),
                    description: "Reload an open in-app desktop browser preview tab after rebuilding or updating files.".into(),
                    args_hint: r#"{"tab_id": "optional-tab-id"}"#.into(),
                    default_effect: Some(PolicyEffect::Allow),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "browser.close".into(),
                    description: "Close an open in-app desktop browser preview tab.".into(),
                    args_hint: r#"{"tab_id": "tab-id"}"#.into(),
                    default_effect: Some(PolicyEffect::Allow),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
                ExtensionActionSpec {
                    name: "browser.list".into(),
                    description: "List currently open in-app desktop browser preview tabs for this project.".into(),
                    args_hint: r#"{}"#.into(),
                    default_effect: Some(PolicyEffect::Allow),
                    expose_to_lockai: true,
                    review_workflow: None,
                },
            ],
            config_schema: vec![
                ExtensionConfigField {
                    key: "auto_focus".into(),
                    label: "Auto-Focus Opened Tabs".into(),
                    field_type: "boolean".into(),
                    required: false,
                    description: "Automatically focus newly opened browser preview tabs in Workspace.".into(),
                    default_value: Some(json!(true)),
                    options: vec![],
                },
            ],
            secret_fields: vec![],
            compatibility: core_compat(&[
                "daemon.protocol.v1",
                "runtime.builtin.v1",
                "api.browser_preview.v1",
                "api.events.sse.v1",
                "tools.lockai_spi.v1",
            ]),
            tags: vec!["browser".into(), "preview".into(), "mcp".into(), "desktop".into(), "web".into()],
            installed: false,
            installed_version: None,
            update_available: false,
        },
    ]
}

/// Seed baseline Core Extensions (`core.git`, `core.github`, `core.gitlab`, `core.browser`, `core.stt`)
/// on fresh startup and upgrade existing installs with new built-in core capabilities.
pub fn ensure_default_core_extensions(state: &AppState) {
    let existing = state.store.list_extensions().unwrap_or_default();
    let catalog = core_catalog_definitions();
    if existing.is_empty() {
        let defaults = [
            "core.git",
            "core.github",
            "core.gitlab",
            "core.browser",
            "core.stt",
        ];
        for item in catalog {
            if defaults.contains(&item.id.as_str()) {
                let pkg = catalog_item_to_package(item);
                if let Ok((saved, _)) = state.store.upsert_extension(pkg) {
                    let _ = sync_extension_to_tools_and_policy(state, &saved);
                }
            }
        }
    } else {
        for auto_id in ["core.browser", "core.stt"] {
            if !existing.iter().any(|e| e.id == auto_id) {
                if let Some(item) = catalog.iter().find(|c| c.id == auto_id).cloned() {
                    let pkg = catalog_item_to_package(item);
                    if let Ok((saved, _)) = state.store.upsert_extension(pkg) {
                        let _ = sync_extension_to_tools_and_policy(state, &saved);
                    }
                }
            }
        }
    }
}

fn resolve_bundled_script_path(rel_under_custom_tools: &str) -> String {
    let rel = PathBuf::from("custom-tools").join(rel_under_custom_tools);
    if rel.is_file() {
        return rel.canonicalize().unwrap_or(rel).display().to_string();
    }
    if let Ok(cwd) = std::env::current_dir() {
        let p = cwd.join(&rel);
        if p.is_file() {
            return p.display().to_string();
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors().skip(1).take(4) {
            let p = ancestor.join(&rel);
            if p.is_file() {
                return p.display().to_string();
            }
        }
    }
    rel.display().to_string()
}

fn catalog_item_to_package(item: ExtensionCatalogItem) -> ExtensionPackage {
    let mut config_values = BTreeMap::new();
    for f in &item.config_schema {
        if let Some(dv) = &f.default_value {
            config_values.insert(f.key.clone(), dv.clone());
        }
    }
    let (endpoint, args) = if item.id == "ext.android_deploy" {
        (
            "python3".to_string(),
            vec![resolve_bundled_script_path("android-deploy/android-deploy.py")],
        )
    } else {
        (String::new(), Vec::new())
    };
    let now = Utc::now();
    ExtensionPackage {
        id: item.id,
        name: item.name,
        version: item.version,
        available_version: None,
        update_available: false,
        description: item.description,
        kind: item.kind,
        runtime: item.runtime,
        extends_core: item.extends_core,
        source_url: None,
        endpoint,
        args,
        target_infra_id: None,
        enabled: true,
        permission_mode: item.default_permission_mode,
        scope: ExtensionScope::AllProjects,
        project_ids: Vec::new(),
        config_schema: item.config_schema,
        config_values,
        secret_fields: item.secret_fields,
        actions: item.actions,
        required_domains: Vec::new(),
        compatibility: item.compatibility,
        compatibility_report: None,
        auto_disabled_reason: None,
        health: HealthState::Healthy,
        health_detail: Some("Ready".into()),
        tags: item.tags,
        installed_at: now,
        updated_at: now,
    }
}

// ============================================================================
// Sync Extension Package <-> `tools` table + `permission_rules` table
// ============================================================================

fn rule_prefix(ext_id: &str) -> String {
    format!("ext_{ext_id}_")
}

/// Keeps `tools` and `permission_rules` cleanly synchronized with an ExtensionPackage so
/// `PolicyProver`, `ToolsBridge::invoke`, `lock-ai` SPI, and Android/Desktop Approvals all work seamlessly.
pub fn sync_extension_to_tools_and_policy(
    state: &AppState,
    ext: &ExtensionPackage,
) -> Result<(), String> {
    // 1. Replace managed tools belonging to this extension
    let _ = state.store.delete_tools_by_provider(&ext.id);
    let _ = state
        .store
        .delete_permission_rules_with_prefix(&rule_prefix(&ext.id));

    let pkg_effect = match (ext.enabled, ext.permission_mode) {
        (false, _) | (true, ExtensionPermissionMode::Off) => PolicyEffect::Deny,
        (true, ExtensionPermissionMode::AskApproval) => PolicyEffect::RequireApproval,
        (true, ExtensionPermissionMode::AutoAllow) => PolicyEffect::Allow,
    };

    for action in &ext.actions {
        let effective_default = if !ext.enabled || ext.permission_mode == ExtensionPermissionMode::Off
        {
            PolicyEffect::Deny
        } else if ext.permission_mode == ExtensionPermissionMode::AskApproval {
            PolicyEffect::RequireApproval
        } else {
            // AutoAllow: keep explicit Deny on host-only commit tools (like invoice.send)
            // so 2-phase human review cannot be bypassed.
            match action.default_effect {
                Some(PolicyEffect::Deny) => PolicyEffect::Deny,
                _ => PolicyEffect::Allow,
            }
        };

        let mut metadata = BTreeMap::new();
        metadata.insert("extension_id".into(), ext.id.clone());
        metadata.insert("extension_name".into(), ext.name.clone());
        metadata.insert("extension_runtime".into(), format!("{:?}", ext.runtime).to_lowercase());
        if let Some(ref infra) = ext.target_infra_id {
            metadata.insert("target_infra_id".into(), infra.clone());
        }
        if !ext.extends_core.is_empty() {
            metadata.insert("extends_core".into(), ext.extends_core.join(","));
        }

        // Route ALL Extension-managed tools through `ToolTransport::Builtin` so `ae-server`'s
        // `BuiltinToolDelegate` executes them with Vault secret injection, Core extension context,
        // MCP JSON-RPC, and optional Target Infra routing!
        let tool = ToolDefinition {
            name: action.name.clone(),
            provider_id: ext.id.clone(),
            version: ext.version.clone(),
            category: ext.tags.first().cloned().unwrap_or_else(|| "extension".into()),
            description: action.description.clone(),
            args_hint: action.args_hint.clone(),
            transport: ToolTransport::Builtin,
            endpoint: ext.endpoint.clone(),
            args: ext.args.clone(),
            auth_token: None,
            timeout_ms: 25_000,
            default_effect: effective_default,
            expose_to_lockai: ext.enabled && action.expose_to_lockai,
            declared_permissions: DeclaredToolPermissions {
                lockai_capabilities: if action.expose_to_lockai {
                    vec![action.name.clone()]
                } else {
                    vec![]
                },
                required_domains: ext.required_domains.clone(),
                required_secrets: ext.secret_fields.iter().map(|s| s.key.clone()).collect(),
                requires_operator_opt_in: false,
            },
            review_workflow: action.review_workflow.clone(),
            compatibility: ext.compatibility.clone(),
            compatibility_report: ext.compatibility_report.clone(),
            auto_disabled_reason: ext.auto_disabled_reason.clone(),
            enabled: ext.enabled,
            metadata,
            registered_at: ext.installed_at,
        };
        state
            .store
            .upsert_tool(tool)
            .map_err(|e| format!("sync extension tool failed: {e}"))?;

        // 2. Synthesize scoped permission rules when SelectedProjects is active
        if ext.enabled
            && ext.permission_mode != ExtensionPermissionMode::Off
            && ext.scope == ExtensionScope::SelectedProjects
            && effective_default != PolicyEffect::Deny
        {
            // Keep tool default_effect as Deny for non-selected projects and emit explicit rules per project!
            let mut restricted = state
                .store
                .get_tool(&action.name)
                .map_err(|e| e.to_string())?;
            restricted.default_effect = PolicyEffect::Deny;
            let _ = state.store.upsert_tool(restricted);

            for pid in &ext.project_ids {
                let rule = PermissionRule {
                    id: format!("{}{}_{}", rule_prefix(&ext.id), pid, action.name),
                    subject: format!("project:{pid}"),
                    capability: action.name.clone(),
                    effect: pkg_effect,
                    expires_at: None,
                    reason: format!("Extension '{}' scoped to project {}", ext.name, pid),
                };
                let _ = state.store.upsert_permission_rule(rule);
            }
        }
    }

    Ok(())
}

pub fn cleanup_extension_tools_and_policy(state: &AppState, ext_id: &str) {
    let _ = state.store.delete_tools_by_provider(ext_id);
    let _ = state
        .store
        .delete_permission_rules_with_prefix(&rule_prefix(ext_id));
}

// ============================================================================
// Core Extension Context Builder (for Custom Extensions built on Core Extensions)
// ============================================================================

fn build_core_extension_context(state: &AppState, ext: &ExtensionPackage) -> Value {
    let mut core_ctx = serde_json::Map::new();
    let integrations = state.store.list_provider_integrations().unwrap_or_default();

    for core_id in &ext.extends_core {
        match core_id.as_str() {
            "core.github" => {
                let gh_accounts: Vec<Value> = integrations
                    .iter()
                    .filter(|i| i.provider == AiProviderKind::Github)
                    .map(|i| {
                        json!({
                            "integration_id": i.id,
                            "name": i.name,
                            "status": i.status,
                            "account_label": i.account_label,
                            "is_default": i.is_default,
                        })
                    })
                    .collect();
                let cfg = state
                    .store
                    .get_extension("core.github")
                    .ok()
                    .map(|e| e.config_values)
                    .unwrap_or_default();
                core_ctx.insert(
                    "core.github".into(),
                    json!({ "accounts": gh_accounts, "config": cfg }),
                );
            }
            "core.gitlab" => {
                let gl_accounts: Vec<Value> = integrations
                    .iter()
                    .filter(|i| i.provider == AiProviderKind::Gitlab)
                    .map(|i| {
                        json!({
                            "integration_id": i.id,
                            "name": i.name,
                            "status": i.status,
                            "account_label": i.account_label,
                            "is_default": i.is_default,
                        })
                    })
                    .collect();
                let cfg = state
                    .store
                    .get_extension("core.gitlab")
                    .ok()
                    .map(|e| e.config_values)
                    .unwrap_or_default();
                core_ctx.insert(
                    "core.gitlab".into(),
                    json!({ "accounts": gl_accounts, "config": cfg }),
                );
            }
            other => {
                if let Ok(dep) = state.store.get_extension(other) {
                    core_ctx.insert(
                        other.to_string(),
                        json!({
                            "id": dep.id,
                            "name": dep.name,
                            "enabled": dep.enabled,
                            "config": dep.config_values,
                        }),
                    );
                }
            }
        }
    }
    Value::Object(core_ctx)
}

// ============================================================================
// MCP JSON-RPC 2.0 Helpers (stdio & HTTP)
// ============================================================================

async fn mcp_stdio_call(
    command: &str,
    args: &[String],
    secrets: &BTreeMap<String, String>,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    if command.trim().is_empty() {
        return Err("MCP stdio command is empty".into());
    }
    let mut cmd = Command::new(command);
    cmd.args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    for (k, v) in secrets {
        cmd.env(k, v);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn MCP stdio command '{command}': {e}"))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "MCP stdio stdin unavailable".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "MCP stdio stdout unavailable".to_string())?;
    let mut reader = BufReader::new(stdout).lines();

    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "metrodeck", "version": env!("CARGO_PKG_VERSION") }
        }
    });
    let init_notif = json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    });
    let call_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": method,
        "params": params
    });

    let write_batch = format!(
        "{}\n{}\n{}\n",
        serde_json::to_string(&init_req).unwrap_or_default(),
        serde_json::to_string(&init_notif).unwrap_or_default(),
        serde_json::to_string(&call_req).unwrap_or_default()
    );
    stdin
        .write_all(write_batch.as_bytes())
        .await
        .map_err(|e| format!("write to MCP stdio failed: {e}"))?;
    let _ = stdin.flush().await;
    drop(stdin);

    let result = tokio::time::timeout(Duration::from_secs(12), async {
        while let Ok(Some(line)) = reader.next_line().await {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                if val.get("id").and_then(|v| v.as_i64()) == Some(2) {
                    if let Some(err) = val.get("error") {
                        return Err(format!("MCP error: {err}"));
                    }
                    return Ok(val.get("result").cloned().unwrap_or(val));
                }
            }
        }
        Err("MCP stdio server closed before responding".into())
    })
    .await
    .map_err(|_| "MCP stdio call timed out after 12s".to_string())?;

    let _ = child.kill().await;
    result
}

async fn mcp_http_call(
    endpoint: &str,
    secrets: &BTreeMap<String, String>,
    required_domains: &[String],
    method: &str,
    params: Value,
) -> Result<Value, String> {
    let parsed_url = validate_outbound_http_url(endpoint, required_domains)?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())?;
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params
    });
    let mut req = client
        .post(parsed_url)
        .header("Accept", "application/json, text/event-stream")
        .json(&body);
    if let Some(tok) = secrets
        .get("MCP_AUTH_TOKEN")
        .or_else(|| secrets.get("API_KEY"))
        .or_else(|| secrets.get("AUTH_TOKEN"))
    {
        req = req.bearer_auth(tok);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("MCP HTTP request failed: {e}"))?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("MCP HTTP {status}: {text}"));
    }
    // Support both raw JSON and SSE `data: {...}` frames
    let json_text = text
        .lines()
        .find_map(|l| l.strip_prefix("data:").map(|s| s.trim()))
        .unwrap_or(text.trim());
    let val: Value =
        serde_json::from_str(json_text).map_err(|e| format!("decode MCP JSON failed: {e}"))?;
    if let Some(err) = val.get("error") {
        return Err(format!("MCP error: {err}"));
    }
    Ok(val.get("result").cloned().unwrap_or(val))
}

fn parse_mcp_discovered_actions(ext_id: &str, list_result: &Value) -> Vec<ExtensionActionSpec> {
    let prefix = ext_id
        .trim_start_matches("ext_")
        .replace(|c: char| !c.is_ascii_alphanumeric() && c != '_', "_");
    list_result
        .get("tools")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    let raw_name = t.get("name")?.as_str()?;
                    let full_name = if raw_name.contains('.') {
                        raw_name.to_string()
                    } else {
                        format!("{prefix}.{raw_name}")
                    };
                    let desc = t
                        .get("description")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let args_hint = t
                        .get("inputSchema")
                        .and_then(|v| serde_json::to_string(v).ok())
                        .unwrap_or_else(|| "{}".into());
                    Some(ExtensionActionSpec {
                        name: full_name,
                        description: desc,
                        args_hint,
                        default_effect: None,
                        expose_to_lockai: true,
                        review_workflow: None,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

// ============================================================================
// Extension Action Execution Engine (Local + Vault Secrets + Core Context + Infra Routing)
// ============================================================================

pub async fn execute_extension_action(
    state: &AppState,
    ext: &ExtensionPackage,
    req: &ToolInvokeRequest,
) -> Result<Value, String> {
    let secrets = load_extension_secrets(state, &ext.id);
    let core_context = build_core_extension_context(state, ext);

    // Optional Target Infra routing when an extension is pinned to a remote ManagedInfra.
    if let Some(infra_id) = ext
        .target_infra_id
        .as_deref()
        .filter(|s| !s.trim().is_empty() && *s != "local-pc")
    {
        if let Ok(infra) = state.store.get_managed_infra(infra_id) {
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .build()
                .map_err(|e| e.to_string())?;
            let url = format!(
                "{}/infra/v1/extensions/{}/invoke",
                infra.endpoint.trim_end_matches('/'),
                ext.id
            );
            let mut builder = client.post(&url).json(&json!({
                "extension_id": ext.id,
                "action": req.tool_name,
                "args": req.args,
                "config": ext.config_values,
                "core_context": core_context,
            }));
            if let Some(tok) =
                crate::infra_registry::resolve_infra_auth_token_fresh(state, &infra, false).await
            {
                builder = builder.bearer_auth(tok);
            }
            match builder.send().await {
                Ok(resp) if resp.status().is_success() => {
                    let body = resp.json::<Value>().await.unwrap_or(Value::Null);
                    return Ok(json!({
                        "routed_infra": infra.name,
                        "result": body,
                    }));
                }
                Ok(resp) if resp.status() != reqwest::StatusCode::NOT_FOUND => {
                    let st = resp.status();
                    let body = resp.text().await.unwrap_or_default();
                    return Err(format!("Infra '{}' returned HTTP {st}: {body}", infra.name));
                }
                _ => {
                    // Graceful fallback: remote Infra doesn't implement /extensions invoke yet ->
                    // continue locally while annotating target_infra_id!
                }
            }
        }
    }

    match ext.runtime {
        ExtensionRuntime::Builtin => execute_core_builtin(state, ext, req, &secrets).await,
        ExtensionRuntime::Script => {
            if ext.endpoint.trim().is_empty() {
                return Err(format!(
                    "Extension '{}' has no script/command configured",
                    ext.name
                ));
            }
            let mut cmd = Command::new(ext.endpoint.trim());
            cmd.args(&ext.args)
                .env("METRODECK_EXTENSION_ID", &ext.id)
                .env("METRODECK_TOOL", &req.tool_name)
                .env("METRODECK_API_URL", format!("http://{}", state.config.bind_addr))
                .env("METRODECK_CORE_EXTS", ext.extends_core.join(","))
                .env(
                    "METRODECK_CORE_CONTEXT",
                    serde_json::to_string(&core_context).unwrap_or_else(|_| "{}".into()),
                )
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());

            // Inject ONLY this extension's host-side Vault secrets into the child process env.
            for (k, v) in &secrets {
                cmd.env(k, v);
                cmd.env(format!("METRODECK_SECRET_{k}"), v);
            }

            let mut child = cmd
                .spawn()
                .map_err(|e| format!("spawn '{}' failed: {e}", ext.endpoint))?;
            let payload = serde_json::to_vec(&json!({
                "extension_id": ext.id,
                "action": req.tool_name,
                "args": req.args,
                "config": ext.config_values,
                "project_id": req.project_id,
                "extends_core": ext.extends_core,
                "core_context": core_context,
            }))
            .map_err(|e| e.to_string())?;

            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(&payload).await;
                let _ = stdin.shutdown().await;
            }

            let script_timeout_secs = ext
                .config_values
                .get("timeout_secs")
                .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok())))
                .unwrap_or(20)
                .clamp(5, 600);

            let output = tokio::time::timeout(
                Duration::from_secs(script_timeout_secs),
                child.wait_with_output(),
            )
                .await
                .map_err(|_| "extension script timed out after 20s".to_string())?
                .map_err(|e| e.to_string())?;

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(format!(
                    "script exited {}: {}",
                    output.status,
                    stderr.trim()
                ));
            }
            let parsed: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
                json!({ "stdout": String::from_utf8_lossy(&output.stdout).trim() })
            });
            Ok(parsed.get("result").cloned().unwrap_or(parsed))
        }
        ExtensionRuntime::Http => {
            if ext.endpoint.trim().is_empty() {
                return Err(format!("Extension '{}' has no HTTP endpoint configured", ext.name));
            }
            let base = ext.endpoint.trim().trim_end_matches('/');
            let url = if base.ends_with("/invoke") || base.contains("/hooks/") || base.contains("/webhook") {
                base.to_string()
            } else {
                format!("{base}/invoke")
            };
            let parsed_url = validate_outbound_http_url(&url, &ext.required_domains)?;
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|e| e.to_string())?;
            let mut builder = client.post(parsed_url).json(&json!({
                "extension_id": ext.id,
                "tool": req.tool_name,
                "action": req.tool_name,
                "args": req.args,
                "config": ext.config_values,
                "project_id": req.project_id,
                "core_context": core_context,
            }));
            if let Some(tok) = secrets
                .get("API_KEY")
                .or_else(|| secrets.get("AUTH_TOKEN"))
                .or_else(|| secrets.get("BEARER_TOKEN"))
                .or_else(|| secrets.values().next())
            {
                builder = builder.bearer_auth(tok);
            }
            let resp = builder
                .send()
                .await
                .map_err(|e| format!("HTTP invoke {url} failed: {e}"))?;
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            if !status.is_success() {
                return Err(format!("HTTP {status}: {text}"));
            }
            let parsed: Value =
                serde_json::from_str(&text).unwrap_or_else(|_| json!({ "body": text }));
            Ok(parsed.get("result").cloned().unwrap_or(parsed))
        }
        ExtensionRuntime::McpStdio => {
            let mcp_tool_name = req
                .tool_name
                .split_once('.')
                .map(|(_, tail)| tail)
                .unwrap_or(&req.tool_name);
            mcp_stdio_call(
                &ext.endpoint,
                &ext.args,
                &secrets,
                "tools/call",
                json!({ "name": mcp_tool_name, "arguments": req.args }),
            )
            .await
        }
        ExtensionRuntime::McpHttp => {
            let mcp_tool_name = req
                .tool_name
                .split_once('.')
                .map(|(_, tail)| tail)
                .unwrap_or(&req.tool_name);
            mcp_http_call(
                &ext.endpoint,
                &secrets,
                &ext.required_domains,
                "tools/call",
                json!({ "name": mcp_tool_name, "arguments": req.args }),
            )
            .await
        }
    }
}

async fn execute_core_builtin(
    state: &AppState,
    ext: &ExtensionPackage,
    req: &ToolInvokeRequest,
    secrets: &BTreeMap<String, String>,
) -> Result<Value, String> {
    match req.tool_name.as_str() {
        "github.list_repos" | "gitlab.list_repos" => {
            let wanted = if req.tool_name.starts_with("github.") {
                AiProviderKind::Github
            } else {
                AiProviderKind::Gitlab
            };
            let explicit_id = req.args.get("integration_id").and_then(|v| v.as_str());
            let query = req.args.get("query").and_then(|v| v.as_str()).map(|s| s.to_lowercase());
            let list = state
                .store
                .list_provider_integrations()
                .map_err(|e| e.to_string())?;
            let target = if let Some(id) = explicit_id {
                list.into_iter().find(|i| i.id == id)
            } else {
                list.iter()
                    .find(|i| i.provider == wanted && i.is_default)
                    .or_else(|| list.iter().find(|i| i.provider == wanted))
                    .cloned()
            };
            let Some(integration) = target else {
                return Err(format!(
                    "No connected {} integration found. Connect one in Integrations first.",
                    wanted.as_str()
                ));
            };
            let mut repos = crate::git::list_remote_repos(state, &integration.id).await?;
            if let Some(ref q) = query {
                if !q.is_empty() {
                    repos.retain(|r| {
                        r.full_name.to_lowercase().contains(q)
                            || r.name.to_lowercase().contains(q)
                    });
                }
            }
            Ok(json!({
                "integration_id": integration.id,
                "provider": wanted.as_str(),
                "count": repos.len(),
                "repos": repos,
            }))
        }
        "github.create_repo" | "gitlab.create_repo" => {
            let wanted = if req.tool_name.starts_with("github.") {
                AiProviderKind::Github
            } else {
                AiProviderKind::Gitlab
            };
            let name = req
                .args
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "repo 'name' argument is required".to_string())?
                .to_string();
            let list = state
                .store
                .list_provider_integrations()
                .map_err(|e| e.to_string())?;
            let integration = list
                .iter()
                .find(|i| i.provider == wanted && i.is_default)
                .or_else(|| list.iter().find(|i| i.provider == wanted))
                .cloned()
                .ok_or_else(|| format!("No connected {} integration found", wanted.as_str()))?;
            let created = crate::git::create_remote_repo(
                state,
                &integration.id,
                CreateRemoteRepoRequest {
                    name,
                    description: req
                        .args
                        .get("description")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    private: req
                        .args
                        .get("private")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true),
                    namespace: req
                        .args
                        .get("namespace")
                        .or_else(|| req.args.get("org_or_namespace"))
                        .and_then(|v| v.as_str())
                        .map(String::from),
                    auto_init: req
                        .args
                        .get("auto_init")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                },
            )
            .await?;
            Ok(serde_json::to_value(created).unwrap_or(Value::Null))
        }
        "invoice.create_draft" => {
            let client = req
                .args
                .get("client")
                .and_then(|v| v.as_str())
                .unwrap_or("Acme Client");
            let amount = req
                .args
                .get("amount")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            let currency = req
                .args
                .get("currency")
                .and_then(|v| v.as_str())
                .unwrap_or("USD");
            let memo = req
                .args
                .get("memo")
                .and_then(|v| v.as_str())
                .unwrap_or("Consulting services");
            let draft_id = format!("INV-{}", &Uuid::now_v7().simple().to_string()[..8].to_uppercase());
            Ok(json!({
                "draft_id": draft_id,
                "status": "draft",
                "client": client,
                "amount": amount,
                "currency": currency,
                "memo": memo,
                "summary": format!("Invoice {draft_id} for {client}: {amount:.2} {currency} ({memo})"),
                "follow_up_args": {
                    "draft_id": draft_id,
                    "client": client,
                    "amount": amount,
                    "currency": currency,
                    "memo": memo,
                },
                "created_at": Utc::now().to_rfc3339(),
            }))
        }
        "invoice.send" => {
            let draft_id = req
                .args
                .get("draft_id")
                .and_then(|v| v.as_str())
                .unwrap_or("INV-UNKNOWN");
            let client_name = req
                .args
                .get("client")
                .and_then(|v| v.as_str())
                .unwrap_or("Acme Client");
            let webhook = ext
                .config_values
                .get("webhook_url")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let mut webhook_dispatched = false;
            if let Some(url) = webhook {
                let parsed_webhook = validate_outbound_http_url(url, &ext.required_domains)?;
                let http = reqwest::Client::builder()
                    .timeout(Duration::from_secs(10))
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                    .map_err(|e| e.to_string())?;
                let mut b = http.post(parsed_webhook).json(&req.args);
                if let Some(key) = secrets.get("INVOICE_API_KEY") {
                    b = b.bearer_auth(key);
                }
                let resp = b
                    .send()
                    .await
                    .map_err(|e| format!("invoice webhook failed: {e}"))?;
                if !resp.status().is_success() {
                    return Err(format!("invoice webhook returned HTTP {}", resp.status()));
                }
                webhook_dispatched = true;
            }
            Ok(json!({
                "draft_id": draft_id,
                "client": client_name,
                "status": "sent",
                "webhook_dispatched": webhook_dispatched,
                "sent_at": Utc::now().to_rfc3339(),
                "approved_by": req.metadata.get("approved_by"),
            }))
        }
        "stt.transcribe" => {
            use base64::Engine as _;

            let backend = ext
                .config_values
                .get("backend")
                .and_then(|v| v.as_str())
                .unwrap_or("whisper_cli");
            let language = req
                .args
                .get("language")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|lang| -> Result<String, String> {
                    if lang.len() > 16
                        || lang.starts_with('-')
                        || !lang.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                    {
                        return Err(format!("invalid STT language code '{lang}'"));
                    }
                    Ok(lang.to_string())
                })
                .transpose()?;
            let mime_type = req
                .args
                .get("mime_type")
                .and_then(|v| v.as_str())
                .unwrap_or("audio/webm");
            let file_ext = if mime_type.contains("wav") {
                "wav"
            } else if mime_type.contains("mp4") || mime_type.contains("m4a") {
                "m4a"
            } else if mime_type.contains("ogg") {
                "ogg"
            } else if mime_type.contains("mpeg") || mime_type.contains("mp3") {
                "mp3"
            } else {
                "webm"
            };
            let audio_bytes: Option<Vec<u8>> = req
                .args
                .get("audio_base64")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|b64| {
                    // Reject oversized base64 payloads before allocating decoded buffers.
                    let max_b64_len = (MAX_STT_AUDIO_BYTES / 3 + 2) * 4;
                    if b64.len() > max_b64_len {
                        return Err(format!(
                            "STT audio payload exceeds maximum allowed size ({} MiB)",
                            MAX_STT_AUDIO_BYTES / (1024 * 1024)
                        ));
                    }
                    let decoded = base64::engine::general_purpose::STANDARD
                        .decode(b64)
                        .map_err(|e| format!("invalid audio_base64: {e}"))?;
                    if decoded.len() > MAX_STT_AUDIO_BYTES {
                        return Err(format!(
                            "STT audio payload exceeds maximum allowed size ({} MiB)",
                            MAX_STT_AUDIO_BYTES / (1024 * 1024)
                        ));
                    }
                    Ok(decoded)
                })
                .transpose()?;

            match backend {
                "openai_compat" => {
                    let url = ext
                        .config_values
                        .get("openai_url")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            "STT openai_url is not configured (set OpenAI-Compatible Endpoint in Voice & Speech settings)".to_string()
                        })?;
                    let parsed_stt_url = validate_outbound_http_url(url, &ext.required_domains)?;
                    let model = ext
                        .config_values
                        .get("model")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("whisper-1")
                        .to_string();
                    let bytes = audio_bytes.ok_or_else(|| {
                        "openai_compat STT requires audio_base64 payload".to_string()
                    })?;
                    let part = reqwest::multipart::Part::bytes(bytes)
                        .file_name(format!("voice.{file_ext}"));
                    let mut form = reqwest::multipart::Form::new()
                        .part("file", part)
                        .text("model", model.clone());
                    if let Some(ref lang) = language {
                        form = form.text("language", lang.clone());
                    }
                    let client = reqwest::Client::builder()
                        .timeout(std::time::Duration::from_secs(45))
                        .redirect(reqwest::redirect::Policy::none())
                        .build()
                        .map_err(|e| format!("http client: {e}"))?;
                    let mut http_req = client.post(parsed_stt_url).multipart(form);
                    if let Some(key) = secrets.get("STT_API_KEY").filter(|k| !k.trim().is_empty()) {
                        http_req = http_req.bearer_auth(key.trim());
                    }
                    let resp = http_req
                        .send()
                        .await
                        .map_err(|e| format!("STT request to {url} failed: {e}"))?;
                    let status = resp.status();
                    let body = resp.text().await.unwrap_or_default();
                    if !status.is_success() {
                        return Err(format!("STT endpoint returned HTTP {status}: {}", body.trim()));
                    }
                    let parsed: Value = serde_json::from_str(&body)
                        .unwrap_or_else(|_| json!({ "text": body.trim() }));
                    let text = parsed
                        .get("text")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    Ok(json!({
                        "backend": backend,
                        "model": model,
                        "text": text,
                        "transcribed_at": Utc::now().to_rfc3339(),
                    }))
                }
                "whisper_cli" => {
                    let bytes = audio_bytes.ok_or_else(|| {
                        "whisper_cli STT requires audio_base64 payload".to_string()
                    })?;
                    let temp_path = std::env::temp_dir().join(format!(
                        "mdt-stt-{}.{file_ext}",
                        Uuid::now_v7().simple()
                    ));
                    #[cfg(unix)]
                    {
                        use std::io::Write as _;
                        use std::os::unix::fs::OpenOptionsExt;
                        let temp_clone = temp_path.clone();
                        let bytes_clone = bytes.clone();
                        tokio::task::spawn_blocking(move || -> std::io::Result<()> {
                            let mut f = std::fs::OpenOptions::new()
                                .create_new(true)
                                .write(true)
                                .mode(0o600)
                                .open(&temp_clone)?;
                            f.write_all(&bytes_clone)
                        })
                        .await
                        .map_err(|e| format!("write temp audio task failed: {e}"))?
                        .map_err(|e| format!("write temp audio: {e}"))?;
                    }
                    #[cfg(not(unix))]
                    {
                        tokio::fs::write(&temp_path, &bytes)
                            .await
                            .map_err(|e| format!("write temp audio: {e}"))?;
                    }
                    let mut cmd = tokio::process::Command::new("whisper-cli");
                    if let Some(model) = ext
                        .config_values
                        .get("model")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && *s != "whisper-1")
                    {
                        if model.starts_with('-') || model.contains('\0') {
                            let _ = tokio::fs::remove_file(&temp_path).await;
                            return Err("invalid whisper-cli model path (cannot start with '-')".into());
                        }
                        cmd.arg("-m").arg(model);
                    }
                    if let Some(ref lang) = language {
                        cmd.arg("-l").arg(lang);
                    }
                    cmd.arg("-nt").arg("-f").arg(&temp_path);
                    let run = cmd.output().await;
                    let _ = tokio::fs::remove_file(&temp_path).await;
                    let output = run.map_err(|e| {
                        format!("failed to run whisper-cli (is whisper.cpp installed on daemon host?): {e}")
                    })?;
                    if !output.status.success() {
                        return Err(format!(
                            "whisper-cli exited {}: {}",
                            output.status,
                            String::from_utf8_lossy(&output.stderr).trim()
                        ));
                    }
                    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
                    Ok(json!({
                        "backend": backend,
                        "text": text,
                        "transcribed_at": Utc::now().to_rfc3339(),
                    }))
                }
                other => Err(format!(
                    "Unsupported STT backend '{other}'. Open Settings → Extensions & Tools → Voice & Speech and choose 'whisper_cli' or 'openai_compat'."
                )),
            }
        }
        "homelab.wake_nas" => {
            let mac_str = req
                .args
                .get("mac")
                .and_then(|v| v.as_str())
                .or_else(|| ext.config_values.get("default_mac").and_then(|v| v.as_str()))
                .ok_or_else(|| "MAC address is required (set default_mac or pass {\"mac\":\"AA:BB:CC:DD:EE:FF\"})".to_string())?;
            let broadcast = req
                .args
                .get("broadcast")
                .and_then(|v| v.as_str())
                .or_else(|| ext.config_values.get("broadcast_addr").and_then(|v| v.as_str()))
                .unwrap_or("255.255.255.255:9");
            let target_addr = if broadcast.contains(':') {
                broadcast.to_string()
            } else {
                format!("{broadcast}:9")
            };
            let mac_bytes = parse_mac_bytes(mac_str)?;
            let mut packet = Vec::with_capacity(102);
            packet.extend_from_slice(&[0xffu8; 6]);
            for _ in 0..16 {
                packet.extend_from_slice(&mac_bytes);
            }
            let sock = UdpSocket::bind("0.0.0.0:0").map_err(|e| format!("UDP bind failed: {e}"))?;
            sock.set_broadcast(true)
                .map_err(|e| format!("set_broadcast failed: {e}"))?;
            sock.send_to(&packet, &target_addr)
                .map_err(|e| format!("WoL send_to {target_addr} failed: {e}"))?;
            Ok(json!({
                "ok": true,
                "mac": mac_str,
                "broadcast": target_addr,
                "bytes_sent": packet.len(),
                "sent_at": Utc::now().to_rfc3339(),
            }))
        }
        "browser.open" | "browser.reload" | "browser.close" | "browser.list" => {
            execute_browser_action(
                state,
                req.tool_name.as_str(),
                &req.args,
                req.project_id.clone(),
                req.requester_entity_id.clone(),
                ext.config_values
                    .get("auto_focus")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true),
            )
        }
        other => Ok(json!({
            "extension_id": ext.id,
            "action": other,
            "args": req.args,
            "handled_by": "core_extension",
            "timestamp": Utc::now().to_rfc3339(),
        })),
    }
}

// ============================================================================
// Built-In Desktop Browser Preview Tab Registry & REST Handlers
// ============================================================================

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BrowserPreviewTab {
    pub id: String,
    pub url: String,
    pub title: String,
    pub project_id: Option<String>,
    pub requester_entity_id: Option<String>,
    pub viewport: String,
    pub reload_seq: u64,
    pub created_at: String,
    pub updated_at: String,
}

fn browser_tabs_store() -> &'static std::sync::Mutex<Vec<BrowserPreviewTab>> {
    static TABS: std::sync::OnceLock<std::sync::Mutex<Vec<BrowserPreviewTab>>> =
        std::sync::OnceLock::new();
    TABS.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

fn validate_browser_url(state: &AppState, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("url is required".into());
    }
    let parsed = validate_outbound_http_url(trimmed, &[])?;
    // Prevent preview iframe from targeting the MetroDeck daemon control plane itself.
    let daemon_port: u16 = state
        .config
        .bind_addr
        .rsplit(':')
        .next()
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(8420);
    if let Some(host) = parsed.host_str() {
        let bare = host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
        let is_loopback = bare == "localhost" || bare == "127.0.0.1" || bare == "::1";
        let target_port = parsed.port_or_known_default().unwrap_or(80);
        if is_loopback && target_port == daemon_port {
            return Err(format!(
                "Browser Preview cannot open the MetroDeck control-plane daemon port ({daemon_port})"
            ));
        }
    }
    Ok(parsed.as_str().to_string())
}

fn derive_browser_title(url: &str) -> String {
    let stripped = url
        .trim()
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_end_matches('/');
    if stripped.len() > 36 {
        format!("{}…", &stripped[..35])
    } else if stripped.is_empty() {
        "Browser Preview".into()
    } else {
        stripped.to_string()
    }
}

pub fn execute_browser_action(
    state: &AppState,
    action: &str,
    args: &Value,
    project_id: Option<String>,
    requester_entity_id: Option<String>,
    default_auto_focus: bool,
) -> Result<Value, String> {
    match action {
        "browser.open" => {
            let raw_url = args
                .get("url")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "url is required".to_string())?;
            let url = validate_browser_url(state, raw_url)?;
            let title = args
                .get("title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .unwrap_or_else(|| derive_browser_title(&url));
            let viewport = match args
                .get("viewport")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .as_deref()
            {
                Some("mobile") => "mobile".to_string(),
                Some("tablet") => "tablet".to_string(),
                _ => "desktop".to_string(),
            };
            let focus = args
                .get("focus")
                .and_then(|v| v.as_bool())
                .unwrap_or(default_auto_focus);
            let requested_tab_id = args
                .get("tab_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);

            let now = Utc::now().to_rfc3339();
            let saved_tab = {
                let mut tabs = browser_tabs_store()
                    .lock()
                    .map_err(|_| "browser tab store lock poisoned".to_string())?;
                // Reuse existing tab if tab_id matches OR same project_id + exact url matches
                let existing_idx = if let Some(ref tid) = requested_tab_id {
                    tabs.iter().position(|t| t.id == *tid)
                } else {
                    tabs.iter()
                        .position(|t| t.project_id == project_id && t.url == url)
                };
                if let Some(idx) = existing_idx {
                    let tab = &mut tabs[idx];
                    tab.url = url.clone();
                    tab.title = title.clone();
                    tab.viewport = viewport.clone();
                    tab.reload_seq += 1;
                    tab.updated_at = now.clone();
                    if requester_entity_id.is_some() {
                        tab.requester_entity_id = requester_entity_id.clone();
                    }
                    tab.clone()
                } else {
                    let id = requested_tab_id.unwrap_or_else(|| {
                        format!("btab-{}", &Uuid::now_v7().simple().to_string()[..10])
                    });
                    let tab = BrowserPreviewTab {
                        id,
                        url,
                        title,
                        project_id: project_id.clone(),
                        requester_entity_id: requester_entity_id.clone(),
                        viewport,
                        reload_seq: 1,
                        created_at: now.clone(),
                        updated_at: now,
                    };
                    tabs.push(tab.clone());
                    // Cap stored preview tabs to 32 most recent
                    if tabs.len() > 32 {
                        let excess = tabs.len() - 32;
                        tabs.drain(0..excess);
                    }
                    tab
                }
            };

            let _ = state.store.append_event(
                "browser.tab_opened",
                requester_entity_id.clone(),
                project_id.clone(),
                json!({
                    "tab": saved_tab,
                    "focus": focus,
                }),
            );

            Ok(json!({
                "ok": true,
                "tab": saved_tab,
                "focus": focus,
                "message": format!("Opened '{}' in MetroDeck desktop browser preview", saved_tab.url),
            }))
        }
        "browser.reload" => {
            let requested_tab_id = args
                .get("tab_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let updated_tab = {
                let mut tabs = browser_tabs_store()
                    .lock()
                    .map_err(|_| "browser tab store lock poisoned".to_string())?;
                let idx = if let Some(ref tid) = requested_tab_id {
                    tabs.iter().position(|t| t.id == *tid)
                } else {
                    tabs.iter()
                        .rposition(|t| project_id.is_none() || t.project_id == project_id)
                };
                let Some(idx) = idx else {
                    return Err("No matching open browser preview tab found".into());
                };
                let tab = &mut tabs[idx];
                if let Some(new_url) = args.get("url").and_then(|v| v.as_str()) {
                    tab.url = validate_browser_url(state, new_url)?;
                }
                tab.reload_seq += 1;
                tab.updated_at = Utc::now().to_rfc3339();
                tab.clone()
            };

            let _ = state.store.append_event(
                "browser.tab_reloaded",
                requester_entity_id,
                updated_tab.project_id.clone().or(project_id),
                json!({
                    "tab": updated_tab,
                }),
            );

            Ok(json!({
                "ok": true,
                "tab": updated_tab,
            }))
        }
        "browser.close" => {
            let tid = args
                .get("tab_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "tab_id is required".to_string())?
                .to_string();
            let removed = {
                let mut tabs = browser_tabs_store()
                    .lock()
                    .map_err(|_| "browser tab store lock poisoned".to_string())?;
                if let Some(idx) = tabs.iter().position(|t| t.id == tid) {
                    Some(tabs.remove(idx))
                } else {
                    None
                }
            };
            let _ = state.store.append_event(
                "browser.tab_closed",
                requester_entity_id,
                removed.as_ref().and_then(|t| t.project_id.clone()).or(project_id),
                json!({ "tab_id": tid }),
            );
            Ok(json!({
                "ok": true,
                "closed": removed.is_some(),
                "tab_id": tid,
            }))
        }
        "browser.list" => {
            let tabs: Vec<BrowserPreviewTab> = {
                let guard = browser_tabs_store()
                    .lock()
                    .map_err(|_| "browser tab store lock poisoned".to_string())?;
                guard
                    .iter()
                    .filter(|t| {
                        project_id.is_none()
                            || t.project_id.is_none()
                            || t.project_id == project_id
                    })
                    .cloned()
                    .collect()
            };
            Ok(json!({
                "ok": true,
                "count": tabs.len(),
                "tabs": tabs,
            }))
        }
        other => Err(format!("unknown browser action '{other}'")),
    }
}

#[derive(Debug, serde::Deserialize)]
pub struct ListBrowserTabsQuery {
    pub project_id: Option<String>,
}

/// `GET /api/v1/browser/tabs`
pub async fn api_list_browser_tabs(
    axum::extract::Query(q): axum::extract::Query<ListBrowserTabsQuery>,
) -> ApiResult<Value> {
    let tabs: Vec<BrowserPreviewTab> = browser_tabs_store()
        .lock()
        .map(|g| {
            g.iter()
                .filter(|t| {
                    q.project_id.is_none()
                        || t.project_id.is_none()
                        || t.project_id == q.project_id
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    Ok(Json(json!({
        "ok": true,
        "tabs": tabs,
    })))
}

/// `POST /api/v1/browser/tabs`
pub async fn api_open_browser_tab(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    let pid = body
        .get("project_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let res = execute_browser_action(&state, "browser.open", &body, pid, None, true)
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(res))
}

/// `DELETE /api/v1/browser/tabs/{id}`
pub async fn api_close_browser_tab(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Value> {
    let res = execute_browser_action(&state, "browser.close", &json!({ "tab_id": id }), None, None, false)
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(res))
}

fn parse_mac_bytes(mac: &str) -> Result<[u8; 6], String> {
    let parts: Vec<&str> = mac.trim().split(|c| c == ':' || c == '-').collect();
    if parts.len() != 6 {
        return Err(format!("invalid MAC address '{mac}' (expected 6 hex octets)"));
    }
    let mut out = [0u8; 6];
    for (idx, p) in parts.iter().enumerate() {
        out[idx] = u8::from_str_radix(p, 16)
            .map_err(|_| format!("invalid hex octet '{p}' in MAC address"))?;
    }
    Ok(out)
}

// ============================================================================
// HTTP REST API Handlers (`/api/v1/extensions*`)
// ============================================================================

/// `GET /api/v1/extensions` — List all installed extensions (with live Vault `is_set` flags)
/// plus the curated 1-click Core Extensions Catalog.
pub async fn api_list_extensions(State(state): State<AppState>) -> ApiResult<Value> {
    let installed_raw = state
        .store
        .list_extensions()
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let installed_versions: std::collections::HashMap<String, String> = installed_raw
        .iter()
        .map(|e| (e.id.clone(), e.version.clone()))
        .collect();
    let installed: Vec<ExtensionPackage> = installed_raw
        .into_iter()
        .map(|e| hydrate_secret_flags(&state, e))
        .collect();
    let outdated_count = installed.iter().filter(|e| e.update_available).count();
    let incompatible_count = installed
        .iter()
        .filter(|e| {
            e.compatibility_report
                .as_ref()
                .map(|r| !r.compatible)
                .unwrap_or(false)
        })
        .count();
    let catalog: Vec<ExtensionCatalogItem> = core_catalog_definitions()
        .into_iter()
        .map(|mut item| {
            if let Some(iv) = installed_versions.get(&item.id) {
                item.installed = true;
                item.installed_version = Some(iv.clone());
                item.update_available = semver_is_newer(&item.version, iv);
            }
            item
        })
        .collect();
    Ok(Json(json!({
        "ok": true,
        "installed": installed,
        "catalog": catalog,
        "outdated_count": outdated_count,
        "incompatible_count": incompatible_count,
        "daemon_supported_apis": crate::compat::daemon_supported_apis(),
    })))
}

/// `GET /api/v1/extensions/{id}`
pub async fn api_get_extension(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Value> {
    let ext = state
        .store
        .get_extension(&id)
        .map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;
    Ok(Json(json!({
        "ok": true,
        "extension": hydrate_secret_flags(&state, ext),
    })))
}

/// `POST /api/v1/extensions` — 1-click install from Core Catalog, remote Manifest URL, MCP server,
/// or Guided Custom Extension Builder.
pub async fn api_install_extension(
    State(state): State<AppState>,
    Json(req): Json<InstallExtensionRequest>,
) -> ApiResult<Value> {
    let mut pkg = if let Some(catalog_id) = req.catalog_id.as_deref().filter(|s| !s.trim().is_empty())
    {
        let item = core_catalog_definitions()
            .into_iter()
            .find(|c| c.id == catalog_id)
            .ok_or_else(|| api_err(StatusCode::NOT_FOUND, format!("Unknown catalog_id '{catalog_id}'")))?;
        catalog_item_to_package(item)
    } else if let Some(url) = req.manifest_url.as_deref().filter(|s| !s.trim().is_empty()) {
        let parsed_manifest_url = validate_outbound_http_url(url, &[])
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, format!("invalid manifest_url: {e}")))?;
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(12))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let resp = client
            .get(parsed_manifest_url)
            .send()
            .await
            .map_err(|e| api_err(StatusCode::BAD_GATEWAY, format!("fetch manifest failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(api_err(
                StatusCode::BAD_GATEWAY,
                format!("manifest URL returned HTTP {}", resp.status()),
            ));
        }
        let mut fetched = resp
            .json::<ExtensionPackage>()
            .await
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, format!("invalid extension manifest JSON: {e}")))?;
        validate_extension_id(&fetched.id)
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
        // Never allow remote untrusted manifests to register local host commands (Script / McpStdio).
        if matches!(fetched.runtime, ExtensionRuntime::Script | ExtensionRuntime::McpStdio) {
            return Err(api_err(
                StatusCode::BAD_REQUEST,
                "Remote manifest URLs cannot register local Script or MCP Stdio commands; configure local commands explicitly in the Extension Builder.",
            ));
        }
        fetched.kind = ExtensionKind::Custom;
        fetched.source_url = Some(url.trim().to_string());
        // Always start remote manifests in AskApproval mode until explicitly changed by the operator.
        fetched.permission_mode = ExtensionPermissionMode::AskApproval;
        fetched.installed_at = Utc::now();
        fetched.updated_at = Utc::now();
        fetched
    } else {
        let name = req
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| api_err(StatusCode::BAD_REQUEST, "Extension name is required"))?
            .to_string();
        let id = req
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| metrodeck_protocol::unique_id(&name, "ext"));
        validate_extension_id(&id).map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
        let runtime = req.runtime.unwrap_or(ExtensionRuntime::Script);
        let now = Utc::now();
        ExtensionPackage {
            id,
            name,
            version: req.version.unwrap_or_else(|| "0.1.0".into()),
            available_version: None,
            update_available: false,
            description: req.description.unwrap_or_default(),
            kind: ExtensionKind::Custom,
            runtime,
            extends_core: req.extends_core.clone(),
            source_url: None,
            endpoint: req.endpoint.clone().unwrap_or_default(),
            args: req.args.clone(),
            target_infra_id: req.target_infra_id.clone().filter(|s| !s.trim().is_empty()),
            enabled: req.enabled.unwrap_or(true),
            permission_mode: req.permission_mode.unwrap_or(ExtensionPermissionMode::AskApproval),
            scope: req.scope.unwrap_or(ExtensionScope::AllProjects),
            project_ids: req.project_ids.clone(),
            config_schema: req.config_schema.clone(),
            config_values: req.config_values.clone(),
            secret_fields: req.secret_fields.clone(),
            actions: req.actions.clone(),
            required_domains: req.required_domains.clone(),
            compatibility: req.compatibility.clone().unwrap_or_else(|| CompatibilityRequirements {
                min_daemon_version: Some(crate::updater::DAEMON_VERSION.to_string()),
                max_daemon_version: None,
                protocol_version: Some(crate::updater::PROTOCOL_VERSION),
                uses_apis: crate::compat::default_runtime_apis(runtime),
                min_sdk_version: None,
            }),
            compatibility_report: None,
            auto_disabled_reason: None,
            health: HealthState::Healthy,
            health_detail: Some("Installed".into()),
            tags: if req.tags.is_empty() {
                vec!["custom".into()]
            } else {
                req.tags.clone()
            },
            installed_at: now,
            updated_at: now,
        }
    };

    // Apply any explicit overrides provided alongside catalog_id / manifest_url
    if let Some(t) = req.target_infra_id.as_deref() {
        pkg.target_infra_id = if t.trim().is_empty() {
            None
        } else {
            Some(t.trim().to_string())
        };
    }
    if let Some(pm) = req.permission_mode {
        pkg.permission_mode = pm;
    }
    if let Some(en) = req.enabled {
        pkg.enabled = en;
    }
    if !req.config_values.is_empty() {
        for (k, v) in req.config_values {
            pkg.config_values.insert(k, v);
        }
    }
    if let Some(compat) = req.compatibility {
        pkg.compatibility = compat;
    }
    let catalog_now = core_catalog_definitions();
    pkg.compatibility = crate::compat::effective_extension_compatibility(&pkg, &catalog_now);
    let target_now = crate::compat::DaemonCompatProfile::current();
    let (compat_ok, compat_reasons, _) =
        crate::compat::evaluate_requirements(&pkg.compatibility, &target_now);
    if !compat_ok {
        let reason = compat_reasons.join("; ");
        pkg.enabled = false;
        pkg.auto_disabled_reason = Some(reason.clone());
        pkg.health = HealthState::Warning;
        pkg.health_detail = Some(format!(
            "Auto-disabled on install (incompatible with daemon v{}): {reason}",
            target_now.daemon_version
        ));
    }

    // Store any initial secrets strictly in local Vault (NEVER in SQLite or portable/)
    if !req.secrets.is_empty() {
        save_extension_secrets(&state, &pkg.id, &req.secrets)
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    }

    // For MCP servers, automatically attempt live `tools/list` discovery on install!
    if matches!(pkg.runtime, ExtensionRuntime::McpStdio | ExtensionRuntime::McpHttp)
        && pkg.actions.is_empty()
    {
        let secrets = load_extension_secrets(&state, &pkg.id);
        let disc = match pkg.runtime {
            ExtensionRuntime::McpStdio => {
                mcp_stdio_call(&pkg.endpoint, &pkg.args, &secrets, "tools/list", json!({})).await
            }
            ExtensionRuntime::McpHttp => {
                mcp_http_call(
                    &pkg.endpoint,
                    &secrets,
                    &pkg.required_domains,
                    "tools/list",
                    json!({}),
                )
                .await
            }
            _ => Err("unreachable".into()),
        };
        match disc {
            Ok(list_val) => {
                pkg.actions = parse_mcp_discovered_actions(&pkg.id, &list_val);
                pkg.health = HealthState::Healthy;
                pkg.health_detail = Some(format!("Discovered {} MCP tool(s)", pkg.actions.len()));
            }
            Err(e) => {
                pkg.health = HealthState::Warning;
                pkg.health_detail = Some(format!("Installed (discovery pending: {e})"));
            }
        }
    }

    let (saved, seq) = state
        .store
        .upsert_extension(pkg)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    sync_extension_to_tools_and_policy(&state, &saved)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    Ok(Json(json!({
        "ok": true,
        "extension": hydrate_secret_flags(&state, saved),
        "seq": seq,
    })))
}

/// `PATCH /api/v1/extensions/{id}` — Toggle enable, update permissions/scope, target Infra,
/// config values, and/or Vault secrets.
pub async fn api_update_extension(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<UpdateExtensionRequest>,
) -> ApiResult<Value> {
    let mut ext = state
        .store
        .get_extension(&id)
        .map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;

    if let Some(name) = req.name {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            ext.name = trimmed.to_string();
        }
    }
    if let Some(desc) = req.description {
        ext.description = desc;
    }
    if let Some(en) = req.enabled {
        ext.enabled = en;
    }
    if let Some(pm) = req.permission_mode {
        ext.permission_mode = pm;
    }
    if let Some(sc) = req.scope {
        ext.scope = sc;
    }
    if let Some(pids) = req.project_ids {
        ext.project_ids = pids;
    }
    if let Some(infra) = req.target_infra_id {
        let trimmed = infra.trim();
        ext.target_infra_id = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
    }
    if let Some(core_deps) = req.extends_core {
        ext.extends_core = core_deps;
    }
    if let Some(ep) = req.endpoint {
        ext.endpoint = ep;
    }
    if let Some(args) = req.args {
        ext.args = args;
    }
    if let Some(cfg) = req.config_values {
        for (k, v) in cfg {
            ext.config_values.insert(k, v);
        }
    }
    if let Some(actions) = req.actions {
        ext.actions = actions;
    }
    if let Some(compat) = req.compatibility {
        ext.compatibility = compat;
    }
    if let Some(ref secrets) = req.secrets {
        save_extension_secrets(&state, &ext.id, secrets)
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    }

    // Enforce compatibility gate if caller is trying to enable an incompatible extension
    let catalog_now = core_catalog_definitions();
    let core_status_map: std::collections::HashMap<String, bool> = state
        .store
        .list_extensions()
        .unwrap_or_default()
        .into_iter()
        .filter(|e| e.kind == ExtensionKind::Core && e.id != ext.id)
        .map(|e| (e.id, e.enabled))
        .collect();
    let compat_report = crate::compat::evaluate_extension_compatibility(
        &ext,
        &crate::compat::DaemonCompatProfile::current(),
        &catalog_now,
        &core_status_map,
        None,
    );
    if ext.enabled && !compat_report.compatible {
        let detail = compat_report.reasons.join("; ");
        let hint = if let Some(ref ver) = compat_report.auto_upgrade_version {
            format!(" Update to compatible v{ver} first.")
        } else {
            String::new()
        };
        return Err(api_err(
            StatusCode::CONFLICT,
            format!(
                "Cannot enable '{}' because it is incompatible with daemon v{}: {detail}.{hint}",
                ext.name, compat_report.target_daemon_version
            ),
        ));
    }
    if compat_report.compatible {
        ext.auto_disabled_reason = None;
    }

    let (saved, seq) = state
        .store
        .upsert_extension(ext)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    sync_extension_to_tools_and_policy(&state, &saved)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    Ok(Json(json!({
        "ok": true,
        "extension": hydrate_secret_flags(&state, saved),
        "seq": seq,
    })))
}

/// `DELETE /api/v1/extensions/{id}` — Uninstall an extension, remove its synced tools & rules,
/// and delete its local Vault secrets.
pub async fn api_delete_extension(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Value> {
    let seq = state
        .store
        .delete_extension(&id)
        .map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;
    cleanup_extension_tools_and_policy(&state, &id);
    delete_extension_secrets(&state, &id);
    Ok(Json(json!({
        "ok": true,
        "deleted_id": id,
        "seq": seq,
    })))
}

/// `POST /api/v1/extensions/{id}/discover` — Probe health and (for MCP extensions) refresh
/// available actions via live `tools/list`.
pub async fn api_discover_extension(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Value> {
    let mut ext = state
        .store
        .get_extension(&id)
        .map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;
    let secrets = load_extension_secrets(&state, &ext.id);

    match ext.runtime {
        ExtensionRuntime::McpStdio => {
            match mcp_stdio_call(&ext.endpoint, &ext.args, &secrets, "tools/list", json!({})).await
            {
                Ok(list_val) => {
                    ext.actions = parse_mcp_discovered_actions(&ext.id, &list_val);
                    ext.health = HealthState::Healthy;
                    ext.health_detail =
                        Some(format!("Healthy • {} MCP tool(s) discovered", ext.actions.len()));
                }
                Err(e) => {
                    ext.health = HealthState::Critical;
                    ext.health_detail = Some(e);
                }
            }
        }
        ExtensionRuntime::McpHttp => {
            match mcp_http_call(
                &ext.endpoint,
                &secrets,
                &ext.required_domains,
                "tools/list",
                json!({}),
            )
            .await
            {
                Ok(list_val) => {
                    ext.actions = parse_mcp_discovered_actions(&ext.id, &list_val);
                    ext.health = HealthState::Healthy;
                    ext.health_detail =
                        Some(format!("Healthy • {} MCP tool(s) discovered", ext.actions.len()));
                }
                Err(e) => {
                    ext.health = HealthState::Critical;
                    ext.health_detail = Some(e);
                }
            }
        }
        ExtensionRuntime::Http => {
            let url = format!("{}/health", ext.endpoint.trim().trim_end_matches('/'));
            match validate_outbound_http_url(&url, &ext.required_domains) {
                Err(e) => {
                    ext.health = HealthState::Critical;
                    ext.health_detail = Some(format!("Blocked URL: {e}"));
                }
                Ok(parsed_url) => {
                    let client = reqwest::Client::builder()
                        .timeout(Duration::from_secs(6))
                        .redirect(reqwest::redirect::Policy::none())
                        .build()
                        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                    match client.get(parsed_url).send().await {
                        Ok(r) if r.status().is_success() => {
                            ext.health = HealthState::Healthy;
                            ext.health_detail = Some(format!("HTTP {} OK", r.status().as_u16()));
                        }
                        Ok(r) => {
                            ext.health = HealthState::Warning;
                            ext.health_detail = Some(format!("Health endpoint returned HTTP {}", r.status()));
                        }
                        Err(e) => {
                            ext.health = HealthState::Warning;
                            ext.health_detail = Some(format!("Endpoint probe failed: {e}"));
                        }
                    }
                }
            }
        }
        ExtensionRuntime::Script => {
            let exists = std::path::Path::new(ext.endpoint.trim()).exists()
                || which_exists(ext.endpoint.trim());
            ext.health = if exists {
                HealthState::Healthy
            } else {
                HealthState::Warning
            };
            ext.health_detail = Some(if exists {
                format!("Executable '{}' found", ext.endpoint.trim())
            } else {
                format!("Command '{}' not found in PATH or filesystem", ext.endpoint.trim())
            });
        }
        ExtensionRuntime::Builtin => {
            ext.health = HealthState::Healthy;
            ext.health_detail = Some(format!("Built-in Core Extension ({} actions)", ext.actions.len()));
        }
    }

    let (saved, seq) = state
        .store
        .upsert_extension(ext)
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let _ = sync_extension_to_tools_and_policy(&state, &saved);

    Ok(Json(json!({
        "ok": saved.health == HealthState::Healthy,
        "extension": hydrate_secret_flags(&state, saved),
        "seq": seq,
    })))
}

fn which_exists(cmd: &str) -> bool {
    if cmd.is_empty() {
        return false;
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if dir.join(cmd).exists() {
                return true;
            }
        }
    }
    false
}

/// `POST /api/v1/extensions/{id}/test` — Live operator Test Run for any Extension action!
pub async fn api_test_extension_action(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<TestExtensionActionRequest>,
) -> ApiResult<Value> {
    let ext = state
        .store
        .get_extension(&id)
        .map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;

    let invoke_req = ToolInvokeRequest {
        tool_name: req.action_name.clone(),
        requester_entity_id: None,
        project_id: req.project_id.clone(),
        args: if req.args.is_null() { json!({}) } else { req.args },
        metadata: BTreeMap::from([("source".into(), "operator_test".into())]),
    };

    if !req.direct_operator_test {
        let resp = state
            .tools
            .invoke(invoke_req)
            .await
            .map_err(|e| api_err(StatusCode::FORBIDDEN, e.to_string()))?;
        return Ok(Json(json!({
            "ok": resp.ok,
            "result": resp.result,
            "awaiting_review": resp.awaiting_review,
            "approval_id": resp.approval_id,
        })));
    }

    let result = execute_extension_action(&state, &ext, &invoke_req)
        .await
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;

    Ok(Json(json!({
        "ok": true,
        "action": req.action_name,
        "result": result,
    })))
}

/// Upgrade a single installed extension from the latest Core Catalog definition or its `source_url`
/// manifest, preserving user settings (`enabled`, `permission_mode`, `scope`, `config_values`, Vault secrets).
async fn upgrade_extension_inner(
    state: &AppState,
    mut ext: ExtensionPackage,
) -> Result<(ExtensionPackage, bool, String), (StatusCode, Json<Value>)> {
    let previous_version = ext.version.clone();

    if let Some(item) = core_catalog_definitions().into_iter().find(|c| c.id == ext.id) {
        let newer = semver_is_newer(&item.version, &ext.version);
        ext.name = item.name;
        ext.version = item.version;
        ext.description = item.description;
        ext.extends_core = item.extends_core;
        ext.actions = item.actions;
        ext.config_schema = item.config_schema.clone();
        ext.secret_fields = item.secret_fields;
        ext.compatibility = item.compatibility;
        ext.tags = item.tags;
        // Backfill any newly added config_schema defaults without clobbering user values.
        for field in &item.config_schema {
            if !ext.config_values.contains_key(&field.key) {
                if let Some(dv) = &field.default_value {
                    ext.config_values.insert(field.key.clone(), dv.clone());
                }
            }
        }
        // Migrate legacy `core.stt` backend="mock" cleanly to `whisper_cli`.
        if ext.id == "core.stt"
            && ext
                .config_values
                .get("backend")
                .and_then(|v| v.as_str())
                == Some("mock")
        {
            ext.config_values
                .insert("backend".into(), json!("whisper_cli"));
        }
        let target_now = crate::compat::DaemonCompatProfile::current();
        let (compat_ok, compat_reasons, _) =
            crate::compat::evaluate_requirements(&ext.compatibility, &target_now);
        if compat_ok {
            if ext.auto_disabled_reason.is_some() {
                ext.enabled = true;
            }
            ext.auto_disabled_reason = None;
            ext.health = HealthState::Healthy;
            ext.health_detail = Some(format!("Updated to v{}", ext.version));
        } else {
            let reason = compat_reasons.join("; ");
            ext.enabled = false;
            ext.auto_disabled_reason = Some(reason.clone());
            ext.health = HealthState::Warning;
            ext.health_detail = Some(format!("Auto-disabled (incompatible): {reason}"));
        }
        ext.updated_at = Utc::now();
        let (saved, _) = state
            .store
            .upsert_extension(ext)
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let _ = sync_extension_to_tools_and_policy(state, &saved);
        let hydrated = hydrate_secret_flags(state, saved);
        return Ok((hydrated, newer, previous_version));
    }

    if let Some(url) = ext.source_url.clone().filter(|u| !u.trim().is_empty()) {
        let parsed_source_url = validate_outbound_http_url(&url, &[])
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, format!("invalid source_url: {e}")))?;
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(12))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let resp = client
            .get(parsed_source_url)
            .send()
            .await
            .map_err(|e| api_err(StatusCode::BAD_GATEWAY, format!("fetch manifest failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(api_err(
                StatusCode::BAD_GATEWAY,
                format!("manifest returned HTTP {}", resp.status()),
            ));
        }
        let remote: ExtensionPackage = resp
            .json()
            .await
            .map_err(|e| api_err(StatusCode::BAD_REQUEST, format!("invalid manifest JSON: {e}")))?;
        let newer = semver_is_newer(&remote.version, &ext.version);
        ext.name = remote.name;
        ext.version = remote.version;
        ext.description = remote.description;
        ext.actions = remote.actions;
        ext.config_schema = remote.config_schema.clone();
        ext.secret_fields = remote.secret_fields;
        ext.required_domains = remote.required_domains;
        ext.compatibility = remote.compatibility;
        ext.tags = remote.tags;
        for field in &remote.config_schema {
            if !ext.config_values.contains_key(&field.key) {
                if let Some(dv) = &field.default_value {
                    ext.config_values.insert(field.key.clone(), dv.clone());
                }
            }
        }
        let target_now = crate::compat::DaemonCompatProfile::current();
        let catalog_now = core_catalog_definitions();
        let eff = crate::compat::effective_extension_compatibility(&ext, &catalog_now);
        ext.compatibility = eff.clone();
        let (compat_ok, compat_reasons, _) =
            crate::compat::evaluate_requirements(&eff, &target_now);
        if compat_ok {
            if ext.auto_disabled_reason.is_some() {
                ext.enabled = true;
            }
            ext.auto_disabled_reason = None;
            ext.health = HealthState::Healthy;
            ext.health_detail = Some(format!("Updated to v{}", ext.version));
        } else {
            let reason = compat_reasons.join("; ");
            ext.enabled = false;
            ext.auto_disabled_reason = Some(reason.clone());
            ext.health = HealthState::Warning;
            ext.health_detail = Some(format!("Auto-disabled (incompatible): {reason}"));
        }
        ext.updated_at = Utc::now();
        let (saved, _) = state
            .store
            .upsert_extension(ext)
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let _ = sync_extension_to_tools_and_policy(state, &saved);
        let hydrated = hydrate_secret_flags(state, saved);
        return Ok((hydrated, newer, previous_version));
    }

    Ok((hydrate_secret_flags(state, ext), false, previous_version))
}

/// `POST /api/v1/extensions/{id}/upgrade` — Upgrade one extension to its latest catalog/manifest version.
pub async fn api_upgrade_extension(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Value> {
    let ext = state
        .store
        .get_extension(&id)
        .map_err(|e| api_err(StatusCode::NOT_FOUND, e.to_string()))?;
    let (upgraded, changed, previous_version) = upgrade_extension_inner(&state, ext).await?;
    Ok(Json(json!({
        "ok": true,
        "upgraded": changed,
        "previous_version": previous_version,
        "version": upgraded.version,
        "extension": upgraded,
    })))
}

/// `POST /api/v1/extensions/upgrade-all` — Upgrade all outdated installed extensions in one shot.
pub async fn api_upgrade_all_extensions(State(state): State<AppState>) -> ApiResult<Value> {
    let installed = state
        .store
        .list_extensions()
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut upgraded_list: Vec<Value> = Vec::new();
    let mut errors: Vec<Value> = Vec::new();

    for raw in installed {
        let hydrated = hydrate_secret_flags(&state, raw.clone());
        if !hydrated.update_available && hydrated.source_url.is_none() {
            continue;
        }
        match upgrade_extension_inner(&state, raw).await {
            Ok((ext, changed, prev)) if changed => {
                upgraded_list.push(json!({
                    "id": ext.id,
                    "name": ext.name,
                    "from": prev,
                    "to": ext.version,
                }));
            }
            Ok(_) => {}
            Err((_, Json(err_body))) => {
                errors.push(json!({
                    "id": hydrated.id,
                    "error": err_body.get("error").cloned().unwrap_or(Value::Null),
                }));
            }
        }
    }

    Ok(Json(json!({
        "ok": true,
        "upgraded_count": upgraded_list.len(),
        "upgraded": upgraded_list,
        "errors": errors,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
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
}
