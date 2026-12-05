//! End-to-end integration tests for first-class **1Password** (Connect Server HTTP API)
//! and **HashiCorp Vault / OpenBao** (KV v2, KV v1, Token & AppRole HTTP APIs) secret vaults.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use metrodeck_protocol::{
    CreateProjectSecretRequest, SecretInjectionMode, SecretKind, SecretSource,
};
use metrodeck_server::secrets::{resolve_external_ref_for_state, resolve_secret_value_local};
use metrodeck_server::secrets_providers::{write_hashicorp_vault_secret, write_onepassword_secret};
use metrodeck_server::{build_router, AppConfig, AppState};
use metrodeck_store::Store;
use serde_json::{json, Map, Value};
use tower::ServiceExt;

async fn json_req(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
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

fn build_isolated_app(tag: &str) -> (Router, AppState, std::path::PathBuf) {
    let tmp = std::env::temp_dir().join(format!(
        "mdt-vault-prov-test-{tag}-{}",
        uuid::Uuid::now_v7().simple()
    ));
    let _ = std::fs::create_dir_all(&tmp);
    let store = Store::open_in_memory().unwrap();
    let mut cfg = AppConfig::default();
    cfg.enable_local_agent_exec = false;
    cfg.db_path = tmp.join("test.db");
    cfg.credentials_dir = tmp.join("credentials");
    cfg.workspaces_dir = tmp.join("workspaces");
    let state = AppState::new(cfg, store);
    let app = build_router(state.clone());
    (app, state, tmp)
}

// ============================================================================
// Mock HashiCorp Vault / OpenBao Server (KV v2 + KV v1 + Token + AppRole)
// ============================================================================

#[derive(Clone)]
struct MockVaultState {
    expected_token: String,
    expected_namespace: String,
    approle_role_id: String,
    approle_secret_id: String,
    kv2: Arc<Mutex<BTreeMap<String, Map<String, Value>>>>,
    kv1: Arc<Mutex<BTreeMap<String, Map<String, Value>>>>,
}

impl MockVaultState {
    fn check_auth(&self, headers: &HeaderMap) -> Result<(), (StatusCode, Json<Value>)> {
        let tok = headers
            .get("x-vault-token")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if tok != self.expected_token {
            return Err((
                StatusCode::FORBIDDEN,
                Json(json!({ "errors": ["permission denied"] })),
            ));
        }
        if !self.expected_namespace.is_empty() {
            let ns = headers
                .get("x-vault-namespace")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if ns != self.expected_namespace {
                return Err((
                    StatusCode::FORBIDDEN,
                    Json(json!({ "errors": ["wrong namespace"] })),
                ));
            }
        }
        Ok(())
    }
}

async fn mock_vault_lookup_self(
    State(st): State<MockVaultState>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    st.check_auth(&headers)?;
    Ok(Json(json!({
        "data": {
            "display_name": "metrodeck-token",
            "policies": ["default", "metrodeck"],
            "ttl": 3600
        }
    })))
}

async fn mock_vault_approle_login(
    State(st): State<MockVaultState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let rid = body.get("role_id").and_then(|v| v.as_str()).unwrap_or("");
    let sid = body.get("secret_id").and_then(|v| v.as_str()).unwrap_or("");
    if rid == st.approle_role_id && sid == st.approle_secret_id {
        Ok(Json(json!({
            "auth": {
                "client_token": st.expected_token,
                "lease_duration": 3600
            }
        })))
    } else {
        Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "errors": ["invalid role_id or secret_id"] })),
        ))
    }
}

async fn mock_vault_kv2_get(
    State(st): State<MockVaultState>,
    headers: HeaderMap,
    Path((mount, subpath)): Path<(String, String)>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    st.check_auth(&headers)?;
    let key = format!("{mount}/{subpath}");
    let store = st.kv2.lock().unwrap();
    match store.get(&key) {
        Some(data) => Ok(Json(json!({ "data": { "data": data, "metadata": { "version": 1 } } }))),
        None => Err((StatusCode::NOT_FOUND, Json(json!({ "errors": [] })))),
    }
}

async fn mock_vault_kv2_post(
    State(st): State<MockVaultState>,
    headers: HeaderMap,
    Path((mount, subpath)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    st.check_auth(&headers)?;
    let data = body
        .get("data")
        .and_then(|v| v.as_object())
        .cloned()
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "errors": ["missing data object"] })),
            )
        })?;
    let key = format!("{mount}/{subpath}");
    st.kv2.lock().unwrap().insert(key, data);
    Ok(Json(json!({ "data": { "version": 1 } })))
}

async fn mock_vault_kv2_list(
    State(st): State<MockVaultState>,
    headers: HeaderMap,
    Path((mount, prefix)): Path<(String, String)>,
    Query(q): Query<BTreeMap<String, String>>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    st.check_auth(&headers)?;
    if q.get("list").map(String::as_str) != Some("true") {
        return Err((StatusCode::NOT_FOUND, Json(json!({ "errors": [] }))));
    }
    let full_prefix = format!("{mount}/{}/", prefix.trim_matches('/'));
    let keys: Vec<Value> = st
        .kv2
        .lock()
        .unwrap()
        .keys()
        .filter_map(|k| k.strip_prefix(&full_prefix).map(|s| json!(s)))
        .collect();
    Ok(Json(json!({ "data": { "keys": keys } })))
}

async fn mock_vault_kv1_get(
    State(st): State<MockVaultState>,
    headers: HeaderMap,
    Path(subpath): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    st.check_auth(&headers)?;
    let key = format!("kv1/{subpath}");
    let store = st.kv1.lock().unwrap();
    match store.get(&key) {
        Some(data) => Ok(Json(json!({ "data": data }))),
        None => Err((StatusCode::NOT_FOUND, Json(json!({ "errors": [] })))),
    }
}

async fn mock_vault_kv1_post(
    State(st): State<MockVaultState>,
    headers: HeaderMap,
    Path(subpath): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    st.check_auth(&headers)?;
    let data = body.as_object().cloned().ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "errors": ["expected JSON object"] })),
        )
    })?;
    let key = format!("kv1/{subpath}");
    st.kv1.lock().unwrap().insert(key, data);
    Ok(Json(json!({ "ok": true })))
}

async fn spawn_mock_vault(token: &str, namespace: &str) -> String {
    let state = MockVaultState {
        expected_token: token.into(),
        expected_namespace: namespace.into(),
        approle_role_id: "role-mdt-01".into(),
        approle_secret_id: "secret-id-mdt-99".into(),
        kv2: Arc::new(Mutex::new(BTreeMap::new())),
        kv1: Arc::new(Mutex::new(BTreeMap::new())),
    };
    let router = Router::new()
        .route("/v1/auth/token/lookup-self", get(mock_vault_lookup_self))
        .route("/v1/auth/approle/login", post(mock_vault_approle_login))
        .route(
            "/v1/{mount}/data/{*subpath}",
            get(mock_vault_kv2_get).post(mock_vault_kv2_post),
        )
        .route("/v1/{mount}/metadata/{*prefix}", get(mock_vault_kv2_list))
        .route(
            "/v1/kv1/{*subpath}",
            get(mock_vault_kv1_get).post(mock_vault_kv1_post),
        )
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

// ============================================================================
// Mock 1Password Connect Server (/v1/vaults & /v1/vaults/{id}/items)
// ============================================================================

#[derive(Clone)]
struct MockOpConnectState {
    expected_token: String,
    items: Arc<Mutex<Vec<Value>>>,
}

impl MockOpConnectState {
    fn check_auth(&self, headers: &HeaderMap) -> Result<(), (StatusCode, Json<Value>)> {
        let expected = format!("Bearer {}", self.expected_token);
        let actual = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if actual == expected {
            Ok(())
        } else {
            Err((
                StatusCode::UNAUTHORIZED,
                Json(json!({ "status": 401, "message": "Invalid bearer token" })),
            ))
        }
    }
}

async fn mock_op_list_vaults(
    State(st): State<MockOpConnectState>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    st.check_auth(&headers)?;
    Ok(Json(json!([
        { "id": "vlt-eng-01", "name": "Engineering", "items": st.items.lock().unwrap().len() },
        { "id": "vlt-priv-02", "name": "Private", "items": 0 }
    ])))
}

async fn mock_op_list_items(
    State(st): State<MockOpConnectState>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    st.check_auth(&headers)?;
    let items: Vec<Value> = st
        .items
        .lock()
        .unwrap()
        .iter()
        .filter(|it| it["vault"]["id"].as_str() == Some(vault_id.as_str()))
        .cloned()
        .collect();
    Ok(Json(Value::Array(items)))
}

async fn mock_op_create_item(
    State(st): State<MockOpConnectState>,
    headers: HeaderMap,
    Path(vault_id): Path<String>,
    Json(mut body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    st.check_auth(&headers)?;
    let mut guard = st.items.lock().unwrap();
    let id = format!("opitem-{}", guard.len() + 1);
    body["id"] = json!(id);
    body["vault"] = json!({ "id": vault_id });
    guard.push(body.clone());
    Ok(Json(body))
}

async fn mock_op_get_item(
    State(st): State<MockOpConnectState>,
    headers: HeaderMap,
    Path((vault_id, item_id)): Path<(String, String)>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    st.check_auth(&headers)?;
    let guard = st.items.lock().unwrap();
    guard
        .iter()
        .find(|it| {
            it["vault"]["id"].as_str() == Some(vault_id.as_str())
                && it["id"].as_str() == Some(item_id.as_str())
        })
        .cloned()
        .map(Json)
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(json!({ "status": 404, "message": "item not found" })),
            )
        })
}

async fn spawn_mock_op_connect(token: &str) -> String {
    let seed_item = json!({
        "id": "opitem-seed",
        "title": "Prod API",
        "vault": { "id": "vlt-eng-01" },
        "category": "API_CREDENTIAL",
        "sections": [
            { "id": "sec-1", "label": "Credentials" }
        ],
        "fields": [
            {
                "id": "fld-tok",
                "label": "credential",
                "section": { "id": "sec-1" },
                "value": "op-seeded-secret-xyz"
            }
        ]
    });
    let state = MockOpConnectState {
        expected_token: token.into(),
        items: Arc::new(Mutex::new(vec![seed_item])),
    };
    let router = Router::new()
        .route("/v1/vaults", get(mock_op_list_vaults))
        .route(
            "/v1/vaults/{vault_id}/items",
            get(mock_op_list_items).post(mock_op_create_item),
        )
        .route("/v1/vaults/{vault_id}/items/{item_id}", get(mock_op_get_item))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

// ============================================================================
// Tests
// ============================================================================

#[tokio::test]
async fn hashicorp_vault_kv2_configure_write_merge_read_list_migrate_and_disconnect() {
    let vault_url = spawn_mock_vault("hvs.test-token-123", "admin/prod").await;
    let (app, state, tmp) = build_isolated_app("hv-kv2");

    // 1. Bad token must fail verification with 502
    let (st_bad, _) = json_req(
        &app,
        "POST",
        "/api/v1/secrets/hashicorp-vault/configure",
        Some(json!({
            "address": vault_url,
            "namespace": "admin/prod",
            "kv_mount": "secret",
            "kv_version": 2,
            "path_prefix": "metrodeck",
            "token": "wrong-token"
        })),
    )
    .await;
    assert_eq!(st_bad, StatusCode::BAD_GATEWAY);

    // 2. Valid token + namespace connects and verifies
    let (st_ok, cfg_body) = json_req(
        &app,
        "POST",
        "/api/v1/secrets/hashicorp-vault/configure",
        Some(json!({
            "address": vault_url,
            "namespace": "admin/prod",
            "kv_mount": "secret",
            "kv_version": 2,
            "path_prefix": "metrodeck",
            "token": "hvs.test-token-123"
        })),
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK, "configure body: {cfg_body}");
    assert_eq!(cfg_body["connected"], true);

    // 3. Status endpoint must NEVER echo raw token
    let (st_status, status_body) =
        json_req(&app, "GET", "/api/v1/secrets/hashicorp-vault/status", None).await;
    assert_eq!(st_status, StatusCode::OK);
    assert_eq!(status_body["connected"], true);
    assert_eq!(status_body["has_token"], true);
    assert!(
        !status_body.to_string().contains("hvs.test-token-123"),
        "status response must never leak raw Vault token"
    );

    // 4. Write two sibling fields to the same KV v2 path -> merge must preserve both
    let ref_a = write_hashicorp_vault_secret(
        &state,
        "db_creds",
        "pg-pass-1",
        Some("secret/metrodeck/db_creds#password"),
    )
    .await
    .unwrap();
    let ref_b = write_hashicorp_vault_secret(
        &state,
        "db_creds",
        "pg-user-1",
        Some("secret/metrodeck/db_creds#username"),
    )
    .await
    .unwrap();
    assert_eq!(ref_a, "vault://secret/metrodeck/db_creds#password");
    assert_eq!(ref_b, "vault://secret/metrodeck/db_creds#username");
    assert_eq!(
        resolve_external_ref_for_state(Some(&state), &ref_a)
            .await
            .unwrap(),
        "pg-pass-1"
    );
    assert_eq!(
        resolve_external_ref_for_state(Some(&state), &ref_b)
            .await
            .unwrap(),
        "pg-user-1"
    );

    // 5. Test ref resolution via API (returns length, never raw secret value)
    let (st_test, test_body) = json_req(
        &app,
        "POST",
        "/api/v1/secrets/hashicorp-vault/test",
        Some(json!({ "secret_ref": ref_a })),
    )
    .await;
    assert_eq!(st_test, StatusCode::OK);
    assert_eq!(test_body["resolved"], true);
    assert_eq!(test_body["length"], 9);
    assert!(!test_body.to_string().contains("pg-pass-1"));

    // 6. List secrets under prefix
    let (st_list, list_body) = json_req(
        &app,
        "GET",
        "/api/v1/secrets/hashicorp-vault/secrets",
        None,
    )
    .await;
    assert_eq!(st_list, StatusCode::OK);
    let keys = list_body["secrets"].as_array().unwrap();
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0]["key"], "db_creds");

    // 7. Create a local project secret and 1-click migrate into HashiCorp Vault
    let create_req = CreateProjectSecretRequest {
        name: "STRIPE_SECRET_KEY".into(),
        description: "Migrate test".into(),
        kind: SecretKind::ApiToken,
        source: SecretSource::LocalVault,
        external_ref: None,
        value: Some("sk_test_migrate_to_hv_42".into()),
        injection_mode: SecretInjectionMode::ScopedAgentEnv,
        env_var_name: Some("STRIPE_SECRET_KEY".into()),
        owner_project_id: None,
        shared_with_projects: vec![],
        target_infra_id: None,
        ssh_host_hint: None,
        require_approval: false,
    };
    let (st_sec, sec_body) = json_req(
        &app,
        "POST",
        "/api/v1/secrets",
        Some(serde_json::to_value(&create_req).unwrap()),
    )
    .await;
    assert_eq!(st_sec, StatusCode::OK);
    let sec_id = sec_body["secret"]["id"].as_str().unwrap().to_string();

    let (st_mig, mig_body) = json_req(
        &app,
        "POST",
        "/api/v1/secrets/migrate-integrations",
        Some(json!({
            "target_vault": "hashicorp_vault",
            "include_project_secrets": true
        })),
    )
    .await;
    assert_eq!(st_mig, StatusCode::OK, "migrate body: {mig_body}");
    assert_eq!(
        mig_body["migrated_project_secrets"].as_array().unwrap().len(),
        1
    );

    let migrated_spec = state.store.get_project_secret(&sec_id).unwrap();
    assert_eq!(migrated_spec.source, SecretSource::HashicorpVault);
    assert!(migrated_spec
        .external_ref
        .as_deref()
        .unwrap_or("")
        .starts_with("vault://secret/metrodeck/"));
    assert_eq!(
        resolve_secret_value_local(&state, &migrated_spec)
            .await
            .unwrap(),
        "sk_test_migrate_to_hv_42"
    );

    // 8. Disconnect clears token and reports disconnected
    let (st_disc, _) = json_req(
        &app,
        "POST",
        "/api/v1/secrets/hashicorp-vault/disconnect",
        None,
    )
    .await;
    assert_eq!(st_disc, StatusCode::OK);
    let (_, after_disc) =
        json_req(&app, "GET", "/api/v1/secrets/hashicorp-vault/status", None).await;
    assert_eq!(after_disc["connected"], false);
    assert_eq!(after_disc["has_token"], false);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn hashicorp_vault_approle_and_kv1_contract() {
    let vault_url = spawn_mock_vault("hvs.approle-minted-tok", "").await;
    let (app, state, tmp) = build_isolated_app("hv-approle-kv1");

    let (st_ok, body) = json_req(
        &app,
        "POST",
        "/api/v1/secrets/hashicorp-vault/configure",
        Some(json!({
            "address": vault_url,
            "kv_mount": "kv1",
            "kv_version": 1,
            "path_prefix": "metrodeck",
            "auth_method": "approle",
            "approle_mount": "approle",
            "role_id": "role-mdt-01",
            "secret_id": "secret-id-mdt-99"
        })),
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK, "approle configure body: {body}");
    assert_eq!(body["connected"], true);

    let uri = write_hashicorp_vault_secret(&state, "deploy_key", "kv1-secret-val", None)
        .await
        .unwrap();
    assert_eq!(uri, "vault://kv1/metrodeck/deploy_key#value");
    assert_eq!(
        resolve_external_ref_for_state(Some(&state), &uri)
            .await
            .unwrap(),
        "kv1-secret-val"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn onepassword_connect_configure_vaults_write_read_migrate_and_disconnect() {
    let connect_url = spawn_mock_op_connect("op-connect-jwt-secret").await;
    let (app, state, tmp) = build_isolated_app("op-connect");

    // 1. Bad token fails verification
    let (st_bad, _) = json_req(
        &app,
        "POST",
        "/api/v1/secrets/onepassword/configure",
        Some(json!({
            "mode": "connect",
            "connect_host": connect_url,
            "default_vault": "Engineering",
            "token": "bad-token"
        })),
    )
    .await;
    assert_eq!(st_bad, StatusCode::BAD_GATEWAY);

    // 2. Valid Connect Server token succeeds and returns vaults
    let (st_ok, cfg_body) = json_req(
        &app,
        "POST",
        "/api/v1/secrets/onepassword/configure",
        Some(json!({
            "mode": "connect",
            "connect_host": connect_url,
            "default_vault": "Engineering",
            "token": "op-connect-jwt-secret"
        })),
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK, "op configure body: {cfg_body}");
    assert_eq!(cfg_body["connected"], true);
    assert_eq!(cfg_body["vault_count"], 2);

    // 3. Status never leaks raw token
    let (st_status, status_body) =
        json_req(&app, "GET", "/api/v1/secrets/onepassword/status", None).await;
    assert_eq!(st_status, StatusCode::OK);
    assert_eq!(status_body["connected"], true);
    assert_eq!(status_body["has_token"], true);
    assert!(!status_body.to_string().contains("op-connect-jwt-secret"));

    // 4. Read seeded section-qualified op:// reference
    let seeded_val = resolve_external_ref_for_state(
        Some(&state),
        "op://Engineering/Prod API/Credentials/credential",
    )
    .await
    .unwrap();
    assert_eq!(seeded_val, "op-seeded-secret-xyz");

    // 5. Write new item to Engineering vault and resolve it back via API test
    let created_uri = write_onepassword_secret(&state, "OPENAI_KEY", "sk-op-roundtrip-99", None)
        .await
        .unwrap();
    assert!(created_uri.starts_with("op://Engineering/"));
    assert_eq!(
        resolve_external_ref_for_state(Some(&state), &created_uri)
            .await
            .unwrap(),
        "sk-op-roundtrip-99"
    );

    let (st_test, test_body) = json_req(
        &app,
        "POST",
        "/api/v1/secrets/onepassword/test",
        Some(json!({ "secret_ref": created_uri })),
    )
    .await;
    assert_eq!(st_test, StatusCode::OK);
    assert_eq!(test_body["resolved"], true);
    assert!(!test_body.to_string().contains("sk-op-roundtrip-99"));

    // 6. 1-click migrate a local ProjectSecret into 1Password Connect
    let create_req = CreateProjectSecretRequest {
        name: "GITHUB_PAT".into(),
        description: "1Password migration test".into(),
        kind: SecretKind::ApiToken,
        source: SecretSource::LocalVault,
        external_ref: None,
        value: Some("ghp_op_migrated_value_12345".into()),
        injection_mode: SecretInjectionMode::ScopedAgentEnv,
        env_var_name: Some("GITHUB_PAT".into()),
        owner_project_id: None,
        shared_with_projects: vec![],
        target_infra_id: None,
        ssh_host_hint: None,
        require_approval: false,
    };
    let (st_sec, sec_body) = json_req(
        &app,
        "POST",
        "/api/v1/secrets",
        Some(serde_json::to_value(&create_req).unwrap()),
    )
    .await;
    assert_eq!(st_sec, StatusCode::OK);
    let sec_id = sec_body["secret"]["id"].as_str().unwrap().to_string();

    let (st_mig, mig_body) = json_req(
        &app,
        "POST",
        "/api/v1/secrets/migrate-integrations",
        Some(json!({
            "target_vault": "one_password",
            "target_project_id": "Engineering",
            "include_project_secrets": true
        })),
    )
    .await;
    assert_eq!(st_mig, StatusCode::OK, "op migrate body: {mig_body}");
    assert_eq!(
        mig_body["migrated_project_secrets"].as_array().unwrap().len(),
        1
    );

    let migrated_spec = state.store.get_project_secret(&sec_id).unwrap();
    assert_eq!(migrated_spec.source, SecretSource::OnePassword);
    assert_eq!(
        resolve_secret_value_local(&state, &migrated_spec)
            .await
            .unwrap(),
        "ghp_op_migrated_value_12345"
    );

    // 7. Disconnect removes token
    let (st_disc, _) =
        json_req(&app, "POST", "/api/v1/secrets/onepassword/disconnect", None).await;
    assert_eq!(st_disc, StatusCode::OK);
    let (_, after_disc) =
        json_req(&app, "GET", "/api/v1/secrets/onepassword/status", None).await;
    assert_eq!(after_disc["connected"], false);
    assert_eq!(after_disc["has_token"], false);

    let _ = std::fs::remove_dir_all(&tmp);
}
