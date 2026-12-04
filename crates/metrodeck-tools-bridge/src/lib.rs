//! Bridge between `auto-entity`, external tool repositories (`auto-entity-tools`),
//! custom user-defined tools (e.g., invoicing, STT wrappers), and `lock-ai`'s Plugin SPI.
//!
//! Key capabilities:
//! - Least-permissible registration: tools declare required `lock-ai` permissions, but
//!   explicit operator opt-in or policy rules are required before invocation.
//! - 2-Phase Human Review Workflows: e.g. agent runs `invoice.create_draft` -> tool returns
//!   a draft & preview -> `ToolsBridge` automatically creates a durable `ApprovalItem` and
//!   enqueues an Android push notification -> user reviews on phone & approves -> host runs
//!   `invoice.send` with host-side credentials (never exposed to the sandbox).
//! - Multi-transport dispatch: `http`, `exec`, `unix` (via curl/local bridge), and `builtin`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use metrodeck_policy::{EvalContext, PolicyProver};
use metrodeck_protocol::{
    ApprovalContinuation, ApprovalItem, ApprovalKind, ApprovalStatus, LockAiPluginKind,
    LockAiPluginManifest, LockAiPluginToolDef, NotificationRecord, PolicyEffect, ToolDefinition,
    ToolInvokeRequest, ToolInvokeResponse, ToolTransport,
};
use metrodeck_store::Store;
use async_trait::async_trait;
use chrono::Utc;
use serde_json::{json, Value};
use thiserror::Error;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum ToolBridgeError {
    #[error("store error: {0}")]
    Store(#[from] metrodeck_store::StoreError),
    #[error("policy denied: {0}")]
    PolicyDenied(String),
    #[error("transport error: {0}")]
    Transport(String),
}

/// Optional host-provided async executor for built-in tools (e.g. `git.status`, `git.fetch`, `git.pull`, `git.push`).
#[async_trait]
pub trait BuiltinToolDelegate: Send + Sync {
    async fn execute(
        &self,
        tool: &ToolDefinition,
        req: &ToolInvokeRequest,
    ) -> Option<Result<Value, ToolBridgeError>>;
}

#[derive(Clone)]
pub struct ToolsBridge {
    store: Store,
    http: reqwest::Client,
    push_webhook_url: Option<String>,
    builtin_delegate: Option<Arc<dyn BuiltinToolDelegate>>,
}

impl ToolsBridge {
    pub fn new(store: Store, push_webhook_url: Option<String>) -> Self {
        Self {
            store,
            http: reqwest::Client::new(),
            push_webhook_url,
            builtin_delegate: None,
        }
    }

    pub fn with_builtin_delegate(mut self, delegate: Arc<dyn BuiltinToolDelegate>) -> Self {
        self.builtin_delegate = Some(delegate);
        self
    }

    /// Register or update an external/custom tool definition.
    ///
    /// If the tool declares required permissions with `requires_operator_opt_in = true`
    /// and is not yet enabled, `auto-entity` automatically creates an operator approval card
    /// so the user can inspect and opt-in from their phone or desktop dashboard.
    pub fn register_tool(&self, mut tool: ToolDefinition) -> Result<ToolDefinition, ToolBridgeError> {
        if tool.timeout_ms == 0 {
            tool.timeout_ms = 15_000;
        }
        let needs_opt_in = tool.declared_permissions.requires_operator_opt_in && !tool.enabled;
        let (saved, _seq) = self.store.upsert_tool(tool)?;

        if needs_opt_in {
            let now = Utc::now();
            let approval = ApprovalItem {
                id: format!("apr_{}", Uuid::now_v7().simple()),
                kind: ApprovalKind::ToolPermissionGrant,
                title: format!("Enable tool '{}'?", saved.name),
                summary: format!(
                    "Provider '{}' wants to register '{}' with capabilities {:?} and domains {:?}",
                    saved.provider_id,
                    saved.name,
                    saved.declared_permissions.lockai_capabilities,
                    saved.declared_permissions.required_domains
                ),
                status: ApprovalStatus::Pending,
                requester_entity_id: None,
                project_id: None,
                target: Some(saved.name.clone()),
                preview: serde_json::to_value(&saved.declared_permissions).unwrap_or(Value::Null),
                on_approve_action: Some(ApprovalContinuation::GrantPermission {
                    subject: "*".into(),
                    capability: saved.name.clone(),
                    ttl_seconds: None,
                }),
                decision_note: None,
                decided_by: None,
                execution_result: None,
                created_at: now,
                updated_at: now,
                expires_at: None,
            };
            let _ = self.store.create_approval(approval);
        }

        Ok(saved)
    }

    /// Build a `lock-ai` `PluginManifest` exposing all enabled `expose_to_lockai` tools
    /// so `lock-ai` sandboxes can invoke them safely through `auto-entity`'s SPI endpoint.
    pub fn build_lockai_plugin_manifest(
        &self,
        auto_entity_spi_base_url: &str,
        auth_token: &str,
    ) -> Result<LockAiPluginManifest, ToolBridgeError> {
        let tools = self.store.list_tools()?;
        let exposed = tools
            .into_iter()
            .filter(|t| t.enabled && t.expose_to_lockai)
            .map(|t| LockAiPluginToolDef {
                name: t.name,
                category: if t.category.is_empty() {
                    "auto-entity".into()
                } else {
                    t.category
                },
                description: t.description,
                args_hint: t.args_hint,
                metadata: t.metadata,
            })
            .collect();

        Ok(LockAiPluginManifest {
            id: "auto-entity-core".into(),
            name: "auto-entity Core Tool & Approval Bridge".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            kind: LockAiPluginKind::Http,
            endpoint: auto_entity_spi_base_url.trim_end_matches('/').to_string(),
            args: Vec::new(),
            auth_token: auth_token.to_string(),
            handles_requests: vec!["permission".into(), "feature".into(), "tool".into()],
            tools: exposed,
            timeout_ms: 20_000,
            enabled: true,
        })
    }

    /// Policy-checked tool invocation (used by API, durable sync commands, and `lock-ai` SPI `/invoke`).
    pub async fn invoke(
        &self,
        req: ToolInvokeRequest,
    ) -> Result<ToolInvokeResponse, ToolBridgeError> {
        let tool = self.store.get_tool(&req.tool_name)?;
        let rules = self.store.list_permission_rules()?;

        let entity_kind = req
            .requester_entity_id
            .as_deref()
            .and_then(|id| self.store.get_entity(id).ok())
            .map(|e| e.kind.as_str().to_string());

        let eval_ctx = EvalContext {
            entity_id: req.requester_entity_id.as_deref(),
            entity_kind: entity_kind.as_deref(),
            role: req.metadata.get("role").map(|s| s.as_str()),
            project_id: req.project_id.as_deref(),
            capability: &tool.name,
        };

        let decision = PolicyProver::evaluate(&eval_ctx, &rules, Some(&tool), Utc::now());

        match decision.effect {
            PolicyEffect::Deny => Err(ToolBridgeError::PolicyDenied(decision.reason)),
            PolicyEffect::RequireApproval => {
                // Gate direct invocation behind a human-in-the-loop approval card on Android/Dashboard.
                let now = Utc::now();
                let approval_id = format!("apr_{}", Uuid::now_v7().simple());
                let approval = ApprovalItem {
                    id: approval_id.clone(),
                    kind: ApprovalKind::ToolActionReview,
                    title: format!("Approve tool '{}'", tool.name),
                    summary: format!(
                        "Approval required before executing '{}' ({})",
                        tool.name, decision.reason
                    ),
                    status: ApprovalStatus::Pending,
                    requester_entity_id: req.requester_entity_id.clone(),
                    project_id: req.project_id.clone(),
                    target: Some(tool.name.clone()),
                    preview: json!({
                        "tool": tool.name,
                        "provider_id": tool.provider_id,
                        "args": req.args,
                    }),
                    on_approve_action: Some(ApprovalContinuation::InvokeTool {
                        tool_name: tool.name.clone(),
                        args: req.args.clone(),
                    }),
                    decision_note: None,
                    decided_by: None,
                    execution_result: None,
                    created_at: now,
                    updated_at: now,
                    expires_at: None,
                };
                self.store.create_approval(approval)?;
                self.notify_phone(
                    &approval_id,
                    &format!("Approve {}", tool.name),
                    &format!("Review parameters and approve execution of {}", tool.name),
                    "high",
                    json!({ "tool": tool.name, "args": req.args }),
                )
                .await;

                Ok(ToolInvokeResponse {
                    ok: true,
                    result: Some(json!({
                        "status": "approval_required",
                        "approval_id": approval_id,
                    })),
                    error: None,
                    approval_id: Some(approval_id),
                    awaiting_review: true,
                })
            }
            PolicyEffect::Allow => {
                let raw_result = self.execute_unchecked(&tool, &req).await?;

                // If this tool has a 2-phase review workflow (e.g., `invoice.create_draft` -> phone review -> `invoice.send`),
                // automatically create the review card and ping the operator's Android phone!
                if let Some(wf) = &tool.review_workflow {
                    let now = Utc::now();
                    let approval_id = format!("apr_{}", Uuid::now_v7().simple());
                    let summary = raw_result
                        .get("summary")
                        .and_then(|v| v.as_str())
                        .map(String::from)
                        .unwrap_or_else(|| {
                            format!(
                                "'{}' produced a draft ready for review before running '{}'",
                                tool.name, wf.follow_up_tool
                            )
                        });
                    let follow_up_args = raw_result
                        .get("follow_up_args")
                        .cloned()
                        .unwrap_or_else(|| raw_result.clone());

                    let approval = ApprovalItem {
                        id: approval_id.clone(),
                        kind: ApprovalKind::ToolActionReview,
                        title: wf.review_title.clone(),
                        summary: summary.clone(),
                        status: ApprovalStatus::Pending,
                        requester_entity_id: req.requester_entity_id.clone(),
                        project_id: req.project_id.clone(),
                        target: Some(wf.follow_up_tool.clone()),
                        preview: raw_result.clone(),
                        on_approve_action: Some(ApprovalContinuation::InvokeTool {
                            tool_name: wf.follow_up_tool.clone(),
                            args: follow_up_args,
                        }),
                        decision_note: None,
                        decided_by: None,
                        execution_result: None,
                        created_at: now,
                        updated_at: now,
                        expires_at: None,
                    };
                    self.store.create_approval(approval)?;
                    self.notify_phone(
                        &approval_id,
                        &wf.review_title,
                        &summary,
                        &wf.notify_priority,
                        raw_result.clone(),
                    )
                    .await;

                    return Ok(ToolInvokeResponse {
                        ok: true,
                        result: Some(raw_result),
                        error: None,
                        approval_id: Some(approval_id),
                        awaiting_review: true,
                    });
                }

                Ok(ToolInvokeResponse {
                    ok: true,
                    result: Some(raw_result),
                    error: None,
                    approval_id: None,
                    awaiting_review: false,
                })
            }
        }
    }

    /// Execute a registered tool directly on the trusted host side (used AFTER an operator
    /// has explicitly approved an `ApprovalItem`, e.g., sending a reviewed invoice).
    pub async fn execute_approved_tool(
        &self,
        tool_name: &str,
        args: Value,
        decided_by: Option<String>,
    ) -> Result<Value, ToolBridgeError> {
        let tool = self.store.get_tool(tool_name)?;
        let mut metadata = BTreeMap::new();
        if let Some(who) = decided_by {
            metadata.insert("approved_by".into(), who);
        }
        let req = ToolInvokeRequest {
            tool_name: tool_name.to_string(),
            requester_entity_id: None,
            project_id: None,
            args,
            metadata,
        };
        let result = self.execute_unchecked(&tool, &req).await?;
        let _ = self.store.append_event(
            "tool.executed_approved",
            None,
            None,
            json!({
                "tool": tool_name,
                "result": result,
            }),
        );
        Ok(result)
    }

    async fn execute_unchecked(
        &self,
        tool: &ToolDefinition,
        req: &ToolInvokeRequest,
    ) -> Result<Value, ToolBridgeError> {
        let timeout = Duration::from_millis(tool.timeout_ms.max(1000));
        match tool.transport {
            ToolTransport::Builtin => {
                if let Some(delegate) = &self.builtin_delegate {
                    if let Some(res) = delegate.execute(tool, req).await {
                        return res;
                    }
                }
                execute_builtin_tool(tool, req)
            }
            ToolTransport::Http => {
                let url = format!("{}/invoke", tool.endpoint.trim_end_matches('/'));
                let mut builder = self.http.post(&url).timeout(timeout).json(&json!({
                    "tool": tool.name,
                    "requester_entity_id": req.requester_entity_id,
                    "project_id": req.project_id,
                    "args": req.args,
                    "metadata": req.metadata,
                }));
                if let Some(tok) = &tool.auth_token {
                    if !tok.is_empty() {
                        builder = builder.bearer_auth(tok);
                    }
                }
                let resp = builder
                    .send()
                    .await
                    .map_err(|e| ToolBridgeError::Transport(format!("http invoke {url}: {e}")))?;
                let status = resp.status();
                let body: Value = resp
                    .json()
                    .await
                    .map_err(|e| ToolBridgeError::Transport(format!("decode json: {e}")))?;
                if !status.is_success() {
                    return Err(ToolBridgeError::Transport(format!(
                        "tool '{}' returned HTTP {status}: {body}",
                        tool.name
                    )));
                }
                Ok(body.get("result").cloned().unwrap_or(body))
            }
            ToolTransport::Exec => {
                let mut cmd = Command::new(&tool.endpoint);
                cmd.args(&tool.args)
                    .env("AUTO_ENTITY_TOOL", &tool.name)
                    .env("AUTO_ENTITY_PROVIDER", &tool.provider_id)
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped());

                let mut child = cmd.spawn().map_err(|e| {
                    ToolBridgeError::Transport(format!("spawn '{}': {e}", tool.endpoint))
                })?;

                let payload = serde_json::to_vec(&json!({
                    "tool": tool.name,
                    "args": req.args,
                    "metadata": req.metadata,
                }))
                .map_err(|e| ToolBridgeError::Transport(e.to_string()))?;

                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(&payload).await;
                    let _ = stdin.shutdown().await;
                }

                let output = tokio::time::timeout(timeout, child.wait_with_output())
                    .await
                    .map_err(|_| ToolBridgeError::Transport("exec tool timed out".into()))?
                    .map_err(|e| ToolBridgeError::Transport(e.to_string()))?;

                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    return Err(ToolBridgeError::Transport(format!(
                        "exec tool '{}' exited {}: {}",
                        tool.name,
                        output.status,
                        stderr.trim()
                    )));
                }

                let parsed: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
                    json!({ "stdout": String::from_utf8_lossy(&output.stdout).trim() })
                });
                Ok(parsed.get("result").cloned().unwrap_or(parsed))
            }
            ToolTransport::Unix => Err(ToolBridgeError::Transport(
                "unix socket transport requires a local unix-to-http proxy or custom adapter".into(),
            )),
        }
    }

    /// Record a durable mobile notification (synced over `/api/v1/sync` and SSE) and
    /// optionally fire an external push gateway webhook (e.g., ntfy / Gotify / FCM bridge for Android).
    pub async fn notify_phone(
        &self,
        approval_id: &str,
        title: &str,
        body: &str,
        priority: &str,
        data: Value,
    ) {
        let mut delivered = false;
        if let Some(url) = &self.push_webhook_url {
            let res = self
                .http
                .post(url)
                .timeout(Duration::from_secs(5))
                .json(&json!({
                    "title": title,
                    "body": body,
                    "priority": priority,
                    "approval_id": approval_id,
                    "data": data,
                }))
                .send()
                .await;
            delivered = res.map(|r| r.status().is_success()).unwrap_or(false);
        }

        let notif = NotificationRecord {
            id: format!("ntf_{}", Uuid::now_v7().simple()),
            channel: if self.push_webhook_url.is_some() {
                "android_push".into()
            } else {
                "inbox".into()
            },
            title: title.to_string(),
            body: body.to_string(),
            priority: priority.to_string(),
            approval_id: Some(approval_id.to_string()),
            data,
            delivered,
            created_at: Utc::now(),
        };
        let _ = self.store.enqueue_notification(notif);
    }
}

/// Built-in reference handlers so custom workflows (like invoicing & STT placeholders)
/// work out of the box before connecting external `auto-entity-tools` microservices.
fn execute_builtin_tool(
    tool: &ToolDefinition,
    req: &ToolInvokeRequest,
) -> Result<Value, ToolBridgeError> {
    match tool.name.as_str() {
        "invoice.create_draft" => {
            let client = req
                .args
                .get("client")
                .and_then(|v| v.as_str())
                .unwrap_or("Unknown Client");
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
            let client = req
                .args
                .get("client")
                .and_then(|v| v.as_str())
                .unwrap_or("Unknown Client");
            Ok(json!({
                "draft_id": draft_id,
                "client": client,
                "status": "sent",
                "sent_at": Utc::now().to_rfc3339(),
                "approved_by": req.metadata.get("approved_by"),
            }))
        }
        _ => Ok(json!({
            "tool": tool.name,
            "echo_args": req.args,
            "handled_by": "builtin",
            "timestamp": Utc::now().to_rfc3339(),
        })),
    }
}
