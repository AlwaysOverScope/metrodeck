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
            priority: metrodeck_protocol::ComputeJobPriority::Normal,
            cache_volume: None,
            sync_dry_run: false,
            sync_commit: None,
            sync_archive_path: None,
            workspace_archive_b64: None,
            delegated_grant: None,
            cleanup_image: false,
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
            priority: metrodeck_protocol::ComputeJobPriority::Normal,
            cache_volume: None,
            sync_dry_run: false,
            sync_commit: None,
            sync_archive_path: None,
            workspace_archive_b64: None,
            delegated_grant: None,
            cleanup_image: false,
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
            priority: metrodeck_protocol::ComputeJobPriority::Normal,
            cache_volume: None,
            sync_dry_run: false,
            sync_commit: None,
            sync_archive_path: None,
            workspace_archive_b64: None,
            delegated_grant: None,
            cleanup_image: false,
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
            priority: metrodeck_protocol::ComputeJobPriority::Normal,
            cache_volume: None,
            sync_dry_run: false,
            sync_commit: None,
            sync_archive_path: None,
            workspace_archive_b64: None,
            delegated_grant: None,
            cleanup_image: false,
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
            priority: metrodeck_protocol::ComputeJobPriority::Normal,
            cache_volume: None,
            sync_dry_run: false,
            sync_commit: None,
            sync_archive_path: None,
            workspace_archive_b64: None,
            delegated_grant: None,
            cleanup_image: false,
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
            priority: metrodeck_protocol::ComputeJobPriority::Normal,
            cache_volume: None,
            sync_dry_run: false,
            sync_commit: None,
            sync_archive_path: None,
            workspace_archive_b64: None,
            delegated_grant: None,
            cleanup_image: false,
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

    // Enable local hosting on Machine B (target host, e.g. WORKSTATION-B / MacBook)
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
    let (st_en, en_body) = json_request(
        &app_b,
        Method::POST,
        "/api/v1/local-infra",
        Some(json!({
            "enabled": true,
            "auth_mode": "pairing_token"
        })),
    )
    .await;
    assert_eq!(st_en, StatusCode::OK, "enable local-infra failed: {en_body}");
    let pairing_token = en_body["pairing_token"]
        .as_str()
        .expect("pairing_token returned when enabling pairing_token auth_mode")
        .to_string();

    // Read Machine B's own hostname via /infra/v1/compute/capabilities
    let caps_resp = app_b
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/infra/v1/compute/capabilities")
                .header("authorization", format!("Bearer {pairing_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(caps_resp.status(), StatusCode::OK);
    let caps_bytes = axum::body::to_bytes(caps_resp.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    let caps_body: Value = serde_json::from_slice(&caps_bytes).unwrap();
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

    // Register the requesting agent session locally on Machine A (just like test-agent-delegated-1 on Homelab)
    let now = Utc::now();
    state_a
        .store
        .upsert_agent_session(metrodeck_protocol::AgentSessionSpec {
            entity_id: "test-agent-delegated-1".into(),
            name: "test-agent".into(),
            runtime: metrodeck_protocol::AgentRuntime::Claude,
            transport: Default::default(),
            role: "worker".into(),
            host_id: "local-pc".into(),
            infra_id: None,
            environment_id: None,
            sandbox_id: "local".into(),
            lockai_session_id: None,
            conversation_id: None,
            project_id: Some("test-proj-delegated-1".into()),
            integration_id: None,
            mcp_ids: vec![],
            clawtree_session: None,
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
    let target_infra_id = "host-test-remote-b";
    state_a
        .store
        .upsert_managed_infra(ManagedInfraSpec {
            id: target_infra_id.into(),
            name: host_b_name.clone(),
            mode: ManagedInfraMode::HostNode,
            endpoint: format!("http://{addr_b}"),
            endpoints: vec![],
            connectivity: InfraConnectivityMode::Tailscale,
            auth_mode: InfraAuthMode::PairingToken,
            oidc: None,
            allocation_mode: SessionAllocationMode::SharedHost,
            drivers: vec!["local".into()],
            has_credentials: true,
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
    metrodeck_server::infra_registry::save_infra_token(&state_a, target_infra_id, &pairing_token)
        .expect("save pairing token for Machine B on Machine A");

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
            project_id: Some("test-proj-delegated-1".into()),
            requester_entity_id: Some("test-agent-delegated-1".into()),
            workspace_patch: None,
            wait: true,
            max_cpus: None,
            max_memory_mb: None,
            max_disk_mb: None,
            priority: metrodeck_protocol::ComputeJobPriority::Normal,
            cache_volume: None,
            sync_dry_run: false,
            sync_commit: None,
            sync_archive_path: None,
            workspace_archive_b64: None,
            delegated_grant: None,
            cleanup_image: false,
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
        .bearer_auth(&pairing_token)
        .json(&json!({
            "infra_id": "local-pc",
            "command": "echo no-grant",
            "access_tier": "isolated_build",
            "isolation": "auto",
            "requester_entity_id": "test-agent-delegated-1",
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
        "/mcp?agent_id=test-agent-delegated-1&project_id=test-proj-delegated-1",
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
            project_id: Some("test-proj-delegated-1".into()),
            requester_entity_id: Some("test-agent-delegated-1".into()),
            workspace_patch: None,
            wait: true,
            max_cpus: Some(1.0),
            max_memory_mb: Some(1024),
            max_disk_mb: Some(512),
            priority: metrodeck_protocol::ComputeJobPriority::Low,
            cache_volume: Some("ore-build-cache".into()),
            sync_dry_run: false,
            sync_commit: None,
            sync_archive_path: None,
            workspace_archive_b64: None,
            delegated_grant: None,
            cleanup_image: false,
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
            project_id: Some("test-proj-delegated-1".into()),
            requester_entity_id: Some("test-agent-delegated-1".into()),
            workspace_patch: None,
            wait: true,
            max_cpus: None,
            max_memory_mb: None,
            max_disk_mb: None,
            priority: metrodeck_protocol::ComputeJobPriority::Normal,
            cache_volume: Some("ore-build-cache".into()),
            sync_dry_run: false,
            sync_commit: None,
            sync_archive_path: None,
            workspace_archive_b64: None,
            delegated_grant: None,
            cleanup_image: false,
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
    // Documented defaults applied when limits omitted (16 GiB RAM, 64 GiB disk)
    assert_eq!(job2.effective_memory_mb, Some(16384));
    assert_eq!(job2.effective_disk_mb, Some(65536));

    // 2c. Background (`wait: false`) remote job returns immediately and transitions to Succeeded
    //     with real stdout/exit_code instead of getting stuck at Queued forever.
    let async_job = metrodeck_server::compute::start_compute_job(
        &state_a,
        ComputeExecRequest {
            infra_id: target_infra_id.into(),
            command: "echo async-remote-ok".into(),
            access_tier: ComputeAccessTier::IsolatedBuild,
            isolation: ComputeIsolationMode::Auto,
            sync_workspace: ComputeWorkspaceSyncMode::None,
            workdir: None,
            container_image: None,
            timeout_secs: Some(15),
            env: BTreeMap::new(),
            fetch_artifacts: vec![],
            project_id: Some("test-proj-delegated-1".into()),
            requester_entity_id: Some("test-agent-delegated-1".into()),
            wait: false,
            workspace_patch: None,
            max_cpus: None,
            max_memory_mb: None,
            max_disk_mb: None,
            priority: metrodeck_protocol::ComputeJobPriority::Normal,
            cache_volume: None,
            sync_dry_run: false,
            sync_commit: None,
            sync_archive_path: None,
            workspace_archive_b64: None,
            delegated_grant: None,
            cleanup_image: false,
        },
        false,
    )
    .await
    .expect("async wait=false remote job should be accepted");
    let mut final_async = None;
    for _ in 0..80 {
        if let Some(j) = state_a.compute.get_job(&async_job.job_id) {
            if j.status == ComputeJobStatus::Succeeded || j.status == ComputeJobStatus::Failed {
                final_async = Some(j);
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let final_async = final_async.expect("async wait=false remote job must reach terminal state");
    assert_eq!(final_async.status, ComputeJobStatus::Succeeded);
    assert_eq!(final_async.exit_code, Some(0));
    assert!(
        final_async.stdout_tail.contains("async-remote-ok"),
        "async remote job must capture stdout: {:?}",
        final_async.stdout_tail
    );
    assert!(
        final_async.host_version.is_some(),
        "remote job result must report target host_version"
    );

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
            project_id: Some("test-proj-delegated-1".into()),
            requester_entity_id: Some("different-session-999".into()),
            workspace_patch: None,
            wait: true,
            max_cpus: None,
            max_memory_mb: None,
            max_disk_mb: None,
            priority: metrodeck_protocol::ComputeJobPriority::Normal,
            cache_volume: None,
            sync_dry_run: false,
            sync_commit: None,
            sync_archive_path: None,
            workspace_archive_b64: None,
            delegated_grant: None,
            cleanup_image: false,
        },
        false,
    )
    .await
    .expect_err("another session must be refused");
    assert_eq!(err_other_session.0, StatusCode::FORBIDDEN);

    // 4. Direct verification checks against B for all tamper/replay/scope attacks
    let make_bound_req = |cmd: &str| ComputeExecRequest {
        infra_id: "local-pc".into(),
        command: cmd.into(),
        access_tier: ComputeAccessTier::IsolatedBuild,
        isolation: ComputeIsolationMode::Auto,
        sync_workspace: ComputeWorkspaceSyncMode::None,
        workdir: None,
        container_image: None,
        timeout_secs: None,
        env: BTreeMap::new(),
        fetch_artifacts: vec![],
        project_id: None,
        requester_entity_id: Some("test-agent-delegated-1".into()),
        workspace_patch: None,
        wait: true,
        max_cpus: None,
        max_memory_mb: None,
        max_disk_mb: None,
        priority: metrodeck_protocol::ComputeJobPriority::Normal,
        cache_volume: None,
        sync_dry_run: false,
        sync_commit: None,
        sync_archive_path: None,
        workspace_archive_b64: None,
        delegated_grant: None,
        cleanup_image: false,
    };
    let make_valid_grant = |cmd: &str| {
        let req_for_bind = make_bound_req(cmd);
        let binding =
            metrodeck_server::compute::compute_exec_request_binding_sha256(&req_for_bind, None);
        let mut g = ComputeDelegatedGrant {
            rule_id: approved_rule_id.clone(),
            approval_id: Some(approval_id.to_string()),
            requester_entity_id: "test-agent-delegated-1".into(),
            project_id: Some("test-proj-delegated-1".into()),
            target_infra_id: target_infra_id.into(),
            target_host: host_b_name.clone(),
            access_tier: ComputeAccessTier::IsolatedBuild,
            capability: format!("compute.exec.isolated.{target_infra_id}"),
            approved_isolation: None,
            issued_at: Utc::now(),
            expires_at: Utc::now() + chrono::Duration::seconds(3600),
            jti: None,
            proof_expires_at: None,
            request_binding_sha256: Some(binding),
            signature: String::new(),
        };
        metrodeck_server::compute::sign_delegated_compute_grant(&mut g, Some(&pairing_token))
            .unwrap();
        g
    };
    let valid_grant = make_valid_grant("echo base");

    // 4a. Expired proof -> 403
    let mut expired_grant = make_valid_grant("echo exp");
    expired_grant.expires_at = Utc::now() - chrono::Duration::seconds(10);
    expired_grant.proof_expires_at = None;
    metrodeck_server::compute::sign_delegated_compute_grant(
        &mut expired_grant,
        Some(&pairing_token),
    )
    .unwrap();
    let r_exp = http
        .post(format!("http://{addr_b}/infra/v1/compute/exec"))
        .bearer_auth(&pairing_token)
        .json(&json!({
            "infra_id": "local-pc",
            "command": "echo exp",
            "access_tier": "isolated_build",
            "isolation": "auto",
            "requester_entity_id": "test-agent-delegated-1",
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
        .bearer_auth(&pairing_token)
        .json(&json!({
            "infra_id": "local-pc",
            "command": "echo base",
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
    let mut wrong_host_grant = make_valid_grant("echo wrong-host");
    wrong_host_grant.target_infra_id = "host-alices-mbp-01a267f3".into();
    wrong_host_grant.target_host = "Alices-MBP-Other".into();
    wrong_host_grant.capability = "compute.exec.isolated.host-alices-mbp-01a267f3".into();
    metrodeck_server::compute::sign_delegated_compute_grant(
        &mut wrong_host_grant,
        Some(&pairing_token),
    )
    .unwrap();
    let r_host = http
        .post(format!("http://{addr_b}/infra/v1/compute/exec"))
        .bearer_auth(&pairing_token)
        .json(&json!({
            "infra_id": "local-pc",
            "command": "echo wrong-host",
            "access_tier": "isolated_build",
            "isolation": "auto",
            "requester_entity_id": "test-agent-delegated-1",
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
        .bearer_auth(&pairing_token)
        .json(&json!({
            "infra_id": "local-pc",
            "command": "echo base",
            "access_tier": "direct_ssh",
            "isolation": "direct_ssh",
            "requester_entity_id": "test-agent-delegated-1",
            "delegated_grant": valid_grant,
            "wait": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_tier.status(), StatusCode::FORBIDDEN);

    // 4e. Altered/tampered proof (mutated expiry after signing) -> 403
    let mut tampered_grant = make_valid_grant("echo tampered");
    tampered_grant.expires_at = Utc::now() + chrono::Duration::seconds(7200);
    let r_tamp = http
        .post(format!("http://{addr_b}/infra/v1/compute/exec"))
        .bearer_auth(&pairing_token)
        .json(&json!({
            "infra_id": "local-pc",
            "command": "echo tampered",
            "access_tier": "isolated_build",
            "isolation": "auto",
            "requester_entity_id": "test-agent-delegated-1",
            "delegated_grant": tampered_grant,
            "wait": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_tamp.status(), StatusCode::FORBIDDEN);

    // 4f. Captured valid proof mutated to run a different command -> 403 (CMP-R8-C2 request binding)
    let r_mut_cmd = http
        .post(format!("http://{addr_b}/infra/v1/compute/exec"))
        .bearer_auth(&pairing_token)
        .json(&json!({
            "infra_id": "local-pc",
            "command": "echo MUTATED-EVIL-COMMAND",
            "access_tier": "isolated_build",
            "isolation": "auto",
            "requester_entity_id": "test-agent-delegated-1",
            "delegated_grant": valid_grant,
            "wait": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_mut_cmd.status(), StatusCode::FORBIDDEN);

    // 4g. Valid proof succeeds once, then replaying the exact same JTI is rejected 403!
    let replayable_grant = make_valid_grant("echo replay-once");
    let r_once = http
        .post(format!("http://{addr_b}/infra/v1/compute/exec"))
        .bearer_auth(&pairing_token)
        .json(&json!({
            "infra_id": "local-pc",
            "command": "echo replay-once",
            "access_tier": "isolated_build",
            "isolation": "auto",
            "requester_entity_id": "test-agent-delegated-1",
            "delegated_grant": replayable_grant,
            "wait": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_once.status(), StatusCode::OK);
    let r_replay = http
        .post(format!("http://{addr_b}/infra/v1/compute/exec"))
        .bearer_auth(&pairing_token)
        .json(&json!({
            "infra_id": "local-pc",
            "command": "echo replay-once",
            "access_tier": "isolated_build",
            "isolation": "auto",
            "requester_entity_id": "test-agent-delegated-1",
            "delegated_grant": replayable_grant,
            "wait": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_replay.status(), StatusCode::FORBIDDEN);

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
        .bearer_auth(&pairing_token)
        .json(&json!({
            "infra_id": "local-pc",
            "command": "echo base",
            "access_tier": "isolated_build",
            "isolation": "auto",
            "requester_entity_id": "test-agent-delegated-1",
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
        .bearer_auth(&pairing_token)
        .json(&json!({
            "infra_id": "local-pc",
            "command": "echo base",
            "access_tier": "isolated_build",
            "isolation": "auto",
            "requester_entity_id": "test-agent-delegated-1",
            "delegated_grant": valid_grant,
            "wait": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_post_ks.status(), StatusCode::FORBIDDEN);

    // 6. Revoking permission rule on A stops further jobs on A AND revokes fresh proof on B!
    let mut fresh_grant = make_valid_grant("echo revoked");
    fresh_grant.issued_at = Utc::now() + chrono::Duration::seconds(1);
    fresh_grant.proof_expires_at = None;
    metrodeck_server::compute::sign_delegated_compute_grant(
        &mut fresh_grant,
        Some(&pairing_token),
    )
    .unwrap();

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
        .bearer_auth(&pairing_token)
        .json(&json!({
            "infra_id": "local-pc",
            "command": "echo revoked",
            "access_tier": "isolated_build",
            "isolation": "auto",
            "requester_entity_id": "test-agent-delegated-1",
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
            project_id: Some("test-proj-delegated-1".into()),
            requester_entity_id: Some("test-agent-delegated-1".into()),
            workspace_patch: None,
            wait: true,
            max_cpus: None,
            max_memory_mb: None,
            max_disk_mb: None,
            priority: metrodeck_protocol::ComputeJobPriority::Normal,
            cache_volume: None,
            sync_dry_run: false,
            sync_commit: None,
            sync_archive_path: None,
            workspace_archive_b64: None,
            delegated_grant: None,
            cleanup_image: false,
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

#[tokio::test]
async fn issue_1_container_cli_installed_without_running_engine_does_not_lock_out_host() {
    let tmp = std::env::temp_dir().join(format!("mdt-issue1-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let state = AppState::new(
        AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        },
        Store::open_in_memory().unwrap(),
    );
    let app = build_router(state.clone());

    // Approve isolated_build on local-pc for session `test-agent`
    let now_s = Utc::now();
    state
        .store
        .upsert_agent_session(metrodeck_protocol::AgentSessionSpec {
            entity_id: "test-agent".into(),
            name: "test-agent".into(),
            runtime: metrodeck_protocol::AgentRuntime::Claude,
            transport: Default::default(),
            role: "worker".into(),
            host_id: "local-default".into(),
            infra_id: None,
            environment_id: None,
            sandbox_id: "sbx-test-agent".into(),
            lockai_session_id: None,
            conversation_id: None,
            project_id: None,
            integration_id: None,
            mcp_ids: vec![],
            clawtree_session: Some("test-agent".into()),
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
            status: metrodeck_protocol::EntityStatus::Idle,
            created_at: Some(now_s),
            updated_at: now_s,
        })
        .unwrap();
    state
        .store
        .upsert_permission_rule(PermissionRule {
            id: "rule_local_iso".into(),
            subject: "entity:test-agent".into(),
            capability: "compute.exec.isolated.local-pc".into(),
            effect: PolicyEffect::Allow,
            expires_at: None,
            reason: "test".into(),
        })
        .unwrap();

    // Case A: docker CLI is installed (e.g. Homebrew colima/docker), but NO engine is running.
    // `docker_available == false`, `container_cli_installed == true`, `container_engine_running == false`.
    let stopped_caps = metrodeck_protocol::ComputeCapabilities {
        arch: std::env::consts::ARCH.into(),
        os: std::env::consts::OS.into(),
        hostname: "Alices-MBP".into(),
        cpu_cores: 12,
        toolchains: vec!["rust".into(), "docker".into()],
        gpu_name: None,
        gpu_vram_mb: None,
        docker_available: false,
        container_cli_installed: true,
        container_engine_running: false,
        container_runtime: None,
        container_docker_host: None,
        container_engine_note: Some("docker CLI is installed, but no container engine is running".into()),
        bwrap_available: false,
        seatbelt_available: false,
        proxmox_available: false,
        lockai_available: false,
        probed_at: Utc::now(),
    };
    // Put stopped_caps into remote cache for a simulated MacBook station too, and verify both
    // local-pc (via MCP) and remote host behavior!
    seed_remote_station(&state, "host-mbp-01", "Alices-MBP", false);
    state
        .store
        .upsert_permission_rule(PermissionRule {
            id: "rule_mbp_iso".into(),
            subject: "entity:test-agent".into(),
            capability: "compute.exec.isolated.host-mbp-01".into(),
            effect: PolicyEffect::Allow,
            expires_at: None,
            reason: "test".into(),
        })
        .unwrap();

    // Simulate MacBook's live `/infra/v1/compute/capabilities` reporting engine NOT running
    let caps_router = axum::Router::new()
        .route("/health", axum::routing::get(|| async { axum::Json(json!({ "ok": true })) }))
        .route(
            "/infra/v1/compute/capabilities",
            axum::routing::get({
                let c = stopped_caps.clone();
                move || {
                    let c = c.clone();
                    async move { axum::Json(json!({ "ok": true, "capabilities": c })) }
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, caps_router).await;
    });
    let mut mac_updated = state.store.get_managed_infra("host-mbp-01").unwrap();
    mac_updated.endpoint = format!("http://{addr}");
    state.store.upsert_managed_infra(mac_updated).unwrap();

    // Fetch catalog to populate live remote capabilities cache for host-mbp-01
    let catalog = metrodeck_server::compute::build_compute_catalog(
        &state,
        &metrodeck_server::compute::CatalogQueryOptions {
            operator_mode: true,
            include_paused: true,
            ..Default::default()
        },
    )
    .await;
    let mbp_entry = catalog
        .entries
        .iter()
        .find(|e| e.infra_id == "host-mbp-01")
        .expect("MacBook entry in catalog");
    assert!(
        !mbp_entry
            .supported_isolations
            .contains(&ComputeIsolationMode::Container),
        "stopped container engine must not advertise Container as active"
    );
    assert!(
        mbp_entry
            .supported_isolations
            .contains(&ComputeIsolationMode::SandboxDir)
    );
    assert!(
        !metrodeck_server::compute::host_has_running_container_engine(&state, "host-mbp-01"),
        "host with CLI installed and stopped engine must NOT be treated as container-enforced"
    );

    // Explicit `sandbox_dir` MUST NOT be rejected 403 on host-mbp-01 when engine is stopped!
    let job_sbx = metrodeck_server::compute::start_compute_job(
        &state,
        ComputeExecRequest {
            infra_id: "host-mbp-01".into(),
            command: "echo ok".into(),
            access_tier: ComputeAccessTier::IsolatedBuild,
            isolation: ComputeIsolationMode::SandboxDir,
            sync_workspace: ComputeWorkspaceSyncMode::None,
            workdir: None,
            container_image: None,
            timeout_secs: Some(15),
            env: BTreeMap::new(),
            fetch_artifacts: vec![],
            project_id: None,
            requester_entity_id: Some("test-agent".into()),
            workspace_patch: None,
            wait: false,
            max_cpus: None,
            max_memory_mb: None,
            max_disk_mb: None,
            priority: metrodeck_protocol::ComputeJobPriority::Normal,
            cache_volume: None,
            sync_dry_run: false,
            sync_commit: None,
            sync_archive_path: None,
            workspace_archive_b64: None,
            delegated_grant: None,
            cleanup_image: false,
        },
        false,
    )
    .await
    .expect("sandbox_dir must be permitted when no container engine is running");
    assert_eq!(job_sbx.isolation_used, ComputeIsolationMode::SandboxDir);

    // Now simulate an active container-enabled host (`host-running-docker`) where engine IS running
    seed_remote_station(&state, "host-running-docker", "Running Docker Host", false);
    let mut running_spec = state.store.get_managed_infra("host-running-docker").unwrap();
    running_spec.endpoint = format!("http://{addr}");
    state.store.upsert_managed_infra(running_spec).unwrap();
    state
        .store
        .upsert_permission_rule(PermissionRule {
            id: "rule_run_iso".into(),
            subject: "entity:test-agent".into(),
            capability: "compute.exec.isolated.host-running-docker".into(),
            effect: PolicyEffect::Allow,
            expires_at: None,
            reason: "test".into(),
        })
        .unwrap();

    // Silent downgrade to sandbox_dir is STILL forbidden (403)
    let err_silent = metrodeck_server::compute::start_compute_job(
        &state,
        ComputeExecRequest {
            infra_id: "host-running-docker".into(),
            command: "echo no".into(),
            access_tier: ComputeAccessTier::IsolatedBuild,
            isolation: ComputeIsolationMode::SandboxDir,
            sync_workspace: ComputeWorkspaceSyncMode::None,
            workdir: None,
            container_image: None,
            timeout_secs: Some(15),
            env: BTreeMap::new(),
            fetch_artifacts: vec![],
            project_id: None,
            requester_entity_id: Some("test-agent".into()),
            workspace_patch: None,
            wait: false,
            max_cpus: None,
            max_memory_mb: None,
            max_disk_mb: None,
            priority: metrodeck_protocol::ComputeJobPriority::Normal,
            cache_volume: None,
            sync_dry_run: false,
            sync_commit: None,
            sync_archive_path: None,
            workspace_archive_b64: None,
            delegated_grant: None,
            cleanup_image: false,
        },
        false,
    )
    .await
    .expect_err("silent downgrade on running container host must stay forbidden");
    assert_eq!(err_silent.0, StatusCode::FORBIDDEN);

    // Explicit operator approval for `isolation: "sandbox_dir"` grants `compute.exec.sandbox_dir.<id>`
    let (_, req_sbx) = json_request(
        &app,
        Method::POST,
        "/mcp?agent_id=test-agent",
        Some(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "operator_fleet_request_access",
                "arguments": {
                    "access_tier": "isolated_build",
                    "infra_id": "host-running-docker",
                    "isolation": "sandbox_dir",
                    "reason": "Host setup task requiring sandbox_dir"
                }
            }
        })),
    )
    .await;
    let req_sbx_payload: Value =
        serde_json::from_str(req_sbx["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let sbx_apr_id = req_sbx_payload["approval_id"].as_str().unwrap();
    let (dec_st, _) = json_request(
        &app,
        Method::POST,
        &format!("/api/v1/approvals/{sbx_apr_id}/decide"),
        Some(json!({ "approve": true })),
    )
    .await;
    assert_eq!(dec_st, StatusCode::OK);
    assert!(metrodeck_server::compute::has_explicit_sandbox_dir_approval(
        &state,
        Some("test-agent"),
        None,
        "host-running-docker"
    ));

    // Now explicit sandbox_dir IS permitted!
    let job_approved_sbx = metrodeck_server::compute::start_compute_job(
        &state,
        ComputeExecRequest {
            infra_id: "host-running-docker".into(),
            command: "echo setup".into(),
            access_tier: ComputeAccessTier::IsolatedBuild,
            isolation: ComputeIsolationMode::SandboxDir,
            sync_workspace: ComputeWorkspaceSyncMode::None,
            workdir: None,
            container_image: None,
            timeout_secs: Some(15),
            env: BTreeMap::new(),
            fetch_artifacts: vec![],
            project_id: None,
            requester_entity_id: Some("test-agent".into()),
            workspace_patch: None,
            wait: false,
            max_cpus: None,
            max_memory_mb: None,
            max_disk_mb: None,
            priority: metrodeck_protocol::ComputeJobPriority::Normal,
            cache_volume: None,
            sync_dry_run: false,
            sync_commit: None,
            sync_archive_path: None,
            workspace_archive_b64: None,
            delegated_grant: None,
            cleanup_image: false,
        },
        false,
    )
    .await
    .expect("explicitly approved sandbox_dir must succeed");
    assert_eq!(job_approved_sbx.isolation_used, ComputeIsolationMode::SandboxDir);

    srv.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn issue_3_approval_requests_deduplicate_and_short_circuit_when_already_authorized() {
    let state = AppState::new(AppConfig::default(), Store::open_in_memory().unwrap());
    seed_remote_station(&state, "host-workstation-b-01", "WORKSTATION-B", false);
    let app = build_router(state.clone());

    let mut ids = Vec::new();
    for i in 0..5 {
        let (_, res) = json_request(
            &app,
            Method::POST,
            "/mcp?agent_id=test-agent-delegated-1&project_id=ore-proj",
            Some(json!({
                "jsonrpc": "2.0",
                "id": i + 1,
                "method": "tools/call",
                "params": {
                    "name": "operator_fleet_request_access",
                    "arguments": {
                        "access_tier": "isolated_build",
                        "infra_id": "host-workstation-b-01",
                        "reason": "Run Rust build on WORKSTATION-B"
                    }
                }
            })),
        )
        .await;
        let payload: Value =
            serde_json::from_str(res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(payload["ok"], true);
        assert_eq!(payload["status"], "pending");
        if i > 0 {
            assert_eq!(payload["deduplicated"], true);
        }
        ids.push(payload["approval_id"].as_str().unwrap().to_string());
    }

    // All 5 calls returned the exact same approval_id and created ONLY 1 pending Inbox item!
    assert!(ids.iter().all(|id| id == &ids[0]));
    let pending = state.store.list_approvals(true).unwrap();
    assert_eq!(pending.len(), 1, "expected exactly 1 pending approval, got {}", pending.len());

    // Approve that 1 item
    let (dec_st, _) = json_request(
        &app,
        Method::POST,
        &format!("/api/v1/approvals/{}/decide", ids[0]),
        Some(json!({ "approve": true })),
    )
    .await;
    assert_eq!(dec_st, StatusCode::OK);

    // Calling operator_fleet_request_access again now short-circuits as already_authorized
    let (_, after_res) = json_request(
        &app,
        Method::POST,
        "/mcp?agent_id=test-agent-delegated-1&project_id=ore-proj",
        Some(json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "tools/call",
            "params": {
                "name": "operator_fleet_request_access",
                "arguments": {
                    "access_tier": "isolated_build",
                    "infra_id": "host-workstation-b-01",
                    "reason": "Retry after approval"
                }
            }
        })),
    )
    .await;
    let after_payload: Value =
        serde_json::from_str(after_res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(after_payload["ok"], true);
    assert_eq!(after_payload["already_authorized"], true);
    assert_eq!(after_payload["status"], "approved");
    assert!(
        state.store.list_approvals(true).unwrap().is_empty(),
        "already-authorized retry must NOT create a new pending Inbox prompt"
    );

    // Generic request_access also deduplicates identical pending items
    for i in 0..3 {
        let (_, r) = json_request(
            &app,
            Method::POST,
            "/mcp?agent_id=test-agent-delegated-1&project_id=ore-proj",
            Some(json!({
                "jsonrpc": "2.0",
                "id": 200 + i,
                "method": "tools/call",
                "params": {
                    "name": "request_access",
                    "arguments": {
                        "resource_kind": "tool",
                        "target": "cargo",
                        "reason": "Need cargo"
                    }
                }
            })),
        )
        .await;
        let p: Value =
            serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(p["ok"], true);
        if i > 0 {
            assert_eq!(p["deduplicated"], true);
        }
    }
    assert_eq!(state.store.list_approvals(true).unwrap().len(), 1);
}

#[tokio::test]
async fn issue_4_5_6_limits_priority_isolation_details_and_workspace_sync_manifest() {
    let tmp = std::env::temp_dir().join(format!("mdt-issue456-{}", uuid::Uuid::now_v7().simple()));
    let repo_dir = tmp.join("repo");
    std::fs::create_dir_all(repo_dir.join("src")).unwrap();
    std::fs::create_dir_all(repo_dir.join("target")).unwrap();
    std::fs::write(repo_dir.join("src/main.rs"), "fn main() { println!(\"v1\"); }\n").unwrap();
    std::fs::write(repo_dir.join("target/junk.bin"), vec![0u8; 64]).unwrap();

    // Initialize git repo and commit `src/main.rs`
    let run_git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&repo_dir)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .expect("git must be installed");
        assert!(out.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
    };
    run_git(&["init"]);
    run_git(&["add", "src/main.rs"]);
    run_git(&["commit", "-m", "initial"]);
    // Create an untracked file after commit
    std::fs::write(repo_dir.join("untracked.txt"), "untracked-note\n").unwrap();

    let state = AppState::new(
        AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        },
        Store::open_in_memory().unwrap(),
    );
    let app = build_router(state.clone());
    let (proj_st, proj_body) = json_request(
        &app,
        Method::POST,
        "/api/v1/projects",
        Some(json!({
            "name": "Sync Test",
            "workspace_seed": repo_dir.to_string_lossy()
        })),
    )
    .await;
    assert_eq!(proj_st, StatusCode::OK, "create project failed: {proj_body}");
    let proj_id = proj_body["project"]["id"].as_str().unwrap().to_string();

    // Issue #4: 32-core host allows 16 cores, 16 GB RAM, 100 GB disk, low priority without local clamping
    let policy = ComputeHostPolicy::default(); // max_cpu_pct=75 -> 24 cores on 32-core host
    let big_req = ComputeExecRequest {
        infra_id: "host-workstation-b".into(),
        command: "cargo test".into(),
        access_tier: ComputeAccessTier::IsolatedBuild,
        isolation: ComputeIsolationMode::Auto,
        sync_workspace: ComputeWorkspaceSyncMode::None,
        workdir: None,
        container_image: None,
        timeout_secs: Some(60),
        env: BTreeMap::new(),
        fetch_artifacts: vec![],
        project_id: Some(proj_id.clone()),
        requester_entity_id: None,
        workspace_patch: None,
        wait: true,
        max_cpus: Some(16.0),
        max_memory_mb: Some(16384),
        max_disk_mb: Some(102400),
        priority: metrodeck_protocol::ComputeJobPriority::Low,
        cache_volume: None,
        sync_dry_run: false,
        sync_commit: None,
        sync_archive_path: None,
        workspace_archive_b64: None,
        delegated_grant: None,
        cleanup_image: false,
    };
    let (cpus, mem, disk) =
        metrodeck_server::compute::validate_job_resource_limits(&big_req, &policy, Some(32.0))
            .unwrap();
    assert_eq!(cpus, 16.0);
    assert_eq!(mem, 16384);
    assert_eq!(disk, 102400);

    // Issue #6a: sync_dry_run with sync_workspace="archive" returns manifest without running
    let dry_archive_req = ComputeExecRequest {
        sync_workspace: ComputeWorkspaceSyncMode::Archive,
        sync_dry_run: true,
        ..big_req.clone()
    };
    let manifest_arch =
        metrodeck_server::compute::preview_workspace_sync(&state, &dry_archive_req)
            .await
            .unwrap();
    assert_eq!(manifest_arch.mode, "archive");
    assert!(manifest_arch.dry_run);
    assert!(!manifest_arch.includes_git_dir);
    assert!(manifest_arch.includes_untracked);
    assert!(manifest_arch.files.contains(&"src/main.rs".to_string()));
    assert!(manifest_arch.files.contains(&"untracked.txt".to_string()));
    assert!(
        !manifest_arch.files.iter().any(|f| f.starts_with("target/") || f.starts_with(".git/")),
        "archive must exclude target/ and .git/: {:?}",
        manifest_arch.files
    );

    // Issue #6b: sync_commit="HEAD" runs on local-pc sandbox_dir, unpacks ONLY committed files,
    // and Issue #4/#5: returns honest limits_enforcement + isolation_details!
    let commit_job = metrodeck_server::compute::start_compute_job(
        &state,
        ComputeExecRequest {
            infra_id: "local-pc".into(),
            command: "cat src/main.rs && test ! -e untracked.txt && echo PRIO=$METRODECK_JOB_PRIORITY".into(),
            access_tier: ComputeAccessTier::IsolatedBuild,
            isolation: ComputeIsolationMode::SandboxDir,
            sync_workspace: ComputeWorkspaceSyncMode::None,
            workdir: None,
            container_image: None,
            timeout_secs: Some(30),
            env: BTreeMap::new(),
            fetch_artifacts: vec![],
            project_id: Some(proj_id.clone()),
            requester_entity_id: None,
            workspace_patch: None,
            wait: true,
            max_cpus: Some(2.0),
            max_memory_mb: Some(2048),
            max_disk_mb: Some(512),
            priority: metrodeck_protocol::ComputeJobPriority::Low,
            cache_volume: None,
            sync_dry_run: false,
            sync_commit: Some("HEAD".into()),
            sync_archive_path: None,
            workspace_archive_b64: None,
            delegated_grant: None,
            cleanup_image: false,
        },
        true,
    )
    .await
    .unwrap();
    assert_eq!(
        commit_job.status,
        ComputeJobStatus::Succeeded,
        "commit sync job failed: err={:?} stdout={:?} stderr={:?}",
        commit_job.error,
        commit_job.stdout_tail,
        commit_job.stderr_tail
    );
    assert!(commit_job.stdout_tail.contains("println!(\"v1\")"));
    assert!(commit_job.stdout_tail.contains("PRIO=low"));
    assert_eq!(commit_job.priority, metrodeck_protocol::ComputeJobPriority::Low);

    let sm = commit_job.sync_manifest.expect("sync_manifest must be returned");
    assert_eq!(sm.mode, "git_commit");
    assert!(!sm.includes_untracked);
    assert!(!sm.includes_git_dir);
    assert!(sm.git_commit.is_some());
    assert_eq!(sm.files, vec!["src/main.rs".to_string()]);

    let le = commit_job
        .limits_enforcement
        .expect("limits_enforcement must be returned");
    #[cfg(unix)]
    {
        assert_eq!(le.enforced_by, "process_group_watchdog_and_rlimit");
        assert_eq!(le.cpu, "enforced");
        assert_eq!(le.memory, "enforced");
        assert_eq!(le.disk, "enforced");
    }
    #[cfg(not(unix))]
    assert_eq!(le.memory, "advisory_only");
    assert_eq!(le.priority, "enforced");

    let iso = commit_job
        .isolation_details
        .expect("isolation_details must be returned");
    assert!(iso.mechanism.starts_with("sandbox_dir"));
    assert!(!iso.enforces.is_empty());
    assert!(!iso.does_not_isolate.is_empty());

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn issue_7_mcp_token_revocation_and_key_rotation() {
    let tmp = std::env::temp_dir().join(format!("mdt-issue7-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let state = AppState::new(
        AppConfig {
            credentials_dir: tmp.join("creds"),
            workspaces_dir: tmp.join("ws"),
            db_path: tmp.join("test.db"),
            ..AppConfig::default()
        },
        Store::open_in_memory().unwrap(),
    );
    let app = build_router(state.clone());
    let now = chrono::Utc::now();
    for (aid, name) in [("test-agent-delegated-1", "test-agent"), ("test-agent-other-999", "test-agent-other")] {
        state
            .store
            .upsert_agent_session(metrodeck_protocol::AgentSessionSpec {
                entity_id: aid.into(),
                name: name.into(),
                runtime: metrodeck_protocol::AgentRuntime::Claude,
                transport: metrodeck_protocol::AgentTransport::Tmux,
                role: "worker".into(),
                host_id: "local".into(),
                infra_id: None,
                environment_id: None,
                sandbox_id: format!("sbx_{aid}"),
                lockai_session_id: None,
                conversation_id: None,
                project_id: Some("ore-proj".into()),
                integration_id: None,
                mcp_ids: vec![],
                clawtree_session: Some(aid.into()),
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
    }

    let tok_ore2 = metrodeck_server::mcp::sign_mcp_session_token(
        &state,
        Some("test-agent-delegated-1"),
        Some("ore-proj"),
        Some("test-agent"),
        "worker",
    );
    let tok_ore7 = metrodeck_server::mcp::sign_mcp_session_token(
        &state,
        Some("test-agent-other-999"),
        Some("ore-proj"),
        Some("test-agent-other"),
        "worker",
    );
    assert!(metrodeck_server::mcp::verify_mcp_session_token(&state, &tok_ore2).is_ok());
    assert!(metrodeck_server::mcp::verify_mcp_session_token(&state, &tok_ore7).is_ok());

    // 1. Revoke ONLY test-agent's exposed token -> test-agent rejected, test-agent-other still valid
    let (st, body) = json_request(
        &app,
        Method::POST,
        "/api/v1/mcp/tokens/revoke",
        Some(json!({ "token": tok_ore2, "reason": "exposed in transcript" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["token_revoked"], true);
    assert!(metrodeck_server::mcp::verify_mcp_session_token(&state, &tok_ore2).is_err());
    assert!(metrodeck_server::mcp::verify_mcp_session_token(&state, &tok_ore7).is_ok());

    // 2. Rotate signing key -> ALL previous tokens (including test-agent-other) immediately invalidated;
    // newly minted tokens verify cleanly!
    let (st_rot, rot_body) = json_request(
        &app,
        Method::POST,
        "/api/v1/mcp/tokens/revoke",
        Some(json!({ "rotate_signing_key": true, "reason": "key rotation" })),
    )
    .await;
    assert_eq!(st_rot, StatusCode::OK);
    assert_eq!(rot_body["signing_key_rotated"], true);
    assert!(metrodeck_server::mcp::verify_mcp_session_token(&state, &tok_ore7).is_err());

    let fresh_tok = metrodeck_server::mcp::sign_mcp_session_token(
        &state,
        Some("test-agent-other-999"),
        Some("ore-proj"),
        Some("test-agent-other"),
        "worker",
    );
    assert!(metrodeck_server::mcp::verify_mcp_session_token(&state, &fresh_tok).is_ok());

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn issue_8_inflight_queue_survives_restart_and_dead_target_fails_loudly() {
    let store = Store::open_in_memory().unwrap();
    let state = AppState::new(
        AppConfig {
            enable_local_agent_exec: false,
            ..AppConfig::default()
        },
        store,
    );

    let now = Utc::now();
    let make_agent = |id: &str, name: &str, status: metrodeck_protocol::EntityStatus| {
        metrodeck_protocol::AgentSessionSpec {
            entity_id: id.into(),
            name: name.into(),
            runtime: metrodeck_protocol::AgentRuntime::Claude,
            transport: Default::default(),
            role: "worker".into(),
            host_id: "local-default".into(),
            infra_id: None,
            environment_id: None,
            sandbox_id: format!("sbx-{id}"),
            lockai_session_id: None,
            conversation_id: None,
            project_id: Some("proj-msg".into()),
            integration_id: None,
            mcp_ids: vec![],
            clawtree_session: Some(id.into()),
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
            status,
            created_at: Some(now),
            updated_at: now,
        }
    };
    state
        .store
        .upsert_agent_session(make_agent(
            "test-agent-other-sender",
            "test-agent-other",
            metrodeck_protocol::EntityStatus::Idle,
        ))
        .unwrap();
    state
        .store
        .upsert_agent_session(make_agent(
            "test-agent-stopped",
            "test-agent",
            metrodeck_protocol::EntityStatus::Stopped,
        ))
        .unwrap();

    // 1. Sending to a stopped session fails loudly instead of silently returning ok: true!
    let err = metrodeck_server::orchestrator::orchestrator_send_to_session(
        &state,
        "proj-msg",
        metrodeck_server::orchestrator::OrchestratorSendRequest {
            target: "test-agent-stopped".into(),
            prompt: "[From test-agent-other (worker, id=test-agent-other-sender)]: hello".into(),
            from_orchestrator_id: Some("test-agent-other-sender".into()),
            note_path: None,
            allow_orchestrator_target: true,
            mode: Default::default(),
        },
    )
    .await
    .expect_err("sending to a stopped session must fail loudly");
    assert!(err.contains("stopped"));

    // 2. Durable in-flight prompt survives simulated daemon restart via SQLite rehydration
    let msg = "[From test-agent-other (worker, id=test-agent-other-sender)]: don't lose this across restart";
    let item_json = json!({
        "id": "inflight_test_1",
        "agent_id": "test-agent-stopped",
        "prompt": msg,
        "source": "orchestrator",
        "sender_entity_id": "test-agent-other-sender",
        "created_at": now,
    });
    state
        .store
        .upsert_agent_prompt_queue_item(
            "inflight_test_1",
            "test-agent-stopped",
            -1,
            &item_json,
            &now.to_rfc3339(),
        )
        .unwrap();
    // Simulate daemon restart -> rehydrate from SQLite
    metrodeck_server::engine::rehydrate_prompt_queues_from_store(&state);
    let restored = metrodeck_server::engine::list_queued_prompts("test-agent-stopped");
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].id, "inflight_test_1");
    assert_eq!(restored[0].sender_entity_id.as_deref(), Some("test-agent-other-sender"));
    assert_eq!(restored[0].prompt, msg);
}

#[tokio::test]
async fn r8_wave2_sync_dry_run_and_container_engine_status_require_auth_and_cache_volumes_isolate_projects() {
    let tmp = std::env::temp_dir().join(format!(
        "mdt-r8-wave2-integ-{}",
        uuid::Uuid::now_v7().simple()
    ));
    let dir_a = tmp.join("a");
    let dir_b = tmp.join("b");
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
    let app_a = build_router(state_a.clone());
    let app_b = build_router(state_b.clone());

    // 1. CAP-R8-H4 / CMP-R8-M2: Unapproved agent calling operator_fleet_run(sync_dry_run=true)
    //    MUST be denied 403 BEFORE preview_workspace_sync runs!
    let (st_dry, dry_res) = json_request(
        &app_a,
        Method::POST,
        "/mcp?agent_id=unauth-agent",
        Some(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "operator_fleet_run",
                "arguments": {
                    "infra_id": "local-pc",
                    "command": "echo hi",
                    "sync_dry_run": true,
                    "sync_archive_path": "/etc/passwd"
                }
            }
        })),
    )
    .await;
    assert_eq!(st_dry, StatusCode::OK);
    let dry_payload: Value =
        serde_json::from_str(dry_res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(dry_payload["ok"], json!(false));
    assert_eq!(dry_payload["status_code"], json!(403));

    // 2. CAP-R8-H4: Unapproved agent calling operator_fleet_container_engine(action="status")
    //    MUST be denied 403 when catalog_requires_approval=true!
    let (st_ce, ce_res) = json_request(
        &app_a,
        Method::POST,
        "/mcp?agent_id=unauth-agent",
        Some(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "operator_fleet_container_engine",
                "arguments": {
                    "infra_id": "local-pc",
                    "action": "status"
                }
            }
        })),
    )
    .await;
    assert_eq!(st_ce, StatusCode::OK);
    let ce_payload: Value =
        serde_json::from_str(ce_res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(ce_payload["ok"], json!(false));
    assert_eq!(ce_payload["status_code"], json!(403));

    // 3. CMP-R8-H4: Cross-project remote cache volumes on B must NEVER collide between Project A and Project B!
    let (st_en, en_body) = json_request(
        &app_b,
        Method::POST,
        "/api/v1/local-infra",
        Some(json!({
            "enabled": true,
            "auth_mode": "pairing_token"
        })),
    )
    .await;
    assert_eq!(st_en, StatusCode::OK);
    let pairing_token = en_body["pairing_token"].as_str().unwrap().to_string();

    let caps_resp = app_b
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/infra/v1/compute/capabilities")
                .header("authorization", format!("Bearer {pairing_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let caps_body: Value = serde_json::from_slice(
        &axum::body::to_bytes(caps_resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let host_b_name = caps_body["capabilities"]["hostname"]
        .as_str()
        .unwrap_or("target-b")
        .to_string();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr_b = listener.local_addr().unwrap();
    let srv_b = tokio::spawn(async move {
        let _ = axum::serve(listener, app_b).await;
    });

    let now = Utc::now();
    state_a
        .store
        .upsert_managed_infra(ManagedInfraSpec {
            id: "host-cache-iso".into(),
            name: host_b_name,
            mode: ManagedInfraMode::HostNode,
            endpoint: format!("http://{addr_b}"),
            endpoints: vec![],
            connectivity: InfraConnectivityMode::Tailscale,
            auth_mode: InfraAuthMode::PairingToken,
            oidc: None,
            allocation_mode: SessionAllocationMode::SharedHost,
            drivers: vec!["local".into()],
            has_credentials: true,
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
    metrodeck_server::infra_registry::save_infra_token(&state_a, "host-cache-iso", &pairing_token)
        .unwrap();

    for (rule_id, agent_id) in [("rule_proj_a", "agt-proj-a"), ("rule_proj_b", "agt-proj-b")] {
        state_a
            .store
            .upsert_permission_rule(PermissionRule {
                id: rule_id.into(),
                subject: format!("entity:{agent_id}"),
                capability: "compute.exec.isolated.host-cache-iso".into(),
                effect: PolicyEffect::Allow,
                expires_at: None,
                reason: "test cross-project isolation".into(),
            })
            .unwrap();
    }

    // Project A writes a secret into cache_volume="shared-name"
    let job_a = metrodeck_server::compute::start_compute_job(
        &state_a,
        ComputeExecRequest {
            infra_id: "host-cache-iso".into(),
            command: "echo PROJ_A_SECRET > \"$METRODECK_CACHE_DIR/secret.txt\"".into(),
            access_tier: ComputeAccessTier::IsolatedBuild,
            isolation: ComputeIsolationMode::Auto,
            sync_workspace: ComputeWorkspaceSyncMode::None,
            workdir: None,
            container_image: None,
            timeout_secs: Some(30),
            env: BTreeMap::new(),
            fetch_artifacts: vec![],
            project_id: Some("proj-alpha".into()),
            requester_entity_id: Some("agt-proj-a".into()),
            workspace_patch: None,
            wait: true,
            max_cpus: None,
            max_memory_mb: None,
            max_disk_mb: None,
            priority: metrodeck_protocol::ComputeJobPriority::Normal,
            cache_volume: Some("shared-name".into()),
            sync_dry_run: false,
            sync_commit: None,
            sync_archive_path: None,
            workspace_archive_b64: None,
            delegated_grant: None,
            cleanup_image: false,
        },
        false,
    )
    .await
    .expect("Project A job should succeed");
    assert_eq!(job_a.status, ComputeJobStatus::Succeeded);

    // Project B mounts cache_volume="shared-name" -> MUST NOT see Project A's file!
    let job_b = metrodeck_server::compute::start_compute_job(
        &state_a,
        ComputeExecRequest {
            infra_id: "host-cache-iso".into(),
            command: "if [ -e \"$METRODECK_CACHE_DIR/secret.txt\" ]; then echo LEAKED; else echo ISOLATED; fi".into(),
            access_tier: ComputeAccessTier::IsolatedBuild,
            isolation: ComputeIsolationMode::Auto,
            sync_workspace: ComputeWorkspaceSyncMode::None,
            workdir: None,
            container_image: None,
            timeout_secs: Some(30),
            env: BTreeMap::new(),
            fetch_artifacts: vec![],
            project_id: Some("proj-beta".into()),
            requester_entity_id: Some("agt-proj-b".into()),
            workspace_patch: None,
            wait: true,
            max_cpus: None,
            max_memory_mb: None,
            max_disk_mb: None,
            priority: metrodeck_protocol::ComputeJobPriority::Normal,
            cache_volume: Some("shared-name".into()),
            sync_dry_run: false,
            sync_commit: None,
            sync_archive_path: None,
            workspace_archive_b64: None,
            delegated_grant: None,
            cleanup_image: false,
        },
        false,
    )
    .await
    .expect("Project B job should succeed");
    assert_eq!(job_b.status, ComputeJobStatus::Succeeded);
    assert!(
        job_b.stdout_tail.contains("ISOLATED") && !job_b.stdout_tail.contains("LEAKED"),
        "Project B must NEVER see Project A's cache volume files: {:?}",
        job_b.stdout_tail
    );

    srv_b.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn ore_feedback_remote_artifacts_extend_grant_caches_and_wait_cap() {
    let tmp = std::env::temp_dir().join(format!("mdt-ore-e2e-{}", uuid::Uuid::now_v7().simple()));
    let ws_a = tmp.join("ws-a");
    std::fs::create_dir_all(&ws_a).unwrap();

    // Start remote host B with sandbox_dir enabled (no container engine needed in unit test)
    let cfg_b = AppConfig {
        credentials_dir: tmp.join("creds-b"),
        workspaces_dir: tmp.join("ws-b"),
        db_path: tmp.join("b.db"),
        ..AppConfig::default()
    };
    let state_b = AppState::new(cfg_b, Store::open_in_memory().unwrap());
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
    let (st_en, en_body) = json_request(
        &app_b,
        Method::POST,
        "/api/v1/local-infra",
        Some(json!({
            "enabled": true,
            "auth_mode": "pairing_token"
        })),
    )
    .await;
    assert_eq!(st_en, StatusCode::OK);
    let pairing_token = en_body["pairing_token"].as_str().unwrap().to_string();
    let host_b_name = state_b.compute.probe_local_capabilities().hostname;
    let listener_b = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr_b = listener_b.local_addr().unwrap();
    let srv_b = tokio::spawn(async move {
        let _ = axum::serve(listener_b, app_b).await;
    });

    // Coordinator A with project workspace + remote host B registered
    let cfg_a = AppConfig {
        credentials_dir: tmp.join("creds-a"),
        workspaces_dir: tmp.join("ws-a-root"),
        db_path: tmp.join("a.db"),
        ..AppConfig::default()
    };
    let state_a = AppState::new(cfg_a, Store::open_in_memory().unwrap());
    let now = Utc::now();
    let app_a = build_router(state_a.clone());

    let (proj_st, proj_body) = json_request(
        &app_a,
        Method::POST,
        "/api/v1/projects",
        Some(json!({
            "name": "ore",
            "workspace_seed": ws_a.to_string_lossy().to_string(),
        })),
    )
    .await;
    assert_eq!(proj_st, StatusCode::OK, "create project failed: {proj_body}");
    let proj_id = proj_body["project"]["id"].as_str().unwrap().to_string();

    state_a
        .store
        .upsert_managed_infra(ManagedInfraSpec {
            id: "host-remote-ore".into(),
            name: host_b_name,
            mode: ManagedInfraMode::HostNode,
            endpoint: format!("http://{addr_b}"),
            endpoints: vec![],
            connectivity: InfraConnectivityMode::Tailscale,
            auth_mode: InfraAuthMode::PairingToken,
            oidc: None,
            allocation_mode: SessionAllocationMode::SharedHost,
            drivers: vec!["local".into()],
            has_credentials: true,
            health: HealthState::Healthy,
            version: Some("0.3.30".into()),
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
        })
        .unwrap();
    metrodeck_server::infra_registry::save_infra_token(&state_a, "host-remote-ore", &pairing_token)
        .unwrap();
    // Approve isolated_build (and explicit sandbox_dir for this host) for test-agent on host-remote-ore
    state_a
        .store
        .upsert_permission_rule(PermissionRule {
            id: "rule_ore_extend".into(),
            subject: "test-agent".into(),
            capability: "compute.exec.isolated.host-remote-ore".into(),
            effect: PolicyEffect::Allow,
            expires_at: Some(now + chrono::Duration::seconds(3600)),
            reason: "Ore build approval".into(),
        })
        .unwrap();
    state_a
        .store
        .upsert_permission_rule(PermissionRule {
            id: "rule_ore_sbx".into(),
            subject: "test-agent".into(),
            capability: "compute.exec.sandbox_dir.host-remote-ore".into(),
            effect: PolicyEffect::Allow,
            expires_at: Some(now + chrono::Duration::seconds(3600)),
            reason: "Explicit sandbox_dir approval".into(),
        })
        .unwrap();

    // 1. 1-tap extend grant by +8h via POST /api/v1/permissions/{id}/extend
    let (ext_st, ext_body) = json_request(
        &app_a,
        Method::POST,
        "/api/v1/permissions/rule_ore_extend/extend",
        Some(json!({ "extend_secs": 28800 })),
    )
    .await;
    assert_eq!(ext_st, StatusCode::OK, "extend failed: {ext_body}");
    let new_exp_str = ext_body["rule"]["expires_at"].as_str().unwrap();
    let new_exp: chrono::DateTime<Utc> = new_exp_str.parse().unwrap();
    assert!(
        new_exp >= now + chrono::Duration::seconds(3600 + 28000),
        "expected expiry extended by +8h, got {new_exp}"
    );

    // 2. Remote job with `fetch_artifacts` (file + dir) delivers real files to Coordinator A!
    let job = metrodeck_server::compute::start_compute_job(
        &state_a,
        ComputeExecRequest {
            infra_id: "host-remote-ore".into(),
            command: "mkdir -p out && printf 'hello-artifact' > out/result.txt && printf 'top' > top.txt".into(),
            access_tier: ComputeAccessTier::IsolatedBuild,
            isolation: ComputeIsolationMode::SandboxDir,
            sync_workspace: ComputeWorkspaceSyncMode::None,
            workdir: None,
            container_image: None,
            timeout_secs: Some(30),
            env: BTreeMap::new(),
            fetch_artifacts: vec!["out".into(), "top.txt".into()],
            project_id: Some(proj_id.clone()),
            requester_entity_id: Some("test-agent".into()),
            workspace_patch: None,
            wait: true,
            max_cpus: None,
            max_memory_mb: None,
            max_disk_mb: None,
            priority: Default::default(),
            cache_volume: Some("ore-cache".into()),
            sync_dry_run: false,
            sync_commit: None,
            sync_archive_path: None,
            workspace_archive_b64: None,
            delegated_grant: None,
            cleanup_image: false,
        },
        false,
    )
    .await
    .expect("remote job with fetch_artifacts must succeed");
    assert_eq!(job.status, ComputeJobStatus::Succeeded);
    assert_eq!(
        job.artifacts_fetched.len(),
        2,
        "remote fetch_artifacts must return both files: {:?}",
        job.artifacts_fetched
    );
    assert!(job.artifacts_archive_b64.is_none());
    let expected_res = ws_a
        .join(".metrodeck/artifacts")
        .join(&job.job_id)
        .join("out/result.txt");
    assert_eq!(
        std::fs::read_to_string(&expected_res).unwrap(),
        "hello-artifact"
    );

    // 3. Persistent build cache appears on remote host B via /api/v1/compute/caches and can be cleared!
    let (c_st, c_body) = json_request(
        &app_a,
        Method::GET,
        "/api/v1/compute/caches?infra_id=host-remote-ore",
        None,
    )
    .await;
    assert_eq!(c_st, StatusCode::OK, "list caches failed: {c_body}");
    let caches = c_body["caches"].as_array().unwrap();
    assert!(
        caches.iter().any(|c| c["name"] == "ore-cache"),
        "expected ore-cache in remote host caches: {c_body}"
    );
    let (clr_st, clr_body) = json_request(
        &app_a,
        Method::POST,
        "/api/v1/compute/caches/clear",
        Some(json!({ "infra_id": "host-remote-ore", "clear_all": true })),
    )
    .await;
    assert_eq!(clr_st, StatusCode::OK, "clear caches failed: {clr_body}");
    assert_eq!(clr_body["cleared_count"], 1);

    // 4. `start_compute_job_with_wait_cap` hands back live job_id cleanly without cancelling long jobs
    let slow_job = metrodeck_server::compute::start_compute_job_with_wait_cap(
        &state_a,
        ComputeExecRequest {
            infra_id: "local-pc".into(),
            command: "sleep 1 && echo finished-after-wait-cap".into(),
            access_tier: ComputeAccessTier::IsolatedBuild,
            isolation: ComputeIsolationMode::SandboxDir,
            sync_workspace: ComputeWorkspaceSyncMode::None,
            workdir: None,
            container_image: None,
            timeout_secs: Some(30),
            env: BTreeMap::new(),
            fetch_artifacts: vec![],
            project_id: Some(proj_id.clone()),
            requester_entity_id: Some("test-agent".into()),
            workspace_patch: None,
            wait: true,
            max_cpus: None,
            max_memory_mb: None,
            max_disk_mb: None,
            priority: Default::default(),
            cache_volume: None,
            sync_dry_run: false,
            sync_commit: None,
            sync_archive_path: None,
            workspace_archive_b64: None,
            delegated_grant: None,
            cleanup_image: false,
        },
        true,
        Some(std::time::Duration::from_millis(120)),
    )
    .await
    .expect("wait-capped job must return running job_id");
    assert!(
        matches!(slow_job.status, ComputeJobStatus::Queued | ComputeJobStatus::Running),
        "expected still-running status after short wait cap, got {:?}",
        slow_job.status
    );
    // Poll until background job finishes cleanly and preserves full output + exit_code
    let mut final_rec = None;
    for _ in 0..40 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        if let Some(rec) = state_a
            .compute
            .get_job_and_mark_fetched(&state_a, &slow_job.job_id)
        {
            if rec.status == ComputeJobStatus::Succeeded {
                final_rec = Some(rec);
                break;
            }
        }
    }
    let done = final_rec.expect("background job must complete after wait cap");
    assert_eq!(done.exit_code, Some(0));
    assert!(done.stdout_tail.contains("finished-after-wait-cap"));

    // 5. > 2 MiB payload to /api/v1/compute/jobs is NOT rejected with 413 Payload Too Large!
    let big_pad = "a".repeat(3 * 1024 * 1024);
    let (big_st, _) = json_request(
        &app_a,
        Method::POST,
        "/api/v1/compute/jobs",
        Some(json!({
            "infra_id": "local-pc",
            "command": "echo ok",
            "isolation": "sandbox_dir",
            "workspace_patch": big_pad,
            "wait": false
        })),
    )
    .await;
    assert_ne!(
        big_st,
        StatusCode::PAYLOAD_TOO_LARGE,
        "3 MiB compute job body must never hit Axum's default 2 MiB 413 limit"
    );

    srv_b.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn integration_tests_are_isolated_from_live_tmux_and_pty_sockets() {
    // Integration tests link `metrodeck_server` WITHOUT `#[cfg(test)]`.
    // Verify that `tmux_socket_name()` still isolates to a per-PID socket instead of `None`
    // (which would target the operator's live tmux server), and that `pty_backend` never
    // targets the host's live `metrodeck-pty` socket.
    let sock = metrodeck_server::tmux::tmux_socket_name();
    assert!(
        sock.as_deref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false),
        "integration test binary must NEVER hit the default live tmux socket: got {sock:?}"
    );
    let pty_sock = metrodeck_server::pty_backend::effective_pty_socket_path();
    assert_ne!(
        pty_sock,
        metrodeck_pty::default_socket_path(),
        "integration test binary must NEVER hit the live default metrodeck-pty socket"
    );
    assert!(
        !metrodeck_server::pty_backend::is_pty_enabled_or_running(),
        "integration test binary without explicit METRODECK_PTY_SOCKET must not probe live metrodeck-pty"
    );
}
