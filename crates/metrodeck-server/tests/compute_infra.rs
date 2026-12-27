use std::collections::BTreeMap;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use chrono::Utc;
use metrodeck_protocol::{
    ComputeAccessTier, ComputeDelegatedGrant, ComputeExecRequest, ComputeHostPolicy,
    ComputeIsolationMode, ComputeJobStatus, ComputeWorkspaceSyncMode, HealthState, InfraAuthMode,
    InfraConnectivityMode, ManagedInfraMode, ManagedInfraSpec, PermissionRule, PolicyEffect,
    SessionAllocationMode,
};
use metrodeck_server::{build_router, AppConfig, AppState};
use metrodeck_store::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

fn test_state() -> AppState {
    let store = Store::open_in_memory().expect("in-memory sqlite store");
    AppState::new(AppConfig::default(), store)
}

async fn json_request(
    app: &axum::Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    let req_body = if let Some(v) = body {
        builder = builder.header("content-type", "application/json");
        Body::from(v.to_string())
    } else {
        Body::empty()
    };
    let resp = app
        .clone()
        .oneshot(builder.body(req_body).unwrap())
        .await
        .expect("oneshot request");
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 2 * 1024 * 1024)
        .await
        .expect("read body");
    let parsed: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        json!({ "raw": String::from_utf8_lossy(&bytes).to_string() })
    });
    (status, parsed)
}

fn seed_remote_station(state: &AppState, id: &str, name: &str, allow_direct_ssh: bool) {
    let now = Utc::now();
    let mut policy = ComputeHostPolicy::default();
    policy.allow_direct_ssh = allow_direct_ssh;
    let spec = ManagedInfraSpec {
        id: id.into(),
        name: name.into(),
        mode: ManagedInfraMode::HostNode,
        endpoint: "http://127.0.0.1:19999".into(),
        endpoints: vec![],
        connectivity: InfraConnectivityMode::Tailscale,
        auth_mode: InfraAuthMode::Disabled,
        oidc: None,
        allocation_mode: SessionAllocationMode::SharedHost,
        drivers: vec!["docker".into(), "local".into()],
        has_credentials: false,
        health: HealthState::Healthy,
        version: Some("0.2.5".into()),
        last_seen_at: Some(now),
        setup_state: None,
        setup_error: None,
        setup_steps: vec![],
        last_setup_at: None,
        strict_mode: false,
        ssh_target: Some("builder@10.99.0.10".into()),
        ssh_port: Some(22),
        ssh_secret_id: Some("sec_ssh_secret_hidden".into()),
        compute_policy: policy,
        tags: vec!["homelab".into(), "builder".into()],
        metadata: BTreeMap::new(),
        created_at: now,
        updated_at: now,
    };
    state.store.upsert_managed_infra(spec).unwrap();
}

#[tokio::test]
async fn catalog_is_fail_closed_by_default_and_never_leaks_ssh_secrets() {
    let state = test_state();
    seed_remote_station(&state, "homelab-1", "Homelab Builder", false);
    let app = build_router(state.clone());

    // 1. Agent without catalog permission sees 0 entries and 2 gated hosts (local-pc + homelab-1)
    let (status, mcp_res) = json_request(
        &app,
        Method::POST,
        "/mcp?agent_id=agent-alpha",
        Some(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "operator_fleet_catalog",
                "arguments": {}
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let text = mcp_res["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["catalog_kind"], json!("metrodeck_operator_fleet"));
    assert!(
        payload["scope_note"]
            .as_str()
            .unwrap_or("")
            .contains("MetroDeck Operator Fleet"),
        "catalog must include explicit Operator Fleet scope_note"
    );
    assert_eq!(payload["catalog_authorized"], json!(false));
    assert_eq!(payload["entries"].as_array().unwrap().len(), 0);
    assert_eq!(payload["gated_station_count"], json!(2));

    // 2. Agent requests catalog access via MCP -> operator approves -> agent sees full catalog (without raw ssh_target!)
    let (_, req_res) = json_request(
        &app,
        Method::POST,
        "/mcp?agent_id=agent-alpha",
        Some(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "operator_fleet_request_access",
                "arguments": {
                    "access_tier": "catalog",
                    "reason": "Need to find a fast Linux host with Rust toolchain for release compile"
                }
            }
        })),
    )
    .await;
    let req_payload: Value =
        serde_json::from_str(req_res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let approval_id = req_payload["approval_id"].as_str().unwrap().to_string();

    let (dec_status, dec_body) = json_request(
        &app,
        Method::POST,
        &format!("/api/v1/approvals/{approval_id}/decide"),
        Some(json!({ "approve": true, "note": "Approved catalog browse" })),
    )
    .await;
    assert_eq!(dec_status, StatusCode::OK, "decide failed: {dec_body}");
    assert_eq!(dec_body["approval"]["status"], json!("fulfilled"));

    // 3. Re-query catalog as agent-alpha -> now authorized and sees both stations, zero leaked SSH strings
    let (_, cat2_res) = json_request(
        &app,
        Method::POST,
        "/mcp?agent_id=agent-alpha",
        Some(json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "operator_fleet_catalog",
                "arguments": {}
            }
        })),
    )
    .await;
    let cat2_text = cat2_res["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        !cat2_text.contains("builder@10.99.0.10"),
        "agent catalog MUST NOT expose raw ssh_target"
    );
    assert!(
        !cat2_text.contains("sec_ssh_secret_hidden"),
        "agent catalog MUST NOT expose vault secret IDs"
    );
    let cat2: Value = serde_json::from_str(cat2_text).unwrap();
    assert_eq!(cat2["catalog_authorized"], json!(true));
    assert_eq!(cat2["entries"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn direct_ssh_cannot_be_bypassed_by_wildcard_rule_and_requires_host_opt_in() {
    let state = test_state();
    seed_remote_station(&state, "homelab-locked", "Locked Box", false);
    seed_remote_station(&state, "homelab-ssh", "SSH Opt-In Box", true);

    // Even if a broad "*" allow rule exists, DirectSsh MUST still be denied!
    state
        .store
        .upsert_permission_rule(PermissionRule {
            id: "broad-wildcard".into(),
            subject: "*".into(),
            capability: "*".into(),
            effect: PolicyEffect::Allow,
            expires_at: None,
            reason: "broad tool allow".into(),
        })
        .unwrap();

    let dec = metrodeck_server::compute::check_compute_authorization(
        &state,
        Some("agent-beta"),
        None,
        ComputeAccessTier::DirectSsh,
        Some("homelab-ssh"),
    );
    assert_eq!(
        dec.effect,
        PolicyEffect::Deny,
        "generic '*' allow rule must NEVER authorize direct_ssh"
    );

    // Attempting compute_run with direct_ssh on locked box fails with 403 allow_direct_ssh=false
    let res_locked = metrodeck_server::compute::start_compute_job(
        &state,
        ComputeExecRequest {
            infra_id: "homelab-locked".into(),
            command: "whoami".into(),
            access_tier: ComputeAccessTier::DirectSsh,
            isolation: ComputeIsolationMode::DirectSsh,
            sync_workspace: ComputeWorkspaceSyncMode::None,
            workdir: None,
            container_image: None,
            timeout_secs: Some(15),
            env: BTreeMap::new(),
            fetch_artifacts: vec![],
            project_id: None,
            requester_entity_id: Some("agent-beta".into()),
            workspace_patch: None,
            wait: true,
            max_cpus: None,
            max_memory_mb: None,
            max_disk_mb: None,
            cache_volume: None,
            delegated_grant: None,
        },
        false,
    )
    .await;
    let err_locked = res_locked.expect_err("locked host must reject direct_ssh");
    assert_eq!(err_locked.0, StatusCode::FORBIDDEN);
    assert!(err_locked.1.contains("allow_direct_ssh=false"));

    // Requesting direct_ssh on homelab-ssh via Inbox approval grants a STRICTLY time-bounded rule
    let app = build_router(state.clone());
    let (_, req_res) = json_request(
        &app,
        Method::POST,
        "/mcp?agent_id=agent-beta",
        Some(json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "operator_fleet_request_access",
                "arguments": {
                    "access_tier": "direct_ssh",
                    "infra_id": "homelab-ssh",
                    "reason": "Inspect systemd build service logs directly on box"
                }
            }
        })),
    )
    .await;
    let req_payload: Value =
        serde_json::from_str(req_res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let approval_id = req_payload["approval_id"].as_str().unwrap();

    let (dec_status, dec_body) = json_request(
        &app,
        Method::POST,
        &format!("/api/v1/approvals/{approval_id}/decide"),
        Some(json!({ "approve": true })),
    )
    .await;
    assert_eq!(dec_status, StatusCode::OK);
    assert!(
        dec_body["approval"]["execution_result"]["expires_at"].is_string(),
        "Direct SSH grant MUST always carry a finite expiration timestamp"
    );

    let dec_after = metrodeck_server::compute::check_compute_authorization(
        &state,
        Some("agent-beta"),
        None,
        ComputeAccessTier::DirectSsh,
        Some("homelab-ssh"),
    );
    assert_eq!(dec_after.effect, PolicyEffect::Allow);
}

#[tokio::test]
async fn kill_switch_immediately_terminates_running_job_and_revokes_grants() {
    let state = test_state();
    let app = build_router(state.clone());

    // Grant isolated_build on local-pc to agent-gamma
    state
        .store
        .upsert_permission_rule(PermissionRule {
            id: "rule_iso_local".into(),
            subject: "entity:agent-gamma".into(),
            capability: "compute.exec.isolated.local-pc".into(),
            effect: PolicyEffect::Allow,
            expires_at: None,
            reason: "approved isolated build".into(),
        })
        .unwrap();

    // Verify isolated build runs and strips secret env vars
    let mut env = BTreeMap::new();
    env.insert("SAFE_BUILD_FLAG".into(), "ok_value".into());
    env.insert("ANTHROPIC_API_KEY".into(), "sk-secret-must-not-appear".into());
    env.insert("LD_PRELOAD".into(), "/tmp/bad.so".into());

    let fast_job = metrodeck_server::compute::start_compute_job(
        &state,
        ComputeExecRequest {
            infra_id: "local-pc".into(),
            command: "echo SAFE=$SAFE_BUILD_FLAG SECRET=$ANTHROPIC_API_KEY PRELOAD=$LD_PRELOAD".into(),
            access_tier: ComputeAccessTier::IsolatedBuild,
            isolation: ComputeIsolationMode::Auto,
            sync_workspace: ComputeWorkspaceSyncMode::None,
            workdir: None,
            container_image: None,
            timeout_secs: Some(15),
            env,
            fetch_artifacts: vec![],
            project_id: None,
            requester_entity_id: Some("agent-gamma".into()),
            workspace_patch: None,
            wait: true,
            max_cpus: None,
            max_memory_mb: None,
            max_disk_mb: None,
            cache_volume: None,
            delegated_grant: None,
        },
        false,
    )
    .await
    .expect("fast isolated build should succeed");
    assert_eq!(fast_job.status, ComputeJobStatus::Succeeded);
    assert!(fast_job.stdout_tail.contains("SAFE=ok_value"));
    assert!(!fast_job.stdout_tail.contains("sk-secret-must-not-appear"));
    assert!(!fast_job.stdout_tail.contains("/tmp/bad.so"));

    // Start an async long-running job (simulating heavy compile)
    let long_job = metrodeck_server::compute::start_compute_job(
        &state,
        ComputeExecRequest {
            infra_id: "local-pc".into(),
            command: "sleep 30".into(),
            access_tier: ComputeAccessTier::IsolatedBuild,
            isolation: ComputeIsolationMode::Auto,
            sync_workspace: ComputeWorkspaceSyncMode::None,
            workdir: None,
            container_image: None,
            timeout_secs: Some(60),
            env: BTreeMap::new(),
            fetch_artifacts: vec![],
            project_id: None,
            requester_entity_id: Some("agent-gamma".into()),
            workspace_patch: None,
            wait: false,
            max_cpus: None,
            max_memory_mb: None,
            max_disk_mb: None,
            cache_volume: None,
            delegated_grant: None,
        },
        false,
    )
    .await
    .expect("async job should start");

    tokio::time::sleep(Duration::from_millis(150)).await;

    // Pull the Emergency Kill Switch on local-pc!
    let (ks_status, ks_body) = json_request(
        &app,
        Method::POST,
        "/api/v1/local-infra/kill-switch",
        Some(json!({
            "engage": true,
            "revoke_grants": true,
            "reason": "Need my laptop CPU back immediately"
        })),
    )
    .await;
    assert_eq!(ks_status, StatusCode::OK, "kill switch failed: {ks_body}");
    assert_eq!(ks_body["kill_switch_engaged"], json!(true));
    assert_eq!(ks_body["compute_mode"], json!("paused"));
    assert_eq!(ks_body["jobs_terminated"], json!(1));
    assert_eq!(ks_body["grants_revoked"], json!(1));

    // Wait briefly for killed job state transition
    let mut final_status = None;
    for _ in 0..30 {
        if let Some(j) = state.compute.get_job(&long_job.job_id) {
            if j.status.is_terminal() {
                final_status = Some(j.status);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        final_status,
        Some(ComputeJobStatus::KilledBySwitch),
        "running job must immediately transition to killed_by_switch"
    );

    // Subsequent job attempts are unconditionally blocked even with operator_bypass=true!
    let blocked = metrodeck_server::compute::start_compute_job(
        &state,
        ComputeExecRequest {
            infra_id: "local-pc".into(),
            command: "echo should-not-run".into(),
            access_tier: ComputeAccessTier::IsolatedBuild,
            isolation: ComputeIsolationMode::SandboxDir,
            sync_workspace: ComputeWorkspaceSyncMode::None,
            workdir: None,
            container_image: None,
            timeout_secs: Some(15),
            env: BTreeMap::new(),
            fetch_artifacts: vec![],
            project_id: None,
            requester_entity_id: None,
            workspace_patch: None,
            wait: true,
            max_cpus: None,
            max_memory_mb: None,
            max_disk_mb: None,
            cache_volume: None,
            delegated_grant: None,
        },
        true,
    )
    .await
    .expect_err("kill switch must unconditionally block new compute jobs");
    assert_eq!(blocked.0, StatusCode::SERVICE_UNAVAILABLE);
    assert!(blocked.1.contains("host_paused_or_cut_off"));
}

#[tokio::test]
async fn laptop_idle_only_mode_reclaims_active_jobs_when_owner_returns() {
    let state = test_state();
    let app = build_router(state.clone());

    // Configure local-pc as Away/Idle-Only with owner currently away
    let (st, _) = json_request(
        &app,
        Method::PUT,
        "/api/v1/local-infra/compute-policy",
        Some(json!({
            "compute_mode": "idle_only",
            "owner_present": false,
            "reclaim_on_owner_active": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Start an async job while owner is away
    let job = metrodeck_server::compute::start_compute_job(
        &state,
        ComputeExecRequest {
            infra_id: "local-pc".into(),
            command: "sleep 20".into(),
            access_tier: ComputeAccessTier::IsolatedBuild,
            isolation: ComputeIsolationMode::SandboxDir,
            sync_workspace: ComputeWorkspaceSyncMode::None,
            workdir: None,
            container_image: None,
            timeout_secs: Some(60),
            env: BTreeMap::new(),
            fetch_artifacts: vec![],
            project_id: None,
            requester_entity_id: None,
            workspace_patch: None,
            wait: false,
            max_cpus: None,
            max_memory_mb: None,
            max_disk_mb: None,
            cache_volume: None,
            delegated_grant: None,
        },
        true,
    )
    .await
    .expect("job should run while owner is away");

    tokio::time::sleep(Duration::from_millis(120)).await;

    // Owner returns to laptop -> report owner_present = true -> auto-reclaims running job!
    let (act_status, act_body) = json_request(
        &app,
        Method::POST,
        "/api/v1/local-infra/owner-activity",
        Some(json!({ "owner_present": true, "note": "User resumed keyboard activity" })),
    )
    .await;
    assert_eq!(act_status, StatusCode::OK);
    assert_eq!(act_body["accepting_jobs"], json!(false));
    assert_eq!(act_body["jobs_terminated"], json!(1));

    let mut terminated = false;
    for _ in 0..30 {
        if let Some(j) = state.compute.get_job(&job.job_id) {
            if j.status == ComputeJobStatus::KilledBySwitch {
                terminated = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(terminated, "IdleOnly auto-reclaim must terminate active agent jobs when owner returns");
}

#[tokio::test]
async fn artifact_path_traversal_is_rejected() {
    let state = test_state();
    let res = metrodeck_server::compute::start_compute_job(
        &state,
        ComputeExecRequest {
            infra_id: "local-pc".into(),
            command: "echo hi".into(),
            access_tier: ComputeAccessTier::IsolatedBuild,
            isolation: ComputeIsolationMode::SandboxDir,
            sync_workspace: ComputeWorkspaceSyncMode::None,
            workdir: None,
            container_image: None,
            timeout_secs: Some(15),
            env: BTreeMap::new(),
            fetch_artifacts: vec!["../../etc/passwd".into()],
            project_id: None,
            requester_entity_id: None,
            workspace_patch: None,
            wait: true,
            max_cpus: None,
            max_memory_mb: None,
            max_disk_mb: None,
            cache_volume: None,
            delegated_grant: None,
        },
        true,
    )
    .await;
    let err = res.expect_err("path traversal artifact must be rejected");
    assert_eq!(err.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn mcp_exposes_all_compute_tools_and_hardened_instructions() {
    let state = test_state();
    let app = build_router(state);

    let (st_init, init_body) = json_request(
        &app,
        Method::POST,
        "/mcp",
        Some(json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} })),
    )
    .await;
    assert_eq!(st_init, StatusCode::OK);
    let instructions = init_body["result"]["instructions"].as_str().unwrap_or("");
    assert!(instructions.contains("MetroDeck Operator Fleet"));
    assert!(instructions.contains("operator_fleet_catalog"));
    assert!(instructions.contains("operator_fleet_request_access"));
    assert!(instructions.contains("host_paused_or_cut_off"));

    let (st_list, list_body) = json_request(
        &app,
        Method::POST,
        "/mcp",
        Some(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} })),
    )
    .await;
    assert_eq!(st_list, StatusCode::OK);
    let names: Vec<&str> = list_body["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    for expected in [
        "operator_fleet_catalog",
        "operator_fleet_request_access",
        "operator_fleet_run",
        "operator_fleet_job_status",
        "operator_fleet_cancel_job",
    ] {
        assert!(names.contains(&expected), "missing MCP tool {expected}");
    }
    for legacy in [
        "compute_catalog",
        "compute_request_access",
        "compute_run",
        "compute_job_status",
        "compute_cancel_job",
    ] {
        assert!(
            !names.contains(&legacy),
            "legacy alias {legacy} should not be advertised in tools/list"
        );
    }
}

#[tokio::test]
async fn legacy_compute_mcp_tool_aliases_remain_callable() {
    let state = test_state();
    let app = build_router(state);

    let (st_cat, cat_body) = json_request(
        &app,
        Method::POST,
        "/mcp?agent_id=agent-legacy",
        Some(json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "compute_catalog",
                "arguments": {}
            }
        })),
    )
    .await;
    assert_eq!(st_cat, StatusCode::OK);
    let cat_payload: Value =
        serde_json::from_str(cat_body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(cat_payload["ok"], json!(true));
    assert_eq!(cat_payload["catalog_kind"], json!("metrodeck_operator_fleet"));

    let (st_jobs, jobs_body) = json_request(
        &app,
        Method::POST,
        "/mcp?agent_id=agent-legacy",
        Some(json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "name": "compute_job_status",
                "arguments": {}
            }
        })),
    )
    .await;
    assert_eq!(st_jobs, StatusCode::OK);
    let jobs_payload: Value =
        serde_json::from_str(jobs_body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(jobs_payload["ok"], json!(true));
}

#[tokio::test]
async fn cross_host_approved_isolated_build_runs_on_target_and_enforces_all_security_bounds() {
    let tmp = std::env::temp_dir().join(format!(
        "mdt-cross-host-compute-{}",
        uuid::Uuid::now_v7().simple()
    ));
    let dir_a = tmp.join("machine-a");
    let dir_b = tmp.join("machine-b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();

    let state_a = AppState::new(
        AppConfig {
            credentials_dir: dir_a.join("creds"),
            workspaces_dir: dir_a.join("ws"),
            db_path: dir_a.join("a.db"),
            ..AppConfig::default()
        },
        Store::open_in_memory().unwrap(),
    );
    let state_b = AppState::new(
        AppConfig {
            credentials_dir: dir_b.join("creds"),
            workspaces_dir: dir_b.join("ws"),
            db_path: dir_b.join("b.db"),
            ..AppConfig::default()
        },
        Store::open_in_memory().unwrap(),
    );

    // Enable local hosting on Machine B (target host, e.g. SORRER / MacBook)
    let app_b = build_router(state_b.clone());
    let (st_cfg, _) = json_request(
        &app_b,
        Method::PUT,
        "/api/v1/local-infra/compute-policy",
        Some(json!({
            "compute_mode": "active",
            "allow_isolated_builds": true
        })),
    )
    .await;
    assert_eq!(st_cfg, StatusCode::OK);
    let (st_en, _) = json_request(
        &app_b,
        Method::POST,
        "/api/v1/local-infra",
        Some(json!({
            "enabled": true,
            "auth_mode": "disabled"
        })),
    )
    .await;
    assert_eq!(st_en, StatusCode::OK);

    // Read Machine B's own hostname via /infra/v1/compute/capabilities
    let (st_caps, caps_body) = json_request(
        &app_b,
        Method::GET,
        "/infra/v1/compute/capabilities",
        None,
    )
    .await;
    assert_eq!(st_caps, StatusCode::OK);
    let host_b_name = caps_body["capabilities"]["hostname"]
        .as_str()
        .unwrap_or("target-b")
        .to_string();

    // Serve Machine B over a real loopback TCP listener
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr_b = listener.local_addr().unwrap();
    let srv_b = tokio::spawn(async move {
        let _ = axum::serve(listener, app_b).await;
    });

    // Register the requesting agent session locally on Machine A (just like ore-2-44ddd920 on Homelab)
    let now = Utc::now();
    state_a
        .store
        .upsert_agent_session(metrodeck_protocol::AgentSessionSpec {
            entity_id: "ore-2-44ddd920".into(),
            name: "ore-2".into(),
            runtime: metrodeck_protocol::AgentRuntime::Claude,
            transport: Default::default(),
            role: "worker".into(),
            host_id: "local-pc".into(),
            infra_id: None,
            environment_id: None,
            sandbox_id: "local".into(),
            lockai_session_id: None,
            conversation_id: None,
            project_id: Some("ore-de252e01".into()),
            integration_id: None,
            mcp_ids: vec![],
            clawtree_session: Some("ore-2-44ddd920".into()),
            worktree_mode: Default::default(),
            worktree_path: None,
            worktree_branch: None,
            shared_worktree_agent_id: None,
            execution_target: metrodeck_protocol::SessionExecutionTarget::Native,
            execution_distro: None,
            model: None,
            effort: None,
            yolo: false,
            permission_mode: None,
            active_goal: None,
            status: metrodeck_protocol::EntityStatus::Idle,
            created_at: Some(now),
            updated_at: now,
        })
        .unwrap();

    // Register Machine B on Machine A with its real hostname
    let target_infra_id = "host-sorrer-01a27b77";
    state_a
        .store
        .upsert_managed_infra(ManagedInfraSpec {
            id: target_infra_id.into(),
            name: host_b_name.clone(),
            mode: ManagedInfraMode::HostNode,
            endpoint: format!("http://{addr_b}"),
            endpoints: vec![],
            connectivity: InfraConnectivityMode::Tailscale,
            auth_mode: InfraAuthMode::Disabled,
            oidc: None,
            allocation_mode: SessionAllocationMode::SharedHost,
            drivers: vec!["local".into()],
            has_credentials: false,
            health: HealthState::Healthy,
            version: None,
            last_seen_at: Some(now),
            setup_state: None,
            setup_error: None,
            setup_steps: vec![],
            last_setup_at: None,
            strict_mode: false,
            ssh_target: None,
            ssh_port: None,
            ssh_secret_id: None,
            compute_policy: ComputeHostPolicy::default(),
            tags: vec![],
            metadata: BTreeMap::new(),
            created_at: now,
            updated_at: now,
        })
        .unwrap();

    let app_a = build_router(state_a.clone());

    // 1. No approval on A -> refused 403
    let err_unapproved = metrodeck_server::compute::start_compute_job(
        &state_a,
        ComputeExecRequest {
            infra_id: target_infra_id.into(),
            command: "echo should-not-run".into(),
            access_tier: ComputeAccessTier::IsolatedBuild,
            isolation: ComputeIsolationMode::Auto,
            sync_workspace: ComputeWorkspaceSyncMode::None,
            workdir: None,
            container_image: None,
            timeout_secs: Some(15),
            env: BTreeMap::new(),
            fetch_artifacts: vec![],
            project_id: Some("ore-de252e01".into()),
            requester_entity_id: Some("ore-2-44ddd920".into()),
            workspace_patch: None,
            wait: true,
            max_cpus: None,
            max_memory_mb: None,
            max_disk_mb: None,
            cache_volume: None,
            delegated_grant: None,
        },
        false,
    )
    .await
    .expect_err("unapproved job on A must be rejected");
    assert_eq!(err_unapproved.0, StatusCode::FORBIDDEN);

    // Direct call to B with NO delegated grant -> refused 403, error names B (NOT misleading infra_id='local-pc')
    let http = reqwest::Client::new();
    let direct_no_grant = http
        .post(format!("http://{addr_b}/infra/v1/compute/exec"))
        .json(&json!({
            "infra_id": "local-pc",
            "command": "echo no-grant",
            "access_tier": "isolated_build",
            "isolation": "auto",
            "requester_entity_id": "ore-2-44ddd920",
            "wait": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(direct_no_grant.status(), StatusCode::FORBIDDEN);
    let direct_body = direct_no_grant.text().await.unwrap();
    assert!(
        !direct_body.contains("infra_id='local-pc'"),
        "error on B must not suggest misleading infra_id='local-pc': {direct_body}"
    );
    assert!(
        direct_body.contains(&host_b_name),
        "error on B should name real host '{host_b_name}': {direct_body}"
    );

    // 2. Request access via MCP on A and approve in Inbox -> job runs and succeeds on B!
    let (_, req_res) = json_request(
        &app_a,
        Method::POST,
        "/mcp?agent_id=ore-2-44ddd920&project_id=ore-de252e01",
        Some(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "operator_fleet_request_access",
                "arguments": {
                    "access_tier": "isolated_build",
                    "infra_id": target_infra_id,
                    "ttl_seconds": 7200,
                    "reason": "Run cross-host isolated build"
                }
            }
        })),
    )
    .await;
    let req_payload: Value =
        serde_json::from_str(req_res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let approval_id = req_payload["approval_id"].as_str().unwrap();

    let (dec_status, dec_body) = json_request(
        &app_a,
        Method::POST,
        &format!("/api/v1/approvals/{approval_id}/decide"),
        Some(json!({ "approve": true })),
    )
    .await;
    assert_eq!(dec_status, StatusCode::OK);
    let approved_rule_id = dec_body["approval"]["execution_result"]["permission_rule"]["id"]
        .as_str()
        .expect("approved permission rule id")
        .to_string();

    // Execute approved job from A -> B (with per-job limits + persistent cache_volume!)
    let job1 = metrodeck_server::compute::start_compute_job(
        &state_a,
        ComputeExecRequest {
            infra_id: target_infra_id.into(),
            command: "echo hello-from-b && echo cached-artifact-v1 > \"$METRODECK_CACHE_DIR/out.txt\" && echo DISK=$METRODECK_MAX_DISK_MB".into(),
            access_tier: ComputeAccessTier::IsolatedBuild,
            isolation: ComputeIsolationMode::Auto,
            sync_workspace: ComputeWorkspaceSyncMode::None,
            workdir: None,
            container_image: None,
            timeout_secs: Some(30),
            env: BTreeMap::new(),
            fetch_artifacts: vec![],
            project_id: Some("ore-de252e01".into()),
            requester_entity_id: Some("ore-2-44ddd920".into()),
            workspace_patch: None,
            wait: true,
            max_cpus: Some(1.0),
            max_memory_mb: Some(1024),
            max_disk_mb: Some(512),
            cache_volume: Some("ore-build-cache".into()),
            delegated_grant: None,
        },
        false,
    )
    .await
    .expect("approved cross-host isolated_build must run on B");
    assert_eq!(
        job1.status,
        ComputeJobStatus::Succeeded,
        "cross-host job failed: isolation={:?} exit={:?} err={:?} stdout={:?} stderr={:?}",
        job1.isolation_used,
        job1.exit_code,
        job1.error,
        job1.stdout_tail,
        job1.stderr_tail
    );
    assert!(job1.stdout_tail.contains("hello-from-b"));
    assert!(job1.stdout_tail.contains("DISK=512"));
    assert_eq!(job1.effective_cpus, Some(1.0));
    assert_eq!(job1.effective_memory_mb, Some(1024));
    assert_eq!(job1.effective_disk_mb, Some(512));
    assert_eq!(job1.cache_volume.as_deref(), Some("ore-build-cache"));

    // Second job with same cache_volume reads persisted build output from Job 1
    let job2 = metrodeck_server::compute::start_compute_job(
        &state_a,
        ComputeExecRequest {
            infra_id: target_infra_id.into(),
            command: "cat \"$METRODECK_CACHE_DIR/out.txt\"".into(),
            access_tier: ComputeAccessTier::IsolatedBuild,
            isolation: ComputeIsolationMode::Auto,
            sync_workspace: ComputeWorkspaceSyncMode::None,
            workdir: None,
            container_image: None,
            timeout_secs: Some(30),
            env: BTreeMap::new(),
            fetch_artifacts: vec![],
            project_id: Some("ore-de252e01".into()),
            requester_entity_id: Some("ore-2-44ddd920".into()),
            workspace_patch: None,
            wait: true,
            max_cpus: None,
            max_memory_mb: None,
            max_disk_mb: None,
            cache_volume: Some("ore-build-cache".into()),
            delegated_grant: None,
        },
        false,
    )
    .await
    .expect("second job using cache_volume must succeed");
    assert_eq!(job2.status, ComputeJobStatus::Succeeded);
    assert!(
        job2.stdout_tail.contains("cached-artifact-v1"),
        "cache_volume must persist output between jobs: {:?}",
        job2.stdout_tail
    );
    // Documented defaults applied when limits omitted
    assert_eq!(job2.effective_memory_mb, Some(4096));
    assert_eq!(job2.effective_disk_mb, Some(10240));

    // 3. Another session on A is refused
    let err_other_session = metrodeck_server::compute::start_compute_job(
        &state_a,
        ComputeExecRequest {
            infra_id: target_infra_id.into(),
            command: "echo intruder".into(),
            access_tier: ComputeAccessTier::IsolatedBuild,
            isolation: ComputeIsolationMode::Auto,
            sync_workspace: ComputeWorkspaceSyncMode::None,
            workdir: None,
            container_image: None,
            timeout_secs: Some(15),
            env: BTreeMap::new(),
            fetch_artifacts: vec![],
            project_id: Some("ore-de252e01".into()),
            requester_entity_id: Some("different-session-999".into()),
            workspace_patch: None,
            wait: true,
            max_cpus: None,
            max_memory_mb: None,
            max_disk_mb: None,
            cache_volume: None,
            delegated_grant: None,
        },
        false,
    )
    .await
    .expect_err("another session must be refused");
    assert_eq!(err_other_session.0, StatusCode::FORBIDDEN);

    // 4. Direct verification checks against B for all tamper/replay/scope attacks
    let mut valid_grant = ComputeDelegatedGrant {
        rule_id: approved_rule_id.clone(),
        approval_id: Some(approval_id.to_string()),
        requester_entity_id: "ore-2-44ddd920".into(),
        project_id: Some("ore-de252e01".into()),
        target_infra_id: target_infra_id.into(),
        target_host: host_b_name.clone(),
        access_tier: ComputeAccessTier::IsolatedBuild,
        capability: format!("compute.exec.isolated.{target_infra_id}"),
        issued_at: Utc::now(),
        expires_at: Utc::now() + chrono::Duration::seconds(3600),
        signature: String::new(),
    };
    metrodeck_server::compute::sign_delegated_compute_grant(&mut valid_grant, None);

    // 4a. Expired proof -> 403
    let mut expired_grant = valid_grant.clone();
    expired_grant.expires_at = Utc::now() - chrono::Duration::seconds(10);
    metrodeck_server::compute::sign_delegated_compute_grant(&mut expired_grant, None);
    let r_exp = http
        .post(format!("http://{addr_b}/infra/v1/compute/exec"))
        .json(&json!({
            "infra_id": "local-pc",
            "command": "echo exp",
            "access_tier": "isolated_build",
            "isolation": "auto",
            "requester_entity_id": "ore-2-44ddd920",
            "delegated_grant": expired_grant,
            "wait": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_exp.status(), StatusCode::FORBIDDEN);

    // 4b. Wrong session -> 403
    let r_sess = http
        .post(format!("http://{addr_b}/infra/v1/compute/exec"))
        .json(&json!({
            "infra_id": "local-pc",
            "command": "echo wrong-session",
            "access_tier": "isolated_build",
            "isolation": "auto",
            "requester_entity_id": "other-session",
            "delegated_grant": valid_grant,
            "wait": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_sess.status(), StatusCode::FORBIDDEN);

    // 4c. Wrong host -> 403
    let mut wrong_host_grant = valid_grant.clone();
    wrong_host_grant.target_infra_id = "host-alexanders-mbp-01a267f3".into();
    wrong_host_grant.target_host = "Alexanders-MBP-Other".into();
    wrong_host_grant.capability = "compute.exec.isolated.host-alexanders-mbp-01a267f3".into();
    metrodeck_server::compute::sign_delegated_compute_grant(&mut wrong_host_grant, None);
    let r_host = http
        .post(format!("http://{addr_b}/infra/v1/compute/exec"))
        .json(&json!({
            "infra_id": "local-pc",
            "command": "echo wrong-host",
            "access_tier": "isolated_build",
            "isolation": "auto",
            "requester_entity_id": "ore-2-44ddd920",
            "delegated_grant": wrong_host_grant,
            "wait": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_host.status(), StatusCode::FORBIDDEN);

    // 4d. Higher tier than approved (`direct_ssh`) -> 403
    let r_tier = http
        .post(format!("http://{addr_b}/infra/v1/compute/exec"))
        .json(&json!({
            "infra_id": "local-pc",
            "command": "echo ssh-escalate",
            "access_tier": "direct_ssh",
            "isolation": "direct_ssh",
            "requester_entity_id": "ore-2-44ddd920",
            "delegated_grant": valid_grant,
            "wait": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_tier.status(), StatusCode::FORBIDDEN);

    // 4e. Altered/tampered proof (mutated expiry after signing) -> 403
    let mut tampered_grant = valid_grant.clone();
    tampered_grant.expires_at = Utc::now() + chrono::Duration::seconds(7200);
    let r_tamp = http
        .post(format!("http://{addr_b}/infra/v1/compute/exec"))
        .json(&json!({
            "infra_id": "local-pc",
            "command": "echo tampered",
            "access_tier": "isolated_build",
            "isolation": "auto",
            "requester_entity_id": "ore-2-44ddd920",
            "delegated_grant": tampered_grant,
            "wait": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_tamp.status(), StatusCode::FORBIDDEN);

    // 5. B paused or kill switch engaged -> refused 503 despite valid approval!
    let app_b_ctrl = build_router(state_b.clone());
    let (ks_st, _) = json_request(
        &app_b_ctrl,
        Method::POST,
        "/api/v1/local-infra/kill-switch",
        Some(json!({ "engage": true, "revoke_grants": true, "reason": "owner reclaimed host" })),
    )
    .await;
    assert_eq!(ks_st, StatusCode::OK);
    let r_paused = http
        .post(format!("http://{addr_b}/infra/v1/compute/exec"))
        .json(&json!({
            "infra_id": "local-pc",
            "command": "echo while-paused",
            "access_tier": "isolated_build",
            "isolation": "auto",
            "requester_entity_id": "ore-2-44ddd920",
            "delegated_grant": valid_grant,
            "wait": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_paused.status(), StatusCode::SERVICE_UNAVAILABLE);

    // Even after disengaging B's kill switch, pre-kill-switch proof stays revoked (403)!
    let (ks_off, _) = json_request(
        &app_b_ctrl,
        Method::POST,
        "/api/v1/local-infra/kill-switch",
        Some(json!({ "engage": false, "resume_mode": "active" })),
    )
    .await;
    assert_eq!(ks_off, StatusCode::OK);
    let r_post_ks = http
        .post(format!("http://{addr_b}/infra/v1/compute/exec"))
        .json(&json!({
            "infra_id": "local-pc",
            "command": "echo post-ks-replay",
            "access_tier": "isolated_build",
            "isolation": "auto",
            "requester_entity_id": "ore-2-44ddd920",
            "delegated_grant": valid_grant,
            "wait": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_post_ks.status(), StatusCode::FORBIDDEN);

    // 6. Revoking permission rule on A stops further jobs on A AND revokes fresh proof on B!
    let mut fresh_grant = valid_grant.clone();
    fresh_grant.issued_at = Utc::now() + chrono::Duration::seconds(1);
    metrodeck_server::compute::sign_delegated_compute_grant(&mut fresh_grant, None);

    let (del_st, _) = json_request(
        &app_a,
        Method::DELETE,
        &format!("/api/v1/permissions/{approved_rule_id}"),
        None,
    )
    .await;
    assert_eq!(del_st, StatusCode::OK);

    // Direct replay of fresh_grant for the deleted rule_id is now rejected 403 on B!
    let r_revoked = http
        .post(format!("http://{addr_b}/infra/v1/compute/exec"))
        .json(&json!({
            "infra_id": "local-pc",
            "command": "echo revoked",
            "access_tier": "isolated_build",
            "isolation": "auto",
            "requester_entity_id": "ore-2-44ddd920",
            "delegated_grant": fresh_grant,
            "wait": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_revoked.status(), StatusCode::FORBIDDEN);

    // And A itself refuses new runs for that session
    let err_after_revoke = metrodeck_server::compute::start_compute_job(
        &state_a,
        ComputeExecRequest {
            infra_id: target_infra_id.into(),
            command: "echo after-revoke".into(),
            access_tier: ComputeAccessTier::IsolatedBuild,
            isolation: ComputeIsolationMode::Auto,
            sync_workspace: ComputeWorkspaceSyncMode::None,
            workdir: None,
            container_image: None,
            timeout_secs: Some(15),
            env: BTreeMap::new(),
            fetch_artifacts: vec![],
            project_id: Some("ore-de252e01".into()),
            requester_entity_id: Some("ore-2-44ddd920".into()),
            workspace_patch: None,
            wait: true,
            max_cpus: None,
            max_memory_mb: None,
            max_disk_mb: None,
            cache_volume: None,
            delegated_grant: None,
        },
        false,
    )
    .await
    .expect_err("revoked rule on A must stop further jobs");
    assert_eq!(err_after_revoke.0, StatusCode::FORBIDDEN);

    // 7. Invalid cache_volume names are rejected with 400
    assert!(metrodeck_server::compute::validate_cache_volume_name("../escape").is_err());
    assert!(metrodeck_server::compute::validate_cache_volume_name("-flag").is_err());
    assert!(metrodeck_server::compute::validate_cache_volume_name("ore-cargo-cache.v1").is_ok());

    srv_b.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}
