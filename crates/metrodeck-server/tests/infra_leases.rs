use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use metrodeck_protocol::{
    CreateProjectSecretRequest, InfraAuthMode, InfraLeaseStatus, SecretInjectionMode, SecretKind,
    SecretSource,
};
use metrodeck_server::{build_router, AppConfig, AppState};
use metrodeck_store::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

async fn req_json(
    app: &axum::Router,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(tok) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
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

#[tokio::test]
async fn per_infra_rotating_lease_lifecycle_and_reuse_detection() {
    let store = Store::open_in_memory().unwrap();
    let mut cfg = AppConfig::default();
    cfg.enable_local_agent_exec = false;
    cfg.auth_mode = InfraAuthMode::PairingToken;
    cfg.pairing_token = Some("op-master-pairing-token".to_string());
    let app = build_router(AppState::new(cfg, store));

    // Operator endpoint MUST reject unauthenticated callers
    let (unauth_st, _) = req_json(
        &app,
        "POST",
        "/api/v1/infras/station-a/leases",
        None,
        Some(json!({ "label": "should-fail" })),
    )
    .await;
    assert_eq!(unauth_st, StatusCode::UNAUTHORIZED);

    // Operator issues a per-infra rotating lease for station-a
    let (st, issued) = req_json(
        &app,
        "POST",
        "/api/v1/infras/station-a/leases",
        Some("op-master-pairing-token"),
        Some(json!({
            "label": "station-a worker",
            "access_ttl_secs": 900,
            "refresh_ttl_secs": 86400
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "issue failed: {issued}");
    let access_0 = issued["access_token"].as_str().unwrap().to_string();
    let refresh_0 = issued["refresh_token"].as_str().unwrap().to_string();
    assert!(access_0.starts_with("mdk_iat_"));
    assert!(refresh_0.starts_with("mdk_irt_"));

    // station-a authenticates with its own short-lived access token (NO operator pairing token)
    let (st, whoami) = req_json(
        &app,
        "GET",
        "/api/v1/infra-leases/whoami",
        Some(&access_0),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(whoami["family"]["infra_id"], "station-a");
    assert_eq!(whoami["family"]["rotation_count"], 0);

    // Rotate refresh_0 -> (access_1, refresh_1)
    let (st, rotated) = req_json(
        &app,
        "POST",
        "/api/v1/infra-leases/rotate",
        None,
        Some(json!({ "refresh_token": refresh_0 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "rotate failed: {rotated}");
    let access_1 = rotated["access_token"].as_str().unwrap().to_string();
    let refresh_1 = rotated["refresh_token"].as_str().unwrap().to_string();
    assert_ne!(access_0, access_1);
    assert_ne!(refresh_0, refresh_1);
    assert_eq!(rotated["family"]["rotation_count"], 1);

    // Old access_0 is immediately invalid; new access_1 works
    let (st_old, _) = req_json(
        &app,
        "GET",
        "/api/v1/infra-leases/whoami",
        Some(&access_0),
        None,
    )
    .await;
    assert_eq!(st_old, StatusCode::UNAUTHORIZED);

    let (st_new, _) = req_json(
        &app,
        "GET",
        "/api/v1/infra-leases/whoami",
        Some(&access_1),
        None,
    )
    .await;
    assert_eq!(st_new, StatusCode::OK);

    // LEAK SIMULATION: attacker replays already-used refresh_0 -> reuse tripwire fires!
    let (st_reuse, reuse_body) = req_json(
        &app,
        "POST",
        "/api/v1/infra-leases/rotate",
        None,
        Some(json!({ "refresh_token": refresh_0 })),
    )
    .await;
    assert_eq!(st_reuse, StatusCode::UNAUTHORIZED);
    assert_eq!(reuse_body["reuse_detected"], true);

    // Both currently-active access_1 AND refresh_1 MUST now be dead!
    let (st_a1_after, _) = req_json(
        &app,
        "GET",
        "/api/v1/infra-leases/whoami",
        Some(&access_1),
        None,
    )
    .await;
    assert_eq!(st_a1_after, StatusCode::UNAUTHORIZED);

    let (st_r1_after, r1_body) = req_json(
        &app,
        "POST",
        "/api/v1/infra-leases/rotate",
        None,
        Some(json!({ "refresh_token": refresh_1 })),
    )
    .await;
    assert_eq!(st_r1_after, StatusCode::UNAUTHORIZED);
    assert_eq!(r1_body["revoked"], true);

    // Operator listing confirms compromised status + reuse_detected audit entry
    let (st_list, list_body) = req_json(
        &app,
        "GET",
        "/api/v1/infras/station-a/leases",
        Some("op-master-pairing-token"),
        None,
    )
    .await;
    assert_eq!(st_list, StatusCode::OK);
    let fam_status: InfraLeaseStatus =
        serde_json::from_value(list_body["families"][0]["status"].clone()).unwrap();
    assert_eq!(fam_status, InfraLeaseStatus::CompromisedReuseDetected);
    let audit = list_body["audit"].as_array().unwrap();
    assert!(
        audit.iter().any(|e| e["action"] == "reuse_detected"),
        "expected reuse_detected audit event in {audit:?}"
    );
}

#[tokio::test]
async fn per_infra_secret_scoping_and_independent_revocation() {
    let tmp_dir = std::env::temp_dir().join(format!("mdt-lease-test-{}", uuid::Uuid::now_v7()));
    let _ = std::fs::create_dir_all(&tmp_dir);

    let store = Store::open_in_memory().unwrap();
    let mut cfg = AppConfig::default();
    cfg.enable_local_agent_exec = false;
    cfg.db_path = tmp_dir.join("test.db");
    cfg.credentials_dir = tmp_dir.join("credentials");
    let app = build_router(AppState::new(cfg, store));

    // Create 3 secrets: proj-a secret, proj-b secret pinned to station-b, and an approval-gated secret
    let create_secret = |req: CreateProjectSecretRequest| {
        let app = app.clone();
        async move {
            let (st, v) = req_json(
                &app,
                "POST",
                "/api/v1/secrets",
                None,
                Some(serde_json::to_value(req).unwrap()),
            )
            .await;
            assert_eq!(st, StatusCode::OK, "create secret failed: {v}");
            v["secret"]["id"].as_str().unwrap().to_string()
        }
    };

    let sec_a_id = create_secret(CreateProjectSecretRequest {
        name: "API_KEY_A".into(),
        description: "Project A key".into(),
        kind: SecretKind::ApiToken,
        source: SecretSource::LocalVault,
        external_ref: None,
        value: Some("super-secret-alpha".into()),
        injection_mode: SecretInjectionMode::HostBrokerOnly,
        env_var_name: Some("API_KEY_A".into()),
        owner_project_id: Some("proj-a".into()),
        shared_with_projects: vec![],
        target_infra_id: None,
        ssh_host_hint: None,
        require_approval: false,
    })
    .await;

    let sec_b_id = create_secret(CreateProjectSecretRequest {
        name: "API_KEY_B".into(),
        description: "Project B key pinned to station-b".into(),
        kind: SecretKind::ApiToken,
        source: SecretSource::LocalVault,
        external_ref: None,
        value: Some("super-secret-beta".into()),
        injection_mode: SecretInjectionMode::HostBrokerOnly,
        env_var_name: Some("API_KEY_B".into()),
        owner_project_id: Some("proj-b".into()),
        shared_with_projects: vec![],
        target_infra_id: Some("station-b".into()),
        ssh_host_hint: None,
        require_approval: false,
    })
    .await;

    let sec_approval_id = create_secret(CreateProjectSecretRequest {
        name: "PROD_ROOT_KEY".into(),
        description: "Requires human approval".into(),
        kind: SecretKind::ApiToken,
        source: SecretSource::LocalVault,
        external_ref: None,
        value: Some("do-not-auto-pull".into()),
        injection_mode: SecretInjectionMode::HostBrokerOnly,
        env_var_name: None,
        owner_project_id: Some("proj-a".into()),
        shared_with_projects: vec![],
        target_infra_id: None,
        ssh_host_hint: None,
        require_approval: true,
    })
    .await;

    // Issue separate per-infra leases for station-a (proj-a) and station-b (proj-b)
    let (_, lease_a) = req_json(
        &app,
        "POST",
        "/api/v1/infras/station-a/leases",
        None,
        Some(json!({
            "label": "station-a",
            "allowed_project_ids": ["proj-a"]
        })),
    )
    .await;
    let tok_a = lease_a["access_token"].as_str().unwrap().to_string();

    let (_, lease_b) = req_json(
        &app,
        "POST",
        "/api/v1/infras/station-b/leases",
        None,
        Some(json!({
            "label": "station-b",
            "allowed_project_ids": ["proj-b"]
        })),
    )
    .await;
    let tok_b = lease_b["access_token"].as_str().unwrap().to_string();

    // station-a resolves API_KEY_A -> OK
    let (st, res_a) = req_json(
        &app,
        "POST",
        "/api/v1/infra-leases/secrets/resolve",
        Some(&tok_a),
        Some(json!({ "secret_id": sec_a_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "expected station-a to resolve A: {res_a}");
    assert_eq!(res_a["value"], "super-secret-alpha");

    // station-a tries API_KEY_B -> FORBIDDEN
    let (st, _) = req_json(
        &app,
        "POST",
        "/api/v1/infra-leases/secrets/resolve",
        Some(&tok_a),
        Some(json!({ "secret_id": sec_b_id })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // station-a tries PROD_ROOT_KEY (require_approval: true) -> FORBIDDEN
    let (st, _) = req_json(
        &app,
        "POST",
        "/api/v1/infra-leases/secrets/resolve",
        Some(&tok_a),
        Some(json!({ "secret_id": sec_approval_id })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // station-b resolves API_KEY_B -> OK
    let (st, res_b) = req_json(
        &app,
        "POST",
        "/api/v1/infra-leases/secrets/resolve",
        Some(&tok_b),
        Some(json!({ "secret_name": "API_KEY_B" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(res_b["value"], "super-secret-beta");

    // 1-click revoke station-a -> station-a is dead, station-b keeps working!
    let (st, rev) = req_json(
        &app,
        "POST",
        "/api/v1/infras/station-a/leases/revoke",
        None,
        Some(json!({ "reason": "decommissioned station-a" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rev["revoked_count"], 1);

    let (st_a_dead, _) = req_json(
        &app,
        "POST",
        "/api/v1/infra-leases/secrets/resolve",
        Some(&tok_a),
        Some(json!({ "secret_id": sec_a_id })),
    )
    .await;
    assert_eq!(st_a_dead, StatusCode::UNAUTHORIZED);

    let (st_b_alive, res_b2) = req_json(
        &app,
        "POST",
        "/api/v1/infra-leases/secrets/resolve",
        Some(&tok_b),
        Some(json!({ "secret_id": sec_b_id })),
    )
    .await;
    assert_eq!(st_b_alive, StatusCode::OK);
    assert_eq!(res_b2["value"], "super-secret-beta");

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[cfg(target_os = "linux")]
#[test]
fn ephemeral_ssh_dir_uses_ram_backed_dev_shm_when_available() {
    if std::path::Path::new("/dev/shm").is_dir() {
        let store = Store::open_in_memory().unwrap();
        let state = AppState::new(AppConfig::default(), store);
        let dir = metrodeck_server::secrets::ephemeral_ssh_dir(&state);
        assert!(
            dir.starts_with("/dev/shm"),
            "expected ephemeral ssh dir in /dev/shm, got {}",
            dir.display()
        );
    }
}
