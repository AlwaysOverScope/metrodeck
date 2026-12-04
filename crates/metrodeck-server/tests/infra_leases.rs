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
    cfg.workspaces_dir = tmp_dir.join("workspaces");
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

#[tokio::test]
async fn remote_station_auto_rotates_brokers_secrets_and_survives_unattended_reboot() {
    let hub_dir = std::env::temp_dir().join(format!("mdt-hub-{}", uuid::Uuid::now_v7()));
    let station_dir = std::env::temp_dir().join(format!("mdt-station-{}", uuid::Uuid::now_v7()));
    let _ = std::fs::create_dir_all(&hub_dir);
    let _ = std::fs::create_dir_all(&station_dir);

    // 1. Start a real TCP Control Plane Hub with PairingToken operator auth enabled
    let hub_store = Store::open_in_memory().unwrap();
    let mut hub_cfg = AppConfig::default();
    hub_cfg.enable_local_agent_exec = false;
    hub_cfg.db_path = hub_dir.join("hub.db");
    hub_cfg.credentials_dir = hub_dir.join("credentials");
    hub_cfg.workspaces_dir = hub_dir.join("workspaces");
    hub_cfg.auth_mode = InfraAuthMode::PairingToken;
    hub_cfg.pairing_token = Some("hub-operator-secret".into());
    let hub_state = AppState::new(hub_cfg, hub_store);
    let hub_router = build_router(hub_state.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hub_addr = listener.local_addr().unwrap();
    let hub_url = format!("http://{hub_addr}");
    let hub_server = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            hub_router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await;
    });

    // Create a secret strictly on the Hub (never stored on the remote Station!)
    let client = reqwest::Client::new();
    let create_resp: Value = client
        .post(format!("{hub_url}/api/v1/secrets"))
        .bearer_auth("hub-operator-secret")
        .json(&CreateProjectSecretRequest {
            name: "DEPLOY_KEY".into(),
            description: "Hub-only deploy token".into(),
            kind: SecretKind::ApiToken,
            source: SecretSource::LocalVault,
            external_ref: None,
            value: Some("hub-secret-value-99".into()),
            injection_mode: SecretInjectionMode::HostBrokerOnly,
            env_var_name: Some("DEPLOY_KEY".into()),
            owner_project_id: Some("proj-metro".into()),
            shared_with_projects: vec![],
            target_infra_id: None,
            ssh_host_hint: None,
            require_approval: false,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let secret_spec: metrodeck_protocol::ProjectSecretSpec =
        serde_json::from_value(create_resp["secret"].clone()).unwrap();

    // Mint initial rotating lease for remote station on the Hub
    let issued = metrodeck_server::infra_leases::issue_infra_lease_internal(
        &hub_state,
        "station-remote-1",
        metrodeck_protocol::IssueInfraLeaseRequest {
            label: Some("station-remote-1 auto lease".into()),
            allowed_project_ids: vec!["proj-metro".into()],
            allowed_secret_ids: vec![],
            allowed_scopes: vec!["secrets:read".into()],
            access_ttl_secs: Some(900),
            refresh_ttl_secs: Some(86400),
        },
    )
    .unwrap();

    // 2. Boot Remote Station #1 with ONLY (hub_url, refresh_token) — zero local secrets, zero operator token!
    {
        let st_store = Store::open_in_memory().unwrap();
        let mut st_cfg = AppConfig::default();
        st_cfg.enable_local_agent_exec = false;
        st_cfg.db_path = station_dir.join("station.db");
        st_cfg.credentials_dir = station_dir.join("credentials");
        st_cfg.workspaces_dir = station_dir.join("workspaces");
        st_cfg.hub_url = Some(hub_url.clone());
        st_cfg.hub_refresh_token = Some(issued.refresh_token.clone());
        let remote_state = AppState::new(st_cfg, st_store);

        // Initial rotation burns bootstrap token -> rotation_count == 1
        let _next_sleep = remote_state.hub_lease.rotate_now().await.unwrap();
        let st_status = remote_state.hub_lease.status().await;
        assert_eq!(
            st_status.state,
            metrodeck_server::infra_leases::HubLeaseClientState::Active
        );
        assert_eq!(st_status.rotation_count, 1);

        // Verify hub-lease.json on disk contains NO access token (`mdk_iat_`)
        let raw_file =
            std::fs::read_to_string(station_dir.join("vault").join("hub-lease.json")).unwrap();
        assert!(!raw_file.contains("mdk_iat_"), "access token must stay strictly in RAM!");
        assert!(raw_file.contains("mdk_irt_"));
        assert!(!raw_file.contains(&issued.refresh_token), "bootstrap refresh token must be replaced!");

        // Remote Station transparently resolves Hub secret via resolve_secret_value fallback!
        let resolved = metrodeck_server::secrets::resolve_secret_value(&remote_state, &secret_spec)
            .await
            .unwrap();
        assert_eq!(resolved, "hub-secret-value-99");
    }

    // 3. Simulate unattended 3 AM reboot: fresh AppState with NO env/CLI tokens, loading ONLY hub-lease.json!
    let reboot_store = Store::open_in_memory().unwrap();
    let mut reboot_cfg = AppConfig::default();
    reboot_cfg.enable_local_agent_exec = false;
    reboot_cfg.db_path = station_dir.join("station.db");
    reboot_cfg.credentials_dir = station_dir.join("credentials");
    reboot_cfg.workspaces_dir = station_dir.join("workspaces");
    let rebooted_state = AppState::new(reboot_cfg, reboot_store);

    assert!(rebooted_state.hub_lease.is_configured().await);
    let _next_sleep2 = rebooted_state.hub_lease.rotate_now().await.unwrap();
    let st2 = rebooted_state.hub_lease.status().await;
    assert_eq!(
        st2.state,
        metrodeck_server::infra_leases::HubLeaseClientState::Active
    );
    assert_eq!(st2.rotation_count, 2);

    let resolved2 = metrodeck_server::secrets::resolve_secret_value(&rebooted_state, &secret_spec)
        .await
        .unwrap();
    assert_eq!(resolved2, "hub-secret-value-99");

    // 4. Operator revokes station-remote-1 on Hub -> remote station loses access immediately!
    let (revoked_n, _) = hub_state
        .store
        .revoke_infra_leases("station-remote-1", None, "operator revoked remote station")
        .unwrap();
    assert_eq!(revoked_n, 1);

    let rot_err = rebooted_state.hub_lease.rotate_now().await;
    assert!(rot_err.is_err());
    let st3 = rebooted_state.hub_lease.status().await;
    assert_eq!(
        st3.state,
        metrodeck_server::infra_leases::HubLeaseClientState::Revoked
    );

    let resolve_after_revoke =
        metrodeck_server::secrets::resolve_secret_value(&rebooted_state, &secret_spec).await;
    assert!(resolve_after_revoke.is_err());

    hub_server.abort();
    let _ = std::fs::remove_dir_all(&hub_dir);
    let _ = std::fs::remove_dir_all(&station_dir);
}
