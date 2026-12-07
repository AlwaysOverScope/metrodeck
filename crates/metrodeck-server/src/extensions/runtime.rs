//! Extension execution engine, MCP stdio/HTTP JSON-RPC clients, and tool/policy synchronization.

use std::collections::BTreeMap;
use std::net::UdpSocket;
use std::time::Duration;

use chrono::Utc;
use metrodeck_protocol::{
    AiProviderKind, CreateRemoteRepoRequest, DeclaredToolPermissions, ExtensionActionSpec,
    ExtensionPackage, ExtensionPermissionMode, ExtensionRuntime, ExtensionScope, PermissionRule,
    PolicyEffect, ToolDefinition, ToolInvokeRequest, ToolTransport,
};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use uuid::Uuid;

use super::agent_rules::execute_agent_rules_action;
use super::browser::execute_browser_action;
use super::{load_extension_secrets, validate_outbound_http_url, MAX_STT_AUDIO_BYTES};
use crate::state::AppState;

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

fn apply_scrubbed_extension_env(cmd: &mut Command) {
    cmd.env_clear();
    const SAFE_VARS: &[&str] = &[
        "PATH",
        "HOME",
        "TMPDIR",
        "USER",
        "LANG",
        "LC_ALL",
        #[cfg(windows)]
        "SYSTEMROOT",
        #[cfg(windows)]
        "COMSPEC",
        #[cfg(windows)]
        "PATHEXT",
    ];
    for key in SAFE_VARS {
        if let Ok(val) = std::env::var(key) {
            cmd.env(key, val);
        }
    }
    if std::env::var_os("PATH").is_none() {
        cmd.env("PATH", "/usr/local/bin:/usr/bin:/bin");
    }
}

pub(super) async fn mcp_stdio_call(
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
    apply_scrubbed_extension_env(&mut cmd);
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

const MAX_EXTENSION_HTTP_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

pub(super) async fn mcp_http_call(
    endpoint: &str,
    secrets: &BTreeMap<String, String>,
    required_domains: &[String],
    method: &str,
    params: Value,
) -> Result<Value, String> {
    let parsed_url = validate_outbound_http_url(endpoint, required_domains)?;
    let client = crate::net_security::build_lan_http_client(Duration::from_secs(12), false)?;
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
    let bytes = crate::net_security::read_bounded_response_bytes(
        resp,
        MAX_EXTENSION_HTTP_RESPONSE_BYTES,
    )
    .await?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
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

pub(super) fn parse_mcp_discovered_actions(ext_id: &str, list_result: &Value) -> Vec<ExtensionActionSpec> {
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
            let client =
                crate::net_security::build_lan_http_client(Duration::from_secs(20), false)?;
            let url = format!(
                "{}/infra/v1/extensions/{}/invoke",
                infra.endpoint.trim_end_matches('/'),
                ext.id
            );
            let parsed_infra_url = validate_outbound_http_url(&url, &[])?;
            let mut builder = client.post(parsed_infra_url).json(&json!({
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
                    let bytes = crate::net_security::read_bounded_response_bytes(
                        resp,
                        MAX_EXTENSION_HTTP_RESPONSE_BYTES,
                    )
                    .await
                    .unwrap_or_default();
                    let body = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
                    return Ok(json!({
                        "routed_infra": infra.name,
                        "result": body,
                    }));
                }
                Ok(resp) if resp.status() != reqwest::StatusCode::NOT_FOUND => {
                    let st = resp.status();
                    let bytes = crate::net_security::read_bounded_response_bytes(resp, 64 * 1024)
                        .await
                        .unwrap_or_default();
                    let body = String::from_utf8_lossy(&bytes);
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
            apply_scrubbed_extension_env(&mut cmd);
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
            let client =
                crate::net_security::build_lan_http_client(Duration::from_secs(20), false)?;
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
            let bytes = crate::net_security::read_bounded_response_bytes(
                resp,
                MAX_EXTENSION_HTTP_RESPONSE_BYTES,
            )
            .await?;
            let text = String::from_utf8_lossy(&bytes).into_owned();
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
                let http =
                    crate::net_security::build_lan_http_client(Duration::from_secs(10), false)?;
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
                    let client = crate::net_security::build_lan_http_client(
                        std::time::Duration::from_secs(45),
                        false,
                    )?;
                    let mut http_req = client.post(parsed_stt_url).multipart(form);
                    if let Some(key) = secrets.get("STT_API_KEY").filter(|k| !k.trim().is_empty()) {
                        http_req = http_req.bearer_auth(key.trim());
                    }
                    let resp = http_req
                        .send()
                        .await
                        .map_err(|e| format!("STT request to {url} failed: {e}"))?;
                    let status = resp.status();
                    let body_bytes = crate::net_security::read_bounded_response_bytes(
                        resp,
                        MAX_EXTENSION_HTTP_RESPONSE_BYTES,
                    )
                    .await?;
                    let body = String::from_utf8_lossy(&body_bytes).into_owned();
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
        "rules.get_effective"
        | "rules.list_resources"
        | "rules.read_resource"
        | "rules.search_kb" => execute_agent_rules_action(
            state,
            ext,
            req.tool_name.as_str(),
            &req.args,
            req.project_id.as_deref(),
        ),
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

