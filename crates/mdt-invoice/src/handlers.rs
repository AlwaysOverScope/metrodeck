use mdt_sdk::{
    CompatibilityRequirements, DeclaredPermissions, InvokeRequest, InvokeResponse, PolicyEffect,
    ReviewWorkflow, ToolManifest, ToolTransport, build_safe_http_client, health_router,
    read_response_text_capped, validate_outbound_url, verify_bearer_token,
    verify_bearer_token_strict,
};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use chrono::Utc;
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;
use tower_http::trace::TraceLayer;
use tracing::{info, warn};
use uuid::Uuid;

use crate::render::{render_preview_text, render_receipt_markdown, sanitize_plain_text};
use crate::store::{
    ClaimSendError, InvoiceLedger, InvoiceRecord, InvoiceStatus, LineItem, round_currency,
};

pub const DEFAULT_BIND: &str = "127.0.0.1:7830";
pub const DEFAULT_ENDPOINT: &str = "http://127.0.0.1:7830";
pub const PROVIDER_ID: &str = "metrodeck-tools-invoice";

const MAX_LINE_ITEMS: usize = 100;
const MAX_CLIENT_LEN: usize = 200;
const MAX_EMAIL_LEN: usize = 254;
const MAX_MEMO_LEN: usize = 2000;
const MAX_LINE_DESC_LEN: usize = 500;
const MAX_WEBHOOK_RESPONSE_BYTES: usize = 256 * 1024;

/// Host-side runtime configuration for `mdt-invoice`.
///
/// External API credentials (`webhook_url`, `webhook_api_key`) live strictly on the trusted host
/// and are never exposed inside `lock-ai` agent sandboxes.
#[derive(Debug, Clone, Default)]
pub struct InvoiceServiceConfig {
    /// Optional bearer token expected on `POST /invoke` calls from `metrodeck`.
    pub auth_token: Option<String>,
    /// Optional external invoicing webhook URL (`INVOICE_WEBHOOK_URL`).
    pub webhook_url: Option<String>,
    /// Optional bearer API key for the external invoicing webhook (`INVOICE_API_KEY`).
    pub webhook_api_key: Option<String>,
    /// Explicit opt-in (`--insecure-no-auth`) allowing `invoice.send` over loopback without a
    /// configured bearer `auth_token`. Defaults to `false` (fail-closed).
    pub allow_insecure_no_auth: bool,
}

impl InvoiceServiceConfig {
    /// Populate external webhook settings from host environment variables.
    pub fn from_env(auth_token: Option<String>) -> Self {
        let webhook_url = std::env::var("INVOICE_WEBHOOK_URL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let webhook_api_key = std::env::var("INVOICE_API_KEY")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        Self {
            auth_token,
            webhook_url,
            webhook_api_key,
            allow_insecure_no_auth: false,
        }
    }
}

/// Shared Axum state for `mdt-invoice`.
#[derive(Clone)]
pub struct InvoiceAppState {
    pub ledger: InvoiceLedger,
    pub config: InvoiceServiceConfig,
    pub http: Client,
    pub http_loopback: Client,
}

impl InvoiceAppState {
    pub fn new(ledger: InvoiceLedger, config: InvoiceServiceConfig) -> Self {
        let http = build_safe_http_client(Duration::from_secs(15), false)
            .expect("build invoice webhook HTTP client");
        let http_loopback = build_safe_http_client(Duration::from_secs(15), true)
            .expect("build invoice loopback webhook HTTP client");
        Self {
            ledger,
            config,
            http,
            http_loopback,
        }
    }
}

/// Build the Axum router exposing `GET /health` and `POST /invoke`.
pub fn build_router(state: InvoiceAppState) -> Router {
    Router::new()
        .route("/invoke", post(handle_invoke))
        .with_state(state)
        .merge(health_router("mdt-invoice", env!("CARGO_PKG_VERSION")))
        .layer(TraceLayer::new_for_http())
}

/// Canonical `ToolManifest`s registered with `metrodeck` for the invoice provider.
pub fn default_manifests(endpoint: &str) -> Vec<ToolManifest> {
    let endpoint = endpoint.trim_end_matches('/').to_string();
    let now = Utc::now();

    let base_compat = |extra_apis: &[&str]| {
        let mut uses_apis = vec![
            "daemon.protocol.v1".to_string(),
            "tools.http.invoke.v1".to_string(),
        ];
        for api in extra_apis {
            uses_apis.push((*api).to_string());
        }
        CompatibilityRequirements {
            min_daemon_version: Some("0.2.0".into()),
            max_daemon_version: None,
            protocol_version: Some(1),
            uses_apis,
            min_sdk_version: Some(env!("CARGO_PKG_VERSION").into()),
        }
    };

    vec![
        ToolManifest {
            name: "invoice.create_draft".into(),
            provider_id: PROVIDER_ID.into(),
            version: env!("CARGO_PKG_VERSION").into(),
            category: "finance".into(),
            description: "Draft a client invoice in the local SQLite ledger and trigger a 2-phase human review notification on the operator's phone before sending.".into(),
            args_hint: "{ client: string, recipient_email?: string, line_items?: [{ description, quantity, unit_price }], amount?: number, tax_rate?: number, currency?: \"USD\", memo?: string }".into(),
            transport: ToolTransport::Http,
            endpoint: endpoint.clone(),
            args: Vec::new(),
            auth_token: None,
            timeout_ms: 15_000,
            default_effect: PolicyEffect::Deny,
            expose_to_lockai: true,
            declared_permissions: DeclaredPermissions {
                lockai_capabilities: vec!["invoice.create_draft".into()],
                required_domains: Vec::new(),
                required_secrets: Vec::new(),
                requires_operator_opt_in: true,
            },
            review_workflow: Some(ReviewWorkflow {
                follow_up_tool: "invoice.send".into(),
                review_title: "Review & Send Invoice".into(),
                notify_priority: "high".into(),
            }),
            compatibility: base_compat(&["api.approvals.two_phase.v1", "tools.lockai_spi.v1"]),
            enabled: true,
            metadata: BTreeMap::from([("phase".into(), "draft".into())]),
            registered_at: now,
        },
        ToolManifest {
            name: "invoice.send".into(),
            provider_id: PROVIDER_ID.into(),
            version: env!("CARGO_PKG_VERSION").into(),
            category: "finance".into(),
            description: "Finalize and send a reviewed invoice draft on the trusted host (never exposed directly to lock-ai sandboxes).".into(),
            args_hint: "{ draft_id: string, recipient_email?: string, memo?: string }".into(),
            transport: ToolTransport::Http,
            endpoint: endpoint.clone(),
            args: Vec::new(),
            auth_token: None,
            timeout_ms: 20_000,
            default_effect: PolicyEffect::Deny,
            expose_to_lockai: false,
            declared_permissions: DeclaredPermissions {
                lockai_capabilities: Vec::new(),
                required_domains: Vec::new(),
                required_secrets: vec!["INVOICE_API_KEY".into()],
                requires_operator_opt_in: true,
            },
            review_workflow: None,
            compatibility: base_compat(&["api.approvals.two_phase.v1", "api.vault.extensions.v1"]),
            enabled: true,
            metadata: BTreeMap::from([("phase".into(), "commit".into())]),
            registered_at: now,
        },
        ToolManifest {
            name: "invoice.list".into(),
            provider_id: PROVIDER_ID.into(),
            version: env!("CARGO_PKG_VERSION").into(),
            category: "finance".into(),
            description: "List drafted and sent invoices from the local SQLite ledger.".into(),
            args_hint: "{ status?: \"draft\" | \"sent\", limit?: number }".into(),
            transport: ToolTransport::Http,
            endpoint: endpoint.clone(),
            args: Vec::new(),
            auth_token: None,
            timeout_ms: 10_000,
            default_effect: PolicyEffect::Deny,
            expose_to_lockai: false,
            declared_permissions: DeclaredPermissions::default(),
            review_workflow: None,
            compatibility: base_compat(&[]),
            enabled: true,
            metadata: BTreeMap::new(),
            registered_at: now,
        },
        ToolManifest {
            name: "invoice.get".into(),
            provider_id: PROVIDER_ID.into(),
            version: env!("CARGO_PKG_VERSION").into(),
            category: "finance".into(),
            description: "Retrieve a single invoice draft or sent receipt by draft_id.".into(),
            args_hint: "{ draft_id: string }".into(),
            transport: ToolTransport::Http,
            endpoint,
            args: Vec::new(),
            auth_token: None,
            timeout_ms: 10_000,
            default_effect: PolicyEffect::Deny,
            expose_to_lockai: false,
            declared_permissions: DeclaredPermissions::default(),
            review_workflow: None,
            compatibility: base_compat(&[]),
            enabled: true,
            metadata: BTreeMap::new(),
            registered_at: now,
        },
    ]
}

async fn handle_invoke(
    State(state): State<InvoiceAppState>,
    headers: HeaderMap,
    Json(req): Json<InvokeRequest>,
) -> (StatusCode, Json<InvokeResponse>) {
    if let Err((status, _)) = verify_bearer_token(&headers, state.config.auth_token.as_deref()) {
        return (
            status,
            Json(InvokeResponse::err("missing or invalid bearer token")),
        );
    }

    match req.tool.as_str() {
        "invoice.create_draft" => handle_create_draft(&state, &req),
        "invoice.send" => {
            if !state.config.allow_insecure_no_auth
                && verify_bearer_token_strict(&headers, state.config.auth_token.as_deref()).is_err()
            {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(InvokeResponse::err(
                        "invoice.send requires a configured bearer auth token (or explicit --insecure-no-auth)",
                    )),
                );
            }
            handle_send(&state, &req).await
        }
        "invoice.list" => handle_list(&state, &req),
        "invoice.get" => handle_get(&state, &req),
        unknown => (
            StatusCode::NOT_FOUND,
            Json(InvokeResponse::err(format!(
                "unsupported invoice tool '{unknown}'"
            ))),
        ),
    }
}

#[derive(Debug, Deserialize)]
struct CreateDraftArgs {
    client: String,
    #[serde(default)]
    recipient_email: String,
    #[serde(default)]
    line_items: Vec<LineItem>,
    #[serde(default)]
    amount: Option<f64>,
    #[serde(default)]
    tax: Option<f64>,
    #[serde(default)]
    tax_rate: Option<f64>,
    #[serde(default = "default_currency")]
    currency: String,
    #[serde(default)]
    memo: String,
}

fn default_currency() -> String {
    "USD".to_string()
}

fn handle_create_draft(
    state: &InvoiceAppState,
    req: &InvokeRequest,
) -> (StatusCode, Json<InvokeResponse>) {
    let args: CreateDraftArgs = match serde_json::from_value(req.args.clone()) {
        Ok(a) => a,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(InvokeResponse::err(format!(
                    "invalid invoice.create_draft args: {e}"
                ))),
            );
        }
    };

    let client = args.client.trim();
    if client.is_empty() || client.len() > MAX_CLIENT_LEN {
        return (
            StatusCode::BAD_REQUEST,
            Json(InvokeResponse::err(format!(
                "'client' must be non-empty and at most {MAX_CLIENT_LEN} bytes"
            ))),
        );
    }

    let recipient_email = args.recipient_email.trim().to_string();
    if !recipient_email.is_empty()
        && (recipient_email.len() > MAX_EMAIL_LEN || !is_plausible_email(&recipient_email))
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(InvokeResponse::err(format!(
                "invalid 'recipient_email': '{recipient_email}'"
            ))),
        );
    }

    let currency = args.currency.trim().to_uppercase();
    if currency.len() < 3 || currency.len() > 6 || !currency.chars().all(|c| c.is_ascii_alphabetic())
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(InvokeResponse::err(format!(
                "invalid 'currency': '{}'",
                args.currency
            ))),
        );
    }

    let memo = args.memo.trim().to_string();
    if memo.len() > MAX_MEMO_LEN {
        return (
            StatusCode::BAD_REQUEST,
            Json(InvokeResponse::err(format!(
                "'memo' exceeds maximum length of {MAX_MEMO_LEN} bytes"
            ))),
        );
    }
    let line_items = if !args.line_items.is_empty() {
        if args.line_items.len() > MAX_LINE_ITEMS {
            return (
                StatusCode::BAD_REQUEST,
                Json(InvokeResponse::err(format!(
                    "'line_items' exceeds maximum count of {MAX_LINE_ITEMS}"
                ))),
            );
        }
        for (idx, item) in args.line_items.iter().enumerate() {
            let desc_trimmed = item.description.trim();
            if desc_trimmed.is_empty() || desc_trimmed.len() > MAX_LINE_DESC_LEN {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(InvokeResponse::err(format!(
                        "line_items[{idx}].description must be non-empty and at most {MAX_LINE_DESC_LEN} bytes"
                    ))),
                );
            }
            if !item.quantity.is_finite() || item.quantity <= 0.0 {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(InvokeResponse::err(format!(
                        "line_items[{idx}].quantity must be positive"
                    ))),
                );
            }
            if !item.unit_price.is_finite() || item.unit_price < 0.0 {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(InvokeResponse::err(format!(
                        "line_items[{idx}].unit_price must be non-negative"
                    ))),
                );
            }
            if !item.line_total().is_finite() {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(InvokeResponse::err(format!(
                        "line_items[{idx}] total overflows finite numeric range"
                    ))),
                );
            }
        }
        args.line_items
    } else if let Some(amount) = args.amount {
        if !amount.is_finite() || amount <= 0.0 {
            return (
                StatusCode::BAD_REQUEST,
                Json(InvokeResponse::err("'amount' must be a positive number")),
            );
        }
        let desc = if memo.is_empty() {
            "Professional services".to_string()
        } else {
            memo.chars().take(MAX_LINE_DESC_LEN).collect()
        };
        vec![LineItem {
            description: desc,
            quantity: 1.0,
            unit_price: round_currency(amount),
        }]
    } else {
        return (
            StatusCode::BAD_REQUEST,
            Json(InvokeResponse::err(
                "provide either non-empty 'line_items' or a positive 'amount'",
            )),
        );
    };

    let subtotal = round_currency(line_items.iter().map(LineItem::line_total).sum());
    let tax = if let Some(explicit_tax) = args.tax {
        if !explicit_tax.is_finite() || explicit_tax < 0.0 {
            return (
                StatusCode::BAD_REQUEST,
                Json(InvokeResponse::err("'tax' must be non-negative")),
            );
        }
        round_currency(explicit_tax)
    } else if let Some(rate) = args.tax_rate {
        if !rate.is_finite() || !(0.0..=1.0).contains(&rate) {
            return (
                StatusCode::BAD_REQUEST,
                Json(InvokeResponse::err(
                    "'tax_rate' must be a fraction between 0.0 and 1.0",
                )),
            );
        }
        round_currency(subtotal * rate)
    } else {
        0.0
    };
    let total = round_currency(subtotal + tax);
    if !(subtotal.is_finite() && tax.is_finite() && total.is_finite()) {
        return (
            StatusCode::BAD_REQUEST,
            Json(InvokeResponse::err(
                "invoice subtotal, tax, and total must all be finite numbers",
            )),
        );
    }

    let draft_id = format!(
        "INV-{}",
        &Uuid::new_v4().simple().to_string()[..12].to_uppercase()
    );
    let now = Utc::now();

    let record = InvoiceRecord {
        draft_id: draft_id.clone(),
        client: client.to_string(),
        recipient_email: recipient_email.clone(),
        line_items: line_items.clone(),
        subtotal,
        tax,
        total,
        currency: currency.clone(),
        memo: memo.clone(),
        status: InvoiceStatus::Draft,
        approved_by: None,
        created_at: now,
        sent_at: None,
    };

    if let Err(e) = state.ledger.insert_draft(&record) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(InvokeResponse::err(format!("failed to persist draft: {e}"))),
        );
    }

    let safe_client = sanitize_plain_text(client);
    let safe_memo = sanitize_plain_text(&memo);
    let safe_draft_id = sanitize_plain_text(&draft_id);
    let safe_currency = sanitize_plain_text(&currency);
    let summary = if safe_memo.is_empty() {
        format!("Invoice {safe_draft_id} for {safe_client}: {total:.2} {safe_currency}")
    } else {
        format!("Invoice {safe_draft_id} for {safe_client}: {total:.2} {safe_currency} ({safe_memo})")
    };
    let preview_text = render_preview_text(&record);
    let preview_markdown = render_receipt_markdown(&record);

    info!(
        draft_id = %draft_id,
        client = %client,
        total = total,
        currency = %currency,
        "persisted invoice draft"
    );

    // `summary` and `follow_up_args` plug directly into `metrodeck`'s 2-phase `review_workflow`
    // so the operator receives a rich phone notification and one-tap Approve -> `invoice.send`.
    let result = json!({
        "draft_id": draft_id,
        "status": "draft",
        "client": record.client,
        "recipient_email": record.recipient_email,
        "line_items": record.line_items,
        "subtotal": record.subtotal,
        "tax": record.tax,
        "total": record.total,
        "currency": record.currency,
        "memo": record.memo,
        "summary": summary,
        "preview_text": preview_text,
        "preview_markdown": preview_markdown,
        "follow_up_args": {
            "draft_id": record.draft_id,
            "client": record.client,
            "recipient_email": record.recipient_email,
            "total": record.total,
            "currency": record.currency,
            "memo": record.memo,
        },
        "created_at": record.created_at.to_rfc3339(),
    });

    (StatusCode::OK, Json(InvokeResponse::ok(result)))
}

#[derive(Debug, Deserialize)]
struct SendInvoiceArgs {
    draft_id: String,
    #[serde(default)]
    recipient_email: Option<String>,
    #[serde(default)]
    memo: Option<String>,
}

async fn handle_send(
    state: &InvoiceAppState,
    req: &InvokeRequest,
) -> (StatusCode, Json<InvokeResponse>) {
    let args: SendInvoiceArgs = match serde_json::from_value(req.args.clone()) {
        Ok(a) => a,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(InvokeResponse::err(format!(
                    "invalid invoice.send args: {e}"
                ))),
            );
        }
    };

    let draft_id = args.draft_id.trim();
    if draft_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(InvokeResponse::err("'draft_id' is required")),
        );
    }

    if let Some(email) = args.recipient_email.as_deref().filter(|s| !s.trim().is_empty()) {
        let trimmed = email.trim();
        if trimmed.len() > MAX_EMAIL_LEN || !is_plausible_email(trimmed) {
            return (
                StatusCode::BAD_REQUEST,
                Json(InvokeResponse::err(format!(
                    "invalid override 'recipient_email': must be a valid email of at most {MAX_EMAIL_LEN} bytes"
                ))),
            );
        }
    }

    if let Some(memo) = args.memo.as_deref()
        && memo.trim().len() > MAX_MEMO_LEN
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(InvokeResponse::err(format!(
                "override 'memo' exceeds maximum length of {MAX_MEMO_LEN} bytes"
            ))),
        );
    }

    // Atomically transition draft -> sending BEFORE dispatching any external webhook
    // so concurrent requests cannot race and double-bill the client.
    let existing = match state.ledger.claim_for_sending(draft_id) {
        Ok(rec) => rec,
        Err(ClaimSendError::NotFound) => {
            return (
                StatusCode::NOT_FOUND,
                Json(InvokeResponse::err(format!(
                    "invoice draft '{draft_id}' not found"
                ))),
            );
        }
        Err(ClaimSendError::AlreadySentOrSending) => {
            return (
                StatusCode::CONFLICT,
                Json(InvokeResponse::err(format!(
                    "invoice '{draft_id}' has already been sent or is currently being sent"
                ))),
            );
        }
        Err(ClaimSendError::Other(e)) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(InvokeResponse::err(format!("ledger claim error: {e}"))),
            );
        }
    };

    // Never fall back to untrusted caller-supplied `args.approved_by`; trust only
    // daemon-injected approval metadata.
    let approved_by = req
        .metadata
        .get("approved_by")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let sent_at = Utc::now();

    // Optional external webhook dispatch using host-only credentials.
    let mut webhook_dispatched = false;
    let mut webhook_status: Option<u16> = None;
    let mut webhook_response: Option<Value> = None;

    if let Some(raw_webhook_url) = &state.config.webhook_url {
        let has_api_key = state
            .config
            .webhook_api_key
            .as_deref()
            .map(str::trim)
            .is_some_and(|k| !k.is_empty());
        let webhook_url = match validate_outbound_url(raw_webhook_url, has_api_key, false) {
            Ok(valid) => valid,
            Err(e) => {
                let _ = state.ledger.revert_sending_to_draft(draft_id);
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(InvokeResponse::err(format!(
                        "invalid or blocked INVOICE_WEBHOOK_URL: {e}"
                    ))),
                );
            }
        };
        let recipient_for_send = args
            .recipient_email
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&existing.recipient_email);
        let memo_for_send = args.memo.as_deref().unwrap_or(&existing.memo);

        let payload = json!({
            "draft_id": existing.draft_id,
            "client": existing.client,
            "recipient_email": recipient_for_send,
            "line_items": existing.line_items,
            "subtotal": existing.subtotal,
            "tax": existing.tax,
            "total": existing.total,
            "currency": existing.currency,
            "memo": memo_for_send,
            "approved_by": approved_by,
            "sent_at": sent_at.to_rfc3339(),
        });

        let client = if has_api_key && webhook_url.starts_with("http://") {
            &state.http_loopback
        } else {
            &state.http
        };
        let mut builder = client.post(&webhook_url).json(&payload);
        if let Some(api_key) = &state.config.webhook_api_key {
            builder = builder.bearer_auth(api_key);
        }

        match builder.send().await {
            Ok(resp) => {
                let code = resp.status();
                webhook_status = Some(code.as_u16());
                let body_text = read_response_text_capped(resp, MAX_WEBHOOK_RESPONSE_BYTES)
                    .await
                    .unwrap_or_default();
                if !code.is_success() {
                    let _ = state.ledger.revert_sending_to_draft(draft_id);
                    warn!(
                        draft_id = %draft_id,
                        status = %code,
                        "external invoice webhook returned non-success status"
                    );
                    return (
                        StatusCode::BAD_GATEWAY,
                        Json(InvokeResponse::err(format!(
                            "external invoice webhook failed with HTTP {code}: {body_text}"
                        ))),
                    );
                }
                webhook_dispatched = true;
                webhook_response = Some(
                    serde_json::from_str::<Value>(&body_text)
                        .unwrap_or_else(|_| json!({ "raw": body_text })),
                );
            }
            Err(e) => {
                let _ = state.ledger.revert_sending_to_draft(draft_id);
                warn!(draft_id = %draft_id, error = %e, "external invoice webhook dispatch error");
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(InvokeResponse::err(format!(
                        "failed to reach external invoice webhook: {e}"
                    ))),
                );
            }
        }
    }

    let updated = match state.ledger.finalize_sent(
        draft_id,
        approved_by.as_deref(),
        args.recipient_email.as_deref(),
        args.memo.as_deref(),
        sent_at,
    ) {
        Ok(rec) => rec,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(InvokeResponse::err(format!(
                    "failed to mark invoice sent: {e}"
                ))),
            );
        }
    };

    let receipt_markdown = render_receipt_markdown(&updated);
    let receipt_text = render_preview_text(&updated);

    info!(
        draft_id = %updated.draft_id,
        client = %updated.client,
        webhook_dispatched = webhook_dispatched,
        "invoice marked as sent"
    );

    let result = json!({
        "draft_id": updated.draft_id,
        "status": "sent",
        "client": updated.client,
        "recipient_email": updated.recipient_email,
        "line_items": updated.line_items,
        "subtotal": updated.subtotal,
        "tax": updated.tax,
        "total": updated.total,
        "currency": updated.currency,
        "memo": updated.memo,
        "approved_by": updated.approved_by,
        "created_at": updated.created_at.to_rfc3339(),
        "sent_at": updated.sent_at.map(|ts| ts.to_rfc3339()),
        "webhook_dispatched": webhook_dispatched,
        "webhook_status": webhook_status,
        "webhook_response": webhook_response,
        "receipt_text": receipt_text,
        "receipt_markdown": receipt_markdown,
    });

    (StatusCode::OK, Json(InvokeResponse::ok(result)))
}

#[derive(Debug, Default, Deserialize)]
struct ListInvoicesArgs {
    #[serde(default)]
    status: Option<String>,
    #[serde(default = "default_limit")]
    limit: usize,
}

fn default_limit() -> usize {
    50
}

fn handle_list(
    state: &InvoiceAppState,
    req: &InvokeRequest,
) -> (StatusCode, Json<InvokeResponse>) {
    let args: ListInvoicesArgs = if req.args.is_null() {
        ListInvoicesArgs {
            status: None,
            limit: default_limit(),
        }
    } else {
        match serde_json::from_value(req.args.clone()) {
            Ok(a) => a,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(InvokeResponse::err(format!(
                        "invalid invoice.list args: {e}"
                    ))),
                );
            }
        }
    };

    let status_filter = match args.status.as_deref().map(str::trim) {
        None | Some("") => None,
        Some("draft") => Some(InvoiceStatus::Draft),
        Some("sent") => Some(InvoiceStatus::Sent),
        Some(other) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(InvokeResponse::err(format!(
                    "invalid status filter '{other}' (expected 'draft' or 'sent')"
                ))),
            );
        }
    };

    match state.ledger.list(status_filter, args.limit) {
        Ok(invoices) => (
            StatusCode::OK,
            Json(InvokeResponse::ok(json!({
                "count": invoices.len(),
                "invoices": invoices,
            }))),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(InvokeResponse::err(format!("list invoices failed: {e}"))),
        ),
    }
}

#[derive(Debug, Deserialize)]
struct GetInvoiceArgs {
    draft_id: String,
}

fn handle_get(
    state: &InvoiceAppState,
    req: &InvokeRequest,
) -> (StatusCode, Json<InvokeResponse>) {
    let args: GetInvoiceArgs = match serde_json::from_value(req.args.clone()) {
        Ok(a) => a,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(InvokeResponse::err(format!(
                    "invalid invoice.get args: {e}"
                ))),
            );
        }
    };

    match state.ledger.get(args.draft_id.trim()) {
        Ok(Some(record)) => {
            let preview_markdown = render_receipt_markdown(&record);
            let preview_text = render_preview_text(&record);
            (
                StatusCode::OK,
                Json(InvokeResponse::ok(json!({
                    "invoice": record,
                    "preview_text": preview_text,
                    "preview_markdown": preview_markdown,
                }))),
            )
        }
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(InvokeResponse::err(format!(
                "invoice '{}' not found",
                args.draft_id
            ))),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(InvokeResponse::err(format!("get invoice failed: {e}"))),
        ),
    }
}

fn is_plausible_email(email: &str) -> bool {
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && domain.contains('.')
        && !email.chars().any(|c| c.is_whitespace() || c.is_control())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use std::sync::{Arc, Mutex};
    use tower::ServiceExt;

    async fn invoke(app: &Router, payload: Value) -> (StatusCode, InvokeResponse) {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/invoke")
                    .header("host", "127.0.0.1:7830")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&payload).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        let body = axum::body::to_bytes(resp.into_body(), 1024 * 64)
            .await
            .unwrap();
        let parsed: InvokeResponse = serde_json::from_slice(&body).unwrap();
        (status, parsed)
    }

    #[tokio::test]
    async fn full_draft_review_send_list_get_lifecycle() {
        let ledger = InvoiceLedger::open_in_memory().unwrap();
        let cfg = InvoiceServiceConfig {
            allow_insecure_no_auth: true,
            ..InvoiceServiceConfig::default()
        };
        let app = build_router(InvoiceAppState::new(ledger, cfg));

        // 1. Draft invoice with line items + tax_rate
        let (status, create_resp) = invoke(
            &app,
            json!({
                "tool": "invoice.create_draft",
                "requester_entity_id": "agent-billing-1",
                "project_id": "proj-consulting",
                "args": {
                    "client": "Acme Corp",
                    "recipient_email": "ap@acme.example",
                    "line_items": [
                        { "description": "Architecture Review", "quantity": 4, "unit_price": 200.0 },
                        { "description": "Rust Implementation", "quantity": 10, "unit_price": 150.0 }
                    ],
                    "tax_rate": 0.1,
                    "currency": "usd",
                    "memo": "Q4 sprint deliverables"
                },
                "metadata": {}
            }),
        )
        .await;

        assert_eq!(status, StatusCode::OK);
        assert!(create_resp.ok);
        let result = create_resp.result.unwrap();
        let draft_id = result["draft_id"].as_str().unwrap().to_string();
        assert!(draft_id.starts_with("INV-"));
        assert_eq!(result["subtotal"], 2300.0);
        assert_eq!(result["tax"], 230.0);
        assert_eq!(result["total"], 2530.0);
        assert_eq!(result["currency"], "USD");
        assert!(result["summary"].as_str().unwrap().contains("Acme Corp"));
        assert!(
            result["preview_markdown"]
                .as_str()
                .unwrap()
                .contains("Architecture Review")
        );
        assert_eq!(result["follow_up_args"]["draft_id"], draft_id);

        // 2. Send the drafted invoice (simulating operator phone approval)
        let (send_status, send_resp) = invoke(
            &app,
            json!({
                "tool": "invoice.send",
                "args": result["follow_up_args"],
                "metadata": { "approved_by": "operator-pixel9" }
            }),
        )
        .await;
        assert_eq!(send_status, StatusCode::OK);
        assert!(send_resp.ok);
        let receipt = send_resp.result.unwrap();
        assert_eq!(receipt["status"], "sent");
        assert_eq!(receipt["approved_by"], "operator-pixel9");
        assert_eq!(receipt["webhook_dispatched"], false);
        assert!(receipt["sent_at"].as_str().is_some());

        // 3. Re-sending the same draft is rejected (prevents double billing)
        let (dup_status, dup_resp) = invoke(
            &app,
            json!({
                "tool": "invoice.send",
                "args": { "draft_id": draft_id },
                "metadata": {}
            }),
        )
        .await;
        assert_eq!(dup_status, StatusCode::CONFLICT);
        assert!(!dup_resp.ok);

        // 4. List sent invoices & retrieve via invoice.get
        let (list_status, list_resp) = invoke(
            &app,
            json!({
                "tool": "invoice.list",
                "args": { "status": "sent" },
                "metadata": {}
            }),
        )
        .await;
        assert_eq!(list_status, StatusCode::OK);
        assert_eq!(list_resp.result.unwrap()["count"], 1);

        let (get_status, get_resp) = invoke(
            &app,
            json!({
                "tool": "invoice.get",
                "args": { "draft_id": draft_id },
                "metadata": {}
            }),
        )
        .await;
        assert_eq!(get_status, StatusCode::OK);
        assert_eq!(get_resp.result.unwrap()["invoice"]["status"], "sent");
    }

    #[tokio::test]
    async fn send_dispatches_to_configured_webhook_with_host_secret() {
        let captured_auth: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let captured_body: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));

        let auth_clone = captured_auth.clone();
        let body_clone = captured_body.clone();
        let mock_webhook = Router::new().route(
            "/dispatch",
            post(move |headers: HeaderMap, Json(body): Json<Value>| async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .map(String::from);
                *auth_clone.lock().unwrap() = auth;
                *body_clone.lock().unwrap() = Some(body);
                Json(json!({ "provider_invoice_id": "ext_999" }))
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            axum::serve(listener, mock_webhook).await.unwrap();
        });

        let ledger = InvoiceLedger::open_in_memory().unwrap();
        let cfg = InvoiceServiceConfig {
            auth_token: None,
            webhook_url: Some(format!("http://{addr}/dispatch")),
            webhook_api_key: Some("host-secret-key".into()),
            allow_insecure_no_auth: true,
        };
        let app = build_router(InvoiceAppState::new(ledger, cfg));

        let (_, draft_resp) = invoke(
            &app,
            json!({
                "tool": "invoice.create_draft",
                "args": {
                    "client": "Beta LLC",
                    "recipient_email": "finance@beta.example",
                    "amount": 450.0,
                    "memo": "Hosting retainer"
                },
                "metadata": {}
            }),
        )
        .await;
        let draft_id = draft_resp.result.unwrap()["draft_id"]
            .as_str()
            .unwrap()
            .to_string();

        let (send_status, send_resp) = invoke(
            &app,
            json!({
                "tool": "invoice.send",
                "args": { "draft_id": draft_id },
                "metadata": { "approved_by": "operator" }
            }),
        )
        .await;
        assert_eq!(send_status, StatusCode::OK);
        let receipt = send_resp.result.unwrap();
        assert_eq!(receipt["webhook_dispatched"], true);
        assert_eq!(receipt["webhook_response"]["provider_invoice_id"], "ext_999");

        assert_eq!(
            captured_auth.lock().unwrap().as_deref(),
            Some("Bearer host-secret-key")
        );
        assert_eq!(
            captured_body.lock().unwrap().as_ref().unwrap()["client"],
            "Beta LLC"
        );

        server_task.abort();
    }

    #[test]
    fn manifests_follow_least_privilege_two_phase_contract() {
        let manifests = default_manifests("http://127.0.0.1:7830");
        let draft = manifests
            .iter()
            .find(|m| m.name == "invoice.create_draft")
            .unwrap();
        assert_eq!(draft.default_effect, PolicyEffect::Deny);
        assert!(draft.expose_to_lockai);
        assert!(draft.declared_permissions.requires_operator_opt_in);
        let wf = draft.review_workflow.as_ref().unwrap();
        assert_eq!(wf.follow_up_tool, "invoice.send");
        assert_eq!(wf.review_title, "Review & Send Invoice");

        let send = manifests.iter().find(|m| m.name == "invoice.send").unwrap();
        assert_eq!(send.default_effect, PolicyEffect::Deny);
        assert!(!send.expose_to_lockai);
        assert!(send.review_workflow.is_none());
    }

    #[tokio::test]
    async fn concurrent_send_prevents_double_webhook_dispatch_and_escapes_markdown() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = hits.clone();
        let slow_webhook = Router::new().route(
            "/dispatch",
            post(move || {
                let hits = hits_clone.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    Json(json!({ "ok": true }))
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            axum::serve(listener, slow_webhook).await.unwrap();
        });

        let ledger = InvoiceLedger::open_in_memory().unwrap();
        let cfg = InvoiceServiceConfig {
            auth_token: None,
            webhook_url: Some(format!("http://{addr}/dispatch")),
            webhook_api_key: None,
            allow_insecure_no_auth: true,
        };
        let app = build_router(InvoiceAppState::new(ledger, cfg));

        let (_, draft_resp) = invoke(
            &app,
            json!({
                "tool": "invoice.create_draft",
                "args": {
                    "client": "Evil [Click](https://phish.test)\n# Fake Heading <script>",
                    "amount": 100.0,
                    "memo": "**bold** | pipe"
                },
                "metadata": {}
            }),
        )
        .await;
        let result = draft_resp.result.unwrap();
        let md = result["preview_markdown"].as_str().unwrap();
        assert!(!md.contains("[Click](https://phish.test)"));
        assert!(!md.contains("<script>"));
        assert!(!md.contains("\n# Fake Heading"));
        let summary = result["summary"].as_str().unwrap();
        assert!(!summary.contains('\n') && !summary.contains('\r'));
        let preview_text = result["preview_text"].as_str().unwrap();
        assert!(!preview_text.contains("\n# Fake Heading"));
        let draft_id = result["draft_id"].as_str().unwrap().to_string();

        let payload = json!({
            "tool": "invoice.send",
            "args": { "draft_id": draft_id },
            "metadata": { "approved_by": "operator" }
        });
        let (r1, r2) = tokio::join!(invoke(&app, payload.clone()), invoke(&app, payload));
        let statuses = [r1.0, r2.0];
        assert!(statuses.contains(&StatusCode::OK));
        assert!(statuses.contains(&StatusCode::CONFLICT));
        assert_eq!(hits.load(Ordering::SeqCst), 1, "webhook must fire exactly once");

        server_task.abort();
    }

    #[tokio::test]
    async fn ignores_untrusted_args_approved_by_and_enforces_bounds_and_webhook_ssrf() {
        let ledger = InvoiceLedger::open_in_memory().unwrap();
        let cfg = InvoiceServiceConfig {
            auth_token: None,
            webhook_url: Some("http://169.254.169.254/latest/meta-data".into()),
            webhook_api_key: Some("secret".into()),
            allow_insecure_no_auth: true,
        };
        let app = build_router(InvoiceAppState::new(ledger, cfg));

        // Excess line items rejected
        let many_items: Vec<Value> = (0..101)
            .map(|i| json!({"description": format!("item {i}"), "quantity": 1, "unit_price": 1.0}))
            .collect();
        let (st_many, _) = invoke(
            &app,
            json!({
                "tool": "invoice.create_draft",
                "args": { "client": "Acme", "line_items": many_items },
                "metadata": {}
            }),
        )
        .await;
        assert_eq!(st_many, StatusCode::BAD_REQUEST);

        // Overflowing total rejected
        let (st_ovf, _) = invoke(
            &app,
            json!({
                "tool": "invoice.create_draft",
                "args": {
                    "client": "Acme",
                    "line_items": [{"description": "huge", "quantity": 1e308, "unit_price": 10.0}]
                },
                "metadata": {}
            }),
        )
        .await;
        assert_eq!(st_ovf, StatusCode::BAD_REQUEST);

        // Create valid draft and verify 12-hex suffix (INV- + 12 chars = 16 chars)
        let (st_ok, draft_resp) = invoke(
            &app,
            json!({
                "tool": "invoice.create_draft",
                "args": { "client": "Acme", "amount": 50.0 },
                "metadata": {}
            }),
        )
        .await;
        assert_eq!(st_ok, StatusCode::OK);
        let draft_id = draft_resp.result.unwrap()["draft_id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(draft_id.len(), 16, "draft_id should be INV- + 12 random hex chars");

        // Blocked metadata webhook rejects send with 502 and reverts draft
        let (st_ssrf, _) = invoke(
            &app,
            json!({
                "tool": "invoice.send",
                "args": { "draft_id": draft_id, "approved_by": "spoofed-caller" },
                "metadata": {}
            }),
        )
        .await;
        assert_eq!(st_ssrf, StatusCode::BAD_GATEWAY);

        // Without webhook, send succeeds (with explicit allow_insecure_no_auth) but NEVER uses caller-supplied args.approved_by
        let ledger2 = InvoiceLedger::open_in_memory().unwrap();
        let app2 = build_router(InvoiceAppState::new(
            ledger2,
            InvoiceServiceConfig {
                allow_insecure_no_auth: true,
                ..InvoiceServiceConfig::default()
            },
        ));
        let (_, d2) = invoke(
            &app2,
            json!({
                "tool": "invoice.create_draft",
                "args": { "client": "Acme", "amount": 25.0 },
                "metadata": {}
            }),
        )
        .await;
        let id2 = d2.result.unwrap()["draft_id"].as_str().unwrap().to_string();
        let (st2, send2) = invoke(
            &app2,
            json!({
                "tool": "invoice.send",
                "args": { "draft_id": id2, "approved_by": "spoofed-caller" },
                "metadata": {}
            }),
        )
        .await;
        assert_eq!(st2, StatusCode::OK);
        assert!(send2.result.unwrap()["approved_by"].is_null());
    }

    #[tokio::test]
    async fn send_requires_auth_token_by_default_and_enforces_override_length_caps() {
        // Default config (auth_token = None, allow_insecure_no_auth = false) MUST reject invoice.send
        let ledger = InvoiceLedger::open_in_memory().unwrap();
        let app = build_router(InvoiceAppState::new(ledger, InvoiceServiceConfig::default()));
        let (st_draft, draft_resp) = invoke(
            &app,
            json!({
                "tool": "invoice.create_draft",
                "args": { "client": "Acme", "amount": 10.0 },
                "metadata": {}
            }),
        )
        .await;
        assert_eq!(st_draft, StatusCode::OK);
        let draft_id = draft_resp.result.unwrap()["draft_id"]
            .as_str()
            .unwrap()
            .to_string();

        let (st_unauth, unauth_resp) = invoke(
            &app,
            json!({
                "tool": "invoice.send",
                "args": { "draft_id": draft_id },
                "metadata": {}
            }),
        )
        .await;
        assert_eq!(st_unauth, StatusCode::UNAUTHORIZED);
        assert!(!unauth_resp.ok);

        // Oversized recipient_email and memo overrides on invoice.send must be rejected with 400
        let ledger2 = InvoiceLedger::open_in_memory().unwrap();
        let app2 = build_router(InvoiceAppState::new(
            ledger2,
            InvoiceServiceConfig {
                allow_insecure_no_auth: true,
                ..InvoiceServiceConfig::default()
            },
        ));
        let (_, d2) = invoke(
            &app2,
            json!({
                "tool": "invoice.create_draft",
                "args": { "client": "Acme", "amount": 10.0 },
                "metadata": {}
            }),
        )
        .await;
        let id2 = d2.result.unwrap()["draft_id"].as_str().unwrap().to_string();

        let long_email = format!("{}@example.com", "a".repeat(MAX_EMAIL_LEN));
        let (st_long_email, _) = invoke(
            &app2,
            json!({
                "tool": "invoice.send",
                "args": { "draft_id": id2, "recipient_email": long_email },
                "metadata": {}
            }),
        )
        .await;
        assert_eq!(st_long_email, StatusCode::BAD_REQUEST);

        let long_memo = "m".repeat(MAX_MEMO_LEN + 1);
        let (st_long_memo, _) = invoke(
            &app2,
            json!({
                "tool": "invoice.send",
                "args": { "draft_id": id2, "memo": long_memo },
                "metadata": {}
            }),
        )
        .await;
        assert_eq!(st_long_memo, StatusCode::BAD_REQUEST);
    }
}
