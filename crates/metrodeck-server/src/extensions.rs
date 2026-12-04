//! Auto-Entity Extensions v2 Manager, Core Catalog, Vault Secrets, MCP Discovery,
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
    AiProviderKind, CreateRemoteRepoRequest, DeclaredToolPermissions, ExtensionActionSpec,
    ExtensionCatalogItem, ExtensionConfigField, ExtensionKind, ExtensionPackage,
    ExtensionPermissionMode, ExtensionRuntime, ExtensionScope, ExtensionSecretField, HealthState,
    InstallExtensionRequest, PermissionRule, PolicyEffect, ReviewWorkflowSpec,
    TestExtensionActionRequest, ToolDefinition, ToolInvokeRequest, ToolTransport,
    UpdateExtensionRequest,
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

fn extension_secrets_path(state: &AppState, ext_id: &str) -> PathBuf {
    let safe = ext_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect::<String>();
    vault_root_dir(state)
        .join("extensions")
        .join(safe)
        .join("secrets.json")
}

pub fn load_extension_secrets(state: &AppState, ext_id: &str) -> BTreeMap<String, String> {
    let path = extension_secrets_path(state, ext_id);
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
    let path = extension_secrets_path(state, ext_id);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create extension vault dir failed: {e}"))?;
    }
    let body = serde_json::to_string_pretty(&current)
        .map_err(|e| format!("serialize extension secrets failed: {e}"))?;
    std::fs::write(&path, body).map_err(|e| format!("write extension vault secrets failed: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

pub fn delete_extension_secrets(state: &AppState, ext_id: &str) {
    let path = extension_secrets_path(state, ext_id);
    if let Some(parent) = path.parent() {
        let _ = std::fs::remove_dir_all(parent);
    }
}

/// Annotate an `ExtensionPackage` with live `is_set` flags from local Vault (never exposing values).
pub fn hydrate_secret_flags(state: &AppState, mut ext: ExtensionPackage) -> ExtensionPackage {
    let secrets = load_extension_secrets(state, &ext.id);
    for field in &mut ext.secret_fields {
        field.is_set = secrets
            .get(&field.key)
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false);
    }
    ext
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
            tags: vec!["core".into(), "git".into(), "github".into()],
            installed: false,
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
            tags: vec!["core".into(), "git".into(), "gitlab".into()],
            installed: false,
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
            tags: vec!["core".into(), "git".into()],
            installed: false,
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
            tags: vec!["core".into(), "finance".into(), "2-phase".into()],
            installed: false,
        },
        ExtensionCatalogItem {
            id: "core.stt".into(),
            name: "Voice Speech-to-Text (STT)".into(),
            version: "1.0.0".into(),
            description: "Transcribe mobile & desktop voice prompts via local Whisper CLI or an OpenAI-compatible transcription server.".into(),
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
                    description: "Choose mock (instant test), local whisper-cli, or OpenAI-compatible server.".into(),
                    default_value: Some(json!("mock")),
                    options: vec!["mock".into(), "whisper_cli".into(), "openai_compat".into()],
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
            tags: vec!["core".into(), "voice".into(), "mobile".into()],
            installed: false,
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
            tags: vec!["core".into(), "infra".into(), "homelab".into()],
            installed: false,
        },
    ]
}

/// Seed baseline Core Extensions (`core.git`, `core.github`, `core.gitlab`) on fresh startup
/// so users immediately see first-party core extensions ready to compose against.
pub fn ensure_default_core_extensions(state: &AppState) {
    let existing = state.store.list_extensions().unwrap_or_default();
    if !existing.is_empty() {
        return;
    }
    let defaults = ["core.git", "core.github", "core.gitlab"];
    for item in core_catalog_definitions() {
        if defaults.contains(&item.id.as_str()) {
            let pkg = catalog_item_to_package(item);
            if let Ok((saved, _)) = state.store.upsert_extension(pkg) {
                let _ = sync_extension_to_tools_and_policy(state, &saved);
            }
        }
    }
}

fn catalog_item_to_package(item: ExtensionCatalogItem) -> ExtensionPackage {
    let mut config_values = BTreeMap::new();
    for f in &item.config_schema {
        if let Some(dv) = &f.default_value {
            config_values.insert(f.key.clone(), dv.clone());
        }
    }
    let now = Utc::now();
    ExtensionPackage {
        id: item.id,
        name: item.name,
        version: item.version,
        description: item.description,
        kind: item.kind,
        runtime: item.runtime,
        extends_core: item.extends_core,
        source_url: None,
        endpoint: String::new(),
        args: Vec::new(),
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
            "clientInfo": { "name": "auto-entity", "version": env!("CARGO_PKG_VERSION") }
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
    method: &str,
    params: Value,
) -> Result<Value, String> {
    if endpoint.trim().is_empty() {
        return Err("MCP HTTP endpoint URL is empty".into());
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|e| e.to_string())?;
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params
    });
    let mut req = client
        .post(endpoint.trim())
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
                .env("AUTO_ENTITY_EXTENSION_ID", &ext.id)
                .env("AUTO_ENTITY_TOOL", &req.tool_name)
                .env("AUTO_ENTITY_API_URL", format!("http://{}", state.config.bind_addr))
                .env("AUTO_ENTITY_CORE_EXTS", ext.extends_core.join(","))
                .env(
                    "AUTO_ENTITY_CORE_CONTEXT",
                    serde_json::to_string(&core_context).unwrap_or_else(|_| "{}".into()),
                )
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());

            // Inject ONLY this extension's host-side Vault secrets into the child process env.
            for (k, v) in &secrets {
                cmd.env(k, v);
                cmd.env(format!("AUTO_ENTITY_SECRET_{k}"), v);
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

            let output = tokio::time::timeout(Duration::from_secs(20), child.wait_with_output())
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
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .build()
                .map_err(|e| e.to_string())?;
            let mut builder = client.post(&url).json(&json!({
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
                let http = reqwest::Client::builder()
                    .timeout(Duration::from_secs(10))
                    .build()
                    .map_err(|e| e.to_string())?;
                let mut b = http.post(url).json(&req.args);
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
            let backend = ext
                .config_values
                .get("backend")
                .and_then(|v| v.as_str())
                .unwrap_or("mock");
            let text_hint = req
                .args
                .get("text_hint")
                .or_else(|| req.args.get("text"))
                .and_then(|v| v.as_str())
                .unwrap_or("Voice transcription ready.");
            Ok(json!({
                "backend": backend,
                "text": text_hint,
                "has_api_key": secrets.contains_key("STT_API_KEY"),
                "transcribed_at": Utc::now().to_rfc3339(),
            }))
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
        other => Ok(json!({
            "extension_id": ext.id,
            "action": other,
            "args": req.args,
            "handled_by": "core_extension",
            "timestamp": Utc::now().to_rfc3339(),
        })),
    }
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
    let installed_ids: std::collections::HashSet<String> =
        installed_raw.iter().map(|e| e.id.clone()).collect();
    let installed: Vec<ExtensionPackage> = installed_raw
        .into_iter()
        .map(|e| hydrate_secret_flags(&state, e))
        .collect();
    let catalog: Vec<ExtensionCatalogItem> = core_catalog_definitions()
        .into_iter()
        .map(|mut item| {
            item.installed = installed_ids.contains(&item.id);
            item
        })
        .collect();
    Ok(Json(json!({
        "ok": true,
        "installed": installed,
        "catalog": catalog,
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
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(12))
            .build()
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let resp = client
            .get(url.trim())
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
        fetched.kind = ExtensionKind::Custom;
        fetched.source_url = Some(url.trim().to_string());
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
        let runtime = req.runtime.unwrap_or(ExtensionRuntime::Script);
        let now = Utc::now();
        ExtensionPackage {
            id,
            name,
            version: req.version.unwrap_or_else(|| "0.1.0".into()),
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
                mcp_http_call(&pkg.endpoint, &secrets, "tools/list", json!({})).await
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
    if let Some(ref secrets) = req.secrets {
        save_extension_secrets(&state, &ext.id, secrets)
            .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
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
            match mcp_http_call(&ext.endpoint, &secrets, "tools/list", json!({})).await {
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
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(6))
                .build()
                .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            match client.get(&url).send().await {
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
            description: "Custom script building on GitHub Core".into(),
            kind: ExtensionKind::Custom,
            runtime: ExtensionRuntime::Script,
            extends_core: vec!["core.github".into()],
            source_url: None,
            endpoint: "sh".into(),
            args: vec![
                "-c".into(),
                r#"printf '{"ok":true,"result":{"got_secret":"%s","extends":"%s"}}' "$DEMO_API_KEY" "$AUTO_ENTITY_CORE_EXTS""#.into(),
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
}
