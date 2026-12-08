//! End-to-end wire contract tests between MetroDeck and the `lock-ai` control plane.
//!
//! These tests spin up an in-process mock `lock-ai` HTTP server enforcing the exact
//! routes, JSON request/response schemas, and `Authorization: Bearer <token>` security
//! middleware defined in `lock-ai/pkg/control/server.go` and `lock-ai/pkg/requests/plugin.go`:
//!
//! - `GET  /api/health`
//! - `POST /api/plugins`
//! - `POST /api/sandboxes`
//! - `POST /api/sandboxes/{id}/sessions`
//! - `POST /api/sandboxes/{id}/sessions/{sess}/input`
//! - `POST /api/sandboxes/{id}/requests/{req_id}/approve`
//! - `POST /api/sandboxes/{id}/requests/{req_id}/deny`
//!
//! And on MetroDeck's External Plugin SPI (`/spi/lockai/*`):
//! - `GET  /spi/lockai/manifest`
//! - `POST /spi/lockai/invoke`
//! - `POST /spi/lockai/request`

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use metrodeck_protocol::{
    AgentRuntime, ApprovalContinuation, ApprovalItem, ApprovalKind, ApprovalStatus,
    DecideApprovalRequest, DeclaredToolPermissions, HostProviderKind, HostSpec, LockAiAgentRequest,
    LockAiInvokeRequest, LockAiInvokeResponse, LockAiPluginKind, LockAiPluginManifest,
    LockAiPluginRequestDecision, LockAiPluginRequestEvent, PermissionRule, PolicyEffect,
    PromptAgentRequest, SpawnAgentRequest, ToolDefinition, ToolTransport,
};
use metrodeck_server::{build_router, AppConfig, AppState};
use metrodeck_store::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

#[derive(Debug, Clone)]
struct RecordedDecision {
    sandbox_id: String,
    request_id: String,
    action: String,
    body: Value,
}

#[derive(Debug, Default)]
struct MockLockAiLog {
    health_calls: usize,
    plugins: Vec<Value>,
    sandboxes: Vec<Value>,
    sessions: Vec<(String, Value)>,
    inputs: Vec<(String, String, Value)>,
    decisions: Vec<RecordedDecision>,
    unauthorized_calls: usize,
}

#[derive(Clone)]
struct MockLockAiState {
    api_token: String,
    log: Arc<Mutex<MockLockAiLog>>,
}

impl MockLockAiState {
    fn check_auth(&self, headers: &HeaderMap) -> Result<(), (StatusCode, Json<Value>)> {
        if self.api_token.is_empty() {
            return Ok(());
        }
        let expected = format!("Bearer {}", self.api_token);
        let actual = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if actual == expected {
            Ok(())
        } else {
            self.log.lock().unwrap().unauthorized_calls += 1;
            Err((
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "unauthorized" })),
            ))
        }
    }
}

async fn mock_health(
    State(st): State<MockLockAiState>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    st.check_auth(&headers)?;
    st.log.lock().unwrap().health_calls += 1;
    Ok(Json(json!({ "ok": true, "service": "lock-ai-mock" })))
}

async fn mock_register_plugin(
    State(st): State<MockLockAiState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    st.check_auth(&headers)?;

    // Mirror lock-ai/pkg/requests/plugin.go validation rules.
    let id = body.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
    let kind = body.get("kind").and_then(|v| v.as_str()).unwrap_or("").trim();
    let endpoint = body
        .get("endpoint")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if id.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "plugin id is required" })),
        ));
    }
    if !matches!(kind, "http" | "unix" | "exec") {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("unsupported plugin kind: {kind}") })),
        ));
    }
    if kind == "http" && !(endpoint.starts_with("http://") || endpoint.starts_with("https://")) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "http plugin requires http:// or https:// endpoint" })),
        ));
    }

    st.log.lock().unwrap().plugins.push(body.clone());
    Ok(Json(json!({ "ok": true, "registered": id })))
}

async fn mock_create_sandbox(
    State(st): State<MockLockAiState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    st.check_auth(&headers)?;
    let id = body
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if id.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "sandbox id required" })),
        ));
    }
    st.log.lock().unwrap().sandboxes.push(body);
    Ok(Json(json!({ "id": id, "status": "running" })))
}

async fn mock_create_session(
    State(st): State<MockLockAiState>,
    headers: HeaderMap,
    Path(sandbox_id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    st.check_auth(&headers)?;
    let cmd_len = body
        .get("cmd")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    if cmd_len == 0 {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "session cmd is required" })),
        ));
    }
    let idx = {
        let mut log = st.log.lock().unwrap();
        log.sessions.push((sandbox_id.clone(), body));
        log.sessions.len()
    };
    Ok(Json(json!({
        "session_id": format!("lockai-sess-{idx}"),
        "sandbox_id": sandbox_id,
        "status": "running"
    })))
}

async fn mock_send_input(
    State(st): State<MockLockAiState>,
    headers: HeaderMap,
    Path((sandbox_id, session_id)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    st.check_auth(&headers)?;
    if body.get("input").and_then(|v| v.as_str()).is_none() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "input field is required" })),
        ));
    }
    st.log
        .lock()
        .unwrap()
        .inputs
        .push((sandbox_id, session_id, body));
    Ok(Json(json!({ "ok": true })))
}

async fn mock_decide_request(
    State(st): State<MockLockAiState>,
    headers: HeaderMap,
    Path((sandbox_id, request_id, action)): Path<(String, String, String)>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    st.check_auth(&headers)?;
    if !matches!(action.as_str(), "approve" | "deny") {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "unknown request action" })),
        ));
    }
    st.log.lock().unwrap().decisions.push(RecordedDecision {
        sandbox_id: sandbox_id.clone(),
        request_id: request_id.clone(),
        action: action.clone(),
        body: body.clone(),
    });
    Ok(Json(json!({
        "ok": true,
        "sandbox_id": sandbox_id,
        "request_id": request_id,
        "status": if action == "approve" { "approved" } else { "denied" },
        "actor": body.get("actor").cloned().unwrap_or(Value::Null),
    })))
}

async fn spawn_mock_lockai(api_token: &str) -> (String, Arc<Mutex<MockLockAiLog>>) {
    let log = Arc::new(Mutex::new(MockLockAiLog::default()));
    let state = MockLockAiState {
        api_token: api_token.to_string(),
        log: log.clone(),
    };
    let router = Router::new()
        .route("/api/health", get(mock_health))
        .route("/api/plugins", post(mock_register_plugin))
        .route("/api/sandboxes", post(mock_create_sandbox))
        .route("/api/sandboxes/{id}/sessions", post(mock_create_session))
        .route(
            "/api/sandboxes/{id}/sessions/{sess}/input",
            post(mock_send_input),
        )
        .route(
            "/api/sandboxes/{id}/requests/{req_id}/{action}",
            post(mock_decide_request),
        )
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://{addr}"), log)
}

async fn json_req(
    app: &Router,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(tok) = bearer {
        builder = builder.header("authorization", format!("Bearer {tok}"));
    }
    let body = if let Some(v) = body {
        builder = builder.header("content-type", "application/json");
        Body::from(serde_json::to_vec(&v).unwrap())
    } else {
        Body::empty()
    };
    let resp = app
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    let parsed = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, parsed)
}

fn build_test_app(spi_token: &str) -> (Router, AppState) {
    let store = Store::open_in_memory().unwrap();
    let mut cfg = AppConfig::default();
    cfg.enable_local_agent_exec = false;
    cfg.spi_base_url = "http://127.0.0.1:8420/spi/lockai".into();
    cfg.spi_auth_token = spi_token.into();
    let state = AppState::new(cfg, store);
    let app = build_router(state.clone());
    (app, state)
}

fn make_host(id: &str, endpoint: &str, api_token: Option<&str>, config: Value) -> HostSpec {
    HostSpec {
        id: id.into(),
        name: format!("Test {id}"),
        provider: HostProviderKind::Local,
        lockai_endpoint: endpoint.into(),
        api_token: api_token.map(String::from),
        default_driver: "firecracker".into(),
        multi_tenant_vm: false,
        config,
    }
}

#[tokio::test]
async fn lockai_bearer_auth_and_host_status_contract() {
    let (endpoint, log) = spawn_mock_lockai("lockai-secret-token").await;
    let (app, _state) = build_test_app("");

    // 1. Host without token MUST fail health check against token-protected lock-ai
    let unauth_host = make_host("host-no-tok", &endpoint, None, json!({}));
    assert_eq!(
        json_req(
            &app,
            "POST",
            "/api/v1/hosts",
            None,
            Some(serde_json::to_value(&unauth_host).unwrap()),
        )
        .await
        .0,
        StatusCode::OK
    );
    let (st_unauth, body_unauth) =
        json_req(&app, "GET", "/api/v1/hosts/host-no-tok/status", None, None).await;
    assert_eq!(st_unauth, StatusCode::OK);
    assert_eq!(
        body_unauth["lockai_healthy"], false,
        "missing bearer token must not report healthy"
    );
    assert!(
        log.lock().unwrap().unauthorized_calls >= 1,
        "mock lock-ai must have rejected unauthenticated health probe with 401"
    );

    // 2. Host with explicit `api_token` MUST pass Bearer auth and report healthy
    let auth_host = make_host(
        "host-with-tok",
        &endpoint,
        Some("lockai-secret-token"),
        json!({}),
    );
    assert_eq!(
        json_req(
            &app,
            "POST",
            "/api/v1/hosts",
            None,
            Some(serde_json::to_value(&auth_host).unwrap()),
        )
        .await
        .0,
        StatusCode::OK
    );
    let (st_auth, body_auth) = json_req(
        &app,
        "GET",
        "/api/v1/hosts/host-with-tok/status",
        None,
        None,
    )
    .await;
    assert_eq!(st_auth, StatusCode::OK);
    assert_eq!(body_auth["lockai_healthy"], true);

    // 3. Host with legacy `config.api_token` MUST also pass Bearer auth
    let cfg_tok_host = make_host(
        "host-cfg-tok",
        &endpoint,
        None,
        json!({ "api_token": "lockai-secret-token" }),
    );
    assert_eq!(
        json_req(
            &app,
            "POST",
            "/api/v1/hosts",
            None,
            Some(serde_json::to_value(&cfg_tok_host).unwrap()),
        )
        .await
        .0,
        StatusCode::OK
    );
    let (st_cfg, body_cfg) =
        json_req(&app, "GET", "/api/v1/hosts/host-cfg-tok/status", None, None).await;
    assert_eq!(st_cfg, StatusCode::OK);
    assert_eq!(body_cfg["lockai_healthy"], true);
}

#[tokio::test]
async fn lockai_plugin_manifest_and_hot_registration_contract() {
    let (endpoint, log) = spawn_mock_lockai("lockai-reg-token").await;
    let (app, _state) = build_test_app("spi-shared-secret");

    // 1. Validate /spi/lockai/manifest requires SPI auth, never leaks auth_token, and conforms to lock-ai ExternalPluginSpec
    let (st_unauth, _) = json_req(&app, "GET", "/spi/lockai/manifest", None, None).await;
    assert_eq!(st_unauth, StatusCode::UNAUTHORIZED);
    let (st_man, man_val) = json_req(
        &app,
        "GET",
        "/spi/lockai/manifest",
        Some("spi-shared-secret"),
        None,
    )
    .await;
    assert_eq!(st_man, StatusCode::OK);
    let manifest: LockAiPluginManifest = serde_json::from_value(man_val).unwrap();
    assert!(!manifest.id.is_empty());
    assert_eq!(manifest.kind, LockAiPluginKind::Http);
    assert_eq!(manifest.endpoint, "http://127.0.0.1:8420/spi/lockai");
    assert!(
        manifest.auth_token.is_empty(),
        "manifest endpoint must never leak raw spi_auth_token"
    );
    assert!(manifest.timeout_ms > 0);
    assert!(
        !manifest.tools.is_empty(),
        "manifest should advertise exposed metrodeck tools"
    );

    // 2. Registering against a host with the WRONG token must surface 502 Bad Gateway
    let bad_host = make_host("host-bad-tok", &endpoint, Some("wrong-token"), json!({}));
    json_req(
        &app,
        "POST",
        "/api/v1/hosts",
        None,
        Some(serde_json::to_value(&bad_host).unwrap()),
    )
    .await;
    let (st_bad, _) = json_req(
        &app,
        "POST",
        "/api/v1/hosts/host-bad-tok/register-plugin",
        None,
        None,
    )
    .await;
    assert_eq!(st_bad, StatusCode::BAD_GATEWAY);

    // 3. Registering against a host with the RIGHT token pushes valid manifest to POST /api/plugins
    let good_host = make_host(
        "host-good-tok",
        &endpoint,
        Some("lockai-reg-token"),
        json!({}),
    );
    json_req(
        &app,
        "POST",
        "/api/v1/hosts",
        None,
        Some(serde_json::to_value(&good_host).unwrap()),
    )
    .await;
    let (st_ok, reg_body) = json_req(
        &app,
        "POST",
        "/api/v1/hosts/host-good-tok/register-plugin",
        None,
        None,
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK);
    assert_eq!(reg_body["ok"], true);

    let captured = log.lock().unwrap();
    assert_eq!(captured.plugins.len(), 1);
    assert_eq!(captured.plugins[0]["id"], manifest.id);
    assert_eq!(captured.plugins[0]["kind"], "http");
    assert_eq!(captured.plugins[0]["auth_token"], "spi-shared-secret");
    assert_eq!(
        captured.plugins[0]["endpoint"],
        "http://127.0.0.1:8420/spi/lockai"
    );
}

#[tokio::test]
async fn lockai_sandbox_spawn_session_and_prompt_contract() {
    let (endpoint, log) = spawn_mock_lockai("lockai-spawn-token").await;
    let (app, _state) = build_test_app("");

    let host = make_host(
        "host-fc-01",
        &endpoint,
        Some("lockai-spawn-token"),
        json!({}),
    );
    json_req(
        &app,
        "POST",
        "/api/v1/hosts",
        None,
        Some(serde_json::to_value(&host).unwrap()),
    )
    .await;

    // 1. Spawn agent targeting host-fc-01 -> creates sandbox + session on lock-ai
    let spawn_req = SpawnAgentRequest {
        name: "contract-worker".into(),
        runtime: AgentRuntime::Claude,
        role: "engineer".into(),
        project_id: None,
        host_id: Some("host-fc-01".into()),
        infra_id: None,
        sandbox_id: None,
        workspace_seed: Some("/srv/repos/metrodeck".into()),
        integration_id: None,
        mcp_ids: Vec::new(),
        yolo: false,
        permission_mode: None,
        initial_prompt: None,
        model: None,
        effort: None,
        execution_target: Default::default(),
        execution_distro: None,
        transport: Default::default(),
        worktree_mode: Default::default(),
        worktree_branch: None,
        shared_worktree_agent_id: None,
    };
    let (st_spawn, spawn_val) = json_req(
        &app,
        "POST",
        "/api/v1/agents",
        None,
        Some(serde_json::to_value(&spawn_req).unwrap()),
    )
    .await;
    assert_eq!(st_spawn, StatusCode::OK);
    let agent_id = spawn_val["agent"]["entity_id"]
        .as_str()
        .unwrap()
        .to_string();
    let sandbox_id = spawn_val["agent"]["sandbox_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        spawn_val["agent"]["lockai_session_id"].as_str(),
        Some("lockai-sess-1")
    );

    // 2. Send prompt -> forwards to POST /api/sandboxes/{id}/sessions/{sess}/input
    let prompt_req = PromptAgentRequest {
        prompt: "run cargo test --workspace".into(),
        source: Some("operator".into()),
        metadata: BTreeMap::new(),
    };
    let (st_prompt, prompt_val) = json_req(
        &app,
        "POST",
        &format!("/api/v1/agents/{agent_id}/prompt"),
        None,
        Some(serde_json::to_value(&prompt_req).unwrap()),
    )
    .await;
    assert_eq!(st_prompt, StatusCode::OK);
    assert_eq!(prompt_val["result"]["forwarded_to_lockai"], true);

    // Verify exact mock lock-ai call log
    let captured = log.lock().unwrap();
    assert_eq!(captured.unauthorized_calls, 0);
    assert!(captured.health_calls >= 1);
    assert_eq!(captured.sandboxes.len(), 1);
    assert_eq!(captured.sandboxes[0]["id"], sandbox_id);
    assert_eq!(captured.sandboxes[0]["driver"], "firecracker");
    assert_eq!(captured.sandboxes[0]["seed_dir"], "/srv/repos/metrodeck");

    assert_eq!(captured.sessions.len(), 1);
    assert_eq!(captured.sessions[0].0, sandbox_id);
    assert_eq!(captured.sessions[0].1["agent_name"], "contract-worker");
    assert_eq!(captured.sessions[0].1["role"], "engineer");
    assert_eq!(captured.sessions[0].1["cmd"], json!(["claude"]));

    assert_eq!(captured.inputs.len(), 1);
    assert_eq!(captured.inputs[0].0, sandbox_id);
    assert_eq!(captured.inputs[0].1, "lockai-sess-1");
    assert_eq!(captured.inputs[0].2["input"], "run cargo test --workspace");
}

#[tokio::test]
async fn lockai_spi_invoke_auth_and_tool_dispatch_contract() {
    let (app, state) = build_test_app("spi-invoke-secret");

    state
        .store
        .upsert_entity(metrodeck_protocol::UpsertEntityRequest {
            id: Some("sandbox-agent".into()),
            kind: metrodeck_protocol::EntityKind::Agent,
            name: "Sandbox Agent".into(),
            status: metrodeck_protocol::EntityStatus::Idle,
            parent_id: None,
            labels: Default::default(),
            attributes: Default::default(),
        })
        .unwrap();

    // Register a safe builtin tool exposed to lock-ai and grant permission
    let tool = ToolDefinition {
        name: "contract.ping".into(),
        provider_id: "metrodeck-contract-test".into(),
        version: "1.0.0".into(),
        category: "test".into(),
        description: "Test tool for SPI contract verification".into(),
        args_hint: "{}".into(),
        transport: ToolTransport::Builtin,
        endpoint: String::new(),
        args: vec![],
        auth_token: None,
        timeout_ms: 5_000,
        default_effect: PolicyEffect::Deny,
        expose_to_lockai: true,
        declared_permissions: DeclaredToolPermissions::default(),
        review_workflow: None,
        compatibility: Default::default(),
        compatibility_report: None,
        auto_disabled_reason: None,
        enabled: true,
        metadata: Default::default(),
        registered_at: Utc::now(),
    };
    state.tools.register_builtin_tool(tool).unwrap();
    let rule = PermissionRule {
        id: "rule-contract-ping".into(),
        subject: "entity:sandbox-agent".into(),
        capability: "contract.ping".into(),
        effect: PolicyEffect::Allow,
        expires_at: None,
        reason: "allow contract.ping in contract test".into(),
    };
    assert_eq!(
        json_req(
            &app,
            "POST",
            "/api/v1/permissions",
            None,
            Some(serde_json::to_value(&rule).unwrap()),
        )
        .await
        .0,
        StatusCode::OK
    );

    let invoke_req = LockAiInvokeRequest {
        // lock-ai prefixes external plugin tools with "plugin."; MetroDeck must strip it.
        tool: "plugin.contract.ping".into(),
        sandbox_id: "sbx-invoke-1".into(),
        session_id: "sess-invoke-1".into(),
        agent_name: "sandbox-agent".into(),
        args: json!({ "echo": "hello-lockai" }),
        metadata: Default::default(),
    };

    // 1. Missing bearer token -> 401
    let (st_no_auth, _) = json_req(
        &app,
        "POST",
        "/spi/lockai/invoke",
        None,
        Some(serde_json::to_value(&invoke_req).unwrap()),
    )
    .await;
    assert_eq!(st_no_auth, StatusCode::UNAUTHORIZED);

    // 2. Wrong bearer token -> 401
    let (st_wrong, _) = json_req(
        &app,
        "POST",
        "/spi/lockai/invoke",
        Some("wrong-spi-secret"),
        Some(serde_json::to_value(&invoke_req).unwrap()),
    )
    .await;
    assert_eq!(st_wrong, StatusCode::UNAUTHORIZED);

    // 3. Valid bearer token -> 200 with stripped "plugin." prefix & valid response contract
    let (st_ok, ok_val) = json_req(
        &app,
        "POST",
        "/spi/lockai/invoke",
        Some("spi-invoke-secret"),
        Some(serde_json::to_value(&invoke_req).unwrap()),
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK);
    let resp: LockAiInvokeResponse = serde_json::from_value(ok_val).unwrap();
    assert!(resp.ok, "expected ok=true, got error={:?}", resp.error);
    assert!(resp.result.is_some());
}

#[tokio::test]
async fn lockai_spi_request_approve_and_deny_e2e_contract() {
    let (endpoint, log) = spawn_mock_lockai("lockai-req-token").await;
    let (app, _state) = build_test_app("spi-req-secret");

    // 1. Register a NON-default host and spawn an agent so agent_sessions links sandbox_id -> host-fc-prod
    let host = make_host(
        "host-fc-prod",
        &endpoint,
        Some("lockai-req-token"),
        json!({}),
    );
    assert_eq!(
        json_req(
            &app,
            "POST",
            "/api/v1/hosts",
            None,
            Some(serde_json::to_value(&host).unwrap()),
        )
        .await
        .0,
        StatusCode::OK
    );

    let spawn_req = SpawnAgentRequest {
        name: "release-agent".into(),
        runtime: AgentRuntime::Codex,
        role: "deployer".into(),
        project_id: None,
        host_id: Some("host-fc-prod".into()),
        infra_id: None,
        sandbox_id: None,
        workspace_seed: None,
        integration_id: None,
        mcp_ids: Vec::new(),
        yolo: false,
        permission_mode: None,
        initial_prompt: None,
        model: None,
        effort: None,
        execution_target: Default::default(),
        execution_distro: None,
        transport: Default::default(),
        worktree_mode: Default::default(),
        worktree_branch: None,
        shared_worktree_agent_id: None,
    };
    let (st_spawn, spawn_val) = json_req(
        &app,
        "POST",
        "/api/v1/agents",
        None,
        Some(serde_json::to_value(&spawn_req).unwrap()),
    )
    .await;
    assert_eq!(st_spawn, StatusCode::OK);
    let sandbox_id = spawn_val["agent"]["sandbox_id"]
        .as_str()
        .unwrap()
        .to_string();

    // 2. lock-ai forwards a permission escalation request WITHOUT metadata.host_id
    let approve_event = LockAiPluginRequestEvent {
        event: "request.created".into(),
        request: LockAiAgentRequest {
            id: "req-approve-01".into(),
            kind: "permission".into(),
            sandbox_id: sandbox_id.clone(),
            session_id: "lockai-sess-1".into(),
            agent_name: "release-agent".into(),
            title: "Allow outbound HTTPS to registry.npmjs.org".into(),
            justification: "Install release dependencies".into(),
            target: "egress:registry.npmjs.org:443".into(),
            scope: "sandbox".into(),
            ttl_seconds: 300,
            spec: Some(json!({ "host": "registry.npmjs.org", "port": 443 })),
            metadata: BTreeMap::new(), // Intentionally omits host_id!
            status: "pending".into(),
            created_at: Some(Utc::now()),
        },
    };

    // Unauthenticated SPI call must be rejected with 401
    let (st_spi_unauth, _) = json_req(
        &app,
        "POST",
        "/spi/lockai/request",
        None,
        Some(serde_json::to_value(&approve_event).unwrap()),
    )
    .await;
    assert_eq!(st_spi_unauth, StatusCode::UNAUTHORIZED);

    // Authenticated SPI call defers to human approval queue
    let (st_req1, val_req1) = json_req(
        &app,
        "POST",
        "/spi/lockai/request",
        Some("spi-req-secret"),
        Some(serde_json::to_value(&approve_event).unwrap()),
    )
    .await;
    assert_eq!(st_req1, StatusCode::OK);
    let dec1: LockAiPluginRequestDecision = serde_json::from_value(val_req1).unwrap();
    assert_eq!(dec1.action, "defer");
    let approval_id_1 = dec1
        .metadata
        .get("approval_id")
        .expect("defer decision must include approval_id")
        .clone();

    // 3. Operator APPROVES via MetroDeck API -> calls POST /api/sandboxes/{sandbox_id}/requests/req-approve-01/approve
    let (st_dec1, dec1_val) = json_req(
        &app,
        "POST",
        &format!("/api/v1/approvals/{approval_id_1}/decide"),
        None,
        Some(
            serde_json::to_value(DecideApprovalRequest {
                approve: true,
                note: Some("scoped to npmjs for 5m".into()),
                decided_by: Some("alice".into()),
                override_args: None,
            })
            .unwrap(),
        ),
    )
    .await;
    assert_eq!(st_dec1, StatusCode::OK);
    assert_eq!(dec1_val["approval"]["status"], "fulfilled");

    // 4. Second request -> Operator DENIES -> calls POST /api/sandboxes/{sandbox_id}/requests/req-deny-02/deny
    let deny_event = LockAiPluginRequestEvent {
        event: "request.created".into(),
        request: LockAiAgentRequest {
            id: "req-deny-02".into(),
            kind: "permission".into(),
            sandbox_id: sandbox_id.clone(),
            session_id: "lockai-sess-1".into(),
            agent_name: "release-agent".into(),
            title: "Allow host filesystem mount /etc".into(),
            justification: "Read host config".into(),
            target: "mount:/etc".into(),
            scope: "sandbox".into(),
            ttl_seconds: 600,
            spec: Some(json!({})),
            metadata: BTreeMap::new(),
            status: "pending".into(),
            created_at: Some(Utc::now()),
        },
    };
    let (st_req2, val_req2) = json_req(
        &app,
        "POST",
        "/spi/lockai/request",
        Some("spi-req-secret"),
        Some(serde_json::to_value(&deny_event).unwrap()),
    )
    .await;
    assert_eq!(st_req2, StatusCode::OK);
    let dec2: LockAiPluginRequestDecision = serde_json::from_value(val_req2).unwrap();
    let approval_id_2 = dec2.metadata.get("approval_id").unwrap().clone();

    let (st_dec2, dec2_val) = json_req(
        &app,
        "POST",
        &format!("/api/v1/approvals/{approval_id_2}/decide"),
        None,
        Some(
            serde_json::to_value(DecideApprovalRequest {
                approve: false,
                note: Some("host /etc mount is never allowed".into()),
                decided_by: Some("bob".into()),
                override_args: None,
            })
            .unwrap(),
        ),
    )
    .await;
    assert_eq!(st_dec2, StatusCode::OK);
    assert_eq!(dec2_val["approval"]["status"], "denied");

    // 5. Verify exact lock-ai wire callbacks recorded by mock server
    let captured = log.lock().unwrap();
    assert_eq!(captured.unauthorized_calls, 0);
    assert_eq!(captured.decisions.len(), 2);

    assert_eq!(captured.decisions[0].sandbox_id, sandbox_id);
    assert_eq!(captured.decisions[0].request_id, "req-approve-01");
    assert_eq!(captured.decisions[0].action, "approve");
    assert_eq!(captured.decisions[0].body["actor"], "alice");
    assert_eq!(captured.decisions[0].body["note"], "scoped to npmjs for 5m");
    assert_eq!(captured.decisions[0].body["ttl_seconds"], 300);

    assert_eq!(captured.decisions[1].sandbox_id, sandbox_id);
    assert_eq!(captured.decisions[1].request_id, "req-deny-02");
    assert_eq!(captured.decisions[1].action, "deny");
    assert_eq!(captured.decisions[1].body["actor"], "bob");
    assert_eq!(
        captured.decisions[1].body["note"],
        "host /etc mount is never allowed"
    );
}

#[tokio::test]
async fn lockai_legacy_approval_without_sandbox_id_falls_back_to_preview() {
    let (endpoint, log) = spawn_mock_lockai("lockai-legacy-token").await;
    let (app, state) = build_test_app("");

    let host = make_host(
        "host-legacy",
        &endpoint,
        Some("lockai-legacy-token"),
        json!({}),
    );
    state.store.upsert_host(host).unwrap();

    // Simulate a pre-upgrade SQLite approval row where ApproveLockAiRequest.sandbox_id defaulted to ""
    let now = Utc::now();
    let legacy_approval = ApprovalItem {
        id: "apr_legacy_lockai_01".into(),
        kind: ApprovalKind::LockAiPermission,
        title: "Legacy lock-ai approval".into(),
        summary: "Stored before sandbox_id was added to ApproveLockAiRequest".into(),
        status: ApprovalStatus::Pending,
        requester_entity_id: Some("legacy-agent".into()),
        project_id: None,
        target: Some("egress:api.github.com:443".into()),
        preview: json!({
            "lockai_request_id": "req-legacy-99",
            "sandbox_id": "sbx-legacy-42",
        }),
        on_approve_action: Some(ApprovalContinuation::ApproveLockAiRequest {
            host_id: "host-legacy".into(),
            sandbox_id: String::new(),
            request_id: "req-legacy-99".into(),
            ttl_seconds: Some(120),
        }),
        decision_note: None,
        decided_by: None,
        execution_result: None,
        created_at: now,
        updated_at: now,
        expires_at: None,
    };
    state.store.create_approval(legacy_approval).unwrap();

    let (st, val) = json_req(
        &app,
        "POST",
        "/api/v1/approvals/apr_legacy_lockai_01/decide",
        None,
        Some(
            serde_json::to_value(DecideApprovalRequest {
                approve: true,
                note: Some("approved legacy row".into()),
                decided_by: Some("operator".into()),
                override_args: None,
            })
            .unwrap(),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(val["approval"]["status"], "fulfilled");

    let captured = log.lock().unwrap();
    assert_eq!(captured.decisions.len(), 1);
    assert_eq!(captured.decisions[0].sandbox_id, "sbx-legacy-42");
    assert_eq!(captured.decisions[0].request_id, "req-legacy-99");
    assert_eq!(captured.decisions[0].action, "approve");
    assert_eq!(captured.decisions[0].body["ttl_seconds"], 120);
}
