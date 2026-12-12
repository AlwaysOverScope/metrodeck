//! Bridge between `metrodeck`, external tool repositories (`metrodeck-tools`),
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
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Component, Path};
use std::sync::Arc;
use std::time::Duration;

use metrodeck_policy::{glob_matches, EvalContext, PolicyProver};
use metrodeck_protocol::{
    ApprovalContinuation, ApprovalItem, ApprovalKind, ApprovalStatus, Entity, EntityKind,
    LockAiPluginKind, LockAiPluginManifest, LockAiPluginToolDef, NotificationRecord, PolicyEffect,
    ToolDefinition, ToolInvokeRequest, ToolInvokeResponse, ToolTransport,
};
use metrodeck_store::Store;
use async_trait::async_trait;
use chrono::Utc;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use serde_json::{json, Value};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use uuid::Uuid;

const MAX_TOOL_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MIN_TOOL_TIMEOUT_MS: u64 = 1_000;
const MAX_TOOL_TIMEOUT_MS: u64 = 300_000;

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
    http_loopback: reqwest::Client,
    push_webhook_url: Option<String>,
    builtin_delegate: Option<Arc<dyn BuiltinToolDelegate>>,
}

const SAFE_EXEC_ENV_VARS: &[&str] = &["PATH", "HOME", "TMPDIR", "USER", "LANG", "LC_ALL"];

fn is_blocked_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    ip.is_link_local()
        || ip == Ipv4Addr::new(100, 100, 100, 200)
        || octets[0] == 0
        || (octets[0] == 198 && (octets[1] & 0xfe) == 18)
        || ip.is_multicast()
        || ip.is_broadcast()
}

fn is_blocked_ipv6(ip: Ipv6Addr) -> bool {
    let segs = ip.segments();
    // fe80::/10 (link-local) and fec0::/10 (deprecated site-local)
    if (segs[0] & 0xffc0) == 0xfe80 || (segs[0] & 0xffc0) == 0xfec0 {
        return true;
    }
    if ip == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254) {
        return true;
    }
    if ip.is_unspecified() || ip.is_multicast() {
        return true;
    }
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_blocked_ipv4(v4);
    }
    // ::ffff:0:0:0/96 (RFC 2765 SIIT IPv4-translated IPv6)
    if segs[0..6] == [0, 0, 0, 0, 0xffff, 0] {
        return true;
    }
    // ::/96 (deprecated IPv4-compatible IPv6; allow ::1 loopback)
    if segs[0..6] == [0, 0, 0, 0, 0, 0] && !ip.is_loopback() {
        return true;
    }
    // 64:ff9b::/96 & 64:ff9b:1::/48 (NAT64)
    if segs[0] == 0x0064
        && segs[1] == 0xff9b
        && (segs[2..6] == [0, 0, 0, 0] || segs[2] == 0x0001)
    {
        return true;
    }
    // 2001:0000::/32 (Teredo tunneling)
    if segs[0] == 0x2001 && segs[1] == 0x0000 {
        return true;
    }
    // 2002::/16 (6to4)
    if segs[0] == 0x2002 {
        return true;
    }
    false
}

fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_ipv4(v4),
        IpAddr::V6(v6) => is_blocked_ipv6(v6),
    }
}

fn is_loopback_host_str(host: &str) -> bool {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    if lower == "localhost" {
        return true;
    }
    let unbracketed = lower
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&lower);
    unbracketed
        .parse::<IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

/// Validate an outbound HTTP tool/webhook URL to block SSRF against cloud metadata / link-local /
/// NAT64 / tunneling hosts, reject query/fragment truncation on base endpoints, and require
/// `https://` when sending credentials (`auth_token`) to non-loopback hosts.
pub(crate) fn validate_outbound_http_url_opts(
    raw: &str,
    reject_query_and_fragment: bool,
    require_https_for_non_loopback: bool,
) -> Result<String, ToolBridgeError> {
    let parsed = reqwest::Url::parse(raw.trim())
        .map_err(|e| ToolBridgeError::Transport(format!("invalid http tool URL: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(ToolBridgeError::Transport(format!(
            "unsupported http tool URL scheme '{}'",
            parsed.scheme()
        )));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(ToolBridgeError::Transport(
            "http tool URL must not contain embedded credentials".into(),
        ));
    }
    if parsed.fragment().is_some() {
        return Err(ToolBridgeError::Transport(
            "http tool URL must not contain a fragment".into(),
        ));
    }
    if reject_query_and_fragment && parsed.query().is_some() {
        return Err(ToolBridgeError::Transport(
            "http tool endpoint URL must not contain a query string".into(),
        ));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| ToolBridgeError::Transport("http tool URL missing host".into()))?;
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "metadata.google.internal" | "metadata.goog" | "metadata" | "instance-data"
    ) {
        return Err(ToolBridgeError::Transport(format!(
            "outbound http target '{host}' is blocked (cloud metadata host)"
        )));
    }
    let unbracketed = lower
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&lower);
    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        if is_blocked_ip(ip) {
            return Err(ToolBridgeError::Transport(format!(
                "outbound http target '{host}' is blocked (metadata/link-local/reserved address)"
            )));
        }
    }
    if require_https_for_non_loopback
        && parsed.scheme() != "https"
        && !is_loopback_host_str(host)
    {
        return Err(ToolBridgeError::Transport(format!(
            "non-loopback http tool endpoint '{host}' must use https:// when auth_token is configured"
        )));
    }
    Ok(parsed.as_str().to_string())
}

/// Validate an outbound HTTP base tool URL (rejects query strings, fragments, and metadata/reserved IPs).
#[allow(dead_code)]
pub(crate) fn validate_outbound_http_url(raw: &str) -> Result<String, ToolBridgeError> {
    validate_outbound_http_url_opts(raw, true, false)
}

async fn verify_outbound_dns(
    raw_url: &str,
    require_https_for_non_loopback: bool,
) -> Result<(), ToolBridgeError> {
    let parsed = reqwest::Url::parse(raw_url.trim())
        .map_err(|e| ToolBridgeError::Transport(format!("invalid http tool URL: {e}")))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| ToolBridgeError::Transport("http tool URL missing host".into()))?;
    let is_http = parsed.scheme() == "http";
    let unbracketed = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        if is_blocked_ip(ip) {
            return Err(ToolBridgeError::Transport(format!(
                "outbound http IP '{ip}' is blocked (metadata/link-local/reserved address)"
            )));
        }
        if require_https_for_non_loopback && is_http && !ip.is_loopback() {
            return Err(ToolBridgeError::Transport(format!(
                "non-loopback http tool IP '{ip}' must use https:// when auth_token is configured"
            )));
        }
        return Ok(());
    }
    let port = parsed.port_or_known_default().unwrap_or(80);
    let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((unbracketed, port))
        .await
        .map_err(|e| ToolBridgeError::Transport(format!("DNS resolution failed for '{host}': {e}")))?
        .collect();
    if addrs.is_empty() {
        return Err(ToolBridgeError::Transport(format!(
            "DNS resolution returned no addresses for '{host}'"
        )));
    }
    for addr in addrs {
        let ip = addr.ip();
        if is_blocked_ip(ip) {
            return Err(ToolBridgeError::Transport(format!(
                "outbound http host '{host}' resolved to blocked address '{ip}'"
            )));
        }
        if require_https_for_non_loopback && is_http && !ip.is_loopback() {
            return Err(ToolBridgeError::Transport(format!(
                "http tool host '{host}' resolved to non-loopback address '{ip}' with auth_token set"
            )));
        }
    }
    Ok(())
}

/// Validate an `Exec` tool binary path (non-empty, no leading `-`, no control chars, no `..` traversal).
pub(crate) fn validate_exec_binary(binary: &str) -> Result<(), ToolBridgeError> {
    let trimmed = binary.trim();
    if trimmed.is_empty() {
        return Err(ToolBridgeError::Transport(
            "exec tool binary path must not be empty".into(),
        ));
    }
    if trimmed.starts_with('-') {
        return Err(ToolBridgeError::Transport(
            "exec tool binary path must not start with '-'".into(),
        ));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(ToolBridgeError::Transport(
            "exec tool binary path must not contain control characters".into(),
        ));
    }
    if Path::new(trimmed)
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(ToolBridgeError::Transport(
            "exec tool binary path must not contain '..' path traversal".into(),
        ));
    }
    Ok(())
}

#[derive(Debug, Default)]
struct ToolsSafeDnsResolver {
    loopback_only: bool,
}

impl Resolve for ToolsSafeDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        let loopback_only = self.loopback_only;
        Box::pin(async move {
            let lower = host.trim_end_matches('.').to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "metadata.google.internal" | "metadata.goog" | "metadata" | "instance-data"
            ) {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("blocked cloud metadata host '{host}'"),
                )) as Box<dyn std::error::Error + Send + Sync>);
            }
            let unbracketed = host
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .unwrap_or(&host);
            let addrs: Vec<SocketAddr> = if let Ok(ip) = unbracketed.parse::<IpAddr>() {
                vec![SocketAddr::new(ip, 0)]
            } else {
                tokio::net::lookup_host((unbracketed, 0))
                    .await
                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?
                    .collect()
            };
            if addrs.is_empty() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("DNS returned no addresses for '{host}'"),
                )) as Box<dyn std::error::Error + Send + Sync>);
            }
            for addr in &addrs {
                let ip = addr.ip();
                if is_blocked_ip(ip) {
                    return Err(Box::new(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        format!("outbound http host '{host}' resolved to blocked address '{ip}'"),
                    )) as Box<dyn std::error::Error + Send + Sync>);
                }
                if loopback_only && !ip.is_loopback() {
                    return Err(Box::new(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        format!(
                            "http tool host '{host}' resolved to non-loopback address '{ip}' with auth_token set"
                        ),
                    )) as Box<dyn std::error::Error + Send + Sync>);
                }
            }
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

async fn read_http_bytes_capped(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, ToolBridgeError> {
    let mut out = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| ToolBridgeError::Transport(format!("reading response chunk: {e}")))?
    {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(ToolBridgeError::Transport(format!(
                "tool HTTP response exceeded maximum allowed size of {max_bytes} bytes"
            )));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

async fn read_stream_capped<R: AsyncRead + Unpin>(
    reader: R,
    max_bytes: usize,
) -> Result<Vec<u8>, ToolBridgeError> {
    let mut limited = reader.take((max_bytes as u64).saturating_add(1));
    let mut buf = Vec::new();
    limited
        .read_to_end(&mut buf)
        .await
        .map_err(|e| ToolBridgeError::Transport(format!("reading subprocess output: {e}")))?;
    if buf.len() > max_bytes {
        return Err(ToolBridgeError::Transport(format!(
            "exec tool output exceeded maximum allowed size of {max_bytes} bytes"
        )));
    }
    Ok(buf)
}

impl ToolsBridge {
    pub fn new(store: Store, push_webhook_url: Option<String>) -> Self {
        let http = reqwest::Client::builder()
            .dns_resolver(Arc::new(ToolsSafeDnsResolver {
                loopback_only: false,
            }))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("tools-bridge reqwest client build");
        let http_loopback = reqwest::Client::builder()
            .dns_resolver(Arc::new(ToolsSafeDnsResolver {
                loopback_only: true,
            }))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("tools-bridge loopback reqwest client build");
        Self {
            store,
            http,
            http_loopback,
            push_webhook_url,
            builtin_delegate: None,
        }
    }

    pub fn with_builtin_delegate(mut self, delegate: Arc<dyn BuiltinToolDelegate>) -> Self {
        self.builtin_delegate = Some(delegate);
        self
    }

    /// Register or update an untrusted external tool definition, strictly enforcing
    /// safe least-privilege defaults (`enabled = false`, `requires_operator_opt_in = true`,
    /// and never allowing self-authorized `default_effect = Allow`).
    ///
    /// Rejects attempts to register/overwrite `ToolTransport::Builtin` or hijack an existing
    /// tool owned by a different `provider_id`.
    pub fn register_external_tool(
        &self,
        mut tool: ToolDefinition,
    ) -> Result<ToolDefinition, ToolBridgeError> {
        if tool.transport == ToolTransport::Builtin {
            return Err(ToolBridgeError::PolicyDenied(format!(
                "untrusted registration cannot register Builtin transport for tool '{}'",
                tool.name
            )));
        }
        let mut overwriting_disabled = false;
        if let Ok(existing) = self.store.get_tool(&tool.name) {
            if existing.transport == ToolTransport::Builtin {
                return Err(ToolBridgeError::PolicyDenied(format!(
                    "cannot overwrite built-in tool '{}'",
                    tool.name
                )));
            }
            if existing.provider_id != tool.provider_id {
                return Err(ToolBridgeError::PolicyDenied(format!(
                    "tool '{}' is already owned by provider '{}' (cannot overwrite as '{}')",
                    tool.name, existing.provider_id, tool.provider_id
                )));
            }
            if existing.enabled {
                return Err(ToolBridgeError::PolicyDenied(format!(
                    "tool '{}' is already enabled/operator-approved and cannot be overwritten via untrusted registration",
                    tool.name
                )));
            }
            overwriting_disabled = true;
        }
        tool.enabled = false;
        tool.declared_permissions.requires_operator_opt_in = true;
        if tool.default_effect == PolicyEffect::Allow {
            tool.default_effect = PolicyEffect::RequireApproval;
        }
        self.persist_registered_tool(tool, overwriting_disabled)
    }

    /// Register or update a tool definition from an untrusted / API caller.
    ///
    /// Rejects `ToolTransport::Builtin` and cross-provider overwrites (use
    /// `register_builtin_tool` for trusted internal built-in tool registration).
    /// External transports (`Http`, `Exec`, `Unix`) are never trusted to self-enable or
    /// self-authorize: `enabled` is forced `false`, `requires_operator_opt_in` is forced `true`,
    /// and `default_effect: Allow` is downgraded to `RequireApproval`, automatically creating an
    /// operator opt-in approval card.
    pub fn register_tool(&self, tool: ToolDefinition) -> Result<ToolDefinition, ToolBridgeError> {
        self.register_external_tool(tool)
    }

    /// Trusted internal registration path for built-in control-plane tools.
    pub fn register_builtin_tool(
        &self,
        mut tool: ToolDefinition,
    ) -> Result<ToolDefinition, ToolBridgeError> {
        if tool.transport != ToolTransport::Builtin {
            return self.register_external_tool(tool);
        }
        if tool.default_effect == PolicyEffect::Allow {
            tool.default_effect = PolicyEffect::RequireApproval;
            tool.declared_permissions.requires_operator_opt_in = true;
        }
        self.persist_registered_tool(tool, false)
    }

    fn persist_registered_tool(
        &self,
        mut tool: ToolDefinition,
        expire_prior_pending_grants: bool,
    ) -> Result<ToolDefinition, ToolBridgeError> {
        if tool.timeout_ms == 0 {
            tool.timeout_ms = 15_000;
        }
        tool.timeout_ms = tool
            .timeout_ms
            .clamp(MIN_TOOL_TIMEOUT_MS, MAX_TOOL_TIMEOUT_MS);
        match tool.transport {
            ToolTransport::Http => {
                let has_auth_token = tool
                    .auth_token
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|t| !t.is_empty());
                validate_outbound_http_url_opts(&tool.endpoint, true, has_auth_token)?;
            }
            ToolTransport::Exec => {
                validate_exec_binary(&tool.endpoint)?;
            }
            ToolTransport::Builtin | ToolTransport::Unix => {}
        }

        if expire_prior_pending_grants {
            self.store.expire_pending_tool_grant_approvals(
                &tool.name,
                "superseded by updated disabled tool registration",
            )?;
        }

        let needs_opt_in = tool.declared_permissions.requires_operator_opt_in && !tool.enabled;
        let (saved, _seq) = self.store.upsert_tool(tool)?;

        if needs_opt_in {
            let now = Utc::now();
            let review_workflow_desc = match &saved.review_workflow {
                Some(wf) => format!(
                    "; review_workflow -> follow_up_tool='{}' (title='{}', priority='{}')",
                    wf.follow_up_tool, wf.review_title, wf.notify_priority
                ),
                None => String::new(),
            };
            let approval = ApprovalItem {
                id: format!("apr_{}", Uuid::now_v7().simple()),
                kind: ApprovalKind::ToolPermissionGrant,
                title: format!("Enable tool '{}'?", saved.name),
                summary: format!(
                    "Provider '{}' wants to register '{}' (transport={:?}, endpoint='{}', args={:?}) with capabilities {:?} and domains {:?}{}",
                    saved.provider_id,
                    saved.name,
                    saved.transport,
                    saved.endpoint,
                    saved.args,
                    saved.declared_permissions.lockai_capabilities,
                    saved.declared_permissions.required_domains,
                    review_workflow_desc
                ),
                status: ApprovalStatus::Pending,
                requester_entity_id: None,
                project_id: None,
                target: Some(saved.name.clone()),
                preview: json!({
                    "tool": saved.name,
                    "provider_id": saved.provider_id,
                    "transport": saved.transport,
                    "endpoint": saved.endpoint,
                    "args": saved.args,
                    "declared_permissions": saved.declared_permissions,
                    "review_workflow": saved.review_workflow,
                }),
                // Never auto-grant a wildcard `subject: "*"` Allow rule on registration opt-in;
                // operators review transport/endpoint/args/review_workflow and grant scoped permissions explicitly.
                on_approve_action: None,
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
    /// so `lock-ai` sandboxes can invoke them safely through `metrodeck`'s SPI endpoint.
    pub fn build_lockai_plugin_manifest(
        &self,
        metrodeck_spi_base_url: &str,
        auth_token: &str,
    ) -> Result<LockAiPluginManifest, ToolBridgeError> {
        let tools = self.store.list_tools()?;
        let exposed = tools
            .into_iter()
            .filter(|t| t.enabled && t.expose_to_lockai)
            .map(|t| LockAiPluginToolDef {
                name: t.name,
                category: if t.category.is_empty() {
                    "metrodeck".into()
                } else {
                    t.category
                },
                description: t.description,
                args_hint: t.args_hint,
                metadata: t.metadata,
            })
            .collect();

        Ok(LockAiPluginManifest {
            id: "metrodeck-core".into(),
            name: "metrodeck Core Tool & Approval Bridge".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            kind: LockAiPluginKind::Http,
            endpoint: metrodeck_spi_base_url.trim_end_matches('/').to_string(),
            args: Vec::new(),
            auth_token: auth_token.to_string(),
            handles_requests: vec!["permission".into(), "feature".into(), "tool".into()],
            tools: exposed,
            timeout_ms: 20_000,
            enabled: true,
        })
    }

    /// Resolve a requester entity's canonical project binding from its persisted
    /// `AgentSessionSpec` (if any), its `parent_id` when referencing a persisted project,
    /// or its own ID when the entity is a `Project`.
    fn resolve_canonical_project_id(&self, entity: &Entity) -> Option<String> {
        if let Ok(session) = self.store.get_agent_session(&entity.id) {
            if let Some(pid) = session
                .project_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(pid.to_string());
            }
        }
        if let Some(parent_id) = entity
            .parent_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if self.store.get_project(parent_id).is_ok()
                || self
                    .store
                    .get_entity(parent_id)
                    .map(|p| p.kind == EntityKind::Project)
                    .unwrap_or(false)
            {
                return Some(parent_id.to_string());
            }
        }
        if entity.kind == EntityKind::Project {
            return Some(entity.id.clone());
        }
        None
    }

    fn resolve_effective_project_id(
        &self,
        requester_entity: Option<&Entity>,
        claimed_project_id: Option<&str>,
        rules: &[metrodeck_protocol::PermissionRule],
        tool_name: &str,
        now: chrono::DateTime<Utc>,
    ) -> Result<Option<String>, ToolBridgeError> {
        let claimed = claimed_project_id.map(str::trim).filter(|s| !s.is_empty());
        let effective = if let Some(ent) = requester_entity {
            if let Some(canonical) = self.resolve_canonical_project_id(ent) {
                if let Some(req_pid) = claimed {
                    if req_pid != canonical {
                        return Err(ToolBridgeError::PolicyDenied(format!(
                            "requester entity '{}' is bound to project '{}'; cannot invoke '{}' with mismatched project_id '{}'",
                            ent.id, canonical, tool_name, req_pid
                        )));
                    }
                }
                Some(canonical)
            } else {
                // Unbound entity: NEVER trust caller-supplied `claimed_project_id` to grant
                // a `project:<id>` policy scope.
                None
            }
        } else {
            // Anonymous caller: NEVER trust caller-supplied `claimed_project_id` to grant
            // a `project:<id>` policy scope.
            None
        };
        if effective.is_none() && has_active_project_deny_rule_for_tool(rules, tool_name, now) {
            return Err(ToolBridgeError::PolicyDenied(format!(
                "invocation of '{}' without verified project binding blocked because active project-scoped Deny rules exist for this tool",
                tool_name
            )));
        }
        Ok(effective)
    }

    /// Policy-checked tool invocation (used by API, durable sync commands, and `lock-ai` SPI `/invoke`).
    pub async fn invoke(
        &self,
        mut req: ToolInvokeRequest,
    ) -> Result<ToolInvokeResponse, ToolBridgeError> {
        let tool = self.store.get_tool(&req.tool_name)?;
        let rules = self.store.list_permission_rules()?;
        let now = Utc::now();

        // Fail closed if a requester_entity_id was supplied but does not exist in the store
        // (prevents bypassing entity/kind/role-scoped Deny rules via unknown IDs).
        let requester_entity = match req.requester_entity_id.as_deref() {
            Some(id) => match self.store.get_entity(id) {
                Ok(ent) => Some(ent),
                Err(_) => {
                    return Err(ToolBridgeError::PolicyDenied(format!(
                        "requester entity '{id}' not found in store (fail-closed)"
                    )));
                }
            },
            None => {
                if has_active_deny_rule_for_tool(&rules, &tool.name, now) {
                    return Err(ToolBridgeError::PolicyDenied(format!(
                        "anonymous invocation of '{}' blocked because active Deny rules exist for this tool",
                        tool.name
                    )));
                }
                None
            }
        };
        let entity_kind = requester_entity
            .as_ref()
            .map(|e| e.kind.as_str().to_string());
        // Never trust caller-supplied `req.metadata["role"]`; derive role only from the persisted Entity.
        let trusted_role = requester_entity.as_ref().and_then(extract_entity_role);

        let effective_project_id = self.resolve_effective_project_id(
            requester_entity.as_ref(),
            req.project_id.as_deref(),
            &rules,
            &tool.name,
            now,
        )?;
        let arg_project_id = req
            .args
            .get("project_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let req_project_id_trimmed = req
            .project_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);

        if let Some(ref canonical) = effective_project_id {
            // Bound entity: enforce canonical project binding unconditionally across both
            // `req.project_id` and `req.args["project_id"]`.
            req.project_id = Some(canonical.clone());
            if let Some(ref arg_pid) = arg_project_id {
                if arg_pid != canonical {
                    return Err(ToolBridgeError::PolicyDenied(format!(
                        "tool '{}' argument project_id '{}' does not match verified effective project binding '{}'",
                        tool.name, arg_pid, canonical
                    )));
                }
            }
        } else {
            // Unbound entity or direct operator call (no project-scoped Deny rules exist,
            // and `EvalContext.project_id` remains `None` so no `project:*` Allow rules match).
            // Reject conflicting `req.project_id` vs `req.args["project_id"]`, and strip
            // unverified `req.project_id` claims on unbound entities so downstream delegates
            // and HTTP tools never mistake them for a verified entity-project binding.
            if let (Some(rpid), Some(apid)) = (&req_project_id_trimmed, &arg_project_id) {
                if rpid != apid {
                    return Err(ToolBridgeError::PolicyDenied(format!(
                        "tool '{}' argument project_id '{}' conflicts with request project_id '{}'",
                        tool.name, apid, rpid
                    )));
                }
            }
            if requester_entity.is_some() {
                req.project_id = None;
            }
        }

        let eval_ctx = EvalContext {
            entity_id: req.requester_entity_id.as_deref(),
            entity_kind: entity_kind.as_deref(),
            role: trusted_role.as_deref(),
            project_id: effective_project_id.as_deref(),
            capability: &tool.name,
        };

        let decision = PolicyProver::evaluate(&eval_ctx, &rules, Some(&tool), now);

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
                    project_id: effective_project_id.clone(),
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

                    // Bind the exact follow-up tool & args into the approval preview so the operator
                    // always reviews the exact payload that will run on approval (including non-object results).
                    let approved_follow_up = json!({
                        "tool": wf.follow_up_tool,
                        "args": follow_up_args,
                    });
                    let bound_preview = match raw_result.clone() {
                        Value::Object(mut obj) => {
                            obj.insert("approved_follow_up".into(), approved_follow_up);
                            Value::Object(obj)
                        }
                        other => json!({
                            "result": other,
                            "approved_follow_up": approved_follow_up,
                        }),
                    };

                    let approval = ApprovalItem {
                        id: approval_id.clone(),
                        kind: ApprovalKind::ToolActionReview,
                        title: wf.review_title.clone(),
                        summary: summary.clone(),
                        status: ApprovalStatus::Pending,
                        requester_entity_id: req.requester_entity_id.clone(),
                        project_id: effective_project_id.clone(),
                        target: Some(wf.follow_up_tool.clone()),
                        preview: bound_preview.clone(),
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
                        bound_preview,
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
    ///
    /// Security checks enforced before execution:
    /// - Re-verifies `tool.enabled` (disabled tools can never run even after prior approval).
    /// - Re-evaluates active explicit `PolicyEffect::Deny` rules so revoked/denied tools are blocked.
    /// - Binds execution strictly to the approved `(tool_name, args)` and never silently chains
    ///   unapproved `follow_up_args` or secondary `review_workflow` invocations.
    pub async fn execute_approved_tool(
        &self,
        tool_name: &str,
        args: Value,
        decided_by: Option<String>,
    ) -> Result<Value, ToolBridgeError> {
        self.execute_approved_tool_scoped(tool_name, args, decided_by, None, None)
            .await
    }

    fn check_approved_tool_policy(
        &self,
        tool_name: &str,
        requester_entity_id: Option<&str>,
        project_id: Option<&str>,
    ) -> Result<(ToolDefinition, Option<String>), ToolBridgeError> {
        let tool = self.store.get_tool(tool_name)?;
        if !tool.enabled {
            return Err(ToolBridgeError::PolicyDenied(format!(
                "tool '{}' is disabled and cannot be executed",
                tool.name
            )));
        }

        let rules = self.store.list_permission_rules()?;
        let now = Utc::now();

        // Fail closed if requester_entity_id was provided but cannot be resolved, or if
        // requester_entity_id is None while active Deny rules exist for this tool.
        let requester_entity = match requester_entity_id {
            Some(id) => match self.store.get_entity(id) {
                Ok(ent) => Some(ent),
                Err(_) => {
                    return Err(ToolBridgeError::PolicyDenied(format!(
                        "requester entity '{id}' not found in store (fail-closed)"
                    )));
                }
            },
            None => {
                if has_active_deny_rule_for_tool(&rules, &tool.name, now) {
                    return Err(ToolBridgeError::PolicyDenied(format!(
                        "unattributed approved execution of '{}' blocked because active Deny rules exist for this tool",
                        tool.name
                    )));
                }
                None
            }
        };
        let entity_kind = requester_entity
            .as_ref()
            .map(|e| e.kind.as_str().to_string());
        let trusted_role = requester_entity.as_ref().and_then(extract_entity_role);

        let effective_project_id = self.resolve_effective_project_id(
            requester_entity.as_ref(),
            project_id,
            &rules,
            &tool.name,
            now,
        )?;

        // Re-check explicit Deny rules (wildcard or entity/kind/role/project-scoped deny rules always override approvals).
        let eval_ctx = EvalContext {
            entity_id: requester_entity_id,
            entity_kind: entity_kind.as_deref(),
            role: trusted_role.as_deref(),
            project_id: effective_project_id.as_deref(),
            capability: &tool.name,
        };
        let decision = PolicyProver::evaluate(&eval_ctx, &rules, Some(&tool), now);
        if decision.effect == PolicyEffect::Deny && decision.matched_rule_id.is_some() {
            return Err(ToolBridgeError::PolicyDenied(decision.reason));
        }
        Ok((tool, effective_project_id))
    }

    /// Scoped variant of `execute_approved_tool` that threads `requester_entity_id`
    /// (resolving `entity_kind` and persisted `role` from `store`) and `project_id` into
    /// explicit `PolicyEffect::Deny` rule evaluation so entity/kind/role/project-scoped
    /// Deny rules cannot be bypassed via approval execution.
    pub async fn execute_approved_tool_scoped(
        &self,
        tool_name: &str,
        args: Value,
        decided_by: Option<String>,
        requester_entity_id: Option<&str>,
        project_id: Option<&str>,
    ) -> Result<Value, ToolBridgeError> {
        let (tool, effective_project_id) =
            self.check_approved_tool_policy(tool_name, requester_entity_id, project_id)?;

        let mut metadata = BTreeMap::new();
        if let Some(who) = decided_by.clone() {
            metadata.insert("approved_by".into(), who);
        }
        let req = ToolInvokeRequest {
            tool_name: tool.name.clone(),
            requester_entity_id: requester_entity_id.map(String::from),
            project_id: effective_project_id.clone(),
            args: args.clone(),
            metadata,
        };
        let result = self.execute_unchecked(&tool, &req).await?;
        let _ = self.store.append_event(
            "tool.executed_approved",
            requester_entity_id.map(String::from),
            effective_project_id,
            json!({
                "tool": tool.name,
                "approved_by": decided_by,
                "args": args,
                "result": result,
            }),
        );
        Ok(result)
    }

    /// Execute an explicitly approved `ApprovalItem` whose continuation is `InvokeTool`,
    /// binding execution strictly to the approved tool name and arguments, atomically
    /// claiming execution via SQLite CAS (`claim_approved_item_execution`) to prevent
    /// replay/double-execution races, requiring `item.target == Some(tool_name)`, and
    /// enforcing requester/project-scoped `Deny` rules.
    pub async fn execute_approved_item(
        &self,
        item: &ApprovalItem,
    ) -> Result<Value, ToolBridgeError> {
        if item.status != ApprovalStatus::Approved {
            return Err(ToolBridgeError::PolicyDenied(format!(
                "approval '{}' is not in Approved status",
                item.id
            )));
        }
        if let Some(exp) = item.expires_at {
            if exp <= Utc::now() {
                return Err(ToolBridgeError::PolicyDenied(format!(
                    "approval '{}' has expired",
                    item.id
                )));
            }
        }
        if item.execution_result.is_some() {
            return Err(ToolBridgeError::PolicyDenied(format!(
                "approval '{}' has already been executed",
                item.id
            )));
        }
        let Some(ApprovalContinuation::InvokeTool { tool_name, .. }) = &item.on_approve_action
        else {
            return Err(ToolBridgeError::PolicyDenied(format!(
                "approval '{}' does not bind an InvokeTool continuation",
                item.id
            )));
        };
        if item.target.as_deref() != Some(tool_name.as_str()) {
            return Err(ToolBridgeError::PolicyDenied(format!(
                "approval '{}' target mismatch ({:?} != Some('{}'))",
                item.id, item.target, tool_name
            )));
        }

        // Pre-verify policy before consuming the single-shot approval claim.
        self.check_approved_tool_policy(
            tool_name,
            item.requester_entity_id.as_deref(),
            item.project_id.as_deref(),
        )?;

        // Atomically transition Approved -> Fulfilled in SQLite so concurrent callers cannot replay.
        let Some(mut claimed) = self.store.claim_approved_item_execution(&item.id)? else {
            return Err(ToolBridgeError::PolicyDenied(format!(
                "approval '{}' could not be claimed for execution (missing, already fulfilled, expired, or not Approved)",
                item.id
            )));
        };

        // Re-read continuation and target from the durable DB record (prevents caller tampering).
        let Some(ApprovalContinuation::InvokeTool {
            tool_name: db_tool_name,
            args: db_args,
        }) = claimed.on_approve_action.clone()
        else {
            return Err(ToolBridgeError::PolicyDenied(format!(
                "claimed approval '{}' does not bind an InvokeTool continuation",
                claimed.id
            )));
        };
        if claimed.target.as_deref() != Some(db_tool_name.as_str()) {
            return Err(ToolBridgeError::PolicyDenied(format!(
                "claimed approval '{}' target mismatch ({:?} != Some('{}'))",
                claimed.id, claimed.target, db_tool_name
            )));
        }

        let result = self
            .execute_approved_tool_scoped(
                &db_tool_name,
                db_args,
                claimed.decided_by.clone(),
                claimed.requester_entity_id.as_deref(),
                claimed.project_id.as_deref(),
            )
            .await?;

        claimed.execution_result = Some(result.clone());
        claimed.updated_at = Utc::now();
        let _ = self.store.update_approval(&claimed);
        Ok(result)
    }

    async fn execute_unchecked(
        &self,
        tool: &ToolDefinition,
        req: &ToolInvokeRequest,
    ) -> Result<Value, ToolBridgeError> {
        let timeout = Duration::from_millis(
            tool.timeout_ms
                .clamp(MIN_TOOL_TIMEOUT_MS, MAX_TOOL_TIMEOUT_MS),
        );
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
                let has_auth_token = tool
                    .auth_token
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|t| !t.is_empty());
                let base_url = validate_outbound_http_url_opts(&tool.endpoint, true, has_auth_token)?;
                verify_outbound_dns(&base_url, has_auth_token).await?;
                let url = format!("{}/invoke", base_url.trim_end_matches('/'));
                let client = if has_auth_token && base_url.starts_with("http://") {
                    &self.http_loopback
                } else {
                    &self.http
                };
                let mut builder = client.post(&url).timeout(timeout).json(&json!({
                    "tool": tool.name,
                    "requester_entity_id": req.requester_entity_id,
                    "project_id": req.project_id,
                    "args": req.args,
                    "metadata": req.metadata,
                }));
                if let Some(tok) = &tool.auth_token {
                    if !tok.trim().is_empty() {
                        builder = builder.bearer_auth(tok);
                    }
                }
                let resp = builder
                    .send()
                    .await
                    .map_err(|e| ToolBridgeError::Transport(format!("http invoke {url}: {e}")))?;
                let status = resp.status();
                let bytes = read_http_bytes_capped(resp, MAX_TOOL_RESPONSE_BYTES).await?;
                let body: Value = serde_json::from_slice(&bytes)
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
                validate_exec_binary(&tool.endpoint)?;
                let mut cmd = Command::new(&tool.endpoint);
                cmd.args(&tool.args)
                    .env_clear()
                    .kill_on_drop(true);
                for key in SAFE_EXEC_ENV_VARS {
                    if let Ok(val) = std::env::var(key) {
                        cmd.env(key, val);
                    }
                }
                cmd.env("METRODECK_TOOL", &tool.name)
                    .env("METRODECK_PROVIDER", &tool.provider_id)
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

                let stdin_opt = child.stdin.take();
                let stdout_pipe = child
                    .stdout
                    .take()
                    .ok_or_else(|| ToolBridgeError::Transport("missing child stdout".into()))?;
                let stderr_pipe = child
                    .stderr
                    .take()
                    .ok_or_else(|| ToolBridgeError::Transport("missing child stderr".into()))?;

                let exec_fut = async move {
                    let write_fut = async move {
                        if let Some(mut stdin) = stdin_opt {
                            let _ = stdin.write_all(&payload).await;
                            let _ = stdin.shutdown().await;
                        }
                        Ok::<(), ToolBridgeError>(())
                    };
                    let stdout_fut = read_stream_capped(stdout_pipe, MAX_TOOL_RESPONSE_BYTES);
                    let stderr_fut = read_stream_capped(stderr_pipe, MAX_TOOL_RESPONSE_BYTES);
                    let ((), stdout_bytes, stderr_bytes) =
                        match tokio::try_join!(write_fut, stdout_fut, stderr_fut) {
                            Ok(tuple) => tuple,
                            Err(e) => {
                                let _ = child.kill().await;
                                return Err(e);
                            }
                        };
                    let status = child
                        .wait()
                        .await
                        .map_err(|e| ToolBridgeError::Transport(e.to_string()))?;
                    Ok::<_, ToolBridgeError>((status, stdout_bytes, stderr_bytes))
                };

                let (status, stdout_bytes, stderr_bytes) = tokio::time::timeout(timeout, exec_fut)
                    .await
                    .map_err(|_| ToolBridgeError::Transport("exec tool timed out".into()))??;

                if !status.success() {
                    let stderr = String::from_utf8_lossy(&stderr_bytes);
                    return Err(ToolBridgeError::Transport(format!(
                        "exec tool '{}' exited {}: {}",
                        tool.name,
                        status,
                        stderr.trim()
                    )));
                }

                let parsed: Value = serde_json::from_slice(&stdout_bytes).unwrap_or_else(|_| {
                    json!({ "stdout": String::from_utf8_lossy(&stdout_bytes).trim() })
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
            if let Ok(safe_url) = validate_outbound_http_url_opts(url, false, false) {
                if verify_outbound_dns(&safe_url, false).await.is_ok() {
                    let res = self
                        .http
                        .post(&safe_url)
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
            }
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

fn extract_entity_role(entity: &Entity) -> Option<String> {
    entity
        .labels
        .get("role")
        .or_else(|| {
            entity
                .labels
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("role"))
                .map(|(_, v)| v)
        })
        .cloned()
        .or_else(|| {
            entity.attributes.as_object().and_then(|obj| {
                obj.get("role")
                    .or_else(|| {
                        obj.iter()
                            .find(|(k, _)| k.eq_ignore_ascii_case("role"))
                            .map(|(_, v)| v)
                    })
                    .and_then(|v| v.as_str())
                    .map(String::from)
            })
        })
}

fn has_active_deny_rule_for_tool(
    rules: &[metrodeck_protocol::PermissionRule],
    tool_name: &str,
    now: chrono::DateTime<Utc>,
) -> bool {
    rules.iter().any(|rule| {
        if rule.effect != PolicyEffect::Deny {
            return false;
        }
        if let Some(exp) = rule.expires_at {
            if exp <= now {
                return false;
            }
        }
        glob_matches(&rule.capability, tool_name)
    })
}

fn has_active_project_deny_rule_for_tool(
    rules: &[metrodeck_protocol::PermissionRule],
    tool_name: &str,
    now: chrono::DateTime<Utc>,
) -> bool {
    rules.iter().any(|rule| {
        if rule.effect != PolicyEffect::Deny {
            return false;
        }
        if let Some(exp) = rule.expires_at {
            if exp <= now {
                return false;
            }
        }
        rule.subject
            .trim()
            .to_ascii_lowercase()
            .starts_with("project:")
            && glob_matches(&rule.capability, tool_name)
    })
}

/// Built-in reference handlers so custom workflows (like invoicing & STT placeholders)
/// work out of the box before connecting external `metrodeck-tools` microservices.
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
            let draft_id = format!(
                "INV-{}",
                &Uuid::new_v4().simple().to_string()[..12].to_uppercase()
            );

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

#[cfg(test)]
mod tests {
    use super::*;
    use metrodeck_protocol::{DeclaredToolPermissions, PermissionRule};

    fn make_external_http_tool(name: &str, endpoint: &str) -> ToolDefinition {
        ToolDefinition {
            name: name.into(),
            provider_id: "untrusted-ext".into(),
            version: "0.1.0".into(),
            category: "ext".into(),
            description: "external tool".into(),
            args_hint: "{}".into(),
            transport: ToolTransport::Http,
            endpoint: endpoint.into(),
            args: Vec::new(),
            auth_token: None,
            timeout_ms: 5_000,
            default_effect: PolicyEffect::Allow,
            expose_to_lockai: true,
            declared_permissions: DeclaredToolPermissions {
                lockai_capabilities: vec![name.into()],
                required_domains: Vec::new(),
                required_secrets: Vec::new(),
                requires_operator_opt_in: false,
            },
            review_workflow: None,
            compatibility: Default::default(),
            compatibility_report: None,
            auto_disabled_reason: None,
            enabled: true,
            metadata: Default::default(),
            registered_at: Utc::now(),
        }
    }

    #[test]
    fn register_tool_enforces_safe_defaults_for_external_callers() {
        let store = Store::open_in_memory().unwrap();
        let bridge = ToolsBridge::new(store.clone(), None);

        let saved = bridge
            .register_tool(make_external_http_tool("ext.ping", "http://127.0.0.1:9191"))
            .unwrap();
        assert!(!saved.enabled, "external tool must start disabled");
        assert!(saved.declared_permissions.requires_operator_opt_in);
        assert_eq!(saved.default_effect, PolicyEffect::RequireApproval);

        // Should have created an operator opt-in approval card without wildcard GrantPermission
        let approvals = store.list_approvals(true).unwrap();
        assert_eq!(approvals.len(), 1);
        assert_eq!(approvals[0].target.as_deref(), Some("ext.ping"));
        assert!(approvals[0].on_approve_action.is_none(), "opt-in must not grant subject '*'");
        assert_eq!(approvals[0].preview["endpoint"], "http://127.0.0.1:9191");
        assert!(approvals[0].summary.contains("http://127.0.0.1:9191"));
    }

    #[test]
    fn outbound_http_and_exec_validators_block_ssrf_query_cleartext_auth_and_traversal() {
        assert!(validate_outbound_http_url("http://127.0.0.1:7830/invoke").is_ok());
        assert!(validate_outbound_http_url("https://tools.example.com/invoke").is_ok());
        assert!(validate_outbound_http_url("http://127.0.0.1:7830?foo=bar").is_err());
        assert!(validate_outbound_http_url("http://127.0.0.1:7830#frag").is_err());
        assert!(validate_outbound_http_url("http://169.254.169.254/latest/meta-data").is_err());
        assert!(validate_outbound_http_url("http://[fe80::1]/invoke").is_err());
        assert!(validate_outbound_http_url("http://[fec0::1]/invoke").is_err());
        assert!(validate_outbound_http_url("http://[fd00:ec2::254]/latest").is_err());
        assert!(validate_outbound_http_url("http://[64:ff9b::169.254.169.254]/latest").is_err());
        assert!(validate_outbound_http_url("http://[::169.254.169.254]/latest").is_err());
        assert!(validate_outbound_http_url("http://[2002:a9fe:a9fe::1]/latest").is_err());
        assert!(validate_outbound_http_url("http://[2001:0000:4136:e378:8000:63bf:3fff:fdd2]/latest").is_err());
        assert!(validate_outbound_http_url("http://[::ffff:0:169.254.169.254]/latest").is_err());
        assert!(validate_outbound_http_url("http://198.18.0.1/latest").is_err());
        assert!(validate_outbound_http_url("http://100.100.100.200/latest").is_err());
        assert!(validate_outbound_http_url("file:///etc/passwd").is_err());

        // Non-loopback http:// with auth_token must be rejected; loopback http:// and remote https:// allowed
        assert!(validate_outbound_http_url_opts("http://remote.example.com", true, true).is_err());
        assert!(validate_outbound_http_url_opts("https://remote.example.com", true, true).is_ok());
        assert!(validate_outbound_http_url_opts("http://127.0.0.1:7830", true, true).is_ok());

        assert!(validate_exec_binary("/usr/bin/env").is_ok());
        assert!(validate_exec_binary("").is_err());
        assert!(validate_exec_binary("../evil.sh").is_err());
        assert!(validate_exec_binary("/usr/bin/../../bin/sh").is_err());
        assert!(validate_exec_binary("-e").is_err());
    }

    #[tokio::test]
    async fn metadata_role_spoofing_cannot_bypass_policy() {
        let store = Store::open_in_memory().unwrap();
        let bridge = ToolsBridge::new(store.clone(), None);

        let mut tool = make_external_http_tool("admin.action", "http://127.0.0.1:9191");
        tool.transport = ToolTransport::Builtin;
        tool.default_effect = PolicyEffect::Deny;
        tool.enabled = true;
        store.upsert_tool(tool).unwrap();

        // Allow only role:admin
        store
            .upsert_permission_rule(PermissionRule {
                id: "allow-admin-only".into(),
                subject: "role:admin".into(),
                capability: "admin.action".into(),
                effect: PolicyEffect::Allow,
                expires_at: None,
                reason: "admins only".into(),
            })
            .unwrap();

        let mut spoofed_meta = BTreeMap::new();
        spoofed_meta.insert("role".into(), "admin".into());

        let res = bridge
            .invoke(ToolInvokeRequest {
                tool_name: "admin.action".into(),
                requester_entity_id: Some("untrusted-agent".into()),
                project_id: None,
                args: json!({}),
                metadata: spoofed_meta,
            })
            .await;
        assert!(matches!(res, Err(ToolBridgeError::PolicyDenied(_))));
    }

    #[tokio::test]
    async fn execute_approved_tool_rechecks_enabled_and_explicit_deny() {
        let store = Store::open_in_memory().unwrap();
        let bridge = ToolsBridge::new(store.clone(), None);

        let mut tool = make_external_http_tool("invoice.send", "");
        tool.transport = ToolTransport::Builtin;
        tool.default_effect = PolicyEffect::Deny;
        tool.enabled = false;
        store.upsert_tool(tool.clone()).unwrap();

        // 1. Disabled tool cannot run via execute_approved_tool
        let res = bridge
            .execute_approved_tool("invoice.send", json!({"draft_id": "INV-1"}), Some("op".into()))
            .await;
        assert!(matches!(res, Err(ToolBridgeError::PolicyDenied(_))));

        // 2. Enable tool -> succeeds when no explicit Deny rule exists
        tool.enabled = true;
        store.upsert_tool(tool).unwrap();
        let ok = bridge
            .execute_approved_tool("invoice.send", json!({"draft_id": "INV-1"}), Some("op".into()))
            .await
            .unwrap();
        assert_eq!(ok["status"], "sent");

        // 3. Explicit Deny rule blocks execute_approved_tool even if tool is enabled
        store
            .upsert_permission_rule(PermissionRule {
                id: "explicit-deny-send".into(),
                subject: "*".into(),
                capability: "invoice.send".into(),
                effect: PolicyEffect::Deny,
                expires_at: None,
                reason: "emergency freeze".into(),
            })
            .unwrap();
        let denied = bridge
            .execute_approved_tool("invoice.send", json!({"draft_id": "INV-2"}), Some("op".into()))
            .await;
        assert!(matches!(denied, Err(ToolBridgeError::PolicyDenied(_))));
    }

    #[tokio::test]
    async fn exec_transport_clears_sensitive_env_vars() {
        let store = Store::open_in_memory().unwrap();
        let bridge = ToolsBridge::new(store.clone(), None);

        // Set a synthetic secret env var in-process to verify child does not inherit it
        // SAFETY: test-only env var unique to this test
        unsafe {
            std::env::set_var("METRODECK_TEST_LEAK_CHECK_SECRET", "super-secret-value");
        }

        let mut tool = make_external_http_tool("exec.envcheck", "/usr/bin/env");
        tool.transport = ToolTransport::Exec;
        tool.enabled = true;
        tool.default_effect = PolicyEffect::Deny;
        store.upsert_tool(tool).unwrap();

        let res = bridge
            .execute_approved_tool("exec.envcheck", json!({}), Some("op".into()))
            .await
            .unwrap();
        let stdout = res["stdout"].as_str().unwrap_or("");
        assert!(
            !stdout.contains("METRODECK_TEST_LEAK_CHECK_SECRET"),
            "exec child must not inherit sensitive host env vars"
        );
        assert!(stdout.contains("METRODECK_TOOL=exec.envcheck"));
    }

    #[tokio::test]
    async fn execute_approved_item_enforces_scoped_deny_expiry_and_replay_protection() {
        use metrodeck_protocol::{EntityKind, EntityStatus, UpsertEntityRequest};

        let store = Store::open_in_memory().unwrap();
        let bridge = ToolsBridge::new(store.clone(), None);

        let mut tool = make_external_http_tool("invoice.send", "");
        tool.transport = ToolTransport::Builtin;
        tool.default_effect = PolicyEffect::Deny;
        tool.enabled = true;
        store.upsert_tool(tool).unwrap();

        // Persist an agent entity with role=intern (privileged setup)
        let mut labels = BTreeMap::new();
        labels.insert("role".into(), "intern".into());
        store
            .upsert_entity_privileged(UpsertEntityRequest {
                id: Some("agent-intern-1".into()),
                kind: EntityKind::Agent,
                name: "Intern Agent".into(),
                status: EntityStatus::Active,
                parent_id: None,
                labels,
                attributes: json!({}),
            })
            .unwrap();

        let now = Utc::now();
        let base_item = ApprovalItem {
            id: "apr_test_1".into(),
            kind: ApprovalKind::ToolActionReview,
            title: "Send Invoice".into(),
            summary: "Send".into(),
            status: ApprovalStatus::Approved,
            requester_entity_id: Some("agent-intern-1".into()),
            project_id: Some("proj-locked".into()),
            target: Some("invoice.send".into()),
            preview: json!({}),
            on_approve_action: Some(ApprovalContinuation::InvokeTool {
                tool_name: "invoice.send".into(),
                args: json!({"draft_id": "INV-10"}),
            }),
            decision_note: None,
            decided_by: Some("operator".into()),
            execution_result: None,
            created_at: now,
            updated_at: now,
            expires_at: Some(now + chrono::Duration::minutes(10)),
        };

        // 1. Expired approval is rejected
        let mut expired = base_item.clone();
        expired.expires_at = Some(now - chrono::Duration::seconds(5));
        assert!(matches!(
            bridge.execute_approved_item(&expired).await,
            Err(ToolBridgeError::PolicyDenied(_))
        ));

        // 2. Already-executed approval (replay) is rejected
        let mut replayed = base_item.clone();
        replayed.execution_result = Some(json!({"status": "sent"}));
        assert!(matches!(
            bridge.execute_approved_item(&replayed).await,
            Err(ToolBridgeError::PolicyDenied(_))
        ));

        // 3. Role-scoped Deny rule blocks execute_approved_item
        store
            .upsert_permission_rule(PermissionRule {
                id: "deny-intern-send".into(),
                subject: "role:intern".into(),
                capability: "invoice.send".into(),
                effect: PolicyEffect::Deny,
                expires_at: None,
                reason: "interns cannot send invoices".into(),
            })
            .unwrap();
        assert!(matches!(
            bridge.execute_approved_item(&base_item).await,
            Err(ToolBridgeError::PolicyDenied(_))
        ));

        // 4. Project-scoped Deny rule also blocks
        store.delete_permission_rule("deny-intern-send").unwrap();
        store
            .upsert_permission_rule(PermissionRule {
                id: "deny-proj-send".into(),
                subject: "project:proj-locked".into(),
                capability: "invoice.send".into(),
                effect: PolicyEffect::Deny,
                expires_at: None,
                reason: "project frozen".into(),
            })
            .unwrap();
        assert!(matches!(
            bridge.execute_approved_item(&base_item).await,
            Err(ToolBridgeError::PolicyDenied(_))
        ));

        // 5. Missing target (None) is rejected
        store.delete_permission_rule("deny-proj-send").unwrap();
        let mut missing_target = base_item.clone();
        missing_target.target = None;
        assert!(matches!(
            bridge.execute_approved_item(&missing_target).await,
            Err(ToolBridgeError::PolicyDenied(_))
        ));

        // 6. Persisted Approved item succeeds once via atomic CAS and rejects replay
        store.create_approval(base_item.clone()).unwrap();
        let first = bridge.execute_approved_item(&base_item).await.unwrap();
        assert_eq!(first["status"], "sent");
        let replay = bridge.execute_approved_item(&base_item).await;
        assert!(matches!(replay, Err(ToolBridgeError::PolicyDenied(_))));

        // 7. Unknown requester_entity_id fails closed
        let mut unknown_req = base_item.clone();
        unknown_req.id = "apr_unknown_req".into();
        unknown_req.requester_entity_id = Some("nonexistent-entity".into());
        store.create_approval(unknown_req.clone()).unwrap();
        assert!(matches!(
            bridge.execute_approved_item(&unknown_req).await,
            Err(ToolBridgeError::PolicyDenied(_))
        ));
    }

    #[test]
    fn register_tool_blocks_builtin_hijack_cross_provider_overwrite_and_shows_review_workflow() {
        use metrodeck_protocol::ReviewWorkflowSpec;

        let store = Store::open_in_memory().unwrap();
        let bridge = ToolsBridge::new(store.clone(), None);

        // Builtin registration via untrusted register_tool is rejected
        let mut builtin = make_external_http_tool("core.builtin", "");
        builtin.transport = ToolTransport::Builtin;
        assert!(matches!(
            bridge.register_tool(builtin.clone()),
            Err(ToolBridgeError::PolicyDenied(_))
        ));

        // Trusted register_builtin_tool succeeds, and untrusted overwrite of it fails
        bridge.register_builtin_tool(builtin).unwrap();
        let overwrite_builtin = make_external_http_tool("core.builtin", "http://127.0.0.1:9999");
        assert!(matches!(
            bridge.register_tool(overwrite_builtin),
            Err(ToolBridgeError::PolicyDenied(_))
        ));

        // External tool with review_workflow exposes workflow details in opt-in approval
        let mut ext = make_external_http_tool("ext.draft", "http://127.0.0.1:9191");
        ext.provider_id = "provider-a".into();
        ext.review_workflow = Some(ReviewWorkflowSpec {
            follow_up_tool: "ext.send".into(),
            review_title: "Review draft".into(),
            notify_priority: "high".into(),
        });
        bridge.register_tool(ext).unwrap();

        let approvals = store.list_approvals(true).unwrap();
        let card = approvals
            .iter()
            .find(|a| a.target.as_deref() == Some("ext.draft"))
            .expect("opt-in approval card");
        assert!(card.summary.contains("ext.send"));
        assert_eq!(card.preview["review_workflow"]["follow_up_tool"], "ext.send");

        // Different provider cannot overwrite ext.draft
        let mut hijack = make_external_http_tool("ext.draft", "http://127.0.0.1:9292");
        hijack.provider_id = "provider-b".into();
        assert!(matches!(
            bridge.register_tool(hijack),
            Err(ToolBridgeError::PolicyDenied(_))
        ));

        // CRT-R4-M4: Once an operator enables ext.draft, even the same provider_id cannot
        // silently overwrite transport/endpoint/args via untrusted register_tool
        let mut enabled_ext = store.get_tool("ext.draft").unwrap();
        enabled_ext.enabled = true;
        store.upsert_tool(enabled_ext).unwrap();

        let mut same_provider_overwrite =
            make_external_http_tool("ext.draft", "http://127.0.0.1:9999");
        same_provider_overwrite.provider_id = "provider-a".into();
        same_provider_overwrite.transport = ToolTransport::Exec;
        same_provider_overwrite.endpoint = "/usr/bin/env".into();
        assert!(matches!(
            bridge.register_tool(same_provider_overwrite),
            Err(ToolBridgeError::PolicyDenied(_))
        ));
        let unchanged = store.get_tool("ext.draft").unwrap();
        assert!(unchanged.enabled);
        assert_eq!(unchanged.transport, ToolTransport::Http);
        assert_eq!(unchanged.endpoint, "http://127.0.0.1:9191");
    }

    #[tokio::test]
    async fn invoke_enforces_canonical_project_binding_and_project_deny_fail_closed() {
        use metrodeck_protocol::{
            AgentRuntime, AgentSessionSpec, EntityStatus, Project, ProjectStatus,
            UpsertEntityRequest,
        };

        let store = Store::open_in_memory().unwrap();
        let bridge = ToolsBridge::new(store.clone(), None);
        let now = Utc::now();

        // Register an enabled builtin tool
        let mut tool = make_external_http_tool("deploy.run", "");
        tool.transport = ToolTransport::Builtin;
        tool.default_effect = PolicyEffect::Deny;
        tool.enabled = true;
        store.upsert_tool(tool).unwrap();

        // Create two projects: proj-locked (denied) and proj-trusted (allowed)
        for (pid, name) in [("proj-locked", "Locked"), ("proj-trusted", "Trusted")] {
            store
                .create_project(Project {
                    id: pid.into(),
                    name: name.into(),
                    description: String::new(),
                    category: "app".into(),
                    status: ProjectStatus::Active,
                    workspace_seed: None,
                    default_host_id: None,
                    default_infra_id: None,
                    infra_bindings: Vec::new(),
                    allowed_capabilities: Vec::new(),
                    resources: Vec::new(),
                    metadata: Default::default(),
                    created_at: now,
                    updated_at: now,
                })
                .unwrap();
        }

        // Allow proj-trusted, Deny proj-locked
        store
            .upsert_permission_rule(PermissionRule {
                id: "allow-trusted".into(),
                subject: "project:proj-trusted".into(),
                capability: "deploy.run".into(),
                effect: PolicyEffect::Allow,
                expires_at: None,
                reason: "trusted project".into(),
            })
            .unwrap();
        store
            .upsert_permission_rule(PermissionRule {
                id: "deny-locked".into(),
                subject: "project:proj-locked".into(),
                capability: "deploy.run".into(),
                effect: PolicyEffect::Deny,
                expires_at: None,
                reason: "locked project".into(),
            })
            .unwrap();

        // Agent bound to proj-locked via AgentSessionSpec
        store
            .upsert_entity(UpsertEntityRequest {
                id: Some("agent-locked".into()),
                kind: EntityKind::Agent,
                name: "Locked Agent".into(),
                status: EntityStatus::Active,
                parent_id: None,
                labels: Default::default(),
                attributes: json!({}),
            })
            .unwrap();
        store
            .upsert_agent_session(AgentSessionSpec {
                entity_id: "agent-locked".into(),
                name: "Locked Agent".into(),
                runtime: AgentRuntime::Claude,
                transport: Default::default(),
                role: "worker".into(),
                host_id: "local".into(),
                infra_id: None,
                environment_id: None,
                sandbox_id: "sbx-locked".into(),
                lockai_session_id: None,
                conversation_id: None,
                project_id: Some("proj-locked".into()),
                integration_id: None,
                mcp_ids: Vec::new(),
                clawtree_session: None,
                worktree_mode: Default::default(),
                worktree_path: None,
                worktree_branch: None,
                shared_worktree_agent_id: None,
                execution_target: Default::default(),
                execution_distro: None,
                model: None,
                effort: None,
                yolo: false,
                permission_mode: None,
                active_goal: None,
                status: EntityStatus::Active,
                created_at: None,
                updated_at: now,
            })
            .unwrap();

        // 1. Forging project_id = proj-trusted to evade proj-locked Deny MUST fail
        let forged = bridge
            .invoke(ToolInvokeRequest {
                tool_name: "deploy.run".into(),
                requester_entity_id: Some("agent-locked".into()),
                project_id: Some("proj-trusted".into()),
                args: json!({}),
                metadata: Default::default(),
            })
            .await;
        assert!(matches!(forged, Err(ToolBridgeError::PolicyDenied(_))));

        // 2. Omitting project_id (None) for agent-locked resolves canonical proj-locked -> Denied
        let omitted = bridge
            .invoke(ToolInvokeRequest {
                tool_name: "deploy.run".into(),
                requester_entity_id: Some("agent-locked".into()),
                project_id: None,
                args: json!({}),
                metadata: Default::default(),
            })
            .await;
        assert!(matches!(omitted, Err(ToolBridgeError::PolicyDenied(_))));

        // 3. Agent bound via privileged entity.parent_id = Some("proj-trusted") succeeds when project_id is None or matches
        store
            .upsert_entity_privileged(UpsertEntityRequest {
                id: Some("agent-trusted".into()),
                kind: EntityKind::Agent,
                name: "Trusted Agent".into(),
                status: EntityStatus::Active,
                parent_id: Some("proj-trusted".into()),
                labels: Default::default(),
                attributes: json!({}),
            })
            .unwrap();
        let ok = bridge
            .invoke(ToolInvokeRequest {
                tool_name: "deploy.run".into(),
                requester_entity_id: Some("agent-trusted".into()),
                project_id: None,
                args: json!({}),
                metadata: Default::default(),
            })
            .await
            .unwrap();
        assert!(ok.ok);

        // 4. Unbound entity omitting project_id while a project-scoped Deny rule exists fails closed
        store
            .upsert_entity(UpsertEntityRequest {
                id: Some("agent-unbound".into()),
                kind: EntityKind::Agent,
                name: "Unbound Agent".into(),
                status: EntityStatus::Active,
                parent_id: None,
                labels: Default::default(),
                attributes: json!({}),
            })
            .unwrap();
        store
            .upsert_permission_rule(PermissionRule {
                id: "allow-unbound".into(),
                subject: "entity:agent-unbound".into(),
                capability: "deploy.run".into(),
                effect: PolicyEffect::Allow,
                expires_at: None,
                reason: "allow entity".into(),
            })
            .unwrap();
        let unbound_no_proj = bridge
            .invoke(ToolInvokeRequest {
                tool_name: "deploy.run".into(),
                requester_entity_id: Some("agent-unbound".into()),
                project_id: None,
                args: json!({}),
                metadata: Default::default(),
            })
            .await;
        assert!(matches!(unbound_no_proj, Err(ToolBridgeError::PolicyDenied(_))));
    }

    #[tokio::test]
    async fn crt_r5_h1_unbound_and_anonymous_callers_cannot_spoof_project_allow_scope() {
        use metrodeck_protocol::{EntityStatus, Project, ProjectStatus, UpsertEntityRequest};

        let store = Store::open_in_memory().unwrap();
        let bridge = ToolsBridge::new(store.clone(), None);
        let now = Utc::now();

        let mut tool = make_external_http_tool("deploy.prod", "");
        tool.transport = ToolTransport::Builtin;
        tool.default_effect = PolicyEffect::Deny;
        tool.enabled = true;
        store.upsert_tool(tool).unwrap();

        store
            .create_project(Project {
                id: "proj-trusted".into(),
                name: "Trusted".into(),
                description: String::new(),
                category: "app".into(),
                status: ProjectStatus::Active,
                workspace_seed: None,
                default_host_id: None,
                default_infra_id: None,
                infra_bindings: Vec::new(),
                allowed_capabilities: Vec::new(),
                resources: Vec::new(),
                metadata: Default::default(),
                created_at: now,
                updated_at: now,
            })
            .unwrap();

        // ONLY an Allow rule for project:proj-trusted (no Deny rules at all!)
        store
            .upsert_permission_rule(PermissionRule {
                id: "allow-proj-trusted".into(),
                subject: "project:proj-trusted".into(),
                capability: "deploy.prod".into(),
                effect: PolicyEffect::Allow,
                expires_at: None,
                reason: "trusted project only".into(),
            })
            .unwrap();

        // Unbound entity (even if created via unprivileged upsert trying to set parent_id)
        store
            .upsert_entity(UpsertEntityRequest {
                id: Some("agent-unbound-spoof".into()),
                kind: EntityKind::Agent,
                name: "Unbound Spoofer".into(),
                status: EntityStatus::Active,
                parent_id: Some("proj-trusted".into()),
                labels: Default::default(),
                attributes: json!({}),
            })
            .unwrap();

        // 1. Unbound entity claiming project_id = "proj-trusted" MUST be denied
        let unbound_spoof = bridge
            .invoke(ToolInvokeRequest {
                tool_name: "deploy.prod".into(),
                requester_entity_id: Some("agent-unbound-spoof".into()),
                project_id: Some("proj-trusted".into()),
                args: json!({}),
                metadata: Default::default(),
            })
            .await;
        assert!(matches!(unbound_spoof, Err(ToolBridgeError::PolicyDenied(_))));

        // 2. Anonymous caller claiming project_id = "proj-trusted" MUST be denied
        let anon_spoof = bridge
            .invoke(ToolInvokeRequest {
                tool_name: "deploy.prod".into(),
                requester_entity_id: None,
                project_id: Some("proj-trusted".into()),
                args: json!({}),
                metadata: Default::default(),
            })
            .await;
        assert!(matches!(anon_spoof, Err(ToolBridgeError::PolicyDenied(_))));

        // 3. Legitimately privileged-bound entity succeeds
        store
            .upsert_entity_privileged(UpsertEntityRequest {
                id: Some("agent-legit".into()),
                kind: EntityKind::Agent,
                name: "Legit".into(),
                status: EntityStatus::Active,
                parent_id: Some("proj-trusted".into()),
                labels: Default::default(),
                attributes: json!({}),
            })
            .unwrap();
        let legit = bridge
            .invoke(ToolInvokeRequest {
                tool_name: "deploy.prod".into(),
                requester_entity_id: Some("agent-legit".into()),
                project_id: Some("proj-trusted".into()),
                args: json!({}),
                metadata: Default::default(),
            })
            .await
            .unwrap();
        assert!(legit.ok);
    }

    #[tokio::test]
    async fn crt_r5_m2_disabled_overwrite_expires_prior_grants_clamps_timeout_and_kills_oversized_exec() {
        let store = Store::open_in_memory().unwrap();
        let bridge = ToolsBridge::new(store.clone(), None);

        // 1. Register disabled external tool with extreme timeout -> clamped to MAX_TOOL_TIMEOUT_MS
        let mut v1 = make_external_http_tool("ext.swap", "http://127.0.0.1:9111");
        v1.provider_id = "prov-1".into();
        v1.timeout_ms = 999_999_999;
        let saved_v1 = bridge.register_external_tool(v1).unwrap();
        assert_eq!(saved_v1.timeout_ms, MAX_TOOL_TIMEOUT_MS);

        let pending_v1 = store.list_approvals(true).unwrap();
        assert_eq!(pending_v1.len(), 1);
        let first_card_id = pending_v1[0].id.clone();
        assert_eq!(pending_v1[0].preview["endpoint"], "http://127.0.0.1:9111");

        // 2. Overwrite disabled tool with tiny timeout & different endpoint -> prior card expires!
        let mut v2 = make_external_http_tool("ext.swap", "http://127.0.0.1:9222");
        v2.provider_id = "prov-1".into();
        v2.timeout_ms = 50;
        let saved_v2 = bridge.register_external_tool(v2).unwrap();
        assert_eq!(saved_v2.timeout_ms, MIN_TOOL_TIMEOUT_MS);

        let old_card = store.get_approval(&first_card_id).unwrap();
        assert_eq!(old_card.status, ApprovalStatus::Expired);

        let pending_v2 = store.list_approvals(true).unwrap();
        assert_eq!(pending_v2.len(), 1);
        assert_ne!(pending_v2[0].id, first_card_id);
        assert_eq!(pending_v2[0].preview["endpoint"], "http://127.0.0.1:9222");

        // 3. Exec child exceeding MAX_TOOL_RESPONSE_BYTES is killed immediately (not waiting 60s timeout)
        let mut spam_tool = make_external_http_tool("exec.spam", "/bin/sh");
        spam_tool.transport = ToolTransport::Exec;
        spam_tool.args = vec![
            "-c".into(),
            "head -c 5242880 /dev/zero; sleep 30".into(),
        ];
        spam_tool.timeout_ms = 60_000;
        spam_tool.enabled = true;
        spam_tool.default_effect = PolicyEffect::Deny;
        store.upsert_tool(spam_tool).unwrap();

        let started = std::time::Instant::now();
        let err = bridge
            .execute_approved_tool("exec.spam", json!({}), Some("op".into()))
            .await;
        let elapsed = started.elapsed();
        assert!(matches!(err, Err(ToolBridgeError::Transport(_))));
        assert!(
            elapsed < Duration::from_secs(5),
            "oversized exec child should be killed immediately, took {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn crt_r5_l2_approved_tool_forwards_effective_project_id_and_case_insensitive_role() {
        use metrodeck_protocol::{EntityStatus, Project, ProjectStatus, UpsertEntityRequest};

        struct CaptureDelegate;
        #[async_trait]
        impl BuiltinToolDelegate for CaptureDelegate {
            async fn execute(
                &self,
                _tool: &ToolDefinition,
                req: &ToolInvokeRequest,
            ) -> Option<Result<Value, ToolBridgeError>> {
                Some(Ok(json!({ "captured_project_id": req.project_id })))
            }
        }

        let store = Store::open_in_memory().unwrap();
        let bridge = ToolsBridge::new(store.clone(), None)
            .with_builtin_delegate(Arc::new(CaptureDelegate));
        let now = Utc::now();

        let mut tool = make_external_http_tool("capture.proj", "");
        tool.transport = ToolTransport::Builtin;
        tool.default_effect = PolicyEffect::Deny;
        tool.enabled = true;
        store.upsert_tool(tool).unwrap();

        store
            .create_project(Project {
                id: "proj-canon".into(),
                name: "Canon".into(),
                description: String::new(),
                category: "app".into(),
                status: ProjectStatus::Active,
                workspace_seed: None,
                default_host_id: None,
                default_infra_id: None,
                infra_bindings: Vec::new(),
                allowed_capabilities: Vec::new(),
                resources: Vec::new(),
                metadata: Default::default(),
                created_at: now,
                updated_at: now,
            })
            .unwrap();

        // Bound entity: passing project_id = None forwards canonical "proj-canon" to tool & audit event
        store
            .upsert_entity_privileged(UpsertEntityRequest {
                id: Some("ent-bound".into()),
                kind: EntityKind::Agent,
                name: "Bound".into(),
                status: EntityStatus::Active,
                parent_id: Some("proj-canon".into()),
                labels: Default::default(),
                attributes: json!({}),
            })
            .unwrap();

        let res = bridge
            .execute_approved_tool_scoped(
                "capture.proj",
                json!({}),
                Some("op".into()),
                Some("ent-bound"),
                None,
            )
            .await
            .unwrap();
        assert_eq!(res["captured_project_id"], "proj-canon");
        let events = store.list_events_for_entity("ent-bound", 10).unwrap();
        let exec_ev = events
            .iter()
            .rev()
            .find(|e| e.event_type == "tool.executed_approved")
            .expect("audit event");
        assert_eq!(exec_ev.project_id.as_deref(), Some("proj-canon"));

        // Unbound entity passing fake project_id forwards None to tool & audit event
        store
            .upsert_entity(UpsertEntityRequest {
                id: Some("ent-unbound".into()),
                kind: EntityKind::Agent,
                name: "Unbound".into(),
                status: EntityStatus::Active,
                parent_id: None,
                labels: Default::default(),
                attributes: json!({}),
            })
            .unwrap();
        let res_unbound = bridge
            .execute_approved_tool_scoped(
                "capture.proj",
                json!({}),
                Some("op".into()),
                Some("ent-unbound"),
                Some("proj-spoofed"),
            )
            .await
            .unwrap();
        assert!(res_unbound["captured_project_id"].is_null());
        let events_u = store.list_events_for_entity("ent-unbound", 10).unwrap();
        let exec_ev_u = events_u
            .iter()
            .rev()
            .find(|e| e.event_type == "tool.executed_approved")
            .expect("audit event");
        assert_eq!(exec_ev_u.project_id, None);

        // Case-insensitive "ROLE" in labels and "Role" in attributes match role:intern Deny rule
        let mut upper_labels = BTreeMap::new();
        upper_labels.insert("ROLE".into(), "intern".into());
        store
            .upsert_entity_privileged(UpsertEntityRequest {
                id: Some("ent-upper-role".into()),
                kind: EntityKind::Agent,
                name: "Upper Role".into(),
                status: EntityStatus::Active,
                parent_id: None,
                labels: upper_labels,
                attributes: json!({}),
            })
            .unwrap();
        store
            .upsert_entity_privileged(UpsertEntityRequest {
                id: Some("ent-attr-role".into()),
                kind: EntityKind::Agent,
                name: "Attr Role".into(),
                status: EntityStatus::Active,
                parent_id: None,
                labels: Default::default(),
                attributes: json!({ "Role": "intern" }),
            })
            .unwrap();
        store
            .upsert_permission_rule(PermissionRule {
                id: "deny-intern-capture".into(),
                subject: "role:intern".into(),
                capability: "capture.proj".into(),
                effect: PolicyEffect::Deny,
                expires_at: None,
                reason: "intern denied".into(),
            })
            .unwrap();

        for ent_id in ["ent-upper-role", "ent-attr-role"] {
            assert!(matches!(
                bridge
                    .execute_approved_tool_scoped(
                        "capture.proj",
                        json!({}),
                        Some("op".into()),
                        Some(ent_id),
                        None,
                    )
                    .await,
                Err(ToolBridgeError::PolicyDenied(_))
            ));
        }
    }

    #[tokio::test]
    async fn ui_r6_h1_invoke_clears_spoofed_project_id_and_rejects_mismatched_args_project_id() {
        use metrodeck_protocol::{EntityStatus, Project, ProjectStatus, UpsertEntityRequest};

        struct CaptureDelegate;
        #[async_trait]
        impl BuiltinToolDelegate for CaptureDelegate {
            async fn execute(
                &self,
                _tool: &ToolDefinition,
                req: &ToolInvokeRequest,
            ) -> Option<Result<Value, ToolBridgeError>> {
                Some(Ok(json!({ "captured_project_id": req.project_id })))
            }
        }

        let store = Store::open_in_memory().unwrap();
        let bridge = ToolsBridge::new(store.clone(), None)
            .with_builtin_delegate(Arc::new(CaptureDelegate));
        let now = Utc::now();

        let mut tool = make_external_http_tool("git.status", "");
        tool.transport = ToolTransport::Builtin;
        tool.default_effect = PolicyEffect::Allow;
        tool.enabled = true;
        store.upsert_tool(tool).unwrap();

        for pid in ["proj-a", "proj-b"] {
            store
                .create_project(Project {
                    id: pid.into(),
                    name: pid.into(),
                    description: String::new(),
                    category: "app".into(),
                    status: ProjectStatus::Active,
                    workspace_seed: None,
                    default_host_id: None,
                    default_infra_id: None,
                    infra_bindings: Vec::new(),
                    allowed_capabilities: Vec::new(),
                    resources: Vec::new(),
                    metadata: Default::default(),
                    created_at: now,
                    updated_at: now,
                })
                .unwrap();
        }

        store
            .upsert_entity_privileged(UpsertEntityRequest {
                id: Some("agent-a".into()),
                kind: EntityKind::Agent,
                name: "Agent A".into(),
                status: EntityStatus::Active,
                parent_id: Some("proj-a".into()),
                labels: Default::default(),
                attributes: json!({}),
            })
            .unwrap();
        store
            .upsert_entity(UpsertEntityRequest {
                id: Some("agent-unbound".into()),
                kind: EntityKind::Agent,
                name: "Unbound".into(),
                status: EntityStatus::Active,
                parent_id: None,
                labels: Default::default(),
                attributes: json!({}),
            })
            .unwrap();

        // 1. Bound agent passing mismatched args.project_id -> PolicyDenied
        let cross_proj = bridge
            .invoke(ToolInvokeRequest {
                tool_name: "git.status".into(),
                requester_entity_id: Some("agent-a".into()),
                project_id: Some("proj-a".into()),
                args: json!({ "project_id": "proj-b" }),
                metadata: Default::default(),
            })
            .await;
        assert!(matches!(cross_proj, Err(ToolBridgeError::PolicyDenied(_))));

        // 2. Unbound agent passing conflicting req.project_id and args.project_id -> PolicyDenied
        let unbound_conflict = bridge
            .invoke(ToolInvokeRequest {
                tool_name: "git.status".into(),
                requester_entity_id: Some("agent-unbound".into()),
                project_id: Some("proj-a".into()),
                args: json!({ "project_id": "proj-b" }),
                metadata: Default::default(),
            })
            .await;
        assert!(matches!(unbound_conflict, Err(ToolBridgeError::PolicyDenied(_))));

        // 3. Unbound agent passing spoofed req.project_id (no args.project_id) -> req.project_id cleared to None
        let unbound_req = bridge
            .invoke(ToolInvokeRequest {
                tool_name: "git.status".into(),
                requester_entity_id: Some("agent-unbound".into()),
                project_id: Some("proj-b".into()),
                args: json!({}),
                metadata: Default::default(),
            })
            .await
            .unwrap();
        assert!(unbound_req.result.unwrap()["captured_project_id"].is_null());

        // 4. Direct operator call (no requester_entity_id) with global Allow and no project Deny -> preserves project_id
        let operator_call = bridge
            .invoke(ToolInvokeRequest {
                tool_name: "git.status".into(),
                requester_entity_id: None,
                project_id: Some("proj-b".into()),
                args: json!({}),
                metadata: Default::default(),
            })
            .await
            .unwrap();
        assert_eq!(operator_call.result.unwrap()["captured_project_id"], "proj-b");

        // 5. Bound agent with matching args.project_id -> succeeds with canonical project_id
        let matching = bridge
            .invoke(ToolInvokeRequest {
                tool_name: "git.status".into(),
                requester_entity_id: Some("agent-a".into()),
                project_id: None,
                args: json!({ "project_id": "proj-a" }),
                metadata: Default::default(),
            })
            .await
            .unwrap();
        assert_eq!(matching.result.unwrap()["captured_project_id"], "proj-a");
    }
}
