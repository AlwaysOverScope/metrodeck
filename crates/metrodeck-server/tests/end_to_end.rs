use metrodeck_protocol::{
    AgentRuntime, ApprovalStatus, ClientCommand, CommandAction, CreateProjectRequest,
    CreateTaskRequest, DashboardOverview, DecideApprovalRequest, DeclaredToolPermissions,
    EntityKind, EntityStatus, HealthState, InfraKind, InfraTelemetryIngest,
    LinkProjectResourceRequest, LockAiAgentRequest, LockAiInvokeRequest, LockAiInvokeResponse,
    LockAiPluginRequestDecision, LockAiPluginRequestEvent, PermissionRule, PolicyEffect,
    ProjectResourceKind, PromptAgentRequest, ReviewWorkflowSpec, SpawnAgentRequest, SyncRequest,
    SyncResponse, TaskPriority, ToolDefinition, ToolTransport, UpsertEntityRequest, UpsTelemetry,
};
use metrodeck_server::{build_router, AppConfig, AppState};
use metrodeck_store::Store;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use chrono::Utc;
use serde_json::{json, Value};
use tower::ServiceExt;

async fn json_req(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    json_req_with_bearer(app, method, uri, None, body).await
}

async fn json_req_with_bearer(
    app: &axum::Router,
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
    let resp = app.clone().oneshot(builder.body(body).unwrap()).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    let parsed = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, parsed)
}

/// Serve a local bare Git repository over loopback Smart HTTP (`http://127.0.0.1:<port>/repo.git`)
/// so E2E tests exercise real HTTP git transport while production `protocol.file.allow=never` stays enforced.
async fn spawn_test_git_http_server(bare_repo: std::path::PathBuf) -> String {
    use axum::{
        body::Bytes,
        extract::Query,
        http::header,
        response::Response,
        routing::{get, post},
        Router,
    };
    use std::collections::HashMap;
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;

    let repo_refs = bare_repo.clone();
    let repo_upload = bare_repo.clone();
    let repo_receive = bare_repo;

    let router = Router::new()
        .route(
            "/repo.git/info/refs",
            get(move |Query(q): Query<HashMap<String, String>>| {
                let repo = repo_refs.clone();
                async move {
                    let svc = q.get("service").map(|s| s.as_str()).unwrap_or("");
                    let (subcmd, pkt_hdr) = match svc {
                        "git-upload-pack" => ("upload-pack", "001e# service=git-upload-pack\n0000"),
                        "git-receive-pack" => ("receive-pack", "001f# service=git-receive-pack\n0000"),
                        _ => {
                            return Response::builder()
                                .status(StatusCode::FORBIDDEN)
                                .body(Body::empty())
                                .unwrap();
                        }
                    };
                    let out = tokio::process::Command::new("git")
                        .arg(subcmd)
                        .arg("--stateless-rpc")
                        .arg("--advertise-refs")
                        .arg(&repo)
                        .output()
                        .await
                        .unwrap();
                    let mut payload = pkt_hdr.as_bytes().to_vec();
                    payload.extend_from_slice(&out.stdout);
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(
                            header::CONTENT_TYPE,
                            format!("application/x-{svc}-advertisement"),
                        )
                        .body(Body::from(payload))
                        .unwrap()
                }
            }),
        )
        .route(
            "/repo.git/git-upload-pack",
            post(move |body: Bytes| {
                let repo = repo_upload.clone();
                async move {
                    let mut child = tokio::process::Command::new("git")
                        .args(["upload-pack", "--stateless-rpc"])
                        .arg(&repo)
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .spawn()
                        .unwrap();
                    if let Some(mut stdin) = child.stdin.take() {
                        let _ = stdin.write_all(&body).await;
                    }
                    let out = child.wait_with_output().await.unwrap();
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/x-git-upload-pack-result")
                        .body(Body::from(out.stdout))
                        .unwrap()
                }
            }),
        )
        .route(
            "/repo.git/git-receive-pack",
            post(move |body: Bytes| {
                let repo = repo_receive.clone();
                async move {
                    let mut child = tokio::process::Command::new("git")
                        .args(["receive-pack", "--stateless-rpc"])
                        .arg(&repo)
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .spawn()
                        .unwrap();
                    if let Some(mut stdin) = child.stdin.take() {
                        let _ = stdin.write_all(&body).await;
                    }
                    let out = child.wait_with_output().await.unwrap();
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/x-git-receive-pack-result")
                        .body(Body::from(out.stdout))
                        .unwrap()
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}/repo.git")
}

#[tokio::test]
async fn subway_durable_sync_deduplicates_ambiguous_signal_retries() {
    let store = Store::open_in_memory().unwrap();
    let mut cfg = AppConfig::default();
    cfg.enable_local_agent_exec = false;
    let state = AppState::new(cfg, store);
    let app = build_router(state.clone());

    // Register the billing-agent entity so fail-closed requester entity policy checks recognize it
    state
        .store
        .upsert_entity(UpsertEntityRequest {
            id: Some("billing-agent".into()),
            kind: EntityKind::Agent,
            name: "Billing Agent".into(),
            status: EntityStatus::Idle,
            parent_id: None,
            labels: Default::default(),
            attributes: Default::default(),
        })
        .unwrap();

    // Step 1: Client queues CreateProject offline on the NYC subway
    let sync_batch_1 = SyncRequest {
        client_id: "android-pixel".into(),
        after_seq: 0,
        limit: 100,
        commands: vec![ClientCommand {
            command_id: "cmd-proj-contract-a".into(),
            client_id: "android-pixel".into(),
            queued_at: Utc::now(),
            action: CommandAction::CreateProject(CreateProjectRequest {
                name: "Contract A".into(),
                description: "Client backend work".into(),
                category: "contract".into(),
                workspace_seed: Some("/srv/repos/contract-a".into()),
                default_host_id: Some("proxmox-01".into()),
                allowed_capabilities: vec![],
                resources: vec![],
                metadata: Default::default(),
                git: None,
            }),
        }],
    };

    let (st1, v1) = json_req(
        &app,
        "POST",
        "/api/v1/sync",
        Some(serde_json::to_value(&sync_batch_1).unwrap()),
    )
    .await;
    assert_eq!(st1, StatusCode::OK);
    let r1: SyncResponse = serde_json::from_value(v1).unwrap();
    assert_eq!(r1.acks.len(), 1);
    assert!(r1.acks[0].ok);
    assert!(!r1.acks[0].deduplicated);
    let project_id = r1.acks[0]
        .result
        .as_ref()
        .unwrap()
        .get("id")
        .unwrap()
        .as_str()
        .unwrap()
        .to_string();

    // Simulate subway tunnel drop: client didn't receive HTTP 200 and retries exact same batch!
    let (st2, v2) = json_req(
        &app,
        "POST",
        "/api/v1/sync",
        Some(serde_json::to_value(&sync_batch_1).unwrap()),
    )
    .await;
    assert_eq!(st2, StatusCode::OK);
    let r2: SyncResponse = serde_json::from_value(v2).unwrap();
    assert_eq!(r2.acks.len(), 1);
    assert!(r2.acks[0].ok);
    assert!(r2.acks[0].deduplicated, "retry MUST be deduplicated");
    assert_eq!(
        r2.acks[0].result.as_ref().unwrap()["id"].as_str().unwrap(),
        project_id
    );

    // Confirm only ONE project exists in the database
    let (_, proj_list) = json_req(&app, "GET", "/api/v1/projects", None).await;
    assert_eq!(proj_list["projects"].as_array().unwrap().len(), 1);

    // Step 2: Client queues task + agent spawn + agent prompt, resuming from r1.latest_seq
    let sync_batch_2 = SyncRequest {
        client_id: "android-pixel".into(),
        after_seq: r1.latest_seq,
        limit: 100,
        commands: vec![
            ClientCommand {
                command_id: "cmd-task-1".into(),
                client_id: "android-pixel".into(),
                queued_at: Utc::now(),
                action: CommandAction::CreateTask(CreateTaskRequest {
                    project_id: project_id.clone(),
                    title: "Draft Q4 invoice for Acme".into(),
                    description: "Verify hours and generate draft".into(),
                    priority: TaskPriority::High,
                    assignee_entity_id: None,
                    tags: vec!["billing".into()],
                    due_at: None,
                }),
            },
            ClientCommand {
                command_id: "cmd-spawn-agy".into(),
                client_id: "android-pixel".into(),
                queued_at: Utc::now(),
                action: CommandAction::SpawnAgent(SpawnAgentRequest {
                    name: "contract-a-agy".into(),
                    runtime: AgentRuntime::Agy,
                    role: "worker".into(),
                    host_id: None,
                    infra_id: None,
                    sandbox_id: None,
                    project_id: Some(project_id.clone()),
                    integration_id: None,
                    mcp_ids: Vec::new(),
                    workspace_seed: Some("/srv/repos/contract-a".into()),
                    initial_prompt: None,
                    yolo: false,
                    permission_mode: None,
                    execution_target: Default::default(),
                    execution_distro: None,
                    model: None,
                    effort: None,
                    transport: Default::default(),
                    worktree_mode: Default::default(),
                    worktree_branch: None,
                    shared_worktree_agent_id: None,
                }),
            },
        ],
    };

    let (st3, v3) = json_req(
        &app,
        "POST",
        "/api/v1/sync",
        Some(serde_json::to_value(&sync_batch_2).unwrap()),
    )
    .await;
    assert_eq!(st3, StatusCode::OK);
    let r3: SyncResponse = serde_json::from_value(v3).unwrap();
    assert!(r3.acks.iter().all(|a| a.ok && !a.deduplicated));
    assert!(
        r3.events.iter().all(|e| e.seq > r1.latest_seq),
        "delta sync must only return events strictly after cursor"
    );

    let agent_id = r3.acks[1].result.as_ref().unwrap()["entity_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Prompt the agent and check Clawtree alternative view reflects the session
    let (st4, _) = json_req(
        &app,
        "POST",
        &format!("/api/v1/agents/{agent_id}/prompt"),
        Some(
            serde_json::to_value(PromptAgentRequest {
                prompt: "Create invoice draft for Acme".into(),
                source: Some("android-pixel".into()),
                metadata: Default::default(),
            })
            .unwrap(),
        ),
    )
    .await;
    assert_eq!(st4, StatusCode::OK);

    let (st5, ct) = json_req(&app, "GET", "/api/v1/clawtree/sessions", None).await;
    assert_eq!(st5, StatusCode::OK);
    let sessions = ct["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1);
    assert!(agent_id.starts_with("contract-a-agy-"), "got {agent_id}");
    assert_eq!(sessions[0]["name"], agent_id);
    assert_eq!(sessions[0]["nickname"], "contract-a-agy");
    assert_eq!(sessions[0]["agent"], "agy");
    assert_eq!(sessions[0]["status"], "working");

    // Spawning a second agent with the EXACT same display name must yield a distinct unique ID
    // and monotonically increment the display name instead of clashing.
    let (st6, dup_resp) = json_req(
        &app,
        "POST",
        "/api/v1/agents",
        Some(
            serde_json::to_value(SpawnAgentRequest {
                name: "contract-a-agy".into(),
                runtime: AgentRuntime::Agy,
                role: "worker".into(),
                host_id: None,
                infra_id: None,
                sandbox_id: None,
                project_id: Some(project_id.clone()),
                integration_id: None,
                mcp_ids: Vec::new(),
                workspace_seed: None,
                initial_prompt: None,
                yolo: false,
                permission_mode: None,
                execution_target: Default::default(),
                execution_distro: None,
                model: None,
                effort: None,
                transport: Default::default(),
                worktree_mode: Default::default(),
                worktree_branch: None,
                shared_worktree_agent_id: None,
            })
            .unwrap(),
        ),
    )
    .await;
    assert_eq!(st6, StatusCode::OK);
    let second_id = dup_resp["agent"]["entity_id"].as_str().unwrap();
    assert!(second_id.starts_with("contract-a-agy-"), "got {second_id}");
    assert_ne!(second_id, agent_id, "duplicate display names must never share an ID");
    assert_eq!(dup_resp["agent"]["name"], "contract-a-agy-2");
}

#[tokio::test]
async fn least_permissible_invoice_draft_phone_review_and_send_workflow() {
    let store = Store::open_in_memory().unwrap();
    let mut cfg = AppConfig::default();
    cfg.enable_local_agent_exec = false;
    cfg.spi_auth_token = "test-spi-token".into();
    let state = AppState::new(cfg, store);
    let app = build_router(state.clone());

    // Register the billing-agent entity so fail-closed requester entity policy checks recognize it
    state
        .store
        .upsert_entity(UpsertEntityRequest {
            id: Some("billing-agent".into()),
            kind: EntityKind::Agent,
            name: "Billing Agent".into(),
            status: EntityStatus::Idle,
            parent_id: None,
            labels: Default::default(),
            attributes: Default::default(),
        })
        .unwrap();

    // Register invoice.create_draft (2-phase review workflow) and invoice.send (host-only)
    let draft_tool = ToolDefinition {
        name: "invoice.create_draft".into(),
        provider_id: "metrodeck-tools-invoice".into(),
        version: "0.2.1".into(),
        category: "billing".into(),
        description: "Generate a draft invoice and ping operator phone to review & send".into(),
        args_hint: r#"{"client":"Acme","amount":2500,"currency":"USD","memo":"Nov milestone"}"#
            .into(),
        transport: ToolTransport::Builtin,
        endpoint: String::new(),
        args: vec![],
        auth_token: None,
        timeout_ms: 10_000,
        default_effect: PolicyEffect::Deny, // least-permissible!
        expose_to_lockai: true,
        declared_permissions: DeclaredToolPermissions {
            lockai_capabilities: vec!["invoice.create_draft".into()],
            required_domains: vec!["api.invoicing.internal".into()],
            required_secrets: vec!["INVOICE_API_KEY".into()],
            requires_operator_opt_in: false,
        },
        review_workflow: Some(ReviewWorkflowSpec {
            follow_up_tool: "invoice.send".into(),
            review_title: "Review & Send Invoice".into(),
            notify_priority: "high".into(),
        }),
        compatibility: Default::default(),
        compatibility_report: None,
        auto_disabled_reason: None,
        enabled: true,
        metadata: Default::default(),
        registered_at: Utc::now(),
    };

    let send_tool = ToolDefinition {
        name: "invoice.send".into(),
        provider_id: "metrodeck-tools-invoice".into(),
        version: "0.2.1".into(),
        category: "billing".into(),
        description: "Send an approved invoice using host-side credentials".into(),
        args_hint: r#"{"draft_id":"INV-123"}"#.into(),
        transport: ToolTransport::Builtin,
        endpoint: String::new(),
        args: vec![],
        auth_token: None,
        timeout_ms: 10_000,
        default_effect: PolicyEffect::Deny,
        expose_to_lockai: false, // NEVER exposed directly to untrusted sandboxes
        declared_permissions: Default::default(),
        review_workflow: None,
        compatibility: Default::default(),
        compatibility_report: None,
        auto_disabled_reason: None,
        enabled: true,
        metadata: Default::default(),
        registered_at: Utc::now(),
    };

    state.tools.register_builtin_tool(draft_tool).unwrap();
    state.tools.register_builtin_tool(send_tool).unwrap();

    // 1. Before granting permission, calling invoice.create_draft MUST fail closed (Deny)
    let spi_req = LockAiInvokeRequest {
        tool: "invoice.create_draft".into(),
        sandbox_id: "sbx-contract-a".into(),
        session_id: "sess-1".into(),
        agent_name: "billing-agent".into(),
        args: json!({"client": "Acme Corp", "amount": 2500.0, "currency": "USD", "memo": "Sprint 4"}),
        metadata: Default::default(),
    };
    // 0. Unauthenticated SPI invoke MUST fail closed with 401
    let (st_unauth, _) = json_req(
        &app,
        "POST",
        "/spi/lockai/invoke",
        Some(serde_json::to_value(&spi_req).unwrap()),
    )
    .await;
    assert_eq!(st_unauth, StatusCode::UNAUTHORIZED);

    let (st_denied, denied_v) = json_req_with_bearer(
        &app,
        "POST",
        "/spi/lockai/invoke",
        Some("test-spi-token"),
        Some(serde_json::to_value(&spi_req).unwrap()),
    )
    .await;
    assert_eq!(st_denied, StatusCode::OK);
    let denied: LockAiInvokeResponse = serde_json::from_value(denied_v).unwrap();
    assert!(!denied.ok, "least-permissible default must deny unapproved tool");

    // 2. Grant scoped permission for billing-agent to create drafts (still cannot send directly!)
    let rule = PermissionRule {
        id: "rule-billing-draft".into(),
        subject: "entity:billing-agent".into(),
        capability: "invoice.create_draft".into(),
        effect: PolicyEffect::Allow,
        expires_at: None,
        reason: "allow agent to create invoice drafts for phone review".into(),
    };
    assert_eq!(
        json_req(
            &app,
            "POST",
            "/api/v1/permissions",
            Some(serde_json::to_value(&rule).unwrap())
        )
        .await
        .0,
        StatusCode::OK
    );

    // 3. Agent invokes invoice.create_draft via lock-ai SPI -> draft created + phone pinged!
    let (st_inv, inv_v) = json_req_with_bearer(
        &app,
        "POST",
        "/spi/lockai/invoke",
        Some("test-spi-token"),
        Some(serde_json::to_value(&spi_req).unwrap()),
    )
    .await;
    assert_eq!(st_inv, StatusCode::OK);
    let inv: LockAiInvokeResponse = serde_json::from_value(inv_v).unwrap();
    assert!(inv.ok);
    let approval_id = inv
        .metadata
        .get("approval_id")
        .expect("2-phase tool must produce approval_id")
        .clone();

    // Verify phone notification was queued
    let (_, notifs) = json_req(&app, "GET", "/api/v1/notifications", None).await;
    assert_eq!(notifs["notifications"].as_array().unwrap().len(), 1);
    assert_eq!(notifs["notifications"][0]["title"], "Review & Send Invoice");

    // 4. Operator approves from Android phone over durable sync (with idempotency key!)
    let approve_cmd = SyncRequest {
        client_id: "android-pixel".into(),
        after_seq: 0,
        limit: 100,
        commands: vec![ClientCommand {
            command_id: "cmd-approve-inv-1".into(),
            client_id: "android-pixel".into(),
            queued_at: Utc::now(),
            action: CommandAction::DecideApproval {
                approval_id: approval_id.clone(),
                decision: DecideApprovalRequest {
                    approve: true,
                    note: Some("Looks good, send it!".into()),
                    decided_by: Some("android-owner".into()),
                    override_args: Some(json!({"memo": "Sprint 4 - Approved"})),
                },
            },
        }],
    };
    let (st_ap, ap_v) = json_req(
        &app,
        "POST",
        "/api/v1/sync",
        Some(serde_json::to_value(&approve_cmd).unwrap()),
    )
    .await;
    assert_eq!(st_ap, StatusCode::OK);
    let ap_sync: SyncResponse = serde_json::from_value(ap_v).unwrap();
    assert!(ap_sync.acks[0].ok);
    let approval_res = ap_sync.acks[0].result.as_ref().unwrap();
    assert_eq!(
        serde_json::from_value::<ApprovalStatus>(approval_res["status"].clone()).unwrap(),
        ApprovalStatus::Fulfilled
    );
    assert_eq!(approval_res["execution_result"]["status"], "sent");

    // Retry exact same approval command after ambiguous subway drop -> deduplicated, NOT double-sent!
    let (_, retry_v) = json_req(
        &app,
        "POST",
        "/api/v1/sync",
        Some(serde_json::to_value(&approve_cmd).unwrap()),
    )
    .await;
    let retry_sync: SyncResponse = serde_json::from_value(retry_v).unwrap();
    assert!(retry_sync.acks[0].deduplicated);
}

#[tokio::test]
async fn lockai_permission_request_and_infra_ups_dashboard_overview() {
    let store = Store::open_in_memory().unwrap();
    let mut cfg = AppConfig::default();
    cfg.enable_local_agent_exec = false;
    cfg.spi_auth_token = "test-spi-token".into();
    let state = AppState::new(cfg, store);
    let app = build_router(state.clone());

    // Register the billing-agent entity so fail-closed requester entity policy checks recognize it
    state
        .store
        .upsert_entity(UpsertEntityRequest {
            id: Some("billing-agent".into()),
            kind: EntityKind::Agent,
            name: "Billing Agent".into(),
            status: EntityStatus::Idle,
            parent_id: None,
            labels: Default::default(),
            attributes: Default::default(),
        })
        .unwrap();

    // 1. Sandboxed agent submits a permission request via lock-ai SPI -> deferred to human phone
    let req_ev = LockAiPluginRequestEvent {
        event: "agent.request".into(),
        request: LockAiAgentRequest {
            id: "req_docs_1".into(),
            sandbox_id: "sbx-game-b".into(),
            session_id: "sess-planner".into(),
            agent_name: "planner".into(),
            kind: "permission".into(),
            title: "Allow docs.rs".into(),
            justification: "Need Bevy crate docs".into(),
            target: "docs.rs".into(),
            scope: "session".into(),
            ttl_seconds: 1800,
            spec: None,
            metadata: Default::default(),
            status: "pending".into(),
            created_at: Some(Utc::now()),
        },
    };
    let (st_r, dec_v) = json_req_with_bearer(
        &app,
        "POST",
        "/spi/lockai/request",
        Some("test-spi-token"),
        Some(serde_json::to_value(&req_ev).unwrap()),
    )
    .await;
    assert_eq!(st_r, StatusCode::OK);
    let dec: LockAiPluginRequestDecision = serde_json::from_value(dec_v).unwrap();
    assert_eq!(dec.action, "defer");
    assert!(dec.metadata.contains_key("approval_id"));

    // 2. Ingest UPS on-battery telemetry for homelab infra monitoring
    let ups = InfraTelemetryIngest {
        node_id: "ups-main".into(),
        name: "Homelab Rack UPS".into(),
        kind: InfraKind::Ups,
        health: None,
        compute: None,
        ups: Some(UpsTelemetry {
            status: "OB".into(),
            battery_charge_pct: Some(22.0),
            battery_runtime_sec: Some(420),
            load_pct: Some(38.0),
            input_voltage: Some(0.0),
            output_watts: Some(310.0),
        }),
        labels: [("rack".into(), "closet".into())].into_iter().collect(),
        extra: Value::Null,
    };
    let (st_i, _) = json_req(
        &app,
        "POST",
        "/api/v1/infra/telemetry",
        Some(serde_json::to_value(&ups).unwrap()),
    )
    .await;
    assert_eq!(st_i, StatusCode::OK);

    // 3. Query unified dashboard overview
    let (st_ov, ov_v) = json_req(&app, "GET", "/api/v1/dashboard/overview", None).await;
    assert_eq!(st_ov, StatusCode::OK);
    let ov: DashboardOverview = serde_json::from_value(ov_v).unwrap();
    assert_eq!(ov.pending_approvals, 1);
    assert_eq!(ov.infra_nodes.len(), 1);
    assert_eq!(ov.infra_nodes[0].health, HealthState::Critical);
}

#[tokio::test]
async fn project_linked_resources_roundtrip_via_durable_sync() {
    let store = Store::open_in_memory().unwrap();
    let mut cfg = AppConfig::default();
    cfg.enable_local_agent_exec = false;
    let state = AppState::new(cfg, store);
    let app = build_router(state.clone());

    // Register the billing-agent entity so fail-closed requester entity policy checks recognize it
    state
        .store
        .upsert_entity(UpsertEntityRequest {
            id: Some("billing-agent".into()),
            kind: EntityKind::Agent,
            name: "Billing Agent".into(),
            status: EntityStatus::Idle,
            parent_id: None,
            labels: Default::default(),
            attributes: Default::default(),
        })
        .unwrap();

    // Create project
    let (st, pv) = json_req(
        &app,
        "POST",
        "/api/v1/projects",
        Some(
            serde_json::to_value(CreateProjectRequest {
                name: "Contract A".into(),
                description: "Client project".into(),
                category: "contract".into(),
                workspace_seed: None,
                default_host_id: None,
                allowed_capabilities: vec![],
                resources: vec![],
                metadata: Default::default(),
                git: None,
            })
            .unwrap(),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let project_id = pv["project"]["id"].as_str().unwrap().to_string();

    // Link GitHub repo and lock-ai sandbox via idempotent /api/v1/sync
    let link_req = SyncRequest {
        client_id: "desktop-1".into(),
        after_seq: 0,
        limit: 50,
        commands: vec![
            ClientCommand {
                command_id: "cmd-link-gh".into(),
                client_id: "desktop-1".into(),
                queued_at: Utc::now(),
                action: CommandAction::LinkProjectResource {
                    project_id: project_id.clone(),
                    resource: LinkProjectResourceRequest {
                        kind: ProjectResourceKind::GithubRepo,
                        label: "acme/contract-a-api".into(),
                        target: "https://github.com/acme/contract-a-api".into(),
                        metadata: Default::default(),
                    },
                },
            },
            ClientCommand {
                command_id: "cmd-link-sbx".into(),
                client_id: "desktop-1".into(),
                queued_at: Utc::now(),
                action: CommandAction::LinkProjectResource {
                    project_id: project_id.clone(),
                    resource: LinkProjectResourceRequest {
                        kind: ProjectResourceKind::LockAiSandbox,
                        label: "contract-a-pod".into(),
                        target: "sbx-contract-a".into(),
                        metadata: Default::default(),
                    },
                },
            },
        ],
    };
    let (st_sync, sv) = json_req(
        &app,
        "POST",
        "/api/v1/sync",
        Some(serde_json::to_value(&link_req).unwrap()),
    )
    .await;
    assert_eq!(st_sync, StatusCode::OK);
    let sr: SyncResponse = serde_json::from_value(sv).unwrap();
    assert!(sr.acks.iter().all(|a| a.ok));
    let resources = sr.acks[1].result.as_ref().unwrap()["resources"]
        .as_array()
        .unwrap();
    assert_eq!(resources.len(), 2);
    let first_res_id = resources[0]["id"].as_str().unwrap().to_string();

    // Unlink first resource via REST DELETE
    let (st_del, dv) = json_req(
        &app,
        "DELETE",
        &format!("/api/v1/projects/{project_id}/resources/{first_res_id}"),
        None,
    )
    .await;
    assert_eq!(st_del, StatusCode::OK);
    assert_eq!(dv["project"]["resources"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn isolated_provider_integrations_wire_credentials_to_lockai_sessions() {
    use std::sync::{Arc, Mutex};
    use axum::{routing::{get, post}, Json, Router};

    // Start a mock lock-ai control plane server that captures sandbox & session requests.
    let captured_sandbox: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let captured_session: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));

    let sb_cap = captured_sandbox.clone();
    let sess_cap = captured_session.clone();
    let mock_lockai = Router::new()
        .route("/api/health", get(|| async { Json(json!({ "ok": true })) }))
        .route(
            "/api/sandboxes",
            post(move |Json(body): Json<Value>| {
                let sb_cap = sb_cap.clone();
                async move {
                    *sb_cap.lock().unwrap() = Some(body);
                    Json(json!({ "id": "sbx-mock-1" }))
                }
            }),
        )
        .route(
            "/api/sandboxes/{id}/sessions",
            post(move |Json(body): Json<Value>| {
                let sess_cap = sess_cap.clone();
                async move {
                    *sess_cap.lock().unwrap() = Some(body);
                    Json(json!({ "id": "sess-mock-1", "session_id": "sess-mock-1" }))
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_lockai).await;
    });

    let tmp_creds = std::env::temp_dir().join(format!(
        "ae-test-creds-{}",
        uuid::Uuid::now_v7().simple()
    ));
    let mut cfg = AppConfig::default();
    cfg.enable_local_agent_exec = false;
    cfg.credentials_dir = tmp_creds.clone();

    let store = Store::open_in_memory().unwrap();
    let state = AppState::new(cfg, store);
    let app = build_router(state.clone());

    // Register the billing-agent entity so fail-closed requester entity policy checks recognize it
    state
        .store
        .upsert_entity(UpsertEntityRequest {
            id: Some("billing-agent".into()),
            kind: EntityKind::Agent,
            name: "Billing Agent".into(),
            status: EntityStatus::Idle,
            parent_id: None,
            labels: Default::default(),
            attributes: Default::default(),
        })
        .unwrap();

    // 1. Default catalog starts strictly Disconnected & isolated from host user creds.
    let (st_list, lv) = json_req(&app, "GET", "/api/v1/integrations", None).await;
    assert_eq!(st_list, StatusCode::OK);
    assert_eq!(lv["isolated_from_host_user"], true);
    let list = lv["integrations"].as_array().unwrap();
    assert!(list.iter().any(|i| i["id"] == "int_anthropic" && i["status"] == "disconnected"));
    assert!(list.iter().any(|i| i["id"] == "int_gemini" && i["status"] == "disconnected"));
    assert!(list.iter().any(|i| i["id"] == "int_openai" && i["status"] == "disconnected"));

    // 2. Spawning an agent with an explicit disconnected integration fails closed.
    let (st_fail, _) = json_req(
        &app,
        "POST",
        "/api/v1/agents",
        Some(json!({
            "name": "claude-unauthed",
            "runtime": "claude",
            "integration_id": "int_anthropic"
        })),
    )
    .await;
    assert_eq!(st_fail, StatusCode::BAD_REQUEST);

    // 3. Connect Anthropic via isolated credentials (raw secret must NEVER appear in API JSON).
    let raw_secret = "sk-ant-isolated-test-9999";
    let (st_cred, cv) = json_req(
        &app,
        "POST",
        "/api/v1/integrations/int_anthropic/credentials",
        Some(json!({
            "secret": raw_secret,
            "account_label": "work@example.com",
            "default_model": "claude-sonnet-4-5"
        })),
    )
    .await;
    assert_eq!(st_cred, StatusCode::OK);
    assert_eq!(cv["integration"]["status"], "connected");
    assert_eq!(cv["integration"]["account_label"], "work@example.com");
    let serialized = serde_json::to_string(&cv).unwrap();
    assert!(!serialized.contains(raw_secret), "raw secret must never leak into API responses");

    // 4. Register mock lock-ai host and spawn a Claude Code agent — it should auto-select
    //    `int_anthropic` and inject isolated mounts + env into lock-ai!
    let (st_host, _) = json_req(
        &app,
        "POST",
        "/api/v1/hosts",
        Some(json!({
            "id": "mock-lockai",
            "name": "Mock Lock-AI",
            "provider": "local",
            "lockai_endpoint": format!("http://{mock_addr}"),
            "default_driver": "bwrap",
            "multi_tenant_vm": false,
            "config": {}
        })),
    )
    .await;
    assert_eq!(st_host, StatusCode::OK);

    let (st_spawn, spv) = json_req(
        &app,
        "POST",
        "/api/v1/agents",
        Some(json!({
            "name": "claude-worker-1",
            "runtime": "claude",
            "role": "coder",
            "host_id": "mock-lockai"
        })),
    )
    .await;
    assert_eq!(st_spawn, StatusCode::OK);
    assert_eq!(spv["agent"]["integration_id"], "int_anthropic");

    let sb_body = captured_sandbox.lock().unwrap().clone().expect("lock-ai create_sandbox called");
    let mounts = sb_body["read_only_mounts"].as_array().expect("read_only_mounts sent");
    assert_eq!(mounts.len(), 1);
    assert_eq!(mounts[0]["target"], "/etc/metrodeck/creds/int_anthropic");
    assert!(mounts[0]["source"].as_str().unwrap().contains("int_anthropic"));

    let sess_body = captured_session.lock().unwrap().clone().expect("lock-ai create_session called");
    assert_eq!(sess_body["env"]["CLAUDE_CONFIG_DIR"], "/etc/metrodeck/creds/int_anthropic/claude");
    assert_eq!(sess_body["env"]["ANTHROPIC_API_KEY"], raw_secret);
    assert_eq!(sess_body["env"]["ANTHROPIC_MODEL"], "claude-sonnet-4-5");
    assert_eq!(sess_body["env"]["METRODECK_INTEGRATION_ID"], "int_anthropic");

    // 5. Logout wipes isolated credentials and returns status to disconnected.
    let (st_out, ov) = json_req(&app, "POST", "/api/v1/integrations/int_anthropic/logout", None).await;
    assert_eq!(st_out, StatusCode::OK);
    assert_eq!(ov["integration"]["status"], "disconnected");
    assert!(!tmp_creds.join("int_anthropic").join("vault.json").exists());

    let _ = std::fs::remove_dir_all(&tmp_creds);
}

#[tokio::test]
async fn per_session_and_bulk_account_sync_across_multiple_accounts() {
    let tmp_creds = std::env::temp_dir().join(format!(
        "ae-test-multi-acc-{}",
        uuid::Uuid::now_v7().simple()
    ));
    let mut cfg = AppConfig::default();
    cfg.enable_local_agent_exec = false;
    cfg.credentials_dir = tmp_creds.clone();

    let store = Store::open_in_memory().unwrap();
    let state = AppState::new(cfg, store);
    let app = build_router(state.clone());

    // Register the billing-agent entity so fail-closed requester entity policy checks recognize it
    state
        .store
        .upsert_entity(UpsertEntityRequest {
            id: Some("billing-agent".into()),
            kind: EntityKind::Agent,
            name: "Billing Agent".into(),
            status: EntityStatus::Idle,
            parent_id: None,
            labels: Default::default(),
            attributes: Default::default(),
        })
        .unwrap();

    // 1. Connect two Anthropic (Claude Code) accounts + one Gemini account.
    assert_eq!(
        json_req(
            &app,
            "POST",
            "/api/v1/integrations/int_anthropic/credentials",
            Some(json!({ "secret": "sk-ant-personal-1111", "account_label": "personal@example.com" }))
        )
        .await
        .0,
        StatusCode::OK
    );

    let (st_acc2, acc2_v) = json_req(
        &app,
        "POST",
        "/api/v1/integrations",
        Some(json!({
            "name": "Claude Code",
            "provider": "anthropic",
            "is_default": false
        })),
    )
    .await;
    assert_eq!(st_acc2, StatusCode::OK);
    let acc2_id = acc2_v["integration"]["id"].as_str().unwrap().to_string();

    assert_eq!(
        json_req(
            &app,
            "POST",
            &format!("/api/v1/integrations/{acc2_id}/credentials"),
            Some(json!({ "secret": "sk-ant-work-2222", "account_label": "work@company.com" }))
        )
        .await
        .0,
        StatusCode::OK
    );

    assert_eq!(
        json_req(
            &app,
            "POST",
            "/api/v1/integrations/int_gemini/credentials",
            Some(json!({ "secret": "AIza-gemini-3333", "account_label": "dev@gmail.com" }))
        )
        .await
        .0,
        StatusCode::OK
    );

    // 2. Spawn 2 Claude sessions + 1 AGY session.
    let (_, s1) = json_req(
        &app,
        "POST",
        "/api/v1/agents",
        Some(json!({ "name": "claude-a", "runtime": "claude" })),
    )
    .await;
    let claude_a = s1["agent"]["entity_id"].as_str().unwrap().to_string();
    assert_eq!(s1["agent"]["integration_id"], "int_anthropic");

    let (_, s2) = json_req(
        &app,
        "POST",
        "/api/v1/agents",
        Some(json!({ "name": "claude-b", "runtime": "claude" })),
    )
    .await;
    let claude_b = s2["agent"]["entity_id"].as_str().unwrap().to_string();
    assert_eq!(s2["agent"]["integration_id"], "int_anthropic");

    let (_, s3) = json_req(
        &app,
        "POST",
        "/api/v1/agents",
        Some(json!({ "name": "agy-a", "runtime": "agy" })),
    )
    .await;
    let agy_a = s3["agent"]["entity_id"].as_str().unwrap().to_string();
    assert_eq!(s3["agent"]["integration_id"], "int_gemini");

    // 3. Per-session switch: move ONLY `claude-a` to `acc2_id`.
    let (st_one, one_v) = json_req(
        &app,
        "PATCH",
        &format!("/api/v1/agents/{claude_a}/integration"),
        Some(json!({ "integration_id": acc2_id, "restart_tmux": false })),
    )
    .await;
    assert_eq!(st_one, StatusCode::OK);
    assert_eq!(one_v["agent"]["integration_id"], acc2_id);

    // Cross-provider assignment must fail closed (cannot assign Gemini account to Claude session).
    let (st_bad, _) = json_req(
        &app,
        "PATCH",
        &format!("/api/v1/agents/{claude_a}/integration"),
        Some(json!({ "integration_id": "int_gemini", "restart_tmux": false })),
    )
    .await;
    assert_eq!(st_bad, StatusCode::BAD_REQUEST);

    // 4. Bulk sync: sync ALL Claude sessions to `acc2_id` (and verify AGY stays on `int_gemini`!).
    let (st_sync, sync_v) = json_req(
        &app,
        "POST",
        &format!("/api/v1/integrations/{acc2_id}/apply-sessions"),
        Some(json!({ "set_as_default": true, "restart_tmux": false })),
    )
    .await;
    assert_eq!(st_sync, StatusCode::OK);
    // `claude_a` was moved to `acc2_id` above, so only `claude_b` needs switching.
    assert_eq!(sync_v["updated_count"], 1);
    assert_eq!(sync_v["already_on_count"], 1);
    assert_eq!(sync_v["integration"]["is_default"], true);

    let (_, agents_v) = json_req(&app, "GET", "/api/v1/agents", None).await;
    let agents = agents_v["agents"].as_array().unwrap();
    let find_int = |eid: &str| {
        agents
            .iter()
            .find(|a| a["entity_id"] == eid)
            .unwrap()["integration_id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(find_int(&claude_a), acc2_id);
    assert_eq!(find_int(&claude_b), acc2_id);
    assert_eq!(find_int(&agy_a), "int_gemini");

    // 5. Syncing again leaves sessions already on the account alone (no conversation reset).
    let (st_again, again_v) = json_req(
        &app,
        "POST",
        &format!("/api/v1/integrations/{acc2_id}/apply-sessions"),
        Some(json!({ "set_as_default": true, "restart_tmux": false })),
    )
    .await;
    assert_eq!(st_again, StatusCode::OK);
    assert_eq!(again_v["updated_count"], 0);
    assert_eq!(again_v["already_on_count"], 2);

    // 6. A peer machine's account is never applied here, even if the id exists locally:
    // with the peer unreachable the request fails instead of switching local sessions.
    let (st_peer, _) = json_req(
        &app,
        "POST",
        "/api/v1/integrations/int_anthropic/apply-sessions?infra_id=labhost-daemon",
        Some(json!({ "set_as_default": true, "restart_tmux": false })),
    )
    .await;
    assert_eq!(st_peer, StatusCode::BAD_GATEWAY);
    assert_eq!(find_int(&claude_a), acc2_id);

    let _ = std::fs::remove_dir_all(&tmp_creds);
}

#[tokio::test]
async fn github_and_gitlab_integrations_verify_tokens_list_repos_and_inject_agent_git_creds() {
    use axum::{
        http::HeaderMap,
        routing::{get, post},
        Json, Router,
    };
    use std::sync::{Arc, Mutex};

    let tmp_root = std::env::temp_dir().join(format!(
        "ae-test-forges-{}",
        uuid::Uuid::now_v7().simple()
    ));
    let tmp_creds = tmp_root.join("creds");
    let tmp_ws = tmp_root.join("workspaces");
    let bare_gh_repo = tmp_root.join("bare-gh.git");
    std::fs::create_dir_all(&bare_gh_repo).unwrap();
    let init_bare = std::process::Command::new("git")
        .args(["init", "--bare"])
        .current_dir(&bare_gh_repo)
        .output()
        .unwrap();
    assert!(init_bare.status.success());
    let bare_gh_url = spawn_test_git_http_server(bare_gh_repo.clone()).await;

    // Mock GitHub & GitLab REST APIs + mock lock-ai server
    let gh_clone_url = bare_gh_url.clone();
    let gh_clone_url_list = bare_gh_url.clone();
    let mock_gh = Router::new()
        .route(
            "/user",
            get(|headers: HeaderMap| async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if auth == "Bearer ghp_valid_test_token_12345" {
                    (
                        StatusCode::OK,
                        Json(json!({
                            "login": "octo-dev",
                            "name": "Octo Developer",
                            "email": "octo@example.com"
                        })),
                    )
                } else {
                    (StatusCode::UNAUTHORIZED, Json(json!({ "message": "Bad credentials" })))
                }
            }),
        )
        .route(
            "/user/repos",
            get(move || {
                let url = gh_clone_url_list.clone();
                async move {
                    Json(json!([{
                        "name": "demo-app",
                        "full_name": "octo-dev/demo-app",
                        "owner": { "login": "octo-dev" },
                        "clone_url": url,
                        "html_url": "https://github.com/octo-dev/demo-app",
                        "default_branch": "main",
                        "private": true,
                        "description": "Demo repo"
                    }]))
                }
            })
            .post(move |Json(body): Json<Value>| {
                let url = gh_clone_url.clone();
                async move {
                    let name = body["name"].as_str().unwrap_or("new-repo");
                    Json(json!({
                        "name": name,
                        "full_name": format!("octo-dev/{name}"),
                        "owner": { "login": "octo-dev" },
                        "clone_url": url,
                        "html_url": format!("https://github.com/octo-dev/{name}"),
                        "default_branch": "main",
                        "private": body["private"].as_bool().unwrap_or(true),
                        "description": body["description"].as_str().unwrap_or("")
                    }))
                }
            }),
        );

    let mock_gl = Router::new()
        .route(
            "/user",
            get(|headers: HeaderMap| async move {
                let tok = headers
                    .get("private-token")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if tok == "glpat-valid-test-token-98765" {
                    (
                        StatusCode::OK,
                        Json(json!({
                            "username": "tanuki-ops",
                            "name": "Tanuki Ops",
                            "email": "tanuki@gitlab.example"
                        })),
                    )
                } else {
                    (StatusCode::UNAUTHORIZED, Json(json!({ "message": "401 Unauthorized" })))
                }
            }),
        )
        .route(
            "/projects",
            get(|| async {
                Json(json!([{
                    "name": "infra-playbook",
                    "path_with_namespace": "homelab/infra-playbook",
                    "namespace": { "full_path": "homelab" },
                    "http_url_to_repo": "https://gitlab.example/homelab/infra-playbook.git",
                    "web_url": "https://gitlab.example/homelab/infra-playbook",
                    "default_branch": "main",
                    "visibility": "private",
                    "description": "Homelab IaC"
                }]))
            }),
        );

    let captured_sandbox: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let captured_session: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let sb_cap = captured_sandbox.clone();
    let sess_cap = captured_session.clone();
    let mock_lockai = Router::new()
        .route("/api/health", get(|| async { Json(json!({ "ok": true })) }))
        .route(
            "/api/sandboxes",
            post(move |Json(body): Json<Value>| {
                let sb_cap = sb_cap.clone();
                async move {
                    *sb_cap.lock().unwrap() = Some(body);
                    Json(json!({ "id": "sbx-git-1" }))
                }
            }),
        )
        .route(
            "/api/sandboxes/{id}/sessions",
            post(move |Json(body): Json<Value>| {
                let sess_cap = sess_cap.clone();
                async move {
                    *sess_cap.lock().unwrap() = Some(body);
                    Json(json!({ "id": "sess-git-1", "session_id": "sess-git-1" }))
                }
            }),
        );

    let gh_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gh_addr = gh_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(gh_listener, mock_gh).await;
    });

    let gl_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gl_addr = gl_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(gl_listener, mock_gl).await;
    });

    let lk_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let lk_addr = lk_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(lk_listener, mock_lockai).await;
    });

    let mut cfg = AppConfig::default();
    cfg.enable_local_agent_exec = false;
    cfg.spi_auth_token = "test-spi-token".into();
    cfg.credentials_dir = tmp_creds.clone();
    cfg.workspaces_dir = tmp_ws.clone();
    let app = build_router(AppState::new(cfg, Store::open_in_memory().unwrap()));

    // 1. Default catalog includes GitHub & GitLab disconnected by default.
    let (st, lv) = json_req(&app, "GET", "/api/v1/integrations", None).await;
    assert_eq!(st, StatusCode::OK);
    let list = lv["integrations"].as_array().unwrap();
    assert!(list.iter().any(|i| i["id"] == "int_github" && i["status"] == "disconnected"));
    assert!(list.iter().any(|i| i["id"] == "int_gitlab" && i["status"] == "disconnected"));

    // Point int_github & int_gitlab api_base_url at our mock servers for deterministic verification.
    assert_eq!(
        json_req(
            &app,
            "POST",
            "/api/v1/integrations",
            Some(json!({
                "id": "int_github",
                "name": "GitHub",
                "provider": "github",
                "is_default": true,
                "metadata": {
                    "hostname": "github.com",
                    "api_base_url": format!("http://{gh_addr}")
                }
            }))
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        json_req(
            &app,
            "POST",
            "/api/v1/integrations",
            Some(json!({
                "id": "int_gitlab",
                "name": "GitLab",
                "provider": "gitlab",
                "is_default": true,
                "metadata": {
                    "hostname": "gitlab.example",
                    "api_base_url": format!("http://{gl_addr}")
                }
            }))
        )
        .await
        .0,
        StatusCode::OK
    );

    // 2. Invalid token is rejected with HTTP 400.
    let (st_bad, _) = json_req(
        &app,
        "POST",
        "/api/v1/integrations/int_github/credentials",
        Some(json!({ "secret": "ghp_invalid_token" })),
    )
    .await;
    assert_eq!(st_bad, StatusCode::BAD_REQUEST);

    // 3. Valid GitHub & GitLab PATs verify cleanly, auto-populate user info, and never leak raw tokens.
    let gh_secret = "ghp_valid_test_token_12345";
    let (st_gh, gh_v) = json_req(
        &app,
        "POST",
        "/api/v1/integrations/int_github/credentials",
        Some(json!({ "secret": gh_secret })),
    )
    .await;
    assert_eq!(st_gh, StatusCode::OK);
    assert_eq!(gh_v["integration"]["status"], "connected");
    assert_eq!(gh_v["integration"]["account_label"], "@octo-dev (Octo Developer)");
    assert_eq!(gh_v["integration"]["metadata"]["git_user_email"], "octo@example.com");
    assert!(!serde_json::to_string(&gh_v).unwrap().contains(gh_secret));

    let gl_secret = "glpat-valid-test-token-98765";
    let (st_gl, gl_v) = json_req(
        &app,
        "POST",
        "/api/v1/integrations/int_gitlab/credentials",
        Some(json!({ "secret": gl_secret, "hostname": "gitlab.example" })),
    )
    .await;
    assert_eq!(st_gl, StatusCode::OK);
    assert_eq!(gl_v["integration"]["status"], "connected");
    assert_eq!(gl_v["integration"]["account_label"], "@tanuki-ops (Tanuki Ops)");
    assert!(!serde_json::to_string(&gl_v).unwrap().contains(gl_secret));

    // 4. List remote repositories from both GitHub & GitLab integrations.
    let (st_gh_repos, gh_repos) =
        json_req(&app, "GET", "/api/v1/integrations/int_github/repos", None).await;
    assert_eq!(st_gh_repos, StatusCode::OK);
    assert_eq!(gh_repos["repos"][0]["full_name"], "octo-dev/demo-app");

    let (st_gl_repos, gl_repos) =
        json_req(&app, "GET", "/api/v1/integrations/int_gitlab/repos", None).await;
    assert_eq!(st_gl_repos, StatusCode::OK);
    assert_eq!(gl_repos["repos"][0]["full_name"], "homelab/infra-playbook");

    // 5. Create a new project ALREADY hooked up to Git (`create_remote` -> local git init + initial commit + push!).
    let (st_proj, proj_v) = json_req(
        &app,
        "POST",
        "/api/v1/projects",
        Some(json!({
            "name": "Ship Fast App",
            "description": "Created hooked up to GitHub",
            "category": "side_project",
            "git": {
                "mode": "create_remote",
                "integration_id": "int_github",
                "repo_name": "ship-fast-app",
                "private": true,
                "default_branch": "main",
                "create_readme": true,
                "push_initial_commit": true
            }
        })),
    )
    .await;
    assert_eq!(st_proj, StatusCode::OK, "create_project failed: {proj_v}");
    let project_id = proj_v["project"]["id"].as_str().unwrap().to_string();
    let local_ws = proj_v["project"]["workspace_seed"].as_str().unwrap().to_string();
    assert!(std::path::Path::new(&local_ws).join(".git").is_dir());
    assert!(std::path::Path::new(&local_ws).join("README.md").is_file());
    assert_eq!(proj_v["project"]["metadata"]["git_integration_id"], "int_github");
    assert_eq!(proj_v["project"]["resources"][0]["kind"], "github_repo");

    // 6. Connect Claude + register mock lock-ai host + spawn agent in this project ->
    //    verify BOTH Claude creds AND isolated GitHub/GitLab creds + git credential helper are injected!
    assert_eq!(
        json_req(
            &app,
            "POST",
            "/api/v1/integrations/int_anthropic/credentials",
            Some(json!({ "secret": "sk-ant-test-git-agent" }))
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        json_req(
            &app,
            "POST",
            "/api/v1/hosts",
            Some(json!({
                "id": "mock-lockai-git",
                "name": "Mock Lock-AI Git",
                "provider": "local",
                "lockai_endpoint": format!("http://{lk_addr}"),
                "default_driver": "bwrap",
                "multi_tenant_vm": false,
                "config": {}
            }))
        )
        .await
        .0,
        StatusCode::OK
    );
    let (st_sp, _) = json_req(
        &app,
        "POST",
        "/api/v1/agents",
        Some(json!({
            "name": "git-coder",
            "runtime": "claude",
            "role": "coder",
            "host_id": "mock-lockai-git",
            "project_id": project_id
        })),
    )
    .await;
    assert_eq!(st_sp, StatusCode::OK);

    let sb_body = captured_sandbox.lock().unwrap().clone().unwrap();
    assert_eq!(sb_body["seed_dir"], local_ws);
    let mounts = sb_body["read_only_mounts"].as_array().unwrap();
    assert!(mounts.iter().any(|m| m["target"].as_str().unwrap().contains("git-bundle")));
    assert!(mounts.iter().any(|m| m["target"] == "/etc/metrodeck/creds/int_github"));
    // Security (SRV-R5-L1): Project is scoped to `int_github`, so unrelated forge credentials
    // (`int_gitlab`, `GITLAB_TOKEN`, `GITLAB_HOST`) MUST NOT be mounted/injected into its sandbox!
    assert!(!mounts.iter().any(|m| m["target"] == "/etc/metrodeck/creds/int_gitlab"));

    let sess_body = captured_session.lock().unwrap().clone().unwrap();
    assert_eq!(sess_body["env"]["GH_TOKEN"], gh_secret);
    assert_eq!(sess_body["env"]["GITHUB_TOKEN"], gh_secret);
    assert!(sess_body["env"].get("GITLAB_TOKEN").is_none());
    assert!(sess_body["env"].get("GITLAB_HOST").is_none());
    assert_eq!(sess_body["env"]["GIT_TERMINAL_PROMPT"], "0");
    assert_eq!(sess_body["env"]["GIT_CONFIG_KEY_1"], "credential.helper");
    assert!(sess_body["env"]["GIT_CONFIG_VALUE_1"]
        .as_str()
        .unwrap()
        .contains("git-credential-ae"));

    // 7. Test live Git Status, Push, Fetch, and Pull on the project via REST API AND lock-ai SPI!
    let (st_gstat, gstat) = json_req(
        &app,
        "GET",
        &format!("/api/v1/projects/{project_id}/git/status"),
        None,
    )
    .await;
    assert_eq!(st_gstat, StatusCode::OK);
    assert_eq!(gstat["configured"], true);
    assert_eq!(gstat["branch"], "main");
    assert_eq!(gstat["dirty"], false);

    // Make a new local commit in the project workspace and push via REST API
    std::fs::write(std::path::Path::new(&local_ws).join("hello.txt"), "hello world\n").unwrap();
    assert!(std::process::Command::new("git")
        .args(["add", "hello.txt"])
        .current_dir(&local_ws)
        .status()
        .unwrap()
        .success());
    assert!(std::process::Command::new("git")
        .args(["commit", "-m", "Add hello.txt"])
        .current_dir(&local_ws)
        .status()
        .unwrap()
        .success());

    let (st_push, push_v) = json_req(
        &app,
        "POST",
        &format!("/api/v1/projects/{project_id}/git/push"),
        Some(json!({})),
    )
    .await;
    assert_eq!(st_push, StatusCode::OK, "git push failed: {push_v}");
    assert_eq!(push_v["operation"]["ok"], true);

    // Clone that exact bare repo into a SECOND project using `mode: "clone"` and verify fetch/pull via lock-ai SPI!
    let (st_clone_proj, clone_pv) = json_req(
        &app,
        "POST",
        "/api/v1/projects",
        Some(json!({
            "name": "Ship Fast Mirror",
            "category": "side_project",
            "git": {
                "mode": "clone",
                "remote_url": bare_gh_url
            }
        })),
    )
    .await;
    assert_eq!(st_clone_proj, StatusCode::OK, "clone project failed: {clone_pv}");
    let mirror_id = clone_pv["project"]["id"].as_str().unwrap().to_string();
    let mirror_ws = clone_pv["project"]["workspace_seed"].as_str().unwrap().to_string();
    let mirror_ws_path = std::path::Path::new(&mirror_ws);
    assert!(mirror_ws_path.join("hello.txt").is_file());
    // Verify Clawtree-style `.bare` worktree layout:
    //   <bare_root>/.bare/
    //   <bare_root>/.git       (`gitdir: ./.bare`)
    //   <bare_root>/<branch>/  (checked-out primary worktree with `.git` pointer file)
    assert_eq!(clone_pv["project"]["metadata"]["git_layout"], "bare_worktree");
    let mirror_bare_root = std::path::PathBuf::from(
        clone_pv["project"]["metadata"]["git_bare_root"]
            .as_str()
            .expect("git_bare_root metadata"),
    );
    assert_eq!(mirror_ws_path.parent(), Some(mirror_bare_root.as_path()));
    assert_eq!(
        mirror_ws_path.file_name().and_then(|n| n.to_str()),
        Some("main")
    );
    assert!(mirror_bare_root.join(".bare").is_dir());
    assert_eq!(
        std::fs::read_to_string(mirror_bare_root.join(".git"))
            .unwrap()
            .trim(),
        "gitdir: ./.bare"
    );
    assert!(mirror_ws_path.join(".git").is_file());
    let mirror_wt_git = std::fs::read_to_string(mirror_ws_path.join(".git")).unwrap();
    assert!(
        mirror_wt_git.contains(".bare/worktrees/main"),
        "expected worktree .git pointer into .bare/worktrees/main, got: {mirror_wt_git}"
    );
    let fetch_refspec = std::process::Command::new("git")
        .args(["-C", &mirror_ws, "config", "--get", "remote.origin.fetch"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&fetch_refspec.stdout).trim(),
        "+refs/heads/*:refs/remotes/origin/*"
    );

    // Push a second commit from project 1, then have a sandboxed agent invoke `git.fetch` & `git.pull` via lock-ai SPI!
    std::fs::write(std::path::Path::new(&local_ws).join("second.txt"), "from agent 1\n").unwrap();
    assert!(std::process::Command::new("git")
        .args(["add", "second.txt"])
        .current_dir(&local_ws)
        .status()
        .unwrap()
        .success());
    assert!(std::process::Command::new("git")
        .args(["commit", "-m", "Add second.txt"])
        .current_dir(&local_ws)
        .status()
        .unwrap()
        .success());
    assert_eq!(
        json_req(
            &app,
            "POST",
            &format!("/api/v1/projects/{project_id}/git/push"),
            Some(json!({})),
        )
        .await
        .0,
        StatusCode::OK
    );

    // Register git-coder entity so fail-closed ToolsBridge requester policy checks recognize it
    assert_eq!(
        json_req(
            &app,
            "POST",
            "/api/v1/entities",
            Some(serde_json::to_value(&UpsertEntityRequest {
                id: Some("git-coder".into()),
                kind: EntityKind::Agent,
                name: "Git Coder".into(),
                status: EntityStatus::Idle,
                parent_id: Some(mirror_id.clone()),
                labels: Default::default(),
                attributes: Default::default(),
            }).unwrap()),
        )
        .await
        .0,
        StatusCode::OK
    );

    let spi_fetch = LockAiInvokeRequest {
        tool: "git.fetch".into(),
        sandbox_id: "sbx-git-1".into(),
        session_id: "sess-git-1".into(),
        agent_name: "git-coder".into(),
        args: json!({ "project_id": mirror_id }),
        metadata: Default::default(),
    };
    let (st_sf, sf_v) = json_req_with_bearer(
        &app,
        "POST",
        "/spi/lockai/invoke",
        Some("test-spi-token"),
        Some(serde_json::to_value(&spi_fetch).unwrap()),
    )
    .await;
    assert_eq!(st_sf, StatusCode::OK);
    assert_eq!(sf_v["ok"], true, "spi git.fetch failed: {sf_v}");

    let spi_pull = LockAiInvokeRequest {
        tool: "git.pull".into(),
        sandbox_id: "sbx-git-1".into(),
        session_id: "sess-git-1".into(),
        agent_name: "git-coder".into(),
        args: json!({ "project_id": mirror_id }),
        metadata: Default::default(),
    };
    let (st_spull, spull_v) = json_req_with_bearer(
        &app,
        "POST",
        "/spi/lockai/invoke",
        Some("test-spi-token"),
        Some(serde_json::to_value(&spi_pull).unwrap()),
    )
    .await;
    assert_eq!(st_spull, StatusCode::OK);
    assert_eq!(spull_v["ok"], true, "spi git.pull failed: {spull_v}");
    assert!(
        std::path::Path::new(&mirror_ws).join("second.txt").is_file(),
        "second.txt should exist in mirror workspace after SPI git.pull"
    );

    // Also verify cloning an EMPTY remote repository still constructs a valid `.bare` worktree!
    let empty_bare_repo = tmp_root.join("empty-remote.git");
    std::fs::create_dir_all(&empty_bare_repo).unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "--bare"])
        .current_dir(&empty_bare_repo)
        .status()
        .unwrap()
        .success());
    let empty_bare_url = spawn_test_git_http_server(empty_bare_repo.clone()).await;
    let (st_empty_clone, empty_pv) = json_req(
        &app,
        "POST",
        "/api/v1/projects",
        Some(json!({
            "name": "Empty Worktree Repo",
            "category": "side_project",
            "git": {
                "mode": "clone",
                "remote_url": empty_bare_url
            }
        })),
    )
    .await;
    assert_eq!(st_empty_clone, StatusCode::OK, "empty clone failed: {empty_pv}");
    let empty_id = empty_pv["project"]["id"].as_str().unwrap().to_string();
    let empty_ws = std::path::PathBuf::from(empty_pv["project"]["workspace_seed"].as_str().unwrap());
    let empty_root = std::path::PathBuf::from(
        empty_pv["project"]["metadata"]["git_bare_root"].as_str().unwrap(),
    );
    assert!(empty_root.join(".bare").is_dir());
    assert!(empty_root.join(".git").is_file());
    assert!(empty_ws.join(".git").is_file());
    let (st_empty_stat, empty_stat) = json_req(
        &app,
        "GET",
        &format!("/api/v1/projects/{empty_id}/git/status"),
        None,
    )
    .await;
    assert_eq!(st_empty_stat, StatusCode::OK);
    assert_eq!(empty_stat["configured"], true);

    let _ = std::fs::remove_dir_all(&tmp_root);
}

#[tokio::test]
async fn session_limits_for_subscriptions_and_unified_segmented_api_cost_bar() {
    let tmp_root = std::env::temp_dir().join(format!(
        "ae-test-usage-{}",
        uuid::Uuid::now_v7().simple()
    ));
    let tmp_creds = tmp_root.join("creds");

    let mut cfg = AppConfig::default();
    cfg.enable_local_agent_exec = false;
    cfg.credentials_dir = tmp_creds.clone();
    let store = Store::open_in_memory().unwrap();
    let state = AppState::new(cfg, store.clone());
    let app = build_router(state);

    // 1. Mark `int_anthropic` and `int_openai` as connected OAuth subscriptions and write
    //    realistic isolated session logs (Claude JSONL + Codex native rate_limits JSONL).
    let now = Utc::now();
    let mut claude_sub = store.get_provider_integration("int_anthropic").unwrap();
    claude_sub.status = metrodeck_protocol::IntegrationStatus::Connected;
    claude_sub.auth_method = metrodeck_protocol::IntegrationAuthMethod::CliOAuth;
    claude_sub.account_label = Some("alice@example.com".into());
    store.upsert_provider_integration(claude_sub).unwrap();

    let claude_proj = tmp_creds
        .join("int_anthropic")
        .join("claude")
        .join("projects")
        .join("demo");
    std::fs::create_dir_all(&claude_proj).unwrap();
    let claude_log = serde_json::json!({
        "timestamp": now.to_rfc3339(),
        "requestId": "req_claude_1",
        "message": {
            "id": "msg_1",
            "model": "claude-sonnet-4-5",
            "usage": {
                "input_tokens": 200_000,
                "output_tokens": 50_000,
                "cache_read_input_tokens": 100_000,
                "cache_creation_input_tokens": 10_000
            }
        }
    });
    std::fs::write(
        claude_proj.join("session.jsonl"),
        format!("{claude_log}\n"),
    )
    .unwrap();

    let mut codex_sub = store.get_provider_integration("int_openai").unwrap();
    codex_sub.status = metrodeck_protocol::IntegrationStatus::Connected;
    codex_sub.auth_method = metrodeck_protocol::IntegrationAuthMethod::CliOAuth;
    codex_sub.account_label = Some("codex-plus@example.com".into());
    store.upsert_provider_integration(codex_sub).unwrap();

    let codex_sess = tmp_creds
        .join("int_openai")
        .join("codex")
        .join("sessions")
        .join("2026");
    std::fs::create_dir_all(&codex_sess).unwrap();
    let resets_at_unix = (now + chrono::Duration::hours(3)).timestamp();
    let codex_log = serde_json::json!({
        "timestamp": now.to_rfc3339(),
        "type": "event_msg",
        "payload": {
            "type": "token_count",
            "info": {
                "last_token_usage": {
                    "input_tokens": 40_000,
                    "output_tokens": 8_000
                }
            },
            "rate_limits": {
                "primary": {
                    "used_percent": 32.0,
                    "window_minutes": 300,
                    "resets_at": resets_at_unix
                },
                "secondary": {
                    "used_percent": 18.0,
                    "window_minutes": 10080,
                    "resets_at": (now + chrono::Duration::days(5)).timestamp()
                }
            }
        }
    });
    std::fs::write(
        codex_sess.join("rollout.jsonl"),
        format!("{codex_log}\n"),
    )
    .unwrap();

    // 2. Create API-key integrations for Claude, Gemini, and OpenAI to test the unified segmented cost bar!
    let (st_capi, capi_v) = json_req(
        &app,
        "POST",
        "/api/v1/integrations",
        Some(json!({
            "name": "Claude API",
            "provider": "anthropic",
            "auth_method": "api_key"
        })),
    )
    .await;
    assert_eq!(st_capi, StatusCode::OK);
    let claude_api_id = capi_v["integration"]["id"].as_str().unwrap().to_string();
    assert_eq!(
        json_req(
            &app,
            "POST",
            &format!("/api/v1/integrations/{claude_api_id}/credentials"),
            Some(json!({ "secret": "sk-ant-api-cost-test" }))
        )
        .await
        .0,
        StatusCode::OK
    );

    assert_eq!(
        json_req(
            &app,
            "POST",
            "/api/v1/integrations/int_gemini/credentials",
            Some(json!({ "secret": "AIza-gemini-api-cost-test" }))
        )
        .await
        .0,
        StatusCode::OK
    );

    // Record spend across Claude API ($15.00) and Gemini API ($5.00)
    assert_eq!(
        json_req(
            &app,
            "POST",
            "/api/v1/usage/record",
            Some(json!({
                "integration_id": claude_api_id,
                "model": "claude-sonnet-4-5",
                "input_tokens": 1_000_000,
                "output_tokens": 800_000,
                "cost_usd": 15.0
            }))
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        json_req(
            &app,
            "POST",
            "/api/v1/usage/record",
            Some(json!({
                "integration_id": "int_gemini",
                "model": "gemini-2.5-pro",
                "input_tokens": 800_000,
                "output_tokens": 400_000,
                "cost_usd": 5.0
            }))
        )
        .await
        .0,
        StatusCode::OK
    );

    // Update monthly API budget to $50.00 and set Claude sub plan to Max 5x
    let (st_cfg, cfg_v) = json_req(
        &app,
        "PUT",
        "/api/v1/usage/config",
        Some(json!({
            "monthly_api_budget_usd": 50.0,
            "integration_id": "int_anthropic",
            "plan_label": "Max 5x"
        })),
    )
    .await;
    assert_eq!(st_cfg, StatusCode::OK, "usage config failed: {cfg_v}");

    // 3. Fetch usage summary and verify BOTH subscription session limits AND unified segmented API cost bar!
    let (st_sum, sum_v) = json_req(&app, "GET", "/api/v1/usage/summary", None).await;
    assert_eq!(st_sum, StatusCode::OK);

    // Verify subscriptions
    let subs = sum_v["subscriptions"].as_array().unwrap();
    let claude_row = subs.iter().find(|s| s["integration_id"] == "int_anthropic").unwrap();
    assert_eq!(claude_row["plan_label"], "Max 5x");
    // Authoritative-API providers (Claude/Gemini) must NEVER fabricate fake 5h/7d token-guess windows
    // when no live OAuth quota probe is available, while still aggregating local token/request stats.
    assert!(claude_row["session_window"].is_null());
    assert!(claude_row["weekly_window"].is_null());
    assert_eq!(claude_row["input_tokens"], 200_000);
    assert_eq!(claude_row["request_count"], 1);

    // Once an authoritative live OAuth probe exists (e.g. Claude Max with 7d + Fable 7d and NO 5h),
    // MetroDeck surfaces only the real provider windows and still never fabricates a 5h bucket.
    let claude_cache = json!({
        "windows": [
            {
                "label": "7d",
                "window_minutes": 10080,
                "used_pct": 22.0,
                "resets_at": (now + chrono::Duration::days(4)).to_rfc3339(),
                "source": "claude_oauth_usage",
                "is_primary_session": false,
                "is_primary_weekly": true
            },
            {
                "label": "Fable 7d",
                "window_minutes": 10080,
                "used_pct": 5.0,
                "resets_at": (now + chrono::Duration::days(4)).to_rfc3339(),
                "source": "claude_oauth_usage",
                "is_primary_session": false,
                "is_primary_weekly": false
            }
        ],
        "plan_label": "Max 5x",
        "authoritative": true,
        "fetched_at_utc": now.to_rfc3339()
    });
    std::fs::write(
        tmp_creds.join("int_anthropic").join("live_quota_cache.json"),
        serde_json::to_vec_pretty(&claude_cache).unwrap(),
    )
    .unwrap();
    let (st_sum2, sum_v2) = json_req(&app, "GET", "/api/v1/usage/summary", None).await;
    assert_eq!(st_sum2, StatusCode::OK);
    let claude_live = sum_v2["subscriptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["integration_id"] == "int_anthropic")
        .unwrap();
    assert!(claude_live["session_window"].is_null());
    assert_eq!(claude_live["weekly_window"]["source"], "claude_oauth_usage");
    assert_eq!(claude_live["weekly_window"]["used_pct"], 22.0);
    assert!(claude_live["weekly_window"]["used_tokens"].as_u64().unwrap() > 0);
    let claude_wins = claude_live["windows"].as_array().unwrap();
    assert_eq!(claude_wins.len(), 2);
    assert_eq!(claude_wins[0]["label"], "7d");
    assert_eq!(claude_wins[1]["label"], "Fable 7d");

    let codex_row = subs.iter().find(|s| s["integration_id"] == "int_openai").unwrap();
    assert_eq!(codex_row["session_window"]["source"], "codex_rate_limits");
    assert_eq!(codex_row["session_window"]["used_pct"], 32.0);
    assert_eq!(codex_row["session_window"]["remaining_pct"], 68.0);
    assert_eq!(codex_row["weekly_window"]["remaining_pct"], 82.0);

    // Verify ONE unified segmented API cost bar ($15 Claude + $5 Gemini = $20 / $50 = 40% used!)
    let bar = &sum_v["api_cost_bar"];
    assert_eq!(bar["total_spend_usd"], 20.0);
    assert_eq!(bar["budget_usd"], 50.0);
    assert_eq!(bar["remaining_budget_usd"], 30.0);
    assert_eq!(bar["budget_used_pct"], 40.0);

    let segments = bar["segments"].as_array().unwrap();
    assert_eq!(segments.len(), 2);
    assert_eq!(segments[0]["provider_key"], "anthropic");
    assert_eq!(segments[0]["spend_usd"], 15.0);
    assert_eq!(segments[0]["share_of_spend_pct"], 75.0);
    assert_eq!(segments[0]["share_of_budget_pct"], 30.0);

    assert_eq!(segments[1]["provider_key"], "gemini");
    assert_eq!(segments[1]["spend_usd"], 5.0);
    assert_eq!(segments[1]["share_of_spend_pct"], 25.0);
    assert_eq!(segments[1]["share_of_budget_pct"], 10.0);

    let _ = std::fs::remove_dir_all(&tmp_root);
}

#[tokio::test]
async fn project_vm_discovery_and_persistent_vm_terminals_lifecycle() {
    let tmp_root = std::env::temp_dir().join(format!(
        "ae-test-vm-terms-{}",
        uuid::Uuid::now_v7().simple()
    ));
    let tmp_ws = tmp_root.join("project-ws");
    std::fs::create_dir_all(&tmp_ws).unwrap();

    let mut cfg = AppConfig::default();
    cfg.enable_local_agent_exec = false;
    cfg.credentials_dir = tmp_root.join("creds");
    let app = build_router(AppState::new(cfg, Store::open_in_memory().unwrap()));

    // Register a Proxmox VM host + an SSH host + a Docker host
    assert_eq!(
        json_req(
            &app,
            "POST",
            "/api/v1/hosts",
            Some(json!({
                "id": "pve-vm-201",
                "name": "Proxmox Dev VM 201",
                "provider": "proxmox",
                "lockai_endpoint": "http://10.20.0.50:7700",
                "default_driver": "firecracker",
                "multi_tenant_vm": true,
                "config": {
                    "api_url": "https://proxmox.lan:8006/api2/json",
                    "node": "pve",
                    "vmid": 201,
                    "ssh_target": "dev@10.20.0.50"
                }
            }))
        )
        .await
        .0,
        StatusCode::OK
    );

    assert_eq!(
        json_req(
            &app,
            "POST",
            "/api/v1/hosts",
            Some(json!({
                "id": "docker-build-01",
                "name": "Docker Build Host",
                "provider": "docker",
                "lockai_endpoint": "http://127.0.0.1:7701",
                "default_driver": "bwrap",
                "multi_tenant_vm": false,
                "config": {
                    "runtime": "docker",
                    "container_name": "lockai-builder"
                }
            }))
        )
        .await
        .0,
        StatusCode::OK
    );

    // Create a project that uses `pve-vm-201` as default host and links `docker-build-01` as a resource
    let (st_p, pv) = json_req(
        &app,
        "POST",
        "/api/v1/projects",
        Some(json!({
            "name": "Homelab VM Project",
            "category": "homelab",
            "workspace_seed": tmp_ws.to_string_lossy(),
            "default_host_id": "pve-vm-201",
            "resources": [{
                "id": "res-docker-host",
                "kind": "lock_ai_host",
                "label": "Docker Builder",
                "target": "docker-build-01"
            }]
        })),
    )
    .await;
    assert_eq!(st_p, StatusCode::OK, "create project failed: {pv}");
    let project_id = pv["project"]["id"].as_str().unwrap().to_string();

    // 1. Discover project VMs: should list pve-vm-201 (default_host), docker-build-01 (linked_resource), and local-workspace
    let (st_vms, vms_v) = json_req(
        &app,
        "GET",
        &format!("/api/v1/projects/{project_id}/vms"),
        None,
    )
    .await;
    assert_eq!(st_vms, StatusCode::OK);
    let vms = vms_v["vms"].as_array().unwrap();
    let pve = vms.iter().find(|v| v["host_id"] == "pve-vm-201").unwrap();
    assert_eq!(pve["relation"], "default_host");
    assert_eq!(pve["transport"], "ssh");
    assert_eq!(pve["ssh_target"], "dev@10.20.0.50");
    assert_eq!(pve["can_connect"], true);

    let docker = vms.iter().find(|v| v["host_id"] == "docker-build-01").unwrap();
    assert_eq!(docker["relation"], "linked_resource");
    assert_eq!(docker["transport"], "docker_exec");
    assert_eq!(docker["connect_hint"], "docker exec -it lockai-builder");

    let local_vm = vms
        .iter()
        .find(|v| v["host_id"] == "local-workspace")
        .unwrap();
    assert_eq!(local_vm["relation"], "local_workspace");
    assert_eq!(local_vm["transport"], "local_shell");

    // 2. Spawn a live persistent PTY terminal into the local workspace
    let (st_create, term_v) = json_req(
        &app,
        "POST",
        "/api/v1/terminals",
        Some(json!({
            "project_id": project_id,
            "host_id": "local-workspace",
            "label": "Workspace Shell #1",
            "cols": 100,
            "rows": 30
        })),
    )
    .await;
    assert_eq!(st_create, StatusCode::OK, "create terminal failed: {term_v}");
    let term_id = term_v["terminal"]["id"].as_str().unwrap().to_string();
    assert_eq!(term_v["terminal"]["status"], "running");
    assert_eq!(term_v["terminal"]["label"], "Workspace Shell #1");

    // 3. List active terminals for this project and verify active_terminals count on VM target
    let (st_list, list_v) = json_req(
        &app,
        "GET",
        &format!("/api/v1/terminals?project_id={project_id}"),
        None,
    )
    .await;
    assert_eq!(st_list, StatusCode::OK);
    let list_arr = list_v["terminals"].as_array().unwrap();
    assert_eq!(list_arr.len(), 1);
    assert_eq!(list_arr[0]["id"], term_id);

    let (_, vms_after) = json_req(
        &app,
        "GET",
        &format!("/api/v1/projects/{project_id}/vms"),
        None,
    )
    .await;
    let local_after = vms_after["vms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["host_id"] == "local-workspace")
        .unwrap();
    assert_eq!(local_after["active_terminals"], 1);

    // 4. Close/kill the terminal cleanly
    let (st_del, del_v) = json_req(
        &app,
        "DELETE",
        &format!("/api/v1/terminals/{term_id}"),
        None,
    )
    .await;
    assert_eq!(st_del, StatusCode::OK);
    assert_eq!(del_v["closed"], true);

    let (_, list_empty) = json_req(
        &app,
        "GET",
        &format!("/api/v1/terminals?project_id={project_id}"),
        None,
    )
    .await;
    assert_eq!(list_empty["terminals"].as_array().unwrap().len(), 0);

    let _ = std::fs::remove_dir_all(&tmp_root);
}

#[tokio::test]
async fn agent_tools_can_link_add_clone_and_unlink_git_resources() {
    let tmp_root = std::env::temp_dir().join(format!(
        "ae-test-git-res-tools-{}",
        uuid::Uuid::now_v7().simple()
    ));
    let tmp_creds = tmp_root.join("creds");
    let tmp_ws = tmp_root.join("workspaces");
    let seed_repo = tmp_root.join("extra-seed");
    let bare_extra = tmp_root.join("extra-lib.git");
    std::fs::create_dir_all(&seed_repo).unwrap();
    std::fs::create_dir_all(&bare_extra).unwrap();

    // Create a local bare repo with one commit to serve as an additional Git repo to clone & link.
    assert!(std::process::Command::new("git")
        .args(["init", "--bare"])
        .current_dir(&bare_extra)
        .status()
        .unwrap()
        .success());
    assert!(std::process::Command::new("git")
        .args(["init", "-b", "main"])
        .current_dir(&seed_repo)
        .status()
        .unwrap()
        .success());
    assert!(std::process::Command::new("git")
        .args(["config", "user.name", "Test Bot"])
        .current_dir(&seed_repo)
        .status()
        .unwrap()
        .success());
    assert!(std::process::Command::new("git")
        .args(["config", "user.email", "bot@example.com"])
        .current_dir(&seed_repo)
        .status()
        .unwrap()
        .success());
    std::fs::write(seed_repo.join("lib.rs"), "pub fn extra() -> i32 { 42 }\n").unwrap();
    assert!(std::process::Command::new("git")
        .args(["add", "."])
        .current_dir(&seed_repo)
        .status()
        .unwrap()
        .success());
    assert!(std::process::Command::new("git")
        .args(["commit", "-m", "Initial extra repo"])
        .current_dir(&seed_repo)
        .status()
        .unwrap()
        .success());
    let bare_extra_url = spawn_test_git_http_server(bare_extra.clone()).await;
    assert!(std::process::Command::new("git")
        .args(["remote", "add", "origin", &bare_extra_url])
        .current_dir(&seed_repo)
        .status()
        .unwrap()
        .success());
    assert!(tokio::process::Command::new("git")
        .args(["push", "-u", "origin", "main"])
        .current_dir(&seed_repo)
        .status()
        .await
        .unwrap()
        .success());

    let mut cfg = AppConfig::default();
    cfg.enable_local_agent_exec = false;
    cfg.spi_auth_token = "test-spi-token".into();
    cfg.credentials_dir = tmp_creds;
    cfg.workspaces_dir = tmp_ws;
    let app = build_router(AppState::new(cfg, Store::open_in_memory().unwrap()));

    // 1. Verify all new built-in git resource tools are registered in /api/v1/tools.
    let (st_tools, tv) = json_req(&app, "GET", "/api/v1/tools", None).await;
    assert_eq!(st_tools, StatusCode::OK);
    let tool_names: Vec<&str> = tv["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    for expected in [
        "git.list_resources",
        "git.link_resource",
        "git.add_repo",
        "git.unlink_resource",
        "git.list_remote_repos",
    ] {
        assert!(tool_names.contains(&expected), "missing seeded tool {expected}");
    }

    // Create a project.
    let (st_p, pv) = json_req(
        &app,
        "POST",
        "/api/v1/projects",
        Some(json!({ "name": "Multi-Repo Workspace", "category": "work" })),
    )
    .await;
    assert_eq!(st_p, StatusCode::OK);
    let project_id = pv["project"]["id"].as_str().unwrap().to_string();

    // 2. Agent calls built-in `git.link_resource` via /api/v1/tools/{name}/invoke (link-only GitHub URL).
    let (st_link, link_v) = json_req(
        &app,
        "POST",
        "/api/v1/tools/git.link_resource/invoke",
        Some(json!({
            "tool_name": "git.link_resource",
            "project_id": project_id,
            "args": {
                "url": "https://github.com/acme/shared-specs.git"
            }
        })),
    )
    .await;
    assert_eq!(st_link, StatusCode::OK, "git.link_resource failed: {link_v}");
    assert_eq!(link_v["ok"], true);
    assert_eq!(link_v["result"]["resource"]["kind"], "github_repo");
    assert_eq!(link_v["result"]["resource"]["label"], "acme/shared-specs");
    let linked_id = link_v["result"]["resource"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Register coder entity so fail-closed ToolsBridge requester policy checks recognize it
    assert_eq!(
        json_req(
            &app,
            "POST",
            "/api/v1/entities",
            Some(serde_json::to_value(&UpsertEntityRequest {
                id: Some("coder".into()),
                kind: EntityKind::Agent,
                name: "Coder".into(),
                status: EntityStatus::Idle,
                parent_id: Some(project_id.clone()),
                labels: Default::default(),
                attributes: Default::default(),
            }).unwrap()),
        )
        .await
        .0,
        StatusCode::OK
    );

    // 3. Sandboxed agent calls `git.add_repo` via lock-ai SPI with mode="clone" ->
    //    clones into a Clawtree `.bare` worktree and links it on the project!
    let spi_add = LockAiInvokeRequest {
        tool: "git.add_repo".into(),
        sandbox_id: "sbx-extra-1".into(),
        session_id: "sess-extra-1".into(),
        agent_name: "coder".into(),
        args: json!({
            "project_id": project_id,
            "mode": "clone",
            "remote_url": bare_extra_url,
            "label": "acme/extra-lib"
        }),
        metadata: Default::default(),
    };
    let (st_add, add_v) = json_req_with_bearer(
        &app,
        "POST",
        "/spi/lockai/invoke",
        Some("test-spi-token"),
        Some(serde_json::to_value(&spi_add).unwrap()),
    )
    .await;
    assert_eq!(st_add, StatusCode::OK, "spi git.add_repo failed: {add_v}");
    assert_eq!(add_v["ok"], true, "spi git.add_repo error: {add_v}");
    let cloned_res = &add_v["result"]["resource"];
    assert_eq!(cloned_res["label"], "acme/extra-lib");
    assert_eq!(cloned_res["metadata"]["git_layout"], "bare_worktree");
    let wt_path = std::path::PathBuf::from(cloned_res["metadata"]["local_path"].as_str().unwrap());
    let bare_root = std::path::PathBuf::from(cloned_res["metadata"]["bare_root"].as_str().unwrap());
    assert!(bare_root.join(".bare").is_dir());
    assert!(bare_root.join(".git").is_file());
    assert!(wt_path.join(".git").is_file());
    assert!(wt_path.join("lib.rs").is_file());

    // 4. Agent calls MCP `git_link_resource` + `git_list_resources` over POST /mcp!
    let (st_mcp_link, mcp_link_v) = json_req(
        &app,
        "POST",
        &format!("/mcp?project_id={project_id}"),
        Some(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "git_link_resource",
                "arguments": {
                    "url": "https://gitlab.com/acme/infra-manifests.git"
                }
            }
        })),
    )
    .await;
    assert_eq!(st_mcp_link, StatusCode::OK);
    assert_eq!(mcp_link_v["result"]["isError"], false, "mcp link error: {mcp_link_v}");

    let (st_mcp_list, mcp_list_v) = json_req(
        &app,
        "POST",
        &format!("/mcp?project_id={project_id}"),
        Some(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "git_list_resources",
                "arguments": {}
            }
        })),
    )
    .await;
    assert_eq!(st_mcp_list, StatusCode::OK);
    let listed_text = mcp_list_v["result"]["content"][0]["text"].as_str().unwrap();
    let listed_json: Value = serde_json::from_str(listed_text).unwrap();
    assert_eq!(listed_json["resources"].as_array().unwrap().len(), 3);

    // 5. Agent unlinks the first resource via `git.unlink_resource`.
    let (st_un, un_v) = json_req(
        &app,
        "POST",
        "/api/v1/tools/git.unlink_resource/invoke",
        Some(json!({
            "tool_name": "git.unlink_resource",
            "project_id": project_id,
            "args": { "resource_id": linked_id }
        })),
    )
    .await;
    assert_eq!(st_un, StatusCode::OK);
    assert_eq!(un_v["ok"], true);

    let (st_after, after_v) = json_req(
        &app,
        "POST",
        "/api/v1/tools/git.list_resources/invoke",
        Some(json!({ "tool_name": "git.list_resources", "project_id": project_id, "args": {} })),
    )
    .await;
    assert_eq!(st_after, StatusCode::OK);
    assert_eq!(after_v["result"]["resources"].as_array().unwrap().len(), 2);

    // 6. Verify cloning MULTIPLE repositories in a single project creation (`remote_url` + `additional_remote_urls`)
    //    constructs sibling `.bare` worktrees and links all cloned repos!
    let bare_second = tmp_root.join("second-lib.git");
    std::fs::create_dir_all(&bare_second).unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "--bare"])
        .current_dir(&bare_second)
        .status()
        .unwrap()
        .success());
    let bare_second_url = spawn_test_git_http_server(bare_second.clone()).await;
    let (st_multi, multi_v) = json_req(
        &app,
        "POST",
        "/api/v1/projects",
        Some(json!({
            "name": "Multi Clone Bundle",
            "category": "work",
            "git": {
                "mode": "clone",
                "remote_url": bare_extra_url,
                "additional_remote_urls": [bare_second_url]
            }
        })),
    )
    .await;
    assert_eq!(st_multi, StatusCode::OK, "multi-repo clone failed: {multi_v}");
    let multi_res = multi_v["project"]["resources"].as_array().unwrap();
    assert_eq!(multi_res.len(), 2);
    for r in multi_res {
        assert_eq!(r["metadata"]["git_layout"], "bare_worktree");
        let b_root = std::path::PathBuf::from(r["metadata"]["bare_root"].as_str().unwrap());
        let l_path = std::path::PathBuf::from(r["metadata"]["local_path"].as_str().unwrap());
        assert!(b_root.join(".bare").is_dir());
        assert!(b_root.join(".git").is_file());
        assert!(l_path.join(".git").is_file());
    }

    let _ = std::fs::remove_dir_all(&tmp_root);
}

#[tokio::test]
async fn cross_boundary_wsl_windows_environments_and_targets() {
    let store = Store::open_in_memory().unwrap();
    let mut cfg = AppConfig::default();
    cfg.enable_local_agent_exec = false;
    let state = AppState::new(cfg, store);
    let app = build_router(state.clone());

    // Register the billing-agent entity so fail-closed requester entity policy checks recognize it
    state
        .store
        .upsert_entity(UpsertEntityRequest {
            id: Some("billing-agent".into()),
            kind: EntityKind::Agent,
            name: "Billing Agent".into(),
            status: EntityStatus::Idle,
            parent_id: None,
            labels: Default::default(),
            attributes: Default::default(),
        })
        .unwrap();

    // 1. Probe environment capabilities
    let (st_env, env_v) = json_req(&app, "GET", "/api/v1/system/environments", None).await;
    assert_eq!(st_env, StatusCode::OK, "environments probe failed: {env_v}");
    assert_eq!(env_v["ok"], true);
    let env_obj = &env_v["environments"];
    let daemon_os = env_obj["daemon_os"].as_str().unwrap_or("");
    assert!(
        matches!(daemon_os, "wsl" | "windows" | "linux" | "macos"),
        "unexpected daemon_os: {daemon_os}"
    );
    let supported = env_obj["supported_targets"].as_array().unwrap();
    assert!(supported.iter().any(|t| t == "native"));

    // 2. Create a project and spawn a session explicitly targeting Windows (`execution_target: "windows"`)
    let (st_p, pv) = json_req(
        &app,
        "POST",
        "/api/v1/projects",
        Some(json!({ "name": "Interop Demo", "category": "work" })),
    )
    .await;
    assert_eq!(st_p, StatusCode::OK);
    let project_id = pv["project"]["id"].as_str().unwrap().to_string();

    let (st_spawn, sv) = json_req(
        &app,
        "POST",
        "/api/v1/agents",
        Some(json!({
            "name": "win-claude-1",
            "runtime": "claude",
            "role": "worker",
            "project_id": project_id,
            "execution_target": "windows"
        })),
    )
    .await;
    assert_eq!(st_spawn, StatusCode::OK, "spawn windows session failed: {sv}");
    assert_eq!(sv["agent"]["execution_target"], "windows");
    let agent_id = sv["agent"]["entity_id"].as_str().unwrap().to_string();

    // 3. Spawning a WSL-targeted session with explicit distro persists both fields cleanly
    let (st_wsl, wv) = json_req(
        &app,
        "POST",
        "/api/v1/agents",
        Some(json!({
            "name": "wsl-ubuntu-1",
            "runtime": "agy",
            "role": "worker",
            "project_id": project_id,
            "execution_target": "wsl",
            "execution_distro": "Ubuntu"
        })),
    )
    .await;
    assert_eq!(st_wsl, StatusCode::OK, "spawn wsl session failed: {wv}");
    assert_eq!(wv["agent"]["execution_target"], "wsl");
    assert_eq!(wv["agent"]["execution_distro"], "Ubuntu");

    // 4. Forking a Windows-targeted session preserves `execution_target: "windows"`
    let (st_fork, fv) = json_req(
        &app,
        "POST",
        &format!("/api/v1/agents/{agent_id}/fork"),
        Some(json!({})),
    )
    .await;
    assert_eq!(st_fork, StatusCode::OK, "fork failed: {fv}");
    assert_eq!(fv["agent"]["execution_target"], "windows");

    // 5. On WSL hosts with Windows PowerShell interop, Project VMs exposes `windows-host`
    if daemon_os == "wsl" && env_obj["windows_interop_available"].as_bool() == Some(true) {
        let (st_vms, vms_v) = json_req(
            &app,
            "GET",
            &format!("/api/v1/projects/{project_id}/vms"),
            None,
        )
        .await;
        assert_eq!(st_vms, StatusCode::OK);
        let vms = vms_v["vms"].as_array().unwrap();
        let win_target = vms.iter().find(|v| v["host_id"] == "windows-host");
        assert!(
            win_target.is_some(),
            "expected windows-host VM target on WSL host, got: {vms:?}"
        );
        assert_eq!(win_target.unwrap()["transport"], "windows_host");
    }
}

#[tokio::test]
async fn remote_infra_environments_reuse_local_pc_override_and_target_aware_workspace_seed() {
    use metrodeck_protocol::{
        InfraAuthMode, InfraConnectivityMode, ManagedInfraMode, ManagedInfraSpec, Project,
        ProjectInfraBinding, ProjectStatus, SessionAllocationMode,
    };
    use axum::{routing::get, Json, Router};
    use std::collections::BTreeMap;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    };

    // Mock remote `ae-infra` server capturing environment and session creation calls.
    let env_creates: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let sess_creates: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let env_counter = Arc::new(AtomicUsize::new(0));
    let sess_counter = Arc::new(AtomicUsize::new(0));

    let ec = env_creates.clone();
    let sc = sess_creates.clone();
    let e_cnt = env_counter.clone();
    let s_cnt = sess_counter.clone();

    let mock_infra = Router::new()
        .route(
            "/infra/v1/info",
            get(|| async {
                Json(json!({
                    "id": "infra_remote_1",
                    "name": "Homelab Proxmox",
                    "version": "0.1.0",
                    "drivers": ["proxmox", "local"]
                }))
            }),
        )
        .route(
            "/infra/v1/environments",
            get(|| async {
                Json(json!({
                    "environments": [
                        { "id": "vm-existing-101", "name": "dev-vm-101", "driver": "proxmox", "status": "running" }
                    ]
                }))
            })
            .post(move |Json(body): Json<Value>| {
                let ec = ec.clone();
                let e_cnt = e_cnt.clone();
                async move {
                    ec.lock().unwrap().push(body);
                    let n = e_cnt.fetch_add(1, Ordering::SeqCst) + 1;
                    Json(json!({ "id": format!("env-new-{n}") }))
                }
            }),
        )
        .route(
            "/infra/v1/sessions",
            axum::routing::post(move |Json(body): Json<Value>| {
                let sc = sc.clone();
                let s_cnt = s_cnt.clone();
                async move {
                    sc.lock().unwrap().push(body);
                    let n = s_cnt.fetch_add(1, Ordering::SeqCst) + 1;
                    Json(json!({ "id": format!("rem-sess-{n}") }))
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_infra).await;
    });

    let store = Store::open_in_memory().unwrap();
    let now = Utc::now();
    let make_infra = |id: &str, name: &str, mode: ManagedInfraMode, endpoint: String| ManagedInfraSpec {
        id: id.into(),
        name: name.into(),
        mode,
        endpoint,
        endpoints: vec![],
        connectivity: InfraConnectivityMode::LanOnly,
        auth_mode: InfraAuthMode::Disabled,
        oidc: None,
        allocation_mode: SessionAllocationMode::SharedHost,
        drivers: vec!["proxmox".into()],
        has_credentials: false,
        health: HealthState::Healthy,
        version: Some("0.1.0".into()),
        last_seen_at: Some(now),
        setup_state: None,
        setup_error: None,
        setup_steps: vec![],
        last_setup_at: None,
        strict_mode: false,
        ssh_target: None,
        ssh_port: None,
        ssh_secret_id: None,
        compute_policy: Default::default(),
        tags: vec![],
        metadata: BTreeMap::new(),
        created_at: now,
        updated_at: now,
    };

    store
        .upsert_managed_infra(make_infra(
            "infra_remote_1",
            "Homelab Proxmox",
            ManagedInfraMode::HostNode,
            format!("http://{mock_addr}"),
        ))
        .unwrap();
    store
        .upsert_managed_infra(make_infra(
            "local-pc",
            "Local PC",
            ManagedInfraMode::LocalHosted,
            "http://127.0.0.1:8420".into(),
        ))
        .unwrap();
    store
        .upsert_managed_infra(make_infra(
            "infra_offline_1",
            "Offline Lab",
            ManagedInfraMode::HostNode,
            "http://127.0.0.1:1".into(),
        ))
        .unwrap();

    // Project A: default_infra_id = infra_remote_1, local WSL workspace_seed, remote binding workspace_path, and git_remote_url
    store
        .create_project(Project {
            id: "proj_bound_ws".into(),
            name: "Bound Remote WS".into(),
            description: String::new(),
            category: "work".into(),
            status: ProjectStatus::Active,
            workspace_seed: Some("/mnt/m/Development/home/local-only".into()),
            default_host_id: None,
            default_infra_id: Some("infra_remote_1".into()),
            infra_bindings: vec![ProjectInfraBinding {
                infra_id: "infra_remote_1".into(),
                label: Some("Homelab".into()),
                workspace_path: Some("/srv/workspaces/bound-demo".into()),
                allocation_mode: None,
                tags: vec![],
            }],
            allowed_capabilities: vec![],
            resources: vec![],
            metadata: BTreeMap::from([(
                "git_remote_url".into(),
                "https://github.com/org/demo.git".into(),
            )]),
            created_at: now,
            updated_at: now,
        })
        .unwrap();

    // Project B: default_infra_id = infra_remote_1, Windows workspace_seed, NO binding workspace_path, has git_remote_url
    store
        .create_project(Project {
            id: "proj_git_fallback".into(),
            name: "Git Fallback WS".into(),
            description: String::new(),
            category: "work".into(),
            status: ProjectStatus::Active,
            workspace_seed: Some(r"M:\Development\home\win-only".into()),
            default_host_id: None,
            default_infra_id: Some("infra_remote_1".into()),
            infra_bindings: vec![ProjectInfraBinding {
                infra_id: "infra_remote_1".into(),
                label: None,
                workspace_path: None,
                allocation_mode: None,
                tags: vec![],
            }],
            allowed_capabilities: vec![],
            resources: vec![],
            metadata: BTreeMap::from([(
                "git_remote_url".into(),
                "https://github.com/org/demo.git".into(),
            )]),
            created_at: now,
            updated_at: now,
        })
        .unwrap();

    // Project C: default_infra_id points to an OFFLINE remote infra, with local workspace_seed
    store
        .create_project(Project {
            id: "proj_offline_default".into(),
            name: "Offline Default Proj".into(),
            description: String::new(),
            category: "work".into(),
            status: ProjectStatus::Active,
            workspace_seed: Some("/mnt/m/Development/home/local-override".into()),
            default_host_id: None,
            default_infra_id: Some("infra_offline_1".into()),
            infra_bindings: vec![],
            allowed_capabilities: vec![],
            resources: vec![],
            metadata: BTreeMap::new(),
            created_at: now,
            updated_at: now,
        })
        .unwrap();

    let mut cfg = AppConfig::default();
    cfg.enable_local_agent_exec = false;
    let state = AppState::new(cfg, store);
    let app = build_router(state.clone());

    // 1. GET /api/v1/infras/{id}/environments returns remote environments and empty for local-pc
    let (st_envs, ev) = json_req(&app, "GET", "/api/v1/infras/infra_remote_1/environments", None).await;
    assert_eq!(st_envs, StatusCode::OK, "list remote envs failed: {ev}");
    assert_eq!(ev["ok"], true);
    let envs = ev["environments"].as_array().unwrap();
    assert_eq!(envs.len(), 1);
    assert_eq!(envs[0]["id"], "vm-existing-101");

    let (st_local_envs, lev) = json_req(&app, "GET", "/api/v1/infras/local-pc/environments", None).await;
    assert_eq!(st_local_envs, StatusCode::OK);
    assert!(lev["environments"].as_array().unwrap().is_empty());

    // 2. Reusing an existing remote environment ID (`sandbox_id`) skips POST /infra/v1/environments
    let (st_reuse, rv) = json_req(
        &app,
        "POST",
        "/api/v1/agents",
        Some(json!({
            "name": "reuse-vm-agent",
            "runtime": "claude",
            "role": "worker",
            "project_id": "proj_bound_ws",
            "infra_id": "infra_remote_1",
            "sandbox_id": "vm-existing-101"
        })),
    )
    .await;
    assert_eq!(st_reuse, StatusCode::OK, "reuse remote env spawn failed: {rv}");
    assert_eq!(rv["agent"]["sandbox_id"], "vm-existing-101");
    assert_eq!(rv["agent"]["environment_id"], "vm-existing-101");
    assert_eq!(env_creates.lock().unwrap().len(), 0, "should not create new env when reusing sandbox_id");
    {
        let sessions = sess_creates.lock().unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0]["environment_id"], "vm-existing-101");
    }

    // 3. Creating a new remote env never passes `/mnt/...` local paths; falls back to `binding.workspace_path`
    let (st_new_bound, nbv) = json_req(
        &app,
        "POST",
        "/api/v1/agents",
        Some(json!({
            "name": "new-env-bound",
            "runtime": "claude",
            "role": "worker",
            "project_id": "proj_bound_ws",
            "workspace_seed": "/mnt/m/Development/home/should-be-filtered"
        })),
    )
    .await;
    assert_eq!(st_new_bound, StatusCode::OK, "new env spawn (binding fallback) failed: {nbv}");
    assert_eq!(nbv["agent"]["sandbox_id"], "env-new-1");
    assert_eq!(nbv["agent"]["environment_id"], "env-new-1");
    {
        let envs_sent = env_creates.lock().unwrap();
        assert_eq!(envs_sent.len(), 1);
        assert_eq!(envs_sent[0]["config"]["workspace_seed"], "/srv/workspaces/bound-demo");
        assert_eq!(envs_sent[0]["config"]["workspace_path"], "/srv/workspaces/bound-demo");
        let sessions = sess_creates.lock().unwrap();
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[1]["environment_id"], "env-new-1");
    }

    // 4. Without `binding.workspace_path`, Windows `M:\...` path is filtered and falls back to `git_remote_url`
    let (st_new_git, ngv) = json_req(
        &app,
        "POST",
        "/api/v1/agents",
        Some(json!({
            "name": "new-env-git",
            "runtime": "claude",
            "role": "worker",
            "project_id": "proj_git_fallback",
            "workspace_seed": "M:\\Development\\home\\should-be-filtered"
        })),
    )
    .await;
    assert_eq!(st_new_git, StatusCode::OK, "new env spawn (git fallback) failed: {ngv}");
    assert_eq!(ngv["agent"]["sandbox_id"], "env-new-2");
    {
        let envs_sent = env_creates.lock().unwrap();
        assert_eq!(envs_sent.len(), 2);
        assert_eq!(envs_sent[1]["config"]["workspace_seed"], "https://github.com/org/demo.git");
        assert_eq!(envs_sent[1]["config"]["git_repo_url"], "https://github.com/org/demo.git");
        assert!(envs_sent[1]["config"].get("workspace_path").is_none());
    }

    // 5. Explicit `infra_id: "local-pc"` overrides project's remote (even offline) `default_infra_id`
    //    and preserves the project's local `/mnt/...` workspace_seed.
    let (st_local, loc_v) = json_req(
        &app,
        "POST",
        "/api/v1/agents",
        Some(json!({
            "name": "explicit-local-agent",
            "runtime": "claude",
            "role": "worker",
            "project_id": "proj_offline_default",
            "infra_id": "local-pc"
        })),
    )
    .await;
    assert_eq!(st_local, StatusCode::OK, "local-pc override should bypass offline default_infra_id: {loc_v}");
    assert!(loc_v["agent"]["infra_id"].is_null());
    assert_eq!(loc_v["agent"]["host_id"], "local-default");
    let local_agent_id = loc_v["agent"]["entity_id"].as_str().unwrap();
    let entity = state.store.get_entity(local_agent_id).unwrap();
    assert_eq!(
        entity.attributes["workspace_seed"],
        "/mnt/m/Development/home/local-override"
    );
}

#[tokio::test]
async fn list_project_vms_links_managed_infras_via_bindings_and_lock_ai_host_resources() {
    use metrodeck_protocol::{
        InfraAuthMode, InfraConnectivityMode, ManagedInfraMode, ManagedInfraSpec, Project,
        ProjectInfraBinding, ProjectResource, ProjectStatus, SessionAllocationMode,
    };
    use std::collections::BTreeMap;

    let store = Store::open_in_memory().unwrap();
    let now = Utc::now();
    let make_infra = |id: &str, name: &str, mode: ManagedInfraMode, endpoint: &str, ssh: Option<&str>| {
        let mut metadata = BTreeMap::new();
        if let Some(s) = ssh {
            metadata.insert("ssh_target".into(), s.into());
        }
        ManagedInfraSpec {
            id: id.into(),
            name: name.into(),
            mode,
            endpoint: endpoint.into(),
            endpoints: vec![],
            connectivity: InfraConnectivityMode::LanOnly,
            auth_mode: InfraAuthMode::Disabled,
            oidc: None,
            allocation_mode: SessionAllocationMode::SharedHost,
            drivers: vec!["proxmox".into()],
            has_credentials: false,
            health: HealthState::Healthy,
            version: Some("0.1.0".into()),
            last_seen_at: Some(now),
            setup_state: None,
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            strict_mode: false,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: Default::default(),
            tags: vec![],
            metadata,
            created_at: now,
            updated_at: now,
        }
    };

    store
        .upsert_managed_infra(make_infra(
            "infra_def",
            "Default Cluster",
            ManagedInfraMode::HostNode,
            "http://10.0.0.10:8430",
            Some("ops@10.0.0.10"),
        ))
        .unwrap();
    store
        .upsert_managed_infra(make_infra(
            "infra_bound",
            "Bound GPU Box",
            ManagedInfraMode::HostNode,
            "http://10.0.0.11:8430",
            Some("ops@10.0.0.11"),
        ))
        .unwrap();
    store
        .upsert_managed_infra(make_infra(
            "infra_res_id",
            "Resource By ID Node",
            ManagedInfraMode::HostNode,
            "http://10.0.0.12:8430",
            Some("ops@10.0.0.12"),
        ))
        .unwrap();
    store
        .upsert_managed_infra(make_infra(
            "infra_res_name",
            "Storage Proxmox",
            ManagedInfraMode::HostNode,
            "http://10.0.0.13:8430",
            Some("ops@10.0.0.13"),
        ))
        .unwrap();
    store
        .upsert_managed_infra(make_infra(
            "infra_other",
            "Unlinked Fleet Node",
            ManagedInfraMode::HostNode,
            "http://10.0.0.14:8430",
            None,
        ))
        .unwrap();
    store
        .upsert_managed_infra(make_infra(
            "local-pc",
            "Local PC",
            ManagedInfraMode::LocalHosted,
            "http://127.0.0.1:8420",
            None,
        ))
        .unwrap();

    store
        .create_project(Project {
            id: "proj_vm_links".into(),
            name: "VM Link Test".into(),
            description: String::new(),
            category: "homelab".into(),
            status: ProjectStatus::Active,
            workspace_seed: None,
            default_host_id: None,
            default_infra_id: Some("infra_def".into()),
            infra_bindings: vec![ProjectInfraBinding {
                infra_id: "infra_bound".into(),
                label: None,
                workspace_path: None,
                allocation_mode: None,
                tags: vec![],
            }],
            allowed_capabilities: vec![],
            resources: vec![
                ProjectResource {
                    id: "res_1".into(),
                    kind: ProjectResourceKind::LockAiHost,
                    label: "By ID".into(),
                    target: "infra_res_id".into(),
                    metadata: BTreeMap::new(),
                },
                ProjectResource {
                    id: "res_2".into(),
                    kind: ProjectResourceKind::LockAiHost,
                    label: "By Name".into(),
                    target: "storage proxmox".into(),
                    metadata: BTreeMap::new(),
                },
            ],
            metadata: BTreeMap::new(),
            created_at: now,
            updated_at: now,
        })
        .unwrap();

    let mut cfg = AppConfig::default();
    cfg.enable_local_agent_exec = false;
    let state = AppState::new(cfg, store);
    let app = build_router(state.clone());

    // Register the billing-agent entity so fail-closed requester entity policy checks recognize it
    state
        .store
        .upsert_entity(UpsertEntityRequest {
            id: Some("billing-agent".into()),
            kind: EntityKind::Agent,
            name: "Billing Agent".into(),
            status: EntityStatus::Idle,
            parent_id: None,
            labels: Default::default(),
            attributes: Default::default(),
        })
        .unwrap();

    let (st, v) = json_req(&app, "GET", "/api/v1/projects/proj_vm_links/vms", None).await;
    assert_eq!(st, StatusCode::OK, "list_project_vms failed: {v}");
    let vms = v["vms"].as_array().unwrap();

    let find_vm = |id: &str| vms.iter().find(|item| item["host_id"] == id);
    assert_eq!(find_vm("infra_def").unwrap()["relation"], "default_host");
    assert_eq!(find_vm("infra_bound").unwrap()["relation"], "linked_resource");
    assert_eq!(find_vm("infra_res_id").unwrap()["relation"], "linked_resource");
    assert_eq!(find_vm("infra_res_name").unwrap()["relation"], "linked_resource");
    assert_eq!(find_vm("infra_other").unwrap()["relation"], "registered_host");
    assert!(
        find_vm("infra_other").unwrap()["ssh_target"].is_null(),
        "managed infra without explicit metadata.ssh_target should not fabricate a bare username-less SSH target from its daemon endpoint"
    );
    assert_eq!(find_vm("infra_def").unwrap()["ssh_target"], "ops@10.0.0.10");
    assert!(
        find_vm("local-pc").is_none(),
        "LocalHosted local-pc infra should not be bridged as a remote SSH VM target"
    );
}

#[tokio::test]
async fn external_vault_credentials_stay_zero_disk_and_use_jit_git_broker() {
    let tmp_root = std::env::temp_dir().join(format!(
        "ae-test-zero-disk-{}",
        uuid::Uuid::now_v7().simple()
    ));
    let tmp_creds = tmp_root.join("creds");
    std::fs::create_dir_all(&tmp_creds).unwrap();

    let store = Store::open_in_memory().unwrap();
    let mut cfg = AppConfig::default();
    cfg.enable_local_agent_exec = false;
    cfg.credentials_dir = tmp_creds.clone();
    let state = AppState::new(cfg, store);
    let broker_token = state.integrations.git_broker_token().to_string();
    let app = build_router(state.clone());

    // Pre-seed stale legacy plaintext files to verify switching to an external vault scrubs them!
    let legacy_profile = tmp_creds.join("int_github");
    std::fs::create_dir_all(legacy_profile.join("git")).unwrap();
    std::fs::write(legacy_profile.join("vault.json"), r#"{"secret":"old-disk"}"#).unwrap();
    std::fs::write(legacy_profile.join("git").join("token"), "old-disk").unwrap();

    let env_key = format!("AE_TEST_VAULT_GH_{}", uuid::Uuid::now_v7().simple());
    unsafe {
        std::env::set_var(&env_key, "ghp_initial_zero_disk_token_9999");
    }

    // 1. Connect GitHub via external_secret_ref (`env://...`, same codepath as `bws://` / `bw://` / `op://`)
    let (st_set, set_v) = json_req(
        &app,
        "POST",
        "/api/v1/integrations/int_github/credentials",
        Some(json!({
            "secret": "",
            "external_secret_ref": format!("env://{env_key}"),
            "hostname": "git.internal.invalid",
            "account_label": "Vault GH"
        })),
    )
    .await;
    assert_eq!(st_set, StatusCode::OK, "set external ref failed: {set_v}");
    assert_eq!(set_v["integration"]["status"], "connected");
    assert_eq!(
        set_v["integration"]["metadata"]["storage_mode"],
        "memory_only"
    );

    // 2. Assert ZERO plaintext files remain on disk!
    assert!(
        !legacy_profile.join("vault.json").exists(),
        "vault.json MUST NOT exist on disk for external-vault integrations"
    );
    assert!(
        !legacy_profile.join("git").join("token").exists(),
        "git/token MUST NOT exist on disk for external-vault integrations"
    );

    // 3. Assert `resolve_git_credentials` generates a JIT broker helper (never writing `git/token`)
    let bundle = state
        .integrations
        .resolve_git_credentials(Some("int_github"), false)
        .unwrap()
        .expect("expected git bundle");
    assert!(!legacy_profile.join("git").join("token").exists());
    assert!(bundle.env.contains_key("AE_GIT_BROKER_TOKEN"));
    let helper_path = bundle.helper_host_path.expect("expected helper path");
    let helper_src = std::fs::read_to_string(&helper_path).unwrap();
    assert!(
        helper_src.contains("/api/v1/internal/git-credential"),
        "expected JIT broker helper script, got:\n{helper_src}"
    );
    assert!(
        !helper_src.contains("ghp_initial_zero_disk_token_9999"),
        "helper script must never embed raw tokens on disk"
    );

    // 4. Broker rejects unauthorized callers (401) and mismatched hosts (403)
    let unauth_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/internal/git-credential")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_vec(&json!({
                        "integration_id": "int_github",
                        "host": "git.internal.invalid"
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth_resp.status(), StatusCode::UNAUTHORIZED);

    let wrong_host_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/internal/git-credential")
                .header("content-type", "application/json")
                .header("x-ae-broker-token", &broker_token)
                .body(Body::from(
                    serde_json::to_vec(&json!({
                        "integration_id": "int_github",
                        "host": "evil.example.com"
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(wrong_host_resp.status(), StatusCode::FORBIDDEN);

    // 5. Simulate token rotation in the external vault + cache miss -> JIT broker returns rotated token!
    unsafe {
        std::env::set_var(&env_key, "ghp_rotated_live_token_7777");
    }
    state.integrations.invalidate_memory_secret("int_github");

    let ok_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/internal/git-credential")
                .header("content-type", "application/json")
                .header("x-ae-broker-token", &broker_token)
                .body(Body::from(
                    serde_json::to_vec(&json!({
                        "integration_id": "int_github",
                        "host": "git.internal.invalid"
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), StatusCode::OK);
    let body_bytes = axum::body::to_bytes(ok_resp.into_body(), 64 * 1024)
        .await
        .unwrap();
    let body_text = String::from_utf8_lossy(&body_bytes);
    assert_eq!(
        body_text,
        "username=x-access-token\npassword=ghp_rotated_live_token_7777\n"
    );

    // 6. Verify endpoint also keeps zero plaintext on disk
    let (st_ver, ver_v) = json_req(&app, "POST", "/api/v1/integrations/int_github/verify", None).await;
    assert_eq!(st_ver, StatusCode::OK, "verify failed: {ver_v}");
    assert!(!legacy_profile.join("vault.json").exists());
    assert!(!legacy_profile.join("git").join("token").exists());

    unsafe {
        std::env::remove_var(&env_key);
    }
    let _ = std::fs::remove_dir_all(&tmp_root);
}

#[tokio::test]
async fn cross_machine_default_vault_and_external_ref_sync_activates_on_second_machine() {
    let tmp_root = std::env::temp_dir().join(format!(
        "ae-test-cross-vault-{}",
        uuid::Uuid::now_v7().simple()
    ));
    let dir_a = tmp_root.join("machine-a");
    let dir_b = tmp_root.join("machine-b");
    let portable_dir = tmp_root.join("portable-shared");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();

    let env_key = format!("AE_TEST_CROSS_GH_{}", uuid::Uuid::now_v7().simple());
    unsafe {
        std::env::set_var(&env_key, "ghp_cross_machine_shared_token_4242");
    }

    // --- Machine A ---
    let mut cfg_a = AppConfig::default();
    cfg_a.enable_local_agent_exec = false;
    cfg_a.credentials_dir = dir_a.join("creds");
    cfg_a.workspaces_dir = dir_a.join("ws");
    let state_a = AppState::new(cfg_a, Store::open_in_memory().unwrap());
    let app_a = build_router(state_a.clone());

    // Set default secret vault on Machine A
    let (st_dv, dv) = json_req(
        &app_a,
        "PUT",
        "/api/v1/secrets/default-vault",
        Some(json!({
            "default_secret_vault": "bitwarden",
            "default_vault_target": "bws-proj-001"
        })),
    )
    .await;
    assert_eq!(st_dv, StatusCode::OK, "set default vault failed: {dv}");
    assert_eq!(dv["default_secret_vault"], "bitwarden");
    assert_eq!(dv["default_vault_target"], "bws-proj-001");

    // Connect GitHub via external secret ref on Machine A (zero disk!)
    let (st_gh, gh_v) = json_req(
        &app_a,
        "POST",
        "/api/v1/integrations/int_github/credentials",
        Some(json!({
            "secret": "",
            "external_secret_ref": format!("env://{env_key}"),
            "hostname": "git.cross.invalid",
            "account_label": "Cross Machine GH"
        })),
    )
    .await;
    assert_eq!(st_gh, StatusCode::OK, "connect gh failed: {gh_v}");

    // Also add a local-disk Anthropic key to verify audit detects split-brain accurately!
    let (st_ant, _) = json_req(
        &app_a,
        "POST",
        "/api/v1/integrations/int_anthropic/credentials",
        Some(json!({
            "secret": "sk-ant-local-split-test-9999",
            "account_label": "Local Key"
        })),
    )
    .await;
    assert_eq!(st_ant, StatusCode::OK);

    let (st_audit, audit_v) = json_req(&app_a, "GET", "/api/v1/secrets/default-vault", None).await;
    assert_eq!(st_audit, StatusCode::OK);
    assert_eq!(audit_v["summary"]["in_local_disk"], 1);
    assert_eq!(audit_v["summary"]["split_brained"], true);

    // Export Machine A's secret-free portable tree (simulating Google Drive / Git / NAS sync)
    let files = metrodeck_server::storage_sync::export_portable_tree(&state_a, &portable_dir)
        .expect("export portable tree must succeed without tripping secret-leak guard");
    assert!(files > 0);

    // --- Machine B (fresh daemon, empty disk!) ---
    let mut cfg_b = AppConfig::default();
    cfg_b.enable_local_agent_exec = false;
    cfg_b.credentials_dir = dir_b.join("creds");
    cfg_b.workspaces_dir = dir_b.join("ws");
    let state_b = AppState::new(cfg_b, Store::open_in_memory().unwrap());
    let broker_b = state_b.integrations.git_broker_token().to_string();
    let app_b = build_router(state_b.clone());

    metrodeck_server::storage_sync::restore_portable_tree(&state_b, &portable_dir)
        .expect("restore portable tree on Machine B");

    // 1. Machine B inherited default_secret_vault = "bitwarden" + target "bws-proj-001"
    let (st_dv_b, dv_b) = json_req(&app_b, "GET", "/api/v1/secrets/default-vault", None).await;
    assert_eq!(st_dv_b, StatusCode::OK);
    assert_eq!(dv_b["default_secret_vault"], "bitwarden");
    assert_eq!(dv_b["default_vault_target"], "bws-proj-001");

    // 2. Machine B automatically reconciled the vault-backed GitHub integration as Connected (zero disk!)
    let gh_b = state_b.integrations.get("int_github").unwrap();
    assert_eq!(gh_b.status, metrodeck_protocol::IntegrationStatus::Connected);
    assert_eq!(
        gh_b.metadata.get("external_secret_ref").map(|s| s.as_str()),
        Some(format!("env://{env_key}").as_str())
    );
    assert!(!dir_b.join("creds").join("int_github").join("vault.json").exists());

    // 3. Machine B's local-disk Anthropic stub did NOT leak raw key and stays Disconnected
    let ant_b = state_b.integrations.get("int_anthropic").unwrap();
    assert_eq!(ant_b.status, metrodeck_protocol::IntegrationStatus::Disconnected);

    // 4. Machine B's JIT Git broker resolves the token live via the synced external_secret_ref!
    let broker_resp = app_b
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/internal/git-credential")
                .header("content-type", "application/json")
                .header("x-ae-broker-token", &broker_b)
                .body(Body::from(
                    serde_json::to_vec(&json!({
                        "integration_id": "int_github",
                        "host": "git.cross.invalid"
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(broker_resp.status(), StatusCode::OK);
    let body_bytes = axum::body::to_bytes(broker_resp.into_body(), 64 * 1024)
        .await
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&body_bytes),
        "username=x-access-token\npassword=ghp_cross_machine_shared_token_4242\n"
    );

    unsafe {
        std::env::remove_var(&env_key);
    }
    let _ = std::fs::remove_dir_all(&tmp_root);
}

#[tokio::test]
async fn extension_and_tool_compatibility_endpoints_simulate_self_test_and_gate_reenable() {
    let store = Store::open_in_memory().unwrap();
    let mut cfg = AppConfig::default();
    cfg.enable_local_agent_exec = false;
    let state = AppState::new(cfg, store);
    let app = build_router(state.clone());

    // Register the billing-agent entity so fail-closed requester entity policy checks recognize it
    state
        .store
        .upsert_entity(UpsertEntityRequest {
            id: Some("billing-agent".into()),
            kind: EntityKind::Agent,
            name: "Billing Agent".into(),
            status: EntityStatus::Idle,
            parent_id: None,
            labels: Default::default(),
            attributes: Default::default(),
        })
        .unwrap();

    // 1. GET /api/v1/extensions includes declared uses_apis, compatibility_report, and daemon_supported_apis
    let (st_list, list_body) = json_req(&app, "GET", "/api/v1/extensions", None).await;
    assert_eq!(st_list, StatusCode::OK);
    let supported = list_body["daemon_supported_apis"]
        .as_array()
        .expect("daemon_supported_apis array");
    assert!(supported.iter().any(|v| v == "daemon.protocol.v1"));
    assert!(supported.iter().any(|v| v == "api.stt.transcribe.v1"));
    let installed = list_body["installed"].as_array().expect("installed array");
    let stt = installed
        .iter()
        .find(|e| e["id"] == "core.stt")
        .expect("core.stt seeded");
    assert!(stt["compatibility"]["uses_apis"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "api.stt.transcribe.v1"));
    assert_eq!(stt["compatibility_report"]["compatible"], true);

    // 2. POST /api/v1/system/update/compatibility/self-test passes all 5 isolated breaking scenarios
    let (st_self, self_body) = json_req(
        &app,
        "POST",
        "/api/v1/system/update/compatibility/self-test",
        Some(json!({})),
    )
    .await;
    assert_eq!(st_self, StatusCode::OK);
    assert_eq!(self_body["ok"], true, "self-test failed: {self_body}");
    assert_eq!(
        self_body["self_test"]["scenarios"].as_array().unwrap().len(),
        5
    );

    // 3. Dry-run simulation removing `api.stt.transcribe.v1` predicts core.stt would_disable without mutating DB
    let (st_sim, sim_body) = json_req(
        &app,
        "POST",
        "/api/v1/system/update/compatibility/simulate",
        Some(json!({
            "target_daemon_version": "0.9.0",
            "target_protocol_version": 1,
            "removed_apis": ["api.stt.transcribe.v1"],
            "apply": false,
            "fetch_remote": false
        })),
    )
    .await;
    assert_eq!(st_sim, StatusCode::OK);
    assert_eq!(sim_body["report"]["applied"], false);
    let sim_stt = sim_body["report"]["extensions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == "core.stt")
        .expect("core.stt in sim report");
    assert_eq!(sim_stt["action_taken"], "would_disable");
    assert_eq!(sim_stt["report"]["compatible"], false);

    // Confirm dry-run did NOT disable core.stt
    let (st_get_stt, get_stt) = json_req(&app, "GET", "/api/v1/extensions/core.stt", None).await;
    assert_eq!(st_get_stt, StatusCode::OK);
    assert_eq!(get_stt["extension"]["enabled"], true);

    // 4. Installing a custom extension using a removed/unknown API auto-disables it on install,
    //    and trying to PATCH enabled=true returns 409 Conflict!
    let (st_inst, inst_body) = json_req(
        &app,
        "POST",
        "/api/v1/extensions",
        Some(json!({
            "id": "ext.broken_api_demo",
            "name": "Broken Legacy Tool",
            "version": "1.0.0",
            "runtime": "http",
            "endpoint": "http://127.0.0.1:9991",
            "enabled": true,
            "compatibility": {
                "min_daemon_version": "0.1.0",
                "protocol_version": 1,
                "uses_apis": ["daemon.protocol.v1", "api.removed_legacy.v0"]
            }
        })),
    )
    .await;
    assert_eq!(st_inst, StatusCode::OK);
    assert_eq!(inst_body["extension"]["enabled"], false);
    assert!(inst_body["extension"]["auto_disabled_reason"]
        .as_str()
        .unwrap_or("")
        .contains("api.removed_legacy.v0"));

    let (st_patch, patch_body) = json_req(
        &app,
        "PATCH",
        "/api/v1/extensions/ext.broken_api_demo",
        Some(json!({ "enabled": true })),
    )
    .await;
    assert_eq!(st_patch, StatusCode::CONFLICT, "expected 409: {patch_body}");
}

#[tokio::test]
async fn rename_agent_session_persists_across_agents_entities_and_clawtree() {
    let store = Store::open_in_memory().unwrap();
    let mut cfg = AppConfig::default();
    cfg.enable_local_agent_exec = false;
    let state = AppState::new(cfg, store);
    let app = build_router(state.clone());

    // Register the billing-agent entity so fail-closed requester entity policy checks recognize it
    state
        .store
        .upsert_entity(UpsertEntityRequest {
            id: Some("billing-agent".into()),
            kind: EntityKind::Agent,
            name: "Billing Agent".into(),
            status: EntityStatus::Idle,
            parent_id: None,
            labels: Default::default(),
            attributes: Default::default(),
        })
        .unwrap();

    // Spawn an agent session
    let (st_spawn, spawn_v) = json_req(
        &app,
        "POST",
        "/api/v1/agents",
        Some(json!({
            "name": "Initial Session",
            "runtime": "claude",
            "host_id": "local"
        })),
    )
    .await;
    assert_eq!(st_spawn, StatusCode::OK, "spawn failed: {spawn_v}");
    let agent_id = spawn_v["agent"]["entity_id"].as_str().unwrap().to_string();

    // Empty name is rejected with 400
    let (st_empty, _) = json_req(
        &app,
        "PATCH",
        &format!("/api/v1/agents/{agent_id}"),
        Some(json!({ "name": "   " })),
    )
    .await;
    assert_eq!(st_empty, StatusCode::BAD_REQUEST);

    // Unknown agent returns 404
    let (st_missing, _) = json_req(
        &app,
        "PATCH",
        "/api/v1/agents/does-not-exist",
        Some(json!({ "name": "Nope" })),
    )
    .await;
    assert_eq!(st_missing, StatusCode::NOT_FOUND);

    // Rename succeeds and returns updated agent
    let (st_rename, rename_v) = json_req(
        &app,
        "PATCH",
        &format!("/api/v1/agents/{agent_id}"),
        Some(json!({ "name": "  Auth Refactor Session  " })),
    )
    .await;
    assert_eq!(st_rename, StatusCode::OK, "rename failed: {rename_v}");
    assert_eq!(rename_v["ok"], true);
    assert_eq!(rename_v["agent"]["name"], "Auth Refactor Session");

    // Verify persisted in GET /api/v1/agents
    let (st_list, list_v) = json_req(&app, "GET", "/api/v1/agents", None).await;
    assert_eq!(st_list, StatusCode::OK);
    let found_agent = list_v["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["entity_id"] == agent_id)
        .expect("agent present");
    assert_eq!(found_agent["name"], "Auth Refactor Session");

    // Verify persisted in GET /api/v1/entities/{id}
    let (st_ent, ent_v) = json_req(&app, "GET", &format!("/api/v1/entities/{agent_id}"), None).await;
    assert_eq!(st_ent, StatusCode::OK);
    assert_eq!(ent_v["name"], "Auth Refactor Session");

    // Verify persisted in GET /api/v1/clawtree/sessions
    let (st_ct, ct_v) = json_req(&app, "GET", "/api/v1/clawtree/sessions", None).await;
    assert_eq!(st_ct, StatusCode::OK);
    let found_ct = ct_v["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["entity_id"] == agent_id)
        .expect("clawtree session present");
    assert_eq!(found_ct["nickname"], "Auth Refactor Session");
}

#[tokio::test]
async fn tmux_recovery_status_reports_pane_health_and_auto_recover_telemetry() {
    let store = Store::open_in_memory().unwrap();
    let mut cfg = AppConfig::default();
    cfg.enable_local_agent_exec = false;
    let state = AppState::new(cfg, store);
    let app = build_router(state.clone());

    // Register the billing-agent entity so fail-closed requester entity policy checks recognize it
    state
        .store
        .upsert_entity(UpsertEntityRequest {
            id: Some("billing-agent".into()),
            kind: EntityKind::Agent,
            name: "Billing Agent".into(),
            status: EntityStatus::Idle,
            parent_id: None,
            labels: Default::default(),
            attributes: Default::default(),
        })
        .unwrap();

    let (st_spawn, spawn_v) = json_req(
        &app,
        "POST",
        "/api/v1/agents",
        Some(json!({
            "name": "Crash Recovery Test",
            "runtime": "agy",
            "host_id": "local"
        })),
    )
    .await;
    assert_eq!(st_spawn, StatusCode::OK, "spawn failed: {spawn_v}");
    let agent_id = spawn_v["agent"]["entity_id"].as_str().unwrap().to_string();

    let (st_rec, rec_v) = json_req(&app, "GET", "/api/v1/tmux/recovery", None).await;
    assert_eq!(st_rec, StatusCode::OK, "recovery status failed: {rec_v}");
    assert_eq!(rec_v["ok"], true);
    assert_eq!(rec_v["auto_recover"], true);
    let row = rec_v["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["agent_id"] == agent_id)
        .expect("agent present in recovery status");
    assert_eq!(row["pane_health"], "session_missing");
    assert_eq!(row["recoverable"], true);
    assert_eq!(row["crash_count"], 0);
    assert_eq!(row["circuit_open"], false);
}
