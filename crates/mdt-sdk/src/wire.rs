use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Transport used by `metrodeck` to invoke an external tool provider.
/// Wire-compatible with `metrodeck_protocol::ToolTransport`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolTransport {
    Http,
    Unix,
    Exec,
    Builtin,
}

/// Core policy decision for tool invocation.
/// `metrodeck` is strictly least-permissible by default (`Deny`).
/// Wire-compatible with `metrodeck_protocol::PolicyEffect`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyEffect {
    #[default]
    Deny,
    RequireApproval,
    Allow,
}

/// Permissions a tool declares it needs in `lock-ai` or `metrodeck` to function.
/// Wire-compatible with `metrodeck_protocol::DeclaredToolPermissions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclaredPermissions {
    /// Capabilities to expose inside `lock-ai` sandboxes when explicitly enabled.
    #[serde(default)]
    pub lockai_capabilities: Vec<String>,
    /// Domains the tool's host-side process or sandbox needs allowlisted.
    #[serde(default)]
    pub required_domains: Vec<String>,
    /// Named host-side secrets referenced by the tool (never exposed to sandboxes).
    #[serde(default)]
    pub required_secrets: Vec<String>,
    /// Whether enabling these permissions requires human operator opt-in (defaults to `true`).
    #[serde(default = "default_true")]
    pub requires_operator_opt_in: bool,
}

impl Default for DeclaredPermissions {
    fn default() -> Self {
        Self {
            lockai_capabilities: Vec::new(),
            required_domains: Vec::new(),
            required_secrets: Vec::new(),
            requires_operator_opt_in: true,
        }
    }
}

fn default_true() -> bool {
    true
}

/// Optional 2-phase human-review contract for high-impact tools.
/// Wire-compatible with `metrodeck_protocol::ReviewWorkflowSpec`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewWorkflow {
    /// Follow-up tool executed on the trusted host after human approval (e.g., `invoice.send`).
    pub follow_up_tool: String,
    /// Title for the mobile review card (e.g., `"Review & Send Invoice"`).
    pub review_title: String,
    /// Notification priority (`normal`, `high`, `urgent`).
    #[serde(default = "default_high")]
    pub notify_priority: String,
}

fn default_high() -> String {
    "high".to_string()
}

/// Explicit compatibility contract declared by a tool provider stating which
/// MetroDeck daemon versions, protocol version, and APIs it uses.
/// Wire-compatible with `metrodeck_protocol::CompatibilityRequirements`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompatibilityRequirements {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_daemon_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_daemon_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<u32>,
    #[serde(default)]
    pub uses_apis: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_sdk_version: Option<String>,
}

/// Tool manifest registered with `metrodeck` via `POST /api/v1/tools`.
/// Wire-compatible with `metrodeck_protocol::ToolDefinition`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolManifest {
    /// Canonical tool name, e.g. `"invoice.create_draft"`, `"invoice.send"`, `"stt.transcribe"`.
    pub name: String,
    /// Owning provider/package ID, e.g. `"metrodeck-tools-invoice"`.
    pub provider_id: String,
    #[serde(default = "default_manifest_version")]
    pub version: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub args_hint: String,
    pub transport: ToolTransport,
    /// HTTP base URL (e.g. `http://127.0.0.1:7830`), Unix socket path, or executable path.
    #[serde(default)]
    pub endpoint: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_token: Option<String>,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    /// Default policy effect for invoking this tool (`Deny` recommended for least-privilege).
    #[serde(default)]
    pub default_effect: PolicyEffect,
    /// Whether this tool may be exposed to `lock-ai` sandboxes via the `metrodeck` SPI bridge.
    #[serde(default)]
    pub expose_to_lockai: bool,
    /// Required permissions declared by this tool.
    #[serde(default)]
    pub declared_permissions: DeclaredPermissions,
    /// Optional 2-phase human review workflow (e.g. draft -> phone review -> send).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_workflow: Option<ReviewWorkflow>,
    /// Declared MetroDeck daemon version, protocol, and API surface requirements.
    #[serde(default)]
    pub compatibility: CompatibilityRequirements,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    #[serde(default = "Utc::now")]
    pub registered_at: DateTime<Utc>,
}

fn default_manifest_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

fn default_timeout_ms() -> u64 {
    15_000
}

/// Payload sent by `metrodeck` to `POST <endpoint>/invoke` when invoking an HTTP tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InvokeRequest {
    pub tool: String,
    #[serde(default)]
    pub requester_entity_id: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub args: Value,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

/// Response returned by an HTTP tool provider from `POST <endpoint>/invoke`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InvokeResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl InvokeResponse {
    pub fn ok(result: Value) -> Self {
        Self {
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            result: None,
            error: Some(message.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tool_manifest_matches_ae_protocol_wire_format() {
        let manifest = ToolManifest {
            name: "invoice.create_draft".into(),
            provider_id: "metrodeck-tools-invoice".into(),
            version: "0.2.1".into(),
            category: "finance".into(),
            description: "Create a draft invoice for phone review".into(),
            args_hint: "{ client, amount, currency, memo }".into(),
            transport: ToolTransport::Http,
            endpoint: "http://127.0.0.1:7830".into(),
            args: vec![],
            auth_token: None,
            timeout_ms: 15_000,
            default_effect: PolicyEffect::Deny,
            expose_to_lockai: true,
            declared_permissions: DeclaredPermissions {
                lockai_capabilities: vec!["invoice.create_draft".into()],
                required_domains: vec![],
                required_secrets: vec![],
                requires_operator_opt_in: true,
            },
            review_workflow: Some(ReviewWorkflow {
                follow_up_tool: "invoice.send".into(),
                review_title: "Review & Send Invoice".into(),
                notify_priority: "high".into(),
            }),
            compatibility: CompatibilityRequirements {
                min_daemon_version: Some("0.2.0".into()),
                max_daemon_version: None,
                protocol_version: Some(1),
                uses_apis: vec![
                    "daemon.protocol.v1".into(),
                    "tools.http.invoke.v1".into(),
                    "api.approvals.two_phase.v1".into(),
                ],
                min_sdk_version: Some("0.2.0".into()),
            },
            enabled: true,
            metadata: BTreeMap::new(),
            registered_at: Utc::now(),
        };

        let encoded = serde_json::to_value(&manifest).expect("serialize manifest");
        assert_eq!(encoded["name"], "invoice.create_draft");
        assert_eq!(encoded["transport"], "http");
        assert_eq!(encoded["default_effect"], "deny");
        assert_eq!(encoded["expose_to_lockai"], true);
        assert_eq!(
            encoded["declared_permissions"]["requires_operator_opt_in"],
            true
        );
        assert_eq!(
            encoded["review_workflow"]["follow_up_tool"],
            "invoice.send"
        );
        assert_eq!(
            encoded["review_workflow"]["review_title"],
            "Review & Send Invoice"
        );
        assert!(encoded.get("auth_token").is_none());

        let roundtrip: ToolManifest =
            serde_json::from_value(encoded).expect("deserialize manifest");
        assert_eq!(roundtrip.name, manifest.name);
        assert_eq!(roundtrip.default_effect, PolicyEffect::Deny);
    }

    #[test]
    fn invoke_request_and_response_wire_format() {
        let raw = json!({
            "tool": "invoice.send",
            "requester_entity_id": "ent_123",
            "project_id": "prj_456",
            "args": { "draft_id": "INV-1234" },
            "metadata": { "approved_by": "operator@phone" }
        });
        let req: InvokeRequest = serde_json::from_value(raw).expect("parse invoke request");
        assert_eq!(req.tool, "invoice.send");
        assert_eq!(req.requester_entity_id.as_deref(), Some("ent_123"));
        assert_eq!(
            req.metadata.get("approved_by").map(String::as_str),
            Some("operator@phone")
        );

        let resp = InvokeResponse::ok(json!({ "status": "sent" }));
        let resp_val = serde_json::to_value(&resp).expect("serialize response");
        assert_eq!(resp_val, json!({ "ok": true, "result": { "status": "sent" } }));
    }
}
